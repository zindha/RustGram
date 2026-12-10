use super::cache::{ConversationCache, ConversationChange, ConversationMessage, MessageReaction};
use super::conversations::{emit_events, project_chat, project_message};
use super::{validate_chat_id, validate_text, ApiError, TelegramState};
use crate::local_data::migrations::{Migration, MigrationKind};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

pub fn migration() -> Migration {
    Migration {
        version: 11,
        description: "core_messaging_and_local_drafts",
        kind: MigrationKind::Up,
        sql: "ALTER TABLE conversation_messages ADD COLUMN reply_to_id INTEGER;
        ALTER TABLE conversation_messages ADD COLUMN quote_text TEXT;
        ALTER TABLE outbox ADD COLUMN reply_to_id INTEGER CHECK(reply_to_id>0);
        ALTER TABLE outbox_receipts ADD COLUMN reply_to_id INTEGER CHECK(reply_to_id>0);
        DROP TRIGGER outbox_immutable_payload;
        CREATE TRIGGER outbox_immutable_payload
        BEFORE UPDATE OF account_id,client_id,chat_id,text,random_id,reply_to_id ON outbox
        WHEN NEW.account_id<>OLD.account_id OR NEW.client_id<>OLD.client_id
          OR NEW.chat_id<>OLD.chat_id OR NEW.text<>OLD.text OR NEW.random_id<>OLD.random_id
          OR NEW.reply_to_id IS NOT OLD.reply_to_id
        BEGIN SELECT RAISE(ABORT,'Immutable outbox binding'); END;
        CREATE TABLE chat_drafts (
            account_id TEXT NOT NULL, chat_id TEXT NOT NULL,
            text TEXT NOT NULL CHECK(length(trim(text))>0), reply_to_id INTEGER CHECK(reply_to_id>0),
            updated_at INTEGER NOT NULL, PRIMARY KEY(account_id,chat_id)
        );",
    }
}

pub fn migrations() -> Vec<Migration> {
    vec![migration(), Migration {
        version: 12,
        description: "message_reactions_polls_and_send_options",
        kind: MigrationKind::Up,
        sql: "ALTER TABLE conversation_messages ADD COLUMN reactions TEXT;
        ALTER TABLE conversation_messages ADD COLUMN poll TEXT;
        ALTER TABLE outbox ADD COLUMN silent INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE outbox ADD COLUMN schedule_date INTEGER;
        ALTER TABLE outbox ADD COLUMN send_when_online INTEGER NOT NULL DEFAULT 0;
        DROP TRIGGER outbox_immutable_payload;
        CREATE TRIGGER outbox_immutable_payload
        BEFORE UPDATE OF account_id,client_id,chat_id,text,random_id,reply_to_id,silent,schedule_date,send_when_online ON outbox
        WHEN NEW.account_id<>OLD.account_id OR NEW.client_id<>OLD.client_id
          OR NEW.chat_id<>OLD.chat_id OR NEW.text<>OLD.text OR NEW.random_id<>OLD.random_id
          OR NEW.reply_to_id IS NOT OLD.reply_to_id OR NEW.silent<>OLD.silent
          OR NEW.schedule_date IS NOT OLD.schedule_date
          OR NEW.send_when_online<>OLD.send_when_online
        BEGIN SELECT RAISE(ABORT,'Immutable outbox binding'); END;",
    }, Migration {
        version: 13,
        description: "message_formatting_entities",
        kind: MigrationKind::Up,
        sql: "ALTER TABLE conversation_messages ADD COLUMN entities TEXT;
        ALTER TABLE outbox ADD COLUMN entities TEXT;",
    }, Migration {
        version: 14,
        description: "immutable_outbox_entities",
        kind: MigrationKind::Up,
        sql: "DROP TRIGGER outbox_immutable_payload;
        CREATE TRIGGER outbox_immutable_payload
        BEFORE UPDATE OF account_id,client_id,chat_id,text,random_id,reply_to_id,silent,schedule_date,send_when_online,entities ON outbox
        WHEN NEW.account_id<>OLD.account_id OR NEW.client_id<>OLD.client_id
          OR NEW.chat_id<>OLD.chat_id OR NEW.text<>OLD.text OR NEW.random_id<>OLD.random_id
          OR NEW.reply_to_id IS NOT OLD.reply_to_id OR NEW.silent<>OLD.silent
          OR NEW.schedule_date IS NOT OLD.schedule_date
          OR NEW.send_when_online<>OLD.send_when_online
          OR NEW.entities IS NOT OLD.entities
        BEGIN SELECT RAISE(ABORT,'Immutable outbox binding'); END;",
    }]
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ChatDraft {
    pub account_id: String,
    pub chat_id: String,
    pub text: String,
    pub reply_to_id: Option<i32>,
    pub updated_at: i64,
}

fn cache_error(_: impl std::fmt::Display) -> ApiError {
    ApiError::new(
        "cache_error",
        "RustGram could not update its local message data.",
    )
}

// The SDK's Markdown dialect uses __italic__; the composer also accepts *italic*.
// Only paired single stars outside escaped text, code, and link destinations change.
fn normalize_italic(text: &str) -> std::borrow::Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut output = String::new();
    let (mut at, mut copied, mut opening) = (0, 0, None);
    let mut link_label = false;
    while at < text.len() {
        let rest = &text[at..];
        if bytes[at] == b'\\' && bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation) {
            at += 2;
            continue;
        }
        if bytes[at] == b'`' {
            let fenced = rest
                .strip_prefix("```")
                .and_then(|body| body.find("```"))
                .map(|end| end + 6);
            if let Some(length) = fenced.or_else(|| rest[1..].find('`').map(|end| end + 2)) {
                at += length;
                continue;
            }
        }
        if bytes[at] == b'[' {
            link_label = true;
        } else if bytes[at] == b']' && link_label {
            link_label = false;
            if bytes.get(at + 1) == Some(&b'(') {
                let mut end = at + 2;
                while end < text.len() {
                    match bytes[end] {
                        b'\\'
                            if bytes
                                .get(end + 1)
                                .is_some_and(|byte| (1..=126).contains(byte)) =>
                        {
                            end += 2
                        }
                        b')' => break,
                        _ => end += 1,
                    }
                }
                if end < text.len() {
                    at = end + 1;
                    continue;
                }
            }
        }
        if rest.starts_with("**") {
            at += 2;
            continue;
        }
        if bytes[at] == b'*' {
            if let Some(start) = opening {
                if text[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_whitespace())
                {
                    if output.is_empty() {
                        output.reserve(text.len());
                    }
                    output.push_str(&text[copied..start]);
                    output.push_str("__");
                    output.push_str(&text[start + 1..at]);
                    output.push_str("__");
                    copied = at + 1;
                    opening = None;
                }
            } else if rest[1..].chars().next().is_some_and(|c| !c.is_whitespace()) {
                opening = Some(at);
            }
        }
        at += rest.chars().next().unwrap().len_utf8();
    }
    if copied == 0 {
        std::borrow::Cow::Borrowed(text)
    } else {
        output.push_str(&text[copied..]);
        std::borrow::Cow::Owned(output)
    }
}

pub(super) fn parse_text(
    text: &str,
    format: Option<&str>,
) -> Result<vaegram::types::Text, ApiError> {
    let text = match format.unwrap_or("plain") {
        "plain" => vaegram::types::Text::new().plain(text),
        "markdown" => vaegram::types::Text::from_markdown(&normalize_italic(text)),
        _ => {
            return Err(ApiError::new(
                "invalid_format",
                "Choose plain or markdown message formatting.",
            ))
        }
    };
    validate_text(text.as_str())?;
    Ok(text)
}

fn parse_caption(text: &str, format: Option<&str>) -> Result<vaegram::types::Text, ApiError> {
    let parsed = match format.unwrap_or("plain") {
        "plain" => vaegram::types::Text::new().plain(text),
        "markdown" => vaegram::types::Text::from_markdown(&normalize_italic(text)),
        _ => {
            return Err(ApiError::new(
                "invalid_format",
                "Choose plain or markdown caption formatting.",
            ))
        }
    };
    if parsed.as_str().encode_utf16().count() > 1024 {
        return Err(ApiError::new(
            "message_too_long",
            "Media captions can contain at most 1024 UTF-16 units.",
        ));
    }
    Ok(parsed)
}

pub(super) fn project_entities(
    entities: &[vaegram::types::MessageEntity],
) -> Vec<super::cache::MessageEntityView> {
    use vaegram::enums::MessageEntityType as Kind;
    entities
        .iter()
        .filter_map(|entity| {
            let kind = match entity.kind {
                Kind::Bold => "bold",
                Kind::Italic => "italic",
                Kind::Underline => "underline",
                Kind::Strikethrough => "strikethrough",
                Kind::Spoiler => "spoiler",
                Kind::Code => "code",
                Kind::Pre => "pre",
                Kind::Blockquote => "blockquote",
                Kind::ExpandableBlockquote => "expandable_blockquote",
                Kind::TextLink => "text_link",
                _ => return None,
            };
            Some(super::cache::MessageEntityView {
                kind: kind.into(),
                offset: entity.offset,
                length: entity.length,
                url: entity.url.clone(),
                language: entity.language.clone(),
            })
        })
        .collect()
}

pub(super) fn validate_reply(id: Option<i32>) -> Result<(), ApiError> {
    if id.is_some_and(|id| id <= 0) {
        return Err(ApiError::new("invalid_message", "Select a valid message."));
    }
    Ok(())
}

impl ConversationCache {
    pub async fn list_drafts(&self, account: &str) -> Result<Vec<ChatDraft>, ApiError> {
        sqlx::query_as(
            "SELECT * FROM chat_drafts WHERE account_id=? ORDER BY updated_at DESC,chat_id",
        )
        .bind(account)
        .fetch_all(&self.pool)
        .await
        .map_err(cache_error)
    }

    pub async fn save_draft(
        &self,
        account: &str,
        chat: &str,
        text: &str,
        reply_to_id: Option<i32>,
        updated_at: i64,
    ) -> Result<Option<ChatDraft>, ApiError> {
        validate_chat_id(chat)?;
        validate_reply(reply_to_id)?;
        if text.encode_utf16().count() > 4096 {
            return Err(ApiError::new(
                "invalid_text",
                "Drafts can contain at most 4096 characters.",
            ));
        }
        if text.trim().is_empty() {
            self.delete_draft(account, chat).await?;
            return Ok(None);
        }
        sqlx::query_as("INSERT INTO chat_drafts(account_id,chat_id,text,reply_to_id,updated_at) VALUES(?,?,?,?,?)
            ON CONFLICT(account_id,chat_id) DO UPDATE SET text=excluded.text,reply_to_id=excluded.reply_to_id,updated_at=excluded.updated_at RETURNING *")
            .bind(account).bind(chat).bind(text).bind(reply_to_id).bind(updated_at)
            .fetch_one(&self.pool).await.map(Some).map_err(cache_error)
    }

    pub async fn delete_draft(&self, account: &str, chat: &str) -> Result<(), ApiError> {
        sqlx::query("DELETE FROM chat_drafts WHERE account_id=? AND chat_id=?")
            .bind(account)
            .bind(chat)
            .execute(&self.pool)
            .await
            .map_err(cache_error)?;
        Ok(())
    }
}

impl TelegramState {
    async fn messaging_client(&self, account: &str) -> Result<vaegram::Client, ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        let client = self.sync_client(account).await?;
        if !client.is_connected() {
            return Err(ApiError::new(
                "connection_error",
                "Reconnect to Telegram before changing messages.",
            ));
        }
        Ok(client)
    }

    pub async fn edit_message(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        text: &str,
        format: Option<&str>,
        app: &native_host::AppHandle,
    ) -> Result<ConversationMessage, ApiError> {
        let chat_id = validate_chat_id(chat)?;
        validate_reply(Some(message_id))?;
        let client = self.messaging_client(account).await?;
        let original = super::actions::load_message(&client, chat_id, message_id)
            .await
            .map_err(|_| {
                ApiError::new(
                    "invalid_message",
                    "Could not load this message for editing. Refresh and try again.",
                )
            })?;
        let caption = matches!(
            original.media.as_ref(),
            Some(
                vaegram::types::Media::Photo(_)
                    | vaegram::types::Media::Document(_)
                    | vaegram::types::Media::Video(_)
                    | vaegram::types::Media::Audio(_)
                    | vaegram::types::Media::Animation(_)
            )
        );
        let text = if caption {
            parse_caption(text, format)?
        } else {
            parse_text(text, format)?
        };
        let message = if caption {
            client.edit_message_caption(chat_id, message_id, text).await
        } else {
            client.edit_message_text(chat_id, message_id, text).await
        };
        let message = match message {
            Ok(message) => message,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        let projected = project_message(account, &message);
        let events = self
            .cache
            .apply_live_message(
                account,
                project_chat(account, &message.chat),
                projected.clone(),
                false,
            )
            .await
            .map_err(cache_error)?;
        let stored = events.iter().find_map(|event| match &event.change {
            ConversationChange::Messages { messages, .. } => {
                messages.iter().find(|row| row.id == message_id).cloned()
            }
            _ => None,
        });
        emit_events(app, events);
        if let Some(stored) = stored {
            return Ok(stored);
        }
        // The live update may have won the race. Only return an actually stored identical row.
        let stored = self
            .cache
            .message(account, chat, message_id)
            .await
            .map_err(cache_error)?;
        stored
            .filter(|row| {
                row.text == projected.text
                    && row.entities == projected.entities
                    && row.edit_date == projected.edit_date
                    && row.reply_to_id == projected.reply_to_id
                    && row.quote_text == projected.quote_text
            })
            .ok_or_else(|| {
                ApiError::new(
                    "cache_error",
                    "The edited message is no longer available in local history.",
                )
            })
    }

    pub async fn set_message_reaction(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        emoji: &str,
        active: bool,
        app: &native_host::AppHandle,
    ) -> Result<ConversationMessage, ApiError> {
        let chat_id = validate_chat_id(chat)?;
        validate_reply(Some(message_id))?;
        if emoji.trim().is_empty() || emoji.encode_utf16().count() > 32 {
            return Err(ApiError::new(
                "invalid_reaction",
                "Choose a valid reaction emoji.",
            ));
        }
        let client = self.messaging_client(account).await?;
        let cached = self
            .cache
            .message(account, chat, message_id)
            .await
            .map_err(cache_error)?
            .ok_or_else(|| {
                ApiError::new(
                    "invalid_message",
                    "Refresh this message before reacting to it.",
                )
            })?;
        let mut request = client.send_reaction(chat_id, message_id);
        if active {
            request = request.reaction(emoji);
        }
        if let Err(error) = request.await {
            return Err(self.conversation_error(account, app, &error).await);
        }
        let mut reactions = cached.reactions.clone();
        for reaction in &mut reactions {
            if reaction.chosen {
                reaction.count -= 1;
                reaction.chosen = false;
            }
        }
        reactions.retain(|reaction| reaction.count > 0);
        if active {
            if let Some(reaction) = reactions
                .iter_mut()
                .find(|reaction| reaction.emoji == emoji)
            {
                reaction.count += 1;
                reaction.chosen = true;
            } else {
                reactions.push(MessageReaction {
                    emoji: emoji.into(),
                    count: 1,
                    chosen: true,
                });
            }
        }
        let events = self
            .cache
            .apply_reactions(account, chat, message_id, reactions)
            .await
            .map_err(cache_error)?;
        let updated = events.iter().find_map(|event| match &event.change {
            ConversationChange::Messages { messages, .. } => {
                messages.iter().find(|row| row.id == message_id).cloned()
            }
            _ => None,
        });
        emit_events(app, events);
        Ok(updated.unwrap_or(cached))
    }

    pub async fn delete_message(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        for_everyone: bool,
        app: &native_host::AppHandle,
    ) -> Result<(), ApiError> {
        let chat_id = validate_chat_id(chat)?;
        validate_reply(Some(message_id))?;
        self.require_cached_account(account)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        if for_everyone {
            let client = self.messaging_client(account).await?;
            if let Err(error) = client.delete_messages(chat_id, &[message_id]).await {
                return Err(self.conversation_error(account, app, &error).await);
            }
        }
        emit_events(
            app,
            self.cache
                .delete_messages(account, Some(chat), &[message_id])
                .await
                .map_err(cache_error)?,
        );
        Ok(())
    }

    pub async fn get_pinned_message(
        &self,
        account: &str,
        chat: &str,
        app: &native_host::AppHandle,
    ) -> Result<Option<ConversationMessage>, ApiError> {
        let chat_id = validate_chat_id(chat)?;
        let client = self.messaging_client(account).await?;
        match client.get_pinned_message(chat_id).await {
            Ok(message) => Ok(message.map(|message| project_message(account, &message))),
            Err(error) => Err(self.conversation_error(account, app, &error).await),
        }
    }

    pub async fn set_message_pinned(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        pinned: bool,
        app: &native_host::AppHandle,
    ) -> Result<(), ApiError> {
        let chat_id = validate_chat_id(chat)?;
        validate_reply(Some(message_id))?;
        let client = self.messaging_client(account).await?;
        let result = if pinned {
            client.pin_chat_message(chat_id, message_id).await
        } else {
            client.unpin_chat_message(chat_id, message_id).await
        };
        if let Err(error) = result {
            return Err(self.conversation_error(account, app, &error).await);
        }
        Ok(())
    }

    pub async fn list_drafts(&self, account: &str) -> Result<Vec<ChatDraft>, ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        self.cache.list_drafts(account).await
    }

    pub async fn save_draft(
        &self,
        account: &str,
        chat: &str,
        text: &str,
        reply_to_id: Option<i32>,
    ) -> Result<Option<ChatDraft>, ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        let chat = validate_chat_id(chat)?.to_string();
        self.cache
            .save_draft(account, &chat, text, reply_to_id, crate::local_data::now())
            .await
    }

    pub async fn delete_draft(&self, account: &str, chat: &str) -> Result<(), ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        let chat = validate_chat_id(chat)?.to_string();
        self.cache.delete_draft(account, &chat).await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn markdown_format_strips_markers_and_keeps_utf16_entities() {
        let text = super::parse_text(
            "😀 **bold** *italic* `code` ||secret|| [link](https://example.com)",
            Some("markdown"),
        )
        .unwrap();
        assert_eq!(text.as_str(), "😀 bold italic code secret link");
        let entities = super::project_entities(&text.entities());
        assert_eq!(
            entities
                .iter()
                .map(|entity| entity.kind.as_str())
                .collect::<Vec<_>>(),
            vec!["bold", "italic", "code", "spoiler", "text_link"]
        );
        assert_eq!((entities[0].offset, entities[0].length), (3, 4));
        assert_eq!(entities[4].url.as_deref(), Some("https://example.com"));
    }

    #[test]
    fn markdown_italic_adapter_preserves_literal_stars_and_bold() {
        let input = "\\*escaped\\* `*inline*` ```rust\n*fenced*\n``` [*label*](https://example.com/*path*) **bold** *italic* and *unpaired";
        let normalized = super::normalize_italic(input);
        assert_eq!(normalized, "\\*escaped\\* `*inline*` ```rust\n*fenced*\n``` [__label__](https://example.com/*path*) **bold** __italic__ and *unpaired");
        let text = super::parse_text(input, Some("markdown")).unwrap();
        assert_eq!(
            text.as_str(),
            "*escaped* *inline* *fenced* label bold italic and *unpaired"
        );
        let entities = super::project_entities(&text.entities());
        assert_eq!(
            entities
                .iter()
                .filter(|entity| entity.kind == "italic")
                .count(),
            2
        );
        assert!(entities
            .iter()
            .any(|entity| entity.url.as_deref() == Some("https://example.com/*path*")));
        assert!(matches!(
            super::normalize_italic("**bold** `*code*`"),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(
            super::parse_text("*plain*", Some("plain"))
                .unwrap()
                .as_str(),
            "*plain*"
        );
    }

    #[test]
    fn plain_format_preserves_markers_and_validates_parsed_length() {
        let text = super::parse_text("**plain**", None).unwrap();
        assert_eq!(text.as_str(), "**plain**");
        assert!(text.entities().is_empty());
        assert!(super::parse_text("body", Some("html")).is_err());
        assert!(super::parse_text(&format!("**{}**", "a".repeat(4096)), Some("markdown")).is_ok());
        assert!(super::parse_text(&"😀".repeat(2049), Some("markdown")).is_err());
    }

    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn cache() -> ConversationCache {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        ConversationCache::new(pool)
    }

    #[tokio::test]
    async fn formatting_v12_upgrade_defaults_and_legacy_inserts() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations().into_iter().filter(|m| m.version <= 12) {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,has_document,date,revision) VALUES('a','7',1,'old',0,0,1,1)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO outbox(account_id,client_id,chat_id,text,random_id,created_at,updated_at) VALUES('a','old','7','old',42,1,1)").execute(&pool).await.unwrap();
        for migration in crate::migrations().into_iter().filter(|m| m.version > 12) {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,has_document,date,revision) VALUES('a','7',2,'legacy insert',0,0,1,1)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO outbox(account_id,client_id,chat_id,text,random_id,created_at,updated_at) VALUES('a','legacy','7','legacy insert',43,1,1)").execute(&pool).await.unwrap();
        let cache = ConversationCache::new(pool.clone());
        let store = super::super::outbox::OutboxStore::new(pool);
        for (id, client_id) in [(1, "old"), (2, "legacy")] {
            assert!(cache
                .message("a", "7", id)
                .await
                .unwrap()
                .unwrap()
                .entities
                .is_empty());
            assert!(store
                .get("a", client_id)
                .await
                .unwrap()
                .unwrap()
                .item
                .entities
                .is_empty());
        }
    }

    #[tokio::test]
    async fn formatting_entities_round_trip_and_format_only_edits_are_persisted() {
        let cache = cache().await;
        sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,has_document,date,revision) VALUES('a','7',1,'bold link',1,0,1,1)").execute(&cache.pool).await.unwrap();
        sqlx::query("INSERT INTO conversation_chats(account_id,id,title,unread_count,read_inbox_max_id,read_outbox_max_id,last_message_id,last_message_date,revision) VALUES('a','7','Chat',0,0,0,0,0,0)").execute(&cache.pool).await.unwrap();
        let text = parse_text("**bold** [link](https://example.com)", Some("markdown")).unwrap();
        let entities = project_entities(&text.entities());
        let store = super::super::outbox::OutboxStore::new(cache.pool.clone());
        let options = super::super::outbox::store::SendOptions::default();
        let queued = store
            .enqueue_with_options(
                "a",
                "formatting",
                "7",
                text.as_str(),
                42,
                1,
                None,
                options,
                &entities,
            )
            .await
            .unwrap();
        assert_eq!(queued.entities, entities);
        assert_eq!(
            store
                .get("a", "formatting")
                .await
                .unwrap()
                .unwrap()
                .item
                .entities,
            entities
        );
        assert_eq!(
            store
                .enqueue_with_options(
                    "a",
                    "formatting",
                    "7",
                    text.as_str(),
                    43,
                    2,
                    None,
                    options,
                    &entities
                )
                .await
                .unwrap(),
            queued
        );
        assert!(store
            .enqueue_with_options(
                "a",
                "formatting",
                "7",
                "changed",
                43,
                2,
                None,
                options,
                &entities
            )
            .await
            .is_err());
        assert!(store
            .enqueue_with_options(
                "a",
                "formatting",
                "7",
                text.as_str(),
                43,
                2,
                None,
                options,
                &[]
            )
            .await
            .is_err());
        let mut message = cache.message("a", "7", 1).await.unwrap().unwrap();
        message.entities = entities.clone();
        let chat = cache.chat("a", "7").await.unwrap().unwrap();
        assert!(!cache
            .apply_live_message("a", chat.clone(), message.clone(), false)
            .await
            .unwrap()
            .is_empty());
        let formatted = cache.message("a", "7", 1).await.unwrap().unwrap();
        assert_eq!(formatted.entities, entities);
        assert!(cache
            .apply_live_message("a", chat.clone(), formatted, false)
            .await
            .unwrap()
            .is_empty());
        message.entities.clear();
        cache
            .apply_live_message("a", chat, message, false)
            .await
            .unwrap();
        assert!(cache
            .message("a", "7", 1)
            .await
            .unwrap()
            .unwrap()
            .entities
            .is_empty());
    }

    #[test]
    fn formatting_projection_preserves_languages_and_supported_kinds_only() {
        use vaegram::enums::MessageEntityType as Kind;
        use vaegram::types::MessageEntity;
        let entities = project_entities(&[
            MessageEntity::new(Kind::Pre, 2, 7).language("rust"),
            MessageEntity::new(Kind::ExpandableBlockquote, 10, 4),
            MessageEntity::new(Kind::Mention, 15, 5),
        ]);
        assert_eq!(entities.len(), 2);
        assert_eq!(
            (
                entities[0].kind.as_str(),
                entities[0].offset,
                entities[0].length,
                entities[0].language.as_deref()
            ),
            ("pre", 2, 7, Some("rust"))
        );
        assert_eq!(entities[1].kind, "expandable_blockquote");
    }

    #[test]
    fn captions_allow_removal_and_validate_formatted_utf16_length() {
        assert_eq!(parse_caption("", Some("plain")).unwrap().as_str(), "");
        assert_eq!(
            parse_caption("**caption**", Some("markdown"))
                .unwrap()
                .as_str(),
            "caption"
        );
        assert!(parse_caption(&"😀".repeat(512), None).is_ok());
        assert_eq!(
            parse_caption(&"😀".repeat(513), None).unwrap_err().code,
            "message_too_long"
        );
        assert_eq!(
            parse_caption("x", Some("html")).unwrap_err().code,
            "invalid_format"
        );
    }
    #[tokio::test]
    async fn phase3_v11_upgrade_adds_send_defaults_and_nullable_extras() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations().into_iter().filter(|m| m.version <= 11) {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,has_document,date,revision) VALUES('a','7',1,'old',0,0,1,1)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO outbox(account_id,client_id,chat_id,text,random_id,created_at,updated_at) VALUES('a','old','7','old',42,1,1)").execute(&pool).await.unwrap();
        for migration in crate::migrations().into_iter().filter(|m| m.version > 11) {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        let options: (bool, Option<i64>, bool) =
            sqlx::query_as("SELECT silent,schedule_date,send_when_online FROM outbox")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(options, (false, None, false));
        let extras: (Option<String>, Option<String>) =
            sqlx::query_as("SELECT reactions,poll FROM conversation_messages")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(extras, (None, None));
    }

    #[tokio::test]
    async fn upgrade_preserves_existing_rows_and_adds_nullable_reply_columns() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations()
            .into_iter()
            .filter(|migration| migration.version <= 10)
        {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,has_document,date,revision) VALUES('a','7',1,'old',0,0,1,1)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO outbox(account_id,client_id,chat_id,text,random_id,created_at,updated_at) VALUES('a','old','7','old',42,1,1)").execute(&pool).await.unwrap();
        for migration in crate::migrations()
            .into_iter()
            .filter(|migration| migration.version > 10)
        {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        let message = ConversationCache::new(pool.clone())
            .message("a", "7", 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(message.text, "old");
        assert_eq!(message.reply_to_id, None);
        assert_eq!(message.quote_text, None);
        let outbox = super::super::outbox::OutboxStore::new(pool)
            .get("a", "old")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outbox.item.reply_to_id, None);
    }

    #[tokio::test]
    async fn draft_validation_counts_utf16_and_rejects_nonpositive_reply_ids() {
        let cache = cache().await;
        assert!(cache
            .save_draft("a", "7", "body", Some(0), 1)
            .await
            .is_err());
        assert!(cache
            .save_draft("a", "7", "body", Some(-1), 1)
            .await
            .is_err());
        assert!(cache
            .save_draft("a", "7", &"\u{1F600}".repeat(2049), None, 1)
            .await
            .is_err());
        let text = "\u{1F600}".repeat(2048);
        assert_eq!(
            cache
                .save_draft("a", "7", &text, Some(i32::MAX), 1)
                .await
                .unwrap()
                .unwrap()
                .text,
            text
        );
        cache.delete_draft("a", "7").await.unwrap();
        assert!(cache.list_drafts("a").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn live_reply_updates_are_not_deduplicated_and_tombstones_block_recreation() {
        let cache = cache().await;
        sqlx::query("INSERT INTO conversation_chats(account_id,id,title,unread_count,read_inbox_max_id,read_outbox_max_id,last_message_id,last_message_date,revision) VALUES('a','7','Chat',0,0,0,0,0,0)")
            .execute(&cache.pool)
            .await
            .unwrap();
        let chat = cache.chat("a", "7").await.unwrap().unwrap();
        let mut message = ConversationMessage {
            account_id: "a".into(),
            chat_id: "7".into(),
            id: 10,
            text: "reply".into(),
            entities: Vec::new(),
            outgoing: true,
            document_name: None,
            has_document: false,
            date: 1,
            edit_date: None,
            revision: 0,
            reply_to_id: Some(9),
            quote_text: Some("quoted".into()),
            reactions: Vec::new(),
            poll: None,
            inline_keyboard: Vec::new(),
        };
        cache
            .apply_live_message("a", chat.clone(), message.clone(), false)
            .await
            .unwrap();
        let first = cache.message("a", "7", 10).await.unwrap().unwrap();
        assert_eq!(first.reply_to_id, Some(9));
        assert_eq!(first.quote_text.as_deref(), Some("quoted"));
        message.reply_to_id = Some(8);
        message.quote_text = Some("changed quote".into());
        let events = cache
            .apply_live_message("a", chat.clone(), message.clone(), false)
            .await
            .unwrap();
        let stored = cache.message("a", "7", 10).await.unwrap().unwrap();
        assert!(stored.revision > first.revision);
        assert_eq!(stored.reply_to_id, Some(8));
        assert_eq!(stored.quote_text.as_deref(), Some("changed quote"));
        assert!(events.iter().any(|event| matches!(&event.change, ConversationChange::Messages { messages, .. } if messages[0] == stored)));
        cache.delete_messages("a", Some("7"), &[10]).await.unwrap();
        assert!(cache
            .apply_live_message("a", chat, message, false)
            .await
            .unwrap()
            .is_empty());
        assert!(cache.message("a", "7", 10).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn drafts_replace_reply_and_text_without_crossing_accounts_and_empty_deletes() {
        let cache = cache().await;
        cache
            .save_draft("a", "7", "first", Some(12), 1)
            .await
            .unwrap();
        cache.save_draft("b", "7", "other", None, 2).await.unwrap();
        let updated = cache
            .save_draft("a", "7", "replacement", Some(13), 3)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.text, "replacement");
        assert_eq!(updated.reply_to_id, Some(13));
        assert_eq!(updated.updated_at, 3);
        assert_eq!(cache.list_drafts("a").await.unwrap(), vec![updated]);
        assert!(cache
            .save_draft("a", "7", " \n", None, 4)
            .await
            .unwrap()
            .is_none());
        assert!(cache.list_drafts("a").await.unwrap().is_empty());
        assert_eq!(cache.list_drafts("b").await.unwrap()[0].text, "other");
    }

    #[tokio::test]
    async fn reply_binding_survives_queue_and_receipt_compaction() {
        let cache = cache().await;
        let store = super::super::outbox::OutboxStore::new(cache.pool.clone());
        let item = store
            .enqueue("a", "intent", "7", "body", 42, 1, Some(9))
            .await
            .unwrap();
        assert_eq!(item.reply_to_id, Some(9));
        assert!(store
            .enqueue("a", "intent", "7", "body", 43, 2, None)
            .await
            .unwrap_err()
            .contains("bound"));
        assert!(sqlx::query("UPDATE outbox SET reply_to_id=10")
            .execute(&cache.pool)
            .await
            .is_err());
        assert!(sqlx::query("UPDATE outbox SET reply_to_id=NULL")
            .execute(&cache.pool)
            .await
            .is_err());
        store.cancel("a", "intent", 2).await.unwrap();
        crate::local_data::retention::clear(&cache.pool, "a", 3)
            .await
            .unwrap();
        assert!(store
            .enqueue("a", "intent", "7", "body", 44, 4, None)
            .await
            .unwrap_err()
            .contains("bound"));
        assert!(store
            .enqueue("a", "intent", "7", "body", 44, 4, Some(9))
            .await
            .unwrap_err()
            .contains("completed"));
    }
}
