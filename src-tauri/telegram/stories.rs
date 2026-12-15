use std::collections::HashMap;

use serde::Serialize;
use vaegram::types::{InputStoryContent, Media};

use super::media_store::MediaAsset;
use super::{chat_title, map_error, TelegramState};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryItemView {
    pub chat_id: String,
    pub story_id: i32,
    pub caption: String,
    pub date: i64,
    pub kind: String,
    pub outgoing: bool,
    pub pinned: bool,
    pub areas: Vec<StoryAreaView>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryAreaView {
    pub label: String,
    pub url: String,
}

fn area_views(story: &vaegram::types::Story) -> Vec<StoryAreaView> {
    use vaegram::types::StoryAreaType;
    story
        .media_areas
        .iter()
        .filter_map(|area| match &area.kind {
            StoryAreaType::Link { url, .. } => Some(StoryAreaView {
                label: "Open link".to_owned(),
                url: url.clone(),
            }),
            StoryAreaType::Location {
                latitude,
                longitude,
                address,
                ..
            } => {
                let label = address
                    .as_ref()
                    .and_then(|a| a.city.clone())
                    .unwrap_or_else(|| "📍 Location".to_owned());
                Some(StoryAreaView {
                    label,
                    url: format!("https://www.google.com/maps?q={latitude:.6},{longitude:.6}"),
                })
            }
            _ => None,
        })
        .collect()
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryGroupView {
    pub chat_id: String,
    pub title: String,
    pub own: bool,
    pub stories: Vec<StoryItemView>,
}

fn story_kind(media: Option<&Media>) -> &'static str {
    match media {
        Some(Media::Photo(_)) => "photo",
        Some(Media::Video(_)) => "video",
        Some(Media::Animation(_)) => "animation",
        _ => "media",
    }
}

fn item_view(story: &vaegram::types::Story) -> StoryItemView {
    StoryItemView {
        chat_id: story.chat.id.to_string(),
        story_id: story.id,
        caption: story.caption.clone().unwrap_or_default(),
        date: i64::from(story.date),
        kind: story_kind(story.media.as_ref()).to_owned(),
        outgoing: story.outgoing,
        pinned: story.is_pinned,
        areas: area_views(story),
    }
}

impl TelegramState {
    pub async fn list_story_groups(
        &self,
        account: &str,
    ) -> Result<Vec<StoryGroupView>, super::ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| super::ApiError::unauthorized())?;
        let client = self.sync_client(account).await?;
        let stories = client
            .get_all_stories(false)
            .await
            .map_err(|error| map_error(&error))?;
        let mut groups: Vec<StoryGroupView> = Vec::new();
        let mut positions: HashMap<String, usize> = HashMap::new();
        for story in &stories {
            let chat_id = story.chat.id.to_string();
            let index = *positions.entry(chat_id.clone()).or_insert_with(|| {
                groups.push(StoryGroupView {
                    chat_id: chat_id.clone(),
                    title: chat_title(&story.chat).unwrap_or_else(|| chat_id.clone()),
                    own: false,
                    stories: Vec::new(),
                });
                groups.len() - 1
            });
            if story.outgoing {
                groups[index].own = true;
            }
            groups[index].stories.push(item_view(story));
        }
        Ok(groups)
    }

    pub async fn chat_stories(
        &self,
        account: &str,
        chat_id: &str,
    ) -> Result<Vec<StoryItemView>, super::ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| super::ApiError::unauthorized())?;
        let chat_id = super::validate_chat_id(chat_id)?;
        let client = self.sync_client(account).await?;
        let stories = client
            .get_chat_stories(chat_id)
            .await
            .map_err(|error| map_error(&error))?;
        Ok(stories.iter().map(item_view).collect())
    }

    pub async fn story_asset(
        &self,
        account: &str,
        chat_id: &str,
        story_id: i32,
    ) -> Result<MediaAsset, String> {
        self.require_cached_account(account)
            .await
            .map_err(|_| "Sign in to that saved account first.".to_owned())?;
        let chat_id = super::validate_chat_id(chat_id).map_err(|error| error.message.to_owned())?;
        if story_id <= 0 {
            return Err("Select a valid story.".into());
        }
        let client = self
            .sync_client(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        let stories = client
            .get_stories(chat_id, &[story_id])
            .await
            .map_err(|error| map_error(&error).message.to_owned())?;
        let story = stories
            .into_iter()
            .next()
            .ok_or_else(|| "This story is no longer available.".to_owned())?;
        let (file_id, kind, name, mime) = match story.media.as_ref() {
            Some(Media::Photo(photo)) => {
                (photo.file_id.clone(), "photo", "story.jpg", "image/jpeg")
            }
            Some(Media::Video(video)) => (video.file_id.clone(), "video", "story.mp4", "video/mp4"),
            Some(Media::Animation(animation)) => (
                animation.file_id.clone(),
                "animation",
                "story.mp4",
                "video/mp4",
            ),
            _ => return Err("This story has no shareable media.".into()),
        };
        const CAP: u64 = 2 * 1024 * 1024 * 1024;
        let (sender, receiver) = tokio::sync::mpsc::channel(2);
        let producer_client = client.clone();
        let producer = async move {
            let client = producer_client;
            let mut stream = client
                .download_media(file_id.as_str())
                .limit(CAP + 1)
                .stream();
            let mut received = 0u64;
            loop {
                match stream.next().await {
                    Ok(Some(chunk)) => {
                        received = received.saturating_add(chunk.len() as u64);
                        if received > CAP {
                            let _ = sender
                                .send(Err("Story media exceeds the download limit.".into()))
                                .await;
                            break;
                        }
                        if sender.send(Ok(chunk)).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        let _ = sender
                            .send(Err("Story media could not be downloaded.".into()))
                            .await;
                        break;
                    }
                }
            }
            drop(sender);
        };
        let importer = self.media_import_stream(account, name, mime, kind, receiver);
        tokio::pin!(producer, importer);
        let asset = tokio::select! {
            result = &mut importer => result,
            _ = &mut producer => importer.await,
        }?;
        let ghost = super::privacy::ghost_for(&self.local_pool, account).await;
        let exempt =
            super::privacy::chat_ghost_exempt(&self.local_pool, account, &chat_id.to_string())
                .await;
        if !(ghost.dont_read_stories && !exempt) {
            if let Err(error) = client.view_stories(chat_id, &[story_id]).await {
                eprintln!("[stories] marking viewed: {error}");
            }
        }
        Ok(asset)
    }

    pub async fn send_story(
        &self,
        account: &str,
        path: &str,
        is_video: bool,
        duration: f64,
        caption: &str,
    ) -> Result<StoryItemView, super::ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| super::ApiError::unauthorized())?;
        let client = self.sync_client(account).await?;
        let content = if is_video {
            InputStoryContent::video(path, duration.max(0.0))
        } else {
            InputStoryContent::photo(path)
        };
        let story = client
            .send_story("me", content)
            .caption(caption.to_owned())
            .await
            .map_err(|error| map_error(&error))?;
        Ok(item_view(&story))
    }

    pub async fn set_story_reaction(
        &self,
        account: &str,
        chat_id: &str,
        story_id: i32,
        emoji: &str,
    ) -> Result<(), super::ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| super::ApiError::unauthorized())?;
        let chat_id = super::validate_chat_id(chat_id)?;
        let client = self.sync_client(account).await?;
        client
            .send_story_reaction(chat_id, story_id)
            .reaction(emoji)
            .await
            .map_err(|error| map_error(&error))
    }

    pub async fn pin_story(
        &self,
        account: &str,
        chat_id: &str,
        story_id: i32,
        pinned: bool,
    ) -> Result<(), super::ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| super::ApiError::unauthorized())?;
        let chat_id = super::validate_chat_id(chat_id)?;
        let client = self.sync_client(account).await?;
        let result = if pinned {
            client.pin_chat_stories(chat_id, &[story_id]).await
        } else {
            client.unpin_chat_stories(chat_id, &[story_id]).await
        };
        result.map(|_| ()).map_err(|error| map_error(&error))
    }
}
