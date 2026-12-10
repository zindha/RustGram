use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use native_host::Emitter;
use vaegram::raw::{base, functions, types};
use vaegram::Client;

use super::media_store::MediaAsset;
use super::outbox::store::{OutboxItem, OutboxMedia, OutboxStore, StoredOutbox};
use super::outbox::transport::{self, Acknowledgement, SendFailure};
use super::{ApiError, TelegramState};

const PART_SIZE: usize = 512 * 1024;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(45);

pub(super) fn validate_album<'a>(kinds: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut count = 0;
    let mut family = None;
    for kind in kinds {
        count += 1;
        let current = match kind {
            "photo" | "video" => "visual",
            "document" => "document",
            "audio" => "audio",
            "voice" | "round" | "sticker" | "animation" => "single",
            _ => return Err("Unknown attachment kind".into()),
        };
        if count > 10 || family.is_some_and(|previous| previous != current || current == "single") {
            return Err("Albums may contain photos and videos, only documents, or only audio (up to ten items). Send voice, round video, stickers and animations individually.".into());
        }
        family = Some(current);
    }
    if count == 0 {
        return Err("Choose at least one attachment".into());
    }
    Ok(())
}

fn local_failure() -> SendFailure {
    SendFailure {
        code: "media_unavailable",
        message: "The encrypted attachment could not be read. The queued message remains saved.",
        retry_after_seconds: None,
        uncertain: false,
        transient: false,
        authentication: false,
    }
}

fn secure_id() -> Result<i64, String> {
    loop {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes)
            .map_err(|_| "Could not generate a secure upload identity".to_owned())?;
        let id = i64::from_le_bytes(bytes);
        if id != 0 {
            return Ok(id);
        }
    }
}

#[native_host::command]
pub async fn queue_media(
    state: native_host::State<'_, Arc<TelegramState>>,
    app: native_host::AppHandle,
    account_id: String,
    chat_id: String,
    client_id: String,
    asset_ids: Vec<String>,
    caption: String,
    format: String,
    reply_to_id: Option<i32>,
    silent: bool,
) -> Result<OutboxItem, ApiError> {
    let invalid = |_: String| {
        ApiError::new("invalid_media", "Choose valid, unprotected attachments: photos and videos, only documents, or only audio in albums of up to ten. Captions must be at most 1024 characters.")
    };
    let storage = |_: String| {
        ApiError::new(
            "outbox_error",
            "The media queue could not be updated. Keep the same send identity and retry.",
        )
    };
    if client_id.is_empty()
        || client_id.len() > 128
        || !client_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ApiError::new(
            "invalid_queue_identity",
            "Reopen the chat and try again.",
        ));
    }
    if !(1..=10).contains(&asset_ids.len()) {
        return Err(invalid("Choose one to ten attachments".into()));
    }
    let chat_id = super::validate_chat_id(&chat_id)?.to_string();
    super::messaging::validate_reply(reply_to_id)?;
    if !matches!(format.as_str(), "plain" | "markdown") {
        return Err(invalid("Choose plain or markdown formatting".into()));
    }
    let (caption, entities) = if caption.is_empty() {
        (caption, Vec::new())
    } else {
        let parsed = super::messaging::parse_text(&caption, Some(&format))?;
        (
            parsed.as_str().to_owned(),
            super::messaging::project_entities(&parsed.entities()),
        )
    };
    if caption.encode_utf16().count() > 1024 {
        return Err(invalid(
            "Media captions must be at most 1024 characters".into(),
        ));
    }
    state
        .require_cached_account(&account_id)
        .await
        .map_err(storage)?;
    // A completed/retried IPC operation must still work after cache cleanup. The
    // persisted asset IDs already bind their immutable kinds and metadata.
    if let Some(existing) = state
        .outbox
        .get(&account_id, &client_id)
        .await
        .map_err(storage)?
    {
        let item = existing.item;
        if item.chat_id != chat_id
            || item.text != caption
            || item.entities != entities
            || item.reply_to_id != reply_to_id
            || item.silent != silent
            || item.media.len() != asset_ids.len()
            || item
                .media
                .iter()
                .zip(&asset_ids)
                .any(|(old, id)| old.asset_id != *id)
        {
            return Err(ApiError::new("outbox_error", "This send identity is already bound to another message. Its saved payload has not changed."));
        }
        state.emit_outbox(&app, &account_id, vec![item.clone()]);
        state.wake_account(&account_id);
        return Ok(item);
    }
    let operation = format!("enqueue-{}-{}", client_id, secure_id().map_err(storage)?);
    let mut pinned: Vec<&str> = Vec::with_capacity(asset_ids.len());
    let result = async {
        let mut media = Vec::with_capacity(asset_ids.len());
        for id in &asset_ids {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM media_assets WHERE account_id=? AND id=?)",
            )
            .bind(&account_id)
            .bind(id)
            .fetch_one(&state.local_pool)
            .await
            .map_err(|_| storage(String::new()))?;
            if !exists {
                return Err(invalid(String::new()));
            }
            state
                .media_bind_operation(&account_id, id, &operation, true)
                .await
                .map_err(storage)?;
            pinned.push(id.as_str());
            let asset = state.media_asset(&account_id, id).await.map_err(storage)?;
            if asset.protected || asset.size <= 0 {
                return Err(invalid(String::new()));
            }
            state
                .media_require_exportable(&account_id, id)
                .await
                .map_err(storage)?;
            media.push(OutboxMedia {
                asset_id: asset.id,
                kind: asset.kind,
                random_id: secure_id().map_err(storage)?.to_string(),
                message_id: None,
            });
        }
        validate_album(media.iter().map(|item| item.kind.as_str())).map_err(invalid)?;
        state
            .outbox
            .enqueue_media(
                &account_id,
                &client_id,
                &chat_id,
                &caption,
                super::outbox::timestamp(),
                reply_to_id,
                silent,
                &entities,
                &media,
            )
            .await
            .map_err(storage)
    }
    .await;
    // Unique invocation leases protect the precommit window; committed rows are
    // independently protected by the storage clear query, including after restart.
    for id in pinned {
        let _ = state
            .media_bind_operation(&account_id, id, &operation, false)
            .await;
    }
    let item = result?;
    state.emit_outbox(&app, &account_id, vec![item.clone()]);
    state.wake_account(&account_id);
    Ok(item)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UploadProgress<'a> {
    account_id: &'a str,
    client_id: &'a str,
    asset_id: &'a str,
    uploaded_bytes: u64,
    total_bytes: u64,
}

async fn still_preparing(state: &TelegramState, item: &StoredOutbox) -> Result<(), SendFailure> {
    let current = state
        .outbox
        .get(&item.item.account_id, &item.item.client_id)
        .await
        .map_err(|_| local_failure())?;
    if current.is_some_and(|current| {
        current.item.revision == item.item.revision
            && matches!(
                current.item.state,
                super::outbox::OutboxStatus::Queued | super::outbox::OutboxStatus::Uncertain
            )
    }) {
        Ok(())
    } else {
        Err(SendFailure {
            code: "upload_cancelled",
            message: "Upload preparation stopped because the queued message changed.",
            retry_after_seconds: None,
            uncertain: false,
            transient: false,
            authentication: false,
        })
    }
}

async fn upload_file(
    state: &TelegramState,
    client: &Client,
    item: &StoredOutbox,
    asset: &MediaAsset,
    app: &native_host::AppHandle,
) -> Result<base::InputFile, SendFailure> {
    if asset.size <= 0 {
        return Err(local_failure());
    }
    let size = asset.size as u64;
    let parts = i32::try_from(size.div_ceil(PART_SIZE as u64)).map_err(|_| local_failure())?;
    let big = size > 10 * 1024 * 1024;
    let file_id = secure_id().map_err(|_| local_failure())?;
    for part in 0..parts {
        still_preparing(state, item).await?;
        let offset = part as u64 * PART_SIZE as u64;
        let length = (size - offset).min(PART_SIZE as u64) as usize;
        let bytes = state
            .media_read(&item.item.account_id, &asset.id, offset, length)
            .await
            .map_err(|_| local_failure())?;
        if bytes.len() != length {
            return Err(local_failure());
        }
        let accepted = if big {
            transport::bounded(
                client.invoke_with_timeout(
                    &functions::upload::SaveBigFilePart {
                        file_id,
                        file_part: part,
                        file_total_parts: parts,
                        bytes,
                    },
                    UPLOAD_TIMEOUT,
                ),
                UPLOAD_TIMEOUT,
                transport::FailureStage::Preflight,
            )
            .await?
        } else {
            transport::bounded(
                client.invoke_with_timeout(
                    &functions::upload::SaveFilePart {
                        file_id,
                        file_part: part,
                        bytes,
                    },
                    UPLOAD_TIMEOUT,
                ),
                UPLOAD_TIMEOUT,
                transport::FailureStage::Preflight,
            )
            .await?
        };
        if !accepted {
            return Err(local_failure());
        }
        let _ = app.emit(
            "telegram://upload",
            UploadProgress {
                account_id: &item.item.account_id,
                client_id: &item.item.client_id,
                asset_id: &asset.id,
                uploaded_bytes: offset + length as u64,
                total_bytes: size,
            },
        );
    }
    Ok(if big {
        base::InputFile::InputFileBig(Box::new(types::InputFileBig {
            id: file_id,
            parts,
            name: asset.name.clone(),
        }))
    } else {
        base::InputFile::InputFile(Box::new(types::InputFile {
            id: file_id,
            parts,
            name: asset.name.clone(),
            md5_checksum: String::new(),
        }))
    })
}

fn input_media(asset: &MediaAsset, file: base::InputFile) -> base::InputMedia {
    if asset.kind == "photo" {
        return base::InputMedia::InputMediaUploadedPhoto(Box::new(
            types::InputMediaUploadedPhoto {
                spoiler: false,
                live_photo: false,
                file,
                stickers: None,
                ttl_seconds: None,
                video: None,
            },
        ));
    }
    let mut attributes = Vec::new();
    match asset.kind.as_str() {
        "video" | "round" | "animation" => {
            attributes.push(base::DocumentAttribute::DocumentAttributeVideo(Box::new(
                types::DocumentAttributeVideo {
                    round_message: asset.kind == "round",
                    supports_streaming: asset.kind == "video",
                    nosound: asset.kind == "animation",
                    duration: asset.duration,
                    w: asset.width,
                    h: asset.height,
                    preload_prefix_size: None,
                    video_start_ts: None,
                    video_codec: None,
                },
            )));
            if asset.kind == "animation" {
                attributes.push(base::DocumentAttribute::DocumentAttributeAnimated);
            }
        }
        "voice" | "audio" => attributes.push(base::DocumentAttribute::DocumentAttributeAudio(
            Box::new(types::DocumentAttributeAudio {
                voice: asset.kind == "voice",
                duration: asset.duration.ceil().min(i32::MAX as f64) as i32,
                title: None,
                performer: None,
                waveform: None,
            }),
        )),
        "sticker" => {
            attributes.push(base::DocumentAttribute::DocumentAttributeSticker(Box::new(
                types::DocumentAttributeSticker {
                    mask: false,
                    alt: String::new(),
                    stickerset: base::InputStickerSet::InputStickerSetEmpty,
                    mask_coords: None,
                },
            )));
            if asset.mime_type == "video/webm" {
                attributes.push(base::DocumentAttribute::DocumentAttributeVideo(Box::new(
                    types::DocumentAttributeVideo {
                        round_message: false,
                        supports_streaming: false,
                        nosound: true,
                        duration: asset.duration,
                        w: asset.width,
                        h: asset.height,
                        preload_prefix_size: None,
                        video_start_ts: None,
                        video_codec: None,
                    },
                )));
            } else if asset.width > 0 && asset.height > 0 {
                attributes.push(base::DocumentAttribute::DocumentAttributeImageSize(
                    types::DocumentAttributeImageSize {
                        w: asset.width,
                        h: asset.height,
                    },
                ));
            }
        }
        _ => {}
    }
    if !matches!(asset.kind.as_str(), "voice" | "round") {
        attributes.push(base::DocumentAttribute::DocumentAttributeFilename(
            Box::new(types::DocumentAttributeFilename {
                file_name: asset.name.clone(),
            }),
        ));
    }
    base::InputMedia::InputMediaUploadedDocument(Box::new(types::InputMediaUploadedDocument {
        nosound_video: asset.kind == "animation",
        force_file: asset.kind == "document",
        spoiler: false,
        file,
        thumb: None,
        mime_type: asset.mime_type.clone(),
        attributes,
        stickers: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    }))
}

fn stored_media(media: base::MessageMedia) -> Result<base::InputMedia, SendFailure> {
    match media {
        base::MessageMedia::MessageMediaPhoto(media) => {
            let Some(base::Photo::Photo(photo)) = media.photo else {
                return Err(local_failure());
            };
            Ok(base::InputMedia::InputMediaPhoto(Box::new(
                types::InputMediaPhoto {
                    spoiler: false,
                    live_photo: false,
                    id: base::InputPhoto::InputPhoto(Box::new(types::InputPhoto {
                        id: photo.id,
                        access_hash: photo.access_hash,
                        file_reference: photo.file_reference,
                    })),
                    ttl_seconds: None,
                    video: None,
                },
            )))
        }
        base::MessageMedia::MessageMediaDocument(media) => {
            let Some(base::Document::Document(document)) = media.document else {
                return Err(local_failure());
            };
            Ok(base::InputMedia::InputMediaDocument(Box::new(
                types::InputMediaDocument {
                    spoiler: false,
                    id: base::InputDocument::InputDocument(Box::new(types::InputDocument {
                        id: document.id,
                        access_hash: document.access_hash,
                        file_reference: document.file_reference,
                    })),
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: None,
                    query: None,
                },
            )))
        }
        _ => Err(local_failure()),
    }
}

enum UploadRequest {
    Single(functions::messages::SendMedia),
    Album(functions::messages::SendMultiMedia),
}

pub(super) struct PreparedUpload {
    request: UploadRequest,
    identities: Vec<i64>,
    store: OutboxStore,
    account: String,
    client_id: String,
}

pub(super) async fn prepare(
    state: &TelegramState,
    client: &Client,
    item: &StoredOutbox,
    app: &native_host::AppHandle,
) -> Result<PreparedUpload, SendFailure> {
    validate_album(item.item.media.iter().map(|item| item.kind.as_str()))
        .map_err(|_| local_failure())?;
    let peer = transport::bounded(
        client.resolve_peer(
            item.item
                .chat_id
                .parse::<i64>()
                .map_err(|_| local_failure())?,
        ),
        Duration::from_secs(15),
        transport::FailureStage::Preflight,
    )
    .await?;
    let mut media = Vec::with_capacity(item.item.media.len());
    let mut identities = Vec::with_capacity(item.item.media.len());
    for attachment in &item.item.media {
        let asset = state
            .media_asset(&item.item.account_id, &attachment.asset_id)
            .await
            .map_err(|_| local_failure())?;
        if asset.kind != attachment.kind {
            return Err(local_failure());
        }
        state
            .media_require_exportable(&item.item.account_id, &asset.id)
            .await
            .map_err(|_| local_failure())?;
        let file = upload_file(state, client, item, &asset, app).await?;
        let mut uploaded = input_media(&asset, file);
        if item.item.media.len() > 1 {
            still_preparing(state, item).await?;
            uploaded = stored_media(
                transport::bounded(
                    client.invoke_with_timeout(
                        &functions::messages::UploadMedia {
                            business_connection_id: None,
                            peer: peer.clone(),
                            media: uploaded,
                        },
                        UPLOAD_TIMEOUT,
                    ),
                    UPLOAD_TIMEOUT,
                    transport::FailureStage::Preflight,
                )
                .await?,
            )?;
        }
        media.push(uploaded);
        identities.push(
            attachment
                .random_id
                .parse::<i64>()
                .map_err(|_| local_failure())?,
        );
    }
    still_preparing(state, item).await?;
    let template = transport::build_request(
        peer.clone(),
        &item.item.text,
        identities[0],
        item.item.reply_to_id,
        item.item.silent,
        &item.item.entities,
    );
    let request = if media.len() == 1 {
        UploadRequest::Single(functions::messages::SendMedia {
            silent: item.item.silent,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer,
            reply_to: template.reply_to,
            media: media.remove(0),
            message: item.item.text.clone(),
            random_id: identities[0],
            reply_markup: None,
            entities: template.entities,
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
        })
    } else {
        let multi_media = media
            .into_iter()
            .zip(&identities)
            .enumerate()
            .map(|(index, (media, random_id))| {
                base::InputSingleMedia::InputSingleMedia(Box::new(types::InputSingleMedia {
                    media,
                    random_id: *random_id,
                    message: if index == 0 {
                        item.item.text.clone()
                    } else {
                        String::new()
                    },
                    entities: if index == 0 {
                        template.entities.clone()
                    } else {
                        None
                    },
                }))
            })
            .collect();
        UploadRequest::Album(functions::messages::SendMultiMedia {
            silent: item.item.silent,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer,
            reply_to: template.reply_to,
            multi_media,
            schedule_date: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
        })
    };
    Ok(PreparedUpload {
        request,
        identities,
        store: state.outbox.clone(),
        account: item.item.account_id.clone(),
        client_id: item.item.client_id.clone(),
    })
}

fn correlated_ids(
    updates: &base::Updates,
    identities: &[i64],
) -> Result<Vec<(i64, i32)>, SendFailure> {
    let updates = match updates {
        base::Updates::Updates(response) => &response.updates,
        base::Updates::UpdatesCombined(response) => &response.updates,
        _ => return Err(transport::unknown_acknowledgement()),
    };
    let mut result = Vec::with_capacity(identities.len());
    for identity in identities {
        let mut message_id = None;
        for update in updates {
            if let base::Update::UpdateMessageID(mapping) = update {
                if mapping.random_id == *identity {
                    if mapping.id <= 0 || message_id.is_some_and(|id| id != mapping.id) {
                        return Err(transport::unknown_acknowledgement());
                    }
                    message_id = Some(mapping.id);
                }
            }
        }
        if let Some(id) = message_id {
            if result.iter().any(|(_, previous)| *previous == id) {
                return Err(transport::unknown_acknowledgement());
            }
            result.push((*identity, id));
        }
    }
    Ok(result)
}

pub(super) async fn send(
    client: &Client,
    prepared: PreparedUpload,
) -> Result<Acknowledgement, SendFailure> {
    let updates = match &prepared.request {
        UploadRequest::Single(request) => {
            transport::bounded(
                client.invoke_with_timeout(request, UPLOAD_TIMEOUT),
                UPLOAD_TIMEOUT,
                transport::FailureStage::Invoke,
            )
            .await?
        }
        UploadRequest::Album(request) => {
            transport::bounded(
                client.invoke_with_timeout(request, UPLOAD_TIMEOUT),
                UPLOAD_TIMEOUT,
                transport::FailureStage::Invoke,
            )
            .await?
        }
    };
    let mappings = if let UploadRequest::Single(request) = &prepared.request {
        let ack = transport::parse_acknowledgement(&updates, request.random_id, &request.peer)?;
        vec![(request.random_id, ack.message_id)]
    } else {
        correlated_ids(&updates, &prepared.identities)?
    };
    for (identity, id) in &mappings {
        prepared
            .store
            .acknowledge(
                &prepared.account,
                *identity,
                *id,
                None,
                super::outbox::timestamp(),
            )
            .await
            .map_err(|_| transport::unknown_acknowledgement())?;
    }
    // An earlier response may already have persisted some album members.
    // Completion is decided by the durable acknowledgement union, not by
    // this response alone.
    let stored = prepared
        .store
        .get(&prepared.account, &prepared.client_id)
        .await
        .map_err(|_| transport::unknown_acknowledgement())?
        .ok_or_else(transport::unknown_acknowledgement)?;
    if stored.item.state != super::outbox::OutboxStatus::Sent {
        return Err(transport::unknown_acknowledgement());
    }
    Ok(Acknowledgement {
        message_id: stored.item.message_id.unwrap_or_else(|| mappings[0].1),
        date: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vaegram::raw::types;

    #[test]
    fn albums_reject_incompatible_kinds_before_any_upload() {
        assert!(validate_album(["photo", "video"].into_iter()).is_ok());
        assert!(validate_album(["document", "document"].into_iter()).is_ok());
        assert!(validate_album(["audio", "audio"].into_iter()).is_ok());
        assert!(validate_album(["photo", "document"].into_iter()).is_err());
        assert!(validate_album(["voice", "voice"].into_iter()).is_err());
        assert!(validate_album(["sticker", "photo"].into_iter()).is_err());
        assert!(validate_album(std::iter::empty()).is_err());
        assert!(validate_album(std::iter::repeat("photo").take(11)).is_err());
    }

    fn response(mappings: &[(i64, i32)]) -> base::Updates {
        base::Updates::Updates(Box::new(types::Updates {
            updates: mappings
                .iter()
                .map(|(random_id, id)| {
                    base::Update::UpdateMessageID(Box::new(types::UpdateMessageID {
                        random_id: *random_id,
                        id: *id,
                    }))
                })
                .collect(),
            users: vec![],
            chats: vec![],
            date: 0,
            seq: 0,
        }))
    }

    #[test]
    fn album_acknowledgements_require_each_persisted_identity() {
        assert_eq!(
            correlated_ids(&response(&[(7, 101), (9, 103)]), &[7, 8]).unwrap(),
            vec![(7, 101)]
        );
        assert!(correlated_ids(&response(&[(7, 101), (7, 102)]), &[7, 8]).is_err());
        assert!(correlated_ids(&response(&[(7, 101), (8, 101)]), &[7, 8]).is_err());
        assert!(correlated_ids(&response(&[(7, 0)]), &[7]).is_err());
        assert_eq!(
            correlated_ids(&response(&[(8, 102), (7, 101)]), &[7, 8]).unwrap(),
            vec![(7, 101), (8, 102)]
        );
    }

    #[test]
    fn sticker_formats_keep_sticker_identity_and_dimensions() {
        for mime in ["image/webp", "application/x-tgsticker", "video/webm"] {
            let asset = MediaAsset {
                id: "asset".into(),
                account_id: "a".into(),
                name: "sticker".into(),
                mime_type: mime.into(),
                kind: "sticker".into(),
                size: 100,
                duration: 2.5,
                width: 512,
                height: 384,
                protected: false,
            };
            let file = base::InputFile::InputFile(Box::new(types::InputFile {
                id: 1,
                parts: 1,
                name: asset.name.clone(),
                md5_checksum: String::new(),
            }));
            let base::InputMedia::InputMediaUploadedDocument(document) = input_media(&asset, file)
            else {
                panic!("not a sticker document")
            };
            assert!(!document.force_file);
            assert!(document.attributes.iter().any(|attribute| matches!(
                attribute,
                base::DocumentAttribute::DocumentAttributeSticker(_)
            )));
            if mime == "video/webm" {
                assert!(document.attributes.iter().any(|attribute| matches!(attribute,
                    base::DocumentAttribute::DocumentAttributeVideo(video) if video.w == 512 && video.h == 384
                        && video.duration == 2.5 && video.nosound && !video.round_message)));
            } else {
                assert!(document.attributes.iter().any(|attribute| matches!(attribute,
                    base::DocumentAttribute::DocumentAttributeImageSize(size) if size.w == 512 && size.h == 384)));
            }
        }
    }
}
