pub mod store;
pub mod transport;

pub use store::{OutboxItem, OutboxStatus, OutboxStore};

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::cache::{
    ConnectionState, ConversationChange, ConversationChat, ConversationEvent, ConversationMessage,
};
use super::conversations::emit_events;
use super::{ApiError, TelegramState};
use store::{AttemptFailure, StoredOutbox};
use transport::{Acknowledgement, SendFailure};

const AUTOMATIC_ATTEMPTS: i32 = 5;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

pub(super) fn timestamp() -> i64 {
    now()
}

fn outbox_error(error: String) -> ApiError {
    eprintln!("[outbox] storage operation failed: {error}");
    ApiError::new(
        "outbox_error",
        "The message queue could not be updated. Your unsaved draft has not been discarded.",
    )
}

fn retry_delay(attempt: i32) -> i64 {
    1_i64
        .checked_shl(attempt.saturating_sub(1).clamp(0, 5) as u32)
        .unwrap_or(30)
        .min(30)
}

fn failure_update(failure: &SendFailure, automatic_attempts: i32, time: i64) -> AttemptFailure {
    let retry_at = if let Some(wait) = failure.retry_after_seconds {
        // Persisted timestamps use whole seconds. Round outwards so an unrelated
        // wake-up cannot retry before the server's full wait has elapsed.
        Some(
            time.saturating_add(wait.max(1).min(i64::MAX as u64) as i64)
                .saturating_add(1),
        )
    } else if failure.authentication {
        // The runtime stops immediately after persisting this pause. A new worker
        // can resume it only after the saved account is authorized again.
        Some(time.saturating_add(1))
    } else if failure.transient && automatic_attempts < AUTOMATIC_ATTEMPTS {
        Some(time.saturating_add(retry_delay(automatic_attempts)))
    } else {
        None
    };
    AttemptFailure {
        code: failure.code.into(),
        message: failure.message.into(),
        retry_at,
        uncertain: failure.uncertain,
        retryable: true,
    }
}

struct AttemptResult {
    item: Option<OutboxItem>,
    failure: Option<SendFailure>,
}

// The same pipeline runs in production and deterministic failure-boundary tests.
// Preparation can read Telegram metadata, but only a committed claim permits transmission.
async fn attempt<P, Prepare, Send, Sent, Clock>(
    store: &OutboxStore,
    candidate: &StoredOutbox,
    prepare: Prepare,
    send: Send,
    clock: Clock,
    on_claim: impl Fn(&OutboxItem),
) -> Result<AttemptResult, String>
where
    Prepare: Future<Output = Result<P, SendFailure>>,
    Send: FnOnce(P) -> Sent,
    Sent: Future<Output = Result<Acknowledgement, SendFailure>>,
    Clock: Fn() -> i64,
{
    let item = &candidate.item;
    if candidate.automatic_attempts >= AUTOMATIC_ATTEMPTS {
        let updated = store.defer(&item.account_id, &item.client_id, item.revision, AttemptFailure {
            code: "retry_limit".into(),
            message: "Automatic attempts have paused. Retry this queued message to continue with the same delivery identity.".into(),
            retry_at: None,
            uncertain: candidate.ever_uncertain,
            retryable: true,
        }, clock()).await?;
        return Ok(AttemptResult {
            item: updated,
            failure: None,
        });
    }
    let prepared = match prepare.await {
        Ok(prepared) => prepared,
        Err(error) => {
            let time = clock();
            let mut failure = failure_update(&error, candidate.automatic_attempts, time);
            if error.transient && error.retry_after_seconds.is_none() {
                let previous = item
                    .next_attempt_at
                    .unwrap_or(item.updated_at)
                    .saturating_sub(item.updated_at);
                let delay = if item.error_code.is_some() {
                    previous.max(1).saturating_mul(2).min(30)
                } else {
                    1
                };
                failure.retry_at = Some(time.saturating_add(delay));
            }
            let updated = store
                .defer(
                    &item.account_id,
                    &item.client_id,
                    item.revision,
                    failure,
                    time,
                )
                .await?;
            return Ok(AttemptResult {
                item: updated,
                failure: Some(error),
            });
        }
    };
    let Some(claimed) = store
        .claim(&item.account_id, &item.client_id, item.revision, clock())
        .await?
    else {
        // Cancel, acknowledgement, or another claim won. Never invoke the wire sender.
        return Ok(AttemptResult {
            item: None,
            failure: None,
        });
    };
    on_claim(&claimed.item);
    match send(prepared).await {
        Ok(acknowledgement) => {
            let updated = store
                .acknowledge(
                    &item.account_id,
                    claimed.random_id,
                    acknowledgement.message_id,
                    acknowledgement.date,
                    clock(),
                )
                .await?;
            Ok(AttemptResult {
                item: updated,
                failure: None,
            })
        }
        Err(error) => {
            let updated = store
                .fail(
                    &item.account_id,
                    &item.client_id,
                    claimed.item.attempts,
                    failure_update(&error, claimed.automatic_attempts, clock()),
                    clock(),
                )
                .await?;
            Ok(AttemptResult {
                item: updated,
                failure: Some(error),
            })
        }
    }
}

#[derive(Default)]
pub struct OutboxRuntime {
    gate: tokio::sync::Mutex<()>,
    generation: AtomicU64,
    task: Mutex<Option<Running>>,
    notify: Arc<Notify>,
}

struct Running {
    account: String,
    task: JoinHandle<()>,
}

impl OutboxRuntime {
    pub async fn start(
        &self,
        state: Arc<TelegramState>,
        account: String,
        app: native_host::AppHandle,
    ) -> Result<(), String> {
        let generation = self.generation.load(Ordering::Acquire);
        let _gate = self.gate.lock().await;
        let previous = {
            let mut slot = self
                .task
                .lock()
                .map_err(|_| "The message queue worker is unavailable".to_owned())?;
            if slot
                .as_ref()
                .is_some_and(|running| running.account == account && !running.task.is_finished())
            {
                self.wake();
                return Ok(());
            }
            slot.take()
        };
        if let Some(previous) = previous {
            previous.task.abort();
            let _ = previous.task.await;
        }
        let mut slot = self
            .task
            .lock()
            .map_err(|_| "The message queue worker is unavailable".to_owned())?;
        if generation != self.generation.load(Ordering::Acquire) {
            return Ok(());
        }
        let weak = Arc::downgrade(&state);
        let notify = self.notify.clone();
        let task_account = account.clone();
        let task = tokio::spawn(async move {
            if let Err(error) = run(weak.clone(), &task_account, &app, notify).await {
                eprintln!("[outbox] worker stopped: {error}");
                if let Some(state) = weak.upgrade() {
                    state.outbox_control(&app, &task_account, ConversationChange::Connection {
                        state: ConnectionState::Error,
                        detail: Some("The saved message queue could not be updated. Refresh after checking local storage.".into()),
                    });
                }
            }
        });
        *slot = Some(Running { account, task });
        Ok(())
    }

    pub fn wake(&self) {
        self.notify.notify_one();
    }

    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let slot = self.task.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(running) = slot.as_ref() {
            running.task.abort();
        }
    }

    #[allow(dead_code)]
    pub async fn stop_and_wait(&self) {
        let _gate = self.gate.lock().await;
        self.generation.fetch_add(1, Ordering::AcqRel);
        let previous = self
            .task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(previous) = previous {
            previous.task.abort();
            let _ = previous.task.await;
        }
    }
}

impl Drop for OutboxRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run(
    state: Weak<TelegramState>,
    account: &str,
    app: &native_host::AppHandle,
    notify: Arc<Notify>,
) -> Result<(), String> {
    {
        let Some(state) = state.upgrade() else {
            return Ok(());
        };
        state.emit_outbox(app, account, state.outbox.recover(account, now()).await?);
    }
    let mut reconcile_at: Option<i64> = None;
    loop {
        let next = {
            let Some(state) = state.upgrade() else {
                return Ok(());
            };
            // Confirmed delivery and cache persistence are separate. A cache failure
            // never converts an acknowledgement into a new send.
            if reconcile_at.is_none_or(|deadline| deadline <= now()) {
                let pending = state.outbox.sent_pending(account, 20).await?;
                let has_pending = !pending.is_empty();
                for item in pending {
                    if let Err(error) = state.materialize_outbox(&item, app).await {
                        eprintln!("[outbox] confirmed-message cache reconciliation: {error}");
                        break;
                    }
                }
                reconcile_at = has_pending.then(|| now().saturating_add(30));
            }
            if let Some(candidate) = state.outbox.next_ready(account, now()).await? {
                let prepared = async {
                    let client =
                        match tokio::time::timeout(
                            Duration::from_secs(15),
                            state.sync_client(account),
                        )
                        .await
                        {
                            Ok(Ok(client)) => client,
                            Ok(Err(error)) => {
                                return Err(SendFailure {
                                    code: error.code,
                                    message: error.message,
                                    retry_after_seconds: error.retry_after_seconds,
                                    uncertain: false,
                                    transient: matches!(
                                        error.code,
                                        "connection_error" | "timeout" | "flood_wait"
                                    ),
                                    authentication: matches!(
                                        error.code,
                                        "unauthorized" | "account_mismatch"
                                    ),
                                })
                            }
                            Err(_) => return Err(SendFailure {
                                code: "timeout",
                                message:
                                    "Connecting to Telegram timed out. The message remains saved.",
                                retry_after_seconds: None,
                                uncertain: false,
                                transient: true,
                                authentication: false,
                            }),
                        };
                    transport::prepare_with_media(&state, &client, &candidate, app).await
                };
                let result = attempt(
                    &state.outbox,
                    &candidate,
                    prepared,
                    transport::send,
                    now,
                    |item| state.emit_outbox(app, account, vec![item.clone()]),
                )
                .await?;
                if let Some(item) = result.item {
                    let confirmed = item.state == OutboxStatus::Sent;
                    let id = item.client_id.clone();
                    state.emit_outbox(app, account, vec![item]);
                    if confirmed {
                        if let Some(stored) = state.outbox.get(account, &id).await? {
                            if let Err(error) = state.materialize_outbox(&stored, app).await {
                                eprintln!("[outbox] cache handoff of confirmed delivery: {error}");
                                reconcile_at = Some(now().saturating_add(30));
                            }
                        }
                    }
                }
                if result.failure.is_some_and(|failure| failure.authentication) {
                    state.pause_outbox_account(account, app).await;
                    return Ok(());
                }
                // Recheck SQL before selecting another peer. A rate-limited head
                // blocks its own chat, not unrelated destinations.
                continue;
            }
            let deadline = state.outbox.next_due(account).await?;
            match (deadline, reconcile_at) {
                (Some(queue), Some(cache)) => Some(queue.min(cache)),
                (queue, cache) => queue.or(cache),
            }
        };
        if let Some(deadline) = next {
            let delay = deadline.saturating_sub(now()).max(1) as u64;
            tokio::select! {
                _ = notify.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
            }
        } else {
            notify.notified().await;
        }
    }
}

impl TelegramState {
    pub(super) fn outbox_control(
        &self,
        app: &native_host::AppHandle,
        account: &str,
        change: ConversationChange,
    ) {
        if let ConversationChange::Connection { state, .. } = &change {
            self.set_account_connection(account, *state);
        }
        emit_events(
            app,
            vec![ConversationEvent {
                account_id: account.into(),
                revision: 0,
                change,
            }],
        );
    }

    pub(super) fn emit_outbox(
        &self,
        app: &native_host::AppHandle,
        account: &str,
        items: Vec<OutboxItem>,
    ) {
        if !items.is_empty() {
            self.outbox_control(app, account, ConversationChange::Outbox { items });
        }
    }

    async fn pause_outbox_account(&self, account: &str, app: &native_host::AppHandle) {
        if let Err(error) = self.cache.mark_needs_login(account).await {
            eprintln!("[outbox] could not invalidate the saved session: {error}");
        }
        self.outbox_control(
            app,
            account,
            ConversationChange::Connection {
                state: ConnectionState::AuthenticationRequired,
                detail: Some(
                    "Sign in to the same Telegram account to resume its saved queue.".into(),
                ),
            },
        );
        self.stop_account(account);
    }

    pub(super) async fn note_outbox_cache(&self, account: &str, app: &native_host::AppHandle) {
        match self.outbox.mark_cached_from_cache(account, now()).await {
            Ok(items) => self.emit_outbox(app, account, items),
            Err(error) => eprintln!("[outbox] cache batch handoff could not be recorded: {error}"),
        }
    }

    pub(super) async fn acknowledge_outbox(
        &self,
        account: &str,
        random_id: i64,
        message_id: i32,
        app: &native_host::AppHandle,
    ) {
        match self
            .outbox
            .acknowledge(account, random_id, message_id, None, now())
            .await
        {
            Ok(Some(item)) => {
                self.emit_outbox(app, account, vec![item]);
                self.wake_account(account);
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("[outbox] delivery acknowledgement could not be recorded: {error}")
            }
        }
    }

    async fn materialize_outbox(
        &self,
        stored: &StoredOutbox,
        app: &native_host::AppHandle,
    ) -> Result<(), String> {
        let item = &stored.item;
        if item.cache_synced || item.state != OutboxStatus::Sent {
            return Ok(());
        }
        if !item.media.is_empty() {
            return self.materialize_media_outbox(stored, app).await;
        }
        let id = item
            .message_id
            .ok_or_else(|| "Confirmed queue entry has no message id".to_owned())?;
        let events = if let Some(date) = item.message_date {
            let chat = self
                .cache
                .chat(&item.account_id, &item.chat_id)
                .await?
                .unwrap_or_else(|| ConversationChat {
                    account_id: item.account_id.clone(),
                    id: item.chat_id.clone(),
                    title: item.chat_id.clone(),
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
                });
            let message = ConversationMessage {
                account_id: item.account_id.clone(),
                chat_id: item.chat_id.clone(),
                id,
                text: item.text.clone(),
                entities: item.entities.clone(),
                outgoing: true,
                document_name: None,
                has_document: false,
                date,
                edit_date: None,
                revision: 0,
                reply_to_id: item.reply_to_id,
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
            };
            self.cache
                .apply_outbox_message(&item.account_id, chat, message, &item.client_id)
                .await?
        } else {
            let client =
                tokio::time::timeout(Duration::from_secs(15), self.sync_client(&item.account_id))
                    .await
                    .map_err(|_| "Verifying the confirmed message account timed out".to_owned())?
                    .map_err(|error| error.message.to_owned())?;
            let chat =
                super::validate_chat_id(&item.chat_id).map_err(|error| error.message.to_owned())?;
            let messages =
                tokio::time::timeout(Duration::from_secs(10), client.get_messages(chat, &[id]))
                    .await
                    .map_err(|_| "Reading the confirmed message timed out".to_owned())?
                    .map_err(|_| "The confirmed message could not be read".to_owned())?;
            if let Some(message) = messages.into_iter().next().flatten() {
                self.cache
                    .apply_outbox_message(
                        &item.account_id,
                        super::conversations::project_chat(&item.account_id, &message.chat),
                        super::conversations::project_message(&item.account_id, &message),
                        &item.client_id,
                    )
                    .await?
            } else {
                // Telegram confirmed delivery, but the body has since disappeared.
                // Never recreate deleted content using the outbox's retained payload.
                Vec::new()
            }
        };
        emit_events(app, events);
        let changed = self
            .outbox
            .mark_cached(&item.account_id, &item.chat_id, id, now())
            .await?;
        self.emit_outbox(app, &item.account_id, changed);
        Ok(())
    }

    async fn materialize_media_outbox(
        &self,
        stored: &StoredOutbox,
        app: &native_host::AppHandle,
    ) -> Result<(), String> {
        let item = &stored.item;
        let ids: Vec<i32> = item
            .media
            .iter()
            .map(|attachment| {
                attachment
                    .message_id
                    .ok_or_else(|| "Confirmed album has an unacknowledged item".to_owned())
            })
            .collect::<Result<_, _>>()?;
        let client =
            tokio::time::timeout(Duration::from_secs(15), self.sync_client(&item.account_id))
                .await
                .map_err(|_| "Verifying the confirmed media account timed out".to_owned())?
                .map_err(|error| error.message.to_owned())?;
        let chat =
            super::validate_chat_id(&item.chat_id).map_err(|error| error.message.to_owned())?;
        let messages =
            tokio::time::timeout(Duration::from_secs(15), client.get_messages(chat, &ids))
                .await
                .map_err(|_| "Reading confirmed media timed out".to_owned())?
                .map_err(|_| "Confirmed media could not be read".to_owned())?;
        // None is a server-confirmed deletion, not permission to fabricate a caption.
        if messages.len() != ids.len() {
            return Err("Telegram returned an incomplete media lookup".into());
        }
        for (expected, message) in ids.iter().zip(messages) {
            if let Some(message) = message {
                if message.id != *expected || message.chat.id.to_string() != item.chat_id {
                    return Err("Telegram returned an uncorrelated media lookup".into());
                }
                let events = self
                    .cache
                    .apply_outbox_message(
                        &item.account_id,
                        super::conversations::project_chat(&item.account_id, &message.chat),
                        super::conversations::project_message(&item.account_id, &message),
                        &item.client_id,
                    )
                    .await?;
                emit_events(app, events);
            }
        }
        let first = item
            .message_id
            .ok_or_else(|| "Confirmed media has no primary ID".to_owned())?;
        let changed = self
            .outbox
            .mark_cached(&item.account_id, &item.chat_id, first, now())
            .await?;
        self.emit_outbox(app, &item.account_id, changed);
        Ok(())
    }

    pub async fn send_message(
        &self,
        account: &str,
        chat: &str,
        text: String,
        client_id: &str,
        reply_to_id: Option<i32>,
        silent: bool,
        schedule_date: Option<i64>,
        send_when_online: bool,
        format: Option<&str>,
        app: &native_host::AppHandle,
    ) -> Result<OutboxItem, ApiError> {
        let text = super::messaging::parse_text(&text, format)?;
        let entities = super::messaging::project_entities(&text.entities());
        super::messaging::validate_reply(reply_to_id)?;
        let sent_at = now();
        if let Some(date) = schedule_date {
            if date < sent_at + 5 || date > sent_at + 365 * 86_400 {
                return Err(ApiError::new(
                    "invalid_schedule",
                    "Choose a send time between now and one year from now.",
                ));
            }
        }
        let chat = super::validate_chat_id(chat)?.to_string();
        if client_id.is_empty()
            || client_id.len() > 128
            || !client_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(ApiError::new(
                "invalid_queue_identity",
                "The message has no valid queue identity. Reopen the chat and try again.",
            ));
        }
        self.require_cached_account(account)
            .await
            .map_err(outbox_error)?;
        let random_id = loop {
            let mut bytes = [0_u8; 8];
            getrandom::fill(&mut bytes).map_err(|_| {
                ApiError::new(
                    "queue_identity_error",
                    "Could not prepare a secure message identity. Your draft is unchanged.",
                )
            })?;
            let candidate = i64::from_le_bytes(bytes);
            if candidate != 0 {
                break candidate;
            }
        };
        let item = self
            .outbox
            .enqueue_with_options(
                account,
                client_id,
                &chat,
                text.as_str(),
                random_id,
                sent_at,
                reply_to_id,
                store::SendOptions {
                    silent,
                    schedule_date,
                    send_when_online,
                },
                &entities,
            )
            .await
            .map_err(outbox_error)?;
        self.emit_outbox(app, account, vec![item.clone()]);
        self.wake_account(account);
        Ok(item)
    }

    /// Returns the most urgent pending delivery in the selected conversation.
    ///
    /// # Errors
    /// Returns an error if the account or local queue is unavailable.
    pub async fn pending_delivery(
        &self,
        account: &str,
        chat: &str,
    ) -> Result<Option<OutboxItem>, String> {
        self.require_cached_account(account).await?;
        self.outbox.pending_for_chat(account, chat).await
    }

    pub async fn list_outbox(&self, account: &str) -> Result<Vec<OutboxItem>, String> {
        self.require_cached_account(account).await?;
        self.outbox.list(account).await
    }

    pub async fn retry_outbox(
        &self,
        account: &str,
        client_id: &str,
        app: &native_host::AppHandle,
    ) -> Result<OutboxItem, String> {
        self.require_cached_account(account).await?;
        let item = self.outbox.retry(account, client_id, now()).await?;
        self.emit_outbox(app, account, vec![item.clone()]);
        self.wake_account(account);
        Ok(item)
    }

    pub async fn cancel_outbox(
        &self,
        account: &str,
        client_id: &str,
        app: &native_host::AppHandle,
    ) -> Result<OutboxItem, String> {
        self.require_cached_account(account).await?;
        let item = self.outbox.cancel(account, client_id, now()).await?;
        self.emit_outbox(app, account, vec![item.clone()]);
        self.wake_account(account);
        Ok(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn store() -> OutboxStore {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        OutboxStore::new(pool)
    }

    fn uncertain_failure() -> SendFailure {
        SendFailure {
            code: "timeout",
            message: "Delivery not yet confirmed",
            retry_after_seconds: None,
            uncertain: true,
            transient: true,
            authentication: false,
        }
    }

    #[tokio::test]
    async fn cancellation_after_preflight_prevents_wire_submission() {
        let store = store().await;
        store
            .enqueue("1", "intent", "7", "body", 42, 10, None)
            .await
            .unwrap();
        let candidate = store.get("1", "intent").await.unwrap().unwrap();
        let calls = AtomicUsize::new(0);
        let result = attempt(
            &store,
            &candidate,
            async {
                store.cancel("1", "intent", 11).await.unwrap();
                Ok(())
            },
            |_| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Acknowledgement {
                    message_id: 9,
                    date: Some(12),
                })
            },
            || 12,
            |_| {},
        )
        .await
        .unwrap();
        assert!(result.item.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            store.get("1", "intent").await.unwrap().unwrap().item.state,
            OutboxStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn uncertain_delivery_retries_same_persisted_identity_only_after_deadline() {
        let store = store().await;
        store
            .enqueue("1", "intent", "7", "body", 123, 10, None)
            .await
            .unwrap();
        let candidate = store.next_ready("1", 10).await.unwrap().unwrap();
        let first = attempt(
            &store,
            &candidate,
            async { Ok(()) },
            |_| async { Err(uncertain_failure()) },
            || 10,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(first.item.unwrap().state, OutboxStatus::Uncertain);
        assert!(store.next_ready("1", 10).await.unwrap().is_none());
        let retry = store.next_ready("1", 11).await.unwrap().unwrap();
        assert_eq!(retry.random_id, 123);
        let result = attempt(
            &store,
            &retry,
            async { Ok(retry.random_id) },
            |random| async move {
                assert_eq!(random, 123);
                Ok(Acknowledgement {
                    message_id: 99,
                    date: Some(12),
                })
            },
            || 11,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(result.item.unwrap().message_id, Some(99));
        assert!(store.next_ready("1", 12).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn positive_acknowledgement_wins_over_a_late_timeout() {
        let store = store().await;
        store
            .enqueue("1", "intent", "7", "body", 123, 10, None)
            .await
            .unwrap();
        let candidate = store.next_ready("1", 10).await.unwrap().unwrap();
        let result = attempt(
            &store,
            &candidate,
            async { Ok(()) },
            |_| async {
                store.acknowledge("1", 123, 88, Some(12), 12).await.unwrap();
                Err(uncertain_failure())
            },
            || 12,
            |_| {},
        )
        .await
        .unwrap();
        assert!(result.item.is_none());
        let sent = store.get("1", "intent").await.unwrap().unwrap();
        assert_eq!(sent.item.state, OutboxStatus::Sent);
        assert_eq!(sent.item.message_id, Some(88));
    }

    #[tokio::test]
    async fn wire_observes_committed_sending_and_preflight_failures_remain_cancellable() {
        let store = store().await;
        store
            .enqueue("1", "intent", "7", "body", 123, 10, None)
            .await
            .unwrap();
        let candidate = store.next_ready("1", 10).await.unwrap().unwrap();
        let result = attempt(
            &store,
            &candidate,
            async { Ok(()) },
            |_| async {
                assert_eq!(
                    store.get("1", "intent").await.unwrap().unwrap().item.state,
                    OutboxStatus::Sending
                );
                Ok(Acknowledgement {
                    message_id: 88,
                    date: Some(12),
                })
            },
            || 12,
            |item| assert_eq!(item.state, OutboxStatus::Sending),
        )
        .await
        .unwrap();
        assert_eq!(result.item.unwrap().state, OutboxStatus::Sent);
        store
            .enqueue("1", "offline", "8", "saved", 124, 10, None)
            .await
            .unwrap();
        let queued = store.next_ready("1", 10).await.unwrap().unwrap();
        let result = attempt::<(), _, _, _, _>(
            &store,
            &queued,
            async {
                Err(SendFailure {
                    uncertain: false,
                    ..uncertain_failure()
                })
            },
            |_| async { panic!("preflight failure cannot submit") },
            || 12,
            |_| {},
        )
        .await
        .unwrap();
        let item = result.item.unwrap();
        assert_eq!(item.attempts, 0);
        assert!(item.can_cancel);
        assert_eq!(item.state, OutboxStatus::Queued);
    }

    #[test]
    fn retry_policy_caps_backoff_and_never_shortens_server_waits() {
        assert_eq!((retry_delay(1), retry_delay(4), retry_delay(9)), (1, 8, 30));
        assert!(failure_update(&uncertain_failure(), 5, 10)
            .retry_at
            .is_none());
        let wait = SendFailure {
            retry_after_seconds: Some(3600),
            uncertain: false,
            ..uncertain_failure()
        };
        assert_eq!(failure_update(&wait, 5, 10).retry_at, Some(3611));
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn database() -> (OutboxStore, sqlx::SqlitePool) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        (OutboxStore::new(pool.clone()), pool)
    }

    #[tokio::test]
    async fn offline_preflight_backoff_increases_without_claiming_or_losing_cancellation() {
        let (store, _) = database().await;
        store
            .enqueue("1", "intent", "7", "saved offline", 42, 10, None)
            .await
            .unwrap();
        for (time, deadline) in [
            (10, 11),
            (11, 13),
            (13, 17),
            (17, 25),
            (25, 41),
            (41, 71),
            (71, 101),
        ] {
            let candidate = store.next_ready("1", time).await.unwrap().unwrap();
            let result = attempt::<(), _, _, _, _>(
                &store,
                &candidate,
                async {
                    Err(SendFailure {
                        code: "connection_error",
                        message: "Offline",
                        retry_after_seconds: None,
                        uncertain: false,
                        transient: true,
                        authentication: false,
                    })
                },
                |_| async { panic!("offline preflight must not transmit") },
                || time,
                |_| {},
            )
            .await
            .unwrap();
            let queued = result.item.unwrap();
            assert_eq!(queued.next_attempt_at, Some(deadline));
            assert_eq!(queued.attempts, 0);
            assert!(queued.can_cancel);
            assert_eq!(
                store.get("1", "intent").await.unwrap().unwrap().random_id,
                42
            );
        }
    }

    #[tokio::test]
    async fn cache_write_failure_cannot_requeue_a_server_confirmed_send() {
        let (store, pool) = database().await;
        store
            .enqueue("1", "intent", "7", "confirmed body", 42, 10, None)
            .await
            .unwrap();
        let candidate = store.next_ready("1", 10).await.unwrap().unwrap();
        let result = attempt(
            &store,
            &candidate,
            async { Ok(()) },
            |_| async {
                Ok(Acknowledgement {
                    message_id: 99,
                    date: Some(12),
                })
            },
            || 12,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(result.item.unwrap().state, OutboxStatus::Sent);
        // Isolated schema fault affects cache persistence, not the outbox ledger.
        sqlx::query("DROP TABLE conversation_messages")
            .execute(&pool)
            .await
            .unwrap();
        let cache = super::super::cache::ConversationCache::new(pool);
        let error = cache
            .apply_live_message(
                "1",
                ConversationChat {
                    account_id: "1".into(),
                    id: "7".into(),
                    title: "Test chat".into(),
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
                },
                ConversationMessage {
                    account_id: "1".into(),
                    chat_id: "7".into(),
                    id: 99,
                    text: "confirmed body".into(),
                    entities: Vec::new(),
                    outgoing: true,
                    document_name: None,
                    has_document: false,
                    date: 12,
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
                },
                true,
            )
            .await
            .unwrap_err();
        assert!(!error.is_empty());
        let confirmed = store.get("1", "intent").await.unwrap().unwrap();
        assert_eq!(confirmed.item.state, OutboxStatus::Sent);
        assert_eq!(confirmed.item.message_id, Some(99));
        assert!(store.next_ready("1", 100).await.unwrap().is_none());
        assert!(!confirmed.item.can_retry);
    }

    #[tokio::test]
    async fn authentication_failure_requests_pause_without_submitting_the_payload() {
        let (store, _) = database().await;
        store
            .enqueue("1", "intent", "7", "private body", 42, 10, None)
            .await
            .unwrap();
        let candidate = store.next_ready("1", 10).await.unwrap().unwrap();
        let result = attempt::<(), _, _, _, _>(
            &store,
            &candidate,
            async {
                Err(SendFailure {
                    code: "unauthorized",
                    message: "Sign in again",
                    retry_after_seconds: None,
                    uncertain: false,
                    transient: false,
                    authentication: true,
                })
            },
            |_| async { panic!("an unauthorized account must not submit") },
            || 12,
            |_| {},
        )
        .await
        .unwrap();
        assert!(result.failure.unwrap().authentication);
        assert_eq!(result.item.unwrap().state, OutboxStatus::Queued);
        assert!(store.next_ready("2", 13).await.unwrap().is_none());
        assert_eq!(
            store.next_ready("1", 13).await.unwrap().unwrap().random_id,
            42
        );
        assert_eq!(
            store
                .get("1", "intent")
                .await
                .unwrap()
                .unwrap()
                .item
                .attempts,
            0
        );
    }

    #[tokio::test]
    async fn durable_payload_limit_matches_telegram_utf16_units() {
        let (store, _) = database().await;
        assert!(store
            .enqueue("1", "fits", "7", &"😀".repeat(2048), 42, 10, None)
            .await
            .is_ok());
        assert!(store
            .enqueue("1", "too-long", "7", &"😀".repeat(2049), 43, 10, None)
            .await
            .is_err());
        let items = store.list("1").await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].client_id, "fits");
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct InFlight(Arc<AtomicBool>);
    impl Drop for InFlight {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    #[tokio::test]
    async fn authorization_change_waits_for_the_old_send_future_to_drop() {
        let runtime = OutboxRuntime::default();
        let active = Arc::new(AtomicBool::new(false));
        let in_flight = active.clone();
        let (ready, started) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _guard = InFlight(in_flight.clone());
            in_flight.store(true, Ordering::Release);
            let _ = ready.send(());
            std::future::pending::<()>().await;
        });
        *runtime.task.lock().unwrap() = Some(Running {
            account: "original-account".into(),
            task,
        });
        started.await.unwrap();
        assert!(active.load(Ordering::Acquire));
        runtime.stop_and_wait().await;
        assert!(!active.load(Ordering::Acquire));
        assert!(runtime.task.lock().unwrap().is_none());
    }
}
