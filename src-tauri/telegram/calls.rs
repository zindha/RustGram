use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use serde::Serialize;
use native_host::Emitter;
use vaegram::raw::{base, functions, types};
use vaegram::types::RawUpdate;
use vaegram::Client;

use super::TelegramState;

const PROTOCOL_MIN_LAYER: i32 = 92;
const PROTOCOL_MAX_LAYER: i32 = 92;

/// ntgcalls futures borrow a handle that is only `Send`. Poll each one on an owned
/// blocking thread, so no non-`Send` future crosses an async boundary.
macro_rules! ntg_run {
    ($runtime:expr, |$ntg:ident| $body:expr) => {{
        async {
            let ntg = $runtime.ntg.clone();
            let handle = $runtime.handle.clone();
            native_host::async_runtime::spawn_blocking(move || {
                let $ntg = ntg.lock().unwrap_or_else(|error| error.into_inner());
                handle.block_on($body)
            })
            .await
            .map_err(|error| format!("The call media worker stopped: {error}"))?
            .map_err(|error: ntgcalls::Error| error.to_string())
        }
    }};
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CallSnapshot {
    pub account_id: String,
    pub call_id: Option<i64>,
    pub user_id: Option<i64>,
    pub video: bool,
    pub direction: String,
    pub phase: String,
    pub muted: bool,
    pub connection: String,
    pub error: Option<String>,
    pub started_at: Option<i64>,
}

impl CallSnapshot {
    fn idle(account: &str) -> Self {
        Self {
            account_id: account.into(),
            call_id: None,
            user_id: None,
            video: false,
            direction: String::new(),
            phase: "idle".into(),
            muted: false,
            connection: "closed".into(),
            error: None,
            started_at: None,
        }
    }
}

#[derive(Clone, Copy)]
struct Peer {
    id: i64,
    access_hash: i64,
    user_id: i64,
    video: bool,
}

pub struct CallRuntime {
    app: native_host::AppHandle,
    client: Client,
    ntg: Arc<StdMutex<ntgcalls::NTgCalls>>,
    handle: tokio::runtime::Handle,
    peer: StdMutex<Option<Peer>>,
    incoming_hash: StdMutex<Option<Vec<u8>>>,
    exchanged: AtomicBool,
    connected: AtomicBool,
    auth_key: StdMutex<Option<Vec<u8>>>,
    auth_fingerprint: std::sync::atomic::AtomicI64,
    snapshot: StdMutex<CallSnapshot>,
    started: StdMutex<Option<Instant>>,
    connected_at: StdMutex<Option<i64>>,
}

impl CallRuntime {
    fn snapshot(&self) -> CallSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn update(&self, apply: impl FnOnce(&mut CallSnapshot)) {
        let snapshot = {
            let mut snapshot = self
                .snapshot
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            apply(&mut snapshot);
            snapshot.clone()
        };
        if let Err(error) = self.app.emit("telegram://call", &snapshot) {
            eprintln!("[calls] emit state: {error}");
        }
    }

    fn set_phase(&self, phase: &str, connection: &str) {
        self.update(|snapshot| {
            snapshot.phase = phase.into();
            snapshot.connection = connection.into();
            if phase == "active" && snapshot.started_at.is_none() {
                let seconds = self
                    .connected_at
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .unwrap_or_else(|| crate::local_data::now());
                snapshot.started_at = Some(seconds);
            }
        });
    }

    fn set_error(&self, message: String) {
        self.update(|snapshot| {
            snapshot.phase = "error".into();
            snapshot.error = Some(message);
        });
    }

    fn peer(&self) -> Option<Peer> {
        *self.peer.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn set_peer(&self, peer: Peer) {
        *self.peer.lock().unwrap_or_else(|error| error.into_inner()) = Some(peer);
        self.update(|snapshot| {
            snapshot.call_id = Some(peer.id);
            snapshot.user_id = Some(peer.user_id);
            snapshot.video = peer.video;
        });
    }

    async fn send_signaling(&self, data: Vec<u8>) {
        let Some(peer) = self.peer() else { return };
        let request = functions::phone::SendSignalingData {
            peer: input_call(peer.id, peer.access_hash),
            data,
        };
        if let Err(error) = self.client.invoke(&request).await {
            eprintln!("[calls] send signaling: {error}");
        }
    }

    async fn configure_media(&self, user_id: i64, video: bool) -> Result<(), String> {
        let microphone = ntgcalls::AudioDescription {
            media_source: ntgcalls::MediaSource::Device,
            sample_rate: 48_000,
            channel_count: 1,
            input: String::new(),
            keep_open: true,
            bitrate: None,
            format: None,
            max_delay_ms: None,
        };
        let speaker = microphone.clone();
        let camera = video.then(|| ntgcalls::VideoDescription {
            media_source: ntgcalls::MediaSource::Device,
            width: 1280,
            height: 720,
            fps: 30,
            input: String::new(),
            keep_open: true,
            format: None,
        });
        let media = ntgcalls::MediaDescription {
            microphone: Some(microphone),
            speaker: Some(speaker),
            camera,
            screen: None,
        };
        let playback = media.clone();
        ntg_run!(self, |ntg| ntg.set_stream_sources(user_id, ntgcalls::StreamMode::Capture, &media))
            .await
            .map_err(|error| format!("Could not open call capture devices: {error}"))?;
        ntg_run!(self, |ntg| ntg.set_stream_sources(user_id, ntgcalls::StreamMode::Playback, &playback))
            .await
            .map_err(|error| format!("Could not open call playback devices: {error}"))?;
        Ok(())
    }

    async fn connect(&self, call: &types::PhoneCall) -> Result<(), String> {
        if self.connected.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let result = self.connect_inner(call).await;
        if result.is_err() {
            self.connected.store(false, Ordering::Release);
        }
        result
    }

    async fn connect_inner(&self, call: &types::PhoneCall) -> Result<(), String> {
        let Some(peer) = self.peer() else {
            return Err("The call peer is unavailable.".into());
        };
        let servers: Vec<ntgcalls::RTCServer> = call
            .connections
            .iter()
            .filter_map(|connection| match connection {
                base::PhoneConnection::PhoneConnection(item) => Some(ntgcalls::RTCServer {
                    id: item.id as u64,
                    ipv4: item.ip.clone(),
                    ipv6: item.ipv6.clone(),
                    port: item.port.clamp(0, u16::MAX as i32) as u16,
                    username: String::new(),
                    password: String::new(),
                    turn: false,
                    stun: false,
                    tcp: item.tcp,
                    peer_tag: item.peer_tag.clone(),
                }),
                base::PhoneConnection::PhoneConnectionWebrtc(item) => Some(ntgcalls::RTCServer {
                    id: item.id as u64,
                    ipv4: item.ip.clone(),
                    ipv6: item.ipv6.clone(),
                    port: item.port.clamp(0, u16::MAX as i32) as u16,
                    username: item.username.clone(),
                    password: item.password.clone(),
                    turn: item.turn,
                    stun: item.stun,
                    tcp: false,
                    peer_tag: Vec::new(),
                }),
            })
            .collect();
        if servers.is_empty() {
            return Err("Telegram did not provide a call connection.".into());
        }
        let base::PhoneCallProtocol::PhoneCallProtocol(protocol) = &call.protocol;
        let versions = protocol.library_versions.clone();
        let p2p_allowed = call.p2p_allowed;
        ntg_run!(self, |ntg| ntg.connect_p2p(
            peer.user_id,
            &servers,
            &versions,
            p2p_allowed,
            None,
        ))
        .await
        .map_err(|error| format!("Could not connect the call media: {error}"))?;
        *self
            .started
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(Instant::now());
        self.set_phase("connecting", "connecting");
        Ok(())
    }

    async fn exchange_and_confirm(&self, g_a_or_b: &[u8], key_fingerprint: i64) -> Result<(), String> {
        let Some(peer) = self.peer() else {
            return Err("The call peer is unavailable.".into());
        };
        self.ensure_exchange(g_a_or_b, key_fingerprint).await?;
        let auth_fingerprint = self
            .auth_fingerprint
            .load(Ordering::Acquire);
        let confirm = functions::phone::ConfirmCall {
            peer: input_call(peer.id, peer.access_hash),
            g_a: self
                .auth_key
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
                .ok_or_else(|| "The call key is unavailable.".to_owned())?,
            key_fingerprint: auth_fingerprint,
            protocol: protocol(),
        };
        let confirmed = self
            .client
            .invoke(&confirm)
            .await
            .map_err(|error| format!("Could not confirm the call: {error}"))?;
        let base::phone::PhoneCall::PhoneCall(confirmed) = confirmed;
        if let base::PhoneCall::PhoneCall(call) = confirmed.phone_call {
            self.connect(&call).await
        } else {
            Err("Telegram did not confirm the call.".into())
        }
    }

    async fn ensure_exchange(&self, g_a_or_b: &[u8], key_fingerprint: i64) -> Result<(), String> {
        if self.exchanged.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(peer) = self.peer() else {
            return Err("The call peer is unavailable.".into());
        };
        let key = g_a_or_b.to_vec();
        let auth = ntg_run!(self, |ntg| ntg.exchange_keys(peer.user_id, &key, key_fingerprint))
            .await
            .map_err(|error| format!("Could not complete call key exchange: {error}"))?;
        *self
            .auth_key
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(auth.g_a_or_b);
        self.auth_fingerprint.store(auth.key_fingerprint, Ordering::Release);
        self.exchanged.store(true, Ordering::Release);
        Ok(())
    }
}

fn input_call(id: i64, access_hash: i64) -> base::InputPhoneCall {
    base::InputPhoneCall::InputPhoneCall(Box::new(types::InputPhoneCall { id, access_hash }))
}

fn protocol() -> base::PhoneCallProtocol {
    let local = ntgcalls::NTgCalls::get_protocol().ok();
    base::PhoneCallProtocol::PhoneCallProtocol(Box::new(types::PhoneCallProtocol {
        udp_p2p: local.as_ref().is_none_or(|protocol| protocol.udp_p2p),
        udp_reflector: local.as_ref().is_some_and(|protocol| protocol.udp_reflector),
        min_layer: local.as_ref().map_or(PROTOCOL_MIN_LAYER, |protocol| protocol.min_layer),
        max_layer: local.as_ref().map_or(PROTOCOL_MAX_LAYER, |protocol| protocol.max_layer),
        library_versions: local.map_or_else(Vec::new, |protocol| protocol.library_versions),
    }))
}

pub struct CallManager {
    runtimes: StdMutex<std::collections::HashMap<String, Arc<CallRuntime>>>,
    listeners: StdMutex<HashSet<String>>,
}

impl Default for CallManager {
    fn default() -> Self {
        Self {
            runtimes: StdMutex::new(std::collections::HashMap::new()),
            listeners: StdMutex::new(HashSet::new()),
        }
    }
}

impl CallManager {
    pub fn snapshot(&self, account: &str) -> CallSnapshot {
        self.runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
            .map_or_else(|| CallSnapshot::idle(account), |runtime| runtime.snapshot())
    }

    pub fn remove(&self, account: &str) {
        self.listeners
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(account);
        self.runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(account);
    }

    fn runtime(&self, account: &str) -> Option<Arc<CallRuntime>> {
        self.runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
            .cloned()
    }

    async fn ensure_runtime(
        &self,
        account: &str,
        client: &Client,
        app: &native_host::AppHandle,
    ) -> Result<Arc<CallRuntime>, String> {
        if let Some(runtime) = self.runtime(account) {
            return Ok(runtime);
        }
        let mut ntg = ntgcalls::NTgCalls::new();
        let runtime = Arc::new(CallRuntime {
            app: app.clone(),
            client: client.clone(),
            ntg: Arc::new(StdMutex::new(ntgcalls::NTgCalls::new())),
            handle: tokio::runtime::Handle::current(),
            peer: StdMutex::new(None),
            incoming_hash: StdMutex::new(None),
            exchanged: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            auth_key: StdMutex::new(None),
            auth_fingerprint: std::sync::atomic::AtomicI64::new(0),
            snapshot: StdMutex::new(CallSnapshot::idle(account)),
            started: StdMutex::new(None),
            connected_at: StdMutex::new(None),
        });
        let weak = Arc::downgrade(&runtime);
        ntg.on_signaling_data(move |_user_id, data| {
            if let Some(runtime) = weak.upgrade() {
                native_host::async_runtime::spawn(async move { runtime.send_signaling(data).await });
            }
        });
        let weak = Arc::downgrade(&runtime);
        ntg.on_connection_change(move |_user_id, info| {
            if let Some(runtime) = weak.upgrade() {
                match info.state {
                    ntgcalls::ConnectionState::Connected => {
                        *runtime
                            .connected_at
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) =
                            Some(crate::local_data::now());
                        runtime.set_phase("active", "connected");
                    }
                    ntgcalls::ConnectionState::Connecting => runtime.set_phase("connecting", "connecting"),
                    ntgcalls::ConnectionState::Closed
                    | ntgcalls::ConnectionState::Failed
                    | ntgcalls::ConnectionState::Timeout => {
                        runtime.set_phase("ended", "closed");
                    }
                }
            }
        });
        *runtime
            .ntg
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = ntg;
        self.runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(account.into(), runtime.clone());
        Ok(runtime)
    }

    pub fn ensure_listener(
        &self,
        state: &Arc<TelegramState>,
        account: &str,
        client: &Client,
    ) {
        let inserted = self
            .listeners
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(account.to_owned());
        if !inserted {
            return;
        }
        let state = Arc::downgrade(state);
        let account = account.to_owned();
        client.on_raw_update(move |_, update| {
            let state = state.clone();
            let account = account.clone();
            async move {
                if let Some(state) = state.upgrade() {
                    state.calls.handle_update(&account, &update).await;
                }
                Ok(())
            }
        });
    }

    async fn handle_update(&self, account: &str, update: &RawUpdate) {
        let Some(runtime) = self.runtime(account) else { return };
        match update.raw() {
            base::Update::UpdatePhoneCallSignalingData(data) => {
                let Some(peer) = runtime.peer() else { return };
                if peer.id != data.phone_call_id {
                    return;
                }
                let data = data.data.clone();
                if let Err(error) = ntg_run!(runtime, |ntg| ntg.send_signaling_data(peer.user_id, &data)).await {
                    eprintln!("[calls] receive signaling: {error}");
                }
            }
            base::Update::UpdatePhoneCall(update) => match &update.phone_call {
                base::PhoneCall::PhoneCallRequested(call) => {
                    let pending = runtime.snapshot().phase == "idle" || runtime.snapshot().phase == "ended";
                    if !pending {
                        return;
                    }
                    let user_id = call.admin_id;
                    let peer = Peer {
                        id: call.id,
                        access_hash: call.access_hash,
                        user_id,
                        video: call.video,
                    };
                    runtime.set_peer(peer);
                    runtime.update(|snapshot| snapshot.direction = "incoming".into());
                    *runtime
                        .incoming_hash
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()) = Some(call.g_a_hash.clone());
                    runtime.set_phase("ringing", "closed");
                    let request = functions::phone::ReceivedCall {
                        peer: input_call(call.id, call.access_hash),
                    };
                    if let Err(error) = runtime.client.invoke(&request).await {
                        eprintln!("[calls] acknowledge incoming call: {error}");
                    }
                }
                base::PhoneCall::PhoneCallWaiting(call) => {
                    runtime.set_peer(Peer {
                        id: call.id,
                        access_hash: call.access_hash,
                        user_id: call.participant_id,
                        video: call.video,
                    });
                    runtime.set_phase("ringing", "closed");
                }
                base::PhoneCall::PhoneCallAccepted(call) => {
                    let peer = runtime.peer().unwrap_or(Peer {
                        id: call.id,
                        access_hash: call.access_hash,
                        user_id: call.participant_id,
                        video: call.video,
                    });
                    runtime.set_peer(Peer { id: call.id, access_hash: call.access_hash, ..peer });
                    if let Err(error) = runtime.exchange_and_confirm(&call.g_b, 0).await {
                        runtime.set_error(error);
                    }
                }
                base::PhoneCall::PhoneCall(call) => {
                    if let Err(error) = runtime.ensure_exchange(&call.g_a_or_b, call.key_fingerprint).await {
                        runtime.set_error(error);
                    } else if let Err(error) = runtime.connect(call).await {
                        runtime.set_error(error);
                    }
                }
                base::PhoneCall::PhoneCallDiscarded(call) => {
                    if let Some(peer) = runtime.peer() {
                        let _ = ntg_run!(runtime, |ntg| ntg.stop(peer.user_id)).await;
                    }
                    runtime.update(|snapshot| {
                        snapshot.phase = "ended".into();
                        snapshot.connection = "closed".into();
                        if let Some(duration) = call.duration {
                            snapshot.started_at = Some(crate::local_data::now() - duration as i64);
                        }
                    });
                }
                _ => {}
            },
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotCallbackResult {
    pub message: Option<String>,
    pub alert: bool,
    pub url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotCommandView {
    pub command: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WelcomeMessageView {
    pub id: i32,
    pub text: String,
    pub date: i32,
}

impl TelegramState {
    pub async fn welcome_messages(
        &self,
        account: &str,
        chat_id: &str,
    ) -> Result<Vec<WelcomeMessageView>, String> {
        let chat_id: i64 = chat_id
            .parse()
            .map_err(|_| "This chat has no welcome messages.".to_owned())?;
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        let messages = client
            .get_welcome_messages(chat_id)
            .await
            .map_err(|error| format!("Could not load welcome messages: {error}"))?;
        Ok(messages
            .into_iter()
            .map(|message| WelcomeMessageView {
                id: message.id,
                text: message.text,
                date: message.date,
            })
            .collect())
    }

    pub async fn bot_commands(
        &self,
        account: &str,
        user_id: i64,
    ) -> Result<Vec<BotCommandView>, String> {
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        let peer = client
            .resolve_peer(user_id)
            .await
            .map_err(|error| format!("Could not resolve this bot: {error}"))?;
        let input_user = match peer {
            base::InputPeer::InputPeerUser(user) => {
                base::InputUser::InputUser(Box::new(types::InputUser {
                    user_id: user.user_id,
                    access_hash: user.access_hash,
                }))
            }
            _ => return Err("Bot commands require a private bot chat.".into()),
        };
        let response = client
            .invoke(&functions::users::GetFullUser { id: input_user })
            .await
            .map_err(|error| format!("Could not load this bot's commands: {error}"))?;
        let base::users::UserFull::UserFull(full) = response;
        let base::UserFull::UserFull(full) = full.full_user;
        let Some(base::BotInfo::BotInfo(info)) = full.bot_info else {
            return Ok(Vec::new());
        };
        Ok(info
            .commands
            .unwrap_or_default()
            .into_iter()
            .map(|command| {
                let base::BotCommand::BotCommand(command) = command;
                BotCommandView {
                    command: command.command,
                    description: command.description,
                }
            })
            .collect())
    }

    pub async fn press_bot_button(
        &self,
        account: &str,
        chat_id: &str,
        message_id: i32,
        data: &str,
    ) -> Result<BotCallbackResult, String> {
        let chat_id: i64 = chat_id
            .parse()
            .map_err(|_| "This message has no bot keyboard.".to_owned())?;
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        let peer = client
            .resolve_peer(chat_id)
            .await
            .map_err(|error| format!("Could not resolve the chat: {error}"))?;
        let request = functions::messages::GetBotCallbackAnswer {
            game: false,
            peer,
            msg_id: message_id,
            data: Some(data.as_bytes().to_vec()),
            password: None,
        };
        let response = client
            .invoke(&request)
            .await
            .map_err(|error| format!("The bot did not answer this button: {error}"))?;
        let base::messages::BotCallbackAnswer::BotCallbackAnswer(result) = response;
        Ok(BotCallbackResult {
            message: result.message,
            alert: result.alert,
            url: result.url,
        })
    }

    pub async fn translate_message(
        &self,
        account: &str,
        chat_id: &str,
        message_id: i32,
        to_lang: &str,
    ) -> Result<String, String> {
        if !matches!(to_lang, "en" | "ar") {
            return Err("Choose English or Arabic translation.".into());
        }
        let chat_id: i64 = chat_id
            .parse()
            .map_err(|_| "This chat cannot be translated.".to_owned())?;
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        let peer = client
            .resolve_peer(chat_id)
            .await
            .map_err(|error| format!("Could not resolve the chat: {error}"))?;
        let request = functions::messages::TranslateText {
            peer: Some(peer),
            id: Some(vec![message_id]),
            text: None,
            to_lang: to_lang.to_owned(),
            tone: None,
        };
        let response = client
            .invoke(&request)
            .await
            .map_err(|error| format!("Telegram could not translate this message: {error}"))?;
        match response {
            base::messages::TranslatedText::TranslateResult(result) => result
                .result
                .first()
                .map(|text| match text {
                    base::TextWithEntities::TextWithEntities(text) => text.text.clone(),
                })
                .filter(|text| !text.is_empty())
                .ok_or_else(|| "Telegram returned an empty translation.".to_owned()),
        }
    }

    pub async fn transcribe_audio(
        &self,
        account: &str,
        chat_id: &str,
        message_id: i32,
    ) -> Result<String, String> {
        let chat_id: i64 = chat_id
            .parse()
            .map_err(|_| "This voice message cannot be transcribed.".to_owned())?;
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        let peer = client
            .resolve_peer(chat_id)
            .await
            .map_err(|error| format!("Could not resolve the chat: {error}"))?;
        let request = functions::messages::TranscribeAudio { peer, msg_id: message_id };
        for attempt in 0..10 {
            let response = client
                .invoke(&request)
                .await
                .map_err(|error| format!("Telegram could not transcribe this voice message: {error}"))?;
            let base::messages::TranscribedAudio::TranscribedAudio(result) = response;
            if !result.pending {
                return if result.text.trim().is_empty() {
                    Err("Telegram returned an empty transcription.".into())
                } else {
                    Ok(result.text)
                };
            }
            if attempt < 9 {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        Err("The transcription is still being prepared. Try again in a moment.".into())
    }

    pub async fn call_state(&self, account: &str) -> CallSnapshot {
        self.calls.snapshot(account)
    }

    pub async fn start_call(
        self: &Arc<Self>,
        account: &str,
        user_id: i64,
        video: bool,
        app: &native_host::AppHandle,
    ) -> Result<CallSnapshot, String> {
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        self.calls.ensure_listener(self, account, &client);
        let runtime = self.calls.ensure_runtime(account, &client, app).await?;
        if matches!(runtime.snapshot().phase.as_str(), "requesting" | "ringing" | "connecting" | "active") {
            return Err("A call is already in progress.".into());
        }
        let peer = client
            .resolve_peer(user_id)
            .await
            .map_err(|error| format!("Could not resolve this contact: {error}"))?;
        let input_user = match peer {
            base::InputPeer::InputPeerUser(user) => base::InputUser::InputUser(Box::new(types::InputUser {
                user_id: user.user_id,
                access_hash: user.access_hash,
            })),
            _ => return Err("Calls require a private Telegram account.".into()),
        };
        let dh = client
            .invoke(&functions::messages::GetDhConfig { version: 0, random_length: 256 })
            .await
            .map_err(|error| format!("Could not prepare the call: {error}"))?;
        let dh = match dh {
            base::messages::DhConfig::DhConfig(config) => ntgcalls::DhConfig {
                g: config.g,
                p: config.p,
                random: config.random,
            },
            base::messages::DhConfig::DhConfigNotModified(_) => {
                return Err("Telegram returned an incomplete call configuration.".into())
            }
        };
        ntg_run!(runtime, |ntg| ntg.create_p2p_call(user_id))
            .await
            .map_err(|error| format!("Could not start the call media: {error}"))?;
        runtime.configure_media(user_id, video).await?;
        runtime.update(|snapshot| snapshot.direction = "outgoing".into());
        runtime.exchanged.store(false, Ordering::Release);
        runtime.connected.store(false, Ordering::Release);
        let g_a_hash = ntg_run!(runtime, |ntg| ntg.init_exchange(user_id, &dh, None))
            .await
            .map_err(|error| format!("Could not create the call key: {error}"))?;
        let request = functions::phone::RequestCall {
            video,
            user_id: input_user,
            random_id: (crate::local_data::now() as i32) ^ (user_id as i32).rotate_left(7),
            g_a_hash,
            protocol: protocol(),
        };
        let response = client
            .invoke(&request)
            .await
            .map_err(|error| format!("Telegram could not place the call: {error}"))?;
        let base::phone::PhoneCall::PhoneCall(response) = response;
        match response.phone_call {
            base::PhoneCall::PhoneCallWaiting(call) => {
                runtime.set_peer(Peer {
                    id: call.id,
                    access_hash: call.access_hash,
                    user_id,
                    video,
                });
                runtime.set_phase("ringing", "closed");
            }
            base::PhoneCall::PhoneCall(call) => {
                runtime.set_peer(Peer {
                    id: call.id,
                    access_hash: call.access_hash,
                    user_id,
                    video,
                });
                if let Err(error) = runtime.exchange_and_confirm(&call.g_a_or_b, call.key_fingerprint).await {
                    runtime.set_error(error);
                }
            }
            _ => return Err("Telegram did not accept the call request.".into()),
        }
        Ok(runtime.snapshot())
    }

    pub async fn answer_call(
        self: &Arc<Self>,
        account: &str,
        video: bool,
    ) -> Result<CallSnapshot, String> {
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        let runtime = self
            .calls
            .runtime(account)
            .ok_or_else(|| "There is no incoming call to answer.".to_owned())?;
        let peer = runtime
            .peer()
            .ok_or_else(|| "There is no incoming call to answer.".to_owned())?;
        let g_a_hash = runtime
            .incoming_hash
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| "The incoming call key is unavailable.".to_owned())?;
        let dh = client
            .invoke(&functions::messages::GetDhConfig { version: 0, random_length: 256 })
            .await
            .map_err(|error| format!("Could not prepare the call: {error}"))?;
        let dh = match dh {
            base::messages::DhConfig::DhConfig(config) => ntgcalls::DhConfig {
                g: config.g,
                p: config.p,
                random: config.random,
            },
            base::messages::DhConfig::DhConfigNotModified(_) => {
                return Err("Telegram returned an incomplete call configuration.".into())
            }
        };
        ntg_run!(runtime, |ntg| ntg.create_p2p_call(peer.user_id))
            .await
            .map_err(|error| format!("Could not start the call media: {error}"))?;
        runtime.configure_media(peer.user_id, video).await?;
        runtime.exchanged.store(false, Ordering::Release);
        runtime.connected.store(false, Ordering::Release);
        let hash = g_a_hash.clone();
        let g_b = ntg_run!(runtime, |ntg| ntg.init_exchange(peer.user_id, &dh, Some(&hash)))
            .await
            .map_err(|error| format!("Could not accept the call key: {error}"))?;
        let request = functions::phone::AcceptCall {
            peer: input_call(peer.id, peer.access_hash),
            g_b,
            protocol: protocol(),
        };
        let accepted = client
            .invoke(&request)
            .await
            .map_err(|error| format!("Telegram could not accept the call: {error}"))?;
        let base::phone::PhoneCall::PhoneCall(accepted) = accepted;
        match accepted.phone_call {
            base::PhoneCall::PhoneCall(call) => {
                runtime.set_phase("connecting", "connecting");
                runtime.ensure_exchange(&call.g_a_or_b, call.key_fingerprint).await?;
                runtime.connect(&call).await?;
            }
            base::PhoneCall::PhoneCallAccepted(_) => {
                // Telegram accepted the call but the media key arrives in the later
                // phoneCall update; the overlay waits in the connecting phase.
                runtime.set_phase("connecting", "connecting");
            }
            _ => return Err("Telegram did not accept the call.".into()),
        }
        runtime.set_peer(Peer { video, ..peer });
        Ok(runtime.snapshot())
    }

    pub async fn end_call(&self, account: &str) -> Result<CallSnapshot, String> {
        let runtime = self
            .calls
            .runtime(account)
            .ok_or_else(|| "There is no active call.".to_owned())?;
        if let Some(peer) = runtime.peer() {
            let duration = runtime
                .started
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .map_or(0, |started| started.elapsed().as_secs() as i32);
            let discard = functions::phone::DiscardCall {
                video: peer.video,
                peer: input_call(peer.id, peer.access_hash),
                duration,
                reason: base::PhoneCallDiscardReason::PhoneCallDiscardReasonHangup,
                connection_id: 0,
            };
            let _ = runtime.client.invoke(&discard).await;
            let _ = ntg_run!(runtime, |ntg| ntg.stop(peer.user_id)).await;
        }
        runtime.set_phase("ended", "closed");
        Ok(runtime.snapshot())
    }

    pub async fn set_call_muted(&self, account: &str, muted: bool) -> Result<CallSnapshot, String> {
        let runtime = self
            .calls
            .runtime(account)
            .ok_or_else(|| "There is no active call.".to_owned())?;
        let peer = runtime
            .peer()
            .ok_or_else(|| "There is no active call.".to_owned())?;
        if muted {
            ntg_run!(runtime, |ntg| ntg.mute(peer.user_id))
                .await
                .map_err(|error| format!("Could not mute the microphone: {error}"))?;
        } else {
            ntg_run!(runtime, |ntg| ntg.unmute(peer.user_id))
                .await
                .map_err(|error| format!("Could not unmute the microphone: {error}"))?;
        }
        runtime.update(|snapshot| snapshot.muted = muted);
        Ok(runtime.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_snapshot_serializes_camel_case() {
        let snapshot = CallSnapshot::idle("7");
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(value["accountId"], "7");
        assert_eq!(value["phase"], "idle");
        assert_eq!(snapshot.started_at, None);
    }
}
