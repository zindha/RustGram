use super::*;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
#[cfg(test)]
mod tests;
const SAFE_FORMATS:&str="mov,matroska,webm,avi,mpegts,mpeg,ogg,mp3,wav,flac,aac,flv,gif,image2,image2pipe,jpeg_pipe,png_pipe,webp_pipe,bmp_pipe,tiff_pipe,avif,heif";

pub(super) enum Input {
    Path(PathBuf),
    Bytes(Zeroizing<Vec<u8>>),
}
struct BytesInput {
    bytes: Arc<Zeroizing<Vec<u8>>>,
    position: usize,
}
enum SeekInput {
    Native(PathBuf, bool),
    Memory(Arc<Zeroizing<Vec<u8>>>),
}
impl Read for BytesInput {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = out.len().min(self.bytes.len() - self.position);
        out[..n].copy_from_slice(&self.bytes[self.position..self.position + n]);
        self.position += n;
        Ok(n)
    }
}
#[cfg(windows)]
struct KillOnClose(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl KillOnClose {
    fn attach(child: &std::process::Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&info) as u32,
            );
            let assigned =
                AssignProcessToJobObject(job, child.as_raw_handle() as *mut std::ffi::c_void);
            if configured == 0 || assigned == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self(job))
        }
    }
}

#[cfg(windows)]
impl Drop for KillOnClose {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn run<T: Send + 'static>(
    tool: &str,
    args: Vec<String>,
    input: Option<Box<dyn Read + Send>>,
    consume: impl FnOnce(std::process::ChildStdout) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let mut command = Command::new(tool);
    command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ] {
        command.env_remove(key);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child=command.spawn().map_err(|_|format!("Cannot start {tool}. Install FFmpeg (including ffprobe) and add its bin directory to PATH, then restart RustGram."))?;
    #[cfg(windows)]
    let _job = KillOnClose::attach(&child);
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("Missing process output")?;
    let mut stderr = child.stderr.take().ok_or("Missing process error output")?;
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        if let (Some(mut input), Some(mut stdin)) = (input, stdin) {
            std::io::copy(&mut input, &mut stdin)?;
        }
        Ok(())
    });
    let output = std::thread::spawn(move || consume(stdout));
    let error = std::thread::spawn(move || {
        let mut buf = [0; 4096];
        loop {
            match stderr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => buf.zeroize(),
            }
        }
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() < Duration::from_secs(180) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err("Media processing timed out after 180 seconds".to_owned());
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err("Unable to monitor the media process".to_string());
            }
        }
    };
    let written = writer
        .join()
        .map_err(|_| "Media process input worker failed")?;
    let result = output
        .join()
        .map_err(|_| "Media process output worker failed")?;
    let _ = error.join();
    let status = status?;
    if !status.success() {
        return Err(format!("{tool} could not decode or convert this media. Verify its format and install an FFmpeg build with H.264/AAC/Opus support."));
    }
    written.map_err(|_| "Media input stream could not be read".to_string())?;
    result
}
#[derive(Default)]
struct Metadata {
    duration: f64,
    width: i32,
    height: i32,
    video: String,
    audio: String,
}
fn probe(input: super::range::Source, source: Option<PathBuf>) -> Result<Metadata, String> {
    let entries = "format=duration:stream=codec_type,codec_name,width,height,duration";
    let mut args: Vec<String> = [
        "-v",
        "error",
        "-protocol_whitelist",
        "pipe",
        "-show_entries",
        entries,
        "-of",
        "compact=p=1:nk=0",
        "pipe:0",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let _server;
    let input_url = if let Some(path) = source {
        args[3] = "file,pipe".into();
        _server = None;
        path.to_str()
            .ok_or("Native media filename is not Unicode")?
            .to_owned()
    } else {
        let server = super::range::RangeServer::start(input)?;
        let url = server.url.clone();
        _server = Some(server);
        args[3] = "http,tcp".into();
        url
    };
    *args.last_mut().expect("probe input") = input_url;
    let input_index = args.len() - 1;
    args.splice(
        input_index..input_index,
        ["-format_whitelist".into(), SAFE_FORMATS.into()],
    );
    run("ffprobe", args, None, |out| {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(out);
        let mut line = String::new();
        let mut m = Metadata::default();
        loop {
            line.clear();
            let n = reader
                .by_ref()
                .take(8193)
                .read_line(&mut line)
                .map_err(|_| "Media processing I/O failed".to_string())?;
            if n == 0 {
                break;
            }
            if n > 8192 {
                return Err("Media probe record too large".into());
            }
            let mut kind = "";
            let mut codec = "";
            let mut width = 0;
            let mut height = 0;
            let mut pts = 0.;
            let mut duration = 0.;
            for field in line.trim().split('|') {
                if let Some((key, value)) = field.split_once('=') {
                    match key {
                        "codec_type" => kind = value,
                        "codec_name" => codec = value,
                        "width" => width = value.parse::<i32>().unwrap_or(0),
                        "height" => height = value.parse::<i32>().unwrap_or(0),
                        "duration" | "duration_time" => {
                            duration = value.parse::<f64>().unwrap_or(0.)
                        }
                        "pts_time" => pts = value.parse::<f64>().unwrap_or(0.),
                        _ => (),
                    }
                }
            }
            let end = pts + duration;
            if end.is_finite() && end >= 0. {
                m.duration = m.duration.max(end)
            }
            if kind == "video" && m.video.is_empty() {
                m.video = codec.into();
                m.width = width;
                m.height = height;
            }
            if kind == "audio" && m.audio.is_empty() {
                m.audio = codec.into();
            }
        }
        Ok(m)
    })
}
fn args(kind: &str, q: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "-v",
        "error",
        "-nostdin",
        "-protocol_whitelist",
        "pipe",
        "-i",
        "pipe:0",
        "-map_metadata",
        "-1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match kind {
        "photo" => {
            let (edge, jpeg) = match q {
                "high" => (2560, 2),
                "balanced" => (1600, 4),
                _ => (960, 7),
            };
            args.extend(["-map".into(),"0:v:0".into(),"-frames:v".into(),"1".into(),"-vf".into(),format!("scale=w='min({edge},iw)':h='min({edge},ih)':force_original_aspect_ratio=decrease"),"-c:v".into(),"mjpeg".into(),"-q:v".into(),jpeg.to_string(),"-f".into(),"image2pipe".into()]);
        }
        "voice" => args.extend(
            [
                "-map", "0:a:0", "-vn", "-c:a", "libopus", "-b:a", "48k", "-ac", "1", "-ar",
                "48000", "-f", "ogg",
            ]
            .iter()
            .map(|s| s.to_string()),
        ),
        _ => {
            let (edge, crf) = match q {
                "original" | "high" => (1920, 20),
                "balanced" => (1280, 24),
                _ => (640, 29),
            };
            let filter = if kind == "round" {
                "crop='min(iw,ih)':'min(iw,ih)',scale=384:384,setsar=1".to_string()
            } else {
                format!("scale=w='min({edge},iw)':h='min({edge},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1")
            };
            args.extend([
                "-map".into(),
                "0:v:0".into(),
                "-map".into(),
                "0:a:0?".into(),
                "-vf".into(),
                filter,
                "-c:v".into(),
                "libx264".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                crf.to_string(),
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                "128k".into(),
                "-movflags".into(),
                "frag_keyframe+empty_moov+default_base_moof".into(),
                "-f".into(),
                "mp4".into(),
            ]);
        }
    }
    args.splice(5..5, ["-format_whitelist".into(), SAFE_FORMATS.into()]);
    args.push("pipe:1".into());
    args
}
fn mime_for(name: &str) -> &'static str {
    match Path::new(name)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}
impl TelegramState {
    pub(super) async fn media_stage(
        &self,
        account: String,
        input: Input,
        kind: String,
        q: String,
        description: Option<(String, String)>,
    ) -> Result<MediaAsset, String> {
        let _gate = self.local_data_gate.lock().await;
        self.require_cached_account(&account).await?;
        valid_quality(&q)?;
        let (name, mime, size, reader, input_source): (
            String,
            String,
            u64,
            Box<dyn Read + Send>,
            SeekInput,
        ) = match input {
            Input::Path(path) => {
                if !path.is_absolute() {
                    return Err("Select an absolute native media path".into());
                }
                #[cfg(windows)]
                if matches!(path.components().next(),Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(),std::path::Prefix::DeviceNS(_)))
                {
                    return Err("Media path must be a regular file".into());
                }
                if !std::fs::metadata(&path)
                    .map_err(|_| "Cannot inspect selected media file")?
                    .is_file()
                {
                    return Err("Media path must be a regular file".into());
                }
                let file = File::open(&path).map_err(|_| "Cannot open selected media file")?;
                let meta = file
                    .metadata()
                    .map_err(|_| "Cannot inspect selected media file")?;
                if !meta.is_file() {
                    return Err("Media path must be a regular file".into());
                }
                let name = path
                    .file_name()
                    .and_then(|v| v.to_str())
                    .ok_or("Invalid media filename")?
                    .to_string();
                let mime = mime_for(&name).to_string();
                (
                    name,
                    mime,
                    meta.len(),
                    Box::new(file),
                    SeekInput::Native(path, matches!(kind.as_str(), "video" | "round")),
                )
            }
            Input::Bytes(bytes) => {
                let (name, mime) = description.ok_or("Missing media description")?;
                let size = bytes.len() as u64;
                let bytes = Arc::new(bytes);
                (
                    name,
                    mime,
                    size,
                    Box::new(BytesInput {
                        bytes: bytes.clone(),
                        position: 0,
                    }),
                    SeekInput::Memory(bytes),
                )
            }
        };
        validate(&name, &mime, &kind, size)?;
        let id = random_id()?;
        let path = self.media_path(&id)?;
        let dest = path.clone();
        let owner = account.clone();
        let key = id.clone();
        let k = kind.clone();
        let conversion = matches!(kind.as_str(), "voice" | "round")
            || (matches!(kind.as_str(), "photo" | "video") && q != "original");
        let work = tokio::task::spawn_blocking(move || -> Result<(u64, Metadata), String> {
            let size = if conversion {
                let output_path = dest.clone();
                let output_owner = owner.clone();
                let output_key = key.clone();
                let mut command_args = args(&k, &q);
                let _server;
                let process_input: Option<Box<dyn Read + Send>> = match &input_source {
                    SeekInput::Native(path, true) => {
                        _server = None;
                        command_args[4] = "file,pipe".into();
                        let index = command_args
                            .iter()
                            .position(|v| v == "-i")
                            .expect("media input option")
                            + 1;
                        command_args[index] = path
                            .to_str()
                            .ok_or("Native media filename is not Unicode")?
                            .to_owned();
                        None
                    }
                    SeekInput::Native(_, false) => Some(reader),
                    SeekInput::Memory(bytes) => {
                        let server = super::range::RangeServer::start(
                            super::range::Source::Memory(bytes.clone()),
                        )?;
                        let url = server.url.clone();
                        _server = Some(server);
                        command_args[4] = "http,tcp".into();
                        let index = command_args
                            .iter()
                            .position(|v| v == "-i")
                            .expect("media input option")
                            + 1;
                        command_args[index] = url;
                        None
                    }
                };
                run("ffmpeg", command_args, process_input, move |mut out| {
                    encrypt_reader(&output_path, &output_owner, &output_key, &mut out)
                })?
            } else {
                let mut reader = reader;
                encrypt_reader(&dest, &owner, &key, &mut reader)?
            };
            let metadata = if matches!(
                k.as_str(),
                "photo" | "video" | "voice" | "round" | "audio" | "animation"
            ) {
                let native = if conversion {
                    None
                } else {
                    match input_source {
                        SeekInput::Native(path, true) => Some(path),
                        SeekInput::Native(_, false) | SeekInput::Memory(_) => None,
                    }
                };
                probe(
                    super::range::Source::Encrypted {
                        path: dest.clone(),
                        account: owner.clone(),
                        id: key.clone(),
                        size,
                    },
                    native,
                )?
            } else {
                Metadata::default()
            };
            if matches!(k.as_str(), "photo" | "video" | "round" | "animation")
                && (metadata.width <= 0 || metadata.height <= 0)
            {
                return Err("Media has no valid visual stream".into());
            }
            if matches!(k.as_str(), "audio" | "voice") && metadata.audio.is_empty() {
                return Err("Media has no valid audio stream".into());
            }
            if k == "voice" && metadata.audio != "opus" {
                return Err("Voice conversion must produce Opus audio".into());
            }
            if conversion && k == "photo" && metadata.video != "mjpeg" {
                return Err("Photo conversion must produce JPEG".into());
            }
            if conversion
                && matches!(k.as_str(), "video" | "round")
                && (metadata.video != "h264"
                    || (!metadata.audio.is_empty() && metadata.audio != "aac"))
            {
                return Err("Video conversion must produce H.264/AAC".into());
            }
            if k == "round" && (metadata.width != metadata.height || metadata.duration > 60.5) {
                return Err("Round video must be square and at most 60 seconds".into());
            }
            Ok((size, metadata))
        })
        .await
        .map_err(|_| "Media processing worker failed".to_string());
        let (size, meta) = match work.and_then(|r| r) {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        };
        let (name, mime) = if conversion {
            let (ext, mime) = match kind.as_str() {
                "photo" => ("jpg", "image/jpeg"),
                "voice" => ("ogg", "audio/ogg"),
                _ => ("mp4", "video/mp4"),
            };
            let stem = Path::new(&name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("media");
            (format!("{stem}.{ext}"), mime.to_string())
        } else {
            (name, mime)
        };
        self.media_save(MediaAsset {
            id,
            account_id: account,
            name,
            mime_type: mime,
            kind,
            size: size as i64,
            duration: meta.duration,
            width: meta.width,
            height: meta.height,
            protected: false,
        })
        .await
    }
}

#[cfg(windows)]
pub(super) fn network_unmetered() -> Option<bool> {
    #[repr(C)]
    struct Guid {
        a: u32,
        b: u16,
        c: u16,
        d: [u8; 8],
    }
    #[repr(C)]
    struct Interface {
        vtable: *const Vtable,
    }
    #[repr(C)]
    struct Vtable {
        query: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut Interface) -> u32,
        get_cost:
            unsafe extern "system" fn(*mut Interface, *mut u32, *const std::ffi::c_void) -> i32,
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *const std::ffi::c_void, mode: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            class: *const Guid,
            outer: *mut std::ffi::c_void,
            context: u32,
            iid: *const Guid,
            result: *mut *mut std::ffi::c_void,
        ) -> i32;
    }
    let class = Guid {
        a: 0xdcb00c01,
        b: 0x570f,
        c: 0x4a9b,
        d: [0x8d, 0x69, 0x19, 0x9f, 0xdb, 0xa5, 0x72, 0x3b],
    };
    let iid = Guid {
        a: 0xdcb00008,
        b: 0x570f,
        c: 0x4a9b,
        d: [0x8d, 0x69, 0x19, 0x9f, 0xdb, 0xa5, 0x72, 0x3b],
    };
    unsafe {
        let init = CoInitializeEx(std::ptr::null(), 0);
        if init < 0 && init != 0x80010106u32 as i32 {
            return None;
        }
        let mut raw = std::ptr::null_mut();
        let hr = CoCreateInstance(&class, std::ptr::null_mut(), 1, &iid, &mut raw);
        let result = if hr >= 0 && !raw.is_null() {
            let interface = raw as *mut Interface;
            let mut cost = 0;
            let hr = ((*(*interface).vtable).get_cost)(interface, &mut cost, std::ptr::null());
            ((*(*interface).vtable).release)(interface);
            if hr >= 0 && cost != 0 {
                Some(cost == 1)
            } else {
                None
            }
        } else {
            None
        };
        if init >= 0 {
            CoUninitialize()
        }
        result
    }
}
#[cfg(not(windows))]
pub(super) fn network_unmetered() -> Option<bool> {
    None
}
