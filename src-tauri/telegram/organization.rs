use serde::Serialize;
use sqlx::{FromRow, SqliteConnection};

use super::cache::{ConversationCache, ConversationChat};
use super::conversations::emit_events;
use super::{validate_chat_id, TelegramState};
use crate::local_data::migrations::{Migration, MigrationKind};

pub fn migration() -> Migration {
    Migration {
        version: 10,
        description: "chat_organization",
        kind: MigrationKind::Up,
        sql: "ALTER TABLE conversation_chats ADD COLUMN chat_type TEXT NOT NULL DEFAULT 'private';
            ALTER TABLE conversation_chats ADD COLUMN is_pinned INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE conversation_chats ADD COLUMN is_archived INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE conversation_chats ADD COLUMN is_muted INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE conversation_chats ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE conversation_chats ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE conversation_chats ADD COLUMN is_creator INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE conversation_chats ADD COLUMN mute_until INTEGER;
            CREATE INDEX conversation_chat_organization ON conversation_chats(account_id,is_archived,is_pinned,last_message_date DESC);
            CREATE TABLE chat_categories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                account_id TEXT NOT NULL, name TEXT NOT NULL, position INTEGER NOT NULL,
                UNIQUE(account_id,name), UNIQUE(account_id,id)
            );
            CREATE INDEX chat_category_position ON chat_categories(account_id,position,id);
            CREATE TABLE chat_category_links (
                account_id TEXT NOT NULL, category_id INTEGER NOT NULL, chat_id TEXT NOT NULL,
                PRIMARY KEY(account_id,category_id,chat_id),
                FOREIGN KEY(account_id,category_id) REFERENCES chat_categories(account_id,id) ON DELETE CASCADE,
                FOREIGN KEY(account_id,chat_id) REFERENCES conversation_chats(account_id,id) ON DELETE CASCADE
            );
            CREATE INDEX chat_category_chat ON chat_category_links(account_id,chat_id,category_id);",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ChatCategory {
    pub id: i64,
    pub name: String,
    pub position: i64,
    #[sqlx(skip)]
    pub chat_ids: Vec<String>,
}

fn storage_error(error: sqlx::Error) -> String {
    eprintln!("[telegram] chat organization persistence: {error}");
    "Unable to access chat organization data.".into()
}

async fn read_category(
    connection: &mut SqliteConnection,
    account: &str,
    id: i64,
) -> Result<ChatCategory, String> {
    let mut category: ChatCategory =
        sqlx::query_as("SELECT id,name,position FROM chat_categories WHERE account_id=? AND id=?")
            .bind(account)
            .bind(id)
            .fetch_optional(&mut *connection)
            .await
            .map_err(storage_error)?
            .ok_or_else(|| "That category does not belong to this account.".to_owned())?;
    category.chat_ids = sqlx::query_scalar("SELECT chat_id FROM chat_category_links WHERE account_id=? AND category_id=? ORDER BY chat_id")
        .bind(account).bind(id).fetch_all(connection).await.map_err(storage_error)?;
    Ok(category)
}

impl ConversationCache {
    pub async fn list_chat_categories(&self, account: &str) -> Result<Vec<ChatCategory>, String> {
        let mut tx = self.pool.begin().await.map_err(storage_error)?;
        let mut categories: Vec<ChatCategory> = sqlx::query_as(
            "SELECT id,name,position FROM chat_categories WHERE account_id=? ORDER BY position,id",
        )
        .bind(account)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage_error)?;
        let links: Vec<(i64, String)> = sqlx::query_as("SELECT category_id,chat_id FROM chat_category_links WHERE account_id=? ORDER BY category_id,chat_id")
            .bind(account).fetch_all(&mut *tx).await.map_err(storage_error)?;
        let positions: std::collections::HashMap<i64, usize> = categories
            .iter()
            .enumerate()
            .map(|(index, category)| (category.id, index))
            .collect();
        for (id, chat) in links {
            if let Some(index) = positions.get(&id) {
                categories[*index].chat_ids.push(chat);
            }
        }
        tx.commit().await.map_err(storage_error)?;
        Ok(categories)
    }

    pub async fn create_chat_category(
        &self,
        account: &str,
        name: &str,
    ) -> Result<ChatCategory, String> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            return Err("Category names must contain between 1 and 64 bytes.".into());
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage_error)?;
        let result = sqlx::query("INSERT INTO chat_categories(account_id,name,position) SELECT ?,?,COALESCE(MAX(position)+1,0) FROM chat_categories WHERE account_id=?")
            .bind(account).bind(name).bind(account).execute(&mut *tx).await.map_err(|error| {
                if error.as_database_error().is_some_and(|error| error.is_unique_violation()) {
                    "A category with that name already exists in this account.".to_owned()
                } else {
                    storage_error(error)
                }
            })?;
        let category = read_category(&mut tx, account, result.last_insert_rowid()).await?;
        tx.commit().await.map_err(storage_error)?;
        Ok(category)
    }

    pub async fn delete_chat_category(&self, account: &str, id: i64) -> Result<(), String> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage_error)?;
        // Validate ownership before deleting links, including when foreign keys are disabled by a host.
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM chat_categories WHERE account_id=? AND id=?)",
        )
        .bind(account)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_error)?;
        if !owned {
            return Err("That category does not belong to this account.".into());
        }
        sqlx::query("DELETE FROM chat_category_links WHERE account_id=? AND category_id=?")
            .bind(account)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(storage_error)?;
        sqlx::query("DELETE FROM chat_categories WHERE account_id=? AND id=?")
            .bind(account)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(storage_error)?;
        tx.commit().await.map_err(storage_error)
    }

    pub async fn assign_chat_category(
        &self,
        account: &str,
        id: i64,
        chat: &str,
        assigned: bool,
    ) -> Result<ChatCategory, String> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage_error)?;
        let mut category = read_category(&mut tx, account, id).await?;
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM conversation_chats WHERE account_id=? AND id=?)",
        )
        .bind(account)
        .bind(chat)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_error)?;
        if !known {
            return Err("That chat is not in this account's cache.".into());
        }
        if assigned {
            sqlx::query("INSERT INTO chat_category_links(account_id,category_id,chat_id) VALUES(?,?,?) ON CONFLICT(account_id,category_id,chat_id) DO NOTHING")
                .bind(account).bind(id).bind(chat).execute(&mut *tx).await.map_err(storage_error)?;
        } else {
            sqlx::query("DELETE FROM chat_category_links WHERE account_id=? AND category_id=? AND chat_id=?")
                .bind(account).bind(id).bind(chat).execute(&mut *tx).await.map_err(storage_error)?;
        }
        category.chat_ids = sqlx::query_scalar("SELECT chat_id FROM chat_category_links WHERE account_id=? AND category_id=? ORDER BY chat_id")
            .bind(account).bind(id).fetch_all(&mut *tx).await.map_err(storage_error)?;
        tx.commit().await.map_err(storage_error)?;
        Ok(category)
    }
}

fn notification_state(until: Option<i32>, now: i64) -> (bool, Option<i64>) {
    let until = until.map(i64::from).filter(|until| *until > now);
    (until.is_some(), until)
}

fn pin_limit_error(error: &str) -> Option<&'static str> {
    error
        .contains("PINNED_DIALOGS_TOO_MUCH")
        .then_some("Telegram's pinned-chat limit has been reached. Unpin another chat first.")
}

impl TelegramState {
    async fn organization_chat(&self, account: &str, chat: &str) -> Result<i64, String> {
        self.require_cached_account(account).await?;
        let id = validate_chat_id(chat).map_err(|error| error.message.to_owned())?;
        if self.cache.chat(account, chat).await?.is_none() {
            return Err("That chat is not in this account's cache.".into());
        }
        Ok(id)
    }

    async fn commit_chat_flags(
        &self,
        account: &str,
        chat: &str,
        app: &native_host::AppHandle,
        update: impl FnOnce(&mut ConversationChat) + Send,
    ) -> Result<ConversationChat, String> {
        let (row, events) = self.cache.update_chat_flags(account, chat, update).await?;
        emit_events(app, events);
        Ok(row)
    }

    pub async fn set_chat_pinned(
        &self,
        account: &str,
        chat: &str,
        pinned: bool,
        app: &native_host::AppHandle,
    ) -> Result<ConversationChat, String> {
        let id = self.organization_chat(account, chat).await?;
        let client = self
            .sync_client(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        let result = if pinned {
            client.pin_chat(id).await
        } else {
            client.unpin_chat(id).await
        };
        if let Err(error) = result {
            return Err(match pin_limit_error(&error.to_string()) {
                Some(message) => message.to_owned(),
                None => self
                    .conversation_error(account, app, &error)
                    .await
                    .message
                    .to_owned(),
            });
        }
        self.commit_chat_flags(account, chat, app, |row| row.is_pinned = pinned)
            .await
    }

    pub async fn set_chat_muted(
        &self,
        account: &str,
        chat: &str,
        muted: bool,
        until: Option<i64>,
        app: &native_host::AppHandle,
    ) -> Result<ConversationChat, String> {
        let id = self.organization_chat(account, chat).await?;
        let until = if muted {
            let until = until.unwrap_or(i64::from(i32::MAX));
            if until <= crate::local_data::now() || until > i64::from(i32::MAX) {
                return Err(
                    "Choose a future mute time within Telegram's supported date range.".into(),
                );
            }
            Some(until as i32)
        } else {
            None
        };
        let client = self
            .sync_client(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        let result = match until {
            Some(until) => client.mute_chat(id).mute_until(until).await,
            None => client.unmute_chat(id).await,
        };
        if let Err(error) = result {
            return Err(self
                .conversation_error(account, app, &error)
                .await
                .message
                .to_owned());
        }
        self.commit_chat_flags(account, chat, app, |row| {
            row.is_muted = muted;
            row.mute_until = until.map(i64::from);
        })
        .await
    }

    pub async fn set_chat_archived(
        &self,
        account: &str,
        chat: &str,
        archived: bool,
        app: &native_host::AppHandle,
    ) -> Result<ConversationChat, String> {
        let id = self.organization_chat(account, chat).await?;
        let client = self
            .sync_client(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        let result = if archived {
            client.archive_chats([id]).await
        } else {
            client.unarchive_chats([id]).await
        };
        if let Err(error) = result {
            return Err(self
                .conversation_error(account, app, &error)
                .await
                .message
                .to_owned());
        }
        self.commit_chat_flags(account, chat, app, |row| row.is_archived = archived)
            .await
    }

    pub async fn set_chat_favorite(
        &self,
        account: &str,
        chat: &str,
        favorite: bool,
        app: &native_host::AppHandle,
    ) -> Result<ConversationChat, String> {
        self.organization_chat(account, chat).await?;
        self.commit_chat_flags(account, chat, app, |row| row.is_favorite = favorite)
            .await
    }

    pub async fn mark_chat_unread(
        &self,
        account: &str,
        chat: &str,
        app: &native_host::AppHandle,
    ) -> Result<ConversationChat, String> {
        let id = self.organization_chat(account, chat).await?;
        let client = self
            .sync_client(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        if let Err(error) = client.mark_chat_unread(id).await {
            return Err(self
                .conversation_error(account, app, &error)
                .await
                .message
                .to_owned());
        }
        self.commit_chat_flags(account, chat, app, |row| {
            row.unread_count = row.unread_count.max(1)
        })
        .await
    }

    pub async fn refresh_chat_notifications(
        &self,
        account: &str,
        chat: &str,
        app: &native_host::AppHandle,
    ) -> Result<ConversationChat, String> {
        let id = self.organization_chat(account, chat).await?;
        let client = self
            .sync_client(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        let settings = match client.get_chat_notifications(id).await {
            Ok(settings) => settings,
            Err(error) => {
                return Err(self
                    .conversation_error(account, app, &error)
                    .await
                    .message
                    .to_owned())
            }
        };
        let (muted, until) = notification_state(settings.mute_until, crate::local_data::now());
        self.commit_chat_flags(account, chat, app, |row| {
            row.is_muted = muted;
            row.mute_until = until;
        })
        .await
    }

    pub async fn list_chat_categories(&self, account: &str) -> Result<Vec<ChatCategory>, String> {
        self.require_cached_account(account).await?;
        self.cache.list_chat_categories(account).await
    }

    pub async fn create_chat_category(
        &self,
        account: &str,
        name: &str,
    ) -> Result<ChatCategory, String> {
        self.require_cached_account(account).await?;
        self.cache.create_chat_category(account, name).await
    }

    pub async fn delete_chat_category(&self, account: &str, category: i64) -> Result<(), String> {
        self.require_cached_account(account).await?;
        self.cache.delete_chat_category(account, category).await
    }

    pub async fn assign_chat_category(
        &self,
        account: &str,
        category: i64,
        chat: &str,
        assigned: bool,
    ) -> Result<ChatCategory, String> {
        self.organization_chat(account, chat).await?;
        self.cache
            .assign_chat_category(account, category, chat, assigned)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_distinguish_expired_and_permanent_mutes() {
        assert_eq!(notification_state(None, 100), (false, None));
        assert_eq!(notification_state(Some(0), 100), (false, None));
        assert_eq!(notification_state(Some(100), 100), (false, None));
        assert_eq!(notification_state(Some(101), 100), (true, Some(101)));
        assert_eq!(
            notification_state(Some(i32::MAX), 100),
            (true, Some(2_147_483_647))
        );
    }

    #[test]
    fn pin_limit_mapping_does_not_expose_server_error() {
        assert_eq!(
            pin_limit_error("RPC 400 PINNED_DIALOGS_TOO_MUCH"),
            Some("Telegram's pinned-chat limit has been reached. Unpin another chat first.")
        );
        assert_eq!(pin_limit_error("NETWORK_ERROR"), None);
    }
}
