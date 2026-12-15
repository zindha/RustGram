use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use zeroize::Zeroizing;

use super::key::{protect, unprotect};

const KEY: &str = "appearance";
const MAX_BACKUP: u64 = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppearanceSettings {
    pub theme: String,
    pub accent: String,
    pub font_scale: i64,
    pub chat_font_size: i64,
    pub bubble_style: String,
    pub sidebar_density: String,
    pub show_chat_counter: bool,
    pub reduced_motion: bool,
    pub high_contrast: bool,
    #[serde(default = "default_font")]
    pub ui_font: String,
    #[serde(default = "default_font")]
    pub chat_font: String,
    #[serde(default = "default_checks")]
    pub check_style: String,
    #[serde(default = "default_icon")]
    pub icon_pack: String,
    #[serde(default = "default_wallpaper")]
    pub global_wallpaper: String,
    #[serde(default = "default_locale")]
    pub locale: String,
    #[serde(default)]
    pub hidden_tabs: Vec<String>,
    #[serde(default = "default_sort")]
    pub chat_sort: String,
    #[serde(default = "default_true")]
    pub desktop_notifications: bool,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: "light".into(),
            accent: "blue".into(),
            font_scale: 100,
            chat_font_size: 14,
            bubble_style: "rounded".into(),
            sidebar_density: "comfortable".into(),
            show_chat_counter: true,
            reduced_motion: false,
            high_contrast: false,
            ui_font: default_font(),
            chat_font: default_font(),
            check_style: default_checks(),
            icon_pack: default_icon(),
            global_wallpaper: default_wallpaper(),
            locale: default_locale(),
            hidden_tabs: Vec::new(),
            chat_sort: default_sort(),
            desktop_notifications: true,
        }
    }
}

fn default_font() -> String {
    "system".into()
}
fn default_checks() -> String {
    "text".into()
}
fn default_icon() -> String {
    "classic".into()
}
fn default_wallpaper() -> String {
    "none".into()
}
fn default_locale() -> String {
    "en".into()
}
fn default_sort() -> String {
    "recent".into()
}
fn default_true() -> bool {
    true
}

impl AppearanceSettings {
    fn validate(&self) -> Result<(), String> {
        if !matches!(self.theme.as_str(), "light" | "dark" | "system")
            || !matches!(self.accent.as_str(), "blue" | "teal" | "rose" | "amber")
            || !(80..=140).contains(&self.font_scale)
            || !(11..=24).contains(&self.chat_font_size)
            || !matches!(self.bubble_style.as_str(), "rounded" | "square")
            || !matches!(self.sidebar_density.as_str(), "comfortable" | "compact")
            || !matches!(self.ui_font.as_str(), "system" | "segoe" | "serif" | "mono")
            || !matches!(
                self.chat_font.as_str(),
                "system" | "segoe" | "serif" | "mono"
            )
            || !matches!(self.check_style.as_str(), "text" | "symbols")
            || !matches!(self.icon_pack.as_str(), "classic" | "emerald" | "amber")
            || !matches!(
                self.global_wallpaper.as_str(),
                "none" | "aurora" | "dusk" | "paper" | "dots" | "grid"
            )
            || !matches!(self.locale.as_str(), "en" | "ar")
            || !matches!(self.chat_sort.as_str(), "recent" | "name" | "unread")
            || self.hidden_tabs.len() > 16
            || self.hidden_tabs.iter().any(|tab| {
                !matches!(
                    tab.as_str(),
                    "All"
                        | "Unread"
                        | "Users"
                        | "Groups"
                        | "Channels"
                        | "Bots"
                        | "Favorites"
                        | "Admin"
                        | "Archive"
                )
            })
            || [
                "All",
                "Unread",
                "Users",
                "Groups",
                "Channels",
                "Bots",
                "Favorites",
                "Admin",
                "Archive",
            ]
            .iter()
            .all(|tab| {
                self.hidden_tabs
                    .iter()
                    .any(|hidden| hidden.as_str() == *tab)
            })
        {
            return Err("Appearance settings contain an invalid value.".into());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct AppearanceState {
    pool: SqlitePool,
}

impl AppearanceState {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn get(&self) -> Result<AppearanceSettings, String> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key=?")
                .bind(KEY)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| "Could not read appearance settings.".to_owned())?;
        let Some(value) = value else {
            return Ok(AppearanceSettings::default());
        };
        let settings: AppearanceSettings = serde_json::from_str(&value).map_err(|_| {
            "Saved appearance settings are invalid. Restore defaults or import a valid backup."
                .to_owned()
        })?;
        settings.validate()?;
        Ok(settings)
    }

    pub async fn set(&self, settings: AppearanceSettings) -> Result<AppearanceSettings, String> {
        settings.validate()?;
        let value = serde_json::to_string(&settings)
            .map_err(|_| "Could not encode appearance settings.".to_owned())?;
        sqlx::query("INSERT INTO privacy_settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
            .bind(KEY)
            .bind(value)
            .execute(&self.pool)
            .await
            .map_err(|_| "Could not save appearance settings.".to_owned())?;
        Ok(settings)
    }

    pub async fn export(&self, path: &Path) -> Result<(), String> {
        validate_path(path, false)?;
        let json = Zeroizing::new(
            serde_json::to_vec(&self.get().await?)
                .map_err(|_| "Could not encode appearance backup.".to_owned())?,
        );
        let protected = protect(json.as_slice())
            .map_err(|_| "Could not encrypt the appearance backup.".to_owned())?;
        let parent = path
            .parent()
            .ok_or_else(|| "Choose a valid backup folder.".to_owned())?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)
            .map_err(|_| "Could not create the appearance backup file.".to_owned())?;
        temporary
            .write_all(protected.as_slice())
            .and_then(|_| temporary.as_file().sync_all())
            .map_err(|_| "Could not write the appearance backup.".to_owned())?;
        temporary
            .persist(path)
            .map_err(|_| "Could not replace the appearance backup file.".to_owned())?;
        Ok(())
    }

    pub async fn import(&self, path: &Path) -> Result<AppearanceSettings, String> {
        validate_path(path, true)?;
        let metadata = std::fs::metadata(path)
            .map_err(|_| "Could not inspect the appearance backup.".to_owned())?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_BACKUP {
            return Err("The appearance backup is invalid or too large.".into());
        }
        let bytes = Zeroizing::new(
            std::fs::read(path).map_err(|_| "Could not read the appearance backup.".to_owned())?,
        );
        let plain = unprotect(bytes.as_slice()).map_err(|_| {
            "The appearance backup cannot be decrypted by this Windows user or is corrupt."
                .to_owned()
        })?;
        let settings: AppearanceSettings = serde_json::from_slice(plain.as_slice())
            .map_err(|_| "The appearance backup content is invalid.".to_owned())?;
        settings.validate()?;
        self.set(settings).await
    }
}

fn validate_path(path: &Path, must_exist: bool) -> Result<(), String> {
    if !path.is_absolute()
        || path.file_name().and_then(|name| name.to_str()).is_none()
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.is_empty())
    {
        return Err("Choose an absolute backup file path.".into());
    }
    if must_exist {
        if !path.is_file() {
            return Err("Choose an existing appearance backup file.".into());
        }
    } else if path.exists() && !path.is_file() {
        return Err("The backup destination must be a file.".into());
    }
    Ok(())
}

#[native_host::command]
pub async fn get_appearance_settings(
    state: native_host::State<'_, AppearanceState>,
) -> Result<AppearanceSettings, String> {
    state.get().await
}

#[native_host::command]
pub async fn set_appearance_settings(
    state: native_host::State<'_, AppearanceState>,
    settings: AppearanceSettings,
) -> Result<AppearanceSettings, String> {
    state.set(settings).await
}

#[native_host::command]
pub async fn export_appearance_settings(
    state: native_host::State<'_, AppearanceState>,
    path: String,
) -> Result<(), String> {
    state.export(Path::new(&path)).await
}

#[native_host::command]
pub async fn import_appearance_settings(
    state: native_host::State<'_, AppearanceState>,
    path: String,
) -> Result<AppearanceSettings, String> {
    state.import(Path::new(&path)).await
}

#[native_host::command]
pub async fn export_theme_link(
    state: native_host::State<'_, AppearanceState>,
) -> Result<String, String> {
    theme_link(&state.get().await?)
}

fn theme_link(settings: &AppearanceSettings) -> Result<String, String> {
    let json =
        serde_json::to_vec(settings).map_err(|_| "Could not encode the theme.".to_owned())?;
    Ok(format!(
        "rustgram://theme/{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
    ))
}

fn parse_theme_link(link: &str) -> Result<AppearanceSettings, String> {
    let encoded = link
        .strip_prefix("rustgram://theme/")
        .ok_or_else(|| "Paste a RustGram theme link.".to_owned())?;
    if encoded.len() > 16 * 1024 {
        return Err("The theme link is too large.".into());
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| "The theme link is invalid.".to_owned())?;
    let settings: AppearanceSettings = serde_json::from_slice(&bytes)
        .map_err(|_| "The theme link content is invalid.".to_owned())?;
    settings.validate()?;
    Ok(settings)
}

#[native_host::command]
pub async fn import_theme_link(
    state: native_host::State<'_, AppearanceState>,
    link: String,
) -> Result<AppearanceSettings, String> {
    let settings = parse_theme_link(&link)?;
    state.set(settings).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn navigation_cannot_hide_every_builtin_tab() {
        let state = state().await;
        let mut settings = AppearanceSettings::default();
        settings.hidden_tabs = [
            "All",
            "Unread",
            "Users",
            "Groups",
            "Channels",
            "Bots",
            "Favorites",
            "Admin",
            "Archive",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert!(state.set(settings.clone()).await.is_err());
        assert!(parse_theme_link(&theme_link(&settings).unwrap()).is_err());
        assert_eq!(state.get().await.unwrap(), AppearanceSettings::default());
        settings.hidden_tabs.pop();
        assert_eq!(state.set(settings.clone()).await.unwrap(), settings);
    }

    #[tokio::test]
    async fn locale_and_pattern_wallpapers_roundtrip_without_relaxing_validation() {
        let state = state().await;
        for locale in ["en", "ar"] {
            for wallpaper in ["dots", "grid"] {
                let mut settings = AppearanceSettings::default();
                settings.locale = locale.into();
                settings.global_wallpaper = wallpaper.into();
                state.set(settings.clone()).await.unwrap();
                assert_eq!(state.get().await.unwrap(), settings);
                assert_eq!(
                    parse_theme_link(&theme_link(&settings).unwrap()).unwrap(),
                    settings
                );
            }
        }
        let saved = state.get().await.unwrap();
        for locale in ["", "AR", "en-US", "fr", "../ar"] {
            let mut settings = saved.clone();
            settings.locale = locale.into();
            assert!(state.set(settings.clone()).await.is_err());
            assert!(parse_theme_link(&theme_link(&settings).unwrap()).is_err());
        }
        for wallpaper in ["", "Dots", "../grid", "custom"] {
            let mut settings = saved.clone();
            settings.global_wallpaper = wallpaper.into();
            assert!(state.set(settings).await.is_err());
        }
        assert_eq!(state.get().await.unwrap(), saved);
    }

    #[test]
    fn older_settings_without_locale_remain_importable() {
        let mut json = serde_json::to_value(AppearanceSettings::default()).unwrap();
        json.as_object_mut().unwrap().remove("locale");
        let settings: AppearanceSettings = serde_json::from_value(json).unwrap();
        assert_eq!(settings.locale, "en");
        settings.validate().unwrap();
    }

    async fn state() -> AppearanceState {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE privacy_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        AppearanceState::new(pool)
    }

    #[tokio::test]
    async fn defaults_and_validation_are_bounded() {
        let state = state().await;
        assert_eq!(state.get().await.unwrap(), AppearanceSettings::default());
        let mut settings = AppearanceSettings::default();
        settings.font_scale = 79;
        assert!(state.set(settings.clone()).await.is_err());
        settings.font_scale = 100;
        settings.theme = "neon".into();
        assert!(state.set(settings.clone()).await.is_err());
        settings.theme = "dark".into();
        assert_eq!(state.set(settings.clone()).await.unwrap(), settings);
        assert_eq!(state.get().await.unwrap(), settings);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn encrypted_roundtrip_and_corrupt_import_preserve_current_settings() {
        let state = state().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.rustgram");
        let mut settings = AppearanceSettings::default();
        settings.theme = "dark".into();
        settings.accent = "teal".into();
        state.set(settings.clone()).await.unwrap();
        state.export(&path).await.unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 0);
        assert!(!std::fs::read(&path)
            .unwrap()
            .windows(6)
            .any(|bytes| bytes == b"light\""));
        std::fs::write(&path, b"not-a-backup").unwrap();
        assert!(state.import(&path).await.is_err());
        assert_eq!(state.get().await.unwrap(), settings);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn import_restores_valid_backup_atomically() {
        let state = state().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.rustgram");
        let mut saved = AppearanceSettings::default();
        saved.theme = "system".into();
        saved.show_chat_counter = false;
        saved.locale = "ar".into();
        saved.global_wallpaper = "grid".into();
        state.set(saved.clone()).await.unwrap();
        state.export(&path).await.unwrap();
        state.set(AppearanceSettings::default()).await.unwrap();
        let imported = state.import(&path).await.unwrap();
        assert_eq!(imported, saved);
        assert_eq!(state.get().await.unwrap(), saved);
    }

    #[test]
    fn theme_links_roundtrip_and_reject_invalid_input() {
        let mut settings = AppearanceSettings::default();
        settings.theme = "dark".into();
        settings.accent = "teal".into();
        settings.hidden_tabs = vec!["Bots".into()];
        let link = theme_link(&settings).unwrap();
        assert_eq!(parse_theme_link(&link).unwrap(), settings);

        assert!(parse_theme_link("https://example.com/theme").is_err());
        assert!(parse_theme_link("rustgram://theme/not-base64!").is_err());
        let oversized = format!("rustgram://theme/{}", "A".repeat(16 * 1024 + 1));
        assert!(parse_theme_link(&oversized).is_err());

        settings.ui_font = "comic".into();
        let invalid = theme_link(&settings).unwrap();
        assert!(parse_theme_link(&invalid).is_err());
    }
}
