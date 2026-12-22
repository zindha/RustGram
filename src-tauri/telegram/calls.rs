use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use native_host::Emitter;
use serde::Serialize;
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
    /// Group calls carry the owning chat's title for the call panel.
    pub chat_title: Option<String>,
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
            chat_title: None,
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
    remote_frame: SharedCallFrame,
    local_frame: SharedCallFrame,
    remote_decoder: StdMutex<Option<CallVideoDecoder>>,
    local_decoder: StdMutex<Option<CallVideoDecoder>>,
    remote_decoder_failed: AtomicBool,
    local_decoder_failed: AtomicBool,
}

type SharedCallFrame = Arc<StdMutex<Option<(u32, u32, Vec<u8>)>>>;

const CALL_VIDEO_W: u32 = 640;
const CALL_VIDEO_H: u32 = 360;

struct CallVideoDecoder {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    codec: ntgcalls::Codec,
}

impl Drop for CallVideoDecoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_call_decoder(
    codec: ntgcalls::Codec,
    rotation: ntgcalls::VideoRotation,
    slot: SharedCallFrame,
) -> Option<CallVideoDecoder> {
    use std::io::Read as _;
    let format = match codec {
        ntgcalls::Codec::H264 => "h264",
        ntgcalls::Codec::H265 => "hevc",
        ntgcalls::Codec::Vp8 => "vp8",
        ntgcalls::Codec::Vp9 => "vp9",
        ntgcalls::Codec::Av1 => "av1",
        _ => return None,
    };
    let transpose = match rotation {
        ntgcalls::VideoRotation::VideoRotation0 => "",
        ntgcalls::VideoRotation::VideoRotation90 => ",transpose=1",
        ntgcalls::VideoRotation::VideoRotation180 => ",transpose=1,transpose=1",
        ntgcalls::VideoRotation::VideoRotation270 => ",transpose=2",
    };
    let vf = format!(
        "scale={CALL_VIDEO_W}:{CALL_VIDEO_H}:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad={CALL_VIDEO_W}:{CALL_VIDEO_H}:(ow-iw)/2:(oh-ih)/2{transpose}"
    );
    let mut child = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-f",
            format,
            "-i",
            "pipe:0",
            "-an",
            "-vf",
            &vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;
    std::thread::spawn(move || {
        let frame_size = (CALL_VIDEO_W * CALL_VIDEO_H * 3) as usize;
        let mut buffer = vec![0u8; frame_size];
        loop {
            if stdout.read_exact(&mut buffer).is_err() {
                break;
            }
            if let Ok(mut target) = slot.lock() {
                *target = Some((CALL_VIDEO_W, CALL_VIDEO_H, buffer.clone()));
            }
        }
    });
    Some(CallVideoDecoder {
        child,
        stdin: Some(stdin),
        codec,
    })
}

fn rotate_rgb_cw(rgb: &[u8], width: u32, height: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = (width as usize, height as usize);
    let mut out = vec![0u8; rgb.len()];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 3;
            let dst = (x * h + (h - 1 - y)) * 3;
            out[dst] = rgb[src];
            out[dst + 1] = rgb[src + 1];
            out[dst + 2] = rgb[src + 2];
        }
    }
    (height, width, out)
}

fn i420_to_rgb(
    data: &[u8],
    width: u32,
    height: u32,
    rotation: ntgcalls::VideoRotation,
) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let y_size = w * h;
    let uv_size = (w / 2) * (h / 2);
    if data.len() < y_size + uv_size * 2 {
        return None;
    }
    let step = if w > 640 { (w + 639) / 640 } else { 1 };
    let out_w = w / step;
    let out_h = h / step;
    if out_w == 0 || out_h == 0 {
        return None;
    }
    let y_plane = &data[..y_size];
    let u_plane = &data[y_size..y_size + uv_size];
    let v_plane = &data[y_size + uv_size..y_size + 2 * uv_size];
    let chroma_w = w / 2;
    let mut rgb = vec![0u8; out_w * out_h * 3];
    for oy in 0..out_h {
        for ox in 0..out_w {
            let sx = ox * step;
            let sy = oy * step;
            let y = f32::from(y_plane[sy * w + sx]);
            let cx = (sx / 2).min(chroma_w - 1);
            let cy = (sy / 2).min(h / 2 - 1);
            let u = f32::from(u_plane[cy * chroma_w + cx]) - 128.0;
            let v = f32::from(v_plane[cy * chroma_w + cx]) - 128.0;
            let index = (oy * out_w + ox) * 3;
            rgb[index] = (y + 1.402 * v).clamp(0.0, 255.0) as u8;
            rgb[index + 1] = (y - 0.34414 * u - 0.71414 * v).clamp(0.0, 255.0) as u8;
            rgb[index + 2] = (y + 1.772 * u).clamp(0.0, 255.0) as u8;
        }
    }
    let (w, h, rgb) = match rotation {
        ntgcalls::VideoRotation::VideoRotation0 => (out_w as u32, out_h as u32, rgb),
        ntgcalls::VideoRotation::VideoRotation90 => rotate_rgb_cw(&rgb, out_w as u32, out_h as u32),
        ntgcalls::VideoRotation::VideoRotation180 => {
            let mut flipped = Vec::with_capacity(rgb.len());
            for pixel in rgb.chunks_exact(3).rev() {
                flipped.extend_from_slice(pixel);
            }
            (out_w as u32, out_h as u32, flipped)
        }
        ntgcalls::VideoRotation::VideoRotation270 => {
            let (w1, h1, first) = rotate_rgb_cw(&rgb, out_w as u32, out_h as u32);
            rotate_rgb_cw(&first, w1, h1)
        }
    };
    Some((w, h, rgb))
}

impl CallRuntime {
    pub(crate) fn feed_call_frame(
        &self,
        local: bool,
        codec: ntgcalls::Codec,
        rotation: ntgcalls::VideoRotation,
        data: &[u8],
    ) {
        use std::io::Write as _;
        let (decoders, failed) = if local {
            (&self.local_decoder, &self.local_decoder_failed)
        } else {
            (&self.remote_decoder, &self.remote_decoder_failed)
        };
        if failed.load(Ordering::Relaxed) {
            return;
        }
        let slot = if local {
            self.local_frame.clone()
        } else {
            self.remote_frame.clone()
        };
        let Ok(mut guard) = decoders.lock() else {
            return;
        };
        let needs_spawn = match guard.as_ref() {
            Some(decoder) => decoder.codec != codec,
            None => true,
        };
        if needs_spawn {
            *guard = spawn_call_decoder(codec, rotation, slot);
            if guard.is_none() {
                failed.store(true, Ordering::Relaxed);
                return;
            }
        }
        let write_ok = {
            let decoder = guard.as_mut().expect("decoder just spawned");
            match decoder.stdin.as_mut() {
                Some(stdin) => stdin.write_all(data).is_ok(),
                None => false,
            }
        };
        if !write_ok {
            *guard = None;
            failed.store(true, Ordering::Relaxed);
        }
    }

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
        ntg_run!(self, |ntg| ntg.set_stream_sources(
            user_id,
            ntgcalls::StreamMode::Capture,
            &media
        ))
        .await
        .map_err(|error| format!("Could not open call capture devices: {error}"))?;
        ntg_run!(self, |ntg| ntg.set_stream_sources(
            user_id,
            ntgcalls::StreamMode::Playback,
            &playback
        ))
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

    async fn exchange_and_confirm(
        &self,
        g_a_or_b: &[u8],
        key_fingerprint: i64,
    ) -> Result<(), String> {
        let Some(peer) = self.peer() else {
            return Err("The call peer is unavailable.".into());
        };
        self.ensure_exchange(g_a_or_b, key_fingerprint).await?;
        let auth_fingerprint = self.auth_fingerprint.load(Ordering::Acquire);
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
        let auth = ntg_run!(self, |ntg| ntg.exchange_keys(
            peer.user_id,
            &key,
            key_fingerprint
        ))
        .await
        .map_err(|error| format!("Could not complete call key exchange: {error}"))?;
        *self
            .auth_key
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(auth.g_a_or_b);
        self.auth_fingerprint
            .store(auth.key_fingerprint, Ordering::Release);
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
        udp_reflector: local
            .as_ref()
            .is_some_and(|protocol| protocol.udp_reflector),
        min_layer: local
            .as_ref()
            .map_or(PROTOCOL_MIN_LAYER, |protocol| protocol.min_layer),
        max_layer: local
            .as_ref()
            .map_or(PROTOCOL_MAX_LAYER, |protocol| protocol.max_layer),
        library_versions: local.map_or_else(Vec::new, |protocol| protocol.library_versions),
    }))
}

pub struct CallManager {
    runtimes: StdMutex<std::collections::HashMap<String, Arc<CallRuntime>>>,
    group_runtimes: StdMutex<std::collections::HashMap<String, Arc<GroupCallRuntime>>>,
    listeners: StdMutex<HashSet<String>>,
}

impl Default for CallManager {
    fn default() -> Self {
        Self {
            runtimes: StdMutex::new(std::collections::HashMap::new()),
            group_runtimes: StdMutex::new(std::collections::HashMap::new()),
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

    pub fn latest_frame(&self, account: &str, local: bool) -> Option<(u32, u32, Vec<u8>)> {
        let runtime = self.runtime(account)?;
        let slot = if local {
            &runtime.local_frame
        } else {
            &runtime.remote_frame
        };
        let frame = slot.lock().ok()?.clone();
        frame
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
        self.group_runtimes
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
            remote_frame: Arc::new(StdMutex::new(None)),
            local_frame: Arc::new(StdMutex::new(None)),
            remote_decoder: StdMutex::new(None),
            local_decoder: StdMutex::new(None),
            remote_decoder_failed: AtomicBool::new(false),
            local_decoder_failed: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&runtime);
        ntg.on_signaling_data(move |_user_id, data| {
            if let Some(runtime) = weak.upgrade() {
                native_host::async_runtime::spawn(
                    async move { runtime.send_signaling(data).await },
                );
            }
        });
        let weak = Arc::downgrade(&runtime);
        ntg.on_connection_change(move |_user_id, info| {
            if let Some(runtime) = weak.upgrade() {
                match info.state {
                    ntgcalls::ConnectionState::Connected => {
                        if let Ok(mut decoder) = runtime.remote_decoder.lock() {
                            *decoder = None;
                        }
                        if let Ok(mut decoder) = runtime.local_decoder.lock() {
                            *decoder = None;
                        }
                        runtime
                            .remote_decoder_failed
                            .store(false, Ordering::Relaxed);
                        runtime.local_decoder_failed.store(false, Ordering::Relaxed);
                        if let Ok(mut frame) = runtime.remote_frame.lock() {
                            *frame = None;
                        }
                        if let Ok(mut frame) = runtime.local_frame.lock() {
                            *frame = None;
                        }
                        *runtime
                            .connected_at
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) =
                            Some(crate::local_data::now());
                        runtime.set_phase("active", "connected");
                    }
                    ntgcalls::ConnectionState::Connecting => {
                        runtime.set_phase("connecting", "connecting")
                    }
                    ntgcalls::ConnectionState::Closed
                    | ntgcalls::ConnectionState::Failed
                    | ntgcalls::ConnectionState::Timeout => {
                        runtime.set_phase("ended", "closed");
                    }
                }
            }
        });
        let weak = Arc::downgrade(&runtime);
        ntg.on_frames(move |_user_id, mode, device, frames| {
            let is_remote = mode == ntgcalls::StreamMode::Playback;
            if !is_remote && device != ntgcalls::StreamDevice::Camera {
                return;
            }
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            for frame in &frames {
                let codec = frame.frame_data.codec;
                if codec == ntgcalls::Codec::I420 {
                    let Some(converted) = i420_to_rgb(
                        &frame.data,
                        u32::from(frame.frame_data.width),
                        u32::from(frame.frame_data.height),
                        frame.frame_data.rotation,
                    ) else {
                        continue;
                    };
                    let slot = if is_remote {
                        &runtime.remote_frame
                    } else {
                        &runtime.local_frame
                    };
                    if let Ok(mut target) = slot.lock() {
                        *target = Some(converted);
                    }
                    break;
                }
                if matches!(
                    codec,
                    ntgcalls::Codec::H264
                        | ntgcalls::Codec::H265
                        | ntgcalls::Codec::Vp8
                        | ntgcalls::Codec::Vp9
                        | ntgcalls::Codec::Av1
                ) {
                    runtime.feed_call_frame(
                        !is_remote,
                        codec,
                        frame.frame_data.rotation,
                        &frame.data,
                    );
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

    pub fn ensure_listener(&self, state: &Arc<TelegramState>, account: &str, client: &Client) {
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
        // Group-call updates are meaningful even with no joined runtime yet:
        // they arrive for voice chats the account is in but has not joined.
        match update.raw() {
            base::Update::UpdateGroupCall(_)
            | base::Update::UpdateGroupCallParticipants(_)
            | base::Update::UpdateGroupCallConnection(_) => {
                if self.group_runtime(account).is_some() {
                    self.apply_group_update(
                        account,
                        &self.group_runtime(account).expect("checked above"),
                        update.raw(),
                    )
                    .await;
                }
                return;
            }
            _ => {}
        }
        let Some(runtime) = self.runtime(account) else {
            return;
        };
        match update.raw() {
            base::Update::UpdatePhoneCallSignalingData(data) => {
                let Some(peer) = runtime.peer() else { return };
                if peer.id != data.phone_call_id {
                    return;
                }
                let data = data.data.clone();
                if let Err(error) =
                    ntg_run!(runtime, |ntg| ntg.send_signaling_data(peer.user_id, &data)).await
                {
                    eprintln!("[calls] receive signaling: {error}");
                }
            }
            base::Update::UpdatePhoneCall(update) => match &update.phone_call {
                base::PhoneCall::PhoneCallRequested(call) => {
                    let pending =
                        runtime.snapshot().phase == "idle" || runtime.snapshot().phase == "ended";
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
                    runtime.set_peer(Peer {
                        id: call.id,
                        access_hash: call.access_hash,
                        ..peer
                    });
                    if let Err(error) = runtime.exchange_and_confirm(&call.g_b, 0).await {
                        runtime.set_error(error);
                    }
                }
                base::PhoneCall::PhoneCall(call) => {
                    if let Err(error) = runtime
                        .ensure_exchange(&call.g_a_or_b, call.key_fingerprint)
                        .await
                    {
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
pub struct BotDetailsView {
    pub description: Option<String>,
    pub commands: Vec<BotCommandView>,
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
        Ok(self.bot_details(account, user_id).await?.commands)
    }

    pub async fn bot_details(&self, account: &str, user_id: i64) -> Result<BotDetailsView, String> {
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
            return Ok(BotDetailsView {
                description: None,
                commands: Vec::new(),
            });
        };
        let commands = info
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
            .collect();
        let description = info.description.filter(|text| !text.trim().is_empty());
        Ok(BotDetailsView {
            description,
            commands,
        })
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
        if to_lang.len() != 2 || !to_lang.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            return Err("Choose a two-letter target language code.".into());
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
        let request = functions::messages::TranscribeAudio {
            peer,
            msg_id: message_id,
        };
        for attempt in 0..10 {
            let response = client.invoke(&request).await.map_err(|error| {
                format!("Telegram could not transcribe this voice message: {error}")
            })?;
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

    /// Register the incoming-call listener and create the per-account call
    /// runtime up front. Without a runtime, `handle_update` drops incoming
    /// calls, so this must run at sign-in rather than on the first outgoing call.
    pub async fn ensure_call_listener(
        self: &Arc<Self>,
        account: &str,
        app: &native_host::AppHandle,
    ) -> Result<(), String> {
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        self.calls.ensure_listener(self, account, &client);
        self.calls.ensure_runtime(account, &client, app).await?;
        Ok(())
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
        if matches!(
            runtime.snapshot().phase.as_str(),
            "requesting" | "ringing" | "connecting" | "active"
        ) {
            return Err("A call is already in progress.".into());
        }
        let peer = client
            .resolve_peer(user_id)
            .await
            .map_err(|error| format!("Could not resolve this contact: {error}"))?;
        let input_user = match peer {
            base::InputPeer::InputPeerUser(user) => {
                base::InputUser::InputUser(Box::new(types::InputUser {
                    user_id: user.user_id,
                    access_hash: user.access_hash,
                }))
            }
            _ => return Err("Calls require a private Telegram account.".into()),
        };
        let dh = client
            .invoke(&functions::messages::GetDhConfig {
                version: 0,
                random_length: 256,
            })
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
                if let Err(error) = runtime
                    .exchange_and_confirm(&call.g_a_or_b, call.key_fingerprint)
                    .await
                {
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
            .invoke(&functions::messages::GetDhConfig {
                version: 0,
                random_length: 256,
            })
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
        let g_b = ntg_run!(runtime, |ntg| ntg.init_exchange(
            peer.user_id,
            &dh,
            Some(&hash)
        ))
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
                runtime
                    .ensure_exchange(&call.g_a_or_b, call.key_fingerprint)
                    .await?;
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

    pub fn call_frame(&self, account: &str, local: bool) -> Option<(u32, u32, Vec<u8>)> {
        self.calls.latest_frame(account, local)
    }

    pub async fn set_call_screen_share(
        self: &Arc<Self>,
        account: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let runtime = self
            .calls
            .runtime(account)
            .ok_or_else(|| "There is no active call.".to_owned())?;
        let peer = runtime
            .peer()
            .ok_or_else(|| "There is no active call.".to_owned())?;
        if !enabled {
            let video = runtime.snapshot().video;
            return runtime.configure_media(peer.user_id, video).await;
        }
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
        let screen = ntgcalls::VideoDescription {
            media_source: ntgcalls::MediaSource::Desktop,
            width: 1920,
            height: 1080,
            fps: 30,
            input: String::new(),
            keep_open: true,
            format: None,
        };
        let media = ntgcalls::MediaDescription {
            microphone: Some(microphone),
            speaker: Some(speaker),
            camera: None,
            screen: Some(screen),
        };
        ntg_run!(runtime, |ntg| ntg.set_stream_sources(
            peer.user_id,
            ntgcalls::StreamMode::Capture,
            &media
        ))
        .await
        .map(|_| ())
        .map_err(|error| format!("Could not start screen sharing: {error}"))
    }
}

/// One joined group call (voice chat / video chat) per account. A group call
/// is identified by Telegram's `InputGroupCall`; the runtime keeps the chat
/// that owns it so the UI can show a title, and the self participant source
/// so mute/leave address the right stream.
pub struct GroupCallRuntime {
    app: native_host::AppHandle,
    client: Client,
    ntg: Arc<StdMutex<ntgcalls::NTgCalls>>,
    handle: tokio::runtime::Handle,
    chat_id: i64,
    call: StdMutex<Option<base::InputGroupCall>>,
    self_source: StdMutex<Option<i32>>,
    snapshot: StdMutex<CallSnapshot>,
    connected_at: StdMutex<Option<i64>>,
    /// Participant ids with active video, so we can stop streams they leave.
    video_participants: StdMutex<HashSet<i64>>,
    remote_frame: SharedCallFrame,
    local_frame: SharedCallFrame,
    remote_decoder: StdMutex<Option<CallVideoDecoder>>,
    local_decoder: StdMutex<Option<CallVideoDecoder>>,
    remote_decoder_failed: AtomicBool,
    local_decoder_failed: AtomicBool,
}

impl GroupCallRuntime {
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
            eprintln!("[group-call] emit state: {error}");
        }
    }

    fn set_phase(&self, phase: &str, connection: &str) {
        self.update(|snapshot| {
            snapshot.phase = phase.into();
            snapshot.connection = connection.into();
            if phase == "active" && snapshot.started_at.is_none() {
                snapshot.started_at = Some(
                    self.connected_at
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .unwrap_or_else(crate::local_data::now),
                );
            }
        });
    }

    fn set_error(&self, message: String) {
        self.update(|snapshot| {
            snapshot.phase = "error".into();
            snapshot.error = Some(message);
        });
    }

    fn call(&self) -> Option<base::InputGroupCall> {
        self.call
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn feed_call_frame(
        &self,
        local: bool,
        codec: ntgcalls::Codec,
        rotation: ntgcalls::VideoRotation,
        data: &[u8],
    ) {
        use std::io::Write as _;
        let (decoders, failed) = if local {
            (&self.local_decoder, &self.local_decoder_failed)
        } else {
            (&self.remote_decoder, &self.remote_decoder_failed)
        };
        if failed.load(Ordering::Relaxed) {
            return;
        }
        let slot = if local {
            self.local_frame.clone()
        } else {
            self.remote_frame.clone()
        };
        let Ok(mut guard) = decoders.lock() else {
            return;
        };
        let needs_spawn = match guard.as_ref() {
            Some(decoder) => decoder.codec != codec,
            None => true,
        };
        if needs_spawn {
            *guard = spawn_call_decoder(codec, rotation, slot);
            if guard.is_none() {
                failed.store(true, Ordering::Relaxed);
                return;
            }
        }
        let write_ok = {
            let decoder = guard.as_mut().expect("decoder just spawned");
            match decoder.stdin.as_mut() {
                Some(stdin) => stdin.write_all(data).is_ok(),
                None => false,
            }
        };
        if !write_ok {
            *guard = None;
            failed.store(true, Ordering::Relaxed);
        }
    }

    /// Feed the connection params from Telegram into ntgcalls. `params` is the
    /// `DataJSON` payload of `UpdateGroupCallConnection` or the join response.
    async fn connect(&self, params: String) -> Result<(), String> {
        let chat_id = self.chat_id;
        ntg_run!(self, |ntg| ntg.connect(chat_id, &params, false))
            .await
            .map_err(|error| format!("Could not connect the group call: {error}"))?;
        self.set_phase("connecting", "connecting");
        Ok(())
    }

    async fn configure_media(&self, video: bool) -> Result<(), String> {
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
        let chat_id = self.chat_id;
        ntg_run!(self, |ntg| ntg.set_stream_sources(
            chat_id,
            ntgcalls::StreamMode::Capture,
            &media
        ))
        .await
        .map_err(|error| format!("Could not open group call capture devices: {error}"))?;
        ntg_run!(self, |ntg| ntg.set_stream_sources(
            chat_id,
            ntgcalls::StreamMode::Playback,
            &playback
        ))
        .await
        .map_err(|error| format!("Could not open group call playback devices: {error}"))?;
        Ok(())
    }

    /// Apply one participant list: join video streams for participants whose
    /// video turned on, stop streams for participants that left.
    async fn apply_participants(
        &self,
        participants: &[base::GroupCallParticipant],
    ) -> Result<(), String> {
        let mut joined: HashSet<i64> = self
            .video_participants
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        for participant in participants {
            let base::GroupCallParticipant::GroupCallParticipant(participant) = participant;
            let user_id = match &participant.peer {
                base::Peer::PeerUser(user) => user.user_id,
                _ => continue,
            };
            if participant.left {
                if joined.remove(&user_id) {
                    let _ = ntg_run!(self, |ntg| ntg.stop(user_id)).await;
                }
                continue;
            }
            let Some(video) = participant.video.as_ref() else {
                continue;
            };
            let base::GroupCallParticipantVideo::GroupCallParticipantVideo(video) = video;
            if video.paused || joined.contains(&user_id) {
                continue;
            }
            let groups: Vec<ntgcalls::SsrcGroup> = video
                .source_groups
                .iter()
                .map(|group| {
                    let base::GroupCallParticipantVideoSourceGroup::GroupCallParticipantVideoSourceGroup(group) = group;
                    ntgcalls::SsrcGroup {
                        semantics: group.semantics.clone(),
                        ssrcs: group.sources.iter().map(|ssrc| *ssrc as u32).collect(),
                    }
                })
                .collect();
            let chat_id = self.chat_id;
            let endpoint = video.endpoint.clone();
            ntg_run!(self, |ntg| ntg
                .add_incoming_video(chat_id, user_id, &endpoint, &groups))
            .await
            .map_err(|error| format!("Could not attach the participant video: {error}"))?;
            joined.insert(user_id);
        }
        *self
            .video_participants
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = joined;
        Ok(())
    }

    async fn stop_media(&self) {
        let chat_id = self.chat_id;
        let _ = ntg_run!(self, |ntg| ntg.stop(chat_id)).await;
    }
}

/// Resolve a chat's peer for `join_as`. Groups and channels use different
/// peer variants; a private chat cannot host a group call.
async fn group_join_as(client: &Client, chat_id: i64) -> Result<base::InputPeer, String> {
    client
        .resolve_peer(chat_id)
        .await
        .map_err(|error| format!("Could not resolve the chat: {error}"))
}

impl CallManager {
    /// One group call runtime per account. Unlike 1:1 calls, a runtime
    /// outlives a single call so the participant list can persist between
    /// joins in the same voice chat.
    fn group_runtime(&self, account: &str) -> Option<Arc<GroupCallRuntime>> {
        self.group_runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
            .cloned()
    }

    pub fn group_snapshot(&self, account: &str) -> CallSnapshot {
        self.group_runtime(account)
            .map_or_else(|| CallSnapshot::idle(account), |runtime| runtime.snapshot())
    }

    async fn ensure_group_runtime(
        &self,
        account: &str,
        client: &Client,
        app: &native_host::AppHandle,
        chat_id: i64,
    ) -> Result<Arc<GroupCallRuntime>, String> {
        if let Some(runtime) = self.group_runtime(account) {
            return Ok(runtime);
        }
        let runtime = Arc::new(GroupCallRuntime {
            app: app.clone(),
            client: client.clone(),
            ntg: Arc::new(StdMutex::new(ntgcalls::NTgCalls::new())),
            handle: tokio::runtime::Handle::current(),
            chat_id,
            call: StdMutex::new(None),
            self_source: StdMutex::new(None),
            snapshot: StdMutex::new(CallSnapshot::idle(account)),
            connected_at: StdMutex::new(None),
            video_participants: StdMutex::new(HashSet::new()),
            remote_frame: Arc::new(StdMutex::new(None)),
            local_frame: Arc::new(StdMutex::new(None)),
            remote_decoder: StdMutex::new(None),
            local_decoder: StdMutex::new(None),
            remote_decoder_failed: AtomicBool::new(false),
            local_decoder_failed: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&runtime);
        let mut ntg = ntgcalls::NTgCalls::new();
        ntg.on_connection_change(move |_chat_id, info| {
            if let Some(runtime) = weak.upgrade() {
                match info.state {
                    ntgcalls::ConnectionState::Connected => {
                        if let Ok(mut decoder) = runtime.remote_decoder.lock() {
                            *decoder = None;
                        }
                        if let Ok(mut decoder) = runtime.local_decoder.lock() {
                            *decoder = None;
                        }
                        runtime
                            .remote_decoder_failed
                            .store(false, Ordering::Relaxed);
                        runtime.local_decoder_failed.store(false, Ordering::Relaxed);
                        if let Ok(mut frame) = runtime.remote_frame.lock() {
                            *frame = None;
                        }
                        if let Ok(mut frame) = runtime.local_frame.lock() {
                            *frame = None;
                        }
                        *runtime
                            .connected_at
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) =
                            Some(crate::local_data::now());
                        runtime.set_phase("active", "connected");
                    }
                    ntgcalls::ConnectionState::Connecting => {
                        runtime.set_phase("connecting", "connecting")
                    }
                    ntgcalls::ConnectionState::Closed
                    | ntgcalls::ConnectionState::Failed
                    | ntgcalls::ConnectionState::Timeout => {
                        runtime.set_phase("ended", "closed");
                    }
                }
            }
        });
        let weak = Arc::downgrade(&runtime);
        ntg.on_frames(move |_chat_id, mode, device, frames| {
            let is_remote = mode == ntgcalls::StreamMode::Playback;
            if !is_remote && device != ntgcalls::StreamDevice::Camera {
                return;
            }
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            for frame in &frames {
                let codec = frame.frame_data.codec;
                if codec == ntgcalls::Codec::I420 {
                    let Some(converted) = i420_to_rgb(
                        &frame.data,
                        u32::from(frame.frame_data.width),
                        u32::from(frame.frame_data.height),
                        frame.frame_data.rotation,
                    ) else {
                        continue;
                    };
                    let slot = if is_remote {
                        &runtime.remote_frame
                    } else {
                        &runtime.local_frame
                    };
                    if let Ok(mut target) = slot.lock() {
                        *target = Some(converted);
                    }
                    break;
                }
                if matches!(
                    codec,
                    ntgcalls::Codec::H264
                        | ntgcalls::Codec::H265
                        | ntgcalls::Codec::Vp8
                        | ntgcalls::Codec::Vp9
                        | ntgcalls::Codec::Av1
                ) {
                    runtime.feed_call_frame(
                        !is_remote,
                        codec,
                        frame.frame_data.rotation,
                        &frame.data,
                    );
                }
            }
        });
        *runtime
            .ntg
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = ntg;
        self.group_runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(account.into(), runtime.clone());
        Ok(runtime)
    }

    /// Apply one raw update to the account's group call runtime. Used for
    /// both live updates and the updates bundled in the join response.
    async fn apply_group_update(
        &self,
        _account: &str,
        runtime: &Arc<GroupCallRuntime>,
        update: &base::Update,
    ) {
        match update {
            base::Update::UpdateGroupCallConnection(data) => {
                let base::DataJSON::DataJSON(params) = &data.params;
                if let Err(error) = runtime.connect(params.data.clone()).await {
                    runtime.set_error(error);
                }
            }
            base::Update::UpdateGroupCallParticipants(data) => {
                *runtime
                    .call
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(data.call.clone());
                if let Err(error) = runtime.apply_participants(&data.participants).await {
                    runtime.set_error(error);
                }
                // Remember our own source so LeaveGroupCall can address it.
                for participant in &data.participants {
                    let base::GroupCallParticipant::GroupCallParticipant(participant) = participant;
                    if participant.is_self {
                        *runtime
                            .self_source
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) = Some(participant.source);
                    }
                }
            }
            base::Update::UpdateGroupCall(data) => {
                let base::GroupCall::GroupCallDiscarded(discarded) = &data.call else {
                    return;
                };
                runtime.stop_media().await;
                runtime.update(|snapshot| {
                    snapshot.phase = "ended".into();
                    snapshot.connection = "closed".into();
                    snapshot.started_at =
                        Some(crate::local_data::now() - i64::from(discarded.duration));
                });
            }
            _ => {}
        }
    }
}

impl TelegramState {
    pub async fn group_call_state(&self, account: &str) -> CallSnapshot {
        self.calls.group_snapshot(account)
    }

    /// Join a group call in `chat_id` (a group/supergroup voice or video
    /// chat). The chat must expose a running call through `chatFull.call`;
    /// joining starts a new call only when the chat has none.
    pub async fn join_group_call(
        self: &Arc<Self>,
        account: &str,
        chat_id: i64,
        video: bool,
        muted: bool,
        app: &native_host::AppHandle,
    ) -> Result<CallSnapshot, String> {
        let client = self
            .authorized_client(account)
            .await
            .map_err(|error| error.message)?;
        self.calls.ensure_listener(self, account, &client);
        let runtime = self
            .calls
            .ensure_group_runtime(account, &client, app, chat_id)
            .await?;
        if matches!(runtime.snapshot().phase.as_str(), "connecting" | "active") {
            return Err("A group call is already joined.".into());
        }
        // The call must exist already; a chat without a running call cannot
        // be joined (creating one needs phone.createGroupCall, a separate flow).
        let join_as = group_join_as(&client, chat_id).await?;
        let full = match &join_as {
            base::InputPeer::InputPeerChannel(channel) => {
                let response = client
                    .invoke(&functions::channels::GetFullChannel {
                        channel: base::InputChannel::InputChannel(Box::new(types::InputChannel {
                            channel_id: channel.channel_id,
                            access_hash: channel.access_hash,
                        })),
                    })
                    .await
                    .map_err(|error| format!("Could not load this chat's call: {error}"))?;
                let base::messages::ChatFull::ChatFull(full) = response;
                full.full_chat
            }
            base::InputPeer::InputPeerChat(chat) => {
                let response = client
                    .invoke(&functions::messages::GetFullChat {
                        chat_id: chat.chat_id,
                    })
                    .await
                    .map_err(|error| format!("Could not load this chat's call: {error}"))?;
                let base::messages::ChatFull::ChatFull(full) = response;
                full.full_chat
            }
            _ => return Err("Group calls need a group or channel chat.".to_owned()),
        };
        let call = match &full {
            base::ChatFull::ChannelFull(full) => full.call.clone(),
            base::ChatFull::ChatFull(full) => full.call.clone(),
            _ => None,
        }
        .ok_or_else(|| "This chat has no running voice chat to join.".to_owned())?;
        // ntgcalls builds the join payload (SSRCs, media description) that
        // Telegram expects in `params`.
        let params_json = ntg_run!(runtime, |ntg| ntg.create_call(chat_id))
            .await
            .map_err(|error| format!("Could not start the group call media: {error}"))?;
        runtime.configure_media(video).await?;
        runtime.update(|snapshot| {
            snapshot.direction = "group".into();
            snapshot.video = video;
            snapshot.muted = muted;
        });
        let request = functions::phone::JoinGroupCall {
            muted,
            video_stopped: !video,
            call,
            join_as,
            invite_hash: None,
            public_key: None,
            block: None,
            params: base::DataJSON::DataJSON(Box::new(types::DataJSON { data: params_json })),
        };
        let response = client
            .invoke(&request)
            .await
            .map_err(|error| format!("Telegram could not join the voice chat: {error}"))?;
        // The join response carries our self source and the initial
        // participant list; connection params arrive through
        // UpdateGroupCallConnection, which apply_group_update routes to
        // `connect`.
        if let base::Updates::Updates(updates) = &response {
            for update in &updates.updates {
                self.calls
                    .apply_group_update(account, &runtime, update)
                    .await;
            }
        }
        Ok(runtime.snapshot())
    }

    pub async fn leave_group_call(&self, account: &str) -> Result<CallSnapshot, String> {
        let runtime = self
            .calls
            .group_runtime(account)
            .ok_or_else(|| "There is no joined voice chat.".to_owned())?;
        if let Some(call) = runtime.call() {
            let source = runtime
                .self_source
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .unwrap_or(0);
            let request = functions::phone::LeaveGroupCall { call, source };
            let _ = runtime.client.invoke(&request).await;
        }
        runtime.stop_media().await;
        runtime.set_phase("ended", "closed");
        Ok(runtime.snapshot())
    }

    pub async fn set_group_call_muted(
        &self,
        account: &str,
        muted: bool,
    ) -> Result<CallSnapshot, String> {
        let runtime = self
            .calls
            .group_runtime(account)
            .ok_or_else(|| "There is no joined voice chat.".to_owned())?;
        let chat_id = runtime.chat_id;
        if muted {
            ntg_run!(runtime, |ntg| ntg.mute(chat_id))
                .await
                .map_err(|error| format!("Could not mute the microphone: {error}"))?;
        } else {
            ntg_run!(runtime, |ntg| ntg.unmute(chat_id))
                .await
                .map_err(|error| format!("Could not unmute the microphone: {error}"))?;
        }
        runtime.update(|snapshot| snapshot.muted = muted);
        Ok(runtime.snapshot())
    }

    pub fn group_call_frame(&self, account: &str, local: bool) -> Option<(u32, u32, Vec<u8>)> {
        let runtime = self.calls.group_runtime(account)?;
        let slot = if local {
            &runtime.local_frame
        } else {
            &runtime.remote_frame
        };
        let frame = slot.lock().ok()?.clone();
        frame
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
