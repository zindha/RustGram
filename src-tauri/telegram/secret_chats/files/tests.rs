//! Test-only encrypted photo fixtures for inline previews.
use super::super::{files::Document, wire, History};
use super::*;
use zeroize::Zeroizing;

/// A tiny PNG plus the key needed to seal it.
pub(crate) struct PhotoFixture {
    pub(crate) plain: Zeroizing<Vec<u8>>,
    pub(crate) doc: Document,
}

impl PhotoFixture {
    pub(crate) fn new(name: &str, size: usize) -> Self {
        Self {
            plain: Zeroizing::new(vec![7; size]),
            doc: Document::new(name, size).unwrap(),
        }
    }
    pub(crate) fn sealed(&self) -> Vec<u8> {
        self.doc.seal(self.plain.clone()).unwrap()
    }
}

#[test]
fn photo_fixture_is_round_trippable() {
    let photo = PhotoFixture::new("snapshot.png", 512);
    let data = photo.sealed();
    assert_eq!(photo.doc.open(&data).unwrap(), photo.plain);
}

#[test]
fn sealed_png_decodes_into_preview_bytes() {
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        12,
        9,
        image::Rgba([1, 2, 3, 255]),
    ))
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    let doc = Document::new("snapshot.png", png.len()).unwrap();
    let sealed = doc.seal(Zeroizing::new(png.clone())).unwrap();
    let plain = doc.open(&sealed).unwrap();
    let thumb = crate::telegram::secret_chats::decode_preview_bytes(&plain).unwrap();
    assert_eq!((thumb.width, thumb.height), (360, 270));
    assert_eq!(
        thumb.rgba.len(),
        thumb.width as usize * thumb.height as usize * 4
    );
    assert!(thumb.rgba.chunks(4).any(|px| px == [1, 2, 3, 255]));
}

#[test]
fn document_roundtrip_and_invalid_references() {
    for size in [1, 15, 16, 17, 513] {
        let doc = Document::new("photo.jpg", size).unwrap();
        let encrypted = doc.seal(Zeroizing::new(vec![42; size])).unwrap();
        assert_eq!(doc.open(&encrypted).unwrap().as_slice(), vec![42; size]);
        assert!(doc.open(&encrypted[1..]).is_err());
        let mut data = wire::encode_document(99, 0, 1, &doc, 0).unwrap();
        let History::Append(mut m) = wire::decode(&data, 1, 0, 0).unwrap().1 else {
            panic!()
        };
        assert_eq!(m.attachment(), Some(("photo.jpg", size)));
        let mut f = types::EncryptedFile {
            id: 1,
            access_hash: 2,
            size: encrypted.len() as i64,
            dc_id: 1,
            key_fingerprint: doc.fingerprint(),
        };
        m.bind_file(Some(f.clone()));
        assert!(m.file.is_some());
        f.key_fingerprint ^= 1;
        m.bind_file(Some(f));
        assert!(m.unavailable && m.file.is_none());
        data[48..52].copy_from_slice(&10i32.to_le_bytes());
        assert!(
            matches!(wire::decode(&data,1,0,0).unwrap().1,History::Append(m) if m.ttl==10 && m.file.is_some() && !m.unavailable)
        );
        let mut timed = wire::encode_document(99, 0, 1, &doc, 30).unwrap();
        assert!(
            matches!(wire::decode(&timed,1,0,0).unwrap().1,History::Append(m) if m.ttl==30 && m.file.is_some())
        );
        timed[48..52].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(wire::decode(&timed, 1, 0, 0).is_err());
    }
}

#[test]
fn file_limits_and_names() {
    for name in [
        "../a",
        "C:\\a",
        "LPT1.txt",
        "aux.txt",
        "file:stream",
        "bad\u{202e}txt.exe",
        "a.",
    ] {
        assert_eq!(safe_name(name), "attachment.bin");
    }
    assert!(Document::new("a", 0).is_err());
    assert!(Document::new("a", SMALL_FILE).is_ok());
    assert!(Document::new("a", SMALL_FILE + 1).is_ok());
    assert!(Document::new("a", MAX_SIZE).is_ok());
    assert!(Document::new("a", MAX_SIZE + 1).is_err());
    assert!(check_timer(5).is_ok());
    assert!(check_timer(-1).is_err());
}
