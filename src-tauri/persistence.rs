use serde::Serialize;
use sqlx::SqlitePool;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct CategoryInfo {
    pub id: i64,
    pub name: String,
    pub position: i32,
}

pub struct PersistenceState {
    pool: SqlitePool,
}

impl PersistenceState {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn get_privacy_setting(&self, key: &str) -> Result<Option<String>, String> {
        sqlx::query_scalar::<_, String>("SELECT value FROM privacy_settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| database_error(error, "Could not read the privacy setting."))
    }

    pub async fn set_privacy_setting(&self, key: &str, value: &str) -> Result<(), String> {
        sqlx::query("INSERT OR REPLACE INTO privacy_settings (key, value) VALUES (?, ?)")
            .bind(key)
            .bind(value)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|error| database_error(error, "Could not save the privacy setting."))
    }

    pub async fn create_category(&self, name: &str) -> Result<i64, String> {
        sqlx::query("INSERT INTO custom_categories (name) VALUES (?)")
            .bind(name)
            .execute(&self.pool)
            .await
            .map(|result| result.last_insert_rowid())
            .map_err(|error| {
                let message = if error
                    .as_database_error()
                    .is_some_and(|cause| cause.is_unique_violation())
                {
                    "A category with this name already exists."
                } else {
                    "Could not create the category."
                };
                database_error(error, message)
            })
    }

    pub async fn list_categories(&self) -> Result<Vec<CategoryInfo>, String> {
        sqlx::query_as::<_, CategoryInfo>(
            "SELECT id, name, position FROM custom_categories ORDER BY position ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|error| database_error(error, "Could not load the categories."))
    }

    pub async fn delete_category(&self, id: i64) -> Result<(), String> {
        sqlx::query("DELETE FROM custom_categories WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|error| database_error(error, "Could not delete the category."))
    }

    pub async fn assign_chat_to_category(
        &self,
        chat_id: i64,
        category_id: i64,
    ) -> Result<(), String> {
        sqlx::query(
            "INSERT OR IGNORE INTO chat_custom_category (chat_id, category_id) VALUES (?, ?)",
        )
        .bind(chat_id)
        .bind(category_id)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(|error| {
            let message = if error
                .as_database_error()
                .is_some_and(|cause| cause.is_foreign_key_violation())
            {
                "That category does not exist. Select an existing category."
            } else {
                "Could not assign the chat to the category."
            };
            database_error(error, message)
        })
    }

    pub async fn remove_chat_from_category(
        &self,
        chat_id: i64,
        category_id: i64,
    ) -> Result<(), String> {
        sqlx::query("DELETE FROM chat_custom_category WHERE chat_id = ? AND category_id = ?")
            .bind(chat_id)
            .bind(category_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|error| database_error(error, "Could not remove the chat from the category."))
    }

    pub async fn get_chats_for_category(&self, category_id: i64) -> Result<Vec<i64>, String> {
        sqlx::query_scalar::<_, i64>(
            "SELECT chat_id FROM chat_custom_category WHERE category_id = ?",
        )
        .bind(category_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| database_error(error, "Could not load the chats for this category."))
    }
}

fn database_error(error: sqlx::Error, message: &str) -> String {
    eprintln!("[sqlite] {message} {error:?}");
    message.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn database() -> PersistenceState {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::query(migration.sql).execute(&pool).await.unwrap();
        }
        PersistenceState::new(pool)
    }

    #[tokio::test]
    async fn privacy_upserts_preserve_other_keys_and_literal_values() {
        let db = database().await;
        assert_eq!(db.get_privacy_setting("missing").await.unwrap(), None);
        db.set_privacy_setting("read_receipts", "true")
            .await
            .unwrap();
        let key = "visibility'); DROP TABLE privacy_settings; --";
        let value = "friends'; DELETE FROM custom_categories; --";
        db.set_privacy_setting(key, "initial").await.unwrap();
        db.set_privacy_setting(key, value).await.unwrap();
        assert_eq!(
            db.get_privacy_setting(key).await.unwrap().as_deref(),
            Some(value)
        );
        assert_eq!(
            db.get_privacy_setting("read_receipts")
                .await
                .unwrap()
                .as_deref(),
            Some("true")
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM privacy_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
        assert!(db.list_categories().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn duplicate_categories_do_not_replace_the_original() {
        let db = database().await;
        let name = "O'Reilly'); DROP TABLE privacy_settings; --";
        let id = db.create_category(name).await.unwrap();
        let error = db.create_category(name).await.unwrap_err();
        assert!(error.to_lowercase().contains("already exists"));
        assert!(!error.contains("UNIQUE"));
        let categories = db.list_categories().await.unwrap();
        assert_eq!(categories.len(), 1);
        assert_eq!(categories[0].id, id);
        assert_eq!(categories[0].name, name);
        assert_eq!(categories[0].position, 0);
        assert_eq!(db.get_privacy_setting("missing").await.unwrap(), None);
    }

    #[tokio::test]
    async fn categories_sort_by_position_then_id() {
        let db = database().await;
        let later = db.create_category("Later").await.unwrap();
        let earlier = db.create_category("Earlier").await.unwrap();
        let tied = db.create_category("Tied").await.unwrap();
        for (id, position) in [(later, 10), (earlier, -5), (tied, 10)] {
            sqlx::query("UPDATE custom_categories SET position = ? WHERE id = ?")
                .bind(position)
                .bind(id)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let categories = db.list_categories().await.unwrap();
        let rows: Vec<_> = categories
            .iter()
            .map(|category| (category.id, category.name.as_str(), category.position))
            .collect();
        assert_eq!(
            rows,
            vec![
                (earlier, "Earlier", -5),
                (later, "Later", 10),
                (tied, "Tied", 10)
            ]
        );
    }

    #[tokio::test]
    async fn assignments_are_idempotent_and_removals_are_scoped() {
        let db = database().await;
        let first = db.create_category("First").await.unwrap();
        let second = db.create_category("Second").await.unwrap();
        db.assign_chat_to_category(i64::MIN, first).await.unwrap();
        db.assign_chat_to_category(i64::MIN, first).await.unwrap();
        db.assign_chat_to_category(i64::MAX, first).await.unwrap();
        db.assign_chat_to_category(i64::MIN, second).await.unwrap();
        let mut chats = db.get_chats_for_category(first).await.unwrap();
        chats.sort_unstable();
        assert_eq!(chats, vec![i64::MIN, i64::MAX]);
        db.remove_chat_from_category(i64::MIN, first).await.unwrap();
        db.remove_chat_from_category(i64::MIN, first).await.unwrap();
        assert_eq!(
            db.get_chats_for_category(first).await.unwrap(),
            vec![i64::MAX]
        );
        assert_eq!(
            db.get_chats_for_category(second).await.unwrap(),
            vec![i64::MIN]
        );
        assert!(db.get_chats_for_category(999999).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn deleting_a_category_cascades_only_its_assignments() {
        let db = database().await;
        let deleted = db.create_category("Delete").await.unwrap();
        let kept = db.create_category("Keep").await.unwrap();
        db.assign_chat_to_category(42, deleted).await.unwrap();
        db.assign_chat_to_category(42, kept).await.unwrap();
        db.delete_category(deleted).await.unwrap();
        assert!(db.get_chats_for_category(deleted).await.unwrap().is_empty());
        assert_eq!(db.get_chats_for_category(kept).await.unwrap(), vec![42]);
        db.delete_category(deleted).await.unwrap();
        let categories = db.list_categories().await.unwrap();
        assert_eq!(categories.len(), 1);
        assert_eq!(categories[0].id, kept);
        assert_eq!(categories[0].name, "Keep");
    }

    #[tokio::test]
    async fn assigning_to_a_missing_category_returns_a_readable_error() {
        let db = database().await;
        let error = db.assign_chat_to_category(42, 999999).await.unwrap_err();
        assert!(error.contains("category"));
        assert!(error.contains("does not exist"));
        assert!(!error.contains("FOREIGN KEY"));
        assert!(db.get_chats_for_category(999999).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn database_failures_are_errors_not_empty_successes() {
        let db = database().await;
        db.pool.close().await;
        let errors = [
            db.get_privacy_setting("key").await.unwrap_err(),
            db.set_privacy_setting("key", "value").await.unwrap_err(),
            db.create_category("Work").await.unwrap_err(),
            db.list_categories().await.unwrap_err(),
            db.delete_category(1).await.unwrap_err(),
            db.assign_chat_to_category(42, 1).await.unwrap_err(),
            db.remove_chat_from_category(42, 1).await.unwrap_err(),
            db.get_chats_for_category(1).await.unwrap_err(),
        ];
        for error in errors {
            assert!(!error.trim().is_empty());
            assert!(!error.to_lowercase().contains("pool"));
        }
    }
}
