//! Media playback: FFmpeg-backed decoding with rodio audio output, shared
//! playback/engine state, and voice recording (cpal input to WAV).
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn fmt_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (hours, minutes, secs) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

pub(crate) struct AudioSession {
    pub(crate) message_id: i32,
    pub(crate) wav_path: std::path::PathBuf,
    pub(crate) source_path: std::path::PathBuf,
    pub(crate) duration: f64,
    pub(crate) base_pos: f64,
    pub(crate) since: Option<std::time::Instant>,
    pub(crate) playing: bool,
    pub(crate) muted: bool,
}

impl AudioSession {
    pub(crate) fn position(&self) -> f64 {
        let pos = self.base_pos
            + self
                .since
                .map(|started| started.elapsed().as_secs_f64())
                .unwrap_or(0.0);
        pos.min(self.duration.max(0.0))
    }

    pub(crate) fn volume(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            1.0
        }
    }
}

pub(crate) struct VideoSession {
    pub(crate) source_path: std::path::PathBuf,
    pub(crate) wav_path: Option<std::path::PathBuf>,
    pub(crate) child: Option<std::process::Child>,
    pub(crate) rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: f64,
    pub(crate) duration: f64,
    pub(crate) frames_shown: u64,
    pub(crate) playing: bool,
    pub(crate) muted: bool,
    pub(crate) ended: bool,
}

#[derive(Default)]
pub(crate) enum PlaybackState {
    #[default]
    Idle,
    Audio(Box<AudioSession>),
    Video(Box<VideoSession>),
}

pub(crate) type SharedPlayback = Arc<Mutex<PlaybackState>>;

#[derive(Default)]
pub(crate) struct AudioEngine {
    stream: Option<rodio::OutputStream>,
    pub(crate) handle: Option<rodio::OutputStreamHandle>,
    sink: Option<rodio::Sink>,
}

pub(crate) type SharedEngine = Arc<Mutex<AudioEngine>>;

// SAFETY: AudioEngine is only ever accessed behind a Mutex, so the rodio
// output stream is never touched concurrently. OutputStream is !Send only
// because of a raw pointer; cpal's underlying stream is thread-safe.
unsafe impl Send for AudioEngine {}

impl AudioEngine {
    pub(crate) fn play_at(
        &mut self,
        path: &std::path::Path,
        offset: f64,
        volume: f32,
        paused: bool,
    ) -> Result<(), String> {
        if self.handle.is_none() {
            let (stream, handle) = rodio::OutputStream::try_default()
                .map_err(|error| format!("No audio output device is available: {error}"))?;
            self.stream = Some(stream);
            self.handle = Some(handle);
        }
        let handle = self
            .handle
            .as_ref()
            .expect("output handle was just created");
        let sink = rodio::Sink::try_new(handle).map_err(|error| error.to_string())?;
        let file = std::fs::File::open(path)
            .map_err(|error| format!("Could not open the audio file: {error}"))?;
        let decoder = rodio::Decoder::new(file)
            .map_err(|error| format!("Could not decode the audio: {error}"))?;
        use rodio::Source as _;
        let source = decoder.skip_duration(std::time::Duration::from_secs_f64(offset.max(0.0)));
        sink.append(source);
        sink.set_volume(volume);
        if paused {
            sink.pause();
        }
        self.sink = Some(sink);
        Ok(())
    }

    pub(crate) fn pause(&mut self) {
        if let Some(sink) = &self.sink {
            sink.pause();
        }
    }

    pub(crate) fn resume(&mut self) {
        if let Some(sink) = &self.sink {
            sink.play();
        }
    }

    pub(crate) fn stop(&mut self) {
        if let Some(sink) = self.sink.take() {
            sink.stop();
        }
    }

    pub(crate) fn set_volume(&mut self, volume: f32) {
        if let Some(sink) = &self.sink {
            sink.set_volume(volume);
        }
    }
}

pub(crate) fn remove_quiet(path: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("[playback] removing temporary file: {error}");
        }
    }
}

pub(crate) fn stop_playback(playback: &SharedPlayback, engine: &SharedEngine) {
    let state = std::mem::take(&mut *playback.lock().unwrap_or_else(|error| error.into_inner()));
    match state {
        PlaybackState::Idle => {}
        PlaybackState::Audio(session) => {
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.stop();
            }
            remove_quiet(&session.wav_path);
            remove_quiet(&session.source_path);
        }
        PlaybackState::Video(mut session) => {
            if let Some(mut child) = session.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            drop(session.rx.take());
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.stop();
            }
            if let Some(wav) = &session.wav_path {
                remove_quiet(wav);
            }
            remove_quiet(&session.source_path);
        }
    }
}

pub(crate) fn stop_video_playback(playback: &SharedPlayback, engine: &SharedEngine) {
    let state = std::mem::take(&mut *playback.lock().unwrap_or_else(|error| error.into_inner()));
    match state {
        PlaybackState::Video(mut session) => {
            if let Some(mut child) = session.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            drop(session.rx.take());
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.stop();
            }
            if let Some(wav) = &session.wav_path {
                remove_quiet(wav);
            }
            remove_quiet(&session.source_path);
        }
        other => {
            *playback.lock().unwrap_or_else(|error| error.into_inner()) = other;
        }
    }
}

// --- Voice recording (cpal input -> WAV -> Ogg/Opus for sending). ---

pub(crate) struct Recording {
    pub(crate) stop: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) handle: Option<std::thread::JoinHandle<Result<std::path::PathBuf, String>>>,
    pub(crate) started: std::time::Instant,
    pub(crate) path: std::path::PathBuf,
    /// Round video records the camera too and uploads as a video note.
    pub(crate) round: bool,
}

pub(crate) type SharedRecorder = Arc<Mutex<Option<Recording>>>;

/// Round-video capture device names, resolved once per recording. `None`
/// entries mean FFmpeg found no such device and the recording falls back to
/// the remaining inputs.
#[derive(Clone)]
pub(crate) struct CaptureDevices {
    pub(crate) camera: Option<String>,
    pub(crate) microphone: Option<String>,
}

pub(crate) fn list_capture_devices() -> CaptureDevices {
    let output = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-list_devices",
            "true",
            "-f",
            "dshow",
            "-i",
            "dummy",
        ])
        .output();
    let text = match output {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stderr).to_string();
            text.push_str(&String::from_utf8_lossy(&output.stdout));
            text
        }
        Err(_) => String::new(),
    };
    let mut camera = None;
    let mut microphone = None;
    let mut section = "";
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.contains("DirectShow video devices") || trimmed.contains("\"video\"") {
            section = "video";
            continue;
        }
        if trimmed.contains("DirectShow audio devices") || trimmed.contains("\"audio\"") {
            section = "audio";
            continue;
        }
        if let Some(name) = trimmed
            .strip_prefix("\"")
            .and_then(|rest| rest.split('"').next())
        {
            if name.is_empty() || name.starts_with("@device") {
                continue;
            }
            match section {
                "video" if camera.is_none() => camera = Some(name.to_owned()),
                "audio" if microphone.is_none() => microphone = Some(name.to_owned()),
                _ => {}
            }
        }
    }
    CaptureDevices { camera, microphone }
}

/// Record a square 240x240 round video note with the camera and microphone
/// through FFmpeg's DirectShow input. The stop flag ends the capture; FFmpeg
/// then finalizes the MP4.
pub(crate) fn start_round_recording(dir: &std::path::Path) -> Result<Recording, String> {
    let devices = list_capture_devices();
    if devices.camera.is_none() && devices.microphone.is_none() {
        return Err("No camera or microphone was found.".to_owned());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let path = dir.join(format!("round-{nanos}.mp4"));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_thread = stop.clone();
    let path_thread = path.clone();
    let handle = std::thread::spawn(move || {
        let run = |stop: &std::sync::atomic::AtomicBool| -> Result<std::path::PathBuf, String> {
            let mut command = std::process::Command::new("ffmpeg");
            command.args(["-y", "-hide_banner", "-loglevel", "error"]);
            if let Some(camera) = &devices.camera {
                command
                    .args([
                        "-f",
                        "dshow",
                        "-video_size",
                        "240x240",
                        "-framerate",
                        "30",
                        "-i",
                    ])
                    .arg(format!("video={camera}"));
            }
            if let Some(microphone) = &devices.microphone {
                command
                    .args(["-f", "dshow", "-i"])
                    .arg(format!("audio={microphone}"));
            }
            command.args([
                "-t",
                "60",
                "-vf",
                "scale=240:240",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "28",
                "-profile:v",
                "baseline",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "32k",
                "-ar",
                "44100",
                "-ac",
                "1",
                "-movflags",
                "+faststart",
            ]);
            let mut child = command
                .arg(&path_thread)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| ffmpeg_missing(&error))?;
            // Poll the stop flag; 'q' makes FFmpeg finalize the file cleanly.
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Some(status) = child
                    .try_wait()
                    .map_err(|error| format!("The round video recorder stopped: {error}"))?
                {
                    if status.success() {
                        return Ok(path_thread);
                    }
                    return Err("FFmpeg could not record the round video.".to_owned());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if let Some(stdin) = child.stdin.as_mut() {
                use std::io::Write as _;
                let _ = stdin.write_all(b"q");
                let _ = stdin.flush();
            }
            let status = child
                .wait()
                .map_err(|error| format!("The round video recorder stopped: {error}"))?;
            if status.success() {
                Ok(path_thread)
            } else {
                Err("FFmpeg could not finish the round video.".to_owned())
            }
        };
        run(&stop_thread)
    });
    Ok(Recording {
        stop,
        handle: Some(handle),
        started: std::time::Instant::now(),
        path,
        round: true,
    })
}

pub(crate) fn write_wav(
    path: &std::path::Path,
    samples: &[f32],
    rate: u32,
    channels: u16,
) -> Result<(), String> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(path)
        .map_err(|error| format!("Could not create the recording file: {error}"))?;
    let data_bytes = (samples.len() * 2) as u32;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&rate.to_le_bytes());
    header.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    header.extend_from_slice(&(channels * 2).to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    file.write_all(&header)
        .map_err(|error| format!("Could not write the recording: {error}"))?;
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        pcm.extend_from_slice(&value.to_le_bytes());
    }
    file.write_all(&pcm)
        .map_err(|error| format!("Could not write the recording: {error}"))?;
    Ok(())
}

fn build_record_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    buffer: Arc<Mutex<Vec<f32>>>,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    use cpal::traits::{DeviceTrait, StreamTrait};
    let stream = device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                if let Ok(mut target) = buffer.lock() {
                    target.extend(
                        data.iter()
                            .map(|sample| <f32 as cpal::FromSample<T>>::from_sample_(*sample)),
                    );
                }
            },
            move |error| eprintln!("[record] {error}"),
            None,
        )
        .map_err(|error| format!("Could not open the microphone stream: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("Could not start recording: {error}"))?;
    Ok(stream)
}

pub(crate) fn start_recording(dir: &std::path::Path) -> Result<Recording, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let path = dir.join(format!("voice-{nanos}.wav"));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_thread = stop.clone();
    let path_thread = path.clone();
    let buffer: Arc<Mutex<Vec<f32>>> = Arc::default();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let handle = std::thread::spawn(move || {
        use cpal::traits::{DeviceTrait, HostTrait};
        let run = |ready_tx: std::sync::mpsc::Sender<Result<(), String>>| {
            let host = cpal::default_host();
            let device = host
                .default_input_device()
                .ok_or_else(|| "No microphone was found.".to_owned())?;
            let config = device
                .default_input_config()
                .map_err(|error| format!("Could not open the microphone: {error}"))?;
            let rate = config.sample_rate().0;
            let channels = config.channels();
            let format = config.sample_format();
            let stream_config: cpal::StreamConfig = config.into();
            let stream = match format {
                cpal::SampleFormat::F32 => {
                    build_record_stream::<f32>(&device, &stream_config, buffer.clone())?
                }
                cpal::SampleFormat::I16 => {
                    build_record_stream::<i16>(&device, &stream_config, buffer.clone())?
                }
                cpal::SampleFormat::U16 => {
                    build_record_stream::<u16>(&device, &stream_config, buffer.clone())?
                }
                other => {
                    return Err(format!("Unsupported microphone format: {other:?}"));
                }
            };
            let _ = ready_tx.send(Ok(()));
            while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            drop(stream);
            let data = buffer.lock().map(|data| data.clone()).unwrap_or_default();
            write_wav(&path_thread, &data, rate, channels)?;
            Ok(path_thread)
        };
        match run(ready_tx) {
            Ok(path) => Ok(path),
            Err(error) => Err(error),
        }
    });
    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let _ = handle.join();
            return Err(error);
        }
        Err(_) => {
            let _ = handle.join();
            return Err("The microphone thread stopped unexpectedly.".to_owned());
        }
    }
    Ok(Recording {
        stop,
        handle: Some(handle),
        started: std::time::Instant::now(),
        path,
        round: false,
    })
}

pub(crate) fn transcode_to_ogg(
    input: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), String> {
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(input)
        .args(["-vn", "-c:a", "libopus", "-b:a", "32k"])
        .arg(output)
        .status()
        .map_err(|error| ffmpeg_missing(&error))?;
    if !status.success() {
        return Err("FFmpeg could not encode the voice message.".to_owned());
    }
    Ok(())
}

pub(crate) fn first_frame_png(path: &std::path::Path) -> Option<Vec<u8>> {
    let output = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-ss", "1", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .output()
        .ok()?;
    if output.status.success() && !output.stdout.is_empty() {
        Some(output.stdout)
    } else {
        None
    }
}

pub(crate) fn probe_duration(path: &std::path::Path) -> f64 {
    probe_media(path).map(|info| info.duration).unwrap_or(0.0)
}

pub(crate) fn transcode_to_wav(
    input: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), String> {
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(input)
        .args(["-vn", "-c:a", "pcm_s16le", "-ar", "44100", "-ac", "2"])
        .arg(output)
        .status()
        .map_err(|error| ffmpeg_missing(&error))?;
    if !status.success() {
        return Err("FFmpeg could not decode the audio track.".to_owned());
    }
    Ok(())
}

pub(crate) fn ffmpeg_missing(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        "FFmpeg was not found. Install FFmpeg and add it to PATH.".to_owned()
    } else {
        format!("Could not start FFmpeg: {error}")
    }
}

pub(crate) struct ProbeInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: f64,
    pub(crate) duration: f64,
    pub(crate) has_audio: bool,
}
pub(crate) fn probe_media(path: &std::path::Path) -> Result<ProbeInfo, String> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,width,height,r_frame_rate",
            "-show_entries",
            "format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|error| ffmpeg_missing(&error))?;
    if !output.status.success() {
        return Err("ffprobe could not read this media file.".to_owned());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "ffprobe returned invalid data.")?;
    let mut info = ProbeInfo {
        width: 0,
        height: 0,
        fps: 0.0,
        duration: value["format"]["duration"]
            .as_str()
            .and_then(|text| text.parse::<f64>().ok())
            .unwrap_or(0.0),
        has_audio: false,
    };
    if let Some(streams) = value["streams"].as_array() {
        for stream in streams {
            match stream["codec_type"].as_str() {
                Some("audio") => info.has_audio = true,
                Some("video") if info.width == 0 => {
                    info.width = stream["width"].as_u64().unwrap_or(0) as u32;
                    info.height = stream["height"].as_u64().unwrap_or(0) as u32;
                    if let Some(rate) = stream["r_frame_rate"].as_str() {
                        let mut parts = rate.split('/');
                        let num: f64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
                        let den: f64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1.0);
                        if den > 0.0 {
                            info.fps = num / den;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(info)
}
