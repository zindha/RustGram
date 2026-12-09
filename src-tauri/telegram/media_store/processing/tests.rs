use super::*;

fn collect(mut stdout: std::process::ChildStdout) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    stdout
        .by_ref()
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err("Test fixture exceeded bound".into());
    }
    Ok(bytes)
}
fn fixture(audio: bool) -> Vec<u8> {
    let args = if audio {
        vec![
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=0.25",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
            "pipe:1",
        ]
    } else {
        vec![
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:size=80x48:rate=8:duration=0.25",
            "-c:v",
            "libvpx",
            "-f",
            "webm",
            "pipe:1",
        ]
    };
    run(
        "ffmpeg",
        args.into_iter().map(str::to_string).collect(),
        None,
        collect,
    )
    .expect("Install FFmpeg with libvpx/libx264/libopus for media acceptance tests")
}

#[cfg(windows)]
#[test]
fn tiny_photo_video_voice_and_round_convert_to_valid_encrypted_assets() {
    let dir = tempfile::tempdir().unwrap();
    for kind in ["photo", "video", "voice", "round"] {
        let source = fixture(kind == "voice");
        let output = dir.path().join(kind);
        let target = output.clone();
        let size = run(
            "ffmpeg",
            args(kind, "small"),
            Some(Box::new(std::io::Cursor::new(source))),
            move |mut stdout| encrypt_reader(&target, "test-account", "asset", &mut stdout),
        )
        .unwrap();
        let meta = probe(
            super::super::range::Source::Encrypted {
                path: output.clone(),
                account: "test-account".into(),
                id: "asset".into(),
                size,
            },
            None,
        )
        .unwrap();
        assert!(size > 0);
        match kind {
            "photo" => {
                assert_eq!(meta.video, "mjpeg");
                assert_eq!((meta.width, meta.height), (80, 48));
            }
            "voice" => {
                assert_eq!(meta.audio, "opus");
                assert!(meta.duration > 0.1 && meta.duration < 1.);
            }
            "video" => {
                assert_eq!(meta.video, "h264");
                assert_eq!((meta.width, meta.height), (80, 48));
                assert!(meta.duration > 0.1);
            }
            "round" => {
                assert_eq!(meta.video, "h264");
                assert_eq!((meta.width, meta.height), (384, 384));
                assert!(meta.duration > 0.1 && meta.duration < 1.);
            }
            _ => unreachable!(),
        }
    }
}

#[cfg(windows)]
#[test]
fn trailing_moov_browser_mp4_seeks_and_converts_without_plaintext_staging() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("external source.mp4");
    let mut generator: Vec<String> = [
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=red:size=96x64:rate=8:duration=0.25",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-f",
        "mp4",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    generator.push(original.to_str().unwrap().to_owned());
    run("ffmpeg", generator, None, collect).unwrap();
    let bytes = std::fs::read(&original).unwrap();
    let moov = bytes.windows(4).position(|v| v == b"moov").unwrap();
    let mdat = bytes.windows(4).position(|v| v == b"mdat").unwrap();
    assert!(moov > mdat, "fixture must require backward seek");
    let owned = Arc::new(Zeroizing::new(bytes));
    let server =
        super::super::range::RangeServer::start(super::super::range::Source::Memory(owned.clone()))
            .unwrap();
    let mut conversion = args("video", "balanced");
    conversion[4] = "http,tcp".into();
    let input = conversion.iter().position(|v| v == "-i").unwrap() + 1;
    conversion[input] = server.url.clone();
    let output = dir.path().join("encrypted");
    let dest = output.clone();
    let size = run("ffmpeg", conversion, None, move |mut stdout| {
        encrypt_reader(&dest, "a", "converted", &mut stdout)
    })
    .unwrap();
    drop(server);
    let metadata = probe(
        super::super::range::Source::Encrypted {
            path: output,
            account: "a".into(),
            id: "converted".into(),
            size,
        },
        None,
    )
    .unwrap();
    assert_eq!(metadata.video, "h264");
    assert_eq!((metadata.width, metadata.height), (96, 64));
    assert!(metadata.duration > 0.1 && metadata.duration < 1.);
    assert_eq!(
        std::fs::read(original).unwrap().as_slice(),
        owned.as_slice()
    );
}
