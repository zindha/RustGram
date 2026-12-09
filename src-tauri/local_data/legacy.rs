use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sqlx::{Connection, SqliteConnection, SqlitePool};
use vaegram::storage::{FileStorage, Storage};

use super::{
    database, key::ProtectedKey, migrations, session_storage::SqliteSessionStorage, StartupError,
};

pub struct LocalDatabase {
    pub pool: SqlitePool,
    _lock: File,
}

#[derive(Serialize, Deserialize)]
struct Marker {
    version: u8,
    validated: bool,
    legacy_database: bool,
}

fn save_marker(path: &Path, marker: &Marker) -> Result<(), StartupError> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(StartupError::Migration)?)
        .map_err(|_| StartupError::Migration)?;
    file.write_all(&serde_json::to_vec(marker).map_err(|_| StartupError::Migration)?)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|_| StartupError::Migration)?;
    file.persist(path).map_err(|_| StartupError::Migration)?;
    Ok(())
}
fn exists(path: &Path) -> Result<bool, StartupError> {
    path.try_exists().map_err(|_| StartupError::Recovery)
}
fn remove(path: &Path) -> Result<(), StartupError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(StartupError::Migration),
    }
}
fn plain(path: &Path) -> Result<bool, StartupError> {
    let mut file = File::open(path).map_err(|_| StartupError::Database)?;
    let mut header = [0; 16];
    file.read_exact(&mut header)
        .map_err(|_| StartupError::Database)?;
    Ok(&header == b"SQLite format 3\0")
}
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}
fn acquire_lock(path: &Path) -> Result<File, StartupError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(path).map_err(|_| StartupError::Busy)
}

// A durable marker precedes key creation. Original sources remain authoritative until validation.
pub async fn open(config: &Path, session_dir: &Path) -> Result<LocalDatabase, StartupError> {
    fs::create_dir_all(config)
        .and_then(|_| fs::create_dir_all(session_dir))
        .map_err(|_| StartupError::Database)?;
    let lock = acquire_lock(&session_dir.join("local-data.lock"))?;
    let path = config.join("plusgram.db");
    let staging = config.join("plusgram.encrypted.pending");
    let backup = config.join("plusgram.plaintext.recovery");
    let marker_path = session_dir.join("local-data-migration.json");
    let key_path = session_dir.join("local-data.dpapi");
    let session_path = session_dir.join("rustgram.session");
    let marker: Option<Marker> = if exists(&marker_path)? {
        let marker: Marker =
            serde_json::from_slice(&fs::read(&marker_path).map_err(|_| StartupError::Recovery)?)
                .map_err(|_| StartupError::Recovery)?;
        if marker.version != 1 {
            return Err(StartupError::Recovery);
        }
        Some(marker)
    } else {
        None
    };
    let active = exists(&path)?;
    let active_plain = active && plain(&path)?;
    let key = ProtectedKey::load(&key_path)?;
    if marker.is_none() && active && !active_plain {
        let key = key.ok_or(StartupError::Recovery)?;
        let pool = database::open_keyed_pool(&path, &key, false).await?;
        migrations::apply(&pool).await?;
        return Ok(LocalDatabase { pool, _lock: lock });
    }
    if marker.is_none() && (exists(&staging)? || exists(&backup)? || (key.is_some() && !active)) {
        return Err(StartupError::Recovery);
    }
    let mut marker = match marker {
        Some(marker) => marker,
        None => {
            let marker = Marker {
                version: 1,
                validated: false,
                legacy_database: active_plain,
            };
            save_marker(&marker_path, &marker)?;
            marker
        }
    };
    // Never invent a key for a validated database, backup, or encrypted staging file.
    let key = match key {
        Some(key) => key,
        None if !marker.validated
            && !exists(&staging)?
            && !exists(&backup)?
            && (!active || active_plain) =>
        {
            ProtectedKey::generate_and_store(&key_path)?
        }
        None => return Err(StartupError::Recovery),
    };
    if !marker.validated {
        if exists(&backup)? || (active && !active_plain) {
            return Err(StartupError::Recovery);
        }
        if marker.legacy_database && !active_plain {
            return Err(StartupError::Recovery);
        }
        // An incomplete encrypted stage is never promoted; recreate only while sources remain intact.
        for suffix in ["", "-wal", "-shm", "-journal"] {
            remove(&sidecar(&staging, suffix))?;
        }
        if marker.legacy_database {
            export_database(&path, &staging, &key).await?;
        }
        let stage = database::open_keyed_pool(&staging, &key, true).await?;
        let result = async {
            migrations::apply(&stage).await?;
            if exists(&session_path)? {
                import_session(session_dir, &stage).await?;
            }
            let mut connection = stage.acquire().await.map_err(|_| StartupError::Migration)?;
            database::verify(&mut connection).await?;
            checkpoint(&mut connection).await?;
            Ok::<_, StartupError>(())
        }
        .await;
        stage.close().await;
        result?;
        OpenOptions::new()
            .write(true)
            .open(&staging)
            .and_then(|file| file.sync_all())
            .map_err(|_| StartupError::Migration)?;
        marker.validated = true;
        save_marker(&marker_path, &marker)?;
    }
    promote(&path, &staging, &backup, &marker)?;
    let pool = database::open_keyed_pool(&path, &key, false).await?;
    let result = async {
        let mut connection = pool.acquire().await.map_err(|_| StartupError::Migration)?;
        database::verify(&mut connection).await?;
        migrations::apply(&pool).await?;
        Ok::<_, StartupError>(())
    }
    .await;
    if let Err(error) = result {
        pool.close().await;
        return Err(error);
    }
    // Promotion is verified. Recovery material is retired only now; failed cleanup is retried next startup.
    for suffix in ["", "-wal", "-shm", "-journal"] {
        remove(&sidecar(&backup, suffix))?;
    }
    remove(&session_path)?;
    remove(&session_dir.join("rustgram.session.lock"))?;
    remove(&marker_path)?;
    Ok(LocalDatabase { pool, _lock: lock })
}

fn promote(
    path: &Path,
    staging: &Path,
    backup: &Path,
    marker: &Marker,
) -> Result<(), StartupError> {
    if !marker.validated {
        return Err(StartupError::Recovery);
    }
    if exists(staging)? {
        if exists(path)? {
            if !marker.legacy_database || !plain(path)? || exists(backup)? {
                return Err(StartupError::Recovery);
            }
            fs::rename(path, backup).map_err(|_| StartupError::Migration)?;
        }
        // Also finish these moves after a crash between the original DB rename and sidecar moves.
        for suffix in ["-wal", "-shm", "-journal"] {
            let source = sidecar(path, suffix);
            if exists(&source)? {
                fs::rename(source, sidecar(backup, suffix)).map_err(|_| StartupError::Migration)?;
            }
        }
        fs::rename(staging, path).map_err(|_| StartupError::Migration)?;
    } else if !exists(path)? || plain(path)? {
        return Err(StartupError::Recovery);
    }
    Ok(())
}

async fn checkpoint(connection: &mut SqliteConnection) -> Result<(), StartupError> {
    let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(connection)
        .await
        .map_err(|_| StartupError::Migration)?;
    if busy != 0 {
        return Err(StartupError::Busy);
    }
    Ok(())
}

async fn export_database(
    source: &Path,
    destination: &Path,
    key: &ProtectedKey,
) -> Result<(), StartupError> {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(source)
        .create_if_missing(false)
        .busy_timeout(std::time::Duration::from_secs(10));
    use sqlx::ConnectOptions;
    let mut source = SqliteConnection::connect_with(&options.disable_statement_logging())
        .await
        .map_err(|_| StartupError::Migration)?;
    checkpoint(&mut source).await?;
    // SQLite's ATTACH on this build requires the encrypted target path to exist.
    // A zero-length file is initialized with SQLCipher's own header on first write.
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(destination)
        .map_err(|_| StartupError::Migration)?;
    // SQLCipher parses the key expression as SQL text; an app-controlled path and
    // hex key are quoted explicitly. Statement logging stays disabled for this connection.
    let destination = destination.to_string_lossy().replace('\'', "''");
    let attach = zeroize::Zeroizing::new(format!(
        "ATTACH DATABASE '{}' AS encrypted KEY \"{}\"",
        destination,
        key.raw_key().as_str()
    ));
    sqlx::query(sqlx::AssertSqlSafe(attach.as_str().to_owned()))
        .execute(&mut source)
        .await
        .map_err(|_| StartupError::Migration)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut source)
        .await
        .map_err(|_| StartupError::Migration)?;
    let result = async {
        sqlx::query("SELECT sqlcipher_export('encrypted')")
            .execute(&mut source)
            .await
            .map_err(|_| StartupError::Migration)?;
        let tables: Vec<String> = sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
            .fetch_all(&mut source).await.map_err(|_| StartupError::Migration)?;
        for table in tables {
            // Identifiers come from SQLite's schema; double every quote before identifier interpolation.
            let name = table.replace('"', "\"\"");
            let query = format!("SELECT (SELECT count(*) FROM main.\"{name}\") = (SELECT count(*) FROM encrypted.\"{name}\")");
            let equal: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(query)).fetch_one(&mut source).await.map_err(|_| StartupError::Migration)?;
            if !equal { return Err(StartupError::Migration); }
        }
        Ok::<_, StartupError>(())
    }.await;
    if result.is_err() {
        let _ = sqlx::query("ROLLBACK").execute(&mut source).await;
        return result;
    }
    sqlx::query("COMMIT")
        .execute(&mut source)
        .await
        .map_err(|_| StartupError::Migration)?;
    sqlx::query("DETACH DATABASE encrypted")
        .execute(&mut source)
        .await
        .map_err(|_| StartupError::Migration)?;
    source.close().await.map_err(|_| StartupError::Migration)?;
    Ok(())
}

async fn import_session(directory: &Path, pool: &SqlitePool) -> Result<(), StartupError> {
    let old = FileStorage::new(directory.join("rustgram"));
    // FileStorage may report and tolerate a torn record; migration must not silently discard it.
    let damaged = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = damaged.clone();
    old.set_reporter(std::sync::Arc::new(move |_| {
        flag.store(true, std::sync::atomic::Ordering::Release);
    }));
    old.open().await.map_err(|_| StartupError::Migration)?;
    let result = async {
        let session = old
            .load_session()
            .await
            .map_err(|_| StartupError::Migration)?;
        let state = old
            .load_state()
            .await
            .map_err(|_| StartupError::Migration)?;
        let peers = old
            .export_peers(None)
            .await
            .map_err(|_| StartupError::Migration)?;
        if damaged.load(std::sync::atomic::Ordering::Acquire) {
            return Err(StartupError::Migration);
        }
        let account = session
            .as_ref()
            .map(|session| session.user_id.to_string())
            .filter(|id| id != "0")
            .unwrap_or_else(|| "legacy:import".to_owned());
        SqliteSessionStorage::new_for(pool.clone(), &account)
            .import(session, state, peers)
            .await
            .map_err(|_| StartupError::Migration)
    }
    .await;
    old.close().await.map_err(|_| StartupError::Migration)?;
    result
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use vaegram::session::Salt;
    use vaegram::storage::{PeerRecord, SessionData, StoredState, UpdateState};

    async fn legacy_database(path: &Path) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        for migration in crate::migrations()
            .into_iter()
            .filter(|migration| migration.version <= 6)
        {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        sqlx::raw_sql("INSERT INTO privacy_settings VALUES('example','keep');
            INSERT INTO custom_categories(name,position) VALUES('Work',0);
            INSERT INTO accounts VALUES('42','phone','Owner',1);
            INSERT INTO conversation_state(account_id) VALUES('42');
            INSERT INTO conversation_chats(account_id,id,title,unread_count,read_inbox_max_id,read_outbox_max_id,last_message_id,last_message_date,revision) VALUES('42','7','Chat',0,0,0,10,10,1);
            INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,document_name,has_document,date,edit_date,revision) VALUES('42','7',10,'saved body',0,NULL,0,10,NULL,1);
            INSERT INTO conversation_tombstones VALUES('42','7',9,1,1);
            INSERT INTO outbox(account_id,client_id,chat_id,text,random_id,created_at,updated_at,state) VALUES('42','send-1','7','pending body',123,1,1,'uncertain');")
            .execute(&pool).await.unwrap();
        pool.close().await;
    }
    async fn legacy_session(directory: &Path) {
        let storage = FileStorage::new(directory.join("rustgram"));
        let mut session = SessionData::new(2, [73; 256]);
        session.user_id = 42;
        session.api_id = 100;
        storage.save_session(&session).await.unwrap();
        storage
            .save_state(&StoredState::new(
                42,
                Salt::new(500, 3),
                Some(UpdateState::new(10, 11, 12, 13).channels([(99, 7)])),
            ))
            .await
            .unwrap();
        storage
            .update_peers(&[PeerRecord::new(7, 889)])
            .await
            .unwrap();
        storage.close().await.unwrap();
    }

    #[tokio::test]
    async fn full_legacy_migration_preserves_content_pending_identity_and_session_on_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config");
        let session = directory.path().join("local");
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&session).unwrap();
        legacy_database(&config.join("plusgram.db")).await;
        legacy_session(&session).await;
        let database = open(&config, &session).await.unwrap();
        let pool = &database.pool;
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT text FROM conversation_messages")
                .fetch_one(pool)
                .await
                .unwrap(),
            "saved body"
        );
        assert_eq!(
            sqlx::query_as::<_, (String, i64, String)>(
                "SELECT client_id,random_id,state FROM outbox"
            )
            .fetch_one(pool)
            .await
            .unwrap(),
            ("send-1".into(), 123, "uncertain".into())
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT name FROM custom_categories")
                .fetch_one(pool)
                .await
                .unwrap(),
            "Work"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT value FROM privacy_settings WHERE key='example'"
            )
            .fetch_one(pool)
            .await
            .unwrap(),
            "keep"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM conversation_tombstones")
                .fetch_one(pool)
                .await
                .unwrap(),
            1
        );
        let store = SqliteSessionStorage::new_for(pool.clone(), "42");
        assert_eq!(
            store.load_session().await.unwrap().unwrap().auth_key,
            [73; 256]
        );
        assert_eq!(
            store
                .load_state()
                .await
                .unwrap()
                .unwrap()
                .update
                .unwrap()
                .channels
                .get(&99),
            Some(&7)
        );
        assert_eq!(
            store.get_peer_by_id(7).await.unwrap().unwrap().access_hash,
            889
        );
        assert!(!session.join("rustgram.session").exists());
        assert!(!config.join("plusgram.plaintext.recovery").exists());
        assert!(!plain(&config.join("plusgram.db")).unwrap());
        database.pool.close().await;
        drop(database);
        let reopened = open(&config, &session).await.unwrap();
        assert_eq!(
            SqliteSessionStorage::new_for(reopened.pool.clone(), "42")
                .load_session()
                .await
                .unwrap()
                .unwrap()
                .user_id,
            42
        );
        reopened.pool.close().await;
    }

    #[tokio::test]
    async fn session_only_and_fresh_install_initialize_without_losing_credentials() {
        for has_session in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let config = directory.path().join("config");
            let session = directory.path().join("local");
            fs::create_dir_all(&session).unwrap();
            if has_session {
                legacy_session(&session).await;
            }
            let database = open(&config, &session).await.unwrap();
            let loaded = SqliteSessionStorage::new_for(database.pool.clone(), "42")
                .load_session()
                .await
                .unwrap();
            assert_eq!(loaded.map(|data| data.user_id), has_session.then_some(42));
            assert!(
                open(&config, &session).await.is_err(),
                "a second process cannot share the storage"
            );
            database.pool.close().await;
        }
    }

    #[tokio::test]
    async fn missing_damaged_or_wrong_keys_never_reset_existing_data() {
        let directory = tempfile::tempdir().unwrap();
        let database = open(directory.path(), directory.path()).await.unwrap();
        sqlx::query("INSERT INTO privacy_settings VALUES('marker','retained')")
            .execute(&database.pool)
            .await
            .unwrap();
        database.pool.close().await;
        drop(database);
        let key = fs::read(directory.path().join("local-data.dpapi")).unwrap();
        fs::remove_file(directory.path().join("local-data.dpapi")).unwrap();
        assert!(open(directory.path(), directory.path()).await.is_err());
        assert!(!directory.path().join("local-data.dpapi").exists());
        fs::write(directory.path().join("local-data.dpapi"), b"broken").unwrap();
        assert!(open(directory.path(), directory.path()).await.is_err());
        fs::remove_file(directory.path().join("local-data.dpapi")).unwrap();
        ProtectedKey::generate_and_store(&directory.path().join("local-data.dpapi")).unwrap();
        assert!(open(directory.path(), directory.path()).await.is_err());
        fs::write(directory.path().join("local-data.dpapi"), key).unwrap();
        let database = open(directory.path(), directory.path()).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT value FROM privacy_settings WHERE key='marker'"
            )
            .fetch_one(&database.pool)
            .await
            .unwrap(),
            "retained"
        );
        database.pool.close().await;
    }

    #[tokio::test]
    async fn corrupt_legacy_session_fails_closed_and_can_be_retried() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        legacy_database(&path.join("plusgram.db")).await;
        fs::write(path.join("rustgram.session"), b"not a session").unwrap();
        assert!(open(path, path).await.is_err());
        assert!(plain(&path.join("plusgram.db")).unwrap());
        assert_eq!(
            fs::read(path.join("rustgram.session")).unwrap(),
            b"not a session"
        );
        fs::remove_file(path.join("rustgram.session")).unwrap();
        legacy_session(path).await;
        let database = open(path, path).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT random_id FROM outbox")
                .fetch_one(&database.pool)
                .await
                .unwrap(),
            123
        );
        database.pool.close().await;
    }

    #[tokio::test]
    async fn interrupted_fresh_and_legacy_promotion_boundaries_resume() {
        // Restart before key creation, after key creation, with unvalidated stage,
        // after validation, after source rename, and after final promotion.
        for point in 0..6 {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path();
            let database = path.join("plusgram.db");
            let stage = path.join("plusgram.encrypted.pending");
            let marker_path = path.join("local-data-migration.json");
            let key_path = path.join("local-data.dpapi");
            let legacy = point >= 2;
            if legacy {
                legacy_database(&database).await;
            }
            let mut marker = Marker {
                version: 1,
                validated: false,
                legacy_database: legacy,
            };
            save_marker(&marker_path, &marker).unwrap();
            if point >= 1 {
                ProtectedKey::generate_and_store(&key_path).unwrap();
            }
            if point >= 2 {
                let key = ProtectedKey::load(&key_path).unwrap().unwrap();
                export_database(&database, &stage, &key).await.unwrap();
                let pool = database::open_keyed_pool(&stage, &key, false)
                    .await
                    .unwrap();
                migrations::apply(&pool).await.unwrap();
                pool.close().await;
                if point >= 3 {
                    marker.validated = true;
                    save_marker(&marker_path, &marker).unwrap();
                }
                if point >= 4 {
                    fs::rename(&database, path.join("plusgram.plaintext.recovery")).unwrap();
                }
                if point >= 5 {
                    fs::rename(&stage, &database).unwrap();
                }
            }
            let opened = open(path, path).await.unwrap();
            if legacy {
                assert_eq!(
                    sqlx::query_scalar::<_, i64>("SELECT random_id FROM outbox")
                        .fetch_one(&opened.pool)
                        .await
                        .unwrap(),
                    123
                );
            }
            assert!(!marker_path.exists());
            opened.pool.close().await;
        }
    }
}
