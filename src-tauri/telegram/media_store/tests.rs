use super::*;

#[test]
fn policy_rejects_invalid_quality_and_caps() {
    let mut settings = MediaSettings::default();
    settings.photo_quality = "invalid".into();
    assert!(settings.validate().is_err());
    settings.photo_quality = "original".into();
    settings.max_auto_download_bytes = -1;
    assert!(settings.validate().is_err());
}

#[cfg(windows)]
#[test]
fn encrypted_windows_are_isolated_and_detect_damage() {
    use std::io::{Seek, SeekFrom, Write};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("asset");
    let bytes: Vec<u8> = (0..CHUNK * 2 + 7).map(|i| (i % 251) as u8).collect();
    encrypt_reader(&path, "account-a", "file-a", &mut bytes.as_slice()).unwrap();
    assert_eq!(
        read_window(
            &path,
            "account-a",
            "file-a",
            bytes.len() as u64,
            CHUNK as u64 - 3,
            12
        )
        .unwrap(),
        bytes[CHUNK - 3..CHUNK + 9]
    );
    assert!(read_window(&path, "account-b", "file-a", bytes.len() as u64, 0, 10).is_err());
    assert!(read_window(&path, "account-a", "file-b", bytes.len() as u64, 0, 10).is_err());
    assert!(read_window(
        &path,
        "account-a",
        "file-a",
        bytes.len() as u64,
        bytes.len() as u64,
        1
    )
    .is_err());
    assert_eq!(
        read_window(
            &path,
            "account-a",
            "file-a",
            bytes.len() as u64,
            bytes.len() as u64,
            0
        )
        .unwrap(),
        Vec::<u8>::new()
    );
    assert!(read_window(
        &path,
        "account-a",
        "file-a",
        bytes.len() as u64,
        0,
        512 * 1024 + 1
    )
    .is_err());
    let mut content = std::fs::read(&path).unwrap();
    let (first, rest) = content.split_at_mut(SLOT);
    first.swap_with_slice(&mut rest[..SLOT]);
    std::fs::write(&path, &content).unwrap();
    assert!(read_window(&path, "account-a", "file-a", bytes.len() as u64, 0, 1).is_err());
    encrypt_reader(
        &dir.path().join("restored"),
        "account-a",
        "file-a",
        &mut bytes.as_slice(),
    )
    .unwrap();
    std::fs::copy(dir.path().join("restored"), &path).unwrap();
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(20)).unwrap();
    file.write_all(&[0xff; 32]).unwrap();
    assert!(read_window(&path, "account-a", "file-a", bytes.len() as u64, 0, 10).is_err());
    file.set_len(SLOT as u64).unwrap();
    assert!(read_window(&path, "account-a", "file-a", bytes.len() as u64, 0, 10).is_err());
}

#[tokio::test]
async fn cleanup_selection_preserves_queue_and_wallpaper() {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(migrations()[0].sql)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE outbox(account_id TEXT,client_id TEXT,state TEXT,media TEXT);")
        .execute(&pool)
        .await
        .unwrap();
    for (id, pinned) in [("queued", 0), ("wallpaper", 0), ("lease", 0), ("cache", 0)] {
        sqlx::query("INSERT INTO media_assets(id,account_id,name,mime_type,kind,size,duration,width,height,pinned,protected) VALUES(?, 'a','x','image/jpeg','photo',10,0,0,0,?,0)").bind(id).bind(pinned).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO media_wallpapers VALUES('a','1','wallpaper')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO outbox VALUES('a','send','uncertain','[{\"assetId\":\"queued\"}]')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO media_pins VALUES('a','lease','temporary-operation')")
        .execute(&pool)
        .await
        .unwrap();
    let ids: Vec<String> = sqlx::query_scalar(CLEAR_SELECT)
        .bind("a")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(ids, vec!["cache"]);
    let other: Vec<String> = sqlx::query_scalar(CLEAR_SELECT)
        .bind("b")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(other.is_empty());
}

#[test]
fn rejects_unsafe_names_unknown_types_and_empty_media() {
    for name in ["../photo.jpg", "C:\\private.jpg", ".", "bad\nname"] {
        assert!(validate(name, "image/jpeg", "photo", 1).is_err());
    }
    assert!(validate("safe.jpg", "image/jpeg", "arbitrary", 1).is_err());
    assert!(validate("safe.jpg", "image/jpeg", "photo", 0).is_err());
    assert!(validate("safe.jpg", "image/jpeg", "photo", MAX_MEDIA_BYTES + 1).is_err());
}

#[test]
fn automatic_policy_fails_closed_for_unknown_network_and_limits() {
    let mut settings = MediaSettings::default();
    settings.auto_download = true;
    assert!(policy_allows(&settings, "photo", 1024).unwrap());
    assert!(!policy_allows(&settings, "video", 1024).unwrap());
    assert!(!policy_allows(&settings, "photo", 0).unwrap());
    assert!(!policy_allows(&settings, "photo", settings.max_auto_download_bytes + 1).unwrap());
    assert!(policy_allows(&settings, "unknown", 1).is_err());
    assert!(!network_allows(true, None));
    assert!(!network_allows(false, Some(false)));
    assert!(network_allows(true, Some(false)));
    assert!(network_allows(false, Some(true)));
}

#[test]
fn protected_assets_cannot_be_exported_or_used_as_wallpaper() {
    let mut asset = MediaAsset {
        id: "x".into(),
        account_id: "a".into(),
        name: "photo.jpg".into(),
        mime_type: "image/jpeg".into(),
        kind: "photo".into(),
        size: 10,
        duration: 0.,
        width: 10,
        height: 10,
        protected: true,
    };
    assert!(ensure_exportable(&asset).is_err());
    asset.protected = false;
    assert!(ensure_exportable(&asset).is_ok());
}

#[test]
fn stalled_or_oversized_stream_chunks_fail_without_waiting() {
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    sender.try_send(Ok(vec![0; 512 * 1024 + 1])).unwrap();
    let now = std::time::Instant::now();
    let mut reader = StreamReader {
        receiver,
        current: Zeroizing::new(Vec::new()),
        position: 0,
        started: now,
        last_progress: now,
    };
    assert!(reader.read(&mut [0; 1]).is_err());
    let (_sender, receiver) = tokio::sync::mpsc::channel(1);
    let mut reader = StreamReader {
        receiver,
        current: Zeroizing::new(Vec::new()),
        position: 0,
        started: now,
        last_progress: now - std::time::Duration::from_secs(31),
    };
    assert!(reader.read(&mut [0; 1]).is_err());
}
