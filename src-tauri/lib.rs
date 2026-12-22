pub mod local_data;
pub mod telegram;

use local_data::migrations::{Migration, MigrationKind};

pub fn migrations() -> Vec<Migration> {
    let mut migrations = vec![
        Migration {
            version: 1,
            description: "create_privacy_settings",
            sql: "CREATE TABLE IF NOT EXISTS privacy_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );",
            kind: MigrationKind::Up,
        },
        Migration {
            version: 2,
            description: "create_custom_categories",
            sql: "CREATE TABLE IF NOT EXISTS custom_categories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                position INTEGER NOT NULL DEFAULT 0
            );",
            kind: MigrationKind::Up,
        },
        Migration {
            version: 3,
            description: "create_chat_custom_category",
            sql: "CREATE TABLE IF NOT EXISTS chat_custom_category (
                chat_id INTEGER NOT NULL,
                category_id INTEGER NOT NULL REFERENCES custom_categories(id) ON DELETE CASCADE,
                PRIMARY KEY(chat_id, category_id)
            );",
            kind: MigrationKind::Up,
        },
        Migration {
            version: 4,
            description: "create_accounts",
            sql: "CREATE TABLE IF NOT EXISTS accounts (
                id TEXT PRIMARY KEY,
                phone TEXT NOT NULL,
                display_name TEXT,
                created_at INTEGER NOT NULL
            );",
            kind: MigrationKind::Up,
        },
    ];
    migrations.extend(telegram::cache::migrations());
    migrations.extend(telegram::outbox::store::migrations());
    migrations.push(Migration {
        version: 7,
        description: "protected_telegram_session",
        sql: local_data::session_storage::SCHEMA,
        kind: MigrationKind::Up,
    });
    migrations.push(Migration {
        version: 8,
        description: "local_data_retention",
        sql: local_data::retention::SCHEMA,
        kind: MigrationKind::Up,
    });
    migrations.push(Migration {
        version: 9,
        description: "multi_account_sessions",
        sql: local_data::session_storage::MIGRATION_SQL,
        kind: MigrationKind::Up,
    });
    migrations.push(telegram::organization::migration());
    migrations.extend(telegram::messaging::migrations());
    migrations.extend(telegram::downloads::migrations());
    migrations.extend(telegram::media_store::migrations());
    migrations.extend(telegram::outbox::store::media_migrations());
    migrations.extend(telegram::media_library::migrations());
    migrations.push(telegram::secret_chats::migration());
    migrations.push(telegram::secret_chats::history_migration());
    migrations.push(telegram::secret_chats::rotation_migration());
    migrations.push(telegram::secret_chats::timer_migration());
    migrations.sort_by_key(|migration| migration.version);
    migrations
}

#[cfg(test)]
mod secret_storage_tests {
    #[tokio::test]
    async fn secret_sessions_are_removed_with_their_authorization() {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::local_data::migrations::apply(&pool).await.unwrap();
        sqlx::raw_sql("INSERT INTO telegram_session (account_key,singleton,dc_id,test_mode,api_id,auth_key,user_id,is_bot) VALUES ('1',1,2,0,1,zeroblob(256),1,0),('2',1,2,0,1,zeroblob(256),2,0);
            INSERT INTO secret_chat_owners(account_key,epoch) VALUES ('1',1),('2',2);
            DELETE FROM telegram_session WHERE account_key='1';")
            .execute(&pool).await.unwrap();
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT account_key FROM secret_chat_owners")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(remaining, ["2"]);
    }
}
