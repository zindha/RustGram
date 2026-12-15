use crate::local_data::{
    migrations::{Migration, MigrationKind},
    retention,
};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqliteRow;
use sqlx::{FromRow, Row, Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::collections::{BTreeMap, HashSet};

pub const PAGE_SIZE: usize = 50;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct CachedAccount {
    pub id: String,
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ConversationChat {
    pub account_id: String,
    pub id: String,
    pub title: String,
    pub unread_count: i32,
    pub read_inbox_max_id: i32,
    pub read_outbox_max_id: i32,
    pub last_message_id: i32,
    pub last_message_date: i64,
    pub revision: i64,
    pub chat_type: String,
    pub is_pinned: bool,
    pub is_archived: bool,
    pub is_muted: bool,
    pub is_favorite: bool,
    pub is_admin: bool,
    pub is_creator: bool,
    pub mute_until: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageReaction {
    pub emoji: String,
    pub count: i32,
    pub chosen: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessagePollOption {
    pub text: String,
    pub votes: i32,
    pub correct: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InlineKeyboardButtonView {
    pub text: String,
    pub action: String,
    pub value: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessagePoll {
    pub id: i64,
    pub question: String,
    pub options: Vec<MessagePollOption>,
    pub total_voters: i32,
    pub closed: bool,
    pub anonymous: bool,
    pub multiple: bool,
    pub quiz: bool,
    pub correct_option_ids: Vec<i32>,
    pub explanation: Option<String>,
    /// Options this account voted for. The SDK's Poll carries no chosen
    /// state, so this is recorded locally when a vote succeeds here.
    #[serde(default)]
    pub chosen_option_ids: Vec<i32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageWebPage {
    pub url: String,
    pub display_url: String,
    pub site_name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageLocation {
    pub latitude: String,
    pub longitude: String,
    pub live_period: Option<i32>,
    pub title: Option<String>,
    pub address: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageContact {
    pub phone_number: String,
    pub first_name: String,
    pub last_name: Option<String>,
    pub user_id: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageChecklistTask {
    pub id: i32,
    pub text: String,
    pub done: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessagePaidMedia {
    pub stars: i64,
    pub purchased: bool,
    pub kind: String,
    pub preview_b64: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageChecklist {
    pub title: String,
    pub others_can_add: bool,
    pub others_can_mark: bool,
    pub tasks: Vec<MessageChecklistTask>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageEntityView {
    pub kind: String,
    pub offset: i32,
    pub length: i32,
    pub url: Option<String>,
    pub language: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMessage {
    pub account_id: String,
    pub id: i32,
    pub chat_id: String,
    pub text: String,
    #[serde(default)]
    pub entities: Vec<MessageEntityView>,
    pub outgoing: bool,
    pub document_name: Option<String>,
    pub has_document: bool,
    pub date: i64,
    pub edit_date: Option<i64>,
    pub revision: i64,
    pub reply_to_id: Option<i32>,
    pub quote_text: Option<String>,
    pub reactions: Vec<MessageReaction>,
    pub poll: Option<MessagePoll>,
    #[serde(default)]
    pub inline_keyboard: Vec<Vec<InlineKeyboardButtonView>>,
    #[serde(default)]
    pub webpage: Option<MessageWebPage>,
    #[serde(default)]
    pub location: Option<MessageLocation>,
    #[serde(default)]
    pub contact: Option<MessageContact>,
    #[serde(default)]
    pub checklist: Option<MessageChecklist>,
    #[serde(default)]
    pub deleted_local: bool,
    #[serde(default)]
    pub edit_history: Vec<String>,
    #[serde(default)]
    pub paid_media: Option<MessagePaidMedia>,
}

impl<'r> FromRow<'r, SqliteRow> for ConversationMessage {
    fn from_row(row: &'r SqliteRow) -> Result<Self, sqlx::Error> {
        let reactions = row
            .try_get::<Option<String>, _>("reactions")?
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default();
        let poll = row
            .try_get::<Option<String>, _>("poll")?
            .and_then(|value| serde_json::from_str(&value).ok());
        let inline_keyboard = row
            .try_get::<Option<String>, _>("inline_keyboard")?
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default();
        let webpage = row
            .try_get::<Option<String>, _>("webpage")?
            .and_then(|value| serde_json::from_str(&value).ok());
        let location = row
            .try_get::<Option<String>, _>("location")?
            .and_then(|value| serde_json::from_str(&value).ok());
        let contact = row
            .try_get::<Option<String>, _>("contact")?
            .and_then(|value| serde_json::from_str(&value).ok());
        let checklist = row
            .try_get::<Option<String>, _>("checklist")?
            .and_then(|value| serde_json::from_str(&value).ok());
        let deleted_local = row.try_get::<i64, _>("deleted_local").map(|v| v != 0)?;
        let edit_history = row
            .try_get::<Option<String>, _>("edit_history")?
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default();
        let paid_media = row
            .try_get::<Option<String>, _>("paid_media")?
            .and_then(|value| serde_json::from_str(&value).ok());
        Ok(Self {
            account_id: row.try_get("account_id")?,
            id: row.try_get("id")?,
            chat_id: row.try_get("chat_id")?,
            text: row.try_get("text")?,
            entities: row
                .try_get::<Option<String>, _>("entities")?
                .and_then(|value| serde_json::from_str(&value).ok())
                .unwrap_or_default(),
            outgoing: row.try_get("outgoing")?,
            document_name: row.try_get("document_name")?,
            has_document: row.try_get("has_document")?,
            date: row.try_get("date")?,
            edit_date: row.try_get("edit_date")?,
            revision: row.try_get("revision")?,
            reply_to_id: row.try_get("reply_to_id")?,
            quote_text: row.try_get("quote_text")?,
            reactions,
            poll,
            inline_keyboard,
            webpage,
            location,
            contact,
            checklist,
            deleted_local,
            edit_history,
            paid_media,
        })
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PageSource {
    Cache,
    Server,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessagePage {
    pub account_id: String,
    pub chat_id: String,
    pub messages: Vec<ConversationMessage>,
    pub next_before_id: Option<i32>,
    pub has_more: bool,
    pub revision: i64,
    pub source: PageSource,
    pub deleted_ids: Vec<i32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationEvent {
    pub account_id: String,
    pub revision: i64,
    pub change: ConversationChange,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ConversationChange {
    Chats {
        chats: Vec<ConversationChat>,
    },
    Messages {
        chat_id: String,
        messages: Vec<ConversationMessage>,
        chat: ConversationChat,
        #[serde(default)]
        notify: bool,
    },
    Deleted {
        chat_id: String,
        message_ids: Vec<i32>,
        chat: Option<ConversationChat>,
    },
    Read {
        chat: ConversationChat,
    },
    Connection {
        state: ConnectionState,
        detail: Option<String>,
    },
    Resync {
        chat_id: Option<String>,
    },
    Outbox {
        items: Vec<super::outbox::OutboxItem>,
    },
    LocalDataCleared {
        removed_client_ids: Vec<String>,
        cutoff: Option<i64>,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Connecting,
    Online,
    Offline,
    AuthenticationRequired,
    Error,
}

pub fn migrations() -> Vec<Migration> {
    vec![
        Migration {
            version: 5,
            description: "account_conversation_cache",
            kind: MigrationKind::Up,
            sql: "CREATE TABLE IF NOT EXISTS conversation_state (
            account_id TEXT PRIMARY KEY, revision INTEGER NOT NULL DEFAULT 0,
            needs_login INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS conversation_chats (
            account_id TEXT NOT NULL, id TEXT NOT NULL, title TEXT NOT NULL,
            unread_count INTEGER NOT NULL, read_inbox_max_id INTEGER NOT NULL,
            read_outbox_max_id INTEGER NOT NULL, last_message_id INTEGER NOT NULL,
            last_message_date INTEGER NOT NULL, revision INTEGER NOT NULL,
            PRIMARY KEY(account_id,id)
        );
        CREATE INDEX IF NOT EXISTS conversation_chat_activity
            ON conversation_chats(account_id,last_message_date DESC,id);
        CREATE TABLE IF NOT EXISTS conversation_messages (
            account_id TEXT NOT NULL, chat_id TEXT NOT NULL, id INTEGER NOT NULL,
            text TEXT NOT NULL, outgoing INTEGER NOT NULL, document_name TEXT,
            has_document INTEGER NOT NULL, date INTEGER NOT NULL, edit_date INTEGER,
            revision INTEGER NOT NULL, PRIMARY KEY(account_id,chat_id,id)
        );
        CREATE TABLE IF NOT EXISTS conversation_tombstones (
            account_id TEXT NOT NULL, chat_id TEXT NOT NULL, id INTEGER NOT NULL,
            permanent INTEGER NOT NULL, revision INTEGER NOT NULL,
            PRIMARY KEY(account_id,chat_id,id)
        );",
        },
        Migration {
            version: 20,
            description: "message_inline_keyboard",
            kind: MigrationKind::Up,
            sql: "ALTER TABLE conversation_messages ADD COLUMN inline_keyboard TEXT;",
        },
    ]
}

fn database_error(error: sqlx::Error) -> String {
    eprintln!("Conversation cache database error: {error}");
    "Unable to access the conversation cache".into()
}

fn non_channel(chat: &str) -> bool {
    chat.parse::<i64>().is_ok_and(|id| id > -1_000_000_000_000)
}

#[derive(Clone)]
pub struct ConversationCache {
    pub(super) pool: SqlitePool,
}

impl ConversationCache {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn register_account(
        &self,
        id: &str,
        phone: Option<&str>,
        display_name: Option<&str>,
    ) -> Result<(), String> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        sqlx::query(
            "INSERT INTO accounts(id,phone,display_name,created_at) VALUES(?,?,?,unixepoch())
            ON CONFLICT(id) DO UPDATE SET phone=COALESCE(NULLIF(excluded.phone,''),accounts.phone),
            display_name=COALESCE(excluded.display_name,accounts.display_name)",
        )
        .bind(id)
        .bind(phone.filter(|v| !v.is_empty()).unwrap_or(""))
        .bind(display_name.filter(|v| !v.is_empty()))
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        sqlx::query("INSERT INTO conversation_state(account_id) VALUES(?) ON CONFLICT(account_id) DO UPDATE SET needs_login=0")
            .bind(id).execute(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)
    }

    pub async fn account(&self, id: &str) -> Result<Option<CachedAccount>, String> {
        sqlx::query_as("SELECT a.id,NULLIF(a.display_name,'') AS display_name FROM accounts a
            LEFT JOIN conversation_state s ON s.account_id=a.id WHERE a.id=? AND COALESCE(s.needs_login,0)=0")
            .bind(id).fetch_optional(&self.pool).await.map_err(database_error)
    }

    pub async fn mark_needs_login(&self, id: &str) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO conversation_state(account_id,needs_login) VALUES(?,1)
            ON CONFLICT(account_id) DO UPDATE SET needs_login=1",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(database_error)?;
        Ok(())
    }

    pub async fn revision(&self, account: &str) -> Result<i64, String> {
        let mut connection = self.pool.acquire().await.map_err(database_error)?;
        read_revision(&mut connection, account).await
    }

    pub async fn chats(&self, account: &str) -> Result<Vec<ConversationChat>, String> {
        sqlx::query_as("SELECT * FROM conversation_chats WHERE account_id=? ORDER BY last_message_date DESC,id")
            .bind(account).fetch_all(&self.pool).await.map_err(database_error)
    }

    pub async fn chat(
        &self,
        account: &str,
        chat: &str,
    ) -> Result<Option<ConversationChat>, String> {
        let mut connection = self.pool.acquire().await.map_err(database_error)?;
        read_chat(&mut connection, account, chat).await
    }

    pub async fn message(
        &self,
        account: &str,
        chat: &str,
        id: i32,
    ) -> Result<Option<ConversationMessage>, String> {
        let mut connection = self.pool.acquire().await.map_err(database_error)?;
        read_message(&mut connection, account, chat, id).await
    }

    pub async fn update_chat_flags(
        &self,
        account: &str,
        chat: &str,
        update: impl FnOnce(&mut ConversationChat) + Send,
    ) -> Result<(ConversationChat, Vec<ConversationEvent>), String> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(database_error)?;
        let mut row = read_chat(&mut tx, account, chat)
            .await?
            .ok_or_else(|| "That chat is not in this account's cache.".to_owned())?;
        update(&mut row);
        row.revision = bump(&mut tx, account).await?;
        write_chat(&mut tx, &row).await?;
        tx.commit().await.map_err(database_error)?;
        let events = vec![event(
            account,
            row.revision,
            ConversationChange::Chats {
                chats: vec![row.clone()],
            },
        )];
        Ok((row, events))
    }

    pub async fn page(
        &self,
        account: &str,
        chat: &str,
        before: Option<i32>,
    ) -> Result<MessagePage, String> {
        validate_before(before)?;
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let page = read_page(&mut tx, account, chat, before).await?;
        tx.commit().await.map_err(database_error)?;
        Ok(page)
    }

    pub async fn apply_dialogs(
        &self,
        account: &str,
        chats: Vec<ConversationChat>,
        messages: Vec<ConversationMessage>,
        observed_revision: i64,
    ) -> Result<Vec<ConversationEvent>, String> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let revision = bump(&mut tx, account).await?;
        if !retention::snapshot_is_current(&mut tx, account, observed_revision).await? {
            tx.commit().await.map_err(database_error)?;
            return Ok(Vec::new());
        }
        let mut changed = Vec::with_capacity(chats.len());
        for mut chat in chats {
            chat.account_id = account.into();
            let old = read_chat(&mut tx, account, &chat.id).await?;
            if old.as_ref().is_some_and(|c| c.revision > observed_revision) {
                continue;
            }
            if let Some(old) = old {
                chat.is_favorite = old.is_favorite;
                chat.is_muted = old.is_muted;
                chat.mute_until = old.mute_until;
                chat.read_inbox_max_id = chat.read_inbox_max_id.max(old.read_inbox_max_id);
                chat.read_outbox_max_id = chat.read_outbox_max_id.max(old.read_outbox_max_id);
                if old.last_message_id > chat.last_message_id {
                    chat.last_message_id = old.last_message_id;
                    chat.last_message_date = old.last_message_date;
                }
            }
            if chat.last_message_id > 0
                && blocked(
                    &mut tx,
                    account,
                    &chat.id,
                    chat.last_message_id,
                    Some(observed_revision),
                )
                .await?
            {
                let top: Option<(i32, i64)> = sqlx::query_as("SELECT id,date FROM conversation_messages WHERE account_id=? AND chat_id=? ORDER BY id DESC LIMIT 1")
                    .bind(account).bind(&chat.id).fetch_optional(&mut *tx).await.map_err(database_error)?;
                (chat.last_message_id, chat.last_message_date) = top.unwrap_or((0, 0));
            }
            chat.unread_count = chat.unread_count.max(0);
            chat.revision = revision;
            write_chat(&mut tx, &chat).await?;
            changed.push(chat);
        }
        let mut by_chat: BTreeMap<String, Vec<ConversationMessage>> = BTreeMap::new();
        for mut message in messages {
            message.account_id = account.into();
            if write_message(&mut tx, &mut message, revision, Some(observed_revision)).await? {
                by_chat
                    .entry(message.chat_id.clone())
                    .or_default()
                    .push(message);
            }
        }
        let mut events = Vec::new();
        if !changed.is_empty() {
            events.push(event(
                account,
                revision,
                ConversationChange::Chats { chats: changed },
            ));
        }
        for (chat_id, messages) in by_chat {
            if let Some(chat) = read_chat(&mut tx, account, &chat_id).await? {
                events.push(event(
                    account,
                    revision,
                    ConversationChange::Messages {
                        chat_id,
                        messages,
                        chat,
                        notify: false,
                    },
                ));
            }
        }
        tx.commit().await.map_err(database_error)?;
        Ok(events)
    }

    pub async fn apply_snapshot(
        &self,
        account: &str,
        chat: &str,
        messages: Vec<ConversationMessage>,
        before: Option<i32>,
        observed_revision: i64,
    ) -> Result<MessagePage, String> {
        validate_before(before)?;
        let fetched_count = messages.len();
        let next_before_id = messages.iter().map(|m| m.id).min();
        let has_more = fetched_count >= PAGE_SIZE;
        // A full page covers only down to its oldest fetched id. A short page proves exhaustion.
        let lower = if has_more {
            next_before_id.unwrap_or(0)
        } else {
            0
        };
        let ids: HashSet<i32> = messages.iter().map(|m| m.id).collect();
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let revision = bump(&mut tx, account).await?;
        if !retention::snapshot_is_current(&mut tx, account, observed_revision).await? {
            let page = read_page(&mut tx, account, chat, before).await?;
            tx.commit().await.map_err(database_error)?;
            return Ok(page);
        }
        let candidates: Vec<ConversationMessage> = sqlx::query_as(
            "SELECT * FROM conversation_messages
            WHERE account_id=? AND chat_id=? AND id>=? AND (? IS NULL OR id<?) AND revision<=?",
        )
        .bind(account)
        .bind(chat)
        .bind(lower)
        .bind(before)
        .bind(before)
        .bind(observed_revision)
        .fetch_all(&mut *tx)
        .await
        .map_err(database_error)?;
        let keep_deleted = anti_recall_enabled_in(&mut tx, account).await?;
        for message in candidates {
            if !ids.contains(&message.id) {
                if keep_deleted {
                    sqlx::query("UPDATE conversation_messages SET deleted_local=1 WHERE account_id=? AND chat_id=? AND id=?")
                        .bind(account)
                        .bind(chat)
                        .bind(message.id)
                        .execute(&mut *tx)
                        .await
                        .map_err(database_error)?;
                } else {
                    tombstone(&mut tx, account, chat, message.id, false, revision).await?;
                    remove_message(&mut tx, account, chat, message.id).await?;
                }
            }
        }
        for mut message in messages {
            message.account_id = account.into();
            message.chat_id = chat.into();
            write_message(&mut tx, &mut message, revision, Some(observed_revision)).await?;
        }
        let mut page = read_page(&mut tx, account, chat, before).await?;
        page.source = PageSource::Server;
        page.has_more = has_more;
        page.next_before_id = next_before_id;
        page.deleted_ids = deleted_ids(&mut tx, account, chat, before, lower).await?;
        tx.commit().await.map_err(database_error)?;
        Ok(page)
    }

    pub async fn apply_live_message(
        &self,
        account: &str,
        chat: ConversationChat,
        message: ConversationMessage,
        is_new: bool,
    ) -> Result<Vec<ConversationEvent>, String> {
        self.apply_message(account, chat, message, is_new, None)
            .await
    }

    /// A pending handoff may have been read before a clear. Revalidate its ledger
    /// row while holding the same SQLite writer lock as the cache insert.
    pub async fn apply_outbox_message(
        &self,
        account: &str,
        chat: ConversationChat,
        message: ConversationMessage,
        client_id: &str,
    ) -> Result<Vec<ConversationEvent>, String> {
        self.apply_message(account, chat, message, true, Some(client_id))
            .await
    }

    async fn apply_message(
        &self,
        account: &str,
        mut chat: ConversationChat,
        mut message: ConversationMessage,
        is_new: bool,
        outbox_client_id: Option<&str>,
    ) -> Result<Vec<ConversationEvent>, String> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(database_error)?;
        if let Some(client_id) = outbox_client_id {
            let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM outbox WHERE account_id=? AND client_id=? AND chat_id=? AND (message_id=? OR EXISTS(SELECT 1 FROM json_each(media_acks) a WHERE CAST(a.value AS INTEGER)=?)) AND state='sent' AND cache_synced=0)")
                .bind(account).bind(client_id).bind(&message.chat_id).bind(message.id).bind(message.id)
                .fetch_one(&mut *tx).await.map_err(database_error)?;
            if !pending {
                tx.commit().await.map_err(database_error)?;
                return Ok(Vec::new());
            }
        }
        let revision = bump(&mut tx, account).await?;
        chat.account_id = account.into();
        message.account_id = account.into();
        message.chat_id = chat.id.clone();
        let old_message = read_message(&mut tx, account, &chat.id, message.id).await?;
        let had_tombstone = blocked(&mut tx, account, &chat.id, message.id, None).await?;
        if had_tombstone || !write_message(&mut tx, &mut message, revision, None).await? {
            tx.commit().await.map_err(database_error)?;
            return Ok(Vec::new());
        }
        if let Some(old) = read_chat(&mut tx, account, &chat.id).await? {
            if chat.title.is_empty() || chat.title == chat.id {
                chat.title = old.title.clone();
            }
            chat.is_pinned = old.is_pinned;
            chat.is_archived = old.is_archived;
            chat.is_favorite = old.is_favorite;
            chat.is_muted = old.is_muted;
            chat.mute_until = old.mute_until;
            chat.chat_type = old.chat_type;
            chat.is_admin = old.is_admin;
            chat.is_creator = old.is_creator;
            chat.unread_count = old.unread_count;
            chat.read_inbox_max_id = old.read_inbox_max_id;
            chat.read_outbox_max_id = old.read_outbox_max_id;
            chat.last_message_id = old.last_message_id;
            chat.last_message_date = old.last_message_date;
        }
        let notify = is_new
            && old_message.is_none()
            && !message.outgoing
            && message.id > chat.read_inbox_max_id;
        if notify {
            chat.unread_count = chat.unread_count.saturating_add(1);
        }
        if message.id >= chat.last_message_id {
            chat.last_message_id = message.id;
            chat.last_message_date = chat.last_message_date.max(message.date);
        }
        chat.revision = revision;
        write_chat(&mut tx, &chat).await?;
        tx.commit().await.map_err(database_error)?;
        Ok(vec![event(
            account,
            revision,
            ConversationChange::Messages {
                chat_id: chat.id.clone(),
                messages: vec![message],
                chat,
                notify,
            },
        )])
    }

    pub async fn apply_reactions(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        reactions: Vec<MessageReaction>,
    ) -> Result<Vec<ConversationEvent>, String> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let Some(mut message) = read_message(&mut tx, account, chat, message_id).await? else {
            return Ok(Vec::new());
        };
        if blocked(&mut tx, account, chat, message_id, None).await? {
            return Ok(Vec::new());
        }
        let Some(mut chat_row) = read_chat(&mut tx, account, chat).await? else {
            return Ok(Vec::new());
        };
        if message.reactions == reactions {
            return Ok(Vec::new());
        }
        let revision = bump(&mut tx, account).await?;
        message.reactions = reactions;
        message.revision = revision;
        let encoded = serde_json::to_string(&message.reactions)
            .map_err(|_| "Message reactions could not be encoded".to_owned())?;
        sqlx::query("UPDATE conversation_messages SET reactions=?,revision=? WHERE account_id=? AND chat_id=? AND id=?")
            .bind(encoded).bind(revision).bind(account).bind(chat).bind(message_id)
            .execute(&mut *tx).await.map_err(database_error)?;
        chat_row.revision = revision;
        write_chat(&mut tx, &chat_row).await?;
        tx.commit().await.map_err(database_error)?;
        Ok(vec![event(
            account,
            revision,
            ConversationChange::Messages {
                chat_id: chat_row.id.clone(),
                messages: vec![message],
                chat: chat_row,
                notify: false,
            },
        )])
    }

    pub async fn delete_messages(
        &self,
        account: &str,
        chat: Option<&str>,
        ids: &[i32],
    ) -> Result<Vec<ConversationEvent>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let revision = bump(&mut tx, account).await?;
        let keep_deleted = anti_recall_enabled_in(&mut tx, account).await?;
        let mut affected: BTreeMap<String, Vec<i32>> = BTreeMap::new();
        for &id in ids {
            if !keep_deleted {
                tombstone(&mut tx, account, chat.unwrap_or(""), id, true, revision).await?;
            }
            if let Some(chat) = chat {
                affected.entry(chat.into()).or_default().push(id);
            } else {
                let chats: Vec<String> = sqlx::query_scalar("SELECT chat_id FROM conversation_messages WHERE account_id=? AND id=?
                    UNION SELECT id FROM conversation_chats WHERE account_id=? AND last_message_id=?")
                    .bind(account).bind(id).bind(account).bind(id).fetch_all(&mut *tx).await.map_err(database_error)?;
                for chat in chats {
                    if non_channel(&chat) {
                        affected.entry(chat).or_default().push(id);
                    }
                }
            }
        }
        let mut events = Vec::with_capacity(affected.len());
        for (chat_id, mut message_ids) in affected {
            message_ids.sort_unstable();
            message_ids.dedup();
            let mut chat = read_chat(&mut tx, account, &chat_id).await?;
            for &id in &message_ids {
                if let (Some(chat), Some(message)) = (
                    chat.as_mut(),
                    read_message(&mut tx, account, &chat_id, id).await?,
                ) {
                    if !message.outgoing && id > chat.read_inbox_max_id {
                        chat.unread_count = (chat.unread_count - 1).max(0);
                    }
                }
                if keep_deleted {
                    sqlx::query("UPDATE conversation_messages SET deleted_local=1 WHERE account_id=? AND chat_id=? AND id=?")
                        .bind(account)
                        .bind(&chat_id)
                        .bind(id)
                        .execute(&mut *tx)
                        .await
                        .map_err(database_error)?;
                } else {
                    remove_message(&mut tx, account, &chat_id, id).await?;
                }
            }
            if let Some(chat) = chat.as_mut() {
                if message_ids.contains(&chat.last_message_id) {
                    let top: Option<(i32, i64)> = sqlx::query_as("SELECT id,date FROM conversation_messages WHERE account_id=? AND chat_id=? ORDER BY id DESC LIMIT 1")
                        .bind(account).bind(&chat_id).fetch_optional(&mut *tx).await.map_err(database_error)?;
                    (chat.last_message_id, chat.last_message_date) = top.unwrap_or((0, 0));
                }
                chat.revision = revision;
                write_chat(&mut tx, chat).await?;
            }
            events.push(event(
                account,
                revision,
                ConversationChange::Deleted {
                    chat_id,
                    message_ids,
                    chat,
                },
            ));
        }
        tx.commit().await.map_err(database_error)?;
        Ok(events)
    }

    pub async fn apply_read(
        &self,
        account: &str,
        chat_id: &str,
        is_outgoing: bool,
        max_id: i32,
        unread: Option<i32>,
    ) -> Result<Vec<ConversationEvent>, String> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let revision = bump(&mut tx, account).await?;
        let Some(mut chat) = read_chat(&mut tx, account, chat_id).await? else {
            // Preserve markers even if this chat has not appeared in the dialog cache yet.
            let mut chat = ConversationChat {
                account_id: account.into(),
                id: chat_id.into(),
                title: String::new(),
                unread_count: 0,
                read_inbox_max_id: 0,
                read_outbox_max_id: 0,
                last_message_id: 0,
                last_message_date: 0,
                revision,
                chat_type: "private".into(),
                is_pinned: false,
                is_archived: false,
                is_muted: false,
                is_favorite: false,
                is_admin: false,
                is_creator: false,
                mute_until: None,
            };
            if is_outgoing {
                chat.read_outbox_max_id = max_id.max(0);
            } else {
                chat.read_inbox_max_id = max_id.max(0);
                chat.unread_count = unread.unwrap_or(0).max(0);
            }
            write_chat(&mut tx, &chat).await?;
            tx.commit().await.map_err(database_error)?;
            return Ok(vec![event(
                account,
                revision,
                ConversationChange::Read { chat },
            )]);
        };
        if is_outgoing {
            chat.read_outbox_max_id = chat.read_outbox_max_id.max(max_id);
        } else if max_id >= chat.read_inbox_max_id {
            let previous = chat.read_inbox_max_id;
            chat.read_inbox_max_id = max_id;
            if let Some(unread) = unread {
                chat.unread_count = unread.max(0);
            } else if chat.last_message_id > 0 && max_id >= chat.last_message_id {
                chat.unread_count = 0;
            } else {
                let newly_read: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_messages WHERE account_id=? AND chat_id=? AND outgoing=0 AND id>? AND id<=?")
                    .bind(account).bind(chat_id).bind(previous).bind(max_id).fetch_one(&mut *tx).await.map_err(database_error)?;
                chat.unread_count = (i64::from(chat.unread_count) - newly_read).max(0) as i32;
            }
        }
        chat.revision = revision;
        write_chat(&mut tx, &chat).await?;
        tx.commit().await.map_err(database_error)?;
        Ok(vec![event(
            account,
            revision,
            ConversationChange::Read { chat },
        )])
    }
}

fn validate_before(before: Option<i32>) -> Result<(), String> {
    if before.is_some_and(|id| id <= 0) {
        Err("Message cursor must be positive".into())
    } else {
        Ok(())
    }
}

fn event(account: &str, revision: i64, change: ConversationChange) -> ConversationEvent {
    ConversationEvent {
        account_id: account.into(),
        revision,
        change,
    }
}

async fn read_revision(connection: &mut SqliteConnection, account: &str) -> Result<i64, String> {
    Ok(
        sqlx::query_scalar("SELECT revision FROM conversation_state WHERE account_id=?")
            .bind(account)
            .fetch_optional(connection)
            .await
            .map_err(database_error)?
            .unwrap_or(0),
    )
}

async fn bump(tx: &mut Transaction<'_, Sqlite>, account: &str) -> Result<i64, String> {
    // The first statement takes SQLite's writer lock, before any read snapshot is established.
    sqlx::query_scalar(
        "INSERT INTO conversation_state(account_id,revision) VALUES(?,1)
        ON CONFLICT(account_id) DO UPDATE SET revision=revision+1 RETURNING revision",
    )
    .bind(account)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)
}

async fn read_chat(
    connection: &mut SqliteConnection,
    account: &str,
    chat: &str,
) -> Result<Option<ConversationChat>, String> {
    sqlx::query_as("SELECT * FROM conversation_chats WHERE account_id=? AND id=?")
        .bind(account)
        .bind(chat)
        .fetch_optional(connection)
        .await
        .map_err(database_error)
}

async fn write_chat(
    connection: &mut SqliteConnection,
    chat: &ConversationChat,
) -> Result<(), String> {
    sqlx::query("INSERT INTO conversation_chats(account_id,id,title,unread_count,read_inbox_max_id,read_outbox_max_id,last_message_id,last_message_date,revision,chat_type,is_pinned,is_archived,is_muted,is_favorite,is_admin,is_creator,mute_until)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(account_id,id) DO UPDATE SET title=excluded.title,unread_count=excluded.unread_count,
        read_inbox_max_id=excluded.read_inbox_max_id,read_outbox_max_id=excluded.read_outbox_max_id,last_message_id=excluded.last_message_id,
        last_message_date=excluded.last_message_date,revision=excluded.revision,chat_type=excluded.chat_type,is_pinned=excluded.is_pinned,
        is_archived=excluded.is_archived,is_muted=excluded.is_muted,is_favorite=excluded.is_favorite,is_admin=excluded.is_admin,
        is_creator=excluded.is_creator,mute_until=excluded.mute_until")
        .bind(&chat.account_id).bind(&chat.id).bind(&chat.title).bind(chat.unread_count).bind(chat.read_inbox_max_id)
        .bind(chat.read_outbox_max_id).bind(chat.last_message_id).bind(chat.last_message_date).bind(chat.revision)
        .bind(&chat.chat_type).bind(chat.is_pinned).bind(chat.is_archived).bind(chat.is_muted).bind(chat.is_favorite)
        .bind(chat.is_admin).bind(chat.is_creator).bind(chat.mute_until)
        .execute(connection).await.map_err(database_error)?;
    Ok(())
}

async fn read_message(
    connection: &mut SqliteConnection,
    account: &str,
    chat: &str,
    id: i32,
) -> Result<Option<ConversationMessage>, String> {
    sqlx::query_as("SELECT * FROM conversation_messages WHERE account_id=? AND chat_id=? AND id=?")
        .bind(account)
        .bind(chat)
        .bind(id)
        .fetch_optional(connection)
        .await
        .map_err(database_error)
}

async fn blocked(
    connection: &mut SqliteConnection,
    account: &str,
    chat: &str,
    id: i32,
    observed: Option<i64>,
) -> Result<bool, String> {
    let tombstones: Vec<(bool, i64)> = sqlx::query_as(
        "SELECT permanent,revision FROM conversation_tombstones
        WHERE account_id=? AND id=? AND (chat_id=? OR (chat_id='' AND ?))",
    )
    .bind(account)
    .bind(id)
    .bind(chat)
    .bind(non_channel(chat))
    .fetch_all(connection)
    .await
    .map_err(database_error)?;
    Ok(tombstones.into_iter().any(|(permanent, revision)| {
        permanent || observed.is_none_or(|observed| revision > observed)
    }))
}

async fn anti_recall_enabled_in(
    connection: &mut SqliteConnection,
    account: &str,
) -> Result<bool, String> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key=?")
            .bind(format!("anti_recall:{account}"))
            .fetch_optional(&mut *connection)
            .await
            .map_err(database_error)?;
    Ok(value.as_deref() == Some("1"))
}

async fn write_message(
    connection: &mut SqliteConnection,
    message: &mut ConversationMessage,
    revision: i64,
    observed: Option<i64>,
) -> Result<bool, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "The system clock could not be read".to_owned())?
        .as_secs() as i64;
    if !retention::allows_persistence(connection, &message.account_id, message.date, now).await? {
        return Ok(false);
    }
    if blocked(
        connection,
        &message.account_id,
        &message.chat_id,
        message.id,
        observed,
    )
    .await?
    {
        return Ok(false);
    }
    if let Some(old) = read_message(
        connection,
        &message.account_id,
        &message.chat_id,
        message.id,
    )
    .await?
    {
        if observed.is_some_and(|observed| old.revision > observed)
            || old.edit_date > message.edit_date
        {
            return Ok(false);
        }
        // Identical live replays leave their original revision untouched.
        if observed.is_none()
            && old.text == message.text
            && old.entities == message.entities
            && old.outgoing == message.outgoing
            && old.document_name == message.document_name
            && old.has_document == message.has_document
            && old.date == message.date
            && old.edit_date == message.edit_date
            && old.reply_to_id == message.reply_to_id
            && old.quote_text == message.quote_text
            && old.reactions == message.reactions
            && old.poll == message.poll
            && old.inline_keyboard == message.inline_keyboard
            && old.webpage == message.webpage
            && old.location == message.location
            && old.contact == message.contact
            && old.checklist == message.checklist
            && old.deleted_local == message.deleted_local
            && old.edit_history == message.edit_history
            && old.paid_media == message.paid_media
        {
            return Ok(false);
        }
        // Anti-recall: keep prior texts when the message content changes.
        if old.text != message.text && !old.text.is_empty() {
            let mut history = old.edit_history.clone();
            if history.last() != Some(&old.text) {
                history.push(old.text.clone());
            }
            while history.len() > 5 {
                history.remove(0);
            }
            message.edit_history = history;
        } else {
            message.edit_history = old.edit_history.clone();
        }
    }
    message.revision = revision;
    let reactions = serde_json::to_string(&message.reactions)
        .map_err(|_| "Message reactions could not be encoded".to_owned())?;
    let poll = message
        .poll
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| "Message poll could not be encoded".to_owned())?;
    let entities = serde_json::to_string(&message.entities)
        .map_err(|_| "Message entities could not be encoded".to_owned())?;
    let inline_keyboard = serde_json::to_string(&message.inline_keyboard)
        .map_err(|_| "Message keyboard could not be encoded".to_owned())?;
    let webpage = message
        .webpage
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| "Message link preview could not be encoded".to_owned())?;
    let location = message
        .location
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| "Message location could not be encoded".to_owned())?;
    let contact = message
        .contact
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| "Message contact could not be encoded".to_owned())?;
    let checklist = message
        .checklist
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| "Message checklist could not be encoded".to_owned())?;
    let edit_history = serde_json::to_string(&message.edit_history)
        .map_err(|_| "Message edit history could not be encoded".to_owned())?;
    let paid_media = message
        .paid_media
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| "Message paid media could not be encoded".to_owned())?;
    sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,document_name,has_document,date,edit_date,revision,reply_to_id,quote_text,reactions,poll,entities,inline_keyboard,webpage,location,contact,checklist,deleted_local,edit_history,paid_media)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(account_id,chat_id,id) DO UPDATE SET text=excluded.text,outgoing=excluded.outgoing,
        document_name=excluded.document_name,has_document=excluded.has_document,date=excluded.date,edit_date=excluded.edit_date,revision=excluded.revision,
        reply_to_id=excluded.reply_to_id,quote_text=excluded.quote_text,reactions=excluded.reactions,poll=excluded.poll,entities=excluded.entities,inline_keyboard=excluded.inline_keyboard,
        webpage=excluded.webpage,location=excluded.location,contact=excluded.contact,checklist=excluded.checklist,deleted_local=excluded.deleted_local,edit_history=excluded.edit_history,paid_media=excluded.paid_media")
        .bind(&message.account_id).bind(&message.chat_id).bind(message.id).bind(&message.text).bind(message.outgoing)
        .bind(&message.document_name).bind(message.has_document).bind(message.date).bind(message.edit_date).bind(revision)
        .bind(message.reply_to_id).bind(&message.quote_text).bind(reactions).bind(poll).bind(entities).bind(inline_keyboard)
        .bind(webpage).bind(location).bind(contact).bind(checklist).bind(i64::from(message.deleted_local)).bind(edit_history).bind(paid_media)
        .execute(&mut *connection).await.map_err(database_error)?;
    sqlx::query("DELETE FROM conversation_tombstones WHERE account_id=? AND chat_id=? AND id=? AND permanent=0")
        .bind(&message.account_id).bind(&message.chat_id).bind(message.id).execute(connection).await.map_err(database_error)?;
    Ok(true)
}

async fn tombstone(
    connection: &mut SqliteConnection,
    account: &str,
    chat: &str,
    id: i32,
    permanent: bool,
    revision: i64,
) -> Result<(), String> {
    sqlx::query("INSERT INTO conversation_tombstones(account_id,chat_id,id,permanent,revision) VALUES(?,?,?,?,?)
        ON CONFLICT(account_id,chat_id,id) DO UPDATE SET permanent=MAX(permanent,excluded.permanent),revision=excluded.revision")
        .bind(account).bind(chat).bind(id).bind(permanent).bind(revision).execute(connection).await.map_err(database_error)?;
    Ok(())
}

async fn remove_message(
    connection: &mut SqliteConnection,
    account: &str,
    chat: &str,
    id: i32,
) -> Result<(), String> {
    sqlx::query("DELETE FROM conversation_messages WHERE account_id=? AND chat_id=? AND id=?")
        .bind(account)
        .bind(chat)
        .bind(id)
        .execute(connection)
        .await
        .map_err(database_error)?;
    Ok(())
}

async fn deleted_ids(
    connection: &mut SqliteConnection,
    account: &str,
    chat: &str,
    before: Option<i32>,
    lower: i32,
) -> Result<Vec<i32>, String> {
    sqlx::query_scalar(
        "SELECT DISTINCT id FROM conversation_tombstones WHERE account_id=?
        AND (chat_id=? OR (chat_id='' AND ?)) AND id>=? AND (? IS NULL OR id<?) ORDER BY id",
    )
    .bind(account)
    .bind(chat)
    .bind(non_channel(chat))
    .bind(lower)
    .bind(before)
    .bind(before)
    .fetch_all(connection)
    .await
    .map_err(database_error)
}

async fn read_page(
    connection: &mut SqliteConnection,
    account: &str,
    chat: &str,
    before: Option<i32>,
) -> Result<MessagePage, String> {
    // Reading the revision first establishes the same SQLite snapshot used for all page rows.
    let revision = read_revision(connection, account).await?;
    let mut messages: Vec<ConversationMessage> = sqlx::query_as(
        "SELECT * FROM conversation_messages
        WHERE account_id=? AND chat_id=? AND (? IS NULL OR id<?) ORDER BY id DESC LIMIT ?",
    )
    .bind(account)
    .bind(chat)
    .bind(before)
    .bind(before)
    .bind((PAGE_SIZE + 1) as i64)
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?;
    let has_more = messages.len() > PAGE_SIZE;
    messages.truncate(PAGE_SIZE);
    messages.reverse();
    let next_before_id = messages.first().map(|message| message.id);
    let lower = if has_more {
        next_before_id.unwrap_or(0)
    } else {
        0
    };
    let deleted_ids = deleted_ids(connection, account, chat, before, lower).await?;
    Ok(MessagePage {
        account_id: account.into(),
        chat_id: chat.into(),
        messages,
        next_before_id,
        has_more,
        revision,
        source: PageSource::Cache,
        deleted_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn setup() -> ConversationCache {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        initialize(&pool).await;
        ConversationCache::new(pool)
    }

    async fn initialize(pool: &sqlx::SqlitePool) {
        // Use the same versioned migrator production runs, so tests exercise the
        // real migration ledger and non-idempotent ALTERs are applied exactly once.
        crate::local_data::migrations::apply(pool)
            .await
            .expect("test schema migrations");
    }

    fn chat(account: &str, id: &str) -> ConversationChat {
        ConversationChat {
            account_id: account.into(),
            id: id.into(),
            title: "Conversation".into(),
            unread_count: 0,
            read_inbox_max_id: 0,
            read_outbox_max_id: 0,
            last_message_id: 0,
            last_message_date: 0,
            revision: 0,
            chat_type: "private".into(),
            is_pinned: false,
            is_archived: false,
            is_muted: false,
            is_favorite: false,
            is_admin: false,
            is_creator: false,
            mute_until: None,
        }
    }

    fn message(account: &str, chat: &str, id: i32) -> ConversationMessage {
        ConversationMessage {
            account_id: account.into(),
            chat_id: chat.into(),
            id,
            text: format!("message {id}"),
            entities: Vec::new(),
            outgoing: false,
            document_name: None,
            has_document: false,
            date: i64::from(id),
            edit_date: None,
            revision: 0,
            reply_to_id: None,
            quote_text: None,
            reactions: Vec::new(),
            poll: None,
            inline_keyboard: Vec::new(),
            webpage: None,
            location: None,
            contact: None,
            checklist: None,
            paid_media: None,
            deleted_local: false,
            edit_history: Vec::new(),
        }
    }

    #[tokio::test]
    async fn organization_flags_survive_sync_and_live_messages_and_remain_account_scoped() {
        let cache = setup().await;
        for account in ["a", "b"] {
            cache
                .apply_dialogs(account, vec![chat(account, "1")], vec![], 0)
                .await
                .unwrap();
        }
        let (updated, events) = cache
            .update_chat_flags("a", "1", |chat| {
                chat.is_pinned = true;
                chat.is_favorite = true;
                chat.is_muted = true;
                chat.mute_until = Some(1_900_000_000);
            })
            .await
            .unwrap();
        assert!(updated.is_pinned);
        assert!(
            matches!(&events[0].change, ConversationChange::Chats { chats } if chats[0] == updated)
        );
        let mut synced = chat("a", "1");
        synced.chat_type = "channel".into();
        synced.is_archived = true;
        synced.is_admin = true;
        cache
            .apply_dialogs(
                "a",
                vec![synced],
                vec![],
                cache.revision("a").await.unwrap(),
            )
            .await
            .unwrap();
        let row = cache.chat("a", "1").await.unwrap().unwrap();
        assert!(!row.is_pinned);
        assert!(row.is_archived && row.is_admin && row.is_favorite && row.is_muted);
        assert_eq!(row.chat_type, "channel");
        assert_eq!(row.mute_until, Some(1_900_000_000));
        cache
            .apply_live_message("a", chat("a", "1"), message("a", "1", 2), true)
            .await
            .unwrap();
        let row = cache.chat("a", "1").await.unwrap().unwrap();
        assert!(row.is_archived && row.is_favorite && row.is_muted);
        let other = cache.chat("b", "1").await.unwrap().unwrap();
        assert!(!other.is_archived && !other.is_favorite && !other.is_muted);
        assert!(cache
            .update_chat_flags("b", "missing", |_| {})
            .await
            .is_err());
        let (unmuted, _) = cache
            .update_chat_flags("a", "1", |row| {
                row.is_pinned = false;
                row.is_muted = false;
                row.mute_until = None;
                row.is_favorite = false;
                row.unread_count = row.unread_count.max(1);
            })
            .await
            .unwrap();
        assert!(!unmuted.is_pinned && !unmuted.is_muted && !unmuted.is_favorite);
        assert_eq!(unmuted.mute_until, None);
        assert_eq!(unmuted.unread_count, 1);
        let persisted = cache.chat("a", "1").await.unwrap().unwrap();
        assert_eq!(persisted, unmuted);
    }

    #[tokio::test]
    async fn organization_migration_defaults_existing_chat_rows() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations()
            .into_iter()
            .filter(|migration| migration.version < 10)
        {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO conversation_chats(account_id,id,title,unread_count,read_inbox_max_id,read_outbox_max_id,last_message_id,last_message_date,revision) VALUES('a','1','Legacy',0,0,0,0,0,0)")
            .execute(&pool).await.unwrap();
        sqlx::raw_sql(super::super::organization::migration().sql)
            .execute(&pool)
            .await
            .unwrap();
        let cache = ConversationCache::new(pool);
        let row = cache.chat("a", "1").await.unwrap().unwrap();
        assert_eq!(row.chat_type, "private");
        assert!(
            !row.is_pinned
                && !row.is_archived
                && !row.is_muted
                && !row.is_favorite
                && !row.is_admin
                && !row.is_creator
        );
        assert_eq!(row.mute_until, None);
    }

    #[tokio::test]
    async fn categories_validate_names_and_ownership_and_delete_links() {
        let cache = setup().await;
        cache
            .apply_dialogs("a", vec![chat("a", "1")], vec![], 0)
            .await
            .unwrap();
        let first = cache.create_chat_category("a", "  Work  ").await.unwrap();
        assert_eq!(first.name, "Work");
        assert_eq!(first.position, 0);
        assert_eq!(
            cache
                .create_chat_category("a", "Next")
                .await
                .unwrap()
                .position,
            1
        );
        assert!(cache.create_chat_category("a", "Work").await.is_err());
        assert!(cache.create_chat_category("a", "  ").await.is_err());
        assert!(cache
            .create_chat_category("a", &"é".repeat(33))
            .await
            .is_err());
        assert_eq!(
            cache
                .create_chat_category("a", &"é".repeat(32))
                .await
                .unwrap()
                .name,
            "é".repeat(32)
        );
        cache.create_chat_category("b", "Work").await.unwrap();
        assert!(cache
            .assign_chat_category("b", first.id, "1", true)
            .await
            .is_err());
        assert!(cache.delete_chat_category("b", first.id).await.is_err());
        assert!(cache
            .assign_chat_category("a", first.id, "missing", true)
            .await
            .is_err());
        let assigned = cache
            .assign_chat_category("a", first.id, "1", true)
            .await
            .unwrap();
        assert_eq!(assigned.chat_ids, vec!["1"]);
        assert_eq!(
            cache
                .assign_chat_category("a", first.id, "1", true)
                .await
                .unwrap()
                .chat_ids,
            vec!["1"]
        );
        assert!(cache.list_chat_categories("b").await.unwrap()[0]
            .chat_ids
            .is_empty());
        assert!(cache
            .assign_chat_category("a", first.id, "1", false)
            .await
            .unwrap()
            .chat_ids
            .is_empty());
        cache
            .assign_chat_category("a", first.id, "1", true)
            .await
            .unwrap();
        cache.delete_chat_category("a", first.id).await.unwrap();
        let links: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM chat_category_links WHERE category_id=?")
                .bind(first.id)
                .fetch_one(&cache.pool)
                .await
                .unwrap();
        assert_eq!(links, 0);
    }

    #[tokio::test]
    async fn replay_edits_outgoing_and_reads_do_not_inflate_unread() {
        let cache = setup().await;
        let m = message("a", "1", 5);
        let incoming = cache
            .apply_live_message("a", chat("a", "1"), m.clone(), true)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&incoming[0]).unwrap()["change"]["notify"],
            true
        );
        cache
            .apply_live_message("a", chat("a", "1"), m.clone(), true)
            .await
            .unwrap();
        let mut edit = m.clone();
        edit.text = "edited".into();
        edit.edit_date = Some(100);
        let edited = cache
            .apply_live_message("a", chat("a", "1"), edit, false)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&edited[0]).unwrap()["change"]["notify"],
            false
        );
        cache
            .apply_live_message("a", chat("a", "1"), m, true)
            .await
            .unwrap();
        let mut outgoing = message("a", "1", 6);
        outgoing.outgoing = true;
        cache
            .apply_live_message("a", chat("a", "1"), outgoing, true)
            .await
            .unwrap();
        assert_eq!(cache.chats("a").await.unwrap()[0].unread_count, 1);
        assert_eq!(
            cache.page("a", "1", None).await.unwrap().messages[0].text,
            "edited"
        );
        cache
            .apply_read("a", "1", false, 10, Some(0))
            .await
            .unwrap();
        cache.apply_read("a", "1", false, 2, Some(8)).await.unwrap();
        cache.apply_read("a", "1", true, 9, None).await.unwrap();
        cache.apply_read("a", "1", true, 3, None).await.unwrap();
        cache
            .apply_live_message("a", chat("a", "1"), message("a", "1", 7), true)
            .await
            .unwrap();
        let c = cache.chats("a").await.unwrap().remove(0);
        assert_eq!(
            (c.read_inbox_max_id, c.read_outbox_max_id, c.unread_count),
            (10, 9, 0)
        );
    }

    #[tokio::test]
    async fn account_and_channel_collisions_and_unknown_bare_deletions_are_isolated() {
        let cache = setup().await;
        for (a, c) in [("a", "1"), ("a", "-1000000000001"), ("b", "1")] {
            cache
                .apply_live_message(a, chat(a, c), message(a, c, 8), true)
                .await
                .unwrap();
        }
        cache.delete_messages("a", None, &[8, 99]).await.unwrap();
        assert!(cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        assert_eq!(
            cache
                .page("a", "-1000000000001", None)
                .await
                .unwrap()
                .messages[0]
                .id,
            8
        );
        assert_eq!(cache.page("b", "1", None).await.unwrap().messages[0].id, 8);
        cache
            .apply_snapshot(
                "a",
                "2",
                vec![message("a", "2", 99)],
                None,
                cache.revision("a").await.unwrap(),
            )
            .await
            .unwrap();
        assert!(cache
            .page("a", "2", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        cache
            .delete_messages("a", Some("-1000000000001"), &[8])
            .await
            .unwrap();
        cache
            .apply_snapshot(
                "a",
                "-1000000000001",
                vec![message("a", "-1000000000001", 8)],
                None,
                cache.revision("a").await.unwrap(),
            )
            .await
            .unwrap();
        assert!(cache
            .page("a", "-1000000000001", None)
            .await
            .unwrap()
            .messages
            .is_empty());
    }

    #[tokio::test]
    async fn stale_snapshots_preserve_live_edits_deletes_and_new_rows() {
        let cache = setup().await;
        cache
            .apply_snapshot(
                "a",
                "1",
                vec![message("a", "1", 1), message("a", "1", 2)],
                None,
                0,
            )
            .await
            .unwrap();
        let observed = cache.revision("a").await.unwrap();
        let mut edited = message("a", "1", 1);
        edited.text = "new body".into();
        edited.edit_date = Some(20);
        cache
            .apply_live_message("a", chat("a", "1"), edited, false)
            .await
            .unwrap();
        cache.delete_messages("a", Some("1"), &[2]).await.unwrap();
        cache
            .apply_live_message("a", chat("a", "1"), message("a", "1", 3), true)
            .await
            .unwrap();
        let page = cache
            .apply_snapshot(
                "a",
                "1",
                vec![message("a", "1", 1), message("a", "1", 2)],
                None,
                observed,
            )
            .await
            .unwrap();
        assert_eq!(
            page.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(page.messages[0].text, "new body");
    }

    #[tokio::test]
    async fn absence_is_scoped_to_page_and_can_reappear_authoritatively() {
        let cache = setup().await;
        cache
            .apply_snapshot(
                "a",
                "1",
                (51..=100).map(|id| message("a", "1", id)).collect(),
                None,
                0,
            )
            .await
            .unwrap();
        cache
            .apply_snapshot(
                "a",
                "1",
                (1..=50).map(|id| message("a", "1", id)).collect(),
                Some(51),
                cache.revision("a").await.unwrap(),
            )
            .await
            .unwrap();
        let observed = cache.revision("a").await.unwrap();
        let page = cache
            .apply_snapshot(
                "a",
                "1",
                (50..=100)
                    .filter(|id| *id != 75)
                    .map(|id| message("a", "1", id))
                    .collect(),
                None,
                observed,
            )
            .await
            .unwrap();
        assert_eq!(page.deleted_ids, [75]);
        assert_eq!(
            cache.page("a", "1", Some(50)).await.unwrap().messages.len(),
            49
        );
        cache
            .apply_snapshot("a", "1", vec![message("a", "1", 75)], Some(76), observed)
            .await
            .unwrap();
        assert!(!cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.id == 75));
        let current = cache.revision("a").await.unwrap();
        cache
            .apply_snapshot("a", "1", vec![message("a", "1", 75)], Some(76), current)
            .await
            .unwrap();
        assert!(cache
            .page("a", "1", Some(76))
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.id == 75));
    }

    #[tokio::test]
    async fn paging_uses_original_server_count_even_when_every_row_is_deleted() {
        let cache = setup().await;
        cache
            .delete_messages("a", Some("1"), &(1..=50).collect::<Vec<_>>())
            .await
            .unwrap();
        let page = cache
            .apply_snapshot(
                "a",
                "1",
                (1..=50).map(|id| message("a", "1", id)).collect(),
                Some(51),
                0,
            )
            .await
            .unwrap();
        assert_eq!(
            (page.source, page.has_more, page.next_before_id),
            (PageSource::Server, true, Some(1))
        );
        assert!(page.messages.is_empty());
        cache
            .apply_snapshot(
                "b",
                "1",
                (2..=51).map(|id| message("b", "1", id)).collect(),
                None,
                0,
            )
            .await
            .unwrap();
        cache
            .apply_snapshot(
                "b",
                "1",
                vec![message("b", "1", 1)],
                Some(2),
                cache.revision("b").await.unwrap(),
            )
            .await
            .unwrap();
        let page = cache.page("b", "1", None).await.unwrap();
        assert_eq!(
            (
                page.messages[0].id,
                page.messages[49].id,
                page.has_more,
                page.next_before_id
            ),
            (2, 51, true, Some(2))
        );
        let older = cache.page("b", "1", page.next_before_id).await.unwrap();
        assert_eq!((older.messages[0].id, older.has_more), (1, false));
    }

    #[tokio::test]
    async fn account_metadata_login_gate_and_dialog_races() {
        let cache = setup().await;
        cache
            .register_account("a", Some("123"), Some("Name"))
            .await
            .unwrap();
        cache.register_account("a", None, Some("")).await.unwrap();
        assert_eq!(
            cache
                .account("a")
                .await
                .unwrap()
                .unwrap()
                .display_name
                .as_deref(),
            Some("Name")
        );
        let phone: String = sqlx::query_scalar("SELECT phone FROM accounts WHERE id = ?")
            .bind("a")
            .fetch_one(&cache.pool)
            .await
            .unwrap();
        assert_eq!(phone, "123");
        cache.mark_needs_login("a").await.unwrap();
        assert!(cache.account("a").await.unwrap().is_none());
        cache.register_account("a", None, None).await.unwrap();
        assert!(cache.account("a").await.unwrap().is_some());
        cache
            .apply_live_message("a", chat("a", "1"), message("a", "1", 5), true)
            .await
            .unwrap();
        cache
            .apply_dialogs("a", vec![chat("a", "1")], vec![message("a", "1", 5)], 0)
            .await
            .unwrap();
        assert_eq!(cache.chats("a").await.unwrap()[0].unread_count, 1);
    }

    #[tokio::test]
    async fn file_reopen_preserves_tombstones_revisions_and_migrations_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        initialize(&pool).await;
        // Re-running the migrator must be a no-op (versioned ledger), not a
        // duplicate ALTER. This is what "migrations are idempotent" means here.
        crate::local_data::migrations::apply(&pool)
            .await
            .expect("re-applying migrations is idempotent");
        let cache = ConversationCache::new(pool.clone());
        cache.register_account("a", None, None).await.unwrap();
        cache
            .apply_live_message("a", chat("a", "1"), message("a", "1", 5), true)
            .await
            .unwrap();
        cache.delete_messages("a", None, &[6]).await.unwrap();
        cache.delete_messages("a", Some("1"), &[7]).await.unwrap();
        let revision = cache.revision("a").await.unwrap();
        pool.close().await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let cache = ConversationCache::new(pool);
        assert_eq!(cache.revision("a").await.unwrap(), revision);
        assert_eq!(cache.page("a", "1", None).await.unwrap().messages[0].id, 5);
        cache
            .apply_snapshot(
                "a",
                "1",
                vec![message("a", "1", 6), message("a", "1", 7)],
                None,
                revision,
            )
            .await
            .unwrap();
        assert!(cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        assert!(cache.account("a").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn read_markers_arriving_before_dialogs_survive_and_partial_reads_preserve_server_unread()
    {
        let cache = super::tests::setup().await;
        cache
            .apply_read("a", "1", false, 10, Some(30))
            .await
            .unwrap();
        cache.apply_read("a", "1", true, 20, None).await.unwrap();
        let observed = cache.revision("a").await.unwrap();
        let mut dialog = super::tests::chat("a", "1");
        dialog.unread_count = 30;
        dialog.last_message_id = 100;
        dialog.last_message_date = 100;
        cache
            .apply_dialogs("a", vec![dialog], vec![], observed)
            .await
            .unwrap();
        cache
            .apply_live_message(
                "a",
                super::tests::chat("a", "1"),
                super::tests::message("a", "1", 11),
                true,
            )
            .await
            .unwrap();
        cache.apply_read("a", "1", false, 11, None).await.unwrap();
        let chat = cache.chats("a").await.unwrap().remove(0);
        assert_eq!(
            (
                chat.read_inbox_max_id,
                chat.read_outbox_max_id,
                chat.unread_count
            ),
            (11, 20, 30)
        );
        assert_eq!(cache.revision("b").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn bare_deletion_excludes_channel_boundary_and_cached_pages_report_deletions() {
        let cache = super::tests::setup().await;
        for chat_id in ["-999999999999", "-1000000000000", "-1000000000001"] {
            cache
                .apply_live_message(
                    "a",
                    super::tests::chat("a", chat_id),
                    super::tests::message("a", chat_id, 1),
                    true,
                )
                .await
                .unwrap();
        }
        cache.delete_messages("a", None, &[1]).await.unwrap();
        let page = cache.page("a", "-999999999999", None).await.unwrap();
        assert!(page.messages.is_empty());
        assert_eq!(page.deleted_ids, [1]);
        for chat_id in ["-1000000000000", "-1000000000001"] {
            let page = cache.page("a", chat_id, None).await.unwrap();
            assert_eq!(page.messages[0].id, 1);
            assert!(page.deleted_ids.is_empty());
        }
    }

    #[tokio::test]
    async fn bare_delete_redacts_uncached_dialog_top_and_older_messages_never_rewind_activity() {
        let cache = setup().await;
        let mut dialog = chat("a", "1");
        dialog.last_message_id = 100;
        dialog.last_message_date = 1000;
        cache
            .apply_dialogs("a", vec![dialog], vec![], 0)
            .await
            .unwrap();
        cache
            .apply_live_message("a", chat("a", "1"), message("a", "1", 50), true)
            .await
            .unwrap();
        let row = cache.chats("a").await.unwrap().remove(0);
        assert_eq!((row.last_message_id, row.last_message_date), (100, 1000));
        let events = cache.delete_messages("a", None, &[100]).await.unwrap();
        assert!(
            matches!(&events[0].change, ConversationChange::Deleted { chat_id, message_ids, chat: Some(chat) }
            if chat_id == "1" && message_ids == &[100] && chat.last_message_id == 50)
        );
        assert_eq!(
            cache.page("a", "1", None).await.unwrap().revision,
            cache.revision("a").await.unwrap()
        );
    }
    #[tokio::test]
    async fn reading_latest_clears_uncached_unread_but_partial_read_does_not() {
        let cache = setup().await;
        let mut dialog = chat("a", "1");
        dialog.last_message_id = 100;
        dialog.last_message_date = 100;
        dialog.unread_count = 80;
        cache
            .apply_dialogs("a", vec![dialog], vec![message("a", "1", 100)], 0)
            .await
            .unwrap();
        cache.apply_read("a", "1", false, 99, None).await.unwrap();
        assert_eq!(cache.chats("a").await.unwrap()[0].unread_count, 80);
        cache.apply_read("a", "1", false, 100, None).await.unwrap();
        assert_eq!(cache.chats("a").await.unwrap()[0].unread_count, 0);
    }

    #[tokio::test]
    async fn missing_live_peer_metadata_preserves_readable_cached_title() {
        let cache = setup().await;
        let mut dialog = chat("a", "1");
        dialog.title = "Readable conversation".into();
        cache
            .apply_dialogs("a", vec![dialog], vec![], 0)
            .await
            .unwrap();
        for (id, fallback) in [(1, "1"), (2, "")] {
            let mut projected = chat("a", "1");
            projected.title = fallback.into();
            cache
                .apply_live_message("a", projected, message("a", "1", id), true)
                .await
                .unwrap();
            assert_eq!(
                cache.chats("a").await.unwrap()[0].title,
                "Readable conversation"
            );
        }
    }

    #[tokio::test]
    async fn later_dialog_snapshot_cannot_restore_a_permanently_deleted_top_message() {
        let cache = setup().await;
        cache.delete_messages("a", None, &[100]).await.unwrap();
        let mut dialog = chat("a", "1");
        dialog.last_message_id = 100;
        dialog.last_message_date = 100;
        cache
            .apply_dialogs(
                "a",
                vec![dialog],
                vec![message("a", "1", 100)],
                cache.revision("a").await.unwrap(),
            )
            .await
            .unwrap();
        assert!(cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        assert_eq!(cache.chats("a").await.unwrap()[0].last_message_id, 0);
    }
    #[tokio::test]
    async fn reaction_updates_change_only_existing_message_reactions() {
        let cache = setup().await;
        cache
            .apply_live_message("a", chat("a", "1"), message("a", "1", 8), false)
            .await
            .unwrap();
        let original = cache.message("a", "1", 8).await.unwrap().unwrap();
        let reactions = vec![MessageReaction {
            emoji: "👍".into(),
            count: 3,
            chosen: true,
        }];
        let events = cache
            .apply_reactions("a", "1", 8, reactions.clone())
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            serde_json::to_value(&events[0]).unwrap()["change"]["notify"],
            false
        );
        assert!(matches!(&events[0].change,
            ConversationChange::Messages { chat_id, messages, chat, .. }
            if chat_id == "1" && chat.id == "1" && messages[0].reactions == reactions));
        let updated = cache.message("a", "1", 8).await.unwrap().unwrap();
        assert_eq!(updated.reactions, reactions);
        assert_eq!(updated.text, original.text);
        assert_eq!(updated.edit_date, original.edit_date);
        assert!(updated.revision > original.revision);
        assert!(cache
            .apply_reactions("a", "1", 99, vec![])
            .await
            .unwrap()
            .is_empty());
        cache.delete_messages("a", Some("1"), &[8]).await.unwrap();
        assert!(cache
            .apply_reactions("a", "1", 8, vec![])
            .await
            .unwrap()
            .is_empty());
        assert!(cache.message("a", "1", 8).await.unwrap().is_none());
    }
}

#[cfg(test)]
mod local_data_tests {
    use super::*;
    use crate::local_data::retention::{clear, set, RetentionPolicy};
    use crate::telegram::outbox::OutboxStore;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn initialize(pool: &SqlitePool) {
        crate::local_data::migrations::apply(pool)
            .await
            .expect("test schema migrations");
    }

    fn chat(account: &str) -> ConversationChat {
        ConversationChat {
            account_id: account.into(),
            id: "1".into(),
            title: "Preserved summary".into(),
            unread_count: 1,
            read_inbox_max_id: 0,
            read_outbox_max_id: 0,
            last_message_id: 1,
            last_message_date: 1,
            revision: 0,
            chat_type: "private".into(),
            is_pinned: false,
            is_archived: false,
            is_muted: false,
            is_favorite: false,
            is_admin: false,
            is_creator: false,
            mute_until: None,
        }
    }

    fn message(account: &str, id: i32, date: i64) -> ConversationMessage {
        ConversationMessage {
            account_id: account.into(),
            chat_id: "1".into(),
            id,
            text: "private body".into(),
            entities: Vec::new(),
            outgoing: true,
            document_name: None,
            has_document: false,
            date,
            edit_date: None,
            revision: 0,
            reply_to_id: None,
            quote_text: None,
            reactions: Vec::new(),
            poll: None,
            inline_keyboard: Vec::new(),
            webpage: None,
            location: None,
            contact: None,
            checklist: None,
            paid_media: None,
            deleted_local: false,
            edit_history: Vec::new(),
        }
    }

    #[tokio::test]
    async fn clear_fences_preexisting_pages_and_dialogs_but_allows_later_explicit_fetch() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        initialize(&pool).await;
        let cache = ConversationCache::new(pool.clone());
        cache
            .register_account("a", None, Some("Saved account"))
            .await
            .unwrap();
        cache
            .apply_live_message("a", chat("a"), message("a", 1, 1), true)
            .await
            .unwrap();
        cache.delete_messages("a", Some("1"), &[9]).await.unwrap();
        let observed = cache.revision("a").await.unwrap();
        let original_summary = cache.chats("a").await.unwrap();
        let cleared = clear(&pool, "a", 2).await.unwrap();
        assert_eq!(cleared.messages_removed, 1);
        let cleanup_revision = cache.revision("a").await.unwrap();
        assert!(cleanup_revision > observed);
        assert_eq!(cache.chats("a").await.unwrap(), original_summary);
        assert_eq!(
            cache
                .account("a")
                .await
                .unwrap()
                .unwrap()
                .display_name
                .as_deref(),
            Some("Saved account")
        );
        assert!(cache
            .apply_snapshot(
                "a",
                "1",
                vec![message("a", 1, 1), message("a", 2, 2)],
                None,
                observed
            )
            .await
            .unwrap()
            .messages
            .is_empty());
        assert!(cache
            .apply_dialogs("a", vec![chat("a")], vec![message("a", 3, 3)], observed)
            .await
            .unwrap()
            .is_empty());
        assert!(cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        let current = cache.revision("a").await.unwrap();
        let page = cache
            .apply_snapshot(
                "a",
                "1",
                vec![message("a", 1, 1), message("a", 9, 9)],
                None,
                current,
            )
            .await
            .unwrap();
        assert_eq!(
            page.messages.iter().map(|row| row.id).collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(page.deleted_ids, [9]);
    }

    #[tokio::test]
    async fn finite_policy_applies_to_snapshot_dialog_live_and_confirmed_handoff_persistence() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        initialize(&pool).await;
        let cache = ConversationCache::new(pool.clone());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        set(&pool, "a", RetentionPolicy::Days30, now).await.unwrap();
        let observed = cache.revision("a").await.unwrap();
        let page = cache
            .apply_snapshot(
                "a",
                "1",
                vec![message("a", 1, 0), message("a", 2, now + 86400)],
                None,
                observed,
            )
            .await
            .unwrap();
        assert_eq!(
            page.messages.iter().map(|row| row.id).collect::<Vec<_>>(),
            [2]
        );
        let current = cache.revision("a").await.unwrap();
        cache
            .apply_dialogs("a", vec![chat("a")], vec![message("a", 3, 0)], current)
            .await
            .unwrap();
        assert!(cache
            .apply_live_message("a", chat("a"), message("a", 4, 0), true)
            .await
            .unwrap()
            .is_empty());
        let store = OutboxStore::new(pool.clone());
        store
            .enqueue("a", "old-confirmed", "1", "private body", 1, now, None)
            .await
            .unwrap();
        store.acknowledge("a", 1, 5, Some(0), now).await.unwrap();
        assert!(cache
            .apply_outbox_message("a", chat("a"), message("a", 5, 0), "old-confirmed")
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            cache
                .page("a", "1", None)
                .await
                .unwrap()
                .messages
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [2]
        );
        cache
            .apply_live_message("b", chat("b"), message("b", 1, 0), true)
            .await
            .unwrap();
        assert_eq!(cache.page("b", "1", None).await.unwrap().messages.len(), 1);
    }

    #[tokio::test]
    async fn stale_confirmed_handoff_after_clear_cannot_resurrect_a_body() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        initialize(&pool).await;
        let cache = ConversationCache::new(pool.clone());
        let store = OutboxStore::new(pool.clone());
        store
            .enqueue("a", "confirmed", "1", "private body", 1, 1, None)
            .await
            .unwrap();
        store.acknowledge("a", 1, 7, Some(2), 2).await.unwrap();
        assert_eq!(store.sent_pending("a", 1).await.unwrap().len(), 1);
        clear(&pool, "a", 3).await.unwrap();
        assert!(cache
            .apply_outbox_message("a", chat("a"), message("a", 7, 2), "confirmed")
            .await
            .unwrap()
            .is_empty());
        assert!(cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        assert!(store
            .acknowledge("a", 1, 7, Some(2), 4)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn independent_writers_serialize_clear_and_confirmed_cache_handoff() {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("handoff.db"))
            .create_if_missing(true);
        let first = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        initialize(&first).await;
        let second = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let cache = ConversationCache::new(second.clone());
        let store = OutboxStore::new(first.clone());
        store
            .enqueue("a", "confirmed", "1", "private body", 1, 1, None)
            .await
            .unwrap();
        store.acknowledge("a", 1, 7, Some(2), 2).await.unwrap();
        let (cleared, applied) = tokio::join!(
            clear(&first, "a", 3),
            cache.apply_outbox_message("a", chat("a"), message("a", 7, 2), "confirmed")
        );
        cleared.unwrap();
        applied.unwrap();
        assert!(cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        assert!(store.list("a").await.unwrap().is_empty());
        first.close().await;
        second.close().await;
    }

    #[tokio::test]
    async fn concurrent_preclear_snapshot_cannot_repopulate_cleared_history() {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("snapshot.db"))
            .create_if_missing(true);
        let first = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        initialize(&first).await;
        let second = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let cache = ConversationCache::new(second.clone());
        cache
            .apply_live_message("a", chat("a"), message("a", 1, 1), true)
            .await
            .unwrap();
        let observed = cache.revision("a").await.unwrap();
        let (cleared, applied) = tokio::join!(
            clear(&first, "a", 3),
            cache.apply_snapshot(
                "a",
                "1",
                vec![message("a", 1, 1), message("a", 2, 2)],
                None,
                observed
            )
        );
        cleared.unwrap();
        applied.unwrap();
        assert!(cache
            .page("a", "1", None)
            .await
            .unwrap()
            .messages
            .is_empty());
        first.close().await;
        second.close().await;
    }
}
