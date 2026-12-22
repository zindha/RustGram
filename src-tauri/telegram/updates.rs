use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use native_host::Emitter;
use serde::Serialize;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use vaegram::enums::{ChatAction, ClientEvent, UserStatus};
use vaegram::handlers::HandlerId;
use vaegram::{filters, Client};

use super::cache::{ConnectionState, ConversationChange, ConversationEvent};
use super::conversations::{emit_events, project_chat, project_message, project_reactions};
use super::{map_error, TelegramState};

const LINK: u8 = 1;
const RESYNC: u8 = 2;
const AUTH: u8 = 4;

/// Owns a single SDK dispatcher. Vaegram itself owns catch-up and gap recovery.
#[derive(Default)]
pub struct SyncService {
    start_gate: tokio::sync::Mutex<()>,
    generation: AtomicU64,
    task: Mutex<Option<RunningSync>>,
    // TelegramState owns one OnceCell<Client>. Keep the bridge across stop/start:
    // on_event cannot unregister, and must never accumulate callbacks.
    bridge: Arc<EventBridge>,
}

struct RunningSync {
    account_id: String,
    task: JoinHandle<()>,
    context: Weak<Context>,
}

#[derive(Default)]
struct EventBridge {
    inner: Mutex<BridgeState>,
}

#[derive(Default)]
struct BridgeState {
    attached: bool,
    signals: Weak<Signals>,
}

#[derive(Default)]
struct Signals {
    pending: AtomicU8,
    notify: Notify,
}

impl Signals {
    fn send(&self, flags: u8) {
        self.pending.fetch_or(flags, Ordering::Release);
        self.notify.notify_one();
    }

    fn take(&self) -> u8 {
        self.pending.swap(0, Ordering::AcqRel)
    }
}

impl EventBridge {
    fn attach(self: &Arc<Self>, client: &Client, signals: &Arc<Signals>) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.signals = Arc::downgrade(signals);
        if inner.attached {
            return;
        }
        inner.attached = true;
        let bridge = Arc::downgrade(self);
        client.on_event(move |event| {
            let flags = event_flags(&event);
            if flags == 0 {
                return;
            }
            if let Some(bridge) = bridge.upgrade() {
                let signals = bridge
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .signals
                    .upgrade();
                if let Some(signals) = signals {
                    signals.send(flags);
                }
            }
        });
    }
}

fn event_flags(event: &ClientEvent) -> u8 {
    match event {
        ClientEvent::Reconnected { .. } => LINK | RESYNC,
        ClientEvent::UpdatesSkipped { .. } | ClientEvent::UpdatesDropped { .. } => RESYNC,
        ClientEvent::DifferenceFailed { error, .. } => {
            if failure_kind(map_error(error).code) == FailureKind::Authentication {
                AUTH
            } else {
                RESYNC
            }
        }
        _ => 0,
    }
}

impl SyncService {
    pub async fn start(
        &self,
        state: Arc<TelegramState>,
        account_id: String,
        app: native_host::AppHandle,
    ) -> Result<(), String> {
        let generation = self.generation.load(Ordering::Acquire);
        let _gate = self.start_gate.lock().await;
        let previous = {
            let mut slot = self
                .task
                .lock()
                .map_err(|_| "Conversation sync state is poisoned".to_string())?;
            if slot.as_ref().is_some_and(|running| {
                running.account_id == account_id
                    && running
                        .context
                        .upgrade()
                        .is_some_and(|context| context.active.load(Ordering::Acquire))
                    && !running.task.is_finished()
            }) {
                return Ok(());
            }
            slot.take()
        };
        if let Some(previous) = previous {
            if let Some(context) = previous.context.upgrade() {
                context.deactivate();
            }
            previous.task.abort();
            // A cancelled run must release the SDK's Running guard before another
            // run claims it, including an immediate StrictMode reinitialization.
            let _ = previous.task.await;
        }
        let context = Arc::new(Context {
            state: Arc::downgrade(&state),
            account_id: account_id.clone(),
            app,
            signals: Arc::new(Signals::default()),
            active: AtomicBool::new(true),
            revision: AtomicI64::new(0),
            handlers: Mutex::new(None),
        });
        let mut slot = self
            .task
            .lock()
            .map_err(|_| "Conversation sync state is poisoned".to_string())?;
        if self.generation.load(Ordering::Acquire) != generation {
            return Ok(());
        }
        let task_context = context.clone();
        let bridge = self.bridge.clone();
        // Cleanup exists before the first poll, so abort-before-poll is safe too.
        let cleanup = Cleanup(context.clone());
        let task = tokio::spawn(async move {
            let _cleanup = cleanup;
            supervise(state, task_context, bridge).await;
        });
        *slot = Some(RunningSync {
            account_id,
            task,
            context: Arc::downgrade(&context),
        });
        Ok(())
    }

    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let slot = self.task.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(running) = slot.as_ref() {
            if let Some(context) = running.context.upgrade() {
                context.deactivate();
            }
            running.task.abort();
        }
    }
}

impl Drop for SyncService {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Context {
    state: Weak<TelegramState>,
    account_id: String,
    app: native_host::AppHandle,
    signals: Arc<Signals>,
    active: AtomicBool,
    revision: AtomicI64,
    handlers: Mutex<Option<RegisteredHandlers>>,
}

struct Cleanup(Arc<Context>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.0.deactivate();
    }
}

struct RegisteredHandlers {
    client: Client,
    ids: Vec<HandlerId>,
}

impl Drop for RegisteredHandlers {
    fn drop(&mut self) {
        for id in &self.ids {
            self.client.remove_handler(*id);
        }
    }
}

impl Context {
    fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
        self.handlers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }

    fn emit_committed(&self, result: Result<Vec<ConversationEvent>, String>) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        match result {
            Ok(events) => {
                for event in &events {
                    self.revision.fetch_max(event.revision, Ordering::AcqRel);
                }
                emit_events(&self.app, events);
            }
            Err(error) => {
                eprintln!("Telegram conversation cache update failed: {error}");
                self.control(ConversationChange::Connection {
                    state: ConnectionState::Error,
                    detail: Some("Could not save Telegram conversation updates locally.".into()),
                });
            }
        }
    }

    fn control(&self, change: ConversationChange) {
        if self.active.load(Ordering::Acquire) {
            emit_events(
                &self.app,
                vec![ConversationEvent {
                    account_id: self.account_id.clone(),
                    revision: self.revision.load(Ordering::Acquire),
                    change,
                }],
            );
        }
    }

    fn connection(&self, state: ConnectionState, detail: Option<String>) {
        if let Some(telegram) = self.state.upgrade() {
            telegram.set_account_connection(&self.account_id, state);
            if state == ConnectionState::Online {
                telegram.wake_account(&self.account_id);
            }
        }
        self.control(ConversationChange::Connection { state, detail });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Transient,
    Authentication,
    Permanent,
}

fn failure_kind(code: &str) -> FailureKind {
    match code {
        "connection_error" | "timeout" => FailureKind::Transient,
        "unauthorized" | "account_mismatch" => FailureKind::Authentication,
        _ => FailureKind::Permanent,
    }
}

fn next_backoff(seconds: u64) -> u64 {
    seconds.saturating_mul(2).min(30)
}

async fn authentication_required(state: &TelegramState, context: &Context) {
    if let Err(error) = state.cache.mark_needs_login(&context.account_id).await {
        eprintln!("Could not invalidate cached Telegram account: {error}");
        context.connection(
            ConnectionState::Error,
            Some("Could not update the local account session state.".into()),
        );
    }
    context.connection(
        ConnectionState::AuthenticationRequired,
        Some("Sign in to Telegram again.".into()),
    );
    state.stop_account(&context.account_id);
}

async fn supervise(state: Arc<TelegramState>, context: Arc<Context>, bridge: Arc<EventBridge>) {
    match state.cache.revision(&context.account_id).await {
        Ok(revision) => {
            context.revision.store(revision, Ordering::Release);
        }
        Err(error) => {
            eprintln!("Could not read Telegram cache revision: {error}");
            context.connection(
                ConnectionState::Error,
                Some("Could not read the local conversation cache.".into()),
            );
            return;
        }
    }
    let mut backoff = 1;
    let client = loop {
        context.connection(ConnectionState::Connecting, None);
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            state.sync_client(&context.account_id),
        )
        .await;
        let (kind, detail) = match result {
            Ok(Ok(client)) => break client,
            Ok(Err(error)) => (failure_kind(error.code), error.message),
            Err(_) => (FailureKind::Transient, "Connecting to Telegram timed out."),
        };
        match kind {
            FailureKind::Authentication => {
                authentication_required(&state, &context).await;
                return;
            }
            FailureKind::Permanent => {
                context.connection(ConnectionState::Error, Some(detail.into()));
                return;
            }
            FailureKind::Transient => {
                context.connection(ConnectionState::Offline, Some(detail.into()));
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = next_backoff(backoff);
            }
        }
    };
    bridge.attach(&client, &context.signals);
    if state.secret_chat(&context.account_id).is_none() {
        match super::secret_chats::SecretChatManager::restore(
            client.clone(),
            &state.local_pool,
            &context.account_id,
        )
        .await
        {
            Ok(manager) => {
                let mut managers = state.secret_chats.lock().unwrap_or_else(|e| e.into_inner());
                if context.active.load(Ordering::Acquire) {
                    managers.insert(context.account_id.clone(), manager);
                }
            }
            Err(_) => {
                eprintln!("[telegram] Secret chats unavailable: could not restore local state")
            }
        }
    }
    register_handlers(&client, &context);
    state
        .calls
        .ensure_listener(&state, &context.account_id, &client);

    // Keep maintenance in the supervisor future so it stops on teardown and
    // never blocks polling the SDK while a service RPC awaits its reply.
    let maintenance = async {
        loop {
            if context.active.load(Ordering::Acquire) && client.is_connected() {
                if let Some(manager) = state.secret_chat(&context.account_id) {
                    manager.maintain_keys().await;
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    };
    let expiry = async {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Some(manager) = state.secret_chat(&context.account_id) {
                manager.expire_messages();
            }
        }
    };
    let receipts = async {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if context.active.load(Ordering::Acquire) && client.is_connected() {
                if let Some(manager) = state.secret_chat(&context.account_id) {
                    manager.send_receipts().await;
                }
            }
        }
    };
    let run = async {
        tokio::select! {
            result=client.run()=>result,
            ()=expiry=>unreachable!("expiry is scoped to the client loop"),
            ()=receipts=>unreachable!("receipts are scoped to the client loop"),
            ()=maintenance=>unreachable!("maintenance is scoped to the client loop"),
        }
    };
    tokio::pin!(run);
    // Initial reconciliation is required even though on_connect does not fire
    // for a client's first connection. Never spawn or poll a second SDK run.
    context.signals.send(LINK | RESYNC);
    loop {
        tokio::select! {
            result = &mut run => {
                if let Err(error) = result {
                    let error = map_error(&error);
                    match failure_kind(error.code) {
                        FailureKind::Authentication => authentication_required(&state, &context).await,
                        FailureKind::Transient => context.connection(ConnectionState::Offline, Some(error.message.into())),
                        FailureKind::Permanent => context.connection(ConnectionState::Error, Some(error.message.into())),
                    }
                } else {
                    context.connection(ConnectionState::Offline, None);
                }
                return;
            }
            _ = context.signals.notify.notified() => {}
        }
        let flags = context.signals.take();
        if flags & AUTH != 0 {
            authentication_required(&state, &context).await;
            return;
        }
        // Native lifecycle hooks run in independent tasks. Their arrival order
        // says nothing about the *current* connection state.
        if !client.is_connected() {
            context.connection(ConnectionState::Offline, None);
            continue;
        }
        if flags & (LINK | RESYNC) == 0 {
            continue;
        }
        context.connection(ConnectionState::Online, None);
        let reconcile = state.sync_dialogs(&client, &context.account_id, &context.app);
        tokio::pin!(reconcile);
        // Keep the sole dispatcher running while dialog snapshots are fetched.
        let result = tokio::select! {
            result = &mut run => {
                if let Err(error) = result {
                    let error = map_error(&error);
                    if failure_kind(error.code) == FailureKind::Authentication {
                        authentication_required(&state, &context).await;
                    } else {
                        let status = if failure_kind(error.code) == FailureKind::Transient {
                            ConnectionState::Offline
                        } else {
                            ConnectionState::Error
                        };
                        context.connection(status, Some(error.message.into()));
                    }
                } else {
                    context.connection(ConnectionState::Offline, None);
                }
                return;
            }
            result = &mut reconcile => result,
            _ = context.signals.notify.notified() => {
                // A disconnect or authentication failure must not wait behind a
                // long dialog scan. Leave the flags pending for the outer loop;
                // snapshots already committed by sync_dialogs remain valid.
                context.signals.notify.notify_one();
                continue;
            }
        };
        match result {
            Ok(()) => {
                match state.cache.revision(&context.account_id).await {
                    Ok(revision) => {
                        context.revision.fetch_max(revision, Ordering::AcqRel);
                    }
                    Err(error) => {
                        eprintln!("Could not read reconciled Telegram cache revision: {error}");
                        context.connection(
                            ConnectionState::Error,
                            Some("Could not read the local conversation cache.".into()),
                        );
                        continue;
                    }
                }
                context.control(ConversationChange::Resync { chat_id: None });
            }
            Err(error) => {
                eprintln!("Telegram dialog reconciliation failed: {error}");
                context.connection(
                    ConnectionState::Error,
                    Some("Could not reconcile Telegram conversations.".into()),
                );
            }
        }
    }
}

fn register_handlers(client: &Client, context: &Arc<Context>) {
    let mut handlers = context
        .handlers
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !context.active.load(Ordering::Acquire) {
        return;
    }
    let mut ids = Vec::with_capacity(9);
    let weak = Arc::downgrade(context);
    ids.push(
        client
            .on_raw_update(move |_, update| {
                let context = weak.upgrade();
                let secret = matches!(
                    update.raw(),
                    vaegram::raw::base::Update::UpdateEncryption(_)
                        | vaegram::raw::base::Update::UpdateNewEncryptedMessage(_)
                        | vaegram::raw::base::Update::UpdateEncryptedMessagesRead(_)
                );
                let acknowledgement = super::outbox::transport::acknowledge_update(update.raw());
                async move {
                    if secret {
                        if let Some(context) = context
                            .as_ref()
                            .filter(|c| c.active.load(Ordering::Acquire))
                        {
                            if let Some(manager) = context
                                .state
                                .upgrade()
                                .and_then(|s| s.secret_chat(&context.account_id))
                            {
                                if manager.update(update.raw()).await.is_err() {
                                    eprintln!("[telegram] Could not apply secret chat update");
                                }
                            }
                        }
                        return Ok(());
                    }
                    if let (Some(context), Some((random_id, message_id))) = (
                        context.filter(|context| context.active.load(Ordering::Acquire)),
                        acknowledgement,
                    ) {
                        if let Some(state) = context.state.upgrade() {
                            state
                                .acknowledge_outbox(
                                    &context.account_id,
                                    random_id,
                                    message_id,
                                    &context.app,
                                )
                                .await;
                        }
                    }
                    Ok(())
                }
            })
            .id(),
    );
    for is_new in [true, false] {
        let weak = Arc::downgrade(context);
        let callback = move |message: vaegram::types::Message| {
            let context = weak.upgrade();
            async move {
                if let Some(context) = context.filter(|c| c.active.load(Ordering::Acquire)) {
                    if let Some(state) = context.state.upgrade() {
                        let result = state
                            .cache
                            .apply_live_message(
                                &context.account_id,
                                project_chat(&context.account_id, &message.chat),
                                project_message(&context.account_id, &message),
                                is_new,
                            )
                            .await;
                        let committed = result.is_ok();
                        context.emit_committed(result);
                        if committed {
                            state
                                .note_outbox_cache(&context.account_id, &context.app)
                                .await;
                        }
                    }
                }
                Ok(())
            }
        };
        ids.push(if is_new {
            client.on_message(filters::all(), callback).id()
        } else {
            client.on_edited_message(filters::all(), callback).id()
        });
    }
    let weak = Arc::downgrade(context);
    ids.push(
        client
            .on_reactions(filters::all(), move |update| {
                let context = weak.upgrade();
                async move {
                    if let Some(context) = context.filter(|c| c.active.load(Ordering::Acquire)) {
                        if let Some(state) = context.state.upgrade() {
                            let chat_id = update.chat.id.to_string();
                            let result = state
                                .cache
                                .apply_reactions(
                                    &context.account_id,
                                    &chat_id,
                                    update.message_id,
                                    project_reactions(Some(&update.reactions)),
                                )
                                .await;
                            context.emit_committed(result);
                        }
                    }
                    Ok(())
                }
            })
            .id(),
    );
    let weak = Arc::downgrade(context);
    ids.push(
        client
            .on_deleted_messages(filters::all(), move |update| {
                let context = weak.upgrade();
                async move {
                    if let Some(context) = context.filter(|c| c.active.load(Ordering::Acquire)) {
                        if let Some(state) = context.state.upgrade() {
                            let chat_id = update.chat.as_ref().map(|chat| chat.id.to_string());
                            let result = state
                                .cache
                                .delete_messages(
                                    &context.account_id,
                                    chat_id.as_deref(),
                                    &update.message_ids,
                                )
                                .await;
                            let committed = result.is_ok();
                            context.emit_committed(result);
                            if committed {
                                state
                                    .note_outbox_cache(&context.account_id, &context.app)
                                    .await;
                            }
                        }
                    }
                    Ok(())
                }
            })
            .id(),
    );
    let weak = Arc::downgrade(context);
    ids.push(
        client
            .on_read_history(filters::all(), move |update| {
                let context = weak.upgrade();
                async move {
                    // Topic/comment-thread markers must not clear whole-chat unread counts.
                    if update.message_thread_id.is_none() {
                        if let Some(context) = context.filter(|c| c.active.load(Ordering::Acquire))
                        {
                            if let Some(state) = context.state.upgrade() {
                                let result = state
                                    .cache
                                    .apply_read(
                                        &context.account_id,
                                        &update.chat.id.to_string(),
                                        update.is_outgoing,
                                        update.max_id,
                                        update.unread_count,
                                    )
                                    .await;
                                context.emit_committed(result);
                            }
                        }
                    }
                    Ok(())
                }
            })
            .id(),
    );
    let weak = Arc::downgrade(context);
    ids.push(
        client
            .on_chat_action(filters::all(), move |update| {
                if let Some(context) = weak.upgrade().filter(|c| c.active.load(Ordering::Acquire)) {
                    if let Some(event) = typing_presence(
                        &context.account_id,
                        update.chat.id,
                        update.from_user.as_ref().map(|user| user.id),
                        update.action,
                    ) {
                        emit_presence(&context.app, event);
                    }
                }
                std::future::ready(Ok(()))
            })
            .id(),
    );
    let weak = Arc::downgrade(context);
    ids.push(
        client
            .on_user_status(filters::all(), move |update| {
                if let Some(context) = weak.upgrade().filter(|c| c.active.load(Ordering::Acquire)) {
                    if let Some(event) = status_presence(
                        &context.account_id,
                        update.user.id,
                        update.user.status,
                        update.user.next_offline_date,
                    ) {
                        emit_presence(&context.app, event);
                    }
                }
                std::future::ready(Ok(()))
            })
            .id(),
    );
    for connect in [true, false] {
        let signals = Arc::downgrade(&context.signals);
        let callback = move |_: Client| {
            if let Some(signals) = signals.upgrade() {
                signals.send(LINK | RESYNC);
            }
            std::future::ready(Ok(()))
        };
        ids.push(if connect {
            client.on_connect(callback).id()
        } else {
            client.on_disconnect(callback).id()
        });
    }
    *handlers = Some(RegisteredHandlers {
        client: client.clone(),
        ids,
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PresenceAction {
    Typing,
    Online,
    Offline,
}

#[derive(Clone, Serialize)]
struct PresenceEvent {
    account_id: String,
    chat_id: i64,
    user_id: i64,
    action: PresenceAction,
    until: Option<i64>,
}

fn emit_presence(app: &native_host::AppHandle, event: PresenceEvent) {
    if let Err(error) = app.emit("telegram://presence", event) {
        eprintln!("Could not emit Telegram presence: {error}");
    }
}

fn typing_presence(
    account_id: &str,
    chat_id: i64,
    user_id: Option<i64>,
    action: ChatAction,
) -> Option<PresenceEvent> {
    if action != ChatAction::Typing {
        return None;
    }
    // Chat.id already uses the native Bot-API-style signed peer id. Anonymous
    // sender-chat activity has no user id; do not invent one.
    let user_id = user_id?;
    Some(PresenceEvent {
        account_id: account_id.to_owned(),
        chat_id,
        user_id,
        action: PresenceAction::Typing,
        until: None,
    })
}

fn status_presence(
    account_id: &str,
    user_id: i64,
    status: Option<UserStatus>,
    expires: Option<i32>,
) -> Option<PresenceEvent> {
    let (action, until) = match status? {
        // next_offline_date is the server's absolute Unix timestamp, not last seen.
        UserStatus::Online => (PresenceAction::Online, expires.map(i64::from)),
        UserStatus::Offline
        | UserStatus::Recently
        | UserStatus::LastWeek
        | UserStatus::LastMonth
        | UserStatus::LongAgo => (PresenceAction::Offline, None),
        _ => return None,
    };
    Some(PresenceEvent {
        account_id: account_id.to_owned(),
        chat_id: user_id,
        user_id,
        action,
        until,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_text_typing_from_a_user_produces_typing_presence() {
        for action in [
            ChatAction::Cancel,
            ChatAction::UploadDocument,
            ChatAction::RecordAudio,
        ] {
            assert!(typing_presence("11", -42, Some(7), action).is_none());
        }
        assert!(typing_presence("11", -42, None, ChatAction::Typing).is_none());
        let event = typing_presence("11", -1_000_000_000_042, Some(7), ChatAction::Typing).unwrap();
        assert_eq!(event.account_id, "11");
        assert_eq!(event.chat_id, -1_000_000_000_042);
        assert_eq!(event.user_id, 7);
        assert_eq!(event.action, PresenceAction::Typing);
        assert_eq!(event.until, None);
    }

    #[test]
    fn online_expiration_is_unix_seconds_not_last_seen() {
        let event =
            status_presence("11", 7, Some(UserStatus::Online), Some(1_800_000_000)).unwrap();
        assert_eq!(event.account_id, "11");
        assert_eq!(event.chat_id, 7);
        assert_eq!(event.user_id, 7);
        assert_eq!(event.action, PresenceAction::Online);
        assert_eq!(event.until, Some(1_800_000_000));
    }

    #[test]
    fn hidden_status_clears_online_without_exposing_a_last_seen_time() {
        for status in [
            UserStatus::Offline,
            UserStatus::Recently,
            UserStatus::LastWeek,
            UserStatus::LastMonth,
            UserStatus::LongAgo,
        ] {
            let event = status_presence("11", 7, Some(status), None).unwrap();
            assert_eq!(event.action, PresenceAction::Offline);
            assert_eq!(event.until, None);
        }
        assert!(status_presence("11", 7, None, None).is_none());
    }

    #[test]
    fn retries_only_transient_connection_failures() {
        for code in ["connection_error", "timeout"] {
            assert_eq!(failure_kind(code), FailureKind::Transient);
        }
        for code in ["unauthorized", "account_mismatch"] {
            assert_eq!(failure_kind(code), FailureKind::Authentication);
        }
        for code in [
            "configuration_error",
            "storage_error",
            "telegram_error",
            "flood_wait",
        ] {
            assert_eq!(failure_kind(code), FailureKind::Permanent);
        }
        let mut delay = 1;
        let mut delays = Vec::new();
        for _ in 0..8 {
            delays.push(delay);
            delay = next_backoff(delay);
        }
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn repeated_lifecycle_signals_coalesce_without_losing_reconciliation() {
        let signals = Signals::default();
        signals.send(LINK);
        signals.send(RESYNC);
        signals.send(LINK);
        assert_eq!(signals.take(), LINK | RESYNC);
        assert_eq!(signals.take(), 0);
        signals.send(AUTH);
        assert_eq!(signals.take(), AUTH);
    }

    #[test]
    fn stopped_signal_targets_do_not_retain_a_client_or_application() {
        let signals = Arc::new(Signals::default());
        let bridge = EventBridge {
            inner: Mutex::new(BridgeState {
                attached: true,
                signals: Arc::downgrade(&signals),
            }),
        };
        let weak = Arc::downgrade(&signals);
        drop(signals);
        assert!(weak.upgrade().is_none());
        assert!(bridge.inner.lock().unwrap().signals.upgrade().is_none());
    }
}
