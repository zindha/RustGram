/// Decrypted attachment previews and session-only storage for them.
use super::{files::Document, SecretChatManager};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// Longest side of a stored preview; keeps decoding cheap and memory bounded.
const THUMB_MAX: u32 = 360;

pub(crate) type Thumb = Arc<[u8]>;

#[derive(Clone)]
pub struct Decoded {
    pub rgba: Thumb,
    pub width: u32,
    pub height: u32,
}

/// Largest plaintext handed to the image decoder; larger files skip previews.
const PREVIEW_INPUT_MAX: usize = 32 * 1024 * 1024;
/// Decode the first frame into bounded RGBA pixels; no file or disk output.
fn decode(plain: &[u8]) -> Option<Decoded> {
    if plain.len() > PREVIEW_INPUT_MAX {
        return None;
    }
    let image = image::load_from_memory(plain).ok()?;
    let thumb = image.thumbnail(THUMB_MAX, THUMB_MAX).to_rgba8();
    let (width, height) = thumb.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(Decoded {
        rgba: thumb.into_raw().into(),
        width,
        height,
    })
}

#[cfg(test)]
pub(crate) struct PreviewPixels {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[cfg(test)]
pub(crate) fn decode_preview_bytes(plain: &[u8]) -> Option<PreviewPixels> {
    decode(plain).map(|thumb| PreviewPixels {
        rgba: thumb.rgba.to_vec(),
        width: thumb.width,
        height: thumb.height,
    })
}

#[derive(Default)]
pub(crate) struct Previews {
    thumbs: Mutex<HashMap<Key, Decoded>>,
    // Missing references stay marked until removal so the panel does not
    // restart a doomed download on every refresh.
    missing: Mutex<HashMap<Key, ()>>,
}

type Key = (String, i64, i64);

impl Previews {
    fn get(&self, key: &Key) -> Option<Decoded> {
        self.thumbs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    pub(crate) fn peek(&self, account: &str, chat: i64, target: i64) -> Option<Decoded> {
        self.get(&(account.to_owned(), chat, target))
    }

    fn store(&self, key: Key, image: Decoded) {
        self.thumbs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, image);
    }

    fn mark_missing(&self, key: Key) {
        self.missing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, ());
    }

    fn contains_missing(&self, key: &Key) -> bool {
        self.missing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(key)
    }

    pub(crate) fn remove(&self, account: &str, chat: i64, target: i64) {
        self.evict(account, chat, Some(target));
    }

    pub(crate) fn clear_chat(&self, account: &str, chat: i64) {
        self.evict(account, chat, None);
    }

    fn evict(&self, account: &str, chat: i64, target: Option<i64>) {
        let matches =
            |(a, c, t): &Key| *a == account && *c == chat && target.is_none_or(|id| id == *t);
        self.thumbs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| !matches(key));
        self.missing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| !matches(key));
    }
}

/// Prewarm the decoded images for a visible chat without retaining plaintext.
pub(crate) fn refresh(manager: &SecretChatManager, account: &str, chat: i64) {
    for message in manager.messages(chat) {
        let Some(doc) = message.file.clone() else {
            continue;
        };
        let key = (account.to_owned(), chat, message.random_id);
        if manager.previews.get(&key).is_some() || manager.previews.contains_missing(&key) {
            continue;
        }
        let Some(remote) = doc.remote.clone() else {
            continue;
        };
        let manager = manager.clone();
        tokio::spawn(async move {
            let read = |progress: usize| {
                let _ = progress;
            };
            let downloaded = Document::read_remote(&manager.client, &doc, &remote, read).await;
            let decoded = match downloaded {
                Ok(plain) => {
                    let plain = plain.to_vec();
                    tokio::task::spawn_blocking(move || decode(&plain))
                        .await
                        .map_err(|e| e.to_string())
                }
                Err(error) => Err(error),
            };
            match decoded {
                Ok(Some(image)) => manager.previews.store(key, image),
                _ => manager.previews.mark_missing(key),
            }
        });
    }
}
