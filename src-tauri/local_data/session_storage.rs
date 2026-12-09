use std::io;

use sqlx::{sqlite::SqliteRow, Row, SqliteConnection, SqlitePool};
use vaegram::{
    session::Salt,
    storage::{PeerRecord, SessionData, Storage, StorageFuture, StoredState, UpdateState},
};

/// Registered by the application's encrypted database migration, never by the SDK.
pub const SCHEMA: &str = "
CREATE TABLE telegram_session (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    dc_id INTEGER NOT NULL,
    test_mode INTEGER NOT NULL CHECK (test_mode IN (0, 1)),
    addr TEXT,
    api_id INTEGER NOT NULL,
    auth_key BLOB NOT NULL CHECK (length(auth_key) = 256),
    user_id INTEGER NOT NULL,
    is_bot INTEGER NOT NULL CHECK (is_bot IN (0, 1))
);
CREATE TABLE telegram_session_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    owner INTEGER NOT NULL,
    salt INTEGER NOT NULL,
    time_offset INTEGER NOT NULL,
    pts INTEGER,
    qts INTEGER,
    date INTEGER,
    seq INTEGER,
    channels TEXT,
    CHECK ((pts IS NULL AND qts IS NULL AND date IS NULL AND seq IS NULL AND channels IS NULL)
        OR (pts IS NOT NULL AND qts IS NOT NULL AND date IS NOT NULL AND seq IS NOT NULL AND channels IS NOT NULL))
);
CREATE TABLE telegram_session_peers (
    id INTEGER PRIMARY KEY,
    access_hash INTEGER NOT NULL,
    usernames TEXT NOT NULL,
    phone_number TEXT,
    updated INTEGER NOT NULL
);
CREATE TABLE telegram_session_usernames (
    peer_id INTEGER NOT NULL REFERENCES telegram_session_peers(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    username TEXT NOT NULL,
    PRIMARY KEY (peer_id, position)
);
CREATE INDEX telegram_session_username_lookup ON telegram_session_usernames(username, peer_id);
CREATE INDEX telegram_session_phone_lookup ON telegram_session_peers(phone_number, updated DESC, id DESC);
CREATE INDEX telegram_session_peer_export ON telegram_session_peers(updated DESC, id ASC);
";

macro_rules! multi_schema {
    () => { "
CREATE TABLE telegram_session (
    account_key TEXT NOT NULL CHECK (length(trim(account_key)) > 0),
    singleton INTEGER NOT NULL CHECK (singleton = 1),
    dc_id INTEGER NOT NULL,
    test_mode INTEGER NOT NULL CHECK (test_mode IN (0, 1)),
    addr TEXT,
    api_id INTEGER NOT NULL,
    auth_key BLOB NOT NULL CHECK (length(auth_key) = 256),
    user_id INTEGER NOT NULL,
    is_bot INTEGER NOT NULL CHECK (is_bot IN (0, 1)),
    PRIMARY KEY (account_key, singleton)
);
CREATE TABLE telegram_session_state (
    account_key TEXT NOT NULL CHECK (length(trim(account_key)) > 0),
    singleton INTEGER NOT NULL CHECK (singleton = 1),
    owner INTEGER NOT NULL,
    salt INTEGER NOT NULL,
    time_offset INTEGER NOT NULL,
    pts INTEGER, qts INTEGER, date INTEGER, seq INTEGER, channels TEXT,
    PRIMARY KEY (account_key, singleton),
    CHECK ((pts IS NULL AND qts IS NULL AND date IS NULL AND seq IS NULL AND channels IS NULL)
        OR (pts IS NOT NULL AND qts IS NOT NULL AND date IS NOT NULL AND seq IS NOT NULL AND channels IS NOT NULL))
);
CREATE TABLE telegram_session_peers (
    account_key TEXT NOT NULL CHECK (length(trim(account_key)) > 0),
    id INTEGER NOT NULL,
    access_hash INTEGER NOT NULL,
    usernames TEXT NOT NULL,
    phone_number TEXT,
    updated INTEGER NOT NULL,
    PRIMARY KEY (account_key, id)
);
CREATE TABLE telegram_session_usernames (
    account_key TEXT NOT NULL CHECK (length(trim(account_key)) > 0),
    peer_id INTEGER NOT NULL,
    position INTEGER NOT NULL,
    username TEXT NOT NULL,
    PRIMARY KEY (account_key, peer_id, position),
    FOREIGN KEY (account_key, peer_id) REFERENCES telegram_session_peers(account_key, id)
        ON DELETE CASCADE ON UPDATE CASCADE
);
CREATE INDEX telegram_session_username_lookup ON telegram_session_usernames(account_key, username, peer_id);
CREATE INDEX telegram_session_phone_lookup ON telegram_session_peers(account_key, phone_number, updated DESC, id DESC);
CREATE INDEX telegram_session_peer_export ON telegram_session_peers(account_key, updated DESC, id ASC);
" };
}

#[allow(dead_code)]
pub const MULTI_SCHEMA: &str = multi_schema!();

/// Executed inside the application's encrypted migration transaction.
pub const MIGRATION_SQL: &str = concat!(
    "
ALTER TABLE telegram_session RENAME TO telegram_session_legacy;
ALTER TABLE telegram_session_state RENAME TO telegram_session_state_legacy;
ALTER TABLE telegram_session_peers RENAME TO telegram_session_peers_legacy;
ALTER TABLE telegram_session_usernames RENAME TO telegram_session_usernames_legacy;
DROP INDEX telegram_session_username_lookup;
DROP INDEX telegram_session_phone_lookup;
DROP INDEX telegram_session_peer_export;
",
    multi_schema!(),
    "
INSERT INTO telegram_session
SELECT CASE WHEN user_id > 0 THEN CAST(user_id AS TEXT) ELSE 'pending:legacy' END,
    singleton, dc_id, test_mode, addr, api_id, auth_key, user_id, is_bot
FROM telegram_session_legacy;
INSERT INTO telegram_session_state
SELECT CASE WHEN owner > 0 THEN CAST(owner AS TEXT) ELSE 'pending:legacy' END,
    singleton, owner, salt, time_offset, pts, qts, date, seq, channels
FROM telegram_session_state_legacy;
INSERT INTO telegram_session_peers
SELECT COALESCE(
    (SELECT CAST(user_id AS TEXT) FROM telegram_session_legacy WHERE user_id > 0),
    (SELECT CAST(owner AS TEXT) FROM telegram_session_state_legacy WHERE owner > 0),
    'pending:legacy'), id, access_hash, usernames, phone_number, updated
FROM telegram_session_peers_legacy;
INSERT INTO telegram_session_usernames
SELECT p.account_key, u.peer_id, u.position, u.username
FROM telegram_session_usernames_legacy u JOIN telegram_session_peers p ON p.id=u.peer_id;
DROP TABLE telegram_session_usernames_legacy;
DROP TABLE telegram_session_peers_legacy;
DROP TABLE telegram_session_state_legacy;
DROP TABLE telegram_session_legacy;
"
);

/// The application owns the keyed pool and its lifetime. Each write is durable before
/// returning; closing a client must not disconnect cache/outbox users of that pool.
#[derive(Clone)]
pub struct SqliteSessionStorage {
    pool: SqlitePool,
    namespace: std::sync::Arc<Namespace>,
}

struct Namespace {
    key: std::sync::RwLock<String>,
    // Renaming waits for in-flight operations before moving their rows.
    operations: tokio::sync::RwLock<()>,
}

fn database_error(_: sqlx::Error) -> io::Error {
    // SQLite errors may contain SQL values, trigger messages, or filesystem paths.
    io::Error::other("RustGram cannot access its protected Telegram session.")
}

fn invalid_data() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "The protected Telegram session is invalid.",
    )
}

fn decode_peer(row: SqliteRow) -> io::Result<PeerRecord> {
    let mut peer = PeerRecord::new(
        row.try_get("id").map_err(database_error)?,
        row.try_get("access_hash").map_err(database_error)?,
    );
    let names: &str = row.try_get("usernames").map_err(database_error)?;
    peer.usernames = serde_json::from_str(names).map_err(|_| invalid_data())?;
    peer.phone_number = row.try_get("phone_number").map_err(database_error)?;
    peer.updated = row.try_get("updated").map_err(database_error)?;
    Ok(peer)
}

async fn write_session(
    conn: &mut SqliteConnection,
    account_key: &str,
    session: &SessionData,
) -> io::Result<()> {
    sqlx::query("INSERT INTO telegram_session (account_key, singleton, dc_id, test_mode, addr, api_id, auth_key, user_id, is_bot)
        VALUES (?, 1, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(account_key, singleton) DO UPDATE SET
        dc_id=excluded.dc_id, test_mode=excluded.test_mode, addr=excluded.addr,
        api_id=excluded.api_id, auth_key=excluded.auth_key, user_id=excluded.user_id, is_bot=excluded.is_bot")
        .bind(account_key)
        .bind(session.dc_id)
        .bind(session.test_mode)
        .bind(session.addr.map(|addr| addr.to_string()))
        .bind(session.api_id)
        .bind(session.auth_key.as_slice())
        .bind(session.user_id)
        .bind(session.is_bot)
        .execute(conn).await.map_err(database_error)?;
    Ok(())
}

async fn write_state(
    conn: &mut SqliteConnection,
    account_key: &str,
    state: &StoredState,
) -> io::Result<()> {
    let update = state.update.as_ref();
    let channels = update
        .map(|u| serde_json::to_string(&u.channels))
        .transpose()
        .map_err(|_| invalid_data())?;
    sqlx::query("INSERT INTO telegram_session_state
        (account_key, singleton, owner, salt, time_offset, pts, qts, date, seq, channels)
        VALUES (?, 1, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(account_key, singleton) DO UPDATE SET
        owner=excluded.owner, salt=excluded.salt, time_offset=excluded.time_offset,
        pts=excluded.pts, qts=excluded.qts, date=excluded.date, seq=excluded.seq, channels=excluded.channels")
        .bind(account_key)
        .bind(state.owner).bind(state.salt.value).bind(state.salt.time_offset)
        .bind(update.map(|u| u.pts)).bind(update.map(|u| u.qts))
        .bind(update.map(|u| u.date)).bind(update.map(|u| u.seq)).bind(channels)
        .execute(conn).await.map_err(database_error)?;
    Ok(())
}

async fn write_peers(
    conn: &mut SqliteConnection,
    account_key: &str,
    peers: &[PeerRecord],
) -> io::Result<()> {
    for peer in peers {
        let names = serde_json::to_string(&peer.usernames).map_err(|_| invalid_data())?;
        sqlx::query(
            "INSERT INTO telegram_session_peers (account_key, id, access_hash, usernames, phone_number, updated)
            VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(account_key, id) DO UPDATE SET
            access_hash=excluded.access_hash, usernames=excluded.usernames,
            phone_number=excluded.phone_number, updated=excluded.updated",
        )
        .bind(account_key)
        .bind(peer.id)
        .bind(peer.access_hash)
        .bind(names)
        .bind(&peer.phone_number)
        .bind(peer.updated)
        .execute(&mut *conn)
        .await
        .map_err(database_error)?;
        sqlx::query("DELETE FROM telegram_session_usernames WHERE account_key = ? AND peer_id = ?")
            .bind(account_key)
            .bind(peer.id)
            .execute(&mut *conn)
            .await
            .map_err(database_error)?;
        // Keep all claimants. The newest (updated, id) wins at lookup, and a
        // released name automatically falls back to the next remaining holder.
        for (position, name) in peer.usernames.iter().enumerate() {
            sqlx::query("INSERT INTO telegram_session_usernames (account_key, peer_id, position, username) VALUES (?, ?, ?, ?)")
                .bind(account_key).bind(peer.id).bind(i64::try_from(position).map_err(|_| invalid_data())?).bind(name)
                .execute(&mut *conn).await.map_err(database_error)?;
        }
    }
    Ok(())
}

async fn erase_peers(conn: &mut SqliteConnection, account_key: &str) -> io::Result<()> {
    // Explicit deletion also works on connections without foreign_keys enabled.
    sqlx::query("DELETE FROM telegram_session_usernames WHERE account_key=?")
        .bind(account_key)
        .execute(&mut *conn)
        .await
        .map_err(database_error)?;
    sqlx::query("DELETE FROM telegram_session_peers WHERE account_key=?")
        .bind(account_key)
        .execute(conn)
        .await
        .map_err(database_error)?;
    Ok(())
}

async fn erase_session(conn: &mut SqliteConnection, account_key: &str) -> io::Result<()> {
    erase_peers(conn, account_key).await?;
    sqlx::query("DELETE FROM telegram_session_state WHERE account_key=?")
        .bind(account_key)
        .execute(&mut *conn)
        .await
        .map_err(database_error)?;
    sqlx::query("DELETE FROM telegram_session WHERE account_key=?")
        .bind(account_key)
        .execute(conn)
        .await
        .map_err(database_error)?;
    Ok(())
}

impl SqliteSessionStorage {
    #[allow(dead_code)]
    pub fn new(pool: SqlitePool) -> Self {
        Self::new_for(pool, "default")
    }

    pub fn new_for(pool: SqlitePool, account_key: &str) -> Self {
        assert!(
            !account_key.trim().is_empty(),
            "Account key must not be empty"
        );
        Self {
            pool,
            namespace: std::sync::Arc::new(Namespace {
                key: std::sync::RwLock::new(account_key.to_owned()),
                operations: tokio::sync::RwLock::new(()),
            }),
        }
    }

    pub fn account_key(&self) -> String {
        self.namespace.key.read().unwrap().clone()
    }

    pub async fn rename_account(&self, new_key: &str) -> io::Result<()> {
        if new_key.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Account key must not be empty",
            ));
        }
        let _operation = self.namespace.operations.write().await;
        let old_key = self.account_key();
        if old_key == new_key {
            return Ok(());
        }
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        erase_session(&mut tx, new_key).await?;
        sqlx::query("UPDATE telegram_session SET account_key=? WHERE account_key=?")
            .bind(new_key)
            .bind(&old_key)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query("UPDATE telegram_session_state SET account_key=? WHERE account_key=?")
            .bind(new_key)
            .bind(&old_key)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query("UPDATE telegram_session_peers SET account_key=? WHERE account_key=?")
            .bind(new_key)
            .bind(&old_key)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        // Also cover connections without foreign_keys enabled.
        sqlx::query("UPDATE telegram_session_usernames SET account_key=? WHERE account_key=?")
            .bind(new_key)
            .bind(&old_key)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        *self.namespace.key.write().unwrap() = new_key.to_owned();
        Ok(())
    }

    pub async fn clear_pending(pool: &SqlitePool) -> io::Result<()> {
        let mut tx = pool.begin().await.map_err(database_error)?;
        sqlx::query("DELETE FROM telegram_session_usernames WHERE account_key LIKE ?")
            .bind("pending:%")
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query("DELETE FROM telegram_session_peers WHERE account_key LIKE ?")
            .bind("pending:%")
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query("DELETE FROM telegram_session_state WHERE account_key LIKE ?")
            .bind("pending:%")
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query("DELETE FROM telegram_session WHERE account_key LIKE ?")
            .bind("pending:%")
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        tx.commit().await.map_err(database_error)
    }

    pub async fn list_signed_in(pool: &SqlitePool) -> io::Result<Vec<String>> {
        sqlx::query_scalar("SELECT account_key FROM telegram_session WHERE user_id > 0 AND account_key <> ? AND account_key NOT LIKE ? ORDER BY account_key")
            .bind("default").bind("pending:%").fetch_all(pool).await.map_err(database_error)
    }

    /// Atomically replaces only SDK-owned data, including absent session/state.
    /// Used when importing a legacy snapshot into the encrypted staging database.
    pub async fn import(
        &self,
        session: Option<SessionData>,
        state: Option<StoredState>,
        peers: Vec<PeerRecord>,
    ) -> io::Result<()> {
        let _operation = self.namespace.operations.read().await;
        let account_key = self.account_key();
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        erase_session(&mut tx, &account_key).await?;
        if let Some(session) = session.as_ref() {
            write_session(&mut tx, &account_key, session).await?;
        }
        if let Some(state) = state.as_ref() {
            write_state(&mut tx, &account_key, state).await?;
        }
        write_peers(&mut tx, &account_key, &peers).await?;
        tx.commit().await.map_err(database_error)
    }
}

impl Storage for SqliteSessionStorage {
    fn open(&self) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            // Migrations belong to startup; never invent an empty replacement here.
            sqlx::query(
                "SELECT s.account_key, t.account_key, p.account_key, u.account_key, s.singleton, t.singleton, p.id, u.peer_id
                FROM telegram_session s LEFT JOIN telegram_session_state t ON 1=1
                LEFT JOIN telegram_session_peers p ON 1=1
                LEFT JOIN telegram_session_usernames u ON 1=1 LIMIT 0",
            )
            .execute(&self.pool)
            .await
            .map_err(database_error)?;
            Ok(())
        })
    }

    fn close(&self) -> StorageFuture<'_, ()> {
        // SQLx commits every operation before returning; the pool is app-owned.
        Box::pin(async { Ok(()) })
    }

    fn delete(&self) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let mut tx = self.pool.begin().await.map_err(database_error)?;
            erase_session(&mut tx, &account_key).await?;
            tx.commit().await.map_err(database_error)
        })
    }

    fn load_session(&self) -> StorageFuture<'_, Option<SessionData>> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let row = sqlx::query("SELECT dc_id, test_mode, addr, api_id, auth_key, user_id, is_bot FROM telegram_session WHERE account_key=? AND singleton=1")
                .bind(&account_key).fetch_optional(&self.pool).await.map_err(database_error)?;
            row.map(|row| {
                let key: &[u8] = row.try_get("auth_key").map_err(database_error)?;
                let mut session = SessionData::new(
                    row.try_get("dc_id").map_err(database_error)?,
                    key.try_into().map_err(|_| invalid_data())?,
                );
                session.test_mode = row.try_get("test_mode").map_err(database_error)?;
                let addr: Option<&str> = row.try_get("addr").map_err(database_error)?;
                session.addr = addr
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| invalid_data())?;
                session.api_id = row.try_get("api_id").map_err(database_error)?;
                session.user_id = row.try_get("user_id").map_err(database_error)?;
                session.is_bot = row.try_get("is_bot").map_err(database_error)?;
                Ok(session)
            })
            .transpose()
        })
    }

    fn save_session<'a>(&'a self, session: &'a SessionData) -> StorageFuture<'a, ()> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let mut conn = self.pool.acquire().await.map_err(database_error)?;
            write_session(&mut conn, &account_key, session).await
        })
    }

    fn load_state(&self) -> StorageFuture<'_, Option<StoredState>> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let row = sqlx::query("SELECT owner, salt, time_offset, pts, qts, date, seq, channels FROM telegram_session_state WHERE account_key=? AND singleton=1")
                .bind(&account_key).fetch_optional(&self.pool).await.map_err(database_error)?;
            row.map(|row| {
                let pts: Option<i32> = row.try_get("pts").map_err(database_error)?;
                let update = if let Some(pts) = pts {
                    let channels: &str = row.try_get("channels").map_err(database_error)?;
                    Some(
                        UpdateState::new(
                            pts,
                            row.try_get("qts").map_err(database_error)?,
                            row.try_get("date").map_err(database_error)?,
                            row.try_get("seq").map_err(database_error)?,
                        )
                        .channels(
                            serde_json::from_str::<std::collections::HashMap<i64, i32>>(channels)
                                .map_err(|_| invalid_data())?,
                        ),
                    )
                } else {
                    None
                };
                Ok(StoredState::new(
                    row.try_get("owner").map_err(database_error)?,
                    Salt::new(
                        row.try_get("salt").map_err(database_error)?,
                        row.try_get("time_offset").map_err(database_error)?,
                    ),
                    update,
                ))
            })
            .transpose()
        })
    }

    fn save_state<'a>(&'a self, state: &'a StoredState) -> StorageFuture<'a, ()> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let mut conn = self.pool.acquire().await.map_err(database_error)?;
            write_state(&mut conn, &account_key, state).await
        })
    }

    fn update_peers<'a>(&'a self, peers: &'a [PeerRecord]) -> StorageFuture<'a, ()> {
        Box::pin(async move {
            if peers.is_empty() {
                return Ok(());
            }
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let mut tx = self.pool.begin().await.map_err(database_error)?;
            write_peers(&mut tx, &account_key, peers).await?;
            tx.commit().await.map_err(database_error)
        })
    }

    fn get_peer_by_id(&self, id: i64) -> StorageFuture<'_, Option<PeerRecord>> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            sqlx::query("SELECT id, access_hash, usernames, phone_number, updated FROM telegram_session_peers WHERE account_key=? AND id = ?")
                .bind(&account_key).bind(id).fetch_optional(&self.pool).await.map_err(database_error)?
                .map(decode_peer).transpose()
        })
    }

    fn get_peer_by_username<'a>(
        &'a self,
        username: &'a str,
    ) -> StorageFuture<'a, Option<PeerRecord>> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            sqlx::query(
                "SELECT p.id, p.access_hash, p.usernames, p.phone_number, p.updated
                FROM telegram_session_peers p JOIN telegram_session_usernames u ON u.account_key=p.account_key AND u.peer_id=p.id
                WHERE p.account_key=? AND u.username=? ORDER BY p.updated DESC, p.id DESC LIMIT 1",
            )
            .bind(&account_key)
            .bind(username)
            .fetch_optional(&self.pool)
            .await
            .map_err(database_error)?
            .map(decode_peer)
            .transpose()
        })
    }

    fn get_peer_by_phone_number<'a>(
        &'a self,
        phone_number: &'a str,
    ) -> StorageFuture<'a, Option<PeerRecord>> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            sqlx::query("SELECT id, access_hash, usernames, phone_number, updated
                FROM telegram_session_peers WHERE account_key=? AND phone_number=? ORDER BY updated DESC, id DESC LIMIT 1")
                .bind(&account_key).bind(phone_number).fetch_optional(&self.pool).await.map_err(database_error)?
                .map(decode_peer).transpose()
        })
    }

    fn export_peers(&self, limit: Option<usize>) -> StorageFuture<'_, Vec<PeerRecord>> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let limit = limit
                .map(|n| i64::try_from(n).unwrap_or(i64::MAX))
                .unwrap_or(-1);
            sqlx::query(
                "SELECT id, access_hash, usernames, phone_number, updated
                FROM telegram_session_peers WHERE account_key=? ORDER BY updated DESC, id ASC LIMIT ?",
            )
            .bind(&account_key)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(database_error)?
            .into_iter()
            .map(decode_peer)
            .collect()
        })
    }

    fn clear_peers(&self) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            let _operation = self.namespace.operations.read().await;
            let account_key = self.account_key();
            let mut tx = self.pool.begin().await.map_err(database_error)?;
            erase_peers(&mut tx, &account_key).await?;
            tx.commit().await.map_err(database_error)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use vaegram::storage::UpdateState;

    async fn fixture() -> SqliteSessionStorage {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(MULTI_SCHEMA).execute(&pool).await.unwrap();
        SqliteSessionStorage::new(pool)
    }

    fn session() -> SessionData {
        let mut s = SessionData::new(4, std::array::from_fn(|i| i as u8));
        s.test_mode = true;
        s.addr = Some("[2001:db8::1]:443".parse().unwrap());
        s.api_id = 12345;
        s.user_id = 777000;
        s.is_bot = true;
        s
    }

    fn assert_session(actual: Option<SessionData>, expected: &SessionData) {
        let a = actual.unwrap();
        // Never put auth keys into assertion failure output.
        assert!(a.auth_key == expected.auth_key);
        assert_eq!(
            (a.dc_id, a.test_mode, a.addr, a.api_id, a.user_id, a.is_bot),
            (
                expected.dc_id,
                expected.test_mode,
                expected.addr,
                expected.api_id,
                expected.user_id,
                expected.is_bot
            )
        );
    }

    fn state() -> StoredState {
        StoredState::new(
            777000,
            Salt::new(i64::MIN + 7, i64::MAX - 3),
            Some(
                UpdateState::new(10, 2, 1_700_000_000, 5)
                    .channels([(1234, 99), (i64::MAX, i32::MIN)]),
            ),
        )
    }

    fn peer(id: i64, updated: i64, names: &[&str], phone: Option<&str>) -> PeerRecord {
        let mut p = PeerRecord::new(id, id.wrapping_mul(7));
        p.updated = updated;
        p.usernames = names.iter().map(|name| (*name).to_owned()).collect();
        p.phone_number = phone.map(str::to_owned);
        p
    }

    #[tokio::test]
    async fn session_and_state_replace_every_field_without_stale_updates() {
        let storage = fixture().await;
        storage.open().await.unwrap();
        assert!(storage.load_session().await.unwrap().is_none());
        assert!(storage.load_state().await.unwrap().is_none());
        let mut s = session();
        storage.save_session(&s).await.unwrap();
        assert_session(storage.load_session().await.unwrap(), &s);
        s.addr = None;
        s.is_bot = false;
        s.auth_key = [0; 256];
        storage.save_session(&s).await.unwrap();
        assert_session(storage.load_session().await.unwrap(), &s);
        storage.save_state(&state()).await.unwrap();
        assert_eq!(storage.load_state().await.unwrap(), Some(state()));
        let empty = StoredState::new(0, Salt::default(), None);
        storage.save_state(&empty).await.unwrap();
        assert_eq!(storage.load_state().await.unwrap(), Some(empty));
        let zero_update = StoredState::new(1, Salt::default(), Some(UpdateState::default()));
        storage.save_state(&zero_update).await.unwrap();
        assert_eq!(storage.load_state().await.unwrap(), Some(zero_update));
    }

    #[tokio::test]
    async fn claims_rank_by_timestamp_then_larger_id_and_revert_on_release() {
        let storage = fixture().await;
        let older = peer(300, 50, &["shared", "shared", "alias"], Some("15550300"));
        let newer = peer(400, 60, &["shared"], Some("15550300"));
        let tie = peer(500, 60, &["shared"], Some("15550300"));
        storage
            .update_peers(&[tie.clone(), newer.clone(), older.clone()])
            .await
            .unwrap();
        assert_eq!(
            storage.get_peer_by_username("shared").await.unwrap(),
            Some(tie.clone())
        );
        assert_eq!(
            storage.get_peer_by_phone_number("15550300").await.unwrap(),
            Some(tie.clone())
        );
        assert_eq!(storage.get_peer_by_username("SHARED").await.unwrap(), None);
        assert_eq!(
            storage.get_peer_by_id(300).await.unwrap(),
            Some(older.clone())
        );
        assert_eq!(
            storage.export_peers(None).await.unwrap(),
            [newer.clone(), tie, older.clone()]
        );
        assert_eq!(
            storage.export_peers(Some(1)).await.unwrap(),
            [newer.clone()]
        );
        assert!(storage.export_peers(Some(0)).await.unwrap().is_empty());
        storage
            .update_peers(&[peer(500, 80, &[], None), peer(400, 70, &["renamed"], None)])
            .await
            .unwrap();
        assert_eq!(
            storage.get_peer_by_username("shared").await.unwrap(),
            Some(older.clone())
        );
        assert_eq!(
            storage.get_peer_by_phone_number("15550300").await.unwrap(),
            Some(older)
        );
        assert_eq!(storage.get_peer_by_id(-1).await.unwrap(), None);
        storage.update_peers(&[]).await.unwrap();
    }

    #[tokio::test]
    async fn clear_peers_and_delete_have_distinct_scopes_and_allow_new_login() {
        let storage = fixture().await;
        sqlx::raw_sql("CREATE TABLE app_cache (body TEXT); INSERT INTO app_cache VALUES ('kept'); CREATE TABLE app_outbox (body TEXT); INSERT INTO app_outbox VALUES ('queued');")
            .execute(&storage.pool).await.unwrap();
        storage
            .import(
                Some(session()),
                Some(state()),
                vec![peer(1, 1, &["one"], Some("123"))],
            )
            .await
            .unwrap();
        storage.clear_peers().await.unwrap();
        assert!(storage.export_peers(None).await.unwrap().is_empty());
        assert_eq!(storage.get_peer_by_username("one").await.unwrap(), None);
        assert_eq!(storage.get_peer_by_phone_number("123").await.unwrap(), None);
        assert_session(storage.load_session().await.unwrap(), &session());
        assert_eq!(storage.load_state().await.unwrap(), Some(state()));
        storage
            .update_peers(&[peer(2, 2, &["two"], None)])
            .await
            .unwrap();
        storage.delete().await.unwrap();
        storage.delete().await.unwrap();
        assert!(storage.load_session().await.unwrap().is_none());
        assert!(storage.load_state().await.unwrap().is_none());
        assert!(storage.export_peers(None).await.unwrap().is_empty());
        for table in ["app_cache", "app_outbox"] {
            // Test-owned constant identifiers; they cannot originate from user input.
            let count: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                    .fetch_one(&storage.pool)
                    .await
                    .unwrap();
            assert_eq!(count, 1);
        }
        storage.save_session(&session()).await.unwrap();
        assert_session(storage.load_session().await.unwrap(), &session());
    }

    #[tokio::test]
    async fn failed_import_and_peer_batch_roll_back_all_earlier_writes() {
        let storage = fixture().await;
        let original = peer(1, 1, &["old"], None);
        storage
            .import(Some(session()), Some(state()), vec![original.clone()])
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TRIGGER reject_peer BEFORE INSERT ON telegram_session_peers WHEN NEW.id = 99 BEGIN SELECT RAISE(ABORT, 'sensitive detail'); END;")
            .execute(&storage.pool).await.unwrap();
        let err = storage
            .import(
                None,
                None,
                vec![peer(2, 2, &["new"], None), peer(99, 3, &[], None)],
            )
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("sensitive detail"));
        assert_session(storage.load_session().await.unwrap(), &session());
        assert_eq!(storage.load_state().await.unwrap(), Some(state()));
        assert_eq!(
            storage.export_peers(None).await.unwrap(),
            [original.clone()]
        );
        assert!(storage
            .update_peers(&[peer(1, 4, &["changed"], None), peer(99, 5, &[], None)])
            .await
            .is_err());
        assert_eq!(
            storage.get_peer_by_username("old").await.unwrap(),
            Some(original)
        );
        assert_eq!(storage.get_peer_by_username("changed").await.unwrap(), None);
    }

    #[tokio::test]
    async fn import_replaces_destination_including_absent_session_and_state() {
        let storage = fixture().await;
        storage
            .import(Some(session()), Some(state()), vec![peer(1, 1, &[], None)])
            .await
            .unwrap();
        let replacement = peer(2, 2, &["two"], Some("222"));
        storage
            .import(None, None, vec![replacement.clone()])
            .await
            .unwrap();
        assert!(storage.load_session().await.unwrap().is_none());
        assert!(storage.load_state().await.unwrap().is_none());
        assert_eq!(storage.export_peers(None).await.unwrap(), [replacement]);
    }

    #[tokio::test]
    async fn close_does_not_close_shared_pool_and_reopened_database_keeps_records() {
        let dir = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("session.db"))
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        sqlx::raw_sql(MULTI_SCHEMA).execute(&pool).await.unwrap();
        let storage = SqliteSessionStorage::new(pool.clone());
        let p = peer(-1_000_000_001_234, 20, &["news", "backup"], None);
        storage
            .import(Some(session()), Some(state()), vec![p.clone()])
            .await
            .unwrap();
        storage.close().await.unwrap();
        storage.open().await.unwrap();
        assert_session(storage.load_session().await.unwrap(), &session());
        assert!(!pool.is_closed());
        pool.close().await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let reopened = SqliteSessionStorage::new(pool.clone());
        reopened.open().await.unwrap();
        assert_session(reopened.load_session().await.unwrap(), &session());
        assert_eq!(reopened.load_state().await.unwrap(), Some(state()));
        assert_eq!(
            reopened.get_peer_by_username("backup").await.unwrap(),
            Some(p)
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn failed_clear_and_logout_preserve_whole_snapshot() {
        let storage = fixture().await;
        let p = peer(7, 42, &["seven"], Some("777"));
        storage
            .import(Some(session()), Some(state()), vec![p.clone()])
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TRIGGER reject_clear BEFORE DELETE ON telegram_session_peers BEGIN SELECT RAISE(ABORT, 'private phone'); END;")
            .execute(&storage.pool).await.unwrap();
        assert!(storage.clear_peers().await.is_err());
        assert_eq!(
            storage.get_peer_by_username("seven").await.unwrap(),
            Some(p.clone())
        );
        assert!(storage.delete().await.is_err());
        assert_session(storage.load_session().await.unwrap(), &session());
        assert_eq!(storage.load_state().await.unwrap(), Some(state()));
        assert_eq!(
            storage.get_peer_by_phone_number("777").await.unwrap(),
            Some(p)
        );
    }

    #[tokio::test]
    async fn malformed_record_is_rejected_without_exposing_its_contents() {
        let storage = fixture().await;
        storage.save_session(&session()).await.unwrap();
        sqlx::query("UPDATE telegram_session SET addr = ?")
            .bind("private malformed address")
            .execute(&storage.pool)
            .await
            .unwrap();
        let err = storage.load_session().await.err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!err.to_string().contains("private"));
        let p = peer(8, 1, &["name' OR 1=1 --", "друг"], Some("'123"));
        storage
            .update_peers(std::slice::from_ref(&p))
            .await
            .unwrap();
        assert_eq!(
            storage
                .get_peer_by_username("name' OR 1=1 --")
                .await
                .unwrap(),
            Some(p.clone())
        );
        assert_eq!(
            storage.get_peer_by_phone_number("'123").await.unwrap(),
            Some(p)
        );
        assert_eq!(
            storage.get_peer_by_username("' OR 1=1 --").await.unwrap(),
            None
        );
    }
    #[tokio::test]
    async fn namespaces_isolate_all_sdk_data() {
        let a = fixture().await;
        let b = SqliteSessionStorage::new_for(a.pool.clone(), "42");
        let first = peer(1, 1, &["same"], Some("123"));
        let second = peer(1, 2, &["same"], Some("123"));
        a.import(Some(session()), Some(state()), vec![first.clone()])
            .await
            .unwrap();
        b.import(Some(session()), Some(state()), vec![second.clone()])
            .await
            .unwrap();
        assert_eq!(a.get_peer_by_username("same").await.unwrap(), Some(first));
        assert_eq!(
            b.get_peer_by_phone_number("123").await.unwrap(),
            Some(second.clone())
        );
        a.import(None, None, vec![]).await.unwrap();
        assert_session(b.load_session().await.unwrap(), &session());
        assert_eq!(b.load_state().await.unwrap(), Some(state()));
        assert_eq!(b.export_peers(None).await.unwrap(), [second]);
        a.delete().await.unwrap();
        assert_session(b.load_session().await.unwrap(), &session());
        b.clear_peers().await.unwrap();
        assert!(b.export_peers(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn rename_replaces_target_and_existing_clones_follow() {
        let source = fixture().await;
        let old_clone = source.clone();
        let target = SqliteSessionStorage::new_for(source.pool.clone(), "42");
        source
            .import(
                Some(session()),
                Some(state()),
                vec![peer(1, 1, &["source"], None)],
            )
            .await
            .unwrap();
        target
            .import(Some(session()), None, vec![peer(2, 2, &["target"], None)])
            .await
            .unwrap();
        source.rename_account("42").await.unwrap();
        assert_eq!(old_clone.account_key(), "42");
        assert_session(target.load_session().await.unwrap(), &session());
        assert_eq!(target.load_state().await.unwrap(), Some(state()));
        assert_eq!(target.get_peer_by_id(2).await.unwrap(), None);
        assert!(target
            .get_peer_by_username("source")
            .await
            .unwrap()
            .is_some());
        old_clone
            .update_peers(&[peer(3, 3, &["later"], None)])
            .await
            .unwrap();
        assert!(target
            .get_peer_by_username("later")
            .await
            .unwrap()
            .is_some());
        source.rename_account("42").await.unwrap();
        assert_session(target.load_session().await.unwrap(), &session());
        assert!(source.rename_account(" ").await.is_err());
        assert_eq!(source.account_key(), "42");
        assert!(SqliteSessionStorage::new(source.pool.clone())
            .load_session()
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn signed_in_listing_and_pending_cleanup_are_scoped() {
        let storage = fixture().await;
        for key in [
            "default",
            "20",
            "10",
            "pending:login",
            "pending:orphan",
            "unsigned",
        ] {
            let account = SqliteSessionStorage::new_for(storage.pool.clone(), key);
            let mut s = session();
            if key == "unsigned" {
                s.user_id = 0;
            }
            account
                .import(
                    if key == "pending:orphan" {
                        None
                    } else {
                        Some(s)
                    },
                    Some(state()),
                    vec![peer(1, 1, &["name"], None)],
                )
                .await
                .unwrap();
        }
        assert_eq!(
            SqliteSessionStorage::list_signed_in(&storage.pool)
                .await
                .unwrap(),
            ["10", "20"]
        );
        SqliteSessionStorage::clear_pending(&storage.pool)
            .await
            .unwrap();
        for key in ["pending:login", "pending:orphan"] {
            let account = SqliteSessionStorage::new_for(storage.pool.clone(), key);
            assert!(account.load_session().await.unwrap().is_none());
            assert!(account.load_state().await.unwrap().is_none());
            assert!(account.export_peers(None).await.unwrap().is_empty());
        }
        assert_session(storage.load_session().await.unwrap(), &session());
        assert_eq!(
            storage
                .get_peer_by_username("name")
                .await
                .unwrap()
                .unwrap()
                .id,
            1
        );
    }

    #[tokio::test]
    async fn singleton_migration_preserves_records_and_removes_legacy_tables() {
        for user_id in [777000_i64, 0] {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            sqlx::raw_sql(SCHEMA).execute(&pool).await.unwrap();
            let mut s = session();
            s.user_id = user_id;
            sqlx::query("INSERT INTO telegram_session VALUES (1, ?, ?, ?, ?, ?, ?, ?)")
                .bind(s.dc_id)
                .bind(s.test_mode)
                .bind(s.addr.map(|a| a.to_string()))
                .bind(s.api_id)
                .bind(s.auth_key.as_slice())
                .bind(s.user_id)
                .bind(s.is_bot)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO telegram_session_state VALUES (1, ?, 7, 8, NULL, NULL, NULL, NULL, NULL)").bind(user_id).execute(&pool).await.unwrap();
            sqlx::raw_sql("INSERT INTO telegram_session_peers VALUES (1, 7, '[\"old\"]', '123', 9); INSERT INTO telegram_session_usernames VALUES (1, 0, 'old');").execute(&pool).await.unwrap();
            let mut tx = pool.begin().await.unwrap();
            sqlx::raw_sql(MIGRATION_SQL)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let key = if user_id > 0 {
                user_id.to_string()
            } else {
                "pending:legacy".to_owned()
            };
            let storage = SqliteSessionStorage::new_for(pool.clone(), &key);
            storage.open().await.unwrap();
            assert_session(storage.load_session().await.unwrap(), &s);
            assert_eq!(
                storage.load_state().await.unwrap(),
                Some(StoredState::new(user_id, Salt::new(7, 8), None))
            );
            assert_eq!(
                storage.get_peer_by_username("old").await.unwrap(),
                Some(peer(1, 9, &["old"], Some("123")))
            );
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table' AND name LIKE 'telegram_session%_legacy'").fetch_one(&pool).await.unwrap();
            assert_eq!(count, 0);
        }
    }
    #[tokio::test]
    async fn failed_rename_preserves_both_namespaces_and_clone_key() {
        let source = fixture().await;
        let clone = source.clone();
        let target = SqliteSessionStorage::new_for(source.pool.clone(), "42");
        source
            .import(
                Some(session()),
                Some(state()),
                vec![peer(1, 1, &["source"], None)],
            )
            .await
            .unwrap();
        target
            .import(
                Some(session()),
                Some(state()),
                vec![peer(2, 2, &["target"], None)],
            )
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TRIGGER reject_rename BEFORE UPDATE ON telegram_session_peers BEGIN SELECT RAISE(ABORT, 'sensitive detail'); END;")
            .execute(&source.pool).await.unwrap();
        let error = source.rename_account("42").await.unwrap_err();
        assert!(!error.to_string().contains("sensitive detail"));
        assert_eq!(clone.account_key(), "default");
        assert_session(source.load_session().await.unwrap(), &session());
        assert_eq!(source.load_state().await.unwrap(), Some(state()));
        assert!(source
            .get_peer_by_username("source")
            .await
            .unwrap()
            .is_some());
        assert_session(target.load_session().await.unwrap(), &session());
        assert_eq!(target.load_state().await.unwrap(), Some(state()));
        assert!(target
            .get_peer_by_username("target")
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn open_rejects_singleton_schema_instead_of_using_unscoped_rows() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(SCHEMA).execute(&pool).await.unwrap();
        assert!(SqliteSessionStorage::new(pool).open().await.is_err());
    }
}
