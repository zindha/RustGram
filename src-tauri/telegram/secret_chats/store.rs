//! Authorization-scoped checkpoints and bounded text history in SQLCipher.
//! Drafts, service messages and timed messages never enter the history table.
use super::History;
use super::{
    valid_group, BigUint, DhParams, EncryptedChatState, Exchange, HashMap, Session, Zeroizing,
};
use crate::local_data::migrations::{Migration, MigrationKind};
use sqlx::SqlitePool;

const STORAGE: &str = "Could not save or restore local secret chat state";
const INVALID: &str = "Invalid local secret chat state";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_data::{database::open_keyed_pool, key::ProtectedKey, migrations};

    #[tokio::test]
    async fn history_actions_are_atomic_and_scoped_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.db");
        let key = ProtectedKey::test_key(84);
        let pool = open_keyed_pool(&path, &key, true).await.unwrap();
        migrations::apply(&pool).await.unwrap();
        sqlx::raw_sql("INSERT INTO telegram_session (account_key,singleton,dc_id,test_mode,api_id,auth_key,user_id,is_bot) VALUES ('1',1,2,0,1,zeroblob(256),1,0),('2',1,2,0,1,zeroblob(256),2,0)").execute(&pool).await.unwrap();
        let (first, _) = Store::open(&pool, "1").await.unwrap();
        let (second, _) = Store::open(&pool, "2").await.unwrap();
        for (store, chat) in [(&first, 7), (&first, 8), (&second, 7)] {
            let s = Session::new(chat, 3, 0, Exchange::Ready(Zeroizing::new(vec![5; 256])));
            for id in [-5, 2, 3] {
                let m = super::super::SecretMessage::new(id, id == 2, id.to_string(), 0, 0);
                store
                    .commit(Record::from(&s), &History::Append(m))
                    .await
                    .unwrap();
            }
        }
        let (current, chats) = Store::open(&pool, "1").await.unwrap();
        let mut r = Record::from(&chats[&7]);
        r.received = 3;
        current
            .commit(r, &History::Delete([-5, 2, 99].into()))
            .await
            .unwrap();
        let (current, chats) = Store::open(&pool, "1").await.unwrap();
        assert_eq!(chats[&7].messages.len(), 1);
        assert_eq!(chats[&7].messages[0].random_id, 3);
        assert_eq!(chats[&7].received, 3);
        sqlx::query("CREATE TRIGGER fail_clear BEFORE DELETE ON secret_chat_messages BEGIN SELECT RAISE(ABORT,'test'); END").execute(&pool).await.unwrap();
        let mut r = Record::from(&chats[&7]);
        r.received = 5;
        assert!(current.commit(r, &History::Clear).await.is_err());
        let (current, chats) = Store::open(&pool, "1").await.unwrap();
        assert_eq!(chats[&7].received, 3);
        assert_eq!(chats[&7].messages.len(), 1);
        sqlx::query("DROP TRIGGER fail_clear")
            .execute(&pool)
            .await
            .unwrap();
        let mut r = Record::from(&chats[&7]);
        r.received = 5;
        current.commit(r, &History::Clear).await.unwrap();
        pool.close().await;
        let pool = open_keyed_pool(&path, &key, false).await.unwrap();
        let (_, chats) = Store::open(&pool, "1").await.unwrap();
        assert!(chats[&7].messages.is_empty());
        assert!(!chats[&7].uncertain && chats[&7].info.read_only);
        assert!(chats[&7].outbound().is_err());
        assert_eq!(chats[&7].received, 5);
        assert_eq!(chats[&7].info.state, EncryptedChatState::Ready);
        assert_eq!(chats[&8].messages.len(), 3);
        let (_, chats) = Store::open(&pool, "2").await.unwrap();
        assert_eq!(chats[&7].messages.len(), 3);
        pool.close().await;
    }

    #[tokio::test]
    async fn encrypted_restart_keeps_protocol_state_and_newest_128_messages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.db");
        let key = ProtectedKey::test_key(83);
        let pool = open_keyed_pool(&path, &key, true).await.unwrap();
        migrations::apply(&pool).await.unwrap();
        sqlx::raw_sql("INSERT INTO telegram_session (account_key,singleton,dc_id,test_mode,api_id,auth_key,user_id,is_bot) VALUES ('1',1,2,0,1,zeroblob(256),1,0),('2',1,2,0,1,zeroblob(256),2,0)").execute(&pool).await.unwrap();
        let (first, _) = Store::open(&pool, "1").await.unwrap();
        let (second, _) = Store::open(&pool, "2").await.unwrap();
        let mut session = Session::new(12, 3, 91, Exchange::Requested(vec![9; 256]));
        second.save(Record::from(&session)).await.unwrap();
        session.exchange = Exchange::Ready(Zeroizing::new(vec![41; 256]));
        session.info.originator = true;
        session.sent = 7;
        session.received = 4;
        session.ack = 5;
        session.info.ttl = 30;
        first.save(Record::from(&session)).await.unwrap();
        for id in 1..=130 {
            let message =
                super::super::SecretMessage::new(id, id % 2 == 0, format!("local text {id}"), 0, 0);
            first
                .commit(Record::from(&session), &History::Append(message))
                .await
                .unwrap();
        }
        for outgoing in [true, false] {
            for ttl in [0, 30] {
                let mut attachment = super::super::SecretMessage::new(
                    500, outgoing, String::new(), ttl, 123,
                );
                attachment.file = Some(std::sync::Arc::new(
                    super::super::files::Document::new("private.txt", 20).unwrap(),
                ));
                first
                    .commit(Record::from(&session), &History::Append(attachment))
                    .await
                    .unwrap();
            }
            let m = super::super::SecretMessage::new(500, outgoing, "temporary".into(), 30, 123);
            first
                .commit(Record::from(&session), &History::Append(m))
                .await
                .unwrap();
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM secret_chat_messages WHERE random_id=500"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM secret_chat_messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            128
        );
        session.uncertain = true;
        first.save(Record::from(&session)).await.unwrap();
        pool.close().await;
        let pool = open_keyed_pool(&path, &key, false).await.unwrap();
        let (old, chats) = Store::open(&pool, "1").await.unwrap();
        let saved = &chats[&12];
        assert_eq!(saved.info.ttl, 30);
        assert!(saved.info.read_only);
        assert!(saved.outbound().is_err());
        assert_eq!(saved.messages.len(), 128);
        assert_eq!(saved.messages[0].random_id, 3);
        assert!(!saved.messages[0].outgoing);
        assert_eq!(saved.messages[127].text, "local text 130");
        assert!(saved.messages[127].outgoing);
        assert!(saved.info.originator && saved.uncertain);
        assert_eq!((saved.sent, saved.received, saved.ack), (7, 4, 5));
        assert_eq!(saved.key().unwrap(), &[41; 256]);
        assert_eq!(saved.info.state, EncryptedChatState::Ready);
        let (current, _) = Store::open(&pool, "1").await.unwrap();
        assert!(old.save(Record::from(saved)).await.is_err());
        let mut stale = Record::from(saved);
        stale.sent = 5;
        assert!(current.save(stale).await.is_err());
        current.remove(12).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM secret_chat_messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert!(Store::open(&pool, "1").await.unwrap().1.is_empty());
        let (second, chats) = Store::open(&pool, "2").await.unwrap();
        assert!(matches!(chats[&12].exchange, Exchange::Requested(_)));
        assert!(chats[&12].messages.is_empty());
        sqlx::query("DELETE FROM telegram_session WHERE account_key='2'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(second.save(Record::from(&chats[&12])).await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM secret_chat_sessions")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        pool.close().await;
    }
}

pub(crate) fn migration() -> Migration {
    Migration {
        version: 24,
        description: "secret_chat_checkpoints",
        kind: MigrationKind::Up,
        sql: "
        CREATE TABLE secret_chat_owners (
            account_key TEXT PRIMARY KEY NOT NULL, epoch INTEGER NOT NULL
        );
        CREATE TABLE secret_chat_sessions (
            account_key TEXT NOT NULL, chat_id INTEGER NOT NULL, user_id INTEGER NOT NULL,
            access_hash INTEGER NOT NULL, originator INTEGER NOT NULL, phase TEXT NOT NULL,
            material BLOB NOT NULL, generator INTEGER NOT NULL, modulus BLOB NOT NULL,
            sent INTEGER NOT NULL, received INTEGER NOT NULL, ack INTEGER NOT NULL,
            uncertain INTEGER NOT NULL, PRIMARY KEY (account_key, chat_id)
        );
        CREATE TRIGGER secret_chat_logout AFTER DELETE ON telegram_session BEGIN
            DELETE FROM secret_chat_sessions WHERE account_key=OLD.account_key;
            DELETE FROM secret_chat_owners WHERE account_key=OLD.account_key;
        END;",
    }
}

pub(crate) fn history_migration() -> Migration {
    Migration {
        version: 25,
        description: "secret_chat_history",
        kind: MigrationKind::Up,
        sql: "
        CREATE TABLE secret_chat_messages (
            position INTEGER PRIMARY KEY,
            account_key TEXT NOT NULL, chat_id INTEGER NOT NULL,
            random_id INTEGER NOT NULL, outgoing INTEGER NOT NULL CHECK(outgoing IN (0,1)),
            body TEXT NOT NULL,
            UNIQUE(account_key, chat_id, outgoing, random_id),
            FOREIGN KEY(account_key,chat_id) REFERENCES secret_chat_sessions(account_key,chat_id) ON DELETE CASCADE
        );
        CREATE INDEX secret_chat_order ON secret_chat_messages(account_key,chat_id,position);
        CREATE TRIGGER secret_chat_limit AFTER INSERT ON secret_chat_messages BEGIN
            DELETE FROM secret_chat_messages WHERE account_key=NEW.account_key AND chat_id=NEW.chat_id
            AND position <= (SELECT position FROM secret_chat_messages
                WHERE account_key=NEW.account_key AND chat_id=NEW.chat_id
                ORDER BY position DESC LIMIT 1 OFFSET 128);
        END;
        CREATE TRIGGER secret_chat_clear AFTER DELETE ON secret_chat_sessions BEGIN
            DELETE FROM secret_chat_messages WHERE account_key=OLD.account_key AND chat_id=OLD.chat_id;
        END;",
    }
}

pub(crate) fn timer_migration() -> Migration {
    Migration{version:27,description:"secret_chat_timer",kind:MigrationKind::Up,
    sql:"ALTER TABLE secret_chat_sessions ADD COLUMN ttl INTEGER NOT NULL DEFAULT 0 CHECK(ttl BETWEEN 0 AND 31536000);"}
}

pub(crate) fn rotation_migration() -> Migration {
    Migration {
        version: 26,
        description: "secret_chat_rotation",
        kind: MigrationKind::Up,
        sql: "ALTER TABLE secret_chat_sessions ADD COLUMN rotation BLOB;",
    }
}

#[derive(Clone)]
pub(super) struct Store {
    pool: SqlitePool,
    account: String,
    epoch: i64,
}

impl Store {
    pub(super) fn account(&self) -> &str {
        &self.account
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct Record {
    chat_id: i32,
    user_id: i64,
    access_hash: i64,
    originator: bool,
    phase: String,
    material: Vec<u8>,
    generator: i32,
    modulus: Vec<u8>,
    pub sent: i32,
    pub received: i32,
    pub ack: i32,
    pub uncertain: bool,
    rotation: Option<Vec<u8>>,
    ttl: i32,
}

impl Drop for Record {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.material.zeroize();
        self.rotation.zeroize();
    }
}

impl From<&Session> for Record {
    fn from(s: &Session) -> Self {
        let (phase, material, generator, modulus) = match &s.exchange {
            Exchange::Requested(public) => ("requested", public.clone(), 0, vec![]),
            Exchange::Waiting(params, private) => {
                ("waiting", private.to_bytes_be(), params.g, params.p.clone())
            }
            Exchange::Ready(key) => ("ready", key.to_vec(), 0, vec![]),
        };
        Self {
            chat_id: s.info.chat_id as i32,
            user_id: s.info.user_id,
            access_hash: s.access_hash,
            originator: s.info.originator,
            phase: phase.into(),
            material,
            generator,
            modulus,
            sent: s.sent,
            received: s.received,
            ack: s.ack,
            uncertain: s.uncertain,
            ttl: s.info.ttl,
            rotation: s.rotation.as_ref().map(|rotation| {
                let mut buf = Vec::with_capacity(8192);
                serde_json::to_writer(&mut buf, rotation)
                    .expect("rotation contains only integer and byte fields written to Vec");
                buf
            }),
        }
    }
}

impl Record {
    pub fn restore(&self) -> Result<Session, String> {
        let parity = i32::from(self.originator);
        if self.user_id <= 0
            || self.sent < 0
            || self.received < 0
            || self.ack < 0
            || self.ack > self.sent
            || self.sent % 2 != parity
            || self.ack % 2 != parity
            || self.received % 2 == parity
            || !(1..=256).contains(&self.material.len())
        {
            return Err(INVALID.into());
        }
        let exchange = match self.phase.as_str() {
            "requested" if !self.originator => Exchange::Requested(self.material.clone()),
            "waiting" if self.originator && valid_group(self.generator, &self.modulus) => {
                let private = BigUint::from_bytes_be(&self.material);
                if private.bits() < 2 {
                    return Err(INVALID.into());
                }
                Exchange::Waiting(
                    DhParams {
                        p: self.modulus.clone(),
                        g: self.generator,
                        random: vec![],
                    },
                    private,
                )
            }
            "ready" if self.material.len() == 256 => {
                Exchange::Ready(Zeroizing::new(self.material.clone()))
            }
            _ => return Err(INVALID.into()),
        };
        let mut s = Session::new(self.chat_id, self.user_id, self.access_hash, exchange);
        if self.phase == "ready" {
            s.info.state = EncryptedChatState::Ready;
            if let Some(bytes) = &self.rotation {
                if bytes.len() > 8192 {
                    return Err(INVALID.into());
                }
                let rotation: super::Rotation =
                    serde_json::from_slice(bytes).map_err(|_| INVALID)?;
                if !rotation.valid() {
                    return Err(INVALID.into());
                }
                s.rotation = Some(rotation);
            } else {
                s.info.read_only = true;
            }
        } else if self.rotation.is_some()
            || self.uncertain
            || self.sent != parity
            || self.received != 1 - parity
        {
            return Err(INVALID.into());
        }
        s.info.originator = self.originator;
        s.info.ttl = self.ttl;
        s.sent = self.sent;
        s.received = self.received;
        s.ack = self.ack;
        s.uncertain = self.uncertain;
        Ok(s)
    }
}

impl Store {
    pub async fn open(
        pool: &SqlitePool,
        account: &str,
    ) -> Result<(Self, HashMap<i64, Session>), String> {
        let epoch = i64::from_le_bytes(super::random()?);
        let mut tx = pool.begin().await.map_err(|_| STORAGE)?;
        let result = sqlx::query(
            "INSERT INTO secret_chat_owners(account_key,epoch)
            SELECT account_key,? FROM telegram_session WHERE account_key=? AND singleton=1
            ON CONFLICT(account_key) DO UPDATE SET epoch=excluded.epoch",
        )
        .bind(epoch)
        .bind(account)
        .execute(&mut *tx)
        .await
        .map_err(|_| STORAGE)?;
        if result.rows_affected() != 1 {
            return Err(STORAGE.into());
        }
        let rows =
            sqlx::query_as::<_, Record>("SELECT * FROM secret_chat_sessions WHERE account_key=?")
                .bind(account)
                .fetch_all(&mut *tx)
                .await
                .map_err(|_| STORAGE)?;
        let mut sessions = HashMap::new();
        for row in rows {
            sessions.insert(i64::from(row.chat_id), row.restore()?);
        }
        let messages = sqlx::query_as::<_, (i64, i64, bool, String)>(
            "SELECT chat_id,random_id,outgoing,body FROM secret_chat_messages
             WHERE account_key=? ORDER BY chat_id,position",
        )
        .bind(account)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| STORAGE)?;
        for (chat_id, random_id, outgoing, text) in messages {
            let chat = sessions.get_mut(&chat_id).ok_or(INVALID)?;
            if chat.info.state != EncryptedChatState::Ready {
                return Err(INVALID.into());
            }
            chat.record(super::SecretMessage::new(random_id, outgoing, text, 0, 0));
        }
        tx.commit().await.map_err(|_| STORAGE)?;
        Ok((
            Self {
                pool: pool.clone(),
                account: account.into(),
                epoch,
            },
            sessions,
        ))
    }

    pub async fn save(&self, r: Record) -> Result<(), String> {
        self.commit(r, &History::Unchanged).await
    }

    // Commit the message and its sequence counters together, including pruning.
    pub async fn commit(&self, r: Record, change: &History) -> Result<(), String> {
        let mut tx = self.pool.begin().await.map_err(|_| STORAGE)?;
        // A replaced or logged-out manager must never recreate deleted state.
        let result=sqlx::query("INSERT INTO secret_chat_sessions
            (account_key,chat_id,user_id,access_hash,originator,phase,material,generator,modulus,sent,received,ack,uncertain,rotation,ttl)
            SELECT account_key,?,?,?,?,?,?,?,?,?,?,?,?,?,? FROM secret_chat_owners WHERE account_key=? AND epoch=?
            ON CONFLICT(account_key,chat_id) DO UPDATE SET access_hash=excluded.access_hash,
            phase=excluded.phase, material=excluded.material,generator=excluded.generator,modulus=excluded.modulus,
            sent=excluded.sent,received=excluded.received,ack=excluded.ack,uncertain=excluded.uncertain,rotation=excluded.rotation,ttl=excluded.ttl
            WHERE user_id=excluded.user_id AND originator=excluded.originator AND sent<=excluded.sent
            AND received<=excluded.received AND ack<=excluded.ack AND (phase=excluded.phase OR excluded.phase='ready')")
            .bind(r.chat_id).bind(r.user_id).bind(r.access_hash).bind(r.originator).bind(&r.phase)
            .bind(&r.material).bind(r.generator).bind(&r.modulus).bind(r.sent).bind(r.received).bind(r.ack)
            .bind(r.uncertain).bind(&r.rotation).bind(r.ttl).bind(&self.account).bind(self.epoch).execute(&mut *tx).await.map_err(|_|STORAGE)?;
        if result.rows_affected() != 1 {
            return Err(STORAGE.into());
        }
        if r.phase != "ready" && !matches!(change, History::Unchanged) {
            return Err(INVALID.into());
        }
        match change {
            History::Unchanged | History::Timer(_) | History::Resend(_) | History::Screenshot => (),
            History::Append(m) if m.ttl != 0 || m.file.is_some() || m.unavailable => (),
            History::Append(m) => {
                if r.uncertain && m.outgoing {
                    return Err(INVALID.into());
                }
                sqlx::query("INSERT INTO secret_chat_messages(account_key,chat_id,random_id,outgoing,body)
                         VALUES(?,?,?,?,?) ON CONFLICT(account_key,chat_id,outgoing,random_id) DO NOTHING")
                .bind(&self.account).bind(r.chat_id).bind(m.random_id).bind(m.outgoing).bind(&m.text)
                .execute(&mut *tx).await.map_err(|_|STORAGE)?;
            }
            History::Clear => {
                sqlx::query("DELETE FROM secret_chat_messages WHERE account_key=? AND chat_id=?")
                    .bind(&self.account)
                    .bind(r.chat_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| STORAGE)?;
            }
            History::Delete(ids) => {
                // Limit database work to the 128 retained rows even for a large peer vector.
                let retained = sqlx::query_scalar::<_, i64>("SELECT DISTINCT random_id FROM secret_chat_messages WHERE account_key=? AND chat_id=?")
                .bind(&self.account).bind(r.chat_id).fetch_all(&mut *tx).await.map_err(|_| STORAGE)?;
                for id in retained.into_iter().filter(|id| ids.contains(id)) {
                    sqlx::query("DELETE FROM secret_chat_messages WHERE account_key=? AND chat_id=? AND random_id=?")
                    .bind(&self.account).bind(r.chat_id).bind(id).execute(&mut *tx).await.map_err(|_| STORAGE)?;
                }
            }
        }
        tx.commit().await.map_err(|_| STORAGE.to_owned())
    }

    pub async fn remove(&self, id: i64) -> Result<(), String> {
        sqlx::query(
            "DELETE FROM secret_chat_sessions WHERE chat_id=? AND account_key IN
            (SELECT account_key FROM secret_chat_owners WHERE account_key=? AND epoch=?)",
        )
        .bind(id)
        .bind(&self.account)
        .bind(self.epoch)
        .execute(&self.pool)
        .await
        .map_err(|_| STORAGE)?;
        Ok(())
    }
}
