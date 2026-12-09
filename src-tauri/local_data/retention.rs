use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};

use crate::telegram::cache::{ConversationChange, ConversationEvent};

/// Migration 8. Receipts deliberately retain no message body or error detail.
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS local_data_settings (
    account_id TEXT PRIMARY KEY,
    retention TEXT NOT NULL DEFAULT 'keep_all',
    invalidated_revision INTEGER NOT NULL DEFAULT 0,
    cleanup_cutoff INTEGER
);
CREATE TABLE IF NOT EXISTS outbox_receipts (
    account_id TEXT NOT NULL, client_id TEXT NOT NULL, chat_id TEXT NOT NULL,
    text_hash BLOB NOT NULL CHECK(length(text_hash)=32),
    random_id INTEGER NOT NULL, cleared_revision INTEGER NOT NULL,
    PRIMARY KEY(account_id,client_id), UNIQUE(account_id,random_id)
);
CREATE TRIGGER IF NOT EXISTS outbox_receipt_immutable
BEFORE UPDATE ON outbox_receipts
BEGIN SELECT RAISE(ABORT,'Immutable outbox receipt'); END;
CREATE TRIGGER IF NOT EXISTS outbox_receipt_no_reuse
BEFORE INSERT ON outbox
WHEN EXISTS(SELECT 1 FROM outbox_receipts r WHERE r.account_id=NEW.account_id
    AND (r.client_id=NEW.client_id OR r.random_id=NEW.random_id))
BEGIN SELECT RAISE(ABORT,'Retired outbox identity'); END;";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionPolicy {
    #[default]
    KeepAll,
    #[serde(rename = "days_30")]
    Days30,
    #[serde(rename = "days_90")]
    Days90,
    #[serde(rename = "days_365")]
    Days365,
}

impl RetentionPolicy {
    fn stored(self) -> &'static str {
        match self {
            Self::KeepAll => "keep_all",
            Self::Days30 => "days_30",
            Self::Days90 => "days_90",
            Self::Days365 => "days_365",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "days_30" => Self::Days30,
            "days_90" => Self::Days90,
            "days_365" => Self::Days365,
            _ => Self::KeepAll,
        }
    }

    pub fn cutoff(self, now: i64) -> Option<i64> {
        let days = match self {
            Self::KeepAll => return None,
            Self::Days30 => 30,
            Self::Days90 => 90,
            Self::Days365 => 365,
        };
        Some(now.saturating_sub(days * 86400))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDataSettings {
    pub retention: RetentionPolicy,
    pub protection: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDataClearResult {
    pub messages_removed: u64,
    pub outbox_items_removed: u64,
}

fn database_error(_: sqlx::Error) -> String {
    "RustGram could not update its local data. No cleanup success was recorded.".into()
}

fn validate_account(account: &str) -> Result<(), String> {
    if account.is_empty() {
        return Err("A saved account is required to manage local data.".into());
    }
    Ok(())
}

pub(crate) fn text_hash(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

pub async fn get(pool: &SqlitePool, account: &str) -> Result<LocalDataSettings, String> {
    validate_account(account)?;
    let value: Option<String> =
        sqlx::query_scalar("SELECT retention FROM local_data_settings WHERE account_id=?")
            .bind(account)
            .fetch_optional(pool)
            .await
            .map_err(database_error)?;
    Ok(LocalDataSettings {
        retention: value
            .as_deref()
            .map(RetentionPolicy::parse)
            .unwrap_or_default(),
        protection: "windows_dpapi_sqlcipher",
    })
}

/// Persist the preference first: a failed cleanup must still expose the chosen policy.
pub async fn set(
    pool: &SqlitePool,
    account: &str,
    policy: RetentionPolicy,
    now: i64,
) -> Result<LocalDataSettings, String> {
    validate_account(account)?;
    sqlx::query("INSERT INTO local_data_settings(account_id,retention) VALUES(?,?) ON CONFLICT(account_id) DO UPDATE SET retention=excluded.retention")
        .bind(account).bind(policy.stored()).execute(pool).await.map_err(database_error)?;
    prune(pool, account, now).await?;
    get(pool, account).await
}

pub async fn clear(
    pool: &SqlitePool,
    account: &str,
    _now: i64,
) -> Result<LocalDataClearResult, String> {
    cleanup(pool, account, None, false).await
}

pub async fn prune(
    pool: &SqlitePool,
    account: &str,
    now: i64,
) -> Result<LocalDataClearResult, String> {
    // Re-read the policy under the writer lock so concurrent preference changes
    // cannot apply an obsolete finite choice after Keep all has been committed.
    cleanup(pool, account, Some(now), true).await
}

pub async fn prune_startup(pool: &SqlitePool, now: i64) -> Result<(), String> {
    let accounts: Vec<String> =
        sqlx::query_scalar("SELECT account_id FROM local_data_settings ORDER BY account_id")
            .fetch_all(pool)
            .await
            .map_err(database_error)?;
    for account in accounts {
        prune(pool, &account, now).await?;
    }
    Ok(())
}

async fn cleanup(
    pool: &SqlitePool,
    account: &str,
    now: Option<i64>,
    use_policy: bool,
) -> Result<LocalDataClearResult, String> {
    validate_account(account)?;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(database_error)?;
    let cutoff = if use_policy {
        let policy: Option<String> =
            sqlx::query_scalar("SELECT retention FROM local_data_settings WHERE account_id=?")
                .bind(account)
                .fetch_optional(&mut *tx)
                .await
                .map_err(database_error)?;
        let Some(cutoff) = policy
            .as_deref()
            .map(RetentionPolicy::parse)
            .unwrap_or_default()
            .cutoff(now.unwrap())
        else {
            tx.commit().await.map_err(database_error)?;
            return Ok(LocalDataClearResult::default());
        };
        Some(cutoff)
    } else {
        None
    };
    let revision: i64 = sqlx::query_scalar("INSERT INTO conversation_state(account_id,revision) VALUES(?,1) ON CONFLICT(account_id) DO UPDATE SET revision=revision+1 RETURNING revision")
        .bind(account).fetch_one(&mut *tx).await.map_err(database_error)?;
    sqlx::query("INSERT INTO local_data_settings(account_id,invalidated_revision,cleanup_cutoff) VALUES(?,?,?) ON CONFLICT(account_id) DO UPDATE SET invalidated_revision=excluded.invalidated_revision,cleanup_cutoff=excluded.cleanup_cutoff")
        .bind(account).bind(revision).bind(cutoff).execute(&mut *tx).await.map_err(database_error)?;
    let messages_removed = sqlx::query(
        "DELETE FROM conversation_messages WHERE account_id=? AND (? IS NULL OR date<?)",
    )
    .bind(account)
    .bind(cutoff)
    .bind(cutoff)
    .execute(&mut *tx)
    .await
    .map_err(database_error)?
    .rows_affected();
    sqlx::query("DELETE FROM message_media WHERE account_id=? AND (? IS NULL OR accessed_at<?)")
        .bind(account)
        .bind(cutoff)
        .bind(cutoff)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
    let terminal: Vec<(String, String, String, i64, Option<i32>)> = sqlx::query_as("SELECT client_id,chat_id,text,random_id,reply_to_id FROM outbox WHERE account_id=? AND (? IS NULL OR created_at<?) AND (state IN ('sent','cancelled') OR (state='failed' AND retryable=0 AND ever_uncertain=0))")
        .bind(account).bind(cutoff).bind(cutoff).fetch_all(&mut *tx).await.map_err(database_error)?;
    for (client_id, chat_id, text, random_id, reply_to_id) in &terminal {
        let hash = text_hash(text);
        sqlx::query("INSERT INTO outbox_receipts(account_id,client_id,chat_id,text_hash,random_id,cleared_revision,reply_to_id) VALUES(?,?,?,?,?,?,?)")
            .bind(account).bind(client_id).bind(chat_id).bind(hash.as_slice()).bind(random_id).bind(revision).bind(reply_to_id)
            .execute(&mut *tx).await.map_err(database_error)?;
    }
    let outbox_items_removed = sqlx::query("DELETE FROM outbox WHERE account_id=? AND (? IS NULL OR created_at<?) AND (state IN ('sent','cancelled') OR (state='failed' AND retryable=0 AND ever_uncertain=0))")
        .bind(account).bind(cutoff).bind(cutoff).execute(&mut *tx).await.map_err(database_error)?.rows_affected();
    tx.commit().await.map_err(database_error)?;
    Ok(LocalDataClearResult {
        messages_removed,
        outbox_items_removed,
    })
}

/// Emit only after a successful cleanup. Cumulative, content-free removed IDs make
/// repeated or concurrent cleanup notifications safe even when emission is delayed.
pub async fn invalidation(pool: &SqlitePool, account: &str) -> Result<ConversationEvent, String> {
    validate_account(account)?;
    let mut tx = pool.begin().await.map_err(database_error)?;
    let (revision, cutoff): (i64, Option<i64>) = sqlx::query_as(
        "SELECT invalidated_revision,cleanup_cutoff FROM local_data_settings WHERE account_id=?",
    )
    .bind(account)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?
    .unwrap_or((0, None));
    let removed_client_ids: Vec<String> = sqlx::query_scalar("SELECT client_id FROM outbox_receipts WHERE account_id=? AND cleared_revision<=? ORDER BY client_id")
        .bind(account).bind(revision).fetch_all(&mut *tx).await.map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(ConversationEvent {
        account_id: account.into(),
        revision,
        change: ConversationChange::LocalDataCleared {
            removed_client_ids,
            cutoff,
        },
    })
}

pub(crate) async fn snapshot_is_current(
    connection: &mut SqliteConnection,
    account: &str,
    observed: i64,
) -> Result<bool, String> {
    let invalidated: Option<i64> = sqlx::query_scalar(
        "SELECT invalidated_revision FROM local_data_settings WHERE account_id=?",
    )
    .bind(account)
    .fetch_optional(connection)
    .await
    .map_err(database_error)?;
    Ok(invalidated.unwrap_or(0) <= observed)
}

pub(crate) async fn allows_persistence(
    connection: &mut SqliteConnection,
    account: &str,
    date: i64,
    now: i64,
) -> Result<bool, String> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT retention FROM local_data_settings WHERE account_id=?")
            .bind(account)
            .fetch_optional(connection)
            .await
            .map_err(database_error)?;
    Ok(value
        .as_deref()
        .map(RetentionPolicy::parse)
        .unwrap_or_default()
        .cutoff(now)
        .is_none_or(|cutoff| date >= cutoff))
}

#[cfg(test)]
mod tests {
    #[test]
    fn policy_wire_names_are_closed_and_match_settings() {
        for (policy, name) in [
            (RetentionPolicy::KeepAll, "keep_all"),
            (RetentionPolicy::Days30, "days_30"),
            (RetentionPolicy::Days90, "days_90"),
            (RetentionPolicy::Days365, "days_365"),
        ] {
            assert_eq!(
                serde_json::to_string(&policy).unwrap(),
                format!("\"{name}\"")
            );
            assert_eq!(
                serde_json::from_str::<RetentionPolicy>(&format!("\"{name}\"")).unwrap(),
                policy
            );
        }
        assert!(serde_json::from_str::<RetentionPolicy>("\"days_31\"").is_err());
    }

    use super::*;
    use crate::telegram::{
        cache::ConversationCache,
        outbox::{OutboxStatus, OutboxStore},
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn setup() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        pool
    }

    async fn message(pool: &SqlitePool, account: &str, id: i32, date: i64) {
        sqlx::query("INSERT INTO conversation_messages(account_id,chat_id,id,text,outgoing,has_document,date,revision) VALUES(?,'1',?,'private body',0,0,?,1)")
            .bind(account).bind(id).bind(date).execute(pool).await.unwrap();
    }

    #[tokio::test]
    async fn cutoff_is_strict_and_all_unresolved_states_and_other_accounts_survive() {
        let pool = setup().await;
        let now = 40_000_000;
        let cutoff = now - 30 * 86400;
        for (id, date) in [(1, cutoff - 1), (2, cutoff), (3, now + 1)] {
            message(&pool, "a", id, date).await;
        }
        message(&pool, "b", 1, 0).await;
        let store = OutboxStore::new(pool.clone());
        for (index, (state, retryable)) in [
            ("queued", true),
            ("sending", true),
            ("uncertain", false),
            ("failed", true),
            ("failed", false),
            ("sent", false),
            ("cancelled", false),
        ]
        .into_iter()
        .enumerate()
        {
            let key = index.to_string();
            store
                .enqueue(
                    "a",
                    &key,
                    "1",
                    "private body",
                    index as i64 + 1,
                    cutoff - 1,
                    None,
                )
                .await
                .unwrap();
            sqlx::query(
                "UPDATE outbox SET state=?,retryable=? WHERE account_id='a' AND client_id=?",
            )
            .bind(state)
            .bind(retryable)
            .bind(key)
            .execute(&pool)
            .await
            .unwrap();
        }
        store
            .enqueue("a", "boundary", "2", "body", 99, cutoff, None)
            .await
            .unwrap();
        store.cancel("a", "boundary", now).await.unwrap();
        store
            .enqueue("b", "5", "1", "body", 6, 0, None)
            .await
            .unwrap();
        store.cancel("b", "5", now).await.unwrap();
        assert_eq!(
            get(&pool, "a").await.unwrap().retention,
            RetentionPolicy::KeepAll
        );
        assert_eq!(prune(&pool, "a", now).await.unwrap().messages_removed, 0);
        set(&pool, "a", RetentionPolicy::Days30, now).await.unwrap();
        let ids: Vec<i32> = sqlx::query_scalar(
            "SELECT id FROM conversation_messages WHERE account_id='a' ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(ids, [2, 3]);
        let rows = store.list("a").await.unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row.client_id.as_str())
                .collect::<Vec<_>>(),
            ["0", "1", "2", "3", "boundary"]
        );
        assert_eq!(store.list("b").await.unwrap().len(), 1);
        assert_eq!(
            ConversationCache::new(pool.clone())
                .page("b", "1", None)
                .await
                .unwrap()
                .messages
                .len(),
            1
        );
        let event = invalidation(&pool, "a").await.unwrap();
        assert!(
            matches!(event.change, ConversationChange::LocalDataCleared { removed_client_ids, cutoff: Some(value) } if removed_client_ids == ["4", "5", "6"] && value == cutoff)
        );
        assert_eq!(
            clear(&pool, "a", now).await.unwrap().outbox_items_removed,
            1
        );
        assert_eq!(clear(&pool, "a", now).await.unwrap().messages_removed, 0);
        assert_eq!(store.list("a").await.unwrap().len(), 4);
        assert!(store
            .enqueue("a", "5", "1", "private body", 200, now, None)
            .await
            .unwrap_err()
            .contains("completed"));
        assert!(store
            .enqueue("a", "5", "1", "changed", 201, now, None)
            .await
            .unwrap_err()
            .contains("bound"));
        for index in 0..4 {
            let preserved = store.get("a", &index.to_string()).await.unwrap().unwrap();
            assert_eq!(preserved.random_id, index + 1);
            assert_eq!(preserved.item.text, "private body");
            assert_eq!(preserved.item.created_at, cutoff - 1);
            assert_eq!(preserved.item.revision, 1);
        }
    }

    #[tokio::test]
    async fn clear_receipts_reject_rebinding_and_never_create_another_send() {
        let pool = setup().await;
        let store = OutboxStore::new(pool.clone());
        for (key, random) in [("sent", 1), ("cancelled", 2), ("failed", 3)] {
            store
                .enqueue("a", key, "1", "secret payload", random, 1, None)
                .await
                .unwrap();
        }
        store.acknowledge("a", 1, 99, Some(2), 2).await.unwrap();
        store.cancel("a", "cancelled", 2).await.unwrap();
        sqlx::query("UPDATE outbox SET state='failed',retryable=0 WHERE client_id='failed'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(clear(&pool, "a", 3).await.unwrap().outbox_items_removed, 3);
        for key in ["sent", "cancelled", "failed"] {
            assert!(store
                .enqueue("a", key, "1", "secret payload", 100, 4, None)
                .await
                .unwrap_err()
                .contains("completed"));
            assert!(store
                .enqueue("a", key, "2", "secret payload", 101, 4, None)
                .await
                .unwrap_err()
                .contains("bound"));
            assert!(store
                .enqueue("a", key, "1", "changed", 102, 4, None)
                .await
                .unwrap_err()
                .contains("bound"));
            assert!(store.retry("a", key, 4).await.is_err());
            assert!(store.claim("a", key, 1, 4).await.unwrap().is_none());
        }
        assert!(store.next_ready("a", 10).await.unwrap().is_none());
        assert!(store.sent_pending("a", 10).await.unwrap().is_empty());
        assert_eq!(
            store
                .enqueue("b", "sent", "1", "different", 1, 4, None)
                .await
                .unwrap()
                .state,
            OutboxStatus::Queued
        );
        assert!(store
            .enqueue("a", "new", "1", "different", 1, 4, None)
            .await
            .is_err());
        let hashes: Vec<Vec<u8>> = sqlx::query_scalar("SELECT text_hash FROM outbox_receipts")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(hashes
            .iter()
            .all(|hash| hash.len() == 32 && hash != b"secret payload"));
        assert!(sqlx::query("UPDATE outbox_receipts SET chat_id='2'")
            .execute(&pool)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn failed_cleanup_rolls_back_bodies_receipts_and_revision_but_saves_policy() {
        let pool = setup().await;
        message(&pool, "a", 1, 0).await;
        let store = OutboxStore::new(pool.clone());
        store
            .enqueue("a", "done", "1", "body", 1, 0, None)
            .await
            .unwrap();
        store.cancel("a", "done", 1).await.unwrap();
        sqlx::raw_sql("CREATE TRIGGER fail_cleanup BEFORE DELETE ON outbox BEGIN SELECT RAISE(ABORT,'test fault'); END;").execute(&pool).await.unwrap();
        assert!(set(&pool, "a", RetentionPolicy::Days30, 40_000_000)
            .await
            .is_err());
        assert_eq!(
            get(&pool, "a").await.unwrap().retention,
            RetentionPolicy::Days30
        );
        assert_eq!(
            ConversationCache::new(pool.clone())
                .revision("a")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM conversation_messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM outbox_receipts")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(store.list("a").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn policy_days_and_saturating_cutoff_are_exact() {
        let pool = setup().await;
        for (policy, days) in [
            (RetentionPolicy::Days30, 30),
            (RetentionPolicy::Days90, 90),
            (RetentionPolicy::Days365, 365),
        ] {
            set(&pool, "a", policy, 100_000_000).await.unwrap();
            let mut connection = pool.acquire().await.unwrap();
            assert!(!allows_persistence(
                &mut connection,
                "a",
                100_000_000 - days * 86400 - 1,
                100_000_000
            )
            .await
            .unwrap());
            assert!(allows_persistence(
                &mut connection,
                "a",
                100_000_000 - days * 86400,
                100_000_000
            )
            .await
            .unwrap());
        }
        assert_eq!(RetentionPolicy::Days365.cutoff(i64::MIN), Some(i64::MIN));
    }

    #[tokio::test]
    async fn startup_prunes_each_configured_account_without_changing_other_policies() {
        let pool = setup().await;
        set(&pool, "a", RetentionPolicy::Days90, 1).await.unwrap();
        set(&pool, "b", RetentionPolicy::KeepAll, 1).await.unwrap();
        message(&pool, "a", 1, 10).await;
        message(&pool, "b", 1, 10).await;
        prune_startup(&pool, 100_000_000).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT account_id FROM conversation_messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "b"
        );
    }

    #[tokio::test]
    async fn independent_connections_serialize_clear_against_replayed_enqueue() {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("race.db"))
            .create_if_missing(true);
        let first = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::raw_sql(migration.sql).execute(&first).await.unwrap();
        }
        let second = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let store = OutboxStore::new(second.clone());
        store
            .enqueue("a", "done", "1", "body", 1, 1, None)
            .await
            .unwrap();
        store.cancel("a", "done", 2).await.unwrap();
        let (cleared, replayed) = tokio::join!(
            clear(&first, "a", 3),
            store.enqueue("a", "done", "1", "body", 2, 3, None)
        );
        cleared.unwrap();
        if let Ok(item) = replayed {
            assert_eq!(item.state, OutboxStatus::Cancelled);
        }
        assert!(store.list("a").await.unwrap().is_empty());
        assert!(store.next_ready("a", 4).await.unwrap().is_none());
        first.close().await;
        second.close().await;
    }
}
