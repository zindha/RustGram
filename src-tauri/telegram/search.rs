use serde::Serialize;
use vaegram::enums::MessagesFilter;

use super::cache::ConversationMessage;
use super::conversations::project_message;
use super::{chat_title, validate_chat_id, ApiError, TelegramState};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub chat_id: String,
    pub chat_title: String,
    pub message: ConversationMessage,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMessageLink {
    pub chat_id: String,
    pub message_id: i32,
}

fn validate_limit(limit: u16, maximum: u16) -> Result<usize, ApiError> {
    if limit == 0 || limit > maximum {
        return Err(ApiError::new(
            "invalid_limit",
            "Choose a positive result limit within the allowed range.",
        ));
    }
    Ok(usize::from(limit))
}

fn validate_query(query: &str) -> Result<&str, ApiError> {
    let query = query.trim();
    if query.is_empty() || query.chars().take(257).count() > 256 {
        return Err(ApiError::new(
            "invalid_query",
            "Search text must contain between 1 and 256 characters.",
        ));
    }
    Ok(query)
}

fn invalid_link() -> ApiError {
    ApiError::new(
        "invalid_link",
        "Enter a supported Telegram message link with valid chat and message IDs.",
    )
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedMessageLink<'a> {
    Direct { chat_id: i64, message_id: i32 },
    Username { username: &'a str, message_id: i32 },
}

fn parse_link_message_id(value: &str) -> Result<i32, ApiError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_link());
    }
    value
        .parse::<i32>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(invalid_link)
}

fn web_path(link: &str) -> Option<&str> {
    [
        "https://t.me/",
        "http://t.me/",
        "https://telegram.me/",
        "http://telegram.me/",
        "t.me/",
        "telegram.me/",
    ]
    .into_iter()
    .find_map(|prefix| {
        link.get(..prefix.len())
            .filter(|candidate| candidate.eq_ignore_ascii_case(prefix))
            .map(|_| &link[prefix.len()..])
    })
}

fn parse_message_link(link: &str) -> Result<ParsedMessageLink<'_>, ApiError> {
    let link = link.trim();
    if let Some(path) = web_path(link) {
        // Copy-link suffixes (?single, ?comment=…) and fragments don't change
        // which message the link names.
        let path = path.split(['?', '#']).next().unwrap_or(path);
        let mut parts = path.split('/');
        let first = parts.next().ok_or_else(invalid_link)?;
        let second = parts.next().ok_or_else(invalid_link)?;
        if first == "c" {
            let message_id = parse_link_message_id(parts.next().ok_or_else(invalid_link)?)?;
            if parts.next().is_some()
                || second.is_empty()
                || !second.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(invalid_link());
            }
            let channel_id = second
                .parse::<u64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(invalid_link)?;
            let chat_id =
                validate_chat_id(&format!("-100{channel_id}")).map_err(|_| invalid_link())?;
            return Ok(ParsedMessageLink::Direct {
                chat_id,
                message_id,
            });
        }
        if parts.next().is_some()
            || first.is_empty()
            || first.len() > 32
            || !first.as_bytes()[0].is_ascii_alphabetic()
            || !first
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(invalid_link());
        }
        return Ok(ParsedMessageLink::Username {
            username: first,
            message_id: parse_link_message_id(second)?,
        });
    }
    if let Some(query) = link.strip_prefix("tg://openmessage?") {
        let mut chat_id = None;
        let mut message_id = None;
        for parameter in query.split('&') {
            let (key, value) = parameter.split_once('=').ok_or_else(invalid_link)?;
            match key {
                "chat_id" if chat_id.is_none() => {
                    chat_id = Some(validate_chat_id(value).map_err(|_| invalid_link())?);
                }
                "message_id" if message_id.is_none() => {
                    message_id = Some(parse_link_message_id(value)?);
                }
                _ => return Err(invalid_link()),
            }
        }
        return Ok(ParsedMessageLink::Direct {
            chat_id: chat_id.ok_or_else(invalid_link)?,
            message_id: message_id.ok_or_else(invalid_link)?,
        });
    }
    Err(invalid_link())
}

impl TelegramState {
    async fn search_client(&self, account: &str) -> Result<vaegram::Client, ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        let client = self.sync_client(account).await?;
        if !client.is_connected() {
            return Err(ApiError::new(
                "connection_error",
                "Reconnect to Telegram before searching messages.",
            ));
        }
        Ok(client)
    }

    pub async fn search_messages(
        &self,
        account: &str,
        chat: Option<&str>,
        query: &str,
        limit: u16,
        app: &native_host::AppHandle,
    ) -> Result<Vec<SearchHit>, ApiError> {
        let query = validate_query(query)?;
        let limit = validate_limit(limit, 50)?;
        let chat_id = chat.map(validate_chat_id).transpose()?;
        let client = self.search_client(account).await?;
        let cached_title = match chat {
            Some(chat) => self
                .cache
                .chat(account, chat)
                .await
                .map_err(|_| {
                    ApiError::new(
                        "cache_error",
                        "RustGram could not read its local conversation cache.",
                    )
                })?
                .map(|chat| chat.title),
            None => None,
        };
        let result = match chat_id {
            Some(chat_id) => {
                client
                    .search_messages(chat_id)
                    .query(query)
                    .limit(limit)
                    .await
            }
            None => client.search_global(query).limit(limit).await,
        };
        let messages = match result {
            Ok(messages) => messages,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        Ok(messages
            .iter()
            .map(|message| {
                let chat_id = message.chat.id.to_string();
                SearchHit {
                    chat_title: cached_title
                        .clone()
                        .or_else(|| chat_title(&message.chat))
                        .unwrap_or_else(|| chat_id.clone()),
                    chat_id,
                    message: project_message(account, message),
                }
            })
            .collect())
    }

    pub async fn get_message_context(
        &self,
        account: &str,
        chat_id: &str,
        message_id: i32,
        limit: u16,
        app: &native_host::AppHandle,
    ) -> Result<Vec<ConversationMessage>, ApiError> {
        let chat_id = validate_chat_id(chat_id)?;
        let limit = validate_limit(limit, 100)?;
        if message_id <= 0 {
            return Err(ApiError::new(
                "invalid_message_id",
                "Choose a positive message ID.",
            ));
        }
        let client = self.search_client(account).await?;
        let target = match client.get_messages(chat_id, &[message_id]).await {
            Ok(messages) => messages.into_iter().flatten().next().ok_or_else(|| {
                ApiError::new(
                    "message_not_found",
                    "That Telegram message is no longer available.",
                )
            })?,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        let mut messages = match client
            .get_chat_history(chat_id)
            .offset_id(message_id.saturating_add(1))
            .limit(limit)
            .await
        {
            Ok(messages) => messages,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        if !messages.iter().any(|message| message.id == message_id) {
            messages.push(target);
        }
        messages.sort_unstable_by_key(|message| message.id);
        messages.dedup_by_key(|message| message.id);
        Ok(messages
            .iter()
            .map(|message| project_message(account, message))
            .collect())
    }

    pub async fn list_pinned_messages(
        &self,
        account: &str,
        chat_id: &str,
        app: &native_host::AppHandle,
    ) -> Result<Vec<ConversationMessage>, ApiError> {
        let chat_id = validate_chat_id(chat_id)?;
        let client = self.search_client(account).await?;
        let messages = match client
            .search_messages(chat_id)
            .filter(MessagesFilter::Pinned)
            .limit(50)
            .await
        {
            Ok(messages) => messages,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        Ok(messages
            .iter()
            .map(|message| project_message(account, message))
            .collect())
    }

    pub async fn resolve_message_link(
        &self,
        account: &str,
        link: &str,
        app: &native_host::AppHandle,
    ) -> Result<ResolvedMessageLink, ApiError> {
        let parsed = parse_message_link(link)?;
        let (chat_id, message_id) = match parsed {
            ParsedMessageLink::Direct {
                chat_id,
                message_id,
            } => {
                self.require_cached_account(account)
                    .await
                    .map_err(|_| ApiError::unauthorized())?;
                (chat_id, message_id)
            }
            ParsedMessageLink::Username {
                username,
                message_id,
            } => {
                let client = self.search_client(account).await?;
                let chat_id = match client.resolve_username(username).await {
                    Ok(chat_id) => chat_id,
                    Err(error) => return Err(self.conversation_error(account, app, &error).await),
                };
                (chat_id, message_id)
            }
        };
        Ok(ResolvedMessageLink {
            chat_id: chat_id.to_string(),
            message_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_private_channel_links_into_signed_chat_ids() {
        assert_eq!(
            parse_message_link("https://t.me/c/1234567890/42").unwrap(),
            ParsedMessageLink::Direct {
                chat_id: -1001234567890,
                message_id: 42
            }
        );
    }

    #[test]
    fn parses_username_links_without_resolving_them() {
        assert_eq!(
            parse_message_link("https://t.me/Rust_Gram/2147483647").unwrap(),
            ParsedMessageLink::Username {
                username: "Rust_Gram",
                message_id: i32::MAX
            }
        );
    }

    #[test]
    fn accepts_web_link_scheme_and_domain_variants() {
        for link in [
            "http://t.me/Rust_Gram/42",
            "https://telegram.me/Rust_Gram/42",
            "http://telegram.me/Rust_Gram/42",
            "t.me/Rust_Gram/42",
            "telegram.me/Rust_Gram/42",
            "HTTPS://T.ME/Rust_Gram/42",
        ] {
            assert_eq!(
                parse_message_link(link).unwrap(),
                ParsedMessageLink::Username {
                    username: "Rust_Gram",
                    message_id: 42
                },
                "{link}"
            );
        }
    }

    #[test]
    fn ignores_web_copy_link_queries_and_fragments() {
        for (link, expected) in [
            (
                "https://t.me/Rust_Gram/42?single",
                ParsedMessageLink::Username {
                    username: "Rust_Gram",
                    message_id: 42,
                },
            ),
            (
                "https://t.me/Rust_Gram/42?comment=7#message",
                ParsedMessageLink::Username {
                    username: "Rust_Gram",
                    message_id: 42,
                },
            ),
            (
                "https://t.me/c/1234567890/42?single",
                ParsedMessageLink::Direct {
                    chat_id: -1001234567890,
                    message_id: 42,
                },
            ),
        ] {
            assert_eq!(parse_message_link(link).unwrap(), expected, "{link}");
        }
    }

    #[test]
    fn parses_direct_links_with_either_parameter_order_and_signed_ids() {
        for (link, chat_id, message_id) in [
            (
                "tg://openmessage?chat_id=-1001234567890&message_id=42",
                -1001234567890,
                42,
            ),
            ("tg://openmessage?message_id=7&chat_id=123", 123, 7),
            (
                "tg://openmessage?chat_id=-9223372036854775808&message_id=1",
                i64::MIN,
                1,
            ),
        ] {
            assert_eq!(
                parse_message_link(link).unwrap(),
                ParsedMessageLink::Direct {
                    chat_id,
                    message_id
                }
            );
        }
    }

    #[test]
    fn rejects_unrelated_urls_paths_and_ambiguous_parameters() {
        for link in [
            "",
            "https://example.com/alice/1",
            "https://t.me.evil.test/alice/1",
            "https://t.me@evil.test/alice/1",
            "https://t.me/alice",
            "https://t.me/alice/1/extra",
            "https://t.me/c/123",
            "https://t.me/c/123/1/extra",
            "https://t.me//1",
            "https://t.me/+invite/1",
            "https://t.me/a%2fb/1",
            "https://t.me/álîce/1",
            "https://t.me/alice/1/",
            "tg://resolve?domain=alice&post=1",
            "tg://openmessage?chat_id=1",
            "tg://openmessage?message_id=1",
            "tg://openmessage?chat_id=1&message_id=1&extra=2",
            "tg://openmessage?chat_id=1&chat_id=2&message_id=1",
            "tg://openmessage?chat_id=1&message_id=1&message_id=2",
            "tg://openmessage?chat_id=1&message_id=1&",
        ] {
            assert_eq!(
                parse_message_link(link).unwrap_err().code,
                "invalid_link",
                "{link}"
            );
        }
    }

    #[test]
    fn rejects_zero_negative_malformed_and_overflowing_link_ids() {
        for link in [
            "https://t.me/c/0/1",
            "https://t.me/c/-123/1",
            "https://t.me/c/abc/1",
            "https://t.me/c/99999999999999999999/1",
            "https://t.me/alice/0",
            "https://t.me/alice/-1",
            "https://t.me/alice/+1",
            "https://t.me/alice/2147483648",
            "https://t.me/alice/1.0",
            "tg://openmessage?chat_id=0&message_id=1",
            "tg://openmessage?chat_id=-0&message_id=1",
            "tg://openmessage?chat_id=+1&message_id=1",
            "tg://openmessage?chat_id=9223372036854775808&message_id=1",
            "tg://openmessage?chat_id=1&message_id=0",
            "tg://openmessage?chat_id=1&message_id=-1",
            "tg://openmessage?chat_id=1&message_id=2147483648",
        ] {
            assert_eq!(
                parse_message_link(link).unwrap_err().code,
                "invalid_link",
                "{link}"
            );
        }
    }

    #[test]
    fn validates_inclusive_search_and_context_limit_boundaries() {
        for maximum in [50, 100] {
            assert_eq!(validate_limit(1, maximum).unwrap(), 1);
            assert_eq!(
                validate_limit(maximum, maximum).unwrap(),
                usize::from(maximum)
            );
            assert_eq!(
                validate_limit(0, maximum).unwrap_err().code,
                "invalid_limit"
            );
            assert_eq!(
                validate_limit(maximum + 1, maximum).unwrap_err().code,
                "invalid_limit"
            );
        }
    }

    #[test]
    fn trims_search_queries_and_limits_unicode_characters() {
        assert_eq!(validate_query("  query\n").unwrap(), "query");
        assert_eq!(validate_query(" \t\n").unwrap_err().code, "invalid_query");
        let boundary = "é".repeat(256);
        assert_eq!(validate_query(&boundary).unwrap(), boundary);
        assert_eq!(
            validate_query(&"é".repeat(257)).unwrap_err().code,
            "invalid_query"
        );
    }
}
