use crate::local_data::{
    migrations::{Migration, MigrationKind},
    retention,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Sqlite, SqliteConnection, SqlitePool, Transaction};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStatus {
    Queued,
    Sending,
    Uncertain,
    Sent,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OutboxMedia {
    pub asset_id: String,
    pub kind: String,
    // Decimal string preserves the full MTProto 64-bit identity across IPC.
    pub random_id: String,
    pub message_id: Option<i32>,
}

pub fn media_migrations() -> Vec<Migration> {
    vec![Migration {
        version: 17,
        description: "immutable_outbox_media",
        kind: MigrationKind::Up,
        sql: "ALTER TABLE outbox ADD COLUMN media TEXT NOT NULL DEFAULT '[]';
        ALTER TABLE outbox ADD COLUMN media_acks TEXT NOT NULL DEFAULT '{}';
        CREATE TRIGGER outbox_immutable_media BEFORE UPDATE OF media ON outbox
        WHEN NEW.media<>OLD.media BEGIN SELECT RAISE(ABORT,'Immutable outbox media'); END;
        CREATE TRIGGER outbox_unique_media_identity BEFORE INSERT ON outbox
        WHEN EXISTS(SELECT 1 FROM json_each(NEW.media) n JOIN outbox o ON o.account_id=NEW.account_id
          JOIN json_each(o.media) p ON json_extract(p.value,'$.randomId')=json_extract(n.value,'$.randomId'))
          OR EXISTS(SELECT 1 FROM json_each(NEW.media) n JOIN outbox o ON o.account_id=NEW.account_id
            AND CAST(json_extract(n.value,'$.randomId') AS INTEGER)=o.random_id)
          OR EXISTS(SELECT 1 FROM outbox o JOIN json_each(o.media) p WHERE o.account_id=NEW.account_id
            AND CAST(json_extract(p.value,'$.randomId') AS INTEGER)=NEW.random_id)
        BEGIN SELECT RAISE(ABORT,'Duplicate outbox identity'); END;",
    }]
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OutboxItem {
    pub account_id: String,
    pub client_id: String,
    pub chat_id: String,
    pub text: String,
    #[serde(default)]
    pub entities: Vec<crate::telegram::cache::MessageEntityView>,
    #[serde(default)]
    pub media: Vec<OutboxMedia>,
    pub reply_to_id: Option<i32>,
    pub silent: bool,
    pub schedule_date: Option<i64>,
    pub send_when_online: bool,
    pub sequence: i64,
    pub state: OutboxStatus,
    pub created_at: i64,
    pub updated_at: i64,
    pub attempts: i32,
    pub next_attempt_at: Option<i64>,
    pub message_id: Option<i32>,
    pub message_date: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub can_retry: bool,
    pub can_cancel: bool,
    pub cache_synced: bool,
    pub revision: i64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SendOptions {
    pub silent: bool,
    pub schedule_date: Option<i64>,
    pub send_when_online: bool,
}

#[derive(Clone, Debug)]
pub struct StoredOutbox {
    pub item: OutboxItem,
    pub random_id: i64,
    pub ever_uncertain: bool,
    pub automatic_attempts: i32,
}

#[derive(Clone, Debug)]
pub struct AttemptFailure {
    pub code: String,
    pub message: String,
    pub retry_at: Option<i64>,
    pub uncertain: bool,
    pub retryable: bool,
}

pub fn migrations() -> Vec<Migration> {
    vec![Migration {
        version: 6,
        description: "account_durable_outbox",
        kind: MigrationKind::Up,
        sql: "CREATE TABLE IF NOT EXISTS outbox (
            sequence INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id TEXT NOT NULL CHECK(length(account_id)>0),
            client_id TEXT NOT NULL CHECK(length(client_id)>0),
            chat_id TEXT NOT NULL CHECK(length(chat_id)>0),
            text TEXT NOT NULL CHECK(length(text)>0),
            random_id INTEGER NOT NULL CHECK(random_id<>0),
            state TEXT NOT NULL DEFAULT 'queued'
                CHECK(state IN ('queued','sending','uncertain','sent','failed','cancelled')),
            created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
            automatic_attempts INTEGER NOT NULL DEFAULT 0 CHECK(automatic_attempts>=0),
            next_attempt_at INTEGER, message_id INTEGER CHECK(message_id>0),
            message_date INTEGER, error_code TEXT, error_message TEXT,
            retryable INTEGER NOT NULL DEFAULT 1 CHECK(retryable IN (0,1)),
            ever_uncertain INTEGER NOT NULL DEFAULT 0 CHECK(ever_uncertain IN (0,1)),
            cache_synced INTEGER NOT NULL DEFAULT 0 CHECK(cache_synced IN (0,1)),
            revision INTEGER NOT NULL DEFAULT 1 CHECK(revision>0),
            UNIQUE(account_id,client_id), UNIQUE(account_id,random_id)
        );
        CREATE INDEX IF NOT EXISTS outbox_account_order ON outbox(account_id,sequence);
        CREATE INDEX IF NOT EXISTS outbox_peer_order ON outbox(account_id,chat_id,sequence)
            WHERE state IN ('queued','sending','uncertain','failed');
        CREATE INDEX IF NOT EXISTS outbox_ready_state ON outbox(account_id,state,next_attempt_at,sequence);
        CREATE INDEX IF NOT EXISTS outbox_pending_cache ON outbox(account_id,sequence)
            WHERE state='sent' AND cache_synced=0;
        CREATE INDEX IF NOT EXISTS outbox_acknowledged ON outbox(account_id,chat_id,message_id);
        CREATE TRIGGER IF NOT EXISTS outbox_immutable_payload
        BEFORE UPDATE OF account_id,client_id,chat_id,text,random_id ON outbox
        WHEN NEW.account_id<>OLD.account_id OR NEW.client_id<>OLD.client_id
          OR NEW.chat_id<>OLD.chat_id OR NEW.text<>OLD.text OR NEW.random_id<>OLD.random_id
        BEGIN SELECT RAISE(ABORT,'Immutable outbox binding'); END;",
    }]
}

// Never include query parameters or message bodies in native diagnostics.
fn database_error(error: sqlx::Error) -> String {
    match &error {
        sqlx::Error::Database(error) => {
            eprintln!("Outbox database error (code {:?})", error.code())
        }
        _ => eprintln!("Outbox database operation failed"),
    }
    "Unable to access the outgoing message queue".into()
}

#[derive(FromRow)]
struct Row {
    account_id: String,
    client_id: String,
    chat_id: String,
    text: String,
    entities: Option<String>,
    reply_to_id: Option<i32>,
    silent: bool,
    schedule_date: Option<i64>,
    send_when_online: bool,
    random_id: i64,
    sequence: i64,
    state: String,
    created_at: i64,
    updated_at: i64,
    attempts: i32,
    automatic_attempts: i32,
    next_attempt_at: Option<i64>,
    message_id: Option<i32>,
    message_date: Option<i64>,
    error_code: Option<String>,
    error_message: Option<String>,
    retryable: bool,
    ever_uncertain: bool,
    cache_synced: bool,
    revision: i64,
    media: String,
    media_acks: String,
}

impl Row {
    fn stored(self) -> Result<StoredOutbox, String> {
        let mut media: Vec<OutboxMedia> = serde_json::from_str(&self.media)
            .map_err(|_| "Invalid outgoing attachments".to_owned())?;
        let acknowledgements: std::collections::BTreeMap<String, i32> =
            serde_json::from_str(&self.media_acks)
                .map_err(|_| "Invalid attachment acknowledgements".to_owned())?;
        for attachment in &mut media {
            attachment.message_id = acknowledgements.get(&attachment.random_id).copied();
        }
        // Media captions are JSON strings in the existing nonempty immutable text
        // column, allowing genuinely empty captions without changing old migrations.
        let text = if media.is_empty() {
            self.text
        } else {
            serde_json::from_str(&self.text).map_err(|_| "Invalid outgoing caption".to_owned())?
        };
        let state = match self.state.as_str() {
            "queued" => OutboxStatus::Queued,
            "sending" => OutboxStatus::Sending,
            "uncertain" => OutboxStatus::Uncertain,
            "sent" => OutboxStatus::Sent,
            "failed" => OutboxStatus::Failed,
            "cancelled" => OutboxStatus::Cancelled,
            _ => return Err("Invalid outgoing message state".into()),
        };
        Ok(StoredOutbox {
            random_id: self.random_id,
            ever_uncertain: self.ever_uncertain,
            automatic_attempts: self.automatic_attempts,
            item: OutboxItem {
                account_id: self.account_id,
                client_id: self.client_id,
                chat_id: self.chat_id,
                text,
                media,
                entities: self
                    .entities
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .map_err(|_| "Invalid outgoing message entities".to_owned())?
                    .unwrap_or_default(),
                reply_to_id: self.reply_to_id,
                silent: self.silent,
                schedule_date: self.schedule_date,
                send_when_online: self.send_when_online,
                sequence: self.sequence,
                state,
                created_at: self.created_at,
                updated_at: self.updated_at,
                attempts: self.attempts,
                next_attempt_at: self.next_attempt_at,
                message_id: self.message_id,
                message_date: self.message_date,
                error_code: self.error_code,
                error_message: self.error_message,
                can_retry: self.retryable
                    && matches!(state, OutboxStatus::Failed | OutboxStatus::Uncertain),
                can_cancel: !self.ever_uncertain
                    && matches!(state, OutboxStatus::Queued | OutboxStatus::Failed),
                cache_synced: self.cache_synced,
                revision: self.revision,
            },
        })
    }
}

#[derive(Clone)]
pub struct OutboxStore {
    pool: SqlitePool,
}

async fn read(
    connection: &mut SqliteConnection,
    account: &str,
    client_id: &str,
) -> Result<Option<StoredOutbox>, String> {
    sqlx::query_as::<_, Row>("SELECT * FROM outbox WHERE account_id=? AND client_id=?")
        .bind(account)
        .bind(client_id)
        .fetch_optional(connection)
        .await
        .map_err(database_error)?
        .map(Row::stored)
        .transpose()
}

fn items(rows: Vec<Row>) -> Result<Vec<OutboxItem>, String> {
    rows.into_iter()
        .map(|row| row.stored().map(|stored| stored.item))
        .collect()
}

impl OutboxStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    async fn transaction(&self) -> Result<Transaction<'_, Sqlite>, String> {
        // Reserve the writer before reading: concurrent callbacks cannot upgrade a
        // stale read snapshot or lose a positive acknowledgement to a late error.
        self.pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(database_error)
    }

    #[cfg(test)]
    pub async fn enqueue(
        &self,
        account: &str,
        client_id: &str,
        chat: &str,
        text: &str,
        random_id: i64,
        now: i64,
        reply_to_id: Option<i32>,
    ) -> Result<OutboxItem, String> {
        self.enqueue_with_options(
            account,
            client_id,
            chat,
            text,
            random_id,
            now,
            reply_to_id,
            SendOptions::default(),
            &[],
        )
        .await
    }

    pub async fn enqueue_with_options(
        &self,
        account: &str,
        client_id: &str,
        chat: &str,
        text: &str,
        random_id: i64,
        now: i64,
        reply_to_id: Option<i32>,
        options: SendOptions,
        entities: &[crate::telegram::cache::MessageEntityView],
    ) -> Result<OutboxItem, String> {
        self.enqueue_payload(
            account,
            client_id,
            chat,
            text,
            random_id,
            now,
            reply_to_id,
            options,
            entities,
            &[],
        )
        .await
    }

    pub async fn enqueue_media(
        &self,
        account: &str,
        client_id: &str,
        chat: &str,
        caption: &str,
        now: i64,
        reply_to_id: Option<i32>,
        silent: bool,
        entities: &[crate::telegram::cache::MessageEntityView],
        media: &[OutboxMedia],
    ) -> Result<OutboxItem, String> {
        crate::telegram::uploads::validate_album(media.iter().map(|item| item.kind.as_str()))?;
        if caption.encode_utf16().count() > 1024
            || media.iter().any(|item| {
                item.asset_id.is_empty()
                    || item.message_id.is_some()
                    || item.random_id.parse::<i64>().map_or(true, |id| id == 0)
            })
            || media.iter().enumerate().any(|(index, item)| {
                media[..index]
                    .iter()
                    .any(|prior| prior.random_id == item.random_id)
            })
        {
            return Err("Invalid outgoing attachments or caption".into());
        }
        let encoded =
            serde_json::to_string(caption).map_err(|_| "Could not encode caption".to_owned())?;
        self.enqueue_payload(
            account,
            client_id,
            chat,
            &encoded,
            media[0].random_id.parse().unwrap(),
            now,
            reply_to_id,
            SendOptions {
                silent,
                ..SendOptions::default()
            },
            entities,
            media,
        )
        .await
    }

    async fn enqueue_payload(
        &self,
        account: &str,
        client_id: &str,
        chat: &str,
        text: &str,
        random_id: i64,
        now: i64,
        reply_to_id: Option<i32>,
        options: SendOptions,
        entities: &[crate::telegram::cache::MessageEntityView],
        media: &[OutboxMedia],
    ) -> Result<OutboxItem, String> {
        if account.is_empty()
            || client_id.is_empty()
            || chat.parse::<i64>().is_err()
            || chat == "0"
            || text.trim().is_empty()
            || (media.is_empty() && text.encode_utf16().count() > 4096)
            || random_id == 0
            || reply_to_id.is_some_and(|id| id <= 0)
        {
            return Err("Invalid outgoing message".into());
        }
        let mut tx = self.transaction().await?;
        let receipt: Option<(String, Vec<u8>, Option<i32>)> = sqlx::query_as(
            "SELECT chat_id,text_hash,reply_to_id FROM outbox_receipts WHERE account_id=? AND client_id=?",
        )
        .bind(account)
        .bind(client_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
        if let Some((bound_chat, bound_hash, bound_reply)) = receipt {
            if bound_chat != chat
                || bound_hash.as_slice() != retention::text_hash(text).as_slice()
                || bound_reply != reply_to_id
            {
                return Err(
                    "This outgoing message identifier is already bound to another message".into(),
                );
            }
            // Acknowledging a replay with a synthetic queued item would invite UI
            // retries. The compact receipt is terminal, never another send.
            return Err(
                "This outgoing message was already completed and removed from local history".into(),
            );
        }
        if let Some(existing) = read(&mut tx, account, client_id).await? {
            if existing.item.chat_id != chat
                || existing.item.text
                    != if media.is_empty() {
                        text.to_owned()
                    } else {
                        serde_json::from_str::<String>(text)
                            .map_err(|_| "Invalid caption".to_owned())?
                    }
                || existing.item.media.len() != media.len()
                || existing
                    .item
                    .media
                    .iter()
                    .zip(media)
                    .any(|(old, new)| old.asset_id != new.asset_id || old.kind != new.kind)
                || existing.item.reply_to_id != reply_to_id
                || existing.item.entities != entities
                || existing.item.silent != options.silent
                || existing.item.schedule_date != options.schedule_date
                || existing.item.send_when_online != options.send_when_online
            {
                return Err(
                    "This outgoing message identifier is already bound to another message".into(),
                );
            }
            tx.commit().await.map_err(database_error)?;
            return Ok(existing.item);
        }
        let entities = serde_json::to_string(entities)
            .map_err(|_| "Outgoing entities could not be encoded".to_owned())?;
        let media =
            serde_json::to_string(media).map_err(|_| "Could not encode attachments".to_owned())?;
        let row: Row = sqlx::query_as("INSERT INTO outbox(account_id,client_id,chat_id,text,random_id,created_at,updated_at,reply_to_id,silent,schedule_date,send_when_online,entities,media) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) RETURNING *")
            .bind(account).bind(client_id).bind(chat).bind(text).bind(random_id).bind(now).bind(now).bind(reply_to_id)
            .bind(options.silent).bind(options.schedule_date).bind(options.send_when_online).bind(entities).bind(media)
            .fetch_one(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        Ok(row.stored()?.item)
    }

    pub async fn get(
        &self,
        account: &str,
        client_id: &str,
    ) -> Result<Option<StoredOutbox>, String> {
        read(
            &mut *self.pool.acquire().await.map_err(database_error)?,
            account,
            client_id,
        )
        .await
    }

    pub(super) async fn pending_for_chat(
        &self,
        account: &str,
        chat: &str,
    ) -> Result<Option<OutboxItem>, String> {
        sqlx::query_as::<_, Row>("SELECT * FROM outbox WHERE account_id=? AND chat_id=?
            AND state IN ('queued','sending','uncertain','failed')
            ORDER BY CASE state WHEN 'uncertain' THEN 0 WHEN 'failed' THEN 1 WHEN 'sending' THEN 2 ELSE 3 END,
            COALESCE(schedule_date,created_at),sequence LIMIT 1")
            .bind(account).bind(chat).fetch_optional(&self.pool).await.map_err(database_error)?
            .map(|row| row.stored().map(|stored| stored.item)).transpose()
    }

    pub async fn list(&self, account: &str) -> Result<Vec<OutboxItem>, String> {
        items(
            sqlx::query_as("SELECT * FROM outbox WHERE account_id=? ORDER BY sequence")
                .bind(account)
                .fetch_all(&self.pool)
                .await
                .map_err(database_error)?,
        )
    }

    pub async fn recover(&self, account: &str, now: i64) -> Result<Vec<OutboxItem>, String> {
        let mut tx = self.transaction().await?;
        let rows = sqlx::query_as("UPDATE outbox SET state='uncertain',ever_uncertain=1,next_attempt_at=?,updated_at=?,revision=revision+1 WHERE account_id=? AND state='sending' RETURNING *")
            .bind(now).bind(now).bind(account).fetch_all(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        let mut changed = items(rows)?;
        changed.sort_unstable_by_key(|item| item.sequence);
        Ok(changed)
    }

    pub async fn next_ready(
        &self,
        account: &str,
        now: i64,
    ) -> Result<Option<StoredOutbox>, String> {
        sqlx::query_as::<_, Row>("SELECT o.* FROM outbox o WHERE o.account_id=?
            AND ((o.state='queued' AND (o.next_attempt_at IS NULL OR o.next_attempt_at<=?))
              OR (o.state='uncertain' AND o.next_attempt_at IS NOT NULL AND o.next_attempt_at<=?))
            AND COALESCE(o.schedule_date,0)<=?
            AND NOT EXISTS(SELECT 1 FROM outbox p WHERE p.account_id=o.account_id AND p.chat_id=o.chat_id
              AND (p.state='sending' OR (p.state='uncertain' AND p.sequence<o.sequence)
                OR (o.state='queued' AND p.state='queued' AND (COALESCE(p.schedule_date,p.created_at),p.sequence)<(COALESCE(o.schedule_date,o.created_at),o.sequence))))
            ORDER BY o.sequence LIMIT 1")
            .bind(account).bind(now).bind(now).bind(now).fetch_optional(&self.pool).await.map_err(database_error)?
            .map(Row::stored).transpose()
    }

    pub async fn next_due(&self, account: &str) -> Result<Option<i64>, String> {
        sqlx::query_scalar("SELECT MIN(MAX(COALESCE(o.schedule_date,0),COALESCE(o.next_attempt_at,0)))
            FROM outbox o WHERE o.account_id=?
            AND (o.state='queued' OR (o.state='uncertain' AND o.next_attempt_at IS NOT NULL))
            AND NOT EXISTS(SELECT 1 FROM outbox p WHERE p.account_id=o.account_id AND p.chat_id=o.chat_id
              AND (p.state='sending' OR (p.state='uncertain' AND p.sequence<o.sequence)
                OR (o.state='queued' AND p.state='queued' AND (COALESCE(p.schedule_date,p.created_at),p.sequence)<(COALESCE(o.schedule_date,o.created_at),o.sequence))))")
            .bind(account).fetch_one(&self.pool).await.map_err(database_error)
    }

    pub async fn claim(
        &self,
        account: &str,
        client_id: &str,
        expected_revision: i64,
        now: i64,
    ) -> Result<Option<StoredOutbox>, String> {
        let mut tx = self.transaction().await?;
        let row = sqlx::query_as::<_, Row>("UPDATE outbox SET state='sending',attempts=attempts+1,
            automatic_attempts=automatic_attempts+1,updated_at=?,revision=revision+1
            WHERE account_id=? AND client_id=? AND revision=?
            AND ((state='queued' AND (next_attempt_at IS NULL OR next_attempt_at<=?))
              OR (state='uncertain' AND next_attempt_at IS NOT NULL AND next_attempt_at<=?))
            AND COALESCE(schedule_date,0)<=?
            AND NOT EXISTS(SELECT 1 FROM outbox p WHERE p.account_id=outbox.account_id AND p.chat_id=outbox.chat_id
              AND (p.state='sending' OR (p.state='uncertain' AND p.sequence<outbox.sequence)
                OR (outbox.state='queued' AND p.state='queued' AND (COALESCE(p.schedule_date,p.created_at),p.sequence)<(COALESCE(outbox.schedule_date,outbox.created_at),outbox.sequence)))) RETURNING *")
            .bind(now).bind(account).bind(client_id).bind(expected_revision).bind(now).bind(now).bind(now)
            .fetch_optional(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        row.map(Row::stored).transpose()
    }

    pub async fn defer(
        &self,
        account: &str,
        client_id: &str,
        expected_revision: i64,
        failure: AttemptFailure,
        now: i64,
    ) -> Result<Option<OutboxItem>, String> {
        let mut tx = self.transaction().await?;
        let row = sqlx::query_as::<_, Row>("UPDATE outbox SET
            state=CASE WHEN ever_uncertain=1 OR ? THEN 'uncertain' WHEN ? IS NOT NULL THEN 'queued' ELSE 'failed' END,
            ever_uncertain=CASE WHEN ? THEN 1 ELSE ever_uncertain END,
            next_attempt_at=?,retryable=?,error_code=?,error_message=?,updated_at=?,revision=revision+1
            WHERE account_id=? AND client_id=? AND revision=? AND state IN ('queued','uncertain') RETURNING *")
            .bind(failure.uncertain).bind(failure.retry_at).bind(failure.uncertain)
            .bind(failure.retry_at).bind(failure.retryable).bind(failure.code).bind(failure.message)
            .bind(now).bind(account).bind(client_id).bind(expected_revision)
            .fetch_optional(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        row.map(|row| row.stored().map(|stored| stored.item))
            .transpose()
    }

    pub async fn fail(
        &self,
        account: &str,
        client_id: &str,
        attempt: i32,
        failure: AttemptFailure,
        now: i64,
    ) -> Result<Option<OutboxItem>, String> {
        let mut tx = self.transaction().await?;
        let row = sqlx::query_as::<_, Row>("UPDATE outbox SET
            state=CASE WHEN ever_uncertain=1 OR ? THEN 'uncertain' WHEN ? IS NOT NULL THEN 'queued' ELSE 'failed' END,
            ever_uncertain=CASE WHEN ? THEN 1 ELSE ever_uncertain END,
            next_attempt_at=?,retryable=?,error_code=?,error_message=?,updated_at=?,revision=revision+1
            WHERE account_id=? AND client_id=? AND attempts=? AND state='sending' RETURNING *")
            .bind(failure.uncertain).bind(failure.retry_at).bind(failure.uncertain)
            .bind(failure.retry_at).bind(failure.retryable).bind(failure.code).bind(failure.message)
            .bind(now).bind(account).bind(client_id).bind(attempt)
            .fetch_optional(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        row.map(|row| row.stored().map(|stored| stored.item))
            .transpose()
    }

    pub async fn acknowledge(
        &self,
        account: &str,
        random_id: i64,
        message_id: i32,
        message_date: Option<i64>,
        now: i64,
    ) -> Result<Option<OutboxItem>, String> {
        if message_id <= 0 {
            return Err("Invalid outgoing message acknowledgement".into());
        }
        let mut tx = self.transaction().await?;
        let existing = sqlx::query_as::<_, Row>("SELECT * FROM outbox WHERE account_id=? AND (random_id=? OR EXISTS(SELECT 1 FROM json_each(media) m WHERE json_extract(m.value,'$.randomId')=?))")
                .bind(account)
                .bind(random_id)
                .bind(random_id.to_string())
                .fetch_optional(&mut *tx)
                .await
                .map_err(database_error)?;
        let Some(existing) = existing else {
            tx.commit().await.map_err(database_error)?;
            return Ok(None);
        };
        let existing = existing.stored()?;
        if !existing.item.media.is_empty() {
            let mut acknowledgements = std::collections::BTreeMap::new();
            for attachment in &existing.item.media {
                if let Some(id) = attachment.message_id {
                    acknowledgements.insert(attachment.random_id.clone(), id);
                }
            }
            let key = random_id.to_string();
            if !existing.item.media.iter().any(|item| item.random_id == key)
                || acknowledgements
                    .get(&key)
                    .is_some_and(|id| *id != message_id)
                || acknowledgements
                    .iter()
                    .any(|(identity, id)| identity != &key && *id == message_id)
            {
                return Err("Conflicting attachment acknowledgement".into());
            }
            if acknowledgements.get(&key) == Some(&message_id) {
                tx.commit().await.map_err(database_error)?;
                return Ok(Some(existing.item));
            }
            acknowledgements.insert(key, message_id);
            let complete = acknowledgements.len() == existing.item.media.len();
            let first = acknowledgements
                .get(&existing.item.media[0].random_id)
                .copied();
            let encoded = serde_json::to_string(&acknowledgements)
                .map_err(|_| "Could not encode acknowledgements".to_owned())?;
            let row: Row = sqlx::query_as("UPDATE outbox SET media_acks=?,ever_uncertain=1,
                state=CASE WHEN ? THEN 'sent' WHEN state='sending' THEN 'sending' ELSE 'uncertain' END,message_id=?,message_date=NULL,
                next_attempt_at=CASE WHEN ? THEN NULL ELSE COALESCE(next_attempt_at,?) END,
                error_code=CASE WHEN ? THEN NULL ELSE error_code END,error_message=CASE WHEN ? THEN NULL ELSE error_message END,
                retryable=CASE WHEN ? THEN 0 ELSE retryable END,
                updated_at=?,revision=revision+1 WHERE account_id=? AND client_id=? RETURNING *")
                .bind(encoded).bind(complete).bind(first).bind(complete).bind(now).bind(complete).bind(complete).bind(complete)
                .bind(now).bind(account).bind(&existing.item.client_id)
                .fetch_one(&mut *tx).await.map_err(database_error)?;
            tx.commit().await.map_err(database_error)?;
            return Ok(Some(row.stored()?.item));
        }
        if existing.item.message_id.is_some_and(|id| id != message_id) {
            return Err("Conflicting outgoing message acknowledgement".into());
        }
        let non_channel = existing
            .item
            .chat_id
            .parse::<i64>()
            .is_ok_and(|id| id > -1_000_000_000_000);
        let cached: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversation_messages WHERE account_id=? AND chat_id=? AND id=?)
            OR EXISTS(SELECT 1 FROM conversation_tombstones WHERE account_id=? AND id=? AND (chat_id=? OR (chat_id='' AND ?)))")
            .bind(account).bind(&existing.item.chat_id).bind(message_id)
            .bind(account).bind(message_id).bind(&existing.item.chat_id).bind(non_channel)
            .fetch_one(&mut *tx).await.map_err(database_error)?;
        if existing.item.state == OutboxStatus::Sent
            && (existing.item.cache_synced || !cached)
            && (existing.item.message_date.is_some() || message_date.is_none())
        {
            tx.commit().await.map_err(database_error)?;
            return Ok(Some(existing.item));
        }
        let row: Row = sqlx::query_as(
            "UPDATE outbox SET state='sent',message_id=?,message_date=COALESCE(message_date,?),
            cache_synced=CASE WHEN ? THEN 1 ELSE cache_synced END,next_attempt_at=NULL,
            error_code=NULL,error_message=NULL,retryable=0,updated_at=?,revision=revision+1
            WHERE account_id=? AND client_id=? AND revision=? RETURNING *",
        )
        .bind(message_id)
        .bind(message_date)
        // Telegram assigns scheduled sends a separate ID namespace. Only the
        // eventual live message belongs in the conversation cache.
        .bind(cached || existing.item.send_when_online)
        .bind(now)
        .bind(account)
        .bind(&existing.item.client_id)
        .bind(existing.item.revision)
        .fetch_one(&mut *tx)
        .await
        .map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        Ok(Some(row.stored()?.item))
    }

    pub async fn mark_cached(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        now: i64,
    ) -> Result<Vec<OutboxItem>, String> {
        let mut tx = self.transaction().await?;
        let rows = sqlx::query_as("UPDATE outbox SET cache_synced=1,updated_at=?,revision=revision+1
            WHERE account_id=? AND chat_id=? AND message_id=? AND state='sent' AND cache_synced=0 RETURNING *")
            .bind(now).bind(account).bind(chat).bind(message_id).fetch_all(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        items(rows)
    }

    pub async fn mark_cached_from_cache(
        &self,
        account: &str,
        now: i64,
    ) -> Result<Vec<OutboxItem>, String> {
        let mut tx = self.transaction().await?;
        let rows = sqlx::query_as("UPDATE outbox SET cache_synced=1,updated_at=?,revision=revision+1
            WHERE account_id=? AND state='sent' AND cache_synced=0 AND media='[]'
            AND (EXISTS(SELECT 1 FROM conversation_messages m WHERE m.account_id=outbox.account_id
                    AND m.chat_id=outbox.chat_id AND m.id=outbox.message_id)
                OR EXISTS(SELECT 1 FROM conversation_tombstones t WHERE t.account_id=outbox.account_id
                    AND t.id=outbox.message_id AND (t.chat_id=outbox.chat_id
                      OR (t.chat_id='' AND CAST(outbox.chat_id AS INTEGER)>-1000000000000))))
            RETURNING *")
            .bind(now).bind(account).fetch_all(&mut *tx).await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        let mut changed = items(rows)?;
        changed.sort_unstable_by_key(|item| item.sequence);
        Ok(changed)
    }

    pub async fn sent_pending(
        &self,
        account: &str,
        limit: i64,
    ) -> Result<Vec<StoredOutbox>, String> {
        sqlx::query_as::<_, Row>("SELECT * FROM outbox WHERE account_id=? AND state='sent' AND cache_synced=0 ORDER BY sequence LIMIT ?")
            .bind(account).bind(limit.max(0)).fetch_all(&self.pool).await.map_err(database_error)?
            .into_iter().map(Row::stored).collect()
    }

    pub async fn cancel(
        &self,
        account: &str,
        client_id: &str,
        now: i64,
    ) -> Result<OutboxItem, String> {
        let mut tx = self.transaction().await?;
        let row = sqlx::query_as::<_, Row>("UPDATE outbox SET state='cancelled',next_attempt_at=NULL,
            retryable=0,updated_at=?,revision=revision+1
            WHERE account_id=? AND client_id=? AND state IN ('queued','failed') AND ever_uncertain=0 RETURNING *")
            .bind(now).bind(account).bind(client_id).fetch_optional(&mut *tx).await.map_err(database_error)?;
        let item = if let Some(row) = row {
            row.stored()?.item
        } else {
            let existing = read(&mut tx, account, client_id)
                .await?
                .ok_or("Outgoing message not found")?;
            if existing.item.state != OutboxStatus::Cancelled {
                return Err("This outgoing message cannot be cancelled".into());
            }
            existing.item
        };
        tx.commit().await.map_err(database_error)?;
        Ok(item)
    }

    pub async fn retry(
        &self,
        account: &str,
        client_id: &str,
        now: i64,
    ) -> Result<OutboxItem, String> {
        let mut tx = self.transaction().await?;
        let row = sqlx::query_as::<_, Row>("UPDATE outbox SET
            state=CASE WHEN state='failed' THEN 'queued' ELSE state END,
            next_attempt_at=MAX(COALESCE(next_attempt_at,?),?),automatic_attempts=0,
            updated_at=?,revision=revision+1
            WHERE account_id=? AND client_id=? AND retryable=1 AND state IN ('failed','uncertain') RETURNING *")
            .bind(now).bind(now).bind(now).bind(account).bind(client_id)
            .fetch_optional(&mut *tx).await.map_err(database_error)?;
        let item = if let Some(row) = row {
            row.stored()?.item
        } else {
            let existing = read(&mut tx, account, client_id)
                .await?
                .ok_or("Outgoing message not found")?;
            if existing.item.state != OutboxStatus::Queued || !existing.item.can_cancel {
                return Err("This outgoing message cannot be retried".into());
            }
            existing.item
        };
        tx.commit().await.map_err(database_error)?;
        Ok(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn open(options: SqliteConnectOptions) -> OutboxStore {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        crate::local_data::migrations::apply(&pool).await.unwrap();
        OutboxStore::new(pool)
    }

    async fn setup() -> OutboxStore {
        open(SqliteConnectOptions::new().in_memory(true)).await
    }

    fn failure(uncertain: bool, retry_at: Option<i64>, retryable: bool) -> AttemptFailure {
        AttemptFailure {
            code: "TEST".into(),
            message: "Delivery unavailable".into(),
            retry_at,
            uncertain,
            retryable,
        }
    }

    fn attachment(id: &str, random_id: i64) -> OutboxMedia {
        OutboxMedia {
            asset_id: id.into(),
            kind: "photo".into(),
            random_id: random_id.to_string(),
            message_id: None,
        }
    }

    #[tokio::test]
    async fn media_restart_and_retry_keep_each_wire_identity_and_immutable_payload() {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("media-outbox.sqlite"))
            .create_if_missing(true);
        let store = open(options.clone()).await;
        let media = vec![
            attachment("first-asset", 201),
            attachment("second-asset", 202),
        ];
        let original = store
            .enqueue_media("a", "intent", "1", "caption", 1, Some(8), true, &[], &media)
            .await
            .unwrap();
        let claimed = store
            .claim("a", "intent", original.revision, 2)
            .await
            .unwrap()
            .unwrap();
        store
            .fail(
                "a",
                "intent",
                claimed.item.attempts,
                failure(true, None, true),
                3,
            )
            .await
            .unwrap();
        assert!(store.cancel("a", "intent", 4).await.is_err());
        store.retry("a", "intent", 4).await.unwrap();
        let retry = store.next_ready("a", 4).await.unwrap().unwrap();
        assert_eq!(retry.item.media, media);
        store
            .claim("a", "intent", retry.item.revision, 4)
            .await
            .unwrap()
            .unwrap();
        store.acknowledge("a", 202, 302, None, 4).await.unwrap();
        store.pool.close().await;
        let reopened = open(options).await;
        reopened.recover("a", 5).await.unwrap();
        let restored = reopened.next_ready("a", 5).await.unwrap().unwrap();
        assert_eq!(restored.item.media[0].asset_id, "first-asset");
        assert_eq!(restored.item.media[0].random_id, "201");
        assert_eq!(restored.item.media[1].random_id, "202");
        assert_eq!(restored.item.media[1].message_id, Some(302));
        assert_eq!(restored.item.text, "caption");
        assert_eq!(restored.item.reply_to_id, Some(8));
        assert!(restored.item.silent);
        assert!(
            sqlx::query("UPDATE outbox SET media='[]' WHERE account_id='a'")
                .execute(&reopened.pool)
                .await
                .is_err()
        );
        assert!(reopened
            .enqueue_media("a", "intent", "1", "changed", 6, Some(8), true, &[], &media)
            .await
            .is_err());
        assert!(reopened
            .enqueue_media("a", "intent", "1", "caption", 6, Some(9), true, &[], &media)
            .await
            .is_err());
        assert!(reopened
            .enqueue_media(
                "a",
                "intent",
                "1",
                "caption",
                6,
                Some(8),
                false,
                &[],
                &media
            )
            .await
            .is_err());
        let mut changed_kind = media.clone();
        for item in &mut changed_kind {
            item.kind = "document".into();
        }
        assert!(reopened
            .enqueue_media(
                "a",
                "intent",
                "1",
                "caption",
                6,
                Some(8),
                true,
                &[],
                &changed_kind
            )
            .await
            .is_err());
        reopened.pool.close().await;
    }

    #[tokio::test]
    async fn media_binding_retry_partial_ack_restart_and_fifo() {
        let store = setup().await;
        let media = vec![attachment("immutable-a", 71), attachment("immutable-b", 72)];
        let first = store
            .enqueue_media("a", "album", "1", "", 1, None, false, &[], &media)
            .await
            .unwrap();
        assert_eq!(first.text, "");
        assert_eq!(first.media, media);
        assert!(store
            .enqueue_media(
                "a",
                "album",
                "1",
                "",
                2,
                None,
                false,
                &[],
                &[attachment("other", 71)]
            )
            .await
            .is_err());
        let replay = vec![attachment("immutable-a", 81), attachment("immutable-b", 82)];
        assert_eq!(
            store
                .enqueue_media("a", "album", "1", "", 2, None, false, &[], &replay)
                .await
                .unwrap()
                .media,
            media
        );
        store
            .enqueue("a", "tail", "1", "later", 90, 2, None)
            .await
            .unwrap();
        let head = store.next_ready("a", 3).await.unwrap().unwrap();
        store
            .claim("a", "album", head.item.revision, 3)
            .await
            .unwrap()
            .unwrap();
        let partial = store
            .acknowledge("a", 72, 102, None, 4)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(partial.state, OutboxStatus::Sent);
        assert!(!partial.can_cancel);
        assert!(store
            .acknowledge("a", 999, 103, None, 4)
            .await
            .unwrap()
            .is_none());
        store.recover("a", 5).await.unwrap();
        let recovered = store.next_ready("a", 5).await.unwrap().unwrap();
        assert_eq!(recovered.item.client_id, "album");
        assert_eq!(recovered.item.media[0].random_id, "71");
        assert_eq!(recovered.item.media[1].message_id, Some(102));
        let sent = store
            .acknowledge("a", 71, 101, None, 6)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sent.state, OutboxStatus::Sent);
        assert_eq!(sent.message_id, Some(101));
        assert_eq!(
            store
                .next_ready("a", 6)
                .await
                .unwrap()
                .unwrap()
                .item
                .client_id,
            "tail"
        );
    }

    #[tokio::test]
    async fn cancelled_media_cannot_commit_after_upload_preflight() {
        let store = setup().await;
        store
            .enqueue_media(
                "a",
                "upload",
                "1",
                "caption",
                1,
                None,
                true,
                &[],
                &[attachment("asset", 91)],
            )
            .await
            .unwrap();
        let prepared = store.next_ready("a", 1).await.unwrap().unwrap();
        store.cancel("a", "upload", 2).await.unwrap();
        assert!(store
            .claim("a", "upload", prepared.item.revision, 3)
            .await
            .unwrap()
            .is_none());
    }
    #[tokio::test]
    async fn duplicate_enqueue_retains_terminal_binding_and_rejects_rebinding() {
        let store = setup().await;
        let original = store
            .enqueue("a", "intent", "1", "body", 11, 1, None)
            .await
            .unwrap();
        assert_eq!(
            store
                .enqueue("a", "intent", "1", "body", 99, 2, None)
                .await
                .unwrap(),
            original
        );
        assert!(store
            .enqueue("a", "intent", "2", "body", 11, 2, None)
            .await
            .is_err());
        assert!(store
            .enqueue("a", "intent", "1", "changed", 11, 2, None)
            .await
            .is_err());
        assert!(store
            .enqueue("a", "other", "1", "body", 11, 2, None)
            .await
            .is_err());
        let cancelled = store.cancel("a", "intent", 3).await.unwrap();
        assert_eq!(store.cancel("a", "intent", 4).await.unwrap(), cancelled);
        assert_eq!(
            store
                .enqueue("a", "intent", "1", "body", 22, 5, None)
                .await
                .unwrap(),
            cancelled
        );
        assert_eq!(store.list("a").await.unwrap(), vec![cancelled]);
        store
            .enqueue("b", "intent", "1", "different account", 11, 1, None)
            .await
            .unwrap();
        assert_eq!(
            store.list("b").await.unwrap()[0].state,
            OutboxStatus::Queued
        );
        store
            .enqueue("a", "sent", "1", "sent body", 33, 1, None)
            .await
            .unwrap();
        let sent = store
            .acknowledge("a", 33, 7, Some(6), 6)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .enqueue("a", "sent", "1", "sent body", 44, 7, None)
                .await
                .unwrap(),
            sent
        );
    }

    #[tokio::test]
    async fn failed_items_allow_later_sends_without_affecting_other_accounts() {
        let store = setup().await;
        let head = store
            .enqueue("a", "head", "1", "first", 1, 1, None)
            .await
            .unwrap();
        store
            .enqueue("a", "tail", "1", "second", 2, 1, None)
            .await
            .unwrap();
        let other = store
            .enqueue("a", "other", "2", "third", 3, 1, None)
            .await
            .unwrap();
        store
            .defer("a", "head", head.revision, failure(false, None, true), 2)
            .await
            .unwrap();
        assert_eq!(
            store
                .next_ready("a", 3)
                .await
                .unwrap()
                .unwrap()
                .item
                .client_id,
            "tail"
        );
        assert_eq!(store.next_due("a").await.unwrap(), Some(0));
        let pending = store.pending_for_chat("a", "1").await.unwrap().unwrap();
        assert_eq!(pending.client_id, "head");
        assert!(pending.can_retry && pending.can_cancel);
        assert!(store.pending_for_chat("b", "1").await.unwrap().is_none());
        store.cancel("a", "head", 4).await.unwrap();
        assert_eq!(
            store
                .pending_for_chat("a", "1")
                .await
                .unwrap()
                .unwrap()
                .client_id,
            "tail"
        );
        assert_eq!(
            store
                .next_ready("a", 4)
                .await
                .unwrap()
                .unwrap()
                .item
                .client_id,
            "tail"
        );
        assert!(store
            .claim("b", "other", other.revision, 4)
            .await
            .unwrap()
            .is_none());
        assert!(store.get("b", "head").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn only_one_claim_wins_and_cancel_before_claim_prevents_send() {
        let store = setup().await;
        let row = store
            .enqueue("a", "one", "1", "body", 1, 1, None)
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            store.claim("a", "one", row.revision, 2),
            store.claim("a", "one", row.revision, 2)
        );
        assert_eq!(
            usize::from(a.unwrap().is_some()) + usize::from(b.unwrap().is_some()),
            1
        );
        assert!(store.cancel("a", "one", 3).await.is_err());
        let row = store
            .enqueue("a", "two", "2", "body", 2, 1, None)
            .await
            .unwrap();
        let cancelled = store.cancel("a", "two", 2).await.unwrap();
        assert!(cancelled.revision > row.revision);
        assert!(store
            .claim("a", "two", row.revision, 3)
            .await
            .unwrap()
            .is_none());
        assert!(store
            .defer("a", "two", row.revision, failure(false, Some(4), true), 3)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn retry_cannot_bypass_deadline_and_only_resets_private_budget() {
        let store = setup().await;
        let row = store
            .enqueue("a", "one", "1", "body", 81, 1, None)
            .await
            .unwrap();
        let sending = store
            .claim("a", "one", row.revision, 2)
            .await
            .unwrap()
            .unwrap();
        let waiting = store
            .fail(
                "a",
                "one",
                sending.item.attempts,
                failure(true, Some(100), true),
                3,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!waiting.can_cancel);
        let retried = store.retry("a", "one", 4).await.unwrap();
        assert_eq!(retried.next_attempt_at, Some(100));
        assert_eq!(retried.attempts, 1);
        assert_eq!(
            store
                .get("a", "one")
                .await
                .unwrap()
                .unwrap()
                .automatic_attempts,
            0
        );
        assert_eq!(store.next_due("a").await.unwrap(), Some(100));
        assert!(store.next_ready("a", 99).await.unwrap().is_none());
        assert!(store
            .claim("a", "one", retried.revision, 99)
            .await
            .unwrap()
            .is_none());
        let second = store
            .claim("a", "one", retried.revision, 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                second.item.attempts,
                second.automatic_attempts,
                second.random_id
            ),
            (2, 1, 81)
        );
        assert!(store
            .fail("a", "one", 1, failure(false, None, false), 101)
            .await
            .unwrap()
            .is_none());
        let failed = store
            .fail("a", "one", 2, failure(false, None, true), 101)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.state, OutboxStatus::Uncertain);
        assert_eq!(store.next_due("a").await.unwrap(), None);
        assert!(store.cancel("a", "one", 102).await.is_err());
    }

    #[tokio::test]
    async fn preflight_failure_never_counts_a_transmission_or_loses_uncertainty() {
        let store = setup().await;
        let row = store
            .enqueue("a", "one", "1", "body", 1, 1, None)
            .await
            .unwrap();
        let deferred = store
            .defer("a", "one", row.revision, failure(false, Some(20), true), 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(deferred.attempts, 0);
        assert_eq!(store.next_due("a").await.unwrap(), Some(20));
        let sending = store
            .claim("a", "one", deferred.revision, 20)
            .await
            .unwrap()
            .unwrap();
        store.recover("a", 21).await.unwrap();
        let recovered = store.get("a", "one").await.unwrap().unwrap();
        let rejected = store
            .defer(
                "a",
                "one",
                recovered.item.revision,
                failure(false, None, false),
                22,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rejected.state, OutboxStatus::Uncertain);
        assert!(!rejected.can_retry);
        assert!(!rejected.can_cancel);
        assert_eq!(rejected.attempts, sending.item.attempts);
    }

    async fn cache_body(store: &OutboxStore, account: &str, chat: &str, id: i32) {
        sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,has_document,date,revision) VALUES(?,?,?,'body',1,0,10,1)")
            .bind(account).bind(chat).bind(id).execute(&store.pool).await.unwrap();
    }

    #[tokio::test]
    async fn acknowledgement_cache_handoff_works_in_both_orders_and_rejects_conflicts() {
        let store = setup().await;
        let row = store
            .enqueue("a", "one", "1", "body", 1, 1, None)
            .await
            .unwrap();
        let attempt = store
            .claim("a", "one", row.revision, 2)
            .await
            .unwrap()
            .unwrap();
        let sent = store
            .acknowledge("a", 1, 7, Some(10), 3)
            .await
            .unwrap()
            .unwrap();
        assert!(!sent.cache_synced);
        assert!(store
            .fail(
                "a",
                "one",
                attempt.item.attempts,
                failure(true, Some(4), true),
                4
            )
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            store
                .acknowledge("a", 1, 7, Some(10), 4)
                .await
                .unwrap()
                .unwrap(),
            sent
        );
        assert!(store.acknowledge("a", 1, 8, None, 4).await.is_err());
        cache_body(&store, "a", "1", 7).await;
        let changed = store.mark_cached("a", "1", 7, 5).await.unwrap();
        assert!(changed[0].cache_synced);
        assert!(store.mark_cached("a", "1", 7, 6).await.unwrap().is_empty());
        assert!(store.sent_pending("a", 10).await.unwrap().is_empty());
        store
            .enqueue("a", "two", "2", "body", 2, 1, None)
            .await
            .unwrap();
        cache_body(&store, "b", "2", 9).await;
        assert!(
            !store
                .acknowledge("a", 2, 9, None, 5)
                .await
                .unwrap()
                .unwrap()
                .cache_synced
        );
        store
            .enqueue("a", "three", "3", "body", 3, 1, None)
            .await
            .unwrap();
        cache_body(&store, "a", "3", 10).await;
        assert!(
            store
                .acknowledge("a", 3, 10, None, 5)
                .await
                .unwrap()
                .unwrap()
                .cache_synced
        );
        assert!(store.acknowledge("a", 3, 0, None, 5).await.is_err());
        assert!(store
            .acknowledge("b", 3, 10, None, 5)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn deletion_tombstones_prevent_ghosts_without_cross_channel_id_matches() {
        let store = setup().await;
        sqlx::query(
            "INSERT INTO conversation_tombstones VALUES('a','',7,1,1),('a','-1000000000001',8,1,1)",
        )
        .execute(&store.pool)
        .await
        .unwrap();
        for (key, chat, token, id, expected) in [
            ("bare", "1", 1, 7, true),
            ("channel", "-1000000000001", 2, 7, false),
            ("scoped", "-1000000000001", 3, 8, true),
        ] {
            store
                .enqueue("a", key, chat, "body", token, 1, None)
                .await
                .unwrap();
            assert_eq!(
                store
                    .acknowledge("a", token, id, None, 2)
                    .await
                    .unwrap()
                    .unwrap()
                    .cache_synced,
                expected
            );
        }
        assert!(
            store
                .mark_cached("a", "-1000000000001", 7, 3)
                .await
                .unwrap()[0]
                .cache_synced
        );
    }

    #[tokio::test]
    async fn batch_cache_handoff_only_uses_confirmed_scoped_proof() {
        let store = setup().await;
        for (account, key, chat, token, id) in [
            ("a", "body", "1", 1, 7),
            ("a", "bare", "2", 2, 8),
            ("a", "channel", "-1000000000001", 3, 8),
            ("a", "scoped", "-1000000000001", 4, 9),
            ("a", "unrelated", "3", 5, 10),
            ("b", "body", "1", 1, 7),
        ] {
            store
                .enqueue(account, key, chat, "body", token, 1, None)
                .await
                .unwrap();
            store
                .acknowledge(account, token, id, None, 2)
                .await
                .unwrap();
        }
        store
            .enqueue("a", "queued", "1", "body", 6, 1, None)
            .await
            .unwrap();
        cache_body(&store, "a", "1", 7).await;
        cache_body(&store, "b", "3", 10).await;
        sqlx::query(
            "INSERT INTO conversation_tombstones VALUES('a','',8,1,1),('a','-1000000000001',9,1,1)",
        )
        .execute(&store.pool)
        .await
        .unwrap();
        let mut changed = store.mark_cached_from_cache("a", 3).await.unwrap();
        changed.sort_unstable_by_key(|item| item.sequence);
        assert_eq!(
            changed
                .iter()
                .map(|item| item.client_id.as_str())
                .collect::<Vec<_>>(),
            vec!["body", "bare", "scoped"]
        );
        assert!(changed
            .iter()
            .all(|item| item.cache_synced && item.revision == 3));
        assert!(store
            .mark_cached_from_cache("a", 4)
            .await
            .unwrap()
            .is_empty());
        assert!(
            !store
                .get("b", "body")
                .await
                .unwrap()
                .unwrap()
                .item
                .cache_synced
        );
        assert_eq!(
            store.get("a", "queued").await.unwrap().unwrap().item.state,
            OutboxStatus::Queued
        );
    }

    #[tokio::test]
    async fn racing_ack_and_failure_keeps_positive_proof_terminal() {
        let store = setup().await;
        let row = store
            .enqueue("a", "one", "1", "body", 1, 1, None)
            .await
            .unwrap();
        let attempt = store
            .claim("a", "one", row.revision, 2)
            .await
            .unwrap()
            .unwrap();
        let (ack, failed) = tokio::join!(
            store.acknowledge("a", 1, 7, Some(10), 3),
            store.fail(
                "a",
                "one",
                attempt.item.attempts,
                failure(true, Some(10), true),
                3
            )
        );
        ack.unwrap().unwrap();
        failed.unwrap();
        let final_row = store.get("a", "one").await.unwrap().unwrap();
        assert_eq!(final_row.item.state, OutboxStatus::Sent);
        assert_eq!(final_row.item.message_id, Some(7));
        assert!(store.next_ready("a", 10).await.unwrap().is_none());
        assert!(store.retry("a", "one", 10).await.is_err());
    }

    #[tokio::test]
    async fn timer_ignores_blocked_deadlines_and_manual_only_uncertainty() {
        let store = setup().await;
        let head = store
            .enqueue("a", "head", "1", "body", 1, 1, None)
            .await
            .unwrap();
        let tail = store
            .enqueue("a", "tail", "1", "body", 2, 1, None)
            .await
            .unwrap();
        let other = store
            .enqueue("a", "other", "2", "body", 3, 1, None)
            .await
            .unwrap();
        store
            .defer("a", "tail", tail.revision, failure(false, Some(5), true), 2)
            .await
            .unwrap();
        store
            .defer(
                "a",
                "other",
                other.revision,
                failure(false, Some(50), true),
                2,
            )
            .await
            .unwrap();
        let attempt = store
            .claim("a", "head", head.revision, 2)
            .await
            .unwrap()
            .unwrap();
        store
            .fail(
                "a",
                "head",
                attempt.item.attempts,
                failure(true, None, true),
                3,
            )
            .await
            .unwrap();
        assert_eq!(store.next_due("a").await.unwrap(), Some(50));
        assert!(store.next_ready("a", 49).await.unwrap().is_none());
        assert_eq!(
            store
                .next_ready("a", 50)
                .await
                .unwrap()
                .unwrap()
                .item
                .client_id,
            "other"
        );
        let retried = store.retry("a", "head", 51).await.unwrap();
        assert_eq!(retried.state, OutboxStatus::Uncertain);
        assert_eq!(
            store
                .next_ready("a", 51)
                .await
                .unwrap()
                .unwrap()
                .item
                .client_id,
            "head"
        );
    }

    #[tokio::test]
    async fn future_schedule_does_not_delay_immediate_or_earlier_sends() {
        let store = setup().await;
        for (client, date) in [("later", Some(100)), ("earlier", Some(50)), ("now", None)] {
            let options = SendOptions {
                schedule_date: date,
                ..Default::default()
            };
            store
                .enqueue_with_options(
                    "a",
                    client,
                    "1",
                    client,
                    date.unwrap_or(1),
                    1,
                    None,
                    options,
                    &[],
                )
                .await
                .unwrap();
        }
        assert_eq!(store.next_due("a").await.unwrap(), Some(0));
        let ready = store.next_ready("a", 2).await.unwrap().unwrap();
        assert_eq!(ready.item.client_id, "now");
        assert!(store
            .claim("a", "now", ready.item.revision, 2)
            .await
            .unwrap()
            .is_some());
        assert!(store.next_ready("a", 50).await.unwrap().is_none());
        store.acknowledge("a", 1, 99, Some(3), 3).await.unwrap();
        assert_eq!(store.next_due("a").await.unwrap(), Some(50));
        assert_eq!(
            store
                .next_ready("a", 50)
                .await
                .unwrap()
                .unwrap()
                .item
                .client_id,
            "earlier"
        );
    }

    #[tokio::test]
    async fn online_delivery_uses_telegram_schedule_without_caching_scheduled_ids() {
        let store = setup().await;
        let options = SendOptions {
            send_when_online: true,
            ..Default::default()
        };
        store
            .enqueue_with_options("a", "online", "1", "later", 42, 1, None, options, &[])
            .await
            .unwrap();
        let item = store.next_ready("a", 1).await.unwrap().unwrap();
        let peer = vaegram::raw::base::InputPeer::InputPeerUser(Box::new(
            vaegram::raw::types::InputPeerUser {
                user_id: 1,
                access_hash: 1234,
            },
        ));
        let request = super::super::transport::queued_request(peer, &item);
        assert_eq!(request.schedule_date, Some(2_147_483_646));
        assert_eq!(request.random_id, 42);
        store
            .claim("a", "online", item.item.revision, 2)
            .await
            .unwrap()
            .unwrap();
        store.acknowledge("a", 42, 9, None, 3).await.unwrap();
        assert!(store.sent_pending("a", 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn send_options_round_trip_are_immutable_and_never_ready_early() {
        let store = setup().await;
        let options = SendOptions {
            silent: true,
            schedule_date: Some(60),
            send_when_online: true,
        };
        let item = store
            .enqueue_with_options("a", "scheduled", "1", "later", 11, 10, None, options, &[])
            .await
            .unwrap();
        assert_eq!(
            (item.silent, item.schedule_date, item.send_when_online),
            (true, Some(60), true)
        );
        assert_eq!(
            store
                .enqueue_with_options("a", "scheduled", "1", "later", 99, 11, None, options, &[])
                .await
                .unwrap(),
            item
        );
        assert!(store
            .enqueue_with_options(
                "a",
                "scheduled",
                "1",
                "later",
                11,
                11,
                None,
                SendOptions::default(),
                &[],
            )
            .await
            .is_err());
        assert!(sqlx::query("UPDATE outbox SET silent=0")
            .execute(&store.pool)
            .await
            .is_err());
        assert!(sqlx::query("UPDATE outbox SET schedule_date=NULL")
            .execute(&store.pool)
            .await
            .is_err());
        assert!(sqlx::query("UPDATE outbox SET send_when_online=0")
            .execute(&store.pool)
            .await
            .is_err());
        assert!(sqlx::query("UPDATE outbox SET entities='[{\"kind\":\"bold\",\"offset\":0,\"length\":1,\"url\":null,\"language\":null}]'")
            .execute(&store.pool)
            .await
            .is_err());
        assert!(store.next_ready("a", 59).await.unwrap().is_none());
        assert!(store
            .claim("a", "scheduled", item.revision, 59)
            .await
            .unwrap()
            .is_none());
        assert_eq!(store.next_due("a").await.unwrap(), Some(60));
        let claimed = store
            .claim("a", "scheduled", item.revision, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (claimed.item.silent, claimed.item.send_when_online),
            (true, true)
        );
    }

    #[tokio::test]
    async fn independent_file_connections_serialize_cancel_against_claim() {
        let dir = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("race.sqlite"))
            .create_if_missing(true);
        let first = open(options.clone()).await;
        let second = OutboxStore::new(
            SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await
                .unwrap(),
        );
        let row = first
            .enqueue("a", "one", "1", "body", 1, 1, None)
            .await
            .unwrap();
        let (claimed, cancelled) = tokio::join!(
            first.claim("a", "one", row.revision, 2),
            second.cancel("a", "one", 2)
        );
        match claimed.unwrap() {
            Some(attempt) => {
                assert!(cancelled.is_err());
                assert_eq!(attempt.item.state, OutboxStatus::Sending);
                assert_eq!(
                    second.get("a", "one").await.unwrap().unwrap().item.attempts,
                    1
                );
            }
            None => {
                assert_eq!(cancelled.unwrap().state, OutboxStatus::Cancelled);
                assert_eq!(
                    first.get("a", "one").await.unwrap().unwrap().item.attempts,
                    0
                );
            }
        }
        first.pool.close().await;
        second.pool.close().await;
    }

    #[tokio::test]
    async fn reopen_preserves_queued_claimed_and_sent_crash_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("outbox.sqlite"))
            .create_if_missing(true);
        let store = open(options.clone()).await;
        store
            .enqueue("a", "queued", "1", "first", 11, 1, None)
            .await
            .unwrap();
        let row = store
            .enqueue("a", "claimed", "2", "second", 22, 1, None)
            .await
            .unwrap();
        store.claim("a", "claimed", row.revision, 2).await.unwrap();
        store
            .enqueue("b", "claimed", "2", "other", 22, 1, None)
            .await
            .unwrap();
        let other = store.get("b", "claimed").await.unwrap().unwrap();
        store
            .claim("b", "claimed", other.item.revision, 2)
            .await
            .unwrap();
        store
            .enqueue("a", "sent", "3", "third", 33, 1, None)
            .await
            .unwrap();
        store.acknowledge("a", 33, 50, Some(3), 3).await.unwrap();
        store.pool.close().await;
        let store = open(options).await;
        let recovered = store.recover("a", 4).await.unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].state, OutboxStatus::Uncertain);
        let claimed = store.get("a", "claimed").await.unwrap().unwrap();
        assert_eq!(
            (
                claimed.random_id,
                claimed.item.attempts,
                claimed.automatic_attempts
            ),
            (22, 1, 1)
        );
        assert!(claimed.ever_uncertain);
        assert_eq!(
            store.get("b", "claimed").await.unwrap().unwrap().item.state,
            OutboxStatus::Sending
        );
        assert_eq!(
            store.get("a", "queued").await.unwrap().unwrap().item.state,
            OutboxStatus::Queued
        );
        assert_eq!(store.sent_pending("a", 1).await.unwrap()[0].random_id, 33);
        assert!(store.claim("a", "sent", 2, 4).await.unwrap().is_none());
        store.pool.close().await;
    }
}
