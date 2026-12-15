use super::TelegramState;
use crate::local_data::migrations::{Migration, MigrationKind};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};
mod processing;
mod range;
#[cfg(test)]
mod tests;
const CHUNK: usize = 256 * 1024;
const SLOT: usize = CHUNK + 8192;
pub const MAX_MEDIA_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_IPC: usize = 64 * 1024 * 1024;
const MAX_STAGE_CHUNK: usize = 512 * 1024;

pub(crate) struct MediaStage {
    pub(crate) account_id: String,
    pub(crate) name: String,
    pub(crate) mime_type: String,
    pub(crate) kind: String,
    pub(crate) quality: String,
    pub(crate) bytes: Zeroizing<Vec<u8>>,
}

#[native_host::command]
pub async fn begin_media_stage(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    name: String,
    mime_type: String,
    kind: String,
    quality: String,
) -> Result<String, String> {
    state.require_cached_account(&account_id).await?;
    valid_quality(&quality)?;
    validate(&name, &mime_type, &kind, 1)?;
    let token = random_id()?;
    state
        .media_stages
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            token.clone(),
            MediaStage {
                account_id,
                name,
                mime_type,
                kind,
                quality,
                bytes: Zeroizing::new(Vec::new()),
            },
        );
    Ok(token)
}

#[native_host::command]
pub async fn append_media_stage_chunk(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    token: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    state.require_cached_account(&account_id).await?;
    if bytes.is_empty() || bytes.len() > MAX_STAGE_CHUNK {
        return Err("Media staging chunks must be between 1 byte and 512 KiB".into());
    }
    let mut stages = state
        .media_stages
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(stage) = stages.get_mut(&token) else {
        return Err("The media staging session expired. Attach the file again.".into());
    };
    if stage.account_id != account_id {
        stages.remove(&token);
        return Err("The media staging session belongs to another account.".into());
    }
    if stage.bytes.len().saturating_add(bytes.len()) > MAX_IPC {
        stages.remove(&token);
        return Err("Browser media exceeds 64 MiB; select a native file instead".into());
    }
    stage.bytes.extend_from_slice(&bytes);
    Ok(())
}

#[native_host::command]
pub async fn finish_media_stage(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    token: String,
) -> Result<MediaAsset, String> {
    let stage = state
        .media_stages
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&token)
        .ok_or_else(|| "The media staging session expired. Attach the file again.".to_string())?;
    if stage.account_id != account_id {
        return Err("The media staging session belongs to another account.".into());
    }
    if stage.bytes.is_empty() {
        return Err("No media bytes were received".into());
    }
    state
        .media_stage(
            account_id,
            processing::Input::Bytes(stage.bytes),
            stage.kind,
            stage.quality,
            Some((stage.name, stage.mime_type)),
        )
        .await
}

#[native_host::command]
pub async fn cancel_media_stage(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    token: String,
) -> Result<(), String> {
    state.require_cached_account(&account_id).await?;
    let mut stages = state
        .media_stages
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if stages
        .get(&token)
        .is_some_and(|stage| stage.account_id == account_id)
    {
        stages.remove(&token);
    }
    Ok(())
}
const CLEAR_SELECT: &str = "SELECT id FROM media_assets a WHERE account_id=? AND pinned=0 AND NOT EXISTS(SELECT 1 FROM media_pins p WHERE p.account_id=a.account_id AND p.asset_id=a.id) AND NOT EXISTS(SELECT 1 FROM media_wallpapers w WHERE w.account_id=a.account_id AND w.asset_id=a.id) AND NOT EXISTS(SELECT 1 FROM outbox o,json_each(o.media) j WHERE o.account_id=a.account_id AND o.state NOT IN ('sent','cancelled') AND json_extract(j.value,'$.assetId')=a.id)";
pub fn migrations() -> Vec<Migration> {
    vec![Migration { version:16, description:"encrypted_media_store", kind:MigrationKind::Up, sql:"
CREATE TABLE media_assets(id TEXT NOT NULL,account_id TEXT NOT NULL,name TEXT NOT NULL,mime_type TEXT NOT NULL,kind TEXT NOT NULL,size INTEGER NOT NULL,duration REAL NOT NULL,width INTEGER NOT NULL,height INTEGER NOT NULL,pinned INTEGER NOT NULL DEFAULT 0,protected INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL DEFAULT (unixepoch()),PRIMARY KEY(account_id,id));
CREATE TABLE media_settings(account_id TEXT PRIMARY KEY,settings TEXT NOT NULL);
CREATE TABLE media_pins(account_id TEXT NOT NULL,asset_id TEXT NOT NULL,operation TEXT NOT NULL,PRIMARY KEY(account_id,asset_id,operation),FOREIGN KEY(account_id,asset_id) REFERENCES media_assets(account_id,id));
CREATE TABLE media_wallpapers(account_id TEXT NOT NULL,chat_id TEXT NOT NULL,asset_id TEXT NOT NULL,PRIMARY KEY(account_id,chat_id),FOREIGN KEY(account_id,asset_id) REFERENCES media_assets(account_id,id));" }]
}

#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct MediaAsset {
    pub id: String,
    pub account_id: String,
    pub name: String,
    pub mime_type: String,
    pub kind: String,
    pub size: i64,
    pub duration: f64,
    pub width: i32,
    pub height: i32,
    #[serde(default)]
    pub protected: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaSettings {
    pub photo_quality: String,
    pub video_quality: String,
    pub auto_download: bool,
    pub photos: bool,
    pub videos: bool,
    pub audio: bool,
    pub documents: bool,
    pub max_auto_download_bytes: i64,
    pub allow_metered: bool,
    pub emoji_style: String,
    pub emoji_size: String,
}
impl Default for MediaSettings {
    fn default() -> Self {
        Self {
            photo_quality: "high".into(),
            video_quality: "balanced".into(),
            auto_download: false,
            photos: true,
            videos: false,
            audio: true,
            documents: false,
            max_auto_download_bytes: 10 * 1024 * 1024,
            allow_metered: false,
            emoji_style: "system".into(),
            emoji_size: "medium".into(),
        }
    }
}
impl MediaSettings {
    fn validate(&self) -> Result<(), String> {
        valid_quality(&self.photo_quality)?;
        valid_quality(&self.video_quality)?;
        if !(0..=MAX_MEDIA_BYTES as i64).contains(&self.max_auto_download_bytes)
            || !matches!(self.emoji_style.as_str(), "system" | "bundled")
            || !matches!(self.emoji_size.as_str(), "small" | "medium" | "large")
        {
            return Err("Invalid media policy or emoji settings".into());
        }
        Ok(())
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaUsage {
    pub bytes: i64,
    pub files: i64,
    pub pinned_bytes: i64,
}
#[derive(Serialize)]
pub struct ClearedMedia {
    pub bytes: i64,
    pub files: i64,
}
fn valid_quality(value: &str) -> Result<(), String> {
    if matches!(value, "original" | "high" | "balanced" | "small") {
        Ok(())
    } else {
        Err("Unknown media quality".into())
    }
}
fn validate(name: &str, mime: &str, kind: &str, size: u64) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.chars().any(|c| c.is_control() || "/\\:".contains(c))
    {
        return Err("Invalid media filename".into());
    }
    if mime.len() > 127
        || !mime.contains('/')
        || !mime
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/.-+_".contains(&b))
    {
        return Err("Invalid media MIME type".into());
    }
    if !matches!(
        kind,
        "photo" | "video" | "document" | "audio" | "voice" | "round" | "sticker" | "animation"
    ) {
        return Err("Unknown media kind".into());
    }
    if size == 0 || size > MAX_MEDIA_BYTES {
        return Err("Media must be between 1 byte and 2 GiB".into());
    }
    Ok(())
}
fn policy_allows(s: &MediaSettings, kind: &str, size: i64) -> Result<bool, String> {
    let category = match kind {
        "photo" | "sticker" => s.photos,
        "video" | "round" | "animation" => s.videos,
        "audio" | "voice" => s.audio,
        "document" => s.documents,
        _ => return Err("Unknown media kind".into()),
    };
    Ok(s.auto_download && category && size > 0 && size <= s.max_auto_download_bytes)
}
fn network_allows(allow_metered: bool, unmetered: Option<bool>) -> bool {
    unmetered
        .map(|value| value || allow_metered)
        .unwrap_or(false)
}
fn ensure_exportable(asset: &MediaAsset) -> Result<(), String> {
    if asset.protected {
        Err("Protected media cannot be exported, forwarded, or used as wallpaper".into())
    } else {
        Ok(())
    }
}
fn random_id() -> Result<String, String> {
    let mut b = [0; 24];
    getrandom::fill(&mut b).map_err(|_| "Secure media ID generation failed")?;
    Ok(b.iter().map(|v| format!("{v:02x}")).collect())
}
fn binding(account: &str, id: &str, index: u64) -> Vec<u8> {
    let mut b = b"RustGram-media-v1\0".to_vec();
    b.extend_from_slice(&(account.len() as u64).to_le_bytes());
    b.extend_from_slice(account.as_bytes());
    b.extend_from_slice(id.as_bytes());
    b.extend_from_slice(&index.to_le_bytes());
    b
}
#[cfg(windows)]
fn crypt(bytes: &[u8], entropy: &[u8], encrypt: bool) -> Result<Zeroizing<Vec<u8>>, String> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err("Media authentication/decryption failed".into());
    }
    let result = unsafe {
        let s = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let r = Zeroizing::new(s.to_vec());
        s.zeroize();
        LocalFree(output.pbData.cast());
        r
    };
    Ok(result)
}
#[cfg(not(windows))]
fn crypt(_: &[u8], _: &[u8], _: bool) -> Result<Zeroizing<Vec<u8>>, String> {
    Err("Media encryption requires Windows DPAPI".into())
}
fn encrypt_reader(
    path: &Path,
    account: &str,
    id: &str,
    input: &mut dyn Read,
) -> Result<u64, String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "Local media storage could not complete the operation".to_string())?;
    let result = (|| {
        let mut plain = Zeroizing::new(vec![0; CHUNK]);
        let mut total = 0u64;
        let mut index = 0;
        loop {
            let mut count = 0;
            while count < CHUNK {
                let n = input.read(&mut plain[count..]).map_err(|_| {
                    "Local media storage could not complete the operation".to_string()
                })?;
                if n == 0 {
                    break;
                }
                count += n;
            }
            if count == 0 {
                break;
            }
            total += count as u64;
            if total > MAX_MEDIA_BYTES {
                return Err("Media output exceeds 2 GiB".into());
            }
            let cipher = crypt(&plain[..count], &binding(account, id, index), true)?;
            if cipher.len() > SLOT - 4 {
                return Err("Encrypted media chunk exceeds slot".into());
            }
            file.write_all(&(cipher.len() as u32).to_le_bytes())
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
            file.write_all(&cipher)
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
            let padding = vec![0; SLOT - 4 - cipher.len()];
            file.write_all(&padding)
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
            index += 1;
        }
        if total == 0 {
            return Err("Empty media output".into());
        }
        file.sync_all()
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        Ok(total)
    })();
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}
fn read_window(
    path: &Path,
    account: &str,
    id: &str,
    size: u64,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>, String> {
    if length > 512 * 1024 || offset > size || (length as u64) > size - offset {
        return Err("Media read outside bounded asset window".into());
    }
    let mut file = File::open(path)
        .map_err(|_| "Local media storage could not complete the operation".to_string())?;
    if file
        .metadata()
        .map_err(|_| "Local media storage could not complete the operation".to_string())?
        .len()
        != size.div_ceil(CHUNK as u64) * SLOT as u64
    {
        return Err("Encrypted media truncated or extended".into());
    }
    let mut result = Vec::with_capacity(length);
    let end = offset + length as u64;
    let mut cursor = offset;
    while cursor < end {
        let index = cursor / CHUNK as u64;
        file.seek(SeekFrom::Start(index * SLOT as u64))
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        let mut n = [0; 4];
        file.read_exact(&mut n)
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        let n = u32::from_le_bytes(n) as usize;
        if n == 0 || n > SLOT - 4 {
            return Err("Invalid encrypted chunk length".into());
        }
        let mut cipher = vec![0; n];
        file.read_exact(&mut cipher)
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        let plain = crypt(&cipher, &binding(account, id, index), false)?;
        let expected = (size - index * CHUNK as u64).min(CHUNK as u64) as usize;
        if plain.len() != expected {
            return Err("Encrypted chunk length mismatch".into());
        }
        let start = (cursor % CHUNK as u64) as usize;
        let count = (end - cursor).min((plain.len() - start) as u64) as usize;
        result.extend_from_slice(&plain[start..start + count]);
        cursor += count as u64;
    }
    Ok(result)
}

struct StreamReader {
    receiver: tokio::sync::mpsc::Receiver<Result<Vec<u8>, String>>,
    current: Zeroizing<Vec<u8>>,
    position: usize,
    started: std::time::Instant,
    last_progress: std::time::Instant,
}
impl Read for StreamReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.position == self.current.len() {
            if self.started.elapsed() > std::time::Duration::from_secs(180)
                || self.last_progress.elapsed() > std::time::Duration::from_secs(30)
            {
                return Err(std::io::Error::other("Media download timed out"));
            }
            match self.receiver.try_recv() {
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return Ok(0),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    std::thread::sleep(std::time::Duration::from_millis(20))
                }
                Ok(Err(_)) => return Err(std::io::Error::other("Media source download failed")),
                Ok(Ok(bytes)) => {
                    if bytes.len() > 512 * 1024 {
                        return Err(std::io::Error::other("Media source chunk exceeds 512 KiB"));
                    }
                    if !bytes.is_empty() {
                        self.last_progress = std::time::Instant::now()
                    }
                    self.current = Zeroizing::new(bytes);
                    self.position = 0;
                }
            }
        }
        let n = out.len().min(self.current.len() - self.position);
        out[..n].copy_from_slice(&self.current[self.position..self.position + n]);
        self.position += n;
        Ok(n)
    }
}
fn fmt_storage_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn directory_bytes(root: &std::path::Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

impl TelegramState {
    fn media_path(&self, id: &str) -> Result<PathBuf, String> {
        if id.len() != 48 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid asset ID".into());
        }
        let root = self
            .data_dir
            .as_ref()
            .map_err(|_| "Local media storage unavailable")?
            .join("media");
        std::fs::create_dir_all(&root)
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        Ok(root.join(id))
    }
    pub async fn media_asset(&self, account: &str, id: &str) -> Result<MediaAsset, String> {
        self.require_cached_account(account).await?;
        sqlx::query_as("SELECT id,account_id,name,mime_type,kind,size,duration,width,height,protected FROM media_assets WHERE account_id=? AND id=?").bind(account).bind(id).fetch_optional(&self.local_pool).await.map_err(|_|"Local media storage could not complete the operation".to_string())?.ok_or_else(||"Media asset not found for account".into())
    }
    pub async fn media_read(
        &self,
        account: &str,
        id: &str,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, String> {
        let _gate = self.local_data_gate.lock().await;
        let asset = self.media_asset(account, id).await?;
        read_window(
            &self.media_path(id)?,
            account,
            id,
            asset.size as u64,
            offset,
            length,
        )
    }
    async fn media_save(&self, asset: MediaAsset) -> Result<MediaAsset, String> {
        let result=sqlx::query("INSERT INTO media_assets(id,account_id,name,mime_type,kind,size,duration,width,height) VALUES(?,?,?,?,?,?,?,?,?)").bind(&asset.id).bind(&asset.account_id).bind(&asset.name).bind(&asset.mime_type).bind(&asset.kind).bind(asset.size).bind(asset.duration).bind(asset.width).bind(asset.height).execute(&self.local_pool).await;
        if let Err(e) = result {
            let _ = std::fs::remove_file(self.media_path(&asset.id)?);
            return Err(e.to_string());
        }
        Ok(asset)
    }
    pub async fn media_mark_protected(&self, account: &str, id: &str) -> Result<(), String> {
        let _gate = self.local_data_gate.lock().await;
        self.media_asset(account, id).await?;
        sqlx::query("UPDATE media_assets SET protected=1 WHERE account_id=? AND id=?")
            .bind(account)
            .bind(id)
            .execute(&self.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        Ok(())
    }
    pub async fn media_auto_download_allowed(
        &self,
        account: &str,
        kind: &str,
        size: i64,
    ) -> Result<bool, String> {
        let settings = self.media_settings_get(account).await?;
        if !policy_allows(&settings, kind, size)? {
            return Ok(false);
        }
        Ok(network_allows(
            settings.allow_metered,
            processing::network_unmetered(),
        ))
    }
    async fn media_settings_get(&self, account: &str) -> Result<MediaSettings, String> {
        self.require_cached_account(account).await?;
        let s: Option<String> =
            sqlx::query_scalar("SELECT settings FROM media_settings WHERE account_id=?")
                .bind(account)
                .fetch_optional(&self.local_pool)
                .await
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        let s = s
            .map(|v| {
                serde_json::from_str::<MediaSettings>(&v)
                    .map_err(|_| "Local media storage could not complete the operation".to_string())
            })
            .transpose()?
            .unwrap_or_default();
        s.validate()?;
        Ok(s)
    }
    pub async fn media_require_exportable(&self, account: &str, id: &str) -> Result<(), String> {
        ensure_exportable(&self.media_asset(account, id).await?)
    }
    pub async fn media_import_stream(
        &self,
        account: &str,
        name: &str,
        mime: &str,
        kind: &str,
        receiver: tokio::sync::mpsc::Receiver<Result<Vec<u8>, String>>,
    ) -> Result<MediaAsset, String> {
        let _gate = self.local_data_gate.lock().await;
        self.require_cached_account(account).await?;
        validate(name, mime, kind, 1)?;
        let id = random_id()?;
        let path = self.media_path(&id)?;
        let owner = account.to_owned();
        let key = id.clone();
        let dest = path.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut reader = StreamReader {
                receiver,
                current: Zeroizing::new(Vec::new()),
                position: 0,
                started: std::time::Instant::now(),
                last_progress: std::time::Instant::now(),
            };
            encrypt_reader(&dest, &owner, &key, &mut reader)
        })
        .await
        .map_err(|_| "Media encryption worker failed".to_string())
        .and_then(|r| r);
        let size = match result {
            Ok(size) => size,
            Err(e) => {
                let _ = std::fs::remove_file(path);
                return Err(e);
            }
        };
        self.media_save(MediaAsset {
            id,
            account_id: account.into(),
            name: name.into(),
            mime_type: mime.into(),
            kind: kind.into(),
            size: size as i64,
            duration: 0.,
            width: 0,
            height: 0,
            protected: false,
        })
        .await
    }
    pub async fn media_bind_operation(
        &self,
        account: &str,
        id: &str,
        operation: &str,
        pinned: bool,
    ) -> Result<(), String> {
        let _gate = self.local_data_gate.lock().await;
        self.media_asset(account, id).await?;
        if operation.is_empty() || operation.len() > 256 {
            return Err("Invalid media operation identity".into());
        }
        if pinned {
            sqlx::query("INSERT OR IGNORE INTO media_pins VALUES(?,?,?)")
                .bind(account)
                .bind(id)
                .bind(operation)
                .execute(&self.local_pool)
                .await
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        } else {
            sqlx::query("DELETE FROM media_pins WHERE account_id=? AND asset_id=? AND operation=?")
                .bind(account)
                .bind(id)
                .bind(operation)
                .execute(&self.local_pool)
                .await
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        }
        Ok(())
    }
    pub async fn media_prune(&self, account: &str) -> Result<ClearedMedia, String> {
        let _gate = self.local_data_gate.lock().await;
        let settings = crate::local_data::retention::get(&self.local_pool, account).await?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "System time unavailable")?
            .as_secs() as i64;
        let Some(cutoff) = settings.retention.cutoff(now) else {
            return Ok(ClearedMedia { bytes: 0, files: 0 });
        };
        self.media_clear_selected(account, Some(cutoff)).await
    }
    pub async fn media_clear_cache(&self, account: &str) -> Result<ClearedMedia, String> {
        let _gate = self.local_data_gate.lock().await;
        self.require_cached_account(account).await?;
        self.media_clear_selected(account, None).await
    }
    pub async fn storage_report(&self, account: &str) -> Result<String, String> {
        self.require_cached_account(account).await?;
        let total = sqlx::query("SELECT COALESCE(SUM(((size+262143)/262144)*270336),0) AS bytes,COUNT(*) AS files,COALESCE(SUM(CASE WHEN pinned=1 OR EXISTS(SELECT 1 FROM media_pins p WHERE p.account_id=a.account_id AND p.asset_id=a.id) OR EXISTS(SELECT 1 FROM outbox o,json_each(o.media) j WHERE o.account_id=a.account_id AND o.state NOT IN ('sent','cancelled') AND json_extract(j.value,'$.assetId')=a.id) OR EXISTS(SELECT 1 FROM media_wallpapers w WHERE w.account_id=a.account_id AND w.asset_id=a.id) THEN ((size+262143)/262144)*270336 ELSE 0 END),0) AS pinned FROM media_assets a WHERE account_id=?").bind(account).fetch_one(&self.local_pool).await.map_err(|_|"Local media storage could not complete the operation".to_string())?;
        let kinds = sqlx::query("SELECT kind,COUNT(*) AS files,COALESCE(SUM(size),0) AS bytes FROM media_assets WHERE account_id=? GROUP BY kind ORDER BY bytes DESC")
            .bind(account)
            .fetch_all(&self.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        let mut report = format!(
            "Local storage\nMedia cache: {} in {} files ({} protected).",
            fmt_storage_bytes(total.get::<i64, _>("bytes") as u64),
            total.get::<i64, _>("files"),
            fmt_storage_bytes(total.get::<i64, _>("pinned") as u64),
        );
        for row in &kinds {
            report.push_str(&format!(
                "\n{}: {} ({} files)",
                row.get::<String, _>("kind"),
                fmt_storage_bytes(row.get::<i64, _>("bytes") as u64),
                row.get::<i64, _>("files"),
            ));
        }
        let data_bytes = match &self.data_dir {
            Ok(dir) => directory_bytes(dir),
            Err(_) => 0,
        };
        report.push_str(&format!(
            "\nDatabase & session files: {}",
            fmt_storage_bytes(data_bytes)
        ));
        Ok(report)
    }
    pub async fn media_discard(&self, account: &str, id: &str) -> Result<(), String> {
        let _gate = self.local_data_gate.lock().await;
        self.require_cached_account(account).await?;
        let query = format!("{CLEAR_SELECT} AND id=?");
        let eligible: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
            .bind(account)
            .bind(id)
            .fetch_optional(&self.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        if eligible.is_none() {
            return Err("Media asset is absent or protected by an active operation".into());
        }
        match std::fs::remove_file(self.media_path(id)?) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("Could not remove encrypted media cache files".into()),
        };
        sqlx::query("DELETE FROM media_assets WHERE account_id=? AND id=?")
            .bind(account)
            .bind(id)
            .execute(&self.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        Ok(())
    }
    async fn media_clear_selected(
        &self,
        account: &str,
        cutoff: Option<i64>,
    ) -> Result<ClearedMedia, String> {
        let query = format!("{CLEAR_SELECT} AND (? IS NULL OR created_at<?)");
        let ids: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
            .bind(account)
            .bind(cutoff)
            .bind(cutoff)
            .fetch_all(&self.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        let mut result = ClearedMedia { bytes: 0, files: 0 };
        for id in ids {
            let size: i64 =
                sqlx::query_scalar("SELECT size FROM media_assets WHERE account_id=? AND id=?")
                    .bind(account)
                    .bind(&id)
                    .fetch_one(&self.local_pool)
                    .await
                    .map_err(|_| {
                        "Local media storage could not complete the operation".to_string()
                    })?;
            match std::fs::remove_file(self.media_path(&id)?) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => return Err("Could not remove encrypted media cache files".into()),
            };
            sqlx::query("DELETE FROM media_assets WHERE account_id=? AND id=?")
                .bind(account)
                .bind(id)
                .execute(&self.local_pool)
                .await
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
            result.bytes += ((size + CHUNK as i64 - 1) / CHUNK as i64) * SLOT as i64;
            result.files += 1;
        }
        Ok(result)
    }
    pub async fn media_startup_cleanup(&self) -> Result<(), String> {
        let _gate = self.local_data_gate.lock().await;
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM media_assets")
            .fetch_all(&self.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        let keep: std::collections::HashSet<String> = ids.into_iter().collect();
        let root = self
            .data_dir
            .as_ref()
            .map_err(|_| "Local media storage unavailable")?
            .join("media");
        match std::fs::read_dir(root) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|_| {
                        "Local media storage could not complete the operation".to_string()
                    })?;
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if name.len() == 48
                        && name.bytes().all(|b| b.is_ascii_hexdigit())
                        && !keep.contains(name)
                        && entry
                            .file_type()
                            .map_err(|_| {
                                "Local media storage could not complete the operation".to_string()
                            })?
                            .is_file()
                    {
                        std::fs::remove_file(entry.path()).map_err(|_| {
                            "Local media storage could not complete the operation".to_string()
                        })?;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("Could not remove encrypted media cache files".into()),
        };
        sqlx::query("DELETE FROM media_pins")
            .execute(&self.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        // Queue protection is evaluated live from unresolved outbox rows. A
        // persisted pin would otherwise outlive a send or cancellation.
        sqlx::query("UPDATE media_assets SET pinned=0")
            .execute(&self.local_pool)
            .await
            .map_err(|_| "Could not recover media queue protection".to_string())?;
        let accounts: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT account_id FROM media_assets")
                .fetch_all(&self.local_pool)
                .await
                .map_err(|_| "Local media storage could not complete the operation".to_string())?;
        drop(_gate);
        for account in accounts {
            self.media_prune(&account).await?;
        }
        Ok(())
    }
}

#[native_host::command]
pub async fn read_media_chunk(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    asset_id: String,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>, String> {
    state
        .media_read(&account_id, &asset_id, offset, length)
        .await
}
#[native_host::command]
pub async fn get_media_settings(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<MediaSettings, String> {
    state.media_settings_get(&account_id).await
}
#[native_host::command]
pub async fn set_media_settings(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    settings: MediaSettings,
) -> Result<MediaSettings, String> {
    let _gate = state.local_data_gate.lock().await;
    state.require_cached_account(&account_id).await?;
    settings.validate()?;
    sqlx::query("INSERT INTO media_settings VALUES(?,?) ON CONFLICT(account_id) DO UPDATE SET settings=excluded.settings").bind(&account_id).bind(serde_json::to_string(&settings).map_err(|_|"Local media storage could not complete the operation".to_string())?).execute(&state.local_pool).await.map_err(|_|"Local media storage could not complete the operation".to_string())?;
    Ok(settings)
}
#[native_host::command]
pub async fn media_cache_usage(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<MediaUsage, String> {
    state.require_cached_account(&account_id).await?;
    let r=sqlx::query("SELECT COALESCE(SUM(((size+262143)/262144)*270336),0) AS bytes,COUNT(*) AS files,COALESCE(SUM(CASE WHEN pinned=1 OR EXISTS(SELECT 1 FROM media_pins p WHERE p.account_id=a.account_id AND p.asset_id=a.id) OR EXISTS(SELECT 1 FROM outbox o,json_each(o.media) j WHERE o.account_id=a.account_id AND o.state NOT IN ('sent','cancelled') AND json_extract(j.value,'$.assetId')=a.id) OR EXISTS(SELECT 1 FROM media_wallpapers w WHERE w.account_id=a.account_id AND w.asset_id=a.id) THEN ((size+262143)/262144)*270336 ELSE 0 END),0) AS pinned FROM media_assets a WHERE account_id=?").bind(account_id).fetch_one(&state.local_pool).await.map_err(|_|"Local media storage could not complete the operation".to_string())?;
    Ok(MediaUsage {
        bytes: r.get("bytes"),
        files: r.get("files"),
        pinned_bytes: r.get("pinned"),
    })
}
#[native_host::command]
pub async fn clear_media_cache(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<ClearedMedia, String> {
    state.media_clear_cache(&account_id).await
}
#[native_host::command]
pub async fn set_chat_wallpaper(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    asset_id: Option<String>,
) -> Result<(), String> {
    let _gate = state.local_data_gate.lock().await;
    state.require_cached_account(&account_id).await?;
    super::validate_chat_id(&chat_id).map_err(|_| "Invalid chat ID")?;
    if let Some(id) = asset_id {
        let a = state.media_asset(&account_id, &id).await?;
        ensure_exportable(&a)?;
        if a.kind != "photo" {
            return Err("Wallpaper requires an unprotected photo".into());
        }
        sqlx::query("INSERT INTO media_wallpapers VALUES(?,?,?) ON CONFLICT(account_id,chat_id) DO UPDATE SET asset_id=excluded.asset_id").bind(account_id).bind(chat_id).bind(id).execute(&state.local_pool).await.map_err(|_|"Local media storage could not complete the operation".to_string())?;
    } else {
        sqlx::query("DELETE FROM media_wallpapers WHERE account_id=? AND chat_id=?")
            .bind(account_id)
            .bind(chat_id)
            .execute(&state.local_pool)
            .await
            .map_err(|_| "Local media storage could not complete the operation".to_string())?;
    }
    Ok(())
}
#[native_host::command]
pub async fn get_chat_wallpaper(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<Option<MediaAsset>, String> {
    state.require_cached_account(&account_id).await?;
    let id: Option<String> = sqlx::query_scalar(
        "SELECT asset_id FROM media_wallpapers WHERE account_id=? AND chat_id=?",
    )
    .bind(&account_id)
    .bind(chat_id)
    .fetch_optional(&state.local_pool)
    .await
    .map_err(|_| "Local media storage could not complete the operation".to_string())?;
    match id {
        Some(id) => Ok(Some(state.media_asset(&account_id, &id).await?)),
        None => Ok(None),
    }
}

#[native_host::command]
pub async fn stage_media(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    path: String,
    kind: String,
    quality: String,
) -> Result<MediaAsset, String> {
    state
        .media_stage(
            account_id,
            processing::Input::Path(PathBuf::from(path)),
            kind,
            quality,
            None,
        )
        .await
}
#[native_host::command]
pub async fn stage_media_bytes(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    name: String,
    mime_type: String,
    kind: String,
    quality: String,
    bytes: Vec<u8>,
) -> Result<MediaAsset, String> {
    if bytes.len() > MAX_IPC {
        return Err("Browser media exceeds 64 MiB; select a native file instead".into());
    }
    state
        .media_stage(
            account_id,
            processing::Input::Bytes(Zeroizing::new(bytes)),
            kind,
            quality,
            Some((name, mime_type)),
        )
        .await
}
