use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use vaegram::connection::Proxy;
use vaegram::enums::PrivacyKey as SdkPrivacyKey;
use vaegram::types::PrivacyRule as SdkPrivacyRule;

use super::cache::ConnectionState;
use super::{map_error, TelegramState};

const GHOST_ERROR: &str = "Could not access ghost mode settings.";
const PROXY_ERROR: &str = "Could not access proxy settings.";
const PROXY_KEY: &str = "proxy";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyRuleDto {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub users: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chats: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacySetting {
    pub key: String,
    pub rules: Vec<PrivacyRuleDto>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GhostSettings {
    pub hide_read_receipts: bool,
    pub hide_typing: bool,
    pub hide_online: bool,
    #[serde(default)]
    pub dont_read_messages: bool,
    #[serde(default)]
    pub dont_read_stories: bool,
}

pub(crate) async fn ghost_for(pool: &SqlitePool, account: &str) -> GhostSettings {
    read_json::<GhostSettings>(pool, &format!("ghost:{account}"))
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub(crate) async fn chat_ghost_exempt(pool: &SqlitePool, account: &str, chat: &str) -> bool {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key=?")
            .bind(format!("ghost_exempt:{account}:{chat}"))
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    value.as_deref() == Some("1")
}

async fn write_kv(pool: &SqlitePool, key: &str, value: &str) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO privacy_settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await
    .map_err(|_| GHOST_ERROR.to_owned())?;
    Ok(())
}

impl TelegramState {
    pub async fn ghost_settings_for(&self, account: &str) -> GhostSettings {
        ghost_for(&self.local_pool, account).await
    }

    pub async fn set_chat_ghost_exempt(
        &self,
        account: &str,
        chat: &str,
        exempt: bool,
    ) -> Result<(), String> {
        require_account(self, account).await?;
        super::validate_chat_id(chat).map_err(|error| error.message.to_owned())?;
        write_kv(
            &self.local_pool,
            &format!("ghost_exempt:{account}:{chat}"),
            if exempt { "1" } else { "0" },
        )
        .await
    }

    pub async fn chat_ghost_exempt(&self, account: &str, chat: &str) -> bool {
        chat_ghost_exempt(&self.local_pool, account, chat).await
    }

    pub async fn anti_recall_enabled(&self, account: &str) -> bool {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key=?")
                .bind(format!("anti_recall:{account}"))
                .fetch_optional(&self.local_pool)
                .await
                .ok()
                .flatten();
        value.as_deref() == Some("1")
    }

    pub async fn set_anti_recall(&self, account: &str, enabled: bool) -> Result<(), String> {
        require_account(self, account).await?;
        write_kv(
            &self.local_pool,
            &format!("anti_recall:{account}"),
            if enabled { "1" } else { "0" },
        )
        .await
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxySettings {
    pub enabled: bool,
    pub link: String,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            link: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyStatus {
    pub enabled: bool,
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostics {
    pub account_id: String,
    pub connection: String,
    pub proxy: Option<ProxyStatus>,
}

fn default_key(key: &str) -> Option<(SdkPrivacyKey, &'static str)> {
    Some(match key {
        "lastSeen" => (SdkPrivacyKey::LastSeen, "lastSeen"),
        "profilePhoto" => (SdkPrivacyKey::ProfilePhoto, "profilePhoto"),
        "phoneNumber" => (SdkPrivacyKey::PhoneNumber, "phoneNumber"),
        "addedByPhone" => (SdkPrivacyKey::AddedByPhone, "addedByPhone"),
        "forwards" => (SdkPrivacyKey::Forwards, "forwards"),
        "phoneCall" => (SdkPrivacyKey::PhoneCall, "phoneCall"),
        "phoneP2P" => (SdkPrivacyKey::PhoneP2P, "phoneP2P"),
        "chatInvite" => (SdkPrivacyKey::ChatInvite, "chatInvite"),
        "voiceMessages" => (SdkPrivacyKey::VoiceMessages, "voiceMessages"),
        "bio" => (SdkPrivacyKey::Bio, "bio"),
        "birthday" => (SdkPrivacyKey::Birthday, "birthday"),
        "gifts" => (SdkPrivacyKey::Gifts, "gifts"),
        "noPaidMessages" => (SdkPrivacyKey::NoPaidMessages, "noPaidMessages"),
        "savedMusic" => (SdkPrivacyKey::SavedMusic, "savedMusic"),
        _ => return None,
    })
}

pub(crate) const ALL_KEYS: [&str; 14] = [
    "lastSeen",
    "profilePhoto",
    "phoneNumber",
    "addedByPhone",
    "forwards",
    "phoneCall",
    "phoneP2P",
    "chatInvite",
    "voiceMessages",
    "bio",
    "birthday",
    "gifts",
    "noPaidMessages",
    "savedMusic",
];

fn parse_ids(values: &[String]) -> Result<Vec<i64>, String> {
    if values.len() > 1000 {
        return Err("A privacy exception list may contain at most 1000 entries.".into());
    }
    values
        .iter()
        .map(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|id| *id != 0 && *id != i64::MIN)
                .ok_or_else(|| "Privacy exception IDs must be decimal Telegram IDs.".to_owned())
        })
        .collect()
}

fn parse_rules(rules: &[PrivacyRuleDto]) -> Result<Vec<SdkPrivacyRule>, String> {
    if rules.is_empty() || rules.len() > 64 {
        return Err("Choose between 1 and 64 privacy rules.".into());
    }
    rules
        .iter()
        .map(|rule| {
            Ok(match rule.kind.as_str() {
                "allowAll" => SdkPrivacyRule::AllowAll,
                "allowContacts" => SdkPrivacyRule::AllowContacts,
                "allowCloseFriends" => SdkPrivacyRule::AllowCloseFriends,
                "allowPremium" => SdkPrivacyRule::AllowPremium,
                "allowBots" => SdkPrivacyRule::AllowBots,
                "allowUsers" => {
                    SdkPrivacyRule::AllowUsers(parse_ids(rule.users.as_deref().unwrap_or(&[]))?)
                }
                "allowChatMembers" => SdkPrivacyRule::AllowChatMembers(parse_ids(
                    rule.chats.as_deref().unwrap_or(&[]),
                )?),
                "disallowAll" => SdkPrivacyRule::DisallowAll,
                "disallowContacts" => SdkPrivacyRule::DisallowContacts,
                "disallowBots" => SdkPrivacyRule::DisallowBots,
                "disallowUsers" => {
                    SdkPrivacyRule::DisallowUsers(parse_ids(rule.users.as_deref().unwrap_or(&[]))?)
                }
                "disallowChatMembers" => SdkPrivacyRule::DisallowChatMembers(parse_ids(
                    rule.chats.as_deref().unwrap_or(&[]),
                )?),
                _ => return Err("Unknown privacy rule kind.".into()),
            })
        })
        .collect()
}

fn dto_rules(rules: Vec<SdkPrivacyRule>) -> Vec<PrivacyRuleDto> {
    rules
        .into_iter()
        .map(|rule| {
            let mut dto = PrivacyRuleDto {
                kind: String::new(),
                users: None,
                chats: None,
            };
            match rule {
                SdkPrivacyRule::AllowAll => dto.kind = "allowAll".into(),
                SdkPrivacyRule::AllowContacts => dto.kind = "allowContacts".into(),
                SdkPrivacyRule::AllowCloseFriends => dto.kind = "allowCloseFriends".into(),
                SdkPrivacyRule::AllowPremium => dto.kind = "allowPremium".into(),
                SdkPrivacyRule::AllowBots => dto.kind = "allowBots".into(),
                SdkPrivacyRule::AllowUsers(ids) => {
                    dto.kind = "allowUsers".into();
                    dto.users = Some(ids.into_iter().map(|id| id.to_string()).collect());
                }
                SdkPrivacyRule::AllowChatMembers(ids) => {
                    dto.kind = "allowChatMembers".into();
                    dto.chats = Some(ids.into_iter().map(|id| id.to_string()).collect());
                }
                SdkPrivacyRule::DisallowAll => dto.kind = "disallowAll".into(),
                SdkPrivacyRule::DisallowContacts => dto.kind = "disallowContacts".into(),
                SdkPrivacyRule::DisallowBots => dto.kind = "disallowBots".into(),
                SdkPrivacyRule::DisallowUsers(ids) => {
                    dto.kind = "disallowUsers".into();
                    dto.users = Some(ids.into_iter().map(|id| id.to_string()).collect());
                }
                SdkPrivacyRule::DisallowChatMembers(ids) => {
                    dto.kind = "disallowChatMembers".into();
                    dto.chats = Some(ids.into_iter().map(|id| id.to_string()).collect());
                }
                _ => dto.kind = "disallowAll".into(),
            }
            dto
        })
        .collect()
}

async fn require_account(state: &TelegramState, account: &str) -> Result<(), String> {
    state
        .require_cached_account(account)
        .await
        .map_err(|_| "Sign in to that saved account before changing privacy.".to_owned())
}

async fn client_for(state: &TelegramState, account: &str) -> Result<vaegram::Client, String> {
    require_account(state, account).await?;
    state
        .sync_client(account)
        .await
        .map_err(|error| error.message.to_owned())
}

fn sdk_error(error: vaegram::Error) -> String {
    map_error(&error).message.to_owned()
}

#[native_host::command]
pub async fn get_account_privacy_setting(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    key: String,
) -> Result<PrivacySetting, String> {
    let (sdk_key, name) = default_key(&key).ok_or_else(|| "Unknown privacy setting.".to_owned())?;
    let client = client_for(&state, &account_id).await?;
    let rules = client.get_privacy(sdk_key).await.map_err(sdk_error)?;
    Ok(PrivacySetting {
        key: name.into(),
        rules: dto_rules(rules),
    })
}

#[native_host::command]
pub async fn get_all_account_privacy_settings(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<PrivacySetting>, String> {
    let client = client_for(&state, &account_id).await?;
    let mut result = Vec::with_capacity(ALL_KEYS.len());
    for key in ALL_KEYS {
        let (sdk_key, name) = default_key(key).expect("known key");
        let rules = client.get_privacy(sdk_key).await.map_err(sdk_error)?;
        result.push(PrivacySetting {
            key: name.into(),
            rules: dto_rules(rules),
        });
    }
    Ok(result)
}

#[native_host::command]
pub async fn set_account_privacy_setting(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    key: String,
    rules: Vec<PrivacyRuleDto>,
) -> Result<PrivacySetting, String> {
    let (sdk_key, name) = default_key(&key).ok_or_else(|| "Unknown privacy setting.".to_owned())?;
    let parsed = parse_rules(&rules)?;
    let client = client_for(&state, &account_id).await?;
    let saved = client
        .set_privacy(sdk_key, &parsed)
        .await
        .map_err(sdk_error)?;
    Ok(PrivacySetting {
        key: name.into(),
        rules: dto_rules(saved),
    })
}

async fn read_json<T: for<'de> Deserialize<'de>>(
    pool: &SqlitePool,
    key: &str,
) -> Result<Option<T>, String> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key=?")
            .bind(key)
            .fetch_optional(pool)
            .await
            .map_err(|_| GHOST_ERROR.to_owned())?;
    value
        .map(|value| serde_json::from_str(&value).map_err(|_| GHOST_ERROR.to_owned()))
        .transpose()
}

#[native_host::command]
pub async fn get_ghost_settings(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<GhostSettings, String> {
    require_account(&state, &account_id).await?;
    Ok(
        read_json::<GhostSettings>(&state.local_pool, &format!("ghost:{account_id}"))
            .await?
            .unwrap_or_default(),
    )
}

#[native_host::command]
pub async fn set_ghost_settings(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
    settings: GhostSettings,
) -> Result<GhostSettings, String> {
    require_account(&state, &account_id).await?;
    let value = serde_json::to_string(&settings).map_err(|_| GHOST_ERROR.to_owned())?;
    sqlx::query("INSERT INTO privacy_settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
        .bind(format!("ghost:{account_id}"))
        .bind(value)
        .execute(&state.local_pool)
        .await
        .map_err(|_| GHOST_ERROR.to_owned())?;
    Ok(settings)
}

fn sanitize_proxy(proxy: &Proxy) -> ProxyStatus {
    let (scheme, host, port): (&str, &str, u16) = match proxy {
        Proxy::Socks5 { host, port, .. } => ("socks5", host.as_str(), *port),
        Proxy::Socks4 { host, port } => ("socks4", host.as_str(), *port),
        Proxy::Http { host, port, .. } => ("http", host.as_str(), *port),
        Proxy::MtProxy { host, port, .. } => ("mtproxy", host.as_str(), *port),
        _ => ("unsupported", "", 0),
    };
    ProxyStatus {
        enabled: true,
        scheme: scheme.into(),
        host: host.to_owned(),
        port,
    }
}

fn parse_proxy(link: &str) -> Result<Proxy, String> {
    let proxy = Proxy::from_str(link.trim())
        .map_err(|_| "Enter a valid Telegram proxy or socks5/http proxy link.".to_owned())?;
    if matches!(proxy, Proxy::Socks4 { .. }) {
        return Err("SOCKS4 proxies are not supported for this client.".into());
    }
    Ok(proxy)
}

#[native_host::command]
pub async fn get_proxy_settings(
    state: native_host::State<'_, Arc<TelegramState>>,
) -> Result<ProxySettings, String> {
    Ok(read_json::<ProxySettings>(&state.local_pool, PROXY_KEY)
        .await?
        .unwrap_or_default())
}

#[native_host::command]
pub async fn set_proxy_settings(
    state: native_host::State<'_, Arc<TelegramState>>,
    link: Option<String>,
) -> Result<ProxySettings, String> {
    let link = link.unwrap_or_default();
    let settings = if link.trim().is_empty() {
        ProxySettings::default()
    } else {
        parse_proxy(&link)?;
        ProxySettings {
            enabled: true,
            link: link.trim().to_owned(),
        }
    };
    let value = serde_json::to_string(&settings).map_err(|_| PROXY_ERROR.to_owned())?;
    sqlx::query("INSERT INTO privacy_settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
        .bind(PROXY_KEY)
        .bind(value)
        .execute(&state.local_pool)
        .await
        .map_err(|_| PROXY_ERROR.to_owned())?;
    Ok(settings)
}

#[native_host::command]
pub async fn get_proxy_status(
    state: native_host::State<'_, Arc<TelegramState>>,
) -> Result<Option<ProxyStatus>, String> {
    let settings = read_json::<ProxySettings>(&state.local_pool, PROXY_KEY)
        .await?
        .unwrap_or_default();
    if !settings.enabled {
        return Ok(None);
    }
    let proxy = parse_proxy(&settings.link)?;
    Ok(Some(sanitize_proxy(&proxy)))
}

pub(crate) async fn configured_proxy(pool: &SqlitePool) -> Result<Option<Proxy>, String> {
    let settings = read_json::<ProxySettings>(pool, PROXY_KEY)
        .await?
        .unwrap_or_default();
    if settings.enabled {
        parse_proxy(&settings.link).map(Some)
    } else {
        Ok(None)
    }
}

#[native_host::command]
pub async fn get_connection_diagnostics(
    state: native_host::State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Diagnostics, String> {
    require_account(&state, &account_id).await?;
    let runtime = state
        .runtime(&account_id)
        .await
        .map_err(|error| error.message.to_owned())?;
    let connection = match runtime.connection() {
        ConnectionState::Connecting => "connecting",
        ConnectionState::Online => "online",
        ConnectionState::Offline => "offline",
        ConnectionState::AuthenticationRequired => "authentication_required",
        ConnectionState::Error => "error",
    };
    let proxy = get_proxy_status(state).await?;
    Ok(Diagnostics {
        account_id,
        connection: connection.into(),
        proxy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_keys_and_rules_are_strict() {
        assert!(default_key("lastSeen").is_some());
        assert!(default_key("unknown").is_none());
        assert!(parse_rules(&[PrivacyRuleDto {
            kind: "allowAll".into(),
            users: None,
            chats: None
        }])
        .is_ok());
        assert!(parse_rules(&[PrivacyRuleDto {
            kind: "allowUsers".into(),
            users: Some(vec!["7".into()]),
            chats: None
        }])
        .is_ok());
        assert!(parse_rules(&[PrivacyRuleDto {
            kind: "allowUsers".into(),
            users: Some(vec!["x".into()]),
            chats: None
        }])
        .is_err());
        assert!(parse_rules(&[PrivacyRuleDto {
            kind: "unknown".into(),
            users: None,
            chats: None
        }])
        .is_err());
        assert!(parse_rules(&[]).is_err());
    }

    #[test]
    fn proxy_parser_rejects_bad_values_and_produces_safe_status() {
        let proxy =
            parse_proxy("https://t.me/socks?server=127.0.0.1&port=1080&user=u&pass=p").unwrap();
        let status = sanitize_proxy(&proxy);
        assert_eq!(
            (status.scheme.as_str(), status.host.as_str(), status.port),
            ("socks5", "127.0.0.1", 1080)
        );
        let debug = format!("{status:?}");
        assert!(!debug.contains("pass") && !debug.contains("user"));
        assert!(parse_proxy("not a proxy").is_err());
    }

    #[tokio::test]
    async fn ghost_defaults_and_account_keys_are_isolated() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE privacy_settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!ghost_for(&pool, "a").await.hide_read_receipts);
        let settings = GhostSettings {
            hide_read_receipts: true,
            hide_typing: true,
            hide_online: false,
            dont_read_messages: false,
            dont_read_stories: false,
        };
        sqlx::query("INSERT INTO privacy_settings(key,value) VALUES('ghost:a',?)")
            .bind(serde_json::to_string(&settings).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert!(ghost_for(&pool, "a").await.hide_read_receipts);
        assert!(!ghost_for(&pool, "b").await.hide_read_receipts);
    }
}
