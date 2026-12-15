use std::sync::Arc;

use base64::Engine;
use native_host::State;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use vaegram::raw::{base, functions, types, Serializable};
use vaegram::types::{Media, Message};

use super::media_store::MediaAsset;
use super::{validate_chat_id, TelegramState};
use crate::local_data::migrations::{Migration, MigrationKind};

const PAGE_SIZE: usize = 50;
const DOWNLOAD_CAP: usize = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageMedia {
    pub account_id: String,
    pub chat_id: String,
    pub message_id: i32,
    pub kind: String,
    pub name: String,
    pub mime_type: String,
    pub size: i64,
    pub duration: f64,
    pub width: i32,
    pub height: i32,
    pub grouped_id: Option<String>,
    pub protected: bool,
    pub asset_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaCatalogItem {
    pub id: String,
    pub name: String,
    pub emoji: String,
    pub kind: String,
    pub mime_type: String,
    pub file_id: String,
    pub asset_id: Option<String>,
    pub set_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StickerPack {
    pub id: String,
    pub title: String,
    pub short_name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaGallery {
    pub items: Vec<MessageMedia>,
    pub next_before_id: Option<i32>,
    pub has_more: bool,
}

pub fn migrations() -> Vec<Migration> {
    vec![Migration { version: 18, description: "encrypted_media_library", kind: MigrationKind::Up,
        sql: "CREATE TABLE IF NOT EXISTS message_media (
            account_id TEXT NOT NULL, chat_id TEXT NOT NULL, message_id INTEGER NOT NULL,
            metadata TEXT NOT NULL, asset_id TEXT, file_id TEXT NOT NULL, accessed_at INTEGER NOT NULL,
            PRIMARY KEY(account_id,chat_id,message_id));
        CREATE TABLE IF NOT EXISTS media_catalog (
            account_id TEXT NOT NULL, id TEXT NOT NULL, kind TEXT NOT NULL, item TEXT NOT NULL,
            source TEXT NOT NULL, query TEXT NOT NULL, favorite INTEGER NOT NULL DEFAULT 0,
            chosen_at INTEGER NOT NULL DEFAULT 0, asset_id TEXT,
            PRIMARY KEY(account_id,id));
        CREATE INDEX IF NOT EXISTS media_catalog_favorites ON media_catalog(account_id,kind,favorite);
        CREATE INDEX IF NOT EXISTS media_library_accessed ON message_media(account_id,accessed_at);" }]
}

fn db_error(_: sqlx::Error) -> String {
    "Unable to access encrypted media library.".into()
}
fn sdk_error(error: vaegram::errors::Error) -> String {
    super::map_error(&error).message.to_owned()
}

fn validate_cursor(before: Option<i32>) -> Result<(), String> {
    if before.is_some_and(|id| id <= 0) {
        return Err("Media cursor must be a positive message ID.".into());
    }
    Ok(())
}

fn gallery_filter(filter: &str) -> Result<base::MessagesFilter, String> {
    Ok(match filter {
        "all" | "audio" => base::MessagesFilter::InputMessagesFilterEmpty,
        "photo" => base::MessagesFilter::InputMessagesFilterPhotos,
        "video" => base::MessagesFilter::InputMessagesFilterVideo,
        "document" => base::MessagesFilter::InputMessagesFilterDocument,
        _ => return Err("Unknown media gallery filter.".into()),
    })
}

fn matches_filter(filter: &str, kind: &str) -> bool {
    match filter {
        "all" => true,
        "audio" => matches!(kind, "audio" | "voice"),
        _ => filter == kind,
    }
}

fn durable_permission(ttl: Option<i32>) -> Result<(), String> {
    if ttl.is_some() {
        return Err("Self-destructing media cannot be saved to the persistent cache.".into());
    }
    Ok(())
}

fn received_size(current: usize, chunk: usize, cap: usize) -> Result<usize, String> {
    current
        .checked_add(chunk)
        .filter(|&n| n <= cap)
        .ok_or_else(|| "Media exceeds the permitted download byte limit.".into())
}

fn safe_name(name: Option<&str>, fallback: &str) -> String {
    let source = name
        .and_then(|s| s.rsplit(['/', '\\']).next())
        .unwrap_or("");
    let mut result = String::with_capacity(source.len().min(180));
    for character in source.chars() {
        if character.is_control() || matches!(character, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            continue;
        }
        if result.len() + character.len_utf8() > 180 {
            break;
        }
        result.push(character);
    }
    if result.is_empty() || result == "." || result == ".." {
        fallback.into()
    } else {
        result
    }
}

fn project_media(account: &str, message: &Message) -> Option<(MessageMedia, String)> {
    let mut row = MessageMedia {
        account_id: account.into(),
        chat_id: message.chat.id.to_string(),
        message_id: message.id,
        kind: String::new(),
        name: String::new(),
        mime_type: String::new(),
        size: 0,
        duration: 0.0,
        width: 0,
        height: 0,
        grouped_id: message.media_group_id.map(|id| id.to_string()),
        protected: message.has_protected_content || message.ttl_seconds().is_some(),
        asset_id: None,
    };
    macro_rules! document {
        ($m:expr, $kind:literal, $fallback:literal) => {{
            let m = $m;
            row.kind = $kind.into();
            row.name = safe_name(m.file_name.as_deref(), $fallback);
            row.mime_type = m.mime_type.clone();
            row.size = m.file_size;
            m.file_id.clone()
        }};
    }
    let file_id = match message.media.as_ref()? {
        Media::Photo(m) => {
            row.kind = "photo".into();
            row.name = "photo.jpg".into();
            row.mime_type = "image/jpeg".into();
            row.size = m.file_size;
            row.width = m.width;
            row.height = m.height;
            m.file_id.clone()
        }
        Media::Document(m) => document!(m, "document", "document.bin"),
        Media::Video(m) => {
            row.width = m.width;
            row.height = m.height;
            row.duration = m.duration as f64;
            document!(m, "video", "video.mp4")
        }
        Media::Animation(m) => {
            row.width = m.width;
            row.height = m.height;
            row.duration = m.duration as f64;
            document!(m, "animation", "animation.mp4")
        }
        Media::Audio(m) => {
            row.duration = m.duration as f64;
            document!(m, "audio", "audio.mp3")
        }
        Media::Voice(m) => {
            row.kind = "voice".into();
            row.name = "voice.ogg".into();
            row.mime_type = m.mime_type.clone();
            row.size = m.file_size;
            row.duration = m.duration as f64;
            m.file_id.clone()
        }
        Media::PaidMedia(info) => match info.paid_media.first() {
            Some(vaegram::types::PaidMedia::Photo(p)) => {
                row.kind = "photo".into();
                row.name = "paid_photo.jpg".into();
                row.mime_type = "image/jpeg".into();
                row.size = p.file_size;
                row.width = p.width;
                row.height = p.height;
                p.file_id.clone()
            }
            Some(vaegram::types::PaidMedia::Video(v)) => {
                row.kind = "video".into();
                row.name = "paid_video.mp4".into();
                row.mime_type = "video/mp4".into();
                row.size = v.file_size;
                row.width = v.width;
                row.height = v.height;
                row.duration = v.duration as f64;
                v.file_id.clone()
            }
            _ => return None,
        },
        Media::VideoNote(m) => {
            row.kind = "round".into();
            row.name = "round.mp4".into();
            row.mime_type = m.mime_type.clone();
            row.size = m.file_size;
            row.duration = m.duration as f64;
            row.width = m.length;
            row.height = m.length;
            m.file_id.clone()
        }
        Media::Sticker(m) => {
            row.kind = "sticker".into();
            row.name = sticker_name(&m.mime_type).into();
            row.mime_type = m.mime_type.clone();
            row.size = m.file_size;
            row.width = m.width;
            row.height = m.height;
            m.file_id.clone()
        }
        _ => return None,
    };
    Some((row, file_id))
}

fn sticker_name(mime: &str) -> &'static str {
    match mime {
        "application/x-tgsticker" => "sticker.tgs",
        "video/webm" => "sticker.webm",
        _ => "sticker.webp",
    }
}

fn validate_item(item: &MediaCatalogItem) -> Result<(), String> {
    if !matches!(item.kind.as_str(), "sticker" | "animation")
        || item.id.is_empty()
        || item.id.len() > 128
        || item.file_id.is_empty()
        || item.file_id.len() > 4096
        || !item
            .file_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid Telegram catalog item.".into());
    }
    Ok(())
}

async fn persist_catalog(
    pool: &SqlitePool,
    account: &str,
    item: &MediaCatalogItem,
    source: &str,
    query: &str,
) -> Result<(), String> {
    let json = serde_json::to_string(item).map_err(|_| "Unable to encode catalog metadata.")?;
    sqlx::query("INSERT INTO media_catalog(account_id,id,kind,item,source,query) VALUES(?,?,?,?,?,?)
        ON CONFLICT(account_id,id) DO UPDATE SET kind=excluded.kind,item=excluded.item,source=excluded.source,query=excluded.query")
        .bind(account).bind(&item.id).bind(&item.kind).bind(json).bind(source).bind(query).execute(pool).await.map_err(db_error)?;
    Ok(())
}

async fn set_favorite(
    pool: &SqlitePool,
    account: &str,
    id: &str,
    favorite: bool,
) -> Result<(), String> {
    let result = sqlx::query("UPDATE media_catalog SET favorite=? WHERE account_id=? AND id=?")
        .bind(favorite)
        .bind(account)
        .bind(id)
        .execute(pool)
        .await
        .map_err(db_error)?;
    if result.rows_affected() == 0 {
        return Err("Choose an item from this account's Telegram catalog first.".into());
    }
    Ok(())
}

async fn favorite_items(
    pool: &SqlitePool,
    account: &str,
    kind: &str,
) -> Result<Vec<MediaCatalogItem>, String> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT item FROM media_catalog WHERE account_id=? AND kind=? AND favorite=1 ORDER BY chosen_at DESC,id")
        .bind(account).bind(kind).fetch_all(pool).await.map_err(db_error)?;
    rows.into_iter()
        .map(|json| {
            serde_json::from_str(&json).map_err(|_| "Invalid encrypted catalog metadata.".into())
        })
        .collect()
}

impl TelegramState {
    async fn library_client(&self, account: &str) -> Result<vaegram::Client, String> {
        self.require_cached_account(account).await?;
        self.sync_client(account)
            .await
            .map_err(|e| e.message.to_owned())
    }

    async fn save_message_media(
        &self,
        item: &MessageMedia,
        file_id: &str,
        observed: i64,
        date: i64,
    ) -> Result<(), String> {
        let _gate = self.local_data_gate.lock().await;
        let mut tx = self.local_pool.begin().await.map_err(db_error)?;
        sqlx::query("UPDATE conversation_state SET revision=revision WHERE account_id=?")
            .bind(&item.account_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        if !media_snapshot_allowed(
            &mut tx,
            &item.account_id,
            &item.chat_id,
            item.message_id,
            observed,
            None,
        )
        .await?
        {
            return Err("Media history changed while loading; reload the message.".into());
        }
        if !crate::local_data::retention::allows_persistence(
            &mut tx,
            &item.account_id,
            date,
            crate::local_data::now(),
        )
        .await?
        {
            if item.asset_id.is_some() {
                return Err("Media is older than the account's local retention policy.".into());
            }
            return Ok(());
        }
        let json = serde_json::to_string(item).map_err(|_| "Unable to encode media metadata.")?;
        sqlx::query("INSERT INTO message_media(account_id,chat_id,message_id,metadata,asset_id,file_id,accessed_at) VALUES(?,?,?,?,?,?,?)
            ON CONFLICT(account_id,chat_id,message_id) DO UPDATE SET metadata=excluded.metadata,asset_id=excluded.asset_id,file_id=excluded.file_id,accessed_at=excluded.accessed_at")
            .bind(&item.account_id).bind(&item.chat_id).bind(item.message_id).bind(json).bind(&item.asset_id).bind(file_id)
            .bind(crate::local_data::now()).execute(&mut *tx).await.map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(())
    }

    async fn cached_media_metadata(
        &self,
        account: &str,
        chat: &str,
        id: i32,
    ) -> Result<Option<MessageMedia>, String> {
        self.require_cached_account(account).await?;
        validate_cursor(Some(id))?;
        validate_chat_id(chat).map_err(|e| e.message)?;
        let observed = self.library_snapshot(account).await?;
        self.cached_message_media(account, chat, id, observed).await
    }

    async fn cached_message_media(
        &self,
        account: &str,
        chat: &str,
        id: i32,
        observed: i64,
    ) -> Result<Option<MessageMedia>, String> {
        let _gate = self.local_data_gate.lock().await;
        let mut tx = self.local_pool.begin().await.map_err(db_error)?;
        if !media_snapshot_allowed(&mut tx, account, chat, id, observed, None).await? {
            return Ok(None);
        }
        let json: Option<String> = sqlx::query_scalar(
            "SELECT metadata FROM message_media WHERE account_id=? AND chat_id=? AND message_id=?",
        )
        .bind(account)
        .bind(chat)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        let mut item: Option<MessageMedia> = json
            .map(|json| {
                serde_json::from_str(&json)
                    .map_err(|_| "Invalid encrypted media metadata.".to_string())
            })
            .transpose()?;
        if let Some(item) = &mut item {
            if let Some(asset) = &item.asset_id {
                if self.media_asset(account, asset).await.is_err() {
                    item.asset_id = None;
                }
            }
        }
        Ok(item)
    }

    async fn fresh_media_message(
        &self,
        account: &str,
        chat: &str,
        id: i32,
    ) -> Result<Option<Message>, super::ApiError> {
        validate_cursor(Some(id)).map_err(|_| {
            super::ApiError::new("invalid_message_id", "Message ID must be positive.")
        })?;
        let chat_id = validate_chat_id(chat)?;
        self.require_cached_account(account)
            .await
            .map_err(|_| super::ApiError::unauthorized())?;
        let client = self.sync_client(account).await?;
        Ok(client
            .get_messages(chat_id, &[id])
            .await
            .map_err(|error| super::map_error(&error))?
            .into_iter()
            .next()
            .flatten())
    }

    async fn message_media_metadata(
        &self,
        account: &str,
        chat: &str,
        id: i32,
    ) -> Result<Option<MessageMedia>, String> {
        self.require_cached_account(account).await?;
        validate_cursor(Some(id))?;
        validate_chat_id(chat).map_err(|e| e.message)?;
        let observed = self.library_snapshot(account).await?;
        let message = match self.fresh_media_message(account, chat, id).await {
            Ok(message) => message,
            Err(error) if network_cache_fallback(error.code) => {
                return self
                    .cached_message_media(account, chat, id, observed)
                    .await?
                    .map(Some)
                    .ok_or_else(|| error.message.to_owned())
            }
            Err(error) => return Err(error.message.to_owned()),
        };
        let Some(message) = message else {
            sqlx::query(
                "DELETE FROM message_media WHERE account_id=? AND chat_id=? AND message_id=?",
            )
            .bind(account)
            .bind(chat)
            .bind(id)
            .execute(&self.local_pool)
            .await
            .map_err(db_error)?;
            return Ok(None);
        };
        let Some((mut item, file_id)) = project_media(account, &message) else {
            self.forget_message_metadata(account, chat, id).await?;
            return Ok(None);
        };
        if message.ttl_seconds().is_none() {
            item.asset_id = cached_asset_id(&self.local_pool, account, chat, id, &file_id).await?;
            if let Some(asset_id) = &item.asset_id {
                if self.media_asset(account, asset_id).await.is_err() {
                    item.asset_id = None;
                } else if item.protected {
                    self.media_mark_protected(account, asset_id).await?;
                }
            }
            self.save_message_media(&item, &file_id, observed, message.date as i64)
                .await?;
        } else {
            self.check_media_snapshot(account, chat, id, observed)
                .await?;
            self.forget_message_metadata(account, chat, id).await?;
        }
        Ok(Some(item))
    }

    async fn import_library_file(
        &self,
        account: &str,
        file_id: &str,
        name: &str,
        mime: &str,
        kind: &str,
        automatic: bool,
    ) -> Result<MediaAsset, String> {
        let client = self.library_client(account).await?;
        let (sender, receiver) = tokio::sync::mpsc::channel(2);
        let producer = async {
            let mut stream = client
                .download_media(file_id)
                .limit(DOWNLOAD_CAP as u64 + 1)
                .stream();
            let mut received = 0;
            loop {
                let chunk = match stream.next().await {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(error) => {
                        let _ = sender.send(Err(sdk_error(error))).await;
                        break;
                    }
                };
                match received_size(received, chunk.len(), DOWNLOAD_CAP) {
                    Err(error) => {
                        let _ = sender.send(Err(error)).await;
                        break;
                    }
                    Ok(size) => received = size,
                }
                if automatic {
                    match self
                        .media_auto_download_allowed(account, kind, received as i64)
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            let _ = sender
                                .send(Err(
                                    "Actual download exceeds automatic media or network policy."
                                        .into(),
                                ))
                                .await;
                            break;
                        }
                        Err(error) => {
                            let _ = sender.send(Err(error)).await;
                            break;
                        }
                    }
                }
                if sender.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
            drop(sender);
        };
        let importer = self.media_import_stream(account, name, mime, kind, receiver);
        tokio::pin!(producer, importer);
        tokio::select! {
            result = &mut importer => result,
            _ = &mut producer => importer.await,
        }
    }

    async fn cache_message(
        &self,
        account: &str,
        chat: &str,
        id: i32,
        automatic: bool,
    ) -> Result<MediaAsset, String> {
        let observed = self.library_snapshot(account).await?;
        let message = match self.fresh_media_message(account, chat, id).await {
            Ok(Some(message)) => message,
            Ok(None) => {
                self.forget_message_metadata(account, chat, id).await?;
                return Err("Message is no longer available.".into());
            }
            Err(error) if network_cache_fallback(error.code) => {
                return self
                    .cached_display_media(account, chat, id, observed)
                    .await?
                    .ok_or_else(|| error.message.to_owned());
            }
            Err(error) => return Err(error.message.to_owned()),
        };
        durable_permission(message.ttl_seconds())?;
        let (mut item, file_id) =
            project_media(account, &message).ok_or("Message has no downloadable media.")?;
        if let Some(asset_id) =
            cached_asset_id(&self.local_pool, account, chat, id, &file_id).await?
        {
            if let Ok(mut asset) = self.media_asset(account, &asset_id).await {
                if item.protected {
                    self.media_mark_protected(account, &asset.id).await?;
                    asset.protected = true;
                }
                item.asset_id = Some(asset.id.clone());
                self.save_message_media(&item, &file_id, observed, message.date as i64)
                    .await?;
                return Ok(asset);
            }
        }
        if automatic
            && !self
                .media_auto_download_allowed(account, &item.kind, item.size)
                .await?
        {
            return Err("Automatic download is disabled by media or network policy.".into());
        }
        if item.size < 0 || item.size as u64 > DOWNLOAD_CAP as u64 {
            return Err("Media exceeds the 2 GiB cache limit.".into());
        }
        let mut asset = self
            .import_library_file(
                account,
                &file_id,
                &item.name,
                &item.mime_type,
                &item.kind,
                automatic,
            )
            .await?;
        let finalized = async {
            self.library_dimensions(&mut asset, item.width, item.height, item.duration)
                .await?;
            if item.protected {
                self.media_mark_protected(account, &asset.id).await?;
                asset.protected = true;
            }
            item.asset_id = Some(asset.id.clone());
            item.size = asset.size;
            self.save_message_media(&item, &file_id, observed, message.date as i64)
                .await
        }
        .await;
        if let Err(error) = finalized {
            self.media_discard(account, &asset.id).await?;
            return Err(error);
        }
        Ok(asset)
    }

    async fn gallery(
        &self,
        account: &str,
        chat: &str,
        filter: &str,
        before: Option<i32>,
    ) -> Result<MediaGallery, String> {
        validate_cursor(before)?;
        let _ = gallery_filter(filter)?;
        let chat_id = validate_chat_id(chat).map_err(|e| e.message)?;
        let observed = self.library_snapshot(account).await?;
        let client = self.library_client(account).await?;
        let peer = client.resolve_peer(chat_id).await.map_err(sdk_error)?;
        let mut cursor = before.unwrap_or(0);
        let mut items = Vec::with_capacity(PAGE_SIZE + 1);
        loop {
            let result = client
                .invoke(&functions::messages::Search {
                    peer: peer.clone(),
                    q: String::new(),
                    from_id: None,
                    saved_peer_id: None,
                    saved_reaction: None,
                    top_msg_id: None,
                    filter: gallery_filter(filter)?,
                    min_date: 0,
                    max_date: 0,
                    offset_id: cursor,
                    add_offset: 0,
                    limit: PAGE_SIZE as i32,
                    max_id: before.unwrap_or(0),
                    min_id: 0,
                    hash: 0,
                })
                .await
                .map_err(sdk_error)?;
            let raw = match result {
                base::messages::Messages::Messages(m) => m.messages,
                base::messages::Messages::MessagesSlice(m) => m.messages,
                base::messages::Messages::ChannelMessages(m) => m.messages,
                base::messages::Messages::MessagesNotModified(_) => Vec::new(),
            };
            let mut ids: Vec<i32> = raw
                .iter()
                .filter_map(|m| match m {
                    base::Message::Message(m) => Some(m.id),
                    base::Message::MessageService(m) => Some(m.id),
                    _ => None,
                })
                .filter(|&id| id > 0 && (cursor == 0 || id < cursor))
                .collect();
            ids.sort_unstable_by(|a, b| b.cmp(a));
            ids.dedup();
            let Some(&last) = ids.last() else {
                break;
            };
            let messages = client
                .get_messages(chat_id, &ids)
                .await
                .map_err(sdk_error)?;
            for message in messages.into_iter().flatten() {
                if let Some((mut item, file_id)) = project_media(account, &message) {
                    if !matches_filter(filter, &item.kind) {
                        continue;
                    }
                    if message.ttl_seconds().is_none() {
                        item.asset_id = cached_asset_id(
                            &self.local_pool,
                            account,
                            chat,
                            item.message_id,
                            &file_id,
                        )
                        .await?;
                        if let Some(asset) = &item.asset_id {
                            if self.media_asset(account, asset).await.is_err() {
                                item.asset_id = None;
                            } else if item.protected {
                                self.media_mark_protected(account, asset).await?;
                            }
                        }
                        self.save_message_media(&item, &file_id, observed, message.date as i64)
                            .await?;
                    } else {
                        self.check_media_snapshot(account, chat, item.message_id, observed)
                            .await?;
                    }
                    items.push(item);
                    if items.len() > PAGE_SIZE {
                        break;
                    }
                }
            }
            if items.len() > PAGE_SIZE {
                break;
            }
            cursor = last;
            if raw.len() < PAGE_SIZE {
                break;
            }
        }
        let has_more = items.len() > PAGE_SIZE;
        items.truncate(PAGE_SIZE);
        let next_before_id = if has_more {
            items.last().map(|m| m.message_id)
        } else {
            None
        };
        Ok(MediaGallery {
            items,
            next_before_id,
            has_more,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gallery_rejects_invalid_filters_and_cursors() {
        assert!(gallery_filter("url").is_err());
        assert!(validate_cursor(Some(0)).is_err());
        assert!(validate_cursor(Some(-1)).is_err());
        assert!(validate_cursor(Some(42)).is_ok());
        assert!(matches!(
            gallery_filter("photo").unwrap(),
            base::MessagesFilter::InputMessagesFilterPhotos
        ));
    }

    #[test]
    fn byte_limit_counts_received_bytes_without_overflow() {
        assert_eq!(received_size(4, 6, 10).unwrap(), 10);
        assert!(received_size(4, 7, 10).is_err());
        assert!(received_size(usize::MAX, 1, usize::MAX).is_err());
    }

    #[test]
    fn self_destructing_messages_are_never_durably_cached() {
        assert!(durable_permission(Some(1)).is_err());
        assert!(durable_permission(Some(0)).is_err());
        assert!(durable_permission(None).is_ok());
    }

    #[test]
    fn catalog_input_never_accepts_urls_or_cross_kind_items() {
        let mut item = fixture();
        assert!(validate_item(&item).is_ok());
        item.file_id = "https://example.com/a.webp".into();
        assert!(validate_item(&item).is_err());
        item = fixture();
        item.kind = "document".into();
        assert!(validate_item(&item).is_err());
    }

    #[test]
    fn remote_names_cannot_become_paths() {
        assert_eq!(safe_name(Some("../../a\\b.webp"), "sticker.webp"), "b.webp");
        assert_eq!(safe_name(Some(".."), "file.bin"), "file.bin");
        let unicode = "界".repeat(180);
        let name = safe_name(Some(&unicode), "file.bin");
        assert!(name.len() <= 180);
        assert!(name.chars().all(|c| c == '界'));
    }

    fn fixture() -> MediaCatalogItem {
        MediaCatalogItem {
            id: "1".into(),
            name: "Sticker".into(),
            emoji: String::new(),
            kind: "sticker".into(),
            mime_type: "image/webp".into(),
            file_id: "encoded_file_id".into(),
            asset_id: None,
            set_id: None,
        }
    }

    #[test]
    fn offline_display_fallback_never_masks_authorization_or_server_rejections() {
        assert!(network_cache_fallback("connection_error"));
        assert!(network_cache_fallback("timeout"));
        assert!(!network_cache_fallback("unauthorized"));
        assert!(!network_cache_fallback("chat_private"));
        assert!(!network_cache_fallback("flood_wait"));
        assert!(!network_cache_fallback("unknown_error"));
    }

    #[tokio::test]
    async fn edited_messages_never_reuse_old_file_assets() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(migrations()[0].sql)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO message_media VALUES('a','7',42,'{}','asset','original',0)")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            cached_asset_id(&pool, "a", "7", 42, "original")
                .await
                .unwrap()
                .as_deref(),
            Some("asset")
        );
        assert!(cached_asset_id(&pool, "a", "7", 42, "edited")
            .await
            .unwrap()
            .is_none());
        assert!(cached_asset_id(&pool, "b", "7", 42, "original")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn snapshots_reject_clear_and_deletion_during_download() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE local_data_settings(account_id TEXT PRIMARY KEY,invalidated_revision INTEGER,retention TEXT);
            CREATE TABLE conversation_tombstones(account_id TEXT,chat_id TEXT,id INTEGER,permanent INTEGER,revision INTEGER);
            INSERT INTO local_data_settings VALUES('a',5,'keep_all');
            INSERT INTO conversation_tombstones VALUES('a','7',42,1,6);").execute(&pool).await.unwrap();
        let mut connection = pool.acquire().await.unwrap();
        assert!(
            !media_snapshot_allowed(&mut connection, "a", "7", 43, 4, None)
                .await
                .unwrap()
        );
        assert!(
            !media_snapshot_allowed(&mut connection, "a", "7", 42, 7, None)
                .await
                .unwrap()
        );
        assert!(
            media_snapshot_allowed(&mut connection, "a", "7", 43, 7, None)
                .await
                .unwrap()
        );
        assert!(
            media_snapshot_allowed(&mut connection, "b", "7", 42, 0, None)
                .await
                .unwrap()
        );
    }

    #[test]
    fn raw_gif_metadata_produces_sdk_decodable_document_id() {
        let document = base::Document::Document(Box::new(types::Document {
            id: 7,
            access_hash: 9,
            file_reference: vec![1, 2, 3],
            date: 0,
            mime_type: "video/mp4".into(),
            size: 123,
            thumbs: None,
            video_thumbs: None,
            dc_id: 2,
            attributes: vec![
                base::DocumentAttribute::DocumentAttributeAnimated,
                base::DocumentAttribute::DocumentAttributeImageSize(
                    types::DocumentAttributeImageSize { w: 320, h: 240 },
                ),
            ],
        }));
        let resolved = gif_document(document).unwrap();
        assert_eq!(
            (resolved.width, resolved.height, resolved.size),
            (320, 240, 123)
        );
        assert_eq!(
            vaegram::enums::FileType::of(&resolved.item.file_id).unwrap(),
            vaegram::enums::FileType::Animation
        );
        assert!(vaegram::types::FileLocation::try_from(resolved.item.file_id.as_str()).is_ok());
    }

    #[tokio::test]
    async fn favorites_are_account_scoped_and_do_not_overwrite_provenance() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(migrations()[0].sql)
            .execute(&pool)
            .await
            .unwrap();
        let item = fixture();
        persist_catalog(&pool, "a", &item, "recent", "")
            .await
            .unwrap();
        set_favorite(&pool, "a", &item.id, true).await.unwrap();
        assert_eq!(
            favorite_items(&pool, "a", "sticker").await.unwrap()[0].id,
            "1"
        );
        assert!(favorite_items(&pool, "b", "sticker")
            .await
            .unwrap()
            .is_empty());
        persist_catalog(&pool, "a", &item, "search", "cat")
            .await
            .unwrap();
        assert_eq!(
            favorite_items(&pool, "a", "sticker").await.unwrap().len(),
            1
        );
        assert!(set_favorite(&pool, "b", &item.id, true).await.is_err());
    }
}

struct CatalogResolved {
    item: MediaCatalogItem,
    size: i64,
    width: i32,
    height: i32,
    duration: f64,
}

fn sticker_item(sticker: vaegram::types::Sticker) -> CatalogResolved {
    CatalogResolved {
        size: sticker.file_size,
        width: sticker.width,
        height: sticker.height,
        duration: 0.0,
        item: MediaCatalogItem {
            id: format!("sticker:{}", sticker.id),
            name: sticker_name(&sticker.mime_type).into(),
            emoji: sticker.emoji.unwrap_or_default(),
            kind: "sticker".into(),
            mime_type: sticker.mime_type,
            file_id: sticker.file_id,
            asset_id: None,
            set_id: sticker.set_name,
        },
    }
}

fn animation_item(animation: vaegram::types::Animation) -> CatalogResolved {
    CatalogResolved {
        size: animation.file_size,
        width: animation.width,
        height: animation.height,
        duration: animation.duration as f64,
        item: MediaCatalogItem {
            id: format!("animation:{}", animation.id),
            name: safe_name(animation.file_name.as_deref(), "animation.mp4"),
            emoji: String::new(),
            kind: "animation".into(),
            mime_type: animation.mime_type,
            file_id: animation.file_id,
            asset_id: None,
            set_id: None,
        },
    }
}

// vaegram 0.3.0 keeps FileId private and drops inline documents from its public result.
// Encode its documented v4/minor30 document format from the *server's* TL document only.
fn gif_document(document: base::Document) -> Option<CatalogResolved> {
    let base::Document::Document(document) = document else {
        return None;
    };
    if !document
        .attributes
        .iter()
        .any(|a| matches!(a, base::DocumentAttribute::DocumentAttributeAnimated))
    {
        return None;
    }
    let file_name = document.attributes.iter().find_map(|a| match a {
        base::DocumentAttribute::DocumentAttributeFilename(a) => Some(a.file_name.as_str()),
        _ => None,
    });
    let mut raw = Vec::new();
    let flags = (vaegram::enums::FileType::Animation as i32)
        | if document.file_reference.is_empty() {
            0
        } else {
            1 << 25
        };
    Serializable::serialize(&flags, &mut raw);
    Serializable::serialize(&document.dc_id, &mut raw);
    if !document.file_reference.is_empty() {
        Serializable::serialize(&document.file_reference, &mut raw);
    }
    Serializable::serialize(&document.id, &mut raw);
    Serializable::serialize(&document.access_hash, &mut raw);
    raw.extend_from_slice(&[30, 4]);
    let mut packed = Vec::with_capacity(raw.len());
    let mut zeros = 0u8;
    for byte in raw {
        if byte == 0 {
            zeros += 1;
            if zeros == u8::MAX {
                packed.extend_from_slice(&[0, zeros]);
                zeros = 0;
            }
        } else {
            if zeros > 0 {
                packed.extend_from_slice(&[0, zeros]);
                zeros = 0;
            }
            packed.push(byte);
        }
    }
    if zeros > 0 {
        packed.extend_from_slice(&[0, zeros]);
    }
    let file_id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(packed);
    let (mut width, mut height, mut duration) = (0, 0, 0.0);
    for attribute in &document.attributes {
        match attribute {
            base::DocumentAttribute::DocumentAttributeVideo(a) => {
                width = a.w;
                height = a.h;
                duration = a.duration;
            }
            base::DocumentAttribute::DocumentAttributeImageSize(a) => {
                width = a.w;
                height = a.h;
            }
            _ => {}
        }
    }
    Some(CatalogResolved {
        size: document.size,
        width,
        height,
        duration,
        item: MediaCatalogItem {
            id: format!("animation:{}", document.id),
            name: safe_name(file_name, "animation.mp4"),
            emoji: String::new(),
            kind: "animation".into(),
            mime_type: document.mime_type,
            file_id,
            asset_id: None,
            set_id: None,
        },
    })
}

async fn server_catalog(
    client: &vaegram::Client,
    source: &str,
    query: &str,
) -> Result<Vec<CatalogResolved>, String> {
    match source {
        "set" => Ok(client
            .get_sticker_set(query)
            .await
            .map_err(sdk_error)?
            .stickers
            .into_iter()
            .map(sticker_item)
            .collect()),
        "search" => Ok(client
            .search_stickers(query)
            .limit(100)
            .await
            .map_err(sdk_error)?
            .into_iter()
            .map(sticker_item)
            .collect()),
        "recent" => {
            let mut items = client
                .get_recent_stickers()
                .await
                .map_err(sdk_error)?
                .into_iter()
                .map(sticker_item)
                .collect::<Vec<_>>();
            items.extend(
                client
                    .get_favorite_stickers()
                    .await
                    .map_err(sdk_error)?
                    .into_iter()
                    .map(sticker_item),
            );
            Ok(items)
        }
        "saved" => Ok(client
            .get_saved_gifs()
            .await
            .map_err(sdk_error)?
            .into_iter()
            .map(animation_item)
            .collect()),
        "gif" => {
            let bot = match client.resolve_peer("gif").await.map_err(sdk_error)? {
                base::InputPeer::InputPeerUser(user) => {
                    base::InputUser::InputUser(Box::new(types::InputUser {
                        user_id: user.user_id,
                        access_hash: user.access_hash,
                    }))
                }
                _ => return Err("Telegram GIF search bot could not be resolved.".into()),
            };
            let result = client
                .invoke(&functions::messages::GetInlineBotResults {
                    bot,
                    peer: base::InputPeer::InputPeerSelf,
                    geo_point: None,
                    query: query.into(),
                    offset: String::new(),
                })
                .await
                .map_err(sdk_error)?;
            let base::messages::BotResults::BotResults(result) = result;
            // Never expose/download URL results. Only cached Telegram documents are eligible.
            Ok(result
                .results
                .into_iter()
                .filter_map(|result| match result {
                    base::BotInlineResult::BotInlineMediaResult(result) => {
                        result.document.and_then(gif_document)
                    }
                    _ => None,
                })
                .collect())
        }
        _ => Err("Unknown Telegram catalog source.".into()),
    }
}

impl TelegramState {
    async fn catalog_search(
        &self,
        account: &str,
        kind: &str,
        query: &str,
        set: Option<&str>,
        favorites: bool,
    ) -> Result<Vec<MediaCatalogItem>, String> {
        self.require_cached_account(account).await?;
        let internal_kind = match kind {
            "sticker" => "sticker",
            "gif" => "animation",
            _ => return Err("Choose sticker or gif catalog.".into()),
        };
        if query.chars().count() > 256 {
            return Err("Catalog search query is too long.".into());
        }
        if favorites {
            let items = favorite_items(&self.local_pool, account, internal_kind).await?;
            let normalized_query = query.to_lowercase();
            return Ok(items
                .into_iter()
                .filter(|item| {
                    query.is_empty()
                        || item.name.to_lowercase().contains(&normalized_query)
                        || item.emoji.contains(query)
                })
                .collect());
        }
        let client = self.library_client(account).await?;
        let (source, source_query) = if let Some(set) = set {
            if kind != "sticker"
                || set.is_empty()
                || set.len() > 128
                || !set.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err("Invalid sticker pack identifier.".into());
            }
            let name = if set.bytes().all(|b| b.is_ascii_digit()) {
                client
                    .get_installed_sticker_sets(vaegram::enums::StickerType::Regular)
                    .await
                    .map_err(sdk_error)?
                    .into_iter()
                    .find(|pack| pack.id.to_string() == set)
                    .ok_or("Sticker pack is not installed for this account.")?
                    .name
            } else {
                set.to_string()
            };
            ("set", name)
        } else if kind == "sticker" {
            (
                if query.trim().is_empty() {
                    "recent"
                } else {
                    "search"
                },
                query.to_string(),
            )
        } else {
            (
                if query.trim().is_empty() {
                    "saved"
                } else {
                    "gif"
                },
                query.to_string(),
            )
        };
        let mut items = Vec::new();
        for resolved in server_catalog(&client, source, &source_query).await? {
            if items
                .iter()
                .any(|item: &MediaCatalogItem| item.id == resolved.item.id)
            {
                continue;
            }
            persist_catalog(
                &self.local_pool,
                account,
                &resolved.item,
                source,
                &source_query,
            )
            .await?;
            items.push(resolved.item);
        }
        // Chosen GIFs/stickers are local recents; listing never mutates Telegram's saved/favorite lists.
        if set.is_none() && query.trim().is_empty() {
            let recent: Vec<String> = sqlx::query_scalar("SELECT item FROM media_catalog WHERE account_id=? AND kind=? AND chosen_at>0 ORDER BY chosen_at DESC LIMIT 100")
                .bind(account).bind(internal_kind).fetch_all(&self.local_pool).await.map_err(db_error)?;
            for json in recent.into_iter().rev() {
                let item: MediaCatalogItem =
                    serde_json::from_str(&json).map_err(|_| "Invalid encrypted recent media.")?;
                items.retain(|existing| existing.id != item.id);
                items.insert(0, item);
            }
        }
        Ok(items)
    }

    async fn resolve_catalog(
        &self,
        account: &str,
        item: &MediaCatalogItem,
    ) -> Result<CatalogResolved, String> {
        validate_item(item)?;
        let client = self.library_client(account).await?;
        let row =
            sqlx::query("SELECT item,source,query FROM media_catalog WHERE account_id=? AND id=?")
                .bind(account)
                .bind(&item.id)
                .fetch_optional(&self.local_pool)
                .await
                .map_err(db_error)?
                .ok_or("Select this media from the current account's catalog first.")?;
        let stored: MediaCatalogItem = serde_json::from_str(row.get::<&str, _>("item"))
            .map_err(|_| "Invalid encrypted catalog metadata.")?;
        if stored.kind != item.kind || stored.file_id != item.file_id {
            return Err("Catalog item changed; refresh the picker and choose it again.".into());
        }
        let source: &str = row.get("source");
        let query: &str = row.get("query");
        let resolved = server_catalog(&client, source, query)
            .await?
            .into_iter()
            .find(|r| r.item.id == item.id && r.item.kind == item.kind)
            .ok_or("Telegram no longer returns this catalog media. Refresh the picker.")?;
        persist_catalog(&self.local_pool, account, &resolved.item, source, query).await?;
        Ok(resolved)
    }

    async fn cache_catalog(
        &self,
        account: &str,
        item: &MediaCatalogItem,
        chosen: bool,
    ) -> Result<MediaAsset, String> {
        let resolved = self.resolve_catalog(account, item).await?;
        if resolved.size < 0 || resolved.size as u64 > DOWNLOAD_CAP as u64 {
            return Err("Catalog media exceeds the cache byte limit.".into());
        }
        let existing: Option<String> =
            sqlx::query_scalar("SELECT asset_id FROM media_catalog WHERE account_id=? AND id=?")
                .bind(account)
                .bind(&item.id)
                .fetch_optional(&self.local_pool)
                .await
                .map_err(db_error)?
                .flatten();
        let mut asset = if let Some(asset) = existing {
            match self.media_asset(account, &asset).await {
                Ok(asset) => asset,
                Err(_) => {
                    self.import_library_file(
                        account,
                        &resolved.item.file_id,
                        &resolved.item.name,
                        &resolved.item.mime_type,
                        &resolved.item.kind,
                        false,
                    )
                    .await?
                }
            }
        } else {
            self.import_library_file(
                account,
                &resolved.item.file_id,
                &resolved.item.name,
                &resolved.item.mime_type,
                &resolved.item.kind,
                false,
            )
            .await?
        };
        self.library_dimensions(
            &mut asset,
            resolved.width,
            resolved.height,
            resolved.duration,
        )
        .await?;
        sqlx::query("UPDATE media_catalog SET asset_id=?,chosen_at=CASE WHEN ? THEN ? ELSE chosen_at END WHERE account_id=? AND id=?")
            .bind(&asset.id).bind(chosen).bind(crate::local_data::now()).bind(account).bind(&item.id).execute(&self.local_pool).await.map_err(db_error)?;
        Ok(asset)
    }
}

#[native_host::command]
pub async fn get_message_media(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
) -> Result<Option<MessageMedia>, String> {
    state
        .message_media_metadata(&account_id, &chat_id, message_id)
        .await
}

#[native_host::command]
pub async fn get_cached_message_media(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
) -> Result<Option<MessageMedia>, String> {
    state
        .cached_media_metadata(&account_id, &chat_id, message_id)
        .await
}

#[native_host::command]
pub async fn cache_message_media(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    automatic: bool,
) -> Result<MediaAsset, String> {
    state
        .cache_message(&account_id, &chat_id, message_id, automatic)
        .await
}

#[native_host::command]
pub async fn get_media_gallery(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    filter: String,
    before_id: Option<i32>,
) -> Result<MediaGallery, String> {
    state
        .gallery(&account_id, &chat_id, &filter, before_id)
        .await
}

#[native_host::command]
pub async fn list_sticker_packs(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<StickerPack>, String> {
    let client = state.library_client(&account_id).await?;
    Ok(client
        .get_installed_sticker_sets(vaegram::enums::StickerType::Regular)
        .await
        .map_err(sdk_error)?
        .into_iter()
        .map(|pack| StickerPack {
            id: pack.id.to_string(),
            title: pack.title,
            short_name: pack.name,
        })
        .collect())
}

#[native_host::command]
pub async fn search_media_catalog(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    kind: String,
    query: String,
    set_id: Option<String>,
    favorites: bool,
) -> Result<Vec<MediaCatalogItem>, String> {
    state
        .catalog_search(&account_id, &kind, &query, set_id.as_deref(), favorites)
        .await
}

#[native_host::command]
pub async fn cache_catalog_media(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    item: MediaCatalogItem,
) -> Result<MediaAsset, String> {
    state.cache_catalog(&account_id, &item, false).await
}

#[native_host::command]
pub async fn stage_catalog_media(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    item: MediaCatalogItem,
) -> Result<MediaAsset, String> {
    state.cache_catalog(&account_id, &item, true).await
}

#[native_host::command]
pub async fn set_media_favorite(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    item: MediaCatalogItem,
    favorite: bool,
) -> Result<(), String> {
    state.require_cached_account(&account_id).await?;
    if favorite {
        state.resolve_catalog(&account_id, &item).await?;
    }
    set_favorite(&state.local_pool, &account_id, &item.id, favorite).await
}

async fn cached_asset_id(
    pool: &SqlitePool,
    account: &str,
    chat: &str,
    id: i32,
    file_id: &str,
) -> Result<Option<String>, String> {
    let value: Option<Option<String>> = sqlx::query_scalar("SELECT asset_id FROM message_media WHERE account_id=? AND chat_id=? AND message_id=? AND file_id=?")
        .bind(account).bind(chat).bind(id).bind(file_id).fetch_optional(pool).await.map_err(db_error)?;
    Ok(value.flatten())
}

impl TelegramState {
    async fn library_dimensions(
        &self,
        asset: &mut MediaAsset,
        width: i32,
        height: i32,
        duration: f64,
    ) -> Result<(), String> {
        if width < 0 || height < 0 || !duration.is_finite() || duration < 0.0 {
            return Err("Telegram returned invalid media dimensions.".into());
        }
        sqlx::query(
            "UPDATE media_assets SET width=?,height=?,duration=? WHERE account_id=? AND id=?",
        )
        .bind(width)
        .bind(height)
        .bind(duration)
        .bind(&asset.account_id)
        .bind(&asset.id)
        .execute(&self.local_pool)
        .await
        .map_err(db_error)?;
        asset.width = width;
        asset.height = height;
        asset.duration = duration;
        Ok(())
    }
}

async fn media_snapshot_allowed(
    connection: &mut sqlx::SqliteConnection,
    account: &str,
    chat: &str,
    id: i32,
    observed: i64,
    date: Option<i64>,
) -> Result<bool, String> {
    if !crate::local_data::retention::snapshot_is_current(connection, account, observed).await? {
        return Ok(false);
    }
    let non_channel = chat.parse::<i64>().is_ok_and(|id| id > -1_000_000_000_000);
    let blocked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversation_tombstones WHERE account_id=? AND id=? AND (chat_id=? OR (chat_id='' AND ?)) AND (permanent=1 OR revision>?))")
        .bind(account).bind(id).bind(chat).bind(non_channel).bind(observed).fetch_one(&mut *connection).await.map_err(db_error)?;
    if blocked {
        return Ok(false);
    }
    if let Some(date) = date {
        return crate::local_data::retention::allows_persistence(
            connection,
            account,
            date,
            crate::local_data::now(),
        )
        .await;
    }
    Ok(true)
}

impl TelegramState {
    async fn library_snapshot(&self, account: &str) -> Result<i64, String> {
        self.require_cached_account(account).await?;
        let revision: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM conversation_state WHERE account_id=?")
                .bind(account)
                .fetch_optional(&self.local_pool)
                .await
                .map_err(db_error)?;
        Ok(revision.unwrap_or(0))
    }
}

impl TelegramState {
    async fn check_media_snapshot(
        &self,
        account: &str,
        chat: &str,
        id: i32,
        observed: i64,
    ) -> Result<(), String> {
        let _gate = self.local_data_gate.lock().await;
        let mut connection = self.local_pool.acquire().await.map_err(db_error)?;
        if !media_snapshot_allowed(&mut connection, account, chat, id, observed, None).await? {
            return Err("Media history changed while loading; reload the message.".into());
        }
        Ok(())
    }

    async fn forget_message_metadata(
        &self,
        account: &str,
        chat: &str,
        id: i32,
    ) -> Result<(), String> {
        let _gate = self.local_data_gate.lock().await;
        sqlx::query("DELETE FROM message_media WHERE account_id=? AND chat_id=? AND message_id=?")
            .bind(account)
            .bind(chat)
            .bind(id)
            .execute(&self.local_pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

fn network_cache_fallback(code: &str) -> bool {
    matches!(code, "connection_error" | "timeout")
}

impl TelegramState {
    async fn cached_display_media(
        &self,
        account: &str,
        chat: &str,
        id: i32,
        observed: i64,
    ) -> Result<Option<MediaAsset>, String> {
        let Some(metadata) = self
            .cached_message_media(account, chat, id, observed)
            .await?
        else {
            return Ok(None);
        };
        let Some(asset_id) = metadata.asset_id else {
            return Ok(None);
        };
        let mut asset = self.media_asset(account, &asset_id).await?;
        if metadata.protected || asset.protected {
            self.media_mark_protected(account, &asset.id).await?;
            asset.protected = true;
        }
        self.check_media_snapshot(account, chat, id, observed)
            .await?;
        Ok(Some(asset))
    }
}
