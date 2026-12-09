use std::path::Path;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{ConnectOptions, SqliteConnection, SqlitePool};

use super::{key::ProtectedKey, StartupError};

pub(super) fn options(path: &Path, key: &ProtectedKey, create: bool) -> SqliteConnectOptions {
    // SQLx orders key before journal_mode and every other schema-reading pragma.
    // Never Debug these options: the driver must retain the key for replacement connections.
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(create)
        .pragma("key", format!("\"{}\"", key.raw_key().as_str()))
        .pragma("cipher_memory_security", "ON")
        .pragma("secure_delete", "ON")
        .pragma("temp_store", "MEMORY")
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(Duration::from_secs(10))
        .disable_statement_logging()
}

pub async fn open_keyed_pool(
    path: &Path,
    key: &ProtectedKey,
    create: bool,
) -> Result<SqlitePool, StartupError> {
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .after_connect(|connection, _| {
            Box::pin(async move {
                let version: Option<String> = sqlx::query_scalar("PRAGMA cipher_version")
                    .fetch_optional(&mut *connection)
                    .await?;
                if version.is_none_or(|version| version.is_empty()) {
                    return Err(sqlx::Error::Protocol(
                        "Encrypted SQLite support is unavailable".into(),
                    ));
                }
                sqlx::query("SELECT count(*) FROM sqlite_master")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect_with(options(path, key, create).journal_mode(SqliteJournalMode::Wal))
        .await
        .map_err(|_| StartupError::Database)?;
    Ok(pool)
}

pub(super) async fn verify(connection: &mut SqliteConnection) -> Result<(), StartupError> {
    let cipher_errors: Vec<String> = sqlx::query_scalar("PRAGMA cipher_integrity_check")
        .fetch_all(&mut *connection)
        .await
        .map_err(|_| StartupError::Database)?;
    if !cipher_errors.is_empty() {
        return Err(StartupError::Database);
    }
    let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&mut *connection)
        .await
        .map_err(|_| StartupError::Database)?;
    if integrity != ["ok"] {
        return Err(StartupError::Database);
    }
    let foreign_key_errors = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(connection)
        .await
        .map_err(|_| StartupError::Database)?;
    if !foreign_key_errors.is_empty() {
        return Err(StartupError::Database);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn database_and_wal_reject_unkeyed_and_wrong_key_connections() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("encrypted.db");
        let key = ProtectedKey::test_key(71);
        let pool = open_keyed_pool(&path, &key, true).await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE secrets(body TEXT); INSERT INTO secrets VALUES('private-cache-body')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut first = pool.acquire().await.unwrap();
        let mut second = pool.acquire().await.unwrap();
        for connection in [&mut first, &mut second] {
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT body FROM secrets")
                    .fetch_one(&mut **connection)
                    .await
                    .unwrap(),
                "private-cache-body"
            );
        }
        for file in [&path, &path.with_extension("db-wal")] {
            let bytes = std::fs::read(file).unwrap();
            assert!(!bytes.windows(18).any(|part| part == b"private-cache-body"));
        }
        let unkeyed = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&path)
                .disable_statement_logging(),
        )
        .await;
        if let Ok(mut connection) = unkeyed {
            assert!(sqlx::query("SELECT * FROM secrets")
                .fetch_all(&mut connection)
                .await
                .is_err());
            connection.close().await.unwrap();
        }
        assert!(open_keyed_pool(&path, &ProtectedKey::test_key(72), false)
            .await
            .is_err());
        drop(first);
        drop(second);
        pool.close().await;
        let pool = open_keyed_pool(&path, &key, false).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT body FROM secrets")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "private-cache-body"
        );
        pool.close().await;
    }
}
