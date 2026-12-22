//! Decoding cached media bytes into preview thumbnails, and turning them into
//! Slint images on the UI thread.
use std::sync::Arc;

use rustgram::telegram::TelegramState;

#[derive(Clone)]
pub(crate) struct MediaThumb {
    pub(crate) rgba: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) kind: String,
}

// Longest side of a stored preview; keeps decoding cheap and memory bounded.
pub(crate) const THUMB_MAX: u32 = 360;

pub(crate) struct MediaMeta {
    pub(crate) kind: String,
    pub(crate) name: String,
}

pub(crate) fn decode_thumbnail(bytes: &[u8], kind: &str) -> Option<MediaThumb> {
    decode_image(bytes, kind, THUMB_MAX)
}

// Decode with the longest side capped at `max` (thumbnail previews vs. the
// full-screen media viewer). `load_from_memory` decodes the first frame of
// animated GIF/WebP, which is exactly what a static preview wants.
pub(crate) fn decode_image(bytes: &[u8], kind: &str, max: u32) -> Option<MediaThumb> {
    let image = image::load_from_memory(bytes).ok()?;
    let thumb = image.thumbnail(max, max).to_rgba8();
    let (width, height) = thumb.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(MediaThumb {
        rgba: thumb.into_raw(),
        width,
        height,
        kind: effective_kind(kind, bytes),
    })
}

pub(crate) fn thumb_to_image(thumb: &MediaThumb) -> slint::Image {
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &thumb.rgba,
        thumb.width,
        thumb.height,
    );
    slint::Image::from_rgba8(buffer)
}

// A Telegram animation that is really a static WebP is a sticker; render it
// without the video play badge.
fn effective_kind(kind: &str, bytes: &[u8]) -> String {
    if kind == "animation" && image::guess_format(bytes).ok() == Some(image::ImageFormat::WebP) {
        "sticker".to_owned()
    } else {
        kind.to_owned()
    }
}

// Which media types can be decoded from their cached bytes into a preview.
fn preview_supported(kind: &str) -> bool {
    matches!(kind, "photo" | "sticker" | "animation")
}

// Stickers and video notes have no file name but still carry cached media, so
// the row pipeline keys off has_document rather than document_name.
pub(crate) fn has_previewable_media(
    message: &rustgram::telegram::cache::ConversationMessage,
) -> bool {
    message.has_document || message.document_name.is_some()
}

// If the message's media is already cached locally, read and decode a preview.
// This uses the local-only metadata path so it never triggers a network fetch.
pub(crate) async fn cached_media_preview(
    state: &Arc<TelegramState>,
    account: &str,
    chat: &str,
    message_id: i32,
) -> Option<MediaThumb> {
    let media = rustgram::telegram::media_library::get_cached_message_media(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
        message_id,
    )
    .await
    .ok()
    .flatten()?;
    if !preview_supported(&media.kind) {
        return None;
    }
    let asset_id = media.asset_id?;
    let bytes = rustgram::telegram::media_store::read_media_chunk(
        native_host::State::new(state),
        account.to_owned(),
        asset_id,
        0,
        512 * 1024,
    )
    .await
    .ok()?;
    let image = decode_thumbnail(&bytes, &media.kind)?;
    Some(image)
}

// Resolve a message's media metadata from the local cache first, then the
// network path, without blocking rendering on the network.
pub(crate) async fn media_info_for(
    state: &Arc<TelegramState>,
    account: &str,
    chat: &str,
    message_id: i32,
) -> Option<MediaMeta> {
    let cached = rustgram::telegram::media_library::get_cached_message_media(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
        message_id,
    )
    .await
    .ok()
    .flatten();
    let media = match cached {
        Some(media) => Some(media),
        None => rustgram::telegram::media_library::get_message_media(
            native_host::State::new(state),
            account.to_owned(),
            chat.to_owned(),
            message_id,
        )
        .await
        .ok()
        .flatten(),
    }?;
    Some(MediaMeta {
        kind: media.kind,
        name: media.name,
    })
}
