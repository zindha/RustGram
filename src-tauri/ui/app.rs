slint::include_modules!();

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rustgram::telegram::cache::{ConversationMessage, MessagePage};
use std::time::{SystemTime, UNIX_EPOCH};

use super::appearance::{apply_appearance, locale_is_rtl};
use super::deep_link::{parse_deep_link, DeepLink};
use super::handlers::{self, UiContext};
use super::media_thumb::{
    cached_media_preview, decode_image, has_previewable_media, media_info_for, thumb_to_image,
    MediaMeta, MediaThumb, THUMB_MAX,
};
use super::platform::{app_dirs, register_script_fallbacks, windows_idle_seconds};
use super::playback::{
    ffmpeg_missing, first_frame_png, fmt_time, probe_duration, probe_media, remove_quiet,
    stop_playback, transcode_to_wav, AudioSession, PlaybackState, SharedEngine, SharedPlayback,
    SharedRecorder, VideoSession,
};
use super::tray::{tray_set_tooltip, tray_start, CLOSE_TO_TRAY};
use animato::{Easing, Tween, Update};
use rustgram::local_data;
use rustgram::telegram::media_store::stage_media;
use rustgram::telegram::uploads::queue_media;
use rustgram::telegram::{
    ApiError, LoginRequest, LoginResponse, LoginStatus, SecretString, TelegramState,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};

pub(crate) fn start_reveal(ui: slint::Weak<AppWindow>) {
    std::thread::spawn(move || {
        let mut tween = Tween::new(0.0_f32, 1.0)
            .duration(0.45)
            .easing(Easing::EaseOutCubic)
            .build();
        loop {
            tween.update(1.0 / 60.0);
            let value = tween.value().clamp(0.0, 1.0);
            let ui = ui.clone();
            if slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_reveal(value);
                }
            })
            .is_err()
            {
                break;
            }
            if tween.is_complete() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    });
}

pub(crate) fn media_kind(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "heic" => "photo",
        "mp4" | "mov" | "mkv" | "webm" | "avi" => "video",
        "mp3" | "m4a" | "wav" | "ogg" | "flac" | "opus" => "audio",
        _ => "document",
    }
}

pub(crate) fn initials(title: &str) -> String {
    title
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

fn kind_subtitle(kind: &str) -> String {
    match kind {
        "private" | "user" => "Last seen recently".to_owned(),
        "bot" => "Bot".to_owned(),
        "group" | "supergroup" => "Group chat".to_owned(),
        "channel" => "Channel".to_owned(),
        _ => "Telegram".to_owned(),
    }
}

// Chat ids are cached as decimal peer ids and may arrive as either form.
fn chat_matches(current: &str, chat_id: i64) -> bool {
    current == chat_id.to_string()
        || current
            .parse::<i64>()
            .map(|value| value == chat_id)
            .unwrap_or(false)
}

pub(crate) fn chat_time(date: i64) -> String {
    chrono::DateTime::from_timestamp(date, 0)
        .map(|value| value.format("%H:%M").to_string())
        .unwrap_or_default()
}

pub(crate) fn avatar_tint(index: usize) -> slint::Color {
    const TINTS: [(u8, u8, u8); 8] = [
        (37, 99, 235),
        (13, 148, 136),
        (219, 39, 119),
        (147, 51, 234),
        (234, 88, 12),
        (8, 145, 178),
        (79, 70, 229),
        (5, 150, 105),
    ];
    let (red, green, blue) = TINTS[index % TINTS.len()];
    slint::Color::from_rgb_u8(red, green, blue)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewToken {
    pub(crate) account: String,
    pub(crate) chat: String,
    pub(crate) generation: u64,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct ComposerState {
    pub(crate) text: String,
    pub(crate) mode: i32,
    pub(crate) target: i32,
    pub(crate) target_text: String,
    pub(crate) target_outgoing: bool,
    pub(crate) preview: String,
    pub(crate) attachments: Vec<(String, String, String)>,
}

#[derive(Default)]
pub(crate) struct HistoryWindow {
    pub(crate) messages: BTreeMap<i32, ConversationMessage>,
    pub(crate) revision: i64,
    pub(crate) next_before: Option<i32>,
    pub(crate) has_more: bool,
    pub(crate) server_initialized: bool,
}

impl HistoryWindow {
    // A cache window is authoritative only for its covered range. Keep older
    // pages if a live refresh started before an older-page request completed.
    pub(crate) fn apply(&mut self, page: MessagePage, older: bool) -> bool {
        if page.revision < self.revision {
            return false;
        }
        self.revision = page.revision;
        let server_page = page.source == rustgram::telegram::cache::PageSource::Server;
        let first_server_page = server_page && !self.server_initialized;
        let lower = page.messages.first().map(|message| message.id).unwrap_or(0);
        if first_server_page && !older {
            // The offline cache may be arbitrarily far behind Telegram. Do not
            // keep its cursor and skip the gap between cached and fresh history.
            self.messages.clear();
        }
        if !older {
            self.messages.retain(|id, _| *id < lower);
        }
        for id in page.deleted_ids {
            self.messages.remove(&id);
        }
        for message in page.messages {
            self.messages.insert(message.id, message);
        }
        if server_page {
            if older || first_server_page || page.next_before_id <= self.next_before {
                // Empty older pages exhaust the cursor, but retain its boundary.
                if page.next_before_id.is_some() {
                    self.next_before = page.next_before_id;
                }
                self.has_more = page.has_more;
            }
            self.server_initialized = true;
        } else if !self.server_initialized {
            self.next_before = page.next_before_id;
            // A cache page cannot prove that remote history is exhausted.
            self.has_more = true;
        }
        true
    }
}

#[derive(Default)]
pub(crate) struct ActiveChat {
    pub(crate) account: Option<String>,
    pub(crate) chat: Option<String>,
    pub(crate) attachments: Vec<(String, String, String)>,
    pub(crate) client_sequence: u64,
    pub(crate) generation: u64,
    pub(crate) read_outbox_max: i32,
    pub(crate) draft_loaded: bool,
    pub(crate) outbox_revision: u64,
    pub(crate) previews: HashMap<i32, MediaThumb>,
    pub(crate) media_info: HashMap<i32, MediaMeta>,
    pub(crate) playback: SharedPlayback,
    pub(crate) playback_engine: SharedEngine,
    pub(crate) history: HistoryWindow,
    pub(crate) drafts: HashMap<(String, String), ComposerState>,
    pub(crate) sending: HashSet<(String, String)>,
    // Poll selections made in this session, keyed by message id. The cached
    // poll payload carries no "chosen" state, so votes live here until reload.
    pub(crate) poll_choices: HashMap<i32, Vec<i32>>,
    pub(crate) pinned_ids: HashSet<i32>,
    // Media-bearing message ids in the open history, for viewer navigation.
    pub(crate) viewer_ids: Vec<i32>,
    pub(crate) viewer_pos: usize,
    pub(crate) viewer_asset: Option<String>,
    pub(crate) story_chat: Option<String>,
    pub(crate) story_title: String,
    pub(crate) story_ids: Vec<i32>,
    pub(crate) story_items: Vec<rustgram::telegram::stories::StoryItemView>,
    pub(crate) story_pos: usize,
    pub(crate) story_generation: u64,
    pub(crate) bookmarks: HashSet<(String, i32)>,
    pub(crate) msg_bulk: HashSet<i32>,
    pub(crate) msg_bulk_mode: bool,
    pub(crate) translations: HashMap<i32, String>,
    pub(crate) auto_translate: bool,
    pub(crate) auto_lang: String,
    pub(crate) translation_generation: u64,
    pub(crate) inline_query_id: i64,
    pub(crate) inline_results: Vec<(String, String)>,
    pub(crate) gifts: Vec<rustgram::telegram::messaging::GiftView>,
    pub(crate) miniapp_bot: i64,
    pub(crate) miniapp_query: Option<i64>,
    pub(crate) miniapp_prolonged_at: Option<std::time::Instant>,
    pub(crate) story_video: Option<Box<VideoSession>>,
}

impl ActiveChat {
    pub(crate) fn token(&self) -> Option<ViewToken> {
        Some(ViewToken {
            account: self.account.clone()?,
            chat: self.chat.clone()?,
            generation: self.generation,
        })
    }

    pub(crate) fn matches(&self, token: &ViewToken) -> bool {
        self.token().as_ref() == Some(token)
    }

    pub(crate) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.read_outbox_max = 0;
        self.draft_loaded = false;
        self.previews.clear();
        self.media_info.clear();
        self.history = HistoryWindow::default();
        self.attachments.clear();
        self.poll_choices.clear();
        self.pinned_ids.clear();
        self.viewer_ids.clear();
        self.viewer_pos = 0;
        self.viewer_asset = None;
        self.story_chat = None;
        self.story_generation = self.story_generation.wrapping_add(1);
        self.story_title.clear();
        self.story_ids.clear();
        self.story_items.clear();
        self.story_pos = 0;
        if let Some(mut session) = self.story_video.take() {
            stop_story_video(&mut session);
        }
        self.msg_bulk.clear();
        self.msg_bulk_mode = false;
        self.translations.clear();
        self.auto_translate = false;
        self.auto_lang.clear();
        self.miniapp_bot = 0;
        self.miniapp_query = None;
        self.miniapp_prolonged_at = None;
    }

    pub(crate) fn translating(&self, token: &ViewToken, generation: u64) -> bool {
        self.matches(token) && self.auto_translate && self.translation_generation == generation
    }

    pub(crate) fn next_story_request(&mut self) -> u64 {
        self.story_generation = self.story_generation.wrapping_add(1);
        self.story_generation
    }

    pub(crate) fn story_matches(
        &self,
        generation: u64,
        account: &str,
        chat: &str,
        id: i32,
    ) -> bool {
        self.story_generation == generation
            && self.account.as_deref() == Some(account)
            && self.story_chat.as_deref() == Some(chat)
            && self.story_ids.get(self.story_pos) == Some(&id)
    }

    pub(crate) fn finish_send(
        &mut self,
        key: &(String, String),
        submitted: &ComposerState,
        accepted: bool,
    ) {
        self.sending.remove(key);
        if accepted && self.drafts.get(key) == Some(submitted) {
            self.drafts.remove(key);
        }
    }
}

pub(crate) type SharedActiveChat = Arc<Mutex<ActiveChat>>;

pub(crate) fn composer(ui: &AppWindow, active: &ActiveChat) -> ComposerState {
    ComposerState {
        text: ui.get_draft().to_string(),
        mode: ui.get_compose_mode(),
        target: ui.get_selected_message(),
        target_text: ui.get_selected_message_text().to_string(),
        target_outgoing: ui.get_selected_message_outgoing(),
        preview: ui.get_reply_preview().to_string(),
        attachments: active.attachments.clone(),
    }
}

pub(crate) fn save_composer(ui: &AppWindow, active: &mut ActiveChat) {
    if let Some(token) = active.token() {
        let draft = composer(ui, active);
        active.drafts.insert((token.account, token.chat), draft);
    }
}

pub(crate) type DraftWrite = (String, String, String, Option<i32>);

pub(crate) fn draft_write(
    active: &ActiveChat,
    text: String,
    mode: i32,
    target: i32,
) -> Option<DraftWrite> {
    let token = active.token()?;
    if mode == 2
        || active
            .sending
            .contains(&(token.account.clone(), token.chat.clone()))
    {
        return None;
    }
    if text.is_empty() && !active.draft_loaded {
        return None;
    }
    Some((
        token.account,
        token.chat,
        text,
        (mode == 1 && target > 0).then_some(target),
    ))
}

pub(crate) fn current_draft(ui: &AppWindow, active: &ActiveChat) -> Option<DraftWrite> {
    draft_write(
        active,
        ui.get_draft().to_string(),
        ui.get_compose_mode(),
        ui.get_selected_message(),
    )
}

pub(crate) fn attachment_label(attachments: &[(String, String, String)]) -> String {
    match attachments.len() {
        0 => String::new(),
        1 => attachments[0].1.clone(),
        count => {
            let mut label = format!("{count} files: ");
            let mut first = true;
            for (_, name, _) in attachments {
                if label.len() > 90 {
                    label.push('…');
                    break;
                }
                if !first {
                    label.push_str(", ");
                }
                first = false;
                label.push_str(name);
            }
            label
        }
    }
}

pub(crate) fn set_attachment_ui(ui: &AppWindow, attachments: &[(String, String, String)]) {
    ui.set_has_attachment(!attachments.is_empty());
    ui.set_attachment_name(attachment_label(attachments).into());
}

pub(crate) async fn stage_paths(
    state: &Arc<TelegramState>,
    account: &str,
    paths: Vec<std::path::PathBuf>,
) -> Result<Vec<(String, String, String)>, String> {
    let settings = rustgram::telegram::media_store::get_media_settings(
        native_host::State::new(state),
        account.to_owned(),
    )
    .await
    .unwrap_or_default();
    let mut staged = Vec::new();
    for path in paths {
        let kind = media_kind(&path).to_string();
        let quality = match kind.as_str() {
            "photo" => settings.photo_quality.clone(),
            "video" => settings.video_quality.clone(),
            _ => "balanced".to_owned(),
        };
        let asset = stage_media(
            native_host::State::new(state),
            account.to_owned(),
            path.to_string_lossy().into_owned(),
            kind,
            quality,
        )
        .await?;
        staged.push((asset.id, asset.name, asset.kind));
    }
    Ok(staged)
}

pub(crate) fn album_kinds_ok(attachments: &[(String, String, String)]) -> bool {
    if !(2..=10).contains(&attachments.len()) {
        return false;
    }
    let all = |pred: &dyn Fn(&str) -> bool| attachments.iter().all(|(_, _, kind)| pred(kind));
    all(&|kind| matches!(kind, "photo" | "video"))
        || all(&|kind| kind == "document")
        || all(&|kind| kind == "audio")
}

// A mixed batch commits one outbox row at a time. Only its uncommitted suffix
// belongs in the composer after an error. Preserve files staged during the send.
pub(crate) fn consume_queued(draft: &mut ComposerState, submitted: &ComposerState, count: usize) {
    if !draft.attachments.starts_with(&submitted.attachments) {
        return;
    }
    draft.attachments.drain(..count);
    if draft.text == submitted.text
        && draft.mode == submitted.mode
        && draft.target == submitted.target
    {
        *draft = ComposerState {
            target: -1,
            attachments: std::mem::take(&mut draft.attachments),
            ..Default::default()
        };
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "queue path forwards send metadata as independent scalar arguments"
)]
async fn queue_attachments(
    state: &Arc<TelegramState>,
    host: &native_host::AppHandle,
    account: &str,
    chat: &str,
    client_id: &str,
    attachments: &[(String, String, String)],
    caption: String,
    format: Option<&'static str>,
    reply_to: Option<i32>,
    silent: bool,
    queued: &mut usize,
) -> Result<(), ApiError> {
    if attachments.len() == 1 || album_kinds_ok(attachments) {
        let ids = attachments
            .iter()
            .map(|(id, _, _)| id.clone())
            .collect::<Vec<_>>();
        queue_media(
            native_host::State::new(state),
            host.clone(),
            account.to_owned(),
            chat.to_owned(),
            client_id.to_owned(),
            ids,
            caption,
            format.unwrap_or("plain").to_string(),
            reply_to,
            silent,
        )
        .await
        .map(|_| *queued = attachments.len())
    } else {
        for (index, (id, _, _)) in attachments.iter().enumerate() {
            queue_media(
                native_host::State::new(state),
                host.clone(),
                account.to_owned(),
                chat.to_owned(),
                format!("{client_id}-{index}"),
                vec![id.clone()],
                if index == 0 {
                    caption.clone()
                } else {
                    String::new()
                },
                format.unwrap_or("plain").to_string(),
                if index == 0 { reply_to } else { None },
                silent,
            )
            .await?;
            *queued += 1;
        }
        Ok(())
    }
}

pub(crate) fn restore_composer(ui: &AppWindow, draft: &ComposerState) {
    ui.set_draft(draft.text.clone().into());
    ui.set_compose_mode(draft.mode);
    ui.set_selected_message(draft.target);
    ui.set_selected_message_text(draft.target_text.clone().into());
    ui.set_selected_message_outgoing(draft.target_outgoing);
    ui.set_reply_preview(draft.preview.clone().into());
    ui.set_confirm_delete(false);
    set_attachment_ui(ui, &draft.attachments);
}

pub(crate) fn reset_chat_options(ui: &AppWindow) {
    ui.set_send_silent(false);
    ui.set_send_markdown(false);
    ui.set_send_when_online(false);
    ui.set_send_schedule_at(0);
    ui.set_send_schedule_label("".into());
    ui.set_schedule_open(false);
    ui.set_send_effect_index(-1);
    ui.set_send_effect_label("".into());
    ui.set_effects_open(false);
    ui.set_auto_translate_on(false);
    ui.set_translation_language(default_translation_language(ui));
}

/// Default translation target: the UI language, except an Arabic UI, which
/// translates into English because the conversation content is usually Arabic.
pub(crate) fn default_translation_language(ui: &AppWindow) -> slint::SharedString {
    let locale = ui.get_locale_name();
    if locale_is_rtl(&locale) {
        "en".into()
    } else {
        locale
    }
}

pub(crate) fn clear_conversation(ui: &AppWindow, active: &mut ActiveChat) {
    reset_chat_options(ui);
    ui.set_outbox_status("".into());
    save_composer(ui, active);
    let (playback, engine) = (active.playback.clone(), active.playback_engine.clone());
    stop_playback(&playback, &engine);
    ui.set_audio_open(false);
    ui.set_audio_playing(false);
    ui.set_viewer_is_video(false);
    ui.set_viewer_playing(false);
    ui.set_chat_wallpaper_set(false);
    active.invalidate();
    active.chat = None;
    ui.set_group_open(false);
    ui.set_bot_open(false);
    ui.set_poll_open(false);
    ui.set_viewer_open(false);
    ui.set_story_open(false);
    close_miniapp_webview();
    ui.set_miniapp_open(false);
    ui.set_miniapp_url("".into());
    ui.set_paid_confirm_id(-1);
    ui.set_chat_search_open(false);
    ui.set_chat_search_results(ModelRc::new(VecModel::from(Vec::<SearchRow>::new())));
    ui.set_busy(false);
    ui.set_history_loading(false);
    ui.set_history_has_more(false);
    ui.invoke_secret_action("close".into(), 0);
    ui.set_selected_chat(-1);
    ui.set_chat_title("Select a conversation".into());
    ui.set_chat_kind("".into());
    ui.set_chat_initials("".into());
    restore_composer(
        ui,
        &ComposerState {
            target: -1,
            ..Default::default()
        },
    );
    ui.invoke_prepare_message_update(1);
    ui.set_messages(ModelRc::new(VecModel::from(Vec::<MessageRow>::new())));
}

pub(crate) fn rebuild_rows(ui: &AppWindow, active: &ActiveChat) {
    let rows = message_rows(
        active.history.messages.values().cloned().collect(),
        active.read_outbox_max,
        &active.previews,
        &active.poll_choices,
        &active.media_info,
        &active.msg_bulk,
        &active.translations,
    );
    ui.invoke_prepare_message_update(0);
    ui.set_messages(ModelRc::new(VecModel::from(rows)));
}

pub(crate) fn apply_history(ui: &AppWindow, active: &mut ActiveChat, page: MessagePage, mode: i32) {
    if active.history.apply(page, mode == 2) {
        let rows = message_rows(
            active.history.messages.values().cloned().collect(),
            active.read_outbox_max,
            &active.previews,
            &active.poll_choices,
            &active.media_info,
            &active.msg_bulk,
            &active.translations,
        );
        ui.set_history_has_more(active.history.has_more);
        ui.invoke_prepare_message_update(mode);
        ui.set_messages(ModelRc::new(VecModel::from(rows)));
    }
}

#[derive(Default)]
pub(crate) struct ChatListState {
    pub(crate) rows: Vec<ChatRow>,
    pub(crate) folder: i32,
    pub(crate) categories: Vec<rustgram::telegram::organization::ChatCategory>,
    pub(crate) server_folders: Vec<rustgram::telegram::folders::FolderInfo>,
    pub(crate) bulk: HashSet<String>,
    pub(crate) bulk_mode: bool,
    pub(crate) sort: String,
}

pub(crate) type SharedChatList = Arc<Mutex<ChatListState>>;

pub(crate) struct FolderView<'a> {
    folder: i32,
    categories: &'a [rustgram::telegram::organization::ChatCategory],
    server: &'a [rustgram::telegram::folders::FolderInfo],
    sort: &'a str,
    bulk: &'a HashSet<String>,
}

impl<'a> FolderView<'a> {
    fn from_state(state: &'a ChatListState) -> Self {
        Self {
            folder: state.folder,
            categories: &state.categories,
            server: &state.server_folders,
            sort: if state.sort.is_empty() {
                "recent"
            } else {
                state.sort.as_str()
            },
            bulk: &state.bulk,
        }
    }
}

pub(crate) fn server_folder_matches(
    info: &rustgram::telegram::folders::FolderInfo,
    chat: &ChatRow,
) -> bool {
    let id: i64 = chat.id.parse().unwrap_or(0);
    if info.pinned_peers.contains(&id) {
        return true;
    }
    if info.exclude_peers.contains(&id) {
        return false;
    }
    if info.include_peers.contains(&id) {
        return !chat.archived;
    }
    if info.exclude_archived && chat.archived {
        return false;
    }
    if info.exclude_muted && chat.muted {
        return false;
    }
    if info.exclude_read && chat.unread == 0 {
        return false;
    }
    let any_flag =
        info.groups || info.broadcasts || info.bots || info.contacts || info.non_contacts;
    if !any_flag {
        return !chat.archived;
    }
    (info.groups && matches!(chat.kind.as_str(), "group" | "supergroup"))
        || (info.broadcasts && chat.kind.as_str() == "channel")
        || (info.bots && chat.kind.as_str() == "bot")
        || (info.contacts && matches!(chat.kind.as_str(), "private" | "user"))
        || (info.non_contacts && !matches!(chat.kind.as_str(), "private" | "user"))
}

pub(crate) fn folder_matches(chat: &ChatRow, view: &FolderView<'_>) -> bool {
    match view.folder {
        0 => !chat.archived,
        1 => !chat.archived && chat.unread > 0,
        2 => {
            !chat.archived && (chat.kind.as_str() == "group" || chat.kind.as_str() == "supergroup")
        }
        3 => !chat.archived && chat.kind.as_str() == "channel",
        4 => !chat.archived && chat.kind.as_str() == "bot",
        5 => chat.archived,
        6 => !chat.archived && chat.favorite,
        7 => !chat.archived && (chat.admin || chat.creator),
        8 => !chat.archived && matches!(chat.kind.as_str(), "private" | "user"),
        100..=199 => view
            .categories
            .get((view.folder - 100) as usize)
            .is_some_and(|category| category.chat_ids.iter().any(|id| id == chat.id.as_str())),
        200..=299 => view
            .server
            .get((view.folder - 200) as usize)
            .is_some_and(|info| server_folder_matches(info, chat)),
        _ => true,
    }
}

pub(crate) fn filtered_chats(rows: &[ChatRow], view: &FolderView<'_>) -> Vec<ChatRow> {
    let mut visible: Vec<ChatRow> = rows
        .iter()
        .filter(|chat| folder_matches(chat, view))
        .cloned()
        .collect();
    match view.sort {
        "name" => visible.sort_by(|a, b| {
            a.title
                .to_ascii_lowercase()
                .cmp(&b.title.to_ascii_lowercase())
        }),
        "unread" => visible.sort_by(|a, b| {
            b.unread
                .cmp(&a.unread)
                .then_with(|| b.sort_key.cmp(&a.sort_key))
        }),
        _ => {}
    }
    visible
        .into_iter()
        .enumerate()
        .map(|(index, mut chat)| {
            chat.index = index as i32;
            chat.bulk_checked = view.bulk.contains(chat.id.as_str());
            chat
        })
        .collect()
}

pub(crate) fn builtin_folders() -> Vec<FolderRow> {
    [
        (0, "All"),
        (1, "Unread"),
        (8, "Users"),
        (2, "Groups"),
        (3, "Channels"),
        (4, "Bots"),
        (6, "Favorites"),
        (7, "Admin"),
        (5, "Archived"),
    ]
    .into_iter()
    .map(|(index, title)| FolderRow {
        index,
        title: title.into(),
    })
    .collect()
}

pub(crate) fn set_folders_model(ui: &AppWindow, chat_list: &SharedChatList) {
    let Ok(state) = chat_list.lock() else { return };
    let hidden = ui.get_hidden_tabs_state();
    let is_hidden = |title: &str| match title {
        "All" => hidden.all,
        "Unread" => hidden.unread,
        "Users" => hidden.users,
        "Groups" => hidden.groups,
        "Channels" => hidden.channels,
        "Bots" => hidden.bots,
        "Favorites" => hidden.favorites,
        "Admin" => hidden.admin,
        "Archived" => hidden.archived,
        _ => false,
    };
    let mut folders: Vec<FolderRow> = builtin_folders()
        .into_iter()
        .filter(|folder| !is_hidden(folder.title.as_str()))
        .collect();
    for (offset, category) in state.categories.iter().enumerate() {
        folders.push(FolderRow {
            index: 100 + offset as i32,
            title: category.name.clone().into(),
        });
    }
    for (offset, info) in state.server_folders.iter().enumerate() {
        folders.push(FolderRow {
            index: 200 + offset as i32,
            title: if info.title.is_empty() {
                format!("Folder {}", info.id).into()
            } else {
                info.title.clone().into()
            },
        });
    }
    ui.set_folders(ModelRc::new(VecModel::from(folders)));
}

pub(crate) fn refresh_visible(
    ui: &AppWindow,
    active: &SharedActiveChat,
    chat_list: &SharedChatList,
) {
    let (visible, retained) = {
        let Ok(state) = chat_list.lock() else { return };
        let visible = filtered_chats(&state.rows, &FolderView::from_state(&state));
        let retained = active
            .lock()
            .ok()
            .and_then(|active_ref| active_ref.chat.clone());
        (visible, retained)
    };
    let selected = retained
        .as_ref()
        .and_then(|id| visible.iter().position(|chat| chat.id.as_str() == id))
        .map(|index| index as i32);
    ui.set_chats(ModelRc::new(VecModel::from(visible)));
    if let Some(index) = selected {
        ui.set_selected_chat(index);
    } else if let Ok(mut active_ref) = active.lock() {
        clear_conversation(ui, &mut active_ref);
    }
}

pub(crate) fn spawn_load_folders(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    chat_list: SharedChatList,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    account: String,
) {
    handle.spawn(async move {
        let categories = state
            .list_chat_categories(&account)
            .await
            .unwrap_or_default();
        let server_folders = state
            .get_telegram_folders(&account)
            .await
            .unwrap_or_default();
        let story_groups = state.list_story_groups(&account).await.unwrap_or_default();
        let bookmark_views = state.list_bookmarks(&account).await.unwrap_or_default();
        let bookmark_set: HashSet<(String, i32)> = bookmark_views
            .iter()
            .map(|view| (view.chat_id.clone(), view.message_id))
            .collect();
        let story_rows: Vec<StoryGroupRow> = story_groups
            .iter()
            .map(|group| StoryGroupRow {
                chat_id: group.chat_id.clone().into(),
                title: group.title.clone().into(),
                initials: initials(&group.title).into(),
                count: group.stories.len() as i32,
            })
            .collect();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Ok(mut state_ref) = chat_list.lock() {
                state_ref.categories = categories;
                state_ref.server_folders = server_folders;
            }
            set_folders_model(&ui, &chat_list);
            if let Ok(mut active_ref) = active.lock() {
                active_ref.bookmarks = bookmark_set;
            }
            ui.set_story_groups(ModelRc::new(VecModel::from(story_rows)));
            refresh_visible(&ui, &active, &chat_list);
        });
    });
}

pub(crate) fn spawn_load_categories(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    chat_list: SharedChatList,
    ui_weak: Weak<AppWindow>,
) {
    let Some(account) = current_account(&active) else {
        return;
    };
    let current_chat = active
        .lock()
        .ok()
        .and_then(|active_ref| active_ref.chat.clone());
    handle.spawn(async move {
        let categories = state
            .list_chat_categories(&account)
            .await
            .unwrap_or_default();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let rows: Vec<CategoryRow> = categories
                .iter()
                .map(|category| CategoryRow {
                    id: category.id as i32,
                    name: category.name.clone().into(),
                    assigned: current_chat
                        .as_deref()
                        .is_some_and(|chat| category.chat_ids.iter().any(|id| id == chat)),
                })
                .collect();
            if let Ok(mut state_ref) = chat_list.lock() {
                state_ref.categories = categories;
            }
            ui.set_categories(ModelRc::new(VecModel::from(rows)));
            set_folders_model(&ui, &chat_list);
            refresh_visible(&ui, &active, &chat_list);
        });
    });
}

pub(crate) fn login_request(action: &str, value: String) -> Option<LoginRequest> {
    match action {
        "phone" => Some(LoginRequest::Phone {
            phone: SecretString::new(value),
        }),
        "code" => Some(LoginRequest::Code {
            code: SecretString::new(value),
        }),
        "password" => Some(LoginRequest::Password {
            password: SecretString::new(value),
        }),
        _ => None,
    }
}

fn message_meta(date: i64) -> String {
    chrono::DateTime::from_timestamp(date, 0)
        .map(|value| value.format("%H:%M").to_string())
        .unwrap_or_default()
}

fn day_key(date: i64) -> i64 {
    use chrono::Datelike;
    let local = chrono::DateTime::from_timestamp(date, 0)
        .map(|value| value.with_timezone(&chrono::Local))
        .unwrap_or_else(chrono::Local::now);
    local.date_naive().num_days_from_ce() as i64
}

fn day_label(date: i64) -> String {
    use chrono::Local;
    let today = Local::now().date_naive();
    let day = chrono::DateTime::from_timestamp(date, 0)
        .map(|value| value.with_timezone(&Local).date_naive())
        .unwrap_or(today);
    let delta = today.signed_duration_since(day).num_days();
    match delta {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ if delta > 1 && delta < 7 => day.format("%A").to_string(),
        _ => day.format("%d %b %Y").to_string(),
    }
}

// Escape the markdown characters that Slint's CommonMark parser would otherwise
// treat as syntax, so user text is shown verbatim when there are no entities.
fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' | '*' | '_' | '`' | '~' | '[' | ']' | '<' | '>' | '#' | '&' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

// Telegram entities use UTF-16 offsets; Slint's CommonMark uses UTF-8 byte ranges.
fn utf16_to_byte(value: &str) -> Vec<usize> {
    let mut map = Vec::with_capacity(value.len() + 1);
    for (byte, ch) in value.char_indices() {
        for _ in 0..ch.len_utf16() {
            map.push(byte);
        }
    }
    map.push(value.len());
    map
}

fn escape_into(out: &mut Vec<char>, chars: &[char]) {
    for &ch in chars {
        if matches!(
            ch,
            '\\' | '*' | '_' | '`' | '~' | '[' | ']' | '<' | '>' | '#' | '&'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
}

// Build a CommonMark string that preserves the message's formatting entities.
fn entities_to_markdown(
    text: &str,
    entities: &[rustgram::telegram::cache::MessageEntityView],
) -> String {
    let chars: Vec<char> = text.chars().collect();
    let u16map = utf16_to_byte(text);
    let code_units: usize = text.encode_utf16().count();
    let span = |entity: &rustgram::telegram::cache::MessageEntityView| -> Option<(usize, usize)> {
        let offset = entity.offset.max(0) as usize;
        let end = offset.checked_add(entity.length.max(0) as usize)?;
        if end > code_units || offset >= end {
            return None;
        }
        let start = *u16map.get(offset)?;
        let stop = *u16map.get(end)?;
        Some((start, stop))
    };
    let open = |kind: &str| -> Option<String> {
        Some(match kind {
            "bold" => "**".into(),
            "italic" => "*".into(),
            "underline" => "<u>".into(),
            "strikethrough" => "~~".into(),
            "code" => "`".into(),
            "pre" => "```\n".into(),
            "text_link" => "[".into(),
            _ => return None,
        })
    };
    let close =
        |kind: &str, entity: &rustgram::telegram::cache::MessageEntityView| -> Option<String> {
            Some(match kind {
                "bold" => "**".into(),
                "italic" => "*".into(),
                "underline" => "</u>".into(),
                "strikethrough" => "~~".into(),
                "code" => "`".into(),
                "pre" => "\n```".into(),
                "text_link" => entity
                    .url
                    .as_deref()
                    .filter(|url| {
                        let lower = url.to_ascii_lowercase();
                        lower.starts_with("http://")
                            || lower.starts_with("https://")
                            || lower.starts_with("tg://")
                    })
                    .map(|url| format!("]({url})"))
                    .unwrap_or_default(),
                _ => return None,
            })
        };

    let mut items: Vec<(usize, usize, i64, String, String)> = Vec::new();
    for (order, entity) in entities.iter().enumerate() {
        let Some((start, end)) = span(entity) else {
            continue;
        };
        let (Some(open_md), Some(close_md)) = (open(&entity.kind), close(&entity.kind, entity))
        else {
            continue;
        };
        if entity.kind == "text_link" && close_md.is_empty() {
            continue;
        }
        let start_char = text[..start].chars().count();
        let end_char = start_char + text[start..end].chars().count();
        items.push((start_char, end_char, order as i64, open_md, close_md));
    }
    if items.is_empty() {
        return escape_markdown(text);
    }
    items.sort_by(|a, b| a.0.cmp(&b.0).then((b.1 - b.0).cmp(&(a.1 - a.0))));

    let mut opens_at = vec![Vec::new(); chars.len() + 1];
    let mut closes_at = vec![Vec::new(); chars.len() + 1];
    for (start, end, order, open_md, close_md) in items {
        opens_at[start].push((order, open_md));
        closes_at[end].push((order, close_md));
    }
    // Ascending ids open outer-first and close inner-first; equal offsets must
    // stay deterministic, so sort ids rather than relying on insertion order.
    for list in opens_at.iter_mut() {
        list.sort_by_key(|(order, _)| *order);
    }
    for list in closes_at.iter_mut() {
        list.sort_by(|a, b| b.0.cmp(&a.0));
    }

    let mut out = Vec::with_capacity(text.len() * 2);
    for index in 0..=chars.len() {
        for (_, close_md) in &closes_at[index] {
            out.extend(close_md.chars());
        }
        if index < chars.len() {
            for (_, open_md) in &opens_at[index] {
                out.extend(open_md.chars());
            }
            escape_into(&mut out, &chars[index..index + 1]);
        }
    }
    out.into_iter().collect()
}

fn styled_from_markdown(markdown: &str) -> slint::StyledText {
    slint::StyledText::from_markdown(markdown)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(markdown))
}

pub(crate) fn chat_rows(chats: Vec<rustgram::telegram::cache::ConversationChat>) -> Vec<ChatRow> {
    chats
        .into_iter()
        .enumerate()
        .map(|(index, chat)| ChatRow {
            index: index as i32,
            kind: chat.chat_type.clone().into(),
            archived: chat.is_archived,
            id: chat.id.into(),
            title: chat.title.clone().into(),
            preview: if chat.unread_count > 0 {
                format!(
                    "{} new message{}",
                    chat.unread_count,
                    if chat.unread_count == 1 { "" } else { "s" }
                )
                .into()
            } else {
                chat.chat_type.into()
            },
            time: chat_time(chat.last_message_date).into(),
            initials: initials(&chat.title).into(),
            tint: avatar_tint(index),
            unread: chat.unread_count,
            read_outbox_max: chat.read_outbox_max_id,
            pinned: chat.is_pinned,
            muted: chat.is_muted,
            favorite: chat.is_favorite,
            admin: chat.is_admin,
            creator: chat.is_creator,
            sort_key: chat.last_message_date as i32,
            bulk_checked: false,
        })
        .collect()
}

fn media_label(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "heic" => "Photo",
        "mp4" | "mov" | "mkv" | "webm" | "avi" => "Video",
        "mp3" | "m4a" | "wav" | "flac" => "Audio",
        "ogg" | "opus" => "Voice",
        _ => "Document",
    }
}

pub(crate) fn message_rows(
    messages: Vec<rustgram::telegram::cache::ConversationMessage>,
    read_outbox_max: i32,
    previews: &HashMap<i32, MediaThumb>,
    poll_choices: &HashMap<i32, Vec<i32>>,
    media_info: &HashMap<i32, MediaMeta>,
    msg_bulk: &HashSet<i32>,
    translations: &HashMap<i32, String>,
) -> Vec<MessageRow> {
    let mut previous_day: Option<i64> = None;
    messages
        .into_iter()
        .map(|message| {
            let preview = previews.get(&message.id);
            let markdown = match (
                message.document_name.as_deref().map(media_label),
                message.text.is_empty(),
            ) {
                (Some(label), true) => escape_markdown(&format!(
                    "{} · {}",
                    label,
                    message.document_name.clone().unwrap_or_default()
                )),
                (Some(label), false) => {
                    let head = escape_markdown(&format!(
                        "{} · {}",
                        label,
                        message.document_name.clone().unwrap_or_default()
                    ));
                    format!(
                        "_{head}_\n{}",
                        entities_to_markdown(&message.text, &message.entities)
                    )
                }
                (None, _) => entities_to_markdown(&message.text, &message.entities),
            };
            let styled = styled_from_markdown(&markdown);
            let mut span = (message.text.chars().count().max(1) as f32 * 7.2 + 40.0)
                .clamp(160.0, 560.0) as i32;
            if message.poll.is_some() {
                // Poll options need room for their labels and percentages.
                span = span.clamp(280, 560);
            }
            let key = day_key(message.date);
            let day_start = previous_day != Some(key);
            previous_day = Some(key);
            let delivered = message.outgoing && message.id <= read_outbox_max;
            let reactions = message
                .reactions
                .into_iter()
                .filter(|reaction| reaction.count > 0)
                .map(|reaction| ReactionChip {
                    emoji: reaction.emoji.into(),
                    count: reaction.count,
                    chosen: reaction.chosen,
                })
                .collect::<Vec<_>>();
            let (is_audio, is_video, media_title) = match media_info.get(&message.id) {
                Some(info) => (
                    matches!(info.kind.as_str(), "audio" | "voice"),
                    matches!(info.kind.as_str(), "video" | "round" | "animation"),
                    info.name.clone(),
                ),
                None => {
                    let name = message.document_name.clone().unwrap_or_default();
                    let lower = name.to_ascii_lowercase();
                    let audio = [".mp3", ".m4a", ".wav", ".ogg", ".opus", ".flac", ".aac"]
                        .iter()
                        .any(|ext| lower.ends_with(ext));
                    (audio, false, name)
                }
            };
            let (
                has_poll,
                poll_question,
                poll_options,
                poll_total,
                poll_closed,
                poll_multiple,
                poll_quiz,
                poll_explanation,
                poll_meta,
            ) = match &message.poll {
                Some(poll) => {
                    let chosen = poll_choices
                        .get(&message.id)
                        .cloned()
                        .unwrap_or_else(|| poll.chosen_option_ids.clone());
                    let options = poll
                        .options
                        .iter()
                        .enumerate()
                        .map(|(index, option)| PollOptionRow {
                            index: index as i32,
                            text: option.text.clone().into(),
                            votes: option.votes,
                            percent: if poll.total_voters > 0 {
                                option.votes as f32 * 100.0 / poll.total_voters as f32
                            } else {
                                0.0
                            },
                            chosen: chosen.contains(&(index as i32)),
                            correct: option.correct,
                        })
                        .collect::<Vec<_>>();
                    let kind = if poll.quiz {
                        "Quiz"
                    } else if poll.anonymous {
                        "Anonymous poll"
                    } else {
                        "Public poll"
                    };
                    let mut meta = format!(
                        "{kind} · {} vote{}",
                        poll.total_voters,
                        if poll.total_voters == 1 { "" } else { "s" }
                    );
                    if poll.multiple {
                        meta.push_str(" · Multiple choice");
                    }
                    if poll.closed {
                        meta.push_str(" · Closed");
                    }
                    (
                        true,
                        poll.question.clone().into(),
                        ModelRc::new(VecModel::from(options)),
                        poll.total_voters,
                        poll.closed,
                        poll.multiple,
                        poll.quiz,
                        poll.explanation.clone().unwrap_or_default().into(),
                        meta.into(),
                    )
                }
                None => (
                    false,
                    "".into(),
                    ModelRc::new(VecModel::from(Vec::<PollOptionRow>::new())),
                    0,
                    false,
                    false,
                    false,
                    "".into(),
                    "".into(),
                ),
            };
            let (has_webpage, webpage_url, webpage_title, webpage_description, webpage_site) =
                match &message.webpage {
                    Some(page) => (
                        true,
                        page.url.clone(),
                        page.title.clone().unwrap_or_default(),
                        page.description.clone().unwrap_or_default(),
                        page.site_name
                            .clone()
                            .unwrap_or_else(|| page.display_url.clone()),
                    ),
                    None => (
                        false,
                        String::new(),
                        String::new(),
                        String::new(),
                        String::new(),
                    ),
                };
            let (has_location, location_label, location_url) = match &message.location {
                Some(location) => {
                    let label = match (&location.title, &location.address) {
                        (Some(title), Some(address)) => format!("{title} · {address}"),
                        (Some(title), None) => title.clone(),
                        (None, Some(address)) => address.clone(),
                        (None, None) => {
                            format!("{}, {}", location.latitude, location.longitude)
                        }
                    };
                    let label = if location.live_period.is_some() {
                        format!("{label} · Live location")
                    } else {
                        label
                    };
                    (
                        true,
                        label,
                        format!(
                            "https://www.google.com/maps?q={},{}",
                            location.latitude, location.longitude
                        ),
                    )
                }
                None => (false, String::new(), String::new()),
            };
            let (has_contact, contact_name, contact_phone, contact_user_id) = match &message.contact
            {
                Some(contact) => {
                    let name = format!(
                        "{} {}",
                        contact.first_name,
                        contact.last_name.clone().unwrap_or_default()
                    )
                    .trim()
                    .to_owned();
                    (
                        true,
                        name,
                        contact.phone_number.clone(),
                        contact.user_id.map(|id| id.to_string()).unwrap_or_default(),
                    )
                }
                None => (false, String::new(), String::new(), String::new()),
            };
            let (has_checklist, checklist_title, checklist_tasks) = match &message.checklist {
                Some(checklist) => (
                    true,
                    checklist.title.clone(),
                    ModelRc::new(VecModel::from(
                        checklist
                            .tasks
                            .iter()
                            .map(|task| ChecklistTaskRow {
                                id: task.id,
                                text: task.text.clone().into(),
                                done: task.done,
                            })
                            .collect::<Vec<_>>(),
                    )),
                ),
                None => (
                    false,
                    String::new(),
                    ModelRc::new(VecModel::from(Vec::<ChecklistTaskRow>::new())),
                ),
            };
            let (has_paid, paid_stars, paid_purchased, paid_label, paid_image) =
                match &message.paid_media {
                    Some(paid) => {
                        use base64::Engine as _;
                        let label = if paid.purchased {
                            format!("⭐ {} · Paid {} (unlocked)", paid.stars, paid.kind)
                        } else {
                            format!("⭐ {} · Paid {}", paid.stars, paid.kind)
                        };
                        let image = paid
                            .preview_b64
                            .as_deref()
                            .and_then(|encoded| {
                                base64::engine::general_purpose::STANDARD
                                    .decode(encoded)
                                    .ok()
                            })
                            .and_then(|bytes| decode_image(&bytes, "photo", 360))
                            .map(|thumb| thumb_to_image(&thumb))
                            .unwrap_or_default();
                        (true, paid.stars as i32, paid.purchased, label, image)
                    }
                    None => (false, 0, false, String::new(), slint::Image::default()),
                };
            let meta_text = if message.edit_history.is_empty() {
                message_meta(message.date)
            } else {
                format!(
                    "{} · edited ×{}",
                    message_meta(message.date),
                    message.edit_history.len()
                )
            };
            let keyboard = ModelRc::new(VecModel::from(
                message
                    .inline_keyboard
                    .iter()
                    .map(|row| KbRow {
                        buttons: ModelRc::new(VecModel::from(
                            row.iter()
                                .map(|button| KbButton {
                                    text: button.text.clone().into(),
                                    action: button.action.clone().into(),
                                    value: button.value.clone().unwrap_or_default().into(),
                                })
                                .collect::<Vec<_>>(),
                        )),
                    })
                    .collect::<Vec<_>>(),
            ));
            MessageRow {
                id: message.id,
                span,
                text: message.text.into(),
                styled,
                meta: meta_text.into(),
                outgoing: message.outgoing,
                delivered,
                day_start,
                day_label: if day_start {
                    day_label(message.date).into()
                } else {
                    "".into()
                },
                reactions: ModelRc::new(VecModel::from(reactions)),
                image: preview.map(thumb_to_image).unwrap_or_default(),
                has_media: preview.is_some(),
                media_kind: preview
                    .map(|preview| preview.kind.clone())
                    .unwrap_or_default()
                    .into(),
                is_audio,
                is_video,
                media_title: media_title.into(),
                has_document: message.has_document,
                keyboard,
                has_webpage,
                webpage_url: webpage_url.into(),
                webpage_title: webpage_title.into(),
                webpage_description: webpage_description.into(),
                webpage_site: webpage_site.into(),
                has_location,
                location_label: location_label.into(),
                location_url: location_url.into(),
                has_contact,
                contact_name: contact_name.into(),
                contact_phone: contact_phone.into(),
                contact_user_id: contact_user_id.into(),
                has_checklist,
                checklist_title: checklist_title.into(),
                checklist_tasks,
                deleted_local: message.deleted_local,
                edit_history_count: message.edit_history.len() as i32,
                msg_checked: msg_bulk.contains(&message.id),
                translation: translations
                    .get(&message.id)
                    .cloned()
                    .unwrap_or_default()
                    .into(),
                has_paid,
                paid_stars,
                paid_purchased,
                paid_image,
                paid_label: paid_label.into(),
                has_poll,
                poll_question,
                poll_options,
                poll_total,
                poll_closed,
                poll_multiple,
                poll_quiz,
                poll_explanation,
                poll_meta,
            }
        })
        .collect()
}

pub(crate) fn search_rows(hits: Vec<rustgram::telegram::search::SearchHit>) -> Vec<SearchRow> {
    hits.into_iter()
        .enumerate()
        .map(|(index, hit)| {
            let text = if hit.message.text.is_empty() {
                hit.message.document_name.unwrap_or_default()
            } else {
                hit.message.text
            };
            SearchRow {
                index: index as i32,
                chat_id: hit.chat_id.into(),
                message_id: hit.message.id,
                title: hit.chat_title.into(),
                text: text.into(),
                time: message_meta(hit.message.date).into(),
            }
        })
        .collect()
}

pub(crate) fn current_account(active: &SharedActiveChat) -> Option<String> {
    active.lock().ok().and_then(|state| state.account.clone())
}

pub(crate) fn current_token(active: &SharedActiveChat) -> Option<ViewToken> {
    active.lock().ok().and_then(|state| state.token())
}

pub(crate) fn refresh_delivery(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    ui: Weak<AppWindow>,
) {
    use rustgram::telegram::outbox::OutboxStatus;
    let (token, revision) = {
        let Ok(mut current) = active.lock() else {
            return;
        };
        let Some(token) = current.token() else { return };
        current.outbox_revision = current.outbox_revision.wrapping_add(1);
        (token, current.outbox_revision)
    };
    handle.spawn(async move {
        let result = state.pending_delivery(&token.account, &token.chat).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui.upgrade() else { return };
            let Ok(current) = active.lock() else { return };
            if !current.matches(&token) || current.outbox_revision != revision {
                return;
            }
            ui.set_outbox_status("".into());
            ui.set_outbox_client("".into());
            let item = match result {
                Ok(Some(item)) => item,
                Ok(None) => return,
                Err(error) => {
                    ui.set_error(error.into());
                    return;
                }
            };
            let label = match item.state {
                OutboxStatus::Failed => "Send failed",
                OutboxStatus::Uncertain => "Delivery unconfirmed",
                OutboxStatus::Sending => "Sending",
                _ if item.send_when_online => "Queued for when online",
                _ if item.schedule_date.is_some() => "Scheduled on this device",
                _ => "Queued",
            };
            let preview = if item.text.is_empty() {
                "Attachment"
            } else {
                item.text.as_str()
            };
            ui.set_outbox_status(
                format!("{label} · {}", preview.chars().take(64).collect::<String>()).into(),
            );
            ui.set_outbox_client(item.client_id.into());
            ui.set_outbox_retry(item.can_retry);
            ui.set_outbox_cancel(item.can_cancel);
        });
    });
}

pub(crate) fn parse_id_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn privacy_label(key: &str) -> &'static str {
    match key {
        "lastSeen" => "Last seen",
        "profilePhoto" => "Profile photo",
        "phoneNumber" => "Phone number",
        "addedByPhone" => "Added by phone",
        "forwards" => "Forwarded messages",
        "phoneCall" => "Calls",
        "phoneP2P" => "Peer-to-peer calls",
        "chatInvite" => "Group invites",
        "voiceMessages" => "Voice messages",
        "bio" => "Bio",
        "birthday" => "Birthday",
        "gifts" => "Gifts",
        "noPaidMessages" => "Paid messages",
        "savedMusic" => "Saved music",
        _ => "Privacy",
    }
}

// Reduce a rule list to the simple audience the settings UI cycles through.
pub(crate) fn privacy_mode(rules: &[rustgram::telegram::privacy::PrivacyRuleDto]) -> &'static str {
    match rules.first().map(|rule| rule.kind.as_str()) {
        Some("allowAll") => "everyone",
        Some("allowContacts") => "contacts",
        Some("disallowAll") => "nobody",
        _ => "custom",
    }
}

pub(crate) async fn fetch_privacy_rows(
    state: &Arc<TelegramState>,
    account: &str,
) -> Option<Vec<PrivacyRow>> {
    let settings = rustgram::telegram::privacy::get_all_account_privacy_settings(
        native_host::State::new(state),
        account.to_owned(),
    )
    .await
    .ok()?;
    Some(
        settings
            .into_iter()
            .map(|setting| PrivacyRow {
                label: privacy_label(&setting.key).into(),
                mode: privacy_mode(&setting.rules).into(),
                key: setting.key.into(),
            })
            .collect(),
    )
}

pub(crate) fn retention_name(
    policy: rustgram::local_data::retention::RetentionPolicy,
) -> &'static str {
    use rustgram::local_data::retention::RetentionPolicy;
    match policy {
        RetentionPolicy::KeepAll => "keep_all",
        RetentionPolicy::Days30 => "days_30",
        RetentionPolicy::Days90 => "days_90",
        RetentionPolicy::Days365 => "days_365",
    }
}

pub(crate) fn retention_parse(value: &str) -> rustgram::local_data::retention::RetentionPolicy {
    use rustgram::local_data::retention::RetentionPolicy;
    match value {
        "days_30" => RetentionPolicy::Days30,
        "days_90" => RetentionPolicy::Days90,
        "days_365" => RetentionPolicy::Days365,
        _ => RetentionPolicy::KeepAll,
    }
}

pub(crate) fn apply_call_snapshot(
    ui: &AppWindow,
    snapshot: &rustgram::telegram::calls::CallSnapshot,
    fallback_title: &str,
) {
    let open = !matches!(snapshot.phase.as_str(), "idle" | "ended");
    ui.set_call_open(open);
    if !open {
        ui.set_call_has_remote(false);
        ui.set_call_has_local(false);
        ui.set_call_sharing(false);
    }
    ui.set_call_phase(snapshot.phase.clone().into());
    ui.set_call_direction(snapshot.direction.clone().into());
    ui.set_call_muted(snapshot.muted);
    ui.set_call_video(snapshot.video);
    let title = snapshot
        .chat_title
        .clone()
        .filter(|title| !title.is_empty())
        .or_else(|| {
            snapshot.user_id.and_then(|user_id| {
                let chats = ui.get_chats();
                (0..chats.row_count()).find_map(|position| {
                    chats.row_data(position).and_then(|chat| {
                        if chat.id.as_str() == user_id.to_string() {
                            Some(chat.title.to_string())
                        } else {
                            None
                        }
                    })
                })
            })
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| fallback_title.to_owned());
    if ui.get_call_title().is_empty() || snapshot.user_id.is_some() || snapshot.chat_title.is_some()
    {
        ui.set_call_title(title.into());
    }
    if let Some(error) = &snapshot.error {
        ui.set_error(error.clone().into());
    }
}

// Load a full-size (up to 2560px) image for the media viewer, downloading the
// message media first when it is not in the encrypted cache yet.
async fn viewer_image_for(
    state: &Arc<TelegramState>,
    account: &str,
    chat: &str,
    message_id: i32,
) -> Result<(MediaThumb, String, Option<String>), String> {
    let mut media = rustgram::telegram::media_library::get_cached_message_media(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
        message_id,
    )
    .await
    .ok()
    .flatten();
    if media
        .as_ref()
        .and_then(|media| media.asset_id.clone())
        .is_none()
    {
        rustgram::telegram::media_library::cache_message_media(
            native_host::State::new(state),
            account.to_owned(),
            chat.to_owned(),
            message_id,
            false,
        )
        .await?;
        media = rustgram::telegram::media_library::get_cached_message_media(
            native_host::State::new(state),
            account.to_owned(),
            chat.to_owned(),
            message_id,
        )
        .await
        .ok()
        .flatten();
    }
    let media = media.ok_or_else(|| "This media is not available yet.".to_owned())?;
    let title = if media.name.is_empty() {
        format!("Message {message_id}")
    } else {
        media.name.clone()
    };
    let asset_id = media
        .asset_id
        .clone()
        .ok_or_else(|| "This media is still downloading.".to_owned())?;
    const VIEWER_MAX_BYTES: usize = 32 * 1024 * 1024;
    let asset_out = asset_id.clone();
    let bytes = rustgram::telegram::media_store::read_media_chunk(
        native_host::State::new(state),
        account.to_owned(),
        asset_id,
        0,
        VIEWER_MAX_BYTES,
    )
    .await?;
    if matches!(media.kind.as_str(), "photo" | "sticker" | "animation") {
        let thumb = decode_image(&bytes, &media.kind, 2560)
            .ok_or_else(|| "Could not decode this image.".to_owned())?;
        Ok((thumb, title, Some(asset_out)))
    } else if let Some(thumb) = decode_image(&bytes, &media.kind, THUMB_MAX) {
        // Videos and documents have no player in the viewer; show the poster.
        Ok((thumb, title, Some(asset_out)))
    } else {
        Err("This media type cannot be previewed.".to_owned())
    }
}

// Show the viewer entry at the active chat's current viewer position.
// Video-like media starts the ffmpeg-backed player; everything else renders
// as a still image.
pub(crate) fn show_viewer_at(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    token: ViewToken,
    dir: std::path::PathBuf,
) {
    let (message_id, kind) = {
        match active.lock() {
            Ok(active_ref) => {
                let id = active_ref.viewer_ids.get(active_ref.viewer_pos).copied();
                let kind = id
                    .and_then(|id| active_ref.media_info.get(&id))
                    .map(|info| info.kind.clone());
                (id, kind)
            }
            Err(_) => (None, None),
        }
    };
    let Some(message_id) = message_id else {
        return;
    };
    let is_video = matches!(kind.as_deref(), Some("video" | "round" | "animation"));
    handle.spawn(async move {
        enum Loaded {
            Video(String, f64),
            Image(MediaThumb, String, Option<String>),
        }
        let loaded = if is_video {
            let handles = active.lock().ok().map(|active_ref| {
                (
                    active_ref.playback.clone(),
                    active_ref.playback_engine.clone(),
                )
            });
            let original = ui_weak
                .upgrade()
                .map(|ui| ui.get_viewer_original())
                .unwrap_or(false);
            let video_result = match handles {
                Some((playback, engine)) => {
                    start_video_playback(VideoJob {
                        state: state.clone(),
                        playback,
                        engine,
                        dir: dir.clone(),
                        account: token.account.clone(),
                        chat: token.chat.clone(),
                        message_id,
                        original,
                    })
                    .await
                }
                None => Err("Playback is unavailable.".to_owned()),
            };
            match video_result {
                Ok((title, duration)) => Ok(Loaded::Video(title, duration)),
                Err(video_error) => {
                    match viewer_image_for(&state, &token.account, &token.chat, message_id).await {
                        Ok((thumb, title, asset)) => Ok(Loaded::Image(thumb, title, asset)),
                        Err(_) => Err(video_error),
                    }
                }
            }
        } else {
            if let Ok(active_ref) = active.lock() {
                stop_playback(&active_ref.playback, &active_ref.playback_engine);
            }
            match viewer_image_for(&state, &token.account, &token.chat, message_id).await {
                Ok((thumb, title, asset)) => Ok(Loaded::Image(thumb, title, asset)),
                Err(error) => Err(error),
            }
        };
        let (viewer_ids_len, viewer_pos, has_prev, has_next) = {
            match active.lock() {
                Ok(active_ref) => (
                    active_ref.viewer_ids.len(),
                    active_ref.viewer_pos,
                    active_ref.viewer_pos > 0,
                    active_ref.viewer_pos + 1 < active_ref.viewer_ids.len(),
                ),
                Err(_) => (0, 0, false, false),
            }
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let Ok(mut active_ref) = active.lock() else {
                return;
            };
            if !active_ref.matches(&token) {
                return;
            }
            ui.set_viewer_has_prev(has_prev);
            ui.set_viewer_has_next(has_next);
            match loaded {
                Ok(Loaded::Video(title, duration)) => {
                    active_ref.viewer_asset = None;
                    ui.set_viewer_is_video(true);
                    ui.set_viewer_playing(true);
                    ui.set_viewer_title(title.into());
                    ui.set_viewer_duration(duration as f32);
                    ui.set_viewer_position(0.0);
                    ui.set_viewer_time_text(format!("0:00 / {}", fmt_time(duration)).into());
                    ui.set_viewer_muted(false);
                    ui.set_viewer_note(format!("{} of {}", viewer_pos + 1, viewer_ids_len).into());
                    ui.set_viewer_open(true);
                }
                Ok(Loaded::Image(thumb, title, asset)) => {
                    active_ref.viewer_asset = asset;
                    ui.set_viewer_is_video(false);
                    ui.set_viewer_playing(false);
                    ui.set_viewer_image(thumb_to_image(&thumb));
                    ui.set_viewer_title(title.into());
                    ui.set_viewer_note(format!("{} of {}", viewer_pos + 1, viewer_ids_len).into());
                    ui.set_viewer_open(true);
                }
                Err(error) => {
                    active_ref.viewer_asset = None;
                    ui.set_viewer_is_video(false);
                    ui.set_viewer_playing(false);
                    ui.set_viewer_title(format!("Message {message_id}").into());
                    ui.set_viewer_open(true);
                    ui.set_error(error.into());
                }
            }
        });
    });
}

pub(crate) struct GroupData {
    pub(crate) details: rustgram::telegram::social::ManagedChat,
    pub(crate) members: Vec<MemberRow>,
    pub(crate) invites: Vec<InviteRow>,
    pub(crate) requests: Vec<JoinRequestRow>,
    pub(crate) welcomes: Vec<String>,
}

pub(crate) async fn fetch_group(
    state: &Arc<TelegramState>,
    account: &str,
    chat: &str,
) -> Result<GroupData, String> {
    let details = rustgram::telegram::social::get_chat_details(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
    )
    .await?;
    let page = rustgram::telegram::social::list_members(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
        String::new(),
        "all".into(),
        0,
        50,
    )
    .await?;
    let members = page
        .items
        .into_iter()
        .enumerate()
        .map(|(index, member)| {
            let subtitle = member
                .user
                .username
                .as_deref()
                .map(|username| format!("@{username}"))
                .or_else(|| member.user.phone.clone())
                .unwrap_or_default();
            let display_name = member.user.display_name.clone();
            MemberRow {
                id: member.user.id.into(),
                name: member.user.display_name.into(),
                subtitle: subtitle.into(),
                status: member.status.to_owned().into(),
                initials: initials(&display_name).into(),
                tint: avatar_tint(index),
            }
        })
        .collect();
    let invites = rustgram::telegram::social::list_invite_links(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
    )
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|invite| {
        let status = if invite.is_primary {
            "Primary link"
        } else if invite.is_revoked {
            "Revoked"
        } else {
            "Active"
        };
        let mut meta = status.to_owned();
        if let Some(limit) = invite.member_limit {
            meta.push_str(&format!(" · max {limit} members"));
        }
        if let Some(count) = invite.member_count {
            meta.push_str(&format!(" · {count} joined"));
        }
        InviteRow {
            link: invite.link.into(),
            name: invite.name.unwrap_or_default().into(),
            meta: meta.into(),
        }
    })
    .collect();
    let requests = rustgram::telegram::social::list_join_requests(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
        String::new(),
        50,
    )
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|request| JoinRequestRow {
        id: request.user.id.into(),
        name: request.user.display_name.into(),
        meta: chat_time(request.created_at).into(),
    })
    .collect();
    let welcomes = state
        .welcome_messages(account, chat)
        .await
        .map(|messages| messages.into_iter().map(|m| m.text).collect())
        .unwrap_or_default();
    Ok(GroupData {
        details,
        members,
        invites,
        requests,
        welcomes,
    })
}

fn permission_rows(details: &rustgram::telegram::social::ManagedChat) -> Vec<PermissionRow> {
    let mut rows = Vec::new();
    if !(details.is_admin || details.is_creator) {
        return rows;
    }
    let Some(rights) = &details.default_permissions else {
        return rows;
    };
    let entries = [
        ("send_messages", "Send messages", rights.send_messages),
        ("send_photos", "Send photos", rights.send_photos),
        ("send_videos", "Send videos", rights.send_videos),
        ("send_other", "Send stickers & GIFs", rights.send_other),
        ("send_polls", "Send polls", rights.send_polls),
        (
            "add_web_page_previews",
            "Add link previews",
            rights.add_web_page_previews,
        ),
        (
            "react_to_messages",
            "React to messages",
            rights.react_to_messages,
        ),
        ("invite_users", "Invite users", rights.invite_users),
        ("pin_messages", "Pin messages", rights.pin_messages),
        ("change_info", "Change chat info", rights.change_info),
        ("manage_topics", "Manage topics", rights.manage_topics),
    ];
    for (key, label, allowed) in entries {
        if key == "manage_topics" && !details.is_forum {
            continue;
        }
        rows.push(PermissionRow {
            key: key.into(),
            label: label.into(),
            allowed,
        });
    }
    rows
}

pub(crate) fn apply_group(ui: &AppWindow, data: &GroupData) {
    ui.set_group_title(data.details.title.clone().into());
    ui.set_group_kind(data.details.kind.clone().into());
    ui.set_group_initials(initials(&data.details.title).into());
    ui.set_group_description(data.details.description.clone().unwrap_or_default().into());
    ui.set_group_username(data.details.username.clone().unwrap_or_default().into());
    ui.set_group_members_number(data.details.members_count.unwrap_or(0) as i32);
    ui.set_group_members_count(
        data.details
            .members_count
            .map(|count| format!("{count} members"))
            .unwrap_or_default()
            .into(),
    );
    ui.set_group_invite_link(data.details.invite_link.clone().unwrap_or_default().into());
    ui.set_group_is_admin(data.details.is_admin);
    ui.set_group_is_creator(data.details.is_creator);
    ui.set_group_is_forum(data.details.is_forum);
    ui.set_group_join_by_request(data.details.join_by_request);
    ui.set_group_edit_title(data.details.title.clone().into());
    ui.set_group_edit_description(data.details.description.clone().unwrap_or_default().into());
    ui.set_group_edit_username(data.details.username.clone().unwrap_or_default().into());
    ui.set_group_slow_mode(data.details.slow_mode_seconds as i32);
    ui.set_group_permissions(ModelRc::new(VecModel::from(permission_rows(&data.details))));
    ui.set_group_members(ModelRc::new(VecModel::from(data.members.clone())));
    ui.set_group_invites(ModelRc::new(VecModel::from(data.invites.clone())));
    ui.set_group_join_requests(ModelRc::new(VecModel::from(data.requests.clone())));
    ui.set_group_welcomes(ModelRc::new(VecModel::from(
        data.welcomes
            .iter()
            .map(|text| slint::SharedString::from(text.as_str()))
            .collect::<Vec<_>>(),
    )));
    ui.set_group_loading(false);
}

pub(crate) struct PollVoteJob {
    pub(crate) state: Arc<TelegramState>,
    pub(crate) host: native_host::AppHandle,
    pub(crate) active: SharedActiveChat,
    pub(crate) ui_weak: Weak<AppWindow>,
    pub(crate) token: ViewToken,
    pub(crate) message_id: i32,
    pub(crate) positions: Vec<u32>,
    pub(crate) oldest: Option<i32>,
}

pub(crate) fn spawn_load_stories(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
) {
    let Some(account) = current_account(&active) else {
        return;
    };
    handle.spawn(async move {
        let groups = state.list_story_groups(&account).await.unwrap_or_default();
        let rows: Vec<StoryGroupRow> = groups
            .iter()
            .map(|group| StoryGroupRow {
                chat_id: group.chat_id.clone().into(),
                title: group.title.clone().into(),
                initials: initials(&group.title).into(),
                count: group.stories.len() as i32,
            })
            .collect();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_story_groups(ModelRc::new(VecModel::from(rows)));
            }
        });
    });
}

thread_local! {
    static MINIAPP_WEBVIEW: std::cell::RefCell<Option<wry::WebView>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(windows)]
struct MiniappParent(usize);

#[cfg(windows)]
impl wry::raw_window_handle::HasWindowHandle for MiniappParent {
    fn window_handle(
        &self,
    ) -> Result<wry::raw_window_handle::WindowHandle<'_>, wry::raw_window_handle::HandleError> {
        use wry::raw_window_handle::{RawWindowHandle, Win32WindowHandle, WindowHandle};
        let hwnd = std::num::NonZeroIsize::new(self.0 as isize)
            .ok_or(wry::raw_window_handle::HandleError::Unavailable)?;
        // SAFETY: the HWND is RustGram's own top-level window for the process lifetime.
        Ok(unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(hwnd)))
        })
    }
}

fn miniapp_bounds(ui: &AppWindow) -> Option<wry::Rect> {
    let (origin_x, origin_y, client_w, client_h) = local_data::platform::own_window_client_rect()?;
    let scale = f64::from(ui.window().scale_factor());
    let x = origin_x + (84.0 * scale) as i32;
    let y = origin_y + (104.0 * scale) as i32;
    let width = (client_w as f64 - 168.0 * scale).max(200.0) as u32;
    let height = (client_h as f64 - 164.0 * scale).max(200.0) as u32;
    Some(wry::Rect {
        position: wry::dpi::Position::Physical(wry::dpi::PhysicalPosition::new(x, y)),
        size: wry::dpi::Size::Physical(wry::dpi::PhysicalSize::new(width, height)),
    })
}

pub(crate) fn create_miniapp_webview(ui: &AppWindow, url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let hwnd = local_data::platform::own_window_hwnd().ok_or("RustGram window not found.")?;
        let parent = MiniappParent(hwnd);
        let bounds = miniapp_bounds(ui).ok_or("Could not compute the mini app bounds.")?;
        let view = wry::WebViewBuilder::new()
            .with_url(url.to_owned())
            .with_bounds(bounds)
            .build_as_child(&parent)
            .map_err(|error| format!("Could not create the in-app web view: {error}"))?;
        MINIAPP_WEBVIEW.with(|cell| *cell.borrow_mut() = Some(view));
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (ui, url);
        Err("Mini apps in-app require Windows.".into())
    }
}

pub(crate) fn close_miniapp_webview() {
    MINIAPP_WEBVIEW.with(|cell| {
        let _ = cell.borrow_mut().take();
    });
}

fn sync_miniapp_bounds(ui: &AppWindow) {
    let Some(bounds) = miniapp_bounds(ui) else {
        return;
    };
    MINIAPP_WEBVIEW.with(|cell| {
        if let Some(view) = cell.borrow().as_ref() {
            let _ = view.set_bounds(bounds);
        }
    });
}

fn fetch_inline_thumb(url: &str) -> Option<MediaThumb> {
    let output = std::process::Command::new("curl")
        .args([
            "-sL",
            "--max-time",
            "3",
            "--max-filesize",
            "524288",
            "-A",
            "RustGram/1.0",
        ])
        .arg(url)
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    decode_image(&output.stdout, "photo", 96)
}

#[expect(
    clippy::too_many_arguments,
    reason = "inline query spawn forwards the active view context without a wrapper struct"
)]
pub(crate) fn spawn_inline_query(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    host: native_host::AppHandle,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    token: ViewToken,
    bot: String,
    query: String,
) {
    handle.spawn(async move {
        let result = state
            .inline_bot_results(&token.account, &token.chat, &bot, &query, &host)
            .await;
        let thumbs: Vec<Option<MediaThumb>> = match &result {
            Ok((_, results)) => {
                let thumbs_in: Vec<Option<rustgram::telegram::messaging::InlineThumb>> =
                    results.iter().map(|r| r.thumb.clone()).collect();
                tokio::task::spawn_blocking(move || {
                    thumbs_in
                        .iter()
                        .take(20)
                        .map(|thumb| match thumb {
                            Some(rustgram::telegram::messaging::InlineThumb::Url(url)) => {
                                fetch_inline_thumb(url)
                            }
                            Some(rustgram::telegram::messaging::InlineThumb::Bytes(bytes)) => {
                                decode_image(bytes, "photo", 96)
                            }
                            None => None,
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default()
            }
            Err(_) => Vec::new(),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if current_token(&active).as_ref() != Some(&token) {
                return;
            }
            match result {
                Ok((query_id, results)) => {
                    if let Ok(mut active_ref) = active.lock() {
                        active_ref.inline_query_id = query_id;
                        active_ref.inline_results = results
                            .iter()
                            .map(|r| (r.id.clone(), r.title.clone()))
                            .collect();
                    }
                    let rows = results
                        .into_iter()
                        .enumerate()
                        .map(|(index, result)| {
                            let thumb = thumbs.get(index).cloned().flatten();
                            InlineRow {
                                index: index as i32,
                                title: result.title.into(),
                                description: result.description.into(),
                                has_thumb: thumb.is_some(),
                                thumb: thumb.as_ref().map(thumb_to_image).unwrap_or_default(),
                            }
                        })
                        .collect::<Vec<_>>();
                    ui.set_inline_rows(ModelRc::new(VecModel::from(rows)));
                    ui.set_inline_open(true);
                }
                Err(error) => ui.set_error(error.message.into()),
            }
        });
    });
}

pub(crate) fn spawn_show_story(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    dir: std::path::PathBuf,
    generation: u64,
) {
    let snapshot = {
        let Ok(active_ref) = active.lock() else {
            return;
        };
        let (Some(account), Some(chat_id), Some(story_id)) = (
            active_ref.account.clone(),
            active_ref.story_chat.clone(),
            active_ref.story_ids.get(active_ref.story_pos).copied(),
        ) else {
            return;
        };
        if active_ref.story_generation != generation {
            return;
        }
        let item = active_ref.story_items.get(active_ref.story_pos);
        (
            account,
            chat_id,
            story_id,
            active_ref.story_pos,
            active_ref.story_ids.len(),
            active_ref.story_title.clone(),
            item.map(|item| item.caption.clone()).unwrap_or_default(),
            item.map(|item| item.outgoing).unwrap_or(false),
            item.map(|item| item.pinned).unwrap_or(false),
            item.map(|item| {
                item.areas
                    .iter()
                    .map(|area| (area.label.clone(), area.url.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        )
    };
    let (account, chat_id, story_id, pos, total, title, caption, outgoing, pinned, areas) =
        snapshot;
    handle.spawn(async move {
        enum StoryLoad {
            Photo(MediaThumb),
            Video {
                poster: MediaThumb,
                file: std::path::PathBuf,
                width: u32,
                height: u32,
                fps: f64,
                duration: f64,
            },
        }
        let loaded: Result<StoryLoad, String> = async {
            let asset = state.story_asset(&account, &chat_id, story_id).await?;
            let bytes = rustgram::telegram::media_store::read_media_chunk(
                native_host::State::new(&state),
                account.clone(),
                asset.id.clone(),
                0,
                64 * 1024 * 1024,
            )
            .await?;
            if asset.kind == "photo" {
                decode_image(&bytes, "photo", 1080)
                    .ok_or_else(|| "Could not decode this story photo.".to_owned())
                    .map(StoryLoad::Photo)
            } else {
                let _ = tokio::fs::create_dir_all(&dir).await;
                let tmp = dir.join(format!("story-{}.dat", asset.id));
                tokio::fs::write(&tmp, &bytes)
                    .await
                    .map_err(|error| format!("Could not write the story file: {error}"))?;
                let frame_path = tmp.clone();
                let frame = tokio::task::spawn_blocking(move || first_frame_png(&frame_path))
                    .await
                    .ok()
                    .flatten();
                let poster = frame
                    .and_then(|png| decode_image(&png, "photo", 1080))
                    .ok_or_else(|| "Could not decode this story video.".to_owned())?;
                let probe_path = tmp.clone();
                let probe = tokio::task::spawn_blocking(move || probe_media(&probe_path))
                    .await
                    .ok()
                    .and_then(|result| result.ok());
                let (width, height, fps, duration) = match &probe {
                    Some(info) => {
                        let (w, h) = fit_dims(info.width, info.height, true);
                        let fps = if info.fps.is_finite() && info.fps > 0.0 {
                            info.fps.min(30.0)
                        } else {
                            24.0
                        };
                        (w, h, fps, info.duration)
                    }
                    None => (poster.width, poster.height, 24.0, 0.0),
                };
                Ok(StoryLoad::Video {
                    poster,
                    file: tmp,
                    width,
                    height,
                    fps,
                    duration,
                })
            }
        }
        .await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let Ok(mut active_ref) = active.lock() else {
                return;
            };
            if !active_ref.story_matches(generation, &account, &chat_id, story_id) {
                if let Ok(StoryLoad::Video { file, .. }) = loaded {
                    let _ = std::fs::remove_file(file);
                }
                return;
            }
            if loaded.is_ok() {
                ui.set_story_loading(false);
                ui.set_displayed_story_id(story_id);
                ui.set_story_reply_text("".into());
                ui.set_story_reply_status("".into());
            }
            match loaded {
                Ok(StoryLoad::Photo(thumb)) => {
                    if let Some(mut session) = active_ref.story_video.take() {
                        stop_story_video(&mut session);
                    }
                    ui.set_story_is_video(false);
                    ui.set_story_image(thumb_to_image(&thumb));
                    ui.set_story_title(title.into());
                    ui.set_story_caption(caption.into());
                    ui.set_story_index_text(format!("{} of {}", pos + 1, total).into());
                    ui.set_story_outgoing(outgoing);
                    ui.set_story_pinned(pinned);
                    ui.set_story_areas(ModelRc::new(VecModel::from(
                        areas
                            .into_iter()
                            .map(|(label, url)| AreaRow {
                                label: label.into(),
                                url: url.into(),
                            })
                            .collect::<Vec<_>>(),
                    )));
                    ui.set_story_open(true);
                }
                Ok(StoryLoad::Video {
                    poster,
                    file,
                    width,
                    height,
                    fps,
                    duration,
                }) => {
                    if let Some(mut session) = active_ref.story_video.take() {
                        stop_story_video(&mut session);
                    }
                    ui.set_story_image(thumb_to_image(&poster));
                    match spawn_video_decoder(&file, 0.0, width, height, fps) {
                        Ok((child, rx)) => {
                            active_ref.story_video = Some(Box::new(VideoSession {
                                source_path: file,
                                wav_path: None,
                                child: Some(child),
                                rx: Some(rx),
                                width,
                                height,
                                fps,
                                duration,
                                frames_shown: 0,
                                playing: true,
                                muted: true,
                                ended: false,
                            }));
                            ui.set_story_is_video(true);
                        }
                        Err(_) => {
                            ui.set_story_is_video(false);
                            let _ = std::fs::remove_file(&file);
                        }
                    }
                    ui.set_story_title(title.into());
                    ui.set_story_caption(caption.into());
                    ui.set_story_index_text(format!("{} of {}", pos + 1, total).into());
                    ui.set_story_outgoing(outgoing);
                    ui.set_story_pinned(pinned);
                    ui.set_story_areas(ModelRc::new(VecModel::from(
                        areas
                            .into_iter()
                            .map(|(label, url)| AreaRow {
                                label: label.into(),
                                url: url.into(),
                            })
                            .collect::<Vec<_>>(),
                    )));
                    ui.set_story_open(true);
                }
                Err(error) => {
                    ui.set_story_loading(false);
                    if ui.get_story_open() {
                        let displayed = ui.get_displayed_story_id();
                        if let Some(old) =
                            active_ref.story_ids.iter().position(|id| *id == displayed)
                        {
                            active_ref.story_pos = old;
                        }
                        ui.set_story_reply_status(error.into());
                    } else {
                        ui.set_error(error.into());
                    }
                }
            }
        });
    });
}

pub(crate) fn stop_story_video(session: &mut VideoSession) {
    if let Some(child) = session.child.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
    session.child = None;
    session.rx = None;
    let _ = std::fs::remove_file(&session.source_path);
}

pub(crate) fn spawn_video_decoder(
    path: &std::path::Path,
    start: f64,
    width: u32,
    height: u32,
    fps: f64,
) -> Result<(std::process::Child, std::sync::mpsc::Receiver<Vec<u8>>), String> {
    use std::io::Read as _;
    let filter = format!("scale={width}:{height}:flags=lanczos,fps={fps:.3}");
    let mut command = std::process::Command::new("ffmpeg");
    command.args(["-v", "error"]);
    if start > 0.01 {
        command.arg("-ss").arg(format!("{start:.3}"));
    }
    command
        .arg("-i")
        .arg(path)
        .args(["-vf", &filter, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().map_err(|error| ffmpeg_missing(&error))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "FFmpeg produced no output.".to_owned())?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(3);
    let frame_size = (width * height * 3) as usize;
    std::thread::spawn(move || {
        let mut buffer = vec![0u8; frame_size];
        loop {
            if stdout.read_exact(&mut buffer).is_err() {
                break;
            }
            if tx.send(buffer.clone()).is_err() {
                break;
            }
        }
    });
    Ok((child, rx))
}

pub(crate) fn fit_dims(width: u32, height: u32, original: bool) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (640, 360);
    }
    let (max_w, max_h) = if original {
        (1920.0, 1080.0)
    } else {
        (854.0, 480.0)
    };
    let scale = (max_w / f64::from(width))
        .min(max_h / f64::from(height))
        .min(1.0);
    let scaled_w = ((width as f64 * scale) as u32) & !1;
    let scaled_h = ((height as f64 * scale) as u32) & !1;
    (scaled_w.max(2), scaled_h.max(2))
}

pub(crate) fn rgb_to_image(rgb: &[u8], width: u32, height: u32) -> slint::Image {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for pixel in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(pixel);
        rgba.push(255);
    }
    let buffer =
        slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, width, height);
    slint::Image::from_rgba8(buffer)
}

pub(crate) async fn ensure_playback_file(
    state: &Arc<TelegramState>,
    account: &str,
    chat: &str,
    message_id: i32,
    dir: &std::path::Path,
) -> Result<
    (
        std::path::PathBuf,
        String,
        rustgram::telegram::media_library::MessageMedia,
    ),
    String,
> {
    use tokio::io::AsyncWriteExt as _;
    let mut media = rustgram::telegram::media_library::get_cached_message_media(
        native_host::State::new(state),
        account.to_owned(),
        chat.to_owned(),
        message_id,
    )
    .await
    .ok()
    .flatten();
    if media
        .as_ref()
        .and_then(|media| media.asset_id.clone())
        .is_none()
    {
        rustgram::telegram::media_library::cache_message_media(
            native_host::State::new(state),
            account.to_owned(),
            chat.to_owned(),
            message_id,
            false,
        )
        .await?;
        media = rustgram::telegram::media_library::get_cached_message_media(
            native_host::State::new(state),
            account.to_owned(),
            chat.to_owned(),
            message_id,
        )
        .await
        .ok()
        .flatten();
    }
    let media = media.ok_or_else(|| "This media is not available yet.".to_owned())?;
    let asset_id = media
        .asset_id
        .clone()
        .ok_or_else(|| "This media is still downloading.".to_owned())?;
    let extension = media
        .name
        .rsplit('.')
        .next()
        .filter(|value| !value.is_empty() && value.len() <= 8)
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_else(|| ".bin".to_owned());
    let path = dir.join(format!("{asset_id}{extension}"));
    if let Ok(metadata) = tokio::fs::metadata(&path).await {
        if media.size >= 0 && metadata.len() == media.size as u64 {
            return Ok((path, asset_id, media));
        }
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| format!("Could not create the playback cache: {error}"))?;
    let mut file = tokio::fs::File::create(&path)
        .await
        .map_err(|error| format!("Could not create the playback file: {error}"))?;
    let total = media.size.max(0) as u64;
    let mut offset = 0u64;
    loop {
        let want = 1024 * 1024usize;
        let bytes = rustgram::telegram::media_store::read_media_chunk(
            native_host::State::new(state),
            account.to_owned(),
            asset_id.clone(),
            offset,
            want,
        )
        .await?;
        if bytes.is_empty() {
            break;
        }
        file.write_all(&bytes)
            .await
            .map_err(|error| format!("Could not write the playback file: {error}"))?;
        offset += bytes.len() as u64;
        if (bytes.len() as u64) < want as u64 || (total > 0 && offset >= total) {
            break;
        }
    }
    file.flush()
        .await
        .map_err(|error| format!("Could not finish the playback file: {error}"))?;
    Ok((path, asset_id, media))
}

async fn start_audio_playback(
    state: &Arc<TelegramState>,
    playback: &SharedPlayback,
    engine: &SharedEngine,
    dir: &std::path::Path,
    account: &str,
    chat: &str,
    message_id: i32,
) -> Result<(String, f64), String> {
    stop_playback(playback, engine);
    let (source_path, asset_id, media) =
        ensure_playback_file(state, account, chat, message_id, dir).await?;
    let wav_path = dir.join(format!("{asset_id}.wav"));
    {
        let input = source_path.clone();
        let output = wav_path.clone();
        tokio::task::spawn_blocking(move || transcode_to_wav(&input, &output))
            .await
            .map_err(|error| error.to_string())??;
    }
    let duration = {
        let path = wav_path.clone();
        let probed = tokio::task::spawn_blocking(move || probe_duration(&path))
            .await
            .unwrap_or(0.0);
        if probed > 0.0 {
            probed
        } else {
            media.duration.max(0.0)
        }
    };
    {
        let mut engine_ref = engine.lock().unwrap_or_else(|error| error.into_inner());
        if let Err(error) = engine_ref.play_at(&wav_path, 0.0, 1.0, false) {
            remove_quiet(&wav_path);
            remove_quiet(&source_path);
            return Err(error);
        }
    }
    let title = if media.name.is_empty() {
        "Audio message".to_owned()
    } else {
        media.name.clone()
    };
    let session = AudioSession {
        message_id,
        wav_path,
        source_path,
        duration,
        base_pos: 0.0,
        since: Some(std::time::Instant::now()),
        playing: true,
        muted: false,
    };
    *playback.lock().unwrap_or_else(|error| error.into_inner()) =
        PlaybackState::Audio(Box::new(session));
    Ok((title, duration))
}

pub(crate) fn seek_video_locked(
    session: &mut VideoSession,
    engine: &SharedEngine,
    to: f64,
) -> Result<(), String> {
    if let Some(mut child) = session.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    session.rx = None;
    let (child, rx) = spawn_video_decoder(
        &session.source_path.clone(),
        to,
        session.width,
        session.height,
        session.fps,
    )?;
    session.child = Some(child);
    session.rx = Some(rx);
    session.frames_shown = (to.max(0.0) * session.fps) as u64;
    session.ended = false;
    if let Some(wav) = session.wav_path.clone() {
        let volume = if session.muted { 0.0 } else { 1.0 };
        if let Ok(mut engine_ref) = engine.lock() {
            let _ = engine_ref.play_at(&wav, to, volume, !session.playing);
        }
    }
    Ok(())
}

pub(crate) struct VideoJob {
    pub(crate) state: Arc<TelegramState>,
    pub(crate) playback: SharedPlayback,
    pub(crate) engine: SharedEngine,
    pub(crate) dir: std::path::PathBuf,
    pub(crate) account: String,
    pub(crate) chat: String,
    pub(crate) message_id: i32,
    pub(crate) original: bool,
}

async fn start_video_playback(job: VideoJob) -> Result<(String, f64), String> {
    let VideoJob {
        state,
        playback,
        engine,
        dir,
        account,
        chat,
        message_id,
        original,
    } = job;
    let state = &state;
    let playback = &playback;
    let engine = &engine;
    let dir = dir.as_path();
    let account = account.as_str();
    let chat = chat.as_str();
    stop_playback(playback, engine);
    let (source_path, asset_id, media) =
        ensure_playback_file(state, account, chat, message_id, dir).await?;
    let probe = {
        let input = source_path.clone();
        tokio::task::spawn_blocking(move || probe_media(&input))
            .await
            .map_err(|error| error.to_string())??
    };
    if probe.width == 0 {
        remove_quiet(&source_path);
        return Err("This file has no video track.".to_owned());
    }
    let (width, height) = fit_dims(probe.width, probe.height, original);
    let fps = probe.fps.clamp(1.0, 60.0);
    let mut wav_path = None;
    if probe.has_audio {
        let wav = dir.join(format!("{asset_id}.wav"));
        let input = source_path.clone();
        let output = wav.clone();
        let transcoded =
            tokio::task::spawn_blocking(move || transcode_to_wav(&input, &output)).await;
        if matches!(transcoded, Ok(Ok(()))) {
            wav_path = Some(wav);
        }
    }
    let (child, rx) = spawn_video_decoder(&source_path, 0.0, width, height, fps)?;
    if let Some(wav) = &wav_path {
        let mut engine_ref = engine.lock().unwrap_or_else(|error| error.into_inner());
        if let Err(error) = engine_ref.play_at(wav, 0.0, 1.0, false) {
            eprintln!("[playback] video soundtrack unavailable: {error}");
        }
    }
    let title = if media.name.is_empty() {
        "Video message".to_owned()
    } else {
        media.name.clone()
    };
    let session = VideoSession {
        source_path,
        wav_path,
        child: Some(child),
        rx: Some(rx),
        width,
        height,
        fps,
        duration: probe.duration.max(0.0),
        frames_shown: 0,
        playing: true,
        muted: false,
        ended: false,
    };
    *playback.lock().unwrap_or_else(|error| error.into_inner()) =
        PlaybackState::Video(Box::new(session));
    Ok((title, probe.duration.max(0.0)))
}

pub(crate) fn playback_handles(
    active: &SharedActiveChat,
) -> Option<(SharedPlayback, SharedEngine)> {
    active.lock().ok().map(|active_ref| {
        (
            active_ref.playback.clone(),
            active_ref.playback_engine.clone(),
        )
    })
}

pub(crate) fn toggle_audio_session(
    playback: &SharedPlayback,
    engine: &SharedEngine,
) -> Option<bool> {
    enum Act {
        Pause,
        Resume,
        Restart(std::path::PathBuf, f32),
    }
    let (act, playing) = {
        let Ok(mut state) = playback.lock() else {
            return None;
        };
        let PlaybackState::Audio(session) = &mut *state else {
            return None;
        };
        if session.playing {
            session.base_pos = session.position();
            session.since = None;
            session.playing = false;
            (Act::Pause, false)
        } else if session.duration > 0.0 && session.position() >= session.duration - 0.05 {
            session.base_pos = 0.0;
            session.since = Some(std::time::Instant::now());
            session.playing = true;
            (
                Act::Restart(session.wav_path.clone(), session.volume()),
                true,
            )
        } else {
            session.since = Some(std::time::Instant::now());
            session.playing = true;
            (Act::Resume, true)
        }
    };
    if let Ok(mut engine_ref) = engine.lock() {
        match act {
            Act::Pause => engine_ref.pause(),
            Act::Resume => engine_ref.resume(),
            Act::Restart(path, volume) => {
                let _ = engine_ref.play_at(&path, 0.0, volume, false);
            }
        }
    }
    Some(playing)
}

pub(crate) struct PlayAudioJob {
    pub(crate) state: Arc<TelegramState>,
    pub(crate) playback: SharedPlayback,
    pub(crate) engine: SharedEngine,
    pub(crate) dir: std::path::PathBuf,
    pub(crate) active: SharedActiveChat,
    pub(crate) ui_weak: Weak<AppWindow>,
    pub(crate) token: ViewToken,
    pub(crate) message_id: i32,
}

pub(crate) static NOTIFICATION_SOUND: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

#[cfg(windows)]
fn play_alert_sound() {
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut std::ffi::c_void, flags: u32) -> i32;
    }
    // SND_ALERT | SND_ASYNC: play the system default alert sound.
    unsafe {
        PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0x2000 | 0x0001);
    }
}

#[cfg(not(windows))]
fn play_alert_sound() {}

fn show_toast(summary: String, body: String) {
    std::thread::spawn(move || {
        if NOTIFICATION_SOUND.load(std::sync::atomic::Ordering::SeqCst) {
            play_alert_sound();
        }
        let result = notify_rust::Notification::new()
            .summary(&summary)
            .body(&body)
            .show();
        if let Err(error) = result {
            eprintln!("[notify] toast failed: {error}");
        }
    });
}

pub(crate) fn copy_to_clipboard(text: String) {
    std::thread::spawn(move || {
        use std::io::Write as _;
        let spawned = std::process::Command::new("clip")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = spawned {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    });
}

pub(crate) fn open_url_external(url: String) {
    std::thread::spawn(move || {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .status();
    });
}

pub(crate) fn spawn_play_audio(handle: &tokio::runtime::Handle, job: PlayAudioJob) {
    let PlayAudioJob {
        state,
        playback,
        engine,
        dir,
        active,
        ui_weak,
        token,
        message_id,
    } = job;
    handle.spawn(async move {
        let result = start_audio_playback(
            &state,
            &playback,
            &engine,
            &dir,
            &token.account,
            &token.chat,
            message_id,
        )
        .await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if current_token(&active).as_ref() != Some(&token) {
                return;
            }
            match result {
                Ok((title, duration)) => {
                    ui.set_audio_open(true);
                    ui.set_audio_title(title.into());
                    ui.set_audio_duration(duration as f32);
                    ui.set_audio_position(0.0);
                    ui.set_audio_time_text(format!("0:00 / {}", fmt_time(duration)).into());
                    ui.set_audio_playing(true);
                    ui.set_audio_muted(false);
                    ui.set_viewer_is_video(false);
                    ui.set_viewer_playing(false);
                }
                Err(error) => ui.set_error(error.into()),
            }
        });
    });
}

pub(crate) fn appearance_update<F>(
    handle: &tokio::runtime::Handle,
    store: local_data::appearance::AppearanceState,
    ui_weak: Weak<AppWindow>,
    active: SharedActiveChat,
    chat_list: SharedChatList,
    mutate: F,
) where
    F: FnOnce(&mut local_data::appearance::AppearanceSettings) + Send + 'static,
{
    handle.spawn(async move {
        let Ok(mut settings) = store.get().await else {
            return;
        };
        mutate(&mut settings);
        let applied = store.set(settings).await.unwrap_or_default();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            apply_appearance(&ui, &applied);
            if let Ok(mut state_ref) = chat_list.lock() {
                state_ref.sort = applied.chat_sort.clone();
            }
            set_folders_model(&ui, &chat_list);
            refresh_visible(&ui, &active, &chat_list);
        });
    });
}

fn contact_rows(users: Vec<rustgram::telegram::social::ManagedUser>) -> Vec<ContactRow> {
    users
        .into_iter()
        .enumerate()
        .map(|(index, user)| {
            let subtitle = user
                .username
                .as_deref()
                .map(|username| format!("@{username}"))
                .or_else(|| user.phone.clone())
                .unwrap_or_default();
            ContactRow {
                id: user.id.clone().into(),
                name: user.display_name.clone().into(),
                subtitle: subtitle.into(),
                initials: initials(&user.display_name).into(),
                tint: avatar_tint(index),
            }
        })
        .collect()
}

pub(crate) fn spawn_load_contacts_and_blocked(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
) {
    let Some(account) = current_account(&active) else {
        return;
    };
    handle.spawn(async move {
        let contacts = rustgram::telegram::contacts::list_contacts(
            native_host::State::new(&state),
            account.clone(),
        )
        .await
        .unwrap_or_default();
        let blocked = rustgram::telegram::contacts::list_blocked(
            native_host::State::new(&state),
            account,
            0,
            50,
        )
        .await
        .map(|page| page.items)
        .unwrap_or_default();
        let contact_vec = contact_rows(contacts.into_iter().map(|p| p.user).collect());
        let blocked_rows = contact_rows(blocked);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            ui.set_contact_list(ModelRc::new(VecModel::from(contact_vec)));
            ui.set_blocked_rows(ModelRc::new(VecModel::from(blocked_rows)));
        });
    });
}

pub(crate) fn session_rows(
    info: &rustgram::telegram::security::ActiveSessionsInfo,
) -> Vec<SessionRow> {
    info.sessions
        .iter()
        .map(|session| SessionRow {
            id: session.id.clone().into(),
            label: format!("{} · {}", session.device_model, session.platform).into(),
            meta: format!(
                "{} · {} · last active {}",
                session.location,
                session.ip_address,
                chat_time(session.last_active_date)
            )
            .into(),
            current: session.current,
        })
        .collect()
}

pub(crate) fn qr_image(data: &str) -> Option<slint::Image> {
    let code = qrcodegen::QrCode::encode_text(data, qrcodegen::QrCodeEcc::Medium).ok()?;
    let border = 4i32;
    let size = (code.size() + border * 2) as u32;
    let scale = 8u32;
    let dim = size * scale;
    let mut rgba = vec![255u8; (dim * dim * 4) as usize];
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = (x + border) as u32 * scale + dx;
                        let py = (y + border) as u32 * scale + dy;
                        let i = ((py * dim + px) * 4) as usize;
                        rgba[i] = 0;
                        rgba[i + 1] = 0;
                        rgba[i + 2] = 0;
                    }
                }
            }
        }
    }
    Some(slint::Image::from_rgba8(slint::SharedPixelBuffer::<
        slint::Rgba8Pixel,
    >::clone_from_slice(
        &rgba, dim, dim
    )))
}

// --- Photo/video editor state and rendering. ---

#[derive(Default)]
pub(crate) struct EditorShared {
    pub(crate) path: Option<std::path::PathBuf>,
    pub(crate) is_video: bool,
    pub(crate) image: Option<image::DynamicImage>,
    pub(crate) strokes: Vec<Vec<(f32, f32)>>,
    pub(crate) current: Vec<(f32, f32)>,
}

pub(crate) type SharedEditor = Arc<Mutex<EditorShared>>;

pub(crate) fn apply_editor_ops(
    source: &image::DynamicImage,
    rotate: i32,
    flip: bool,
    crop_square: bool,
    brighten: i32,
    strokes: &[Vec<(f32, f32)>],
) -> image::DynamicImage {
    let mut out = source.clone();
    if crop_square {
        let size = out.width().min(out.height());
        if size > 0 {
            out = out.crop_imm(
                (out.width() - size) / 2,
                (out.height() - size) / 2,
                size,
                size,
            );
        }
    }
    for _ in 0..rotate.rem_euclid(4) {
        out = out.rotate90();
    }
    if flip {
        out = out.fliph();
    }
    if brighten != 0 {
        out = out.brighten(brighten);
    }
    if !strokes.iter().all(|stroke| stroke.is_empty()) {
        let mut rgb = out.to_rgb8();
        let (w, h) = (rgb.width() as f32, rgb.height() as f32);
        let thickness = (w / 240.0).clamp(1.0, 6.0);
        let color = image::Rgb([230u8, 57u8, 70u8]);
        let draw_stroke = |rgb: &mut image::RgbImage, stroke: &[(f32, f32)]| {
            for pair in stroke.windows(2) {
                let (x1, y1) = (pair[0].0 * w, pair[0].1 * h);
                let (x2, y2) = (pair[1].0 * w, pair[1].1 * h);
                for offset in [-thickness / 2.0, 0.0, thickness / 2.0] {
                    imageproc::drawing::draw_line_segment_mut(
                        rgb,
                        (x1 + offset, y1),
                        (x2 + offset, y2),
                        color,
                    );
                }
            }
        };
        for stroke in strokes {
            draw_stroke(&mut rgb, stroke);
        }
        out = image::DynamicImage::ImageRgb8(rgb);
    }
    out
}

pub(crate) fn render_editor_preview(ui: &AppWindow, shared: &SharedEditor) {
    let Ok(slot) = shared.lock() else { return };
    let Some(source) = &slot.image else {
        return;
    };
    let mut strokes = slot.strokes.clone();
    if !slot.current.is_empty() {
        strokes.push(slot.current.clone());
    }
    let base = source.thumbnail(720, 720);
    let edited = apply_editor_ops(
        &base,
        ui.get_ed_rotate(),
        ui.get_ed_flip(),
        ui.get_ed_crop_square(),
        ui.get_ed_brighten(),
        &strokes,
    );
    let thumb = edited.thumbnail(720, 720).to_rgba8();
    ui.set_editor_image(thumb_to_image(&MediaThumb {
        rgba: thumb.as_raw().clone(),
        width: thumb.width(),
        height: thumb.height(),
        kind: "photo".to_owned(),
    }));
}

pub(crate) fn open_editor_with_image(
    ui: &AppWindow,
    shared: &SharedEditor,
    path: Option<std::path::PathBuf>,
    is_video: bool,
    image: image::DynamicImage,
    duration: f64,
) {
    if let Ok(mut slot) = shared.lock() {
        *slot = EditorShared {
            path,
            is_video,
            image: Some(image),
            strokes: Vec::new(),
            current: Vec::new(),
        };
    }
    ui.set_editor_is_video(is_video);
    ui.set_ed_rotate(0);
    ui.set_ed_flip(false);
    ui.set_ed_crop_square(false);
    ui.set_ed_brighten(0);
    ui.set_ed_draw(false);
    ui.set_ed_trim_start(0.0);
    ui.set_ed_trim_end(duration as f32);
    ui.set_ed_duration(duration as f32);
    ui.set_editor_open(true);
    render_editor_preview(ui, shared);
}

// --- Clipboard paste (files and bitmaps) for the composer. ---

pub(crate) enum ClipboardPaste {
    Image(image::DynamicImage),
    Files(Vec<std::path::PathBuf>),
}

#[cfg(windows)]
fn u16le(bytes: &[u8], offset: usize) -> Option<u16> {
    bytes
        .get(offset..offset + 2)
        .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
}

#[cfg(windows)]
fn u32le(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..offset + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(windows)]
fn i32le(bytes: &[u8], offset: usize) -> Option<i32> {
    u32le(bytes, offset).map(|value| value as i32)
}

#[cfg(windows)]
fn parse_drop_files(bytes: &[u8]) -> Option<Vec<std::path::PathBuf>> {
    let p_files = u32le(bytes, 0)? as usize;
    let f_wide = u32le(bytes, 16)? != 0;
    if p_files >= bytes.len() {
        return None;
    }
    let mut paths = Vec::new();
    let mut pos = p_files;
    loop {
        if f_wide {
            let mut units = Vec::new();
            let mut cursor = pos;
            loop {
                let unit = u16le(bytes, cursor)?;
                cursor += 2;
                if unit == 0 {
                    break;
                }
                units.push(unit);
            }
            if units.is_empty() {
                break;
            }
            paths.push(std::path::PathBuf::from(String::from_utf16_lossy(&units)));
            pos = cursor;
        } else {
            let mut raw = Vec::new();
            let mut cursor = pos;
            loop {
                let byte = *bytes.get(cursor)?;
                cursor += 1;
                if byte == 0 {
                    break;
                }
                raw.push(byte);
            }
            if raw.is_empty() {
                break;
            }
            paths.push(std::path::PathBuf::from(
                String::from_utf8_lossy(&raw).into_owned(),
            ));
            pos = cursor;
        }
    }
    Some(paths)
}

#[cfg(windows)]
fn parse_dib(bytes: &[u8]) -> Option<image::DynamicImage> {
    let header_size = u32le(bytes, 0)? as usize;
    if header_size < 40 || bytes.len() < header_size {
        return None;
    }
    let width = i32le(bytes, 4)?;
    let height_raw = i32le(bytes, 8)?;
    let planes = u16le(bytes, 12)?;
    let bits = u16le(bytes, 14)?;
    let compression = u32le(bytes, 16)?;
    if width <= 0
        || height_raw == 0
        || planes != 1
        || compression != 0
        || (bits != 24 && bits != 32)
    {
        return None;
    }
    let width = width as usize;
    let height = height_raw.unsigned_abs() as usize;
    let stride = (width * bits as usize).div_ceil(32) * 4;
    if bytes.len() < header_size + stride * height {
        return None;
    }
    let mut rgb = image::RgbImage::new(width as u32, height as u32);
    let top_down = height_raw < 0;
    for y in 0..height {
        let src_y = if top_down { y } else { height - 1 - y };
        let row = header_size + src_y * stride;
        for x in 0..width {
            let index = if bits == 32 { row + x * 4 } else { row + x * 3 };
            let (blue, green, red) = (bytes[index], bytes[index + 1], bytes[index + 2]);
            rgb.put_pixel(x as u32, y as u32, image::Rgb([red, green, blue]));
        }
    }
    Some(image::DynamicImage::ImageRgb8(rgb))
}

#[cfg(windows)]
unsafe fn clipboard_bytes(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    let pointer = unsafe { GlobalLock(handle) };
    if pointer.is_null() {
        return None;
    }
    let length = unsafe { GlobalSize(handle) };
    let data = if length == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) }.to_vec()
    };
    unsafe { GlobalUnlock(handle) };
    Some(data)
}

#[cfg(windows)]
pub(crate) fn read_clipboard_paste() -> Option<ClipboardPaste> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW,
    };
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;
    let read = || -> Option<ClipboardPaste> {
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) != 0 {
                let handle = GetClipboardData(CF_HDROP);
                if !handle.is_null() {
                    if let Some(bytes) = clipboard_bytes(handle) {
                        if let Some(paths) = parse_drop_files(&bytes) {
                            if !paths.is_empty() {
                                return Some(ClipboardPaste::Files(paths));
                            }
                        }
                    }
                }
            }
            let png_name: Vec<u16> = "PNG".encode_utf16().chain([0]).collect();
            let png_format = RegisterClipboardFormatW(png_name.as_ptr());
            if png_format != 0 && IsClipboardFormatAvailable(png_format) != 0 {
                let handle = GetClipboardData(png_format);
                if !handle.is_null() {
                    if let Some(bytes) = clipboard_bytes(handle) {
                        if let Ok(image) = image::load_from_memory(&bytes) {
                            return Some(ClipboardPaste::Image(image));
                        }
                    }
                }
            }
            for format in [CF_DIBV5, CF_DIB] {
                if IsClipboardFormatAvailable(format) != 0 {
                    let handle = GetClipboardData(format);
                    if !handle.is_null() {
                        if let Some(bytes) = clipboard_bytes(handle) {
                            if let Some(image) = parse_dib(&bytes) {
                                return Some(ClipboardPaste::Image(image));
                            }
                        }
                    }
                }
            }
            None
        }
    };
    if unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
        return None;
    }
    let result = read();
    unsafe { CloseClipboard() };
    result
}

#[cfg(not(windows))]
fn read_clipboard_paste() -> Option<ClipboardPaste> {
    None
}

pub(crate) fn spawn_poll_vote(handle: &tokio::runtime::Handle, job: PollVoteJob) {
    let PollVoteJob {
        state,
        host,
        active,
        ui_weak,
        token,
        message_id,
        positions,
        oldest,
    } = job;
    handle.spawn(async move {
        let result = state
            .vote_poll(&token.account, &token.chat, message_id, positions, &host)
            .await;
        let page = if result.is_ok() {
            load_messages(&state, &token.account, &token.chat, oldest)
                .await
                .ok()
        } else {
            None
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let Ok(mut active_ref) = active.lock() else {
                return;
            };
            if !active_ref.matches(&token) {
                return;
            }
            match result {
                Ok(_) => {
                    if let Some(page) = page {
                        apply_history(&ui, &mut active_ref, page, 0);
                    }
                }
                Err(error) => ui.set_error(error.message.into()),
            }
        });
    });
}

pub(crate) fn fmt_bytes(bytes: i64) -> String {
    let bytes = bytes.max(0) as f64;
    if bytes < 1024.0 {
        format!("{} B", bytes as i64)
    } else if bytes < 1024.0 * 1024.0 {
        format!("{:.1} KB", bytes / 1024.0)
    } else if bytes < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", bytes / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes / (1024.0 * 1024.0 * 1024.0))
    }
}

pub(crate) fn download_rows(
    items: &[rustgram::telegram::downloads::DownloadItem],
) -> Vec<DownloadRow> {
    use rustgram::telegram::downloads::DownloadState;
    items
        .iter()
        .map(|item| {
            let state = match item.state {
                DownloadState::Queued => "Queued",
                DownloadState::Downloading => "Downloading",
                DownloadState::Paused => "Paused",
                DownloadState::Completed => "Completed",
                DownloadState::Failed => "Failed",
                DownloadState::Cancelled => "Cancelled",
            };
            let percent = if item.total > 0 {
                (item.transferred as f32 * 100.0 / item.total as f32).clamp(0.0, 100.0)
            } else if matches!(item.state, DownloadState::Completed) {
                100.0
            } else {
                0.0
            };
            let mut meta = format!(
                "{state} · {} of {}",
                fmt_bytes(item.transferred as i64),
                fmt_bytes(item.total as i64)
            );
            if let Some(error) = &item.error {
                meta.push_str(&format!(" · {error}"));
            }
            DownloadRow {
                id: item.id.clone().into(),
                name: item.file_name.clone().into(),
                meta: meta.into(),
                percent,
                state: state.into(),
                can_cancel: item.can_cancel,
                can_pause: item.can_cancel
                    && matches!(
                        item.state,
                        DownloadState::Queued | DownloadState::Downloading
                    ),
                can_retry: item.can_retry,
            }
        })
        .collect()
}

pub(crate) type SharedCatalog =
    Arc<Mutex<Vec<rustgram::telegram::media_library::MediaCatalogItem>>>;

pub(crate) struct CatalogJob {
    pub(crate) state: Arc<TelegramState>,
    pub(crate) active: SharedActiveChat,
    pub(crate) ui_weak: Weak<AppWindow>,
    pub(crate) catalog_items: SharedCatalog,
    pub(crate) tab: String,
    pub(crate) query: String,
    pub(crate) pack: String,
}

pub(crate) fn spawn_load_catalog(handle: &tokio::runtime::Handle, job: CatalogJob) {
    let CatalogJob {
        state,
        active,
        ui_weak,
        catalog_items,
        tab,
        query,
        pack,
    } = job;
    let Some(account) = current_account(&active) else {
        return;
    };
    handle.spawn(async move {
        let search = |kind: String, favorites: bool| {
            let state = state.clone();
            let account = account.clone();
            let query = query.clone();
            let pack = pack.clone();
            let tab = tab.clone();
            async move {
                rustgram::telegram::media_library::search_media_catalog(
                    native_host::State::new(&state),
                    account,
                    kind,
                    query,
                    if tab == "stickers" && !pack.is_empty() {
                        Some(pack)
                    } else {
                        None
                    },
                    favorites,
                )
                .await
            }
        };
        let fetched: Result<Vec<rustgram::telegram::media_library::MediaCatalogItem>, String> =
            match tab.as_str() {
                "gifs" => search("gif".to_owned(), false).await,
                "favorites" => {
                    let mut all: Vec<rustgram::telegram::media_library::MediaCatalogItem> =
                        Vec::new();
                    let mut first_error: Option<String> = None;
                    for kind in ["sticker", "gif"] {
                        match search(kind.to_owned(), true).await {
                            Ok(mut items) => all.append(&mut items),
                            Err(error) => {
                                if first_error.is_none() {
                                    first_error = Some(error);
                                }
                            }
                        }
                    }
                    if all.is_empty() {
                        if let Some(error) = first_error {
                            Err(error)
                        } else {
                            Ok(all)
                        }
                    } else {
                        Ok(all)
                    }
                }
                _ => search("sticker".to_owned(), false).await,
            };
        let packs = if tab == "stickers" {
            rustgram::telegram::media_library::list_sticker_packs(
                native_host::State::new(&state),
                account.clone(),
            )
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        let favorite_ids: std::collections::HashSet<String> = {
            let mut ids = std::collections::HashSet::new();
            if tab != "favorites" {
                for kind in ["sticker", "gif"] {
                    if let Ok(items) = search(kind.to_owned(), true).await {
                        ids.extend(items.into_iter().map(|item| item.id));
                    }
                }
            }
            ids
        };
        let items = fetched.unwrap_or_default();
        let rows: Vec<CatalogRow> = items
            .iter()
            .enumerate()
            .map(|(index, item)| CatalogRow {
                index: index as i32,
                emoji: item.emoji.clone().into(),
                label: item.name.clone().into(),
                favorite: tab == "favorites" || favorite_ids.contains(&item.id),
            })
            .collect();
        if let Ok(mut stored) = catalog_items.lock() {
            *stored = items;
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            ui.set_catalog_rows(ModelRc::new(VecModel::from(rows)));
            if !packs.is_empty() {
                ui.set_sticker_packs(ModelRc::new(VecModel::from(
                    packs
                        .into_iter()
                        .map(|pack| PackRow {
                            short_name: pack.short_name.into(),
                            title: pack.title.into(),
                        })
                        .collect::<Vec<_>>(),
                )));
            }
        });
    });
}

pub(crate) fn spawn_settings_load(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    app_lock: Arc<rustgram::local_data::app_lock::AppLockState>,
    platform: Arc<rustgram::local_data::platform::PlatformState>,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
) {
    let Some(account) = current_account(&active) else {
        return;
    };
    handle.spawn(async move {
        let privacy_rows = fetch_privacy_rows(&state, &account).await;
        let ghost = rustgram::telegram::privacy::get_ghost_settings(
            native_host::State::new(&state),
            account.clone(),
        )
        .await
        .ok();
        let proxy =
            rustgram::telegram::privacy::get_proxy_settings(native_host::State::new(&state))
                .await
                .ok();
        let proxy_status =
            rustgram::telegram::privacy::get_proxy_status(native_host::State::new(&state))
                .await
                .ok()
                .flatten();
        let profile = rustgram::telegram::contacts::get_my_profile(
            native_host::State::new(&state),
            account.clone(),
        )
        .await
        .ok();
        let accounts = state.list_accounts().await.ok();
        let retention = state.get_local_data_settings(&account).await.ok();
        let diagnostics = rustgram::telegram::privacy::get_connection_diagnostics(
            native_host::State::new(&state),
            account.clone(),
        )
        .await
        .ok();
        let lock = app_lock.status().await.ok();
        let media_settings = rustgram::telegram::media_store::get_media_settings(
            native_host::State::new(&state),
            account.clone(),
        )
        .await
        .ok();
        let media_usage = rustgram::telegram::media_store::media_cache_usage(
            native_host::State::new(&state),
            account.clone(),
        )
        .await
        .ok();
        let storage_report = state.storage_report(&account).await.ok();
        let platform_settings = platform.get().await.ok();
        let launch_enabled = rustgram::local_data::platform::launch_on_startup_enabled();
        let links_registered = rustgram::local_data::platform::url_protocols_registered();
        let anti_recall = state.anti_recall_enabled(&account).await;
        let two_factor = state.get_two_factor_status(&account).await.ok();
        let sessions = state.list_active_sessions(&account).await.ok();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Some(rows) = privacy_rows {
                ui.set_privacy_rows(ModelRc::new(VecModel::from(rows)));
            }
            if let Some(ghost) = ghost {
                ui.set_ghost_reads(ghost.hide_read_receipts);
                ui.set_ghost_typing(ghost.hide_typing);
                ui.set_ghost_online(ghost.hide_online);
                ui.set_ghost_dont_read(ghost.dont_read_messages);
                ui.set_ghost_dont_read_stories(ghost.dont_read_stories);
            }
            ui.set_anti_recall(anti_recall);
            if let Some(proxy) = &proxy {
                ui.set_proxy_link(proxy.link.clone().into());
                ui.set_proxy_enabled(proxy.enabled);
            }
            let proxy_text = match (&proxy_status, &proxy) {
                (Some(status), _) => format!(
                    "Active proxy: {}://{}:{}",
                    status.scheme, status.host, status.port
                ),
                (None, Some(proxy)) if proxy.enabled => {
                    "Proxy saved — restart RustGram to apply it.".to_owned()
                }
                _ => "No proxy configured.".to_owned(),
            };
            ui.set_proxy_status(proxy_text.into());
            if let Some(profile) = profile {
                let username = profile.user.username.clone().unwrap_or_default();
                let bio = profile.bio.clone().unwrap_or_default();
                ui.set_profile_name(profile.user.display_name.clone().into());
                ui.set_profile_username(username.clone().into());
                ui.set_profile_bio(bio.clone().into());
                ui.set_edit_first_name(profile.user.display_name.into());
                ui.set_edit_bio(bio.into());
                ui.set_edit_username(username.into());
            }
            if let Some(accounts) = accounts {
                ui.set_accounts(ModelRc::new(VecModel::from(
                    accounts
                        .into_iter()
                        .map(|account| AccountRow {
                            id: account.id.clone().into(),
                            name: account
                                .display_name
                                .unwrap_or_else(|| account.id.clone())
                                .into(),
                            active: account.active,
                        })
                        .collect::<Vec<_>>(),
                )));
            }
            if let Some(retention) = retention {
                ui.set_retention_policy(retention_name(retention.retention).into());
            }
            if let Some(diagnostics) = diagnostics {
                let proxy_part = diagnostics
                    .proxy
                    .as_ref()
                    .map(|proxy| format!("{}://{}:{}", proxy.scheme, proxy.host, proxy.port))
                    .unwrap_or_else(|| "off".to_owned());
                ui.set_diagnostics(
                    format!(
                        "Connection: {}\nProxy: {}\nProtection: SQLCipher (Windows DPAPI)",
                        diagnostics.connection, proxy_part
                    )
                    .into(),
                );
            }
            if let Some(lock) = lock {
                ui.set_lock_enabled(lock.enabled);
                ui.set_lock_auto_seconds(lock.auto_lock_seconds as i32);
                ui.set_lock_on_minimize(lock.lock_on_minimize);
            }
            if let Some(status) = two_factor {
                ui.set_sec_2fa_enabled(status.enabled);
                ui.set_sec_2fa_hint(status.hint.unwrap_or_default().into());
                ui.set_sec_email_pattern(
                    status.email_unconfirmed_pattern.unwrap_or_default().into(),
                );
            }
            if let Some(sessions) = sessions {
                ui.set_session_rows(ModelRc::new(VecModel::from(session_rows(&sessions))));
            }
            if let Some(settings) = media_settings {
                ui.set_ms_photo_quality(settings.photo_quality.clone().into());
                ui.set_ms_video_quality(settings.video_quality.clone().into());
                ui.set_ms_auto_download(settings.auto_download);
                ui.set_ms_photos(settings.photos);
                ui.set_ms_videos(settings.videos);
                ui.set_ms_audio(settings.audio);
                ui.set_ms_documents(settings.documents);
                ui.set_ms_allow_metered(settings.allow_metered);
                ui.set_ms_max_bytes(settings.max_auto_download_bytes as i32);
            }
            if let Some(usage) = media_usage {
                ui.set_media_usage_text(
                    format!(
                        "Media cache: {} in {} files ({} pinned).",
                        fmt_bytes(usage.bytes),
                        usage.files,
                        fmt_bytes(usage.pinned_bytes)
                    )
                    .into(),
                );
            }
            if let Some(report) = storage_report {
                ui.set_storage_report_text(report.into());
            }
            if let Some(settings) = platform_settings {
                ui.set_platform_launch(launch_enabled);
                ui.set_platform_close_tray(settings.close_to_tray);
                CLOSE_TO_TRAY.store(settings.close_to_tray, std::sync::atomic::Ordering::SeqCst);
                ui.set_platform_sound(settings.notification_sound);
                NOTIFICATION_SOUND.store(
                    settings.notification_sound,
                    std::sync::atomic::Ordering::SeqCst,
                );
                ui.set_platform_links_text(
                    if links_registered {
                        "tg:// and telegram:// links open in RustGram."
                    } else {
                        "tg:// links are not registered yet."
                    }
                    .into(),
                );
            }
        });
    });
}

pub(crate) fn spawn_group_reload(
    handle: &tokio::runtime::Handle,
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    token: ViewToken,
) {
    handle.spawn(async move {
        let result = fetch_group(&state, &token.account, &token.chat).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if current_token(&active).as_ref() != Some(&token) {
                return;
            }
            match result {
                Ok(data) => apply_group(&ui, &data),
                Err(error) => {
                    ui.set_group_loading(false);
                    ui.set_error(error.into());
                }
            }
        });
    });
}

pub(crate) async fn load_chats(
    state: &Arc<TelegramState>,
) -> Result<(String, Vec<ChatRow>), String> {
    let accounts = state.list_accounts().await?;
    let account = accounts
        .iter()
        .find(|account| account.active)
        .or_else(|| accounts.first())
        .map(|account| account.id.clone())
        .ok_or_else(|| "No signed-in Telegram account was found.".to_owned())?;
    let chats = state.get_chats(&account).await?;
    Ok((account, chat_rows(chats)))
}

pub(crate) async fn load_messages(
    state: &Arc<TelegramState>,
    account: &str,
    chat: &str,
    oldest: Option<i32>,
) -> Result<MessagePage, String> {
    let mut window = state.get_messages(account, chat, None).await?;
    // Re-read all pages currently on screen so edits/deletions in older history
    // reconcile too. Never shrink back to just the latest 50 on a live update.
    while window.has_more
        && oldest.is_some_and(|oldest| window.next_before_id.is_some_and(|id| id > oldest))
    {
        let before = window.next_before_id;
        let page = state.get_messages(account, chat, before).await?;
        if page.next_before_id.is_none() || page.next_before_id == before {
            break;
        }
        window.messages.splice(0..0, page.messages);
        window.deleted_ids.extend(page.deleted_ids);
        window.next_before_id = page.next_before_id;
        window.has_more = page.has_more;
        window.revision = window.revision.max(page.revision);
    }
    Ok(window)
}

pub(crate) fn show_chats(
    ui: &AppWindow,
    chats: Vec<ChatRow>,
    account: String,
    active: &SharedActiveChat,
    chat_list: &SharedChatList,
) {
    let reveal = !ui.get_signed_in();
    let visible = {
        let Ok(state) = chat_list.lock() else {
            return;
        };
        filtered_chats(&chats, &FolderView::from_state(&state))
    };
    let retained = active.lock().ok().and_then(|state| state.chat.clone());
    let selected = retained
        .as_ref()
        .and_then(|id| visible.iter().position(|chat| chat.id.as_str() == id))
        .map(|index| index as i32);
    let kept = retained.filter(|_| selected.is_some());

    if let Some(index) = selected {
        ui.set_selected_chat(index);
    } else if let Ok(mut active) = active.lock() {
        clear_conversation(ui, &mut active);
    }

    if let Ok(mut state) = chat_list.lock() {
        state.rows = chats.clone();
    }
    if let Ok(mut state) = active.lock() {
        if let Some(id) = state.chat.as_deref() {
            if let Some(row) = chats.iter().find(|chat| chat.id.as_str() == id) {
                state.read_outbox_max = row.read_outbox_max;
            }
        }
    }
    ui.set_chats(ModelRc::new(VecModel::from(visible)));
    ui.set_signed_in(true);
    ui.set_busy(false);
    ui.set_error("".into());
    if let Ok(mut state) = active.lock() {
        state.account = Some(account);
        state.chat = kept;
    }
    if reveal {
        ui.set_reveal(0.0);
        start_reveal(ui.as_weak());
    }
}

pub(crate) fn apply_login_result(ui: &AppWindow, result: Result<LoginResponse, ApiError>) -> bool {
    ui.set_busy(false);
    match result {
        Ok(response) => {
            let authenticated = matches!(&response.status, LoginStatus::Authenticated);
            let needs_code = matches!(&response.status, LoginStatus::Code);
            let needs_password = matches!(&response.status, LoginStatus::Password);
            ui.set_need_code(needs_code);
            ui.set_need_password(needs_password);
            ui.set_status(response.status.as_str().into());
            ui.set_error("".into());
            authenticated
        }
        Err(error) => {
            ui.set_error(error.message.into());
            false
        }
    }
}

pub(crate) fn main() -> Result<(), slint::PlatformError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let (config_dir, data_dir) = app_dirs();
    if !local_data::platform::acquire_single_instance() {
        if let Some(arg) = std::env::args().skip(1).find(|arg| arg.contains("://")) {
            let _ = std::fs::write(data_dir.join("link-pending.txt"), arg);
        }
        local_data::platform::focus_existing_window();
        return Ok(());
    }
    let mut pending_link = std::env::args()
        .skip(1)
        .find_map(|arg| parse_deep_link(&arg));
    let database = match runtime.block_on(local_data::legacy::open(&config_dir, &data_dir)) {
        Ok(database) => database,
        Err(error) => {
            local_data::show_startup_error(&error.to_string());
            return Ok(());
        }
    };
    let pool = database.pool.clone();
    let state = Arc::new(TelegramState::new(Ok(data_dir), pool.clone()));
    let playback_dir = app_dirs().1.join("playback-cache");
    let catalog_items: SharedCatalog = Arc::new(Mutex::new(Vec::new()));
    let recorder: SharedRecorder = Arc::new(Mutex::new(None));
    let editor_shared: SharedEditor = Arc::new(Mutex::new(EditorShared::default()));
    let effects_list: Arc<Mutex<Vec<(i64, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let app_lock = match runtime.block_on(local_data::app_lock::AppLockState::new(pool.clone())) {
        Ok(lock) => Arc::new(lock),
        Err(error) => {
            local_data::show_startup_error(&error);
            return Ok(());
        }
    };
    let platform_state = Arc::new(local_data::platform::PlatformState::new(pool.clone()));
    let appearance = local_data::appearance::AppearanceState::new(pool);
    let (sender, _) = tokio::sync::broadcast::channel(256);
    let host = native_host::AppHandle::new(sender);
    let mut live_events = host.subscribe();
    let active: SharedActiveChat = Arc::new(Mutex::new(ActiveChat::default()));
    let chat_list: SharedChatList = Arc::new(Mutex::new(ChatListState::default()));

    let ui = AppWindow::new()?;
    ui.window().set_size(slint::LogicalSize::new(1120.0, 820.0));
    // Serialize saves and deletes so a slow autosave cannot resurrect sent text.
    let (draft_tx, mut draft_rx) = tokio::sync::mpsc::unbounded_channel::<Option<DraftWrite>>();
    let draft_state = state.clone();
    let draft_worker = runtime.spawn(async move {
        while let Some(Some((account, chat, text, reply))) = draft_rx.recv().await {
            if let Err(error) = draft_state.save_draft(&account, &chat, &text, reply).await {
                eprintln!("Could not persist draft: {}", error.message);
            }
        }
    });
    let draft_timer = slint::Timer::default();
    let draft_ui = ui.as_weak();
    let draft_active = active.clone();
    let autosave = draft_tx.clone();
    let previous = std::cell::RefCell::new(None);
    draft_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(750),
        move || {
            let Some(ui) = draft_ui.upgrade() else { return };
            let Ok(mut active) = draft_active.lock() else {
                return;
            };
            let current = current_draft(&ui, &active);
            if current != *previous.borrow() {
                if let Some(write) = &current {
                    active.draft_loaded = true;
                    if autosave.send(Some(write.clone())).is_err() {
                        ui.set_error("Could not save this draft.".into());
                    }
                }
                previous.replace(current);
            }
        },
    );
    // Make sure Indic scripts have a fallback font before the first layout.
    register_script_fallbacks();
    // Apply the persisted appearance (theme, accent, font, scale, bubble, chat
    // font, wallpaper) before the first frame so it never flashes defaults.
    if let Ok(settings) = runtime.block_on(appearance.get()) {
        apply_appearance(&ui, &settings);
        if let Ok(mut state) = chat_list.lock() {
            state.sort = settings.chat_sort.clone();
        }
    }
    ui.set_api_id(std::env::var("TELEGRAM_API_ID").unwrap_or_default().into());
    ui.set_api_hash(
        std::env::var("TELEGRAM_API_HASH")
            .unwrap_or_default()
            .into(),
    );
    ui.set_api_ready(false);
    ui.set_status("Enter your Telegram API credentials to continue.".into());
    set_folders_model(&ui, &chat_list);
    if let Ok(lock_status) = runtime.block_on(app_lock.status()) {
        ui.set_app_locked(lock_status.locked);
        ui.set_lock_enabled(lock_status.enabled);
        ui.set_lock_auto_seconds(lock_status.auto_lock_seconds as i32);
        ui.set_lock_on_minimize(lock_status.lock_on_minimize);
    }

    // Quick theme controls: repaint immediately, then persist asynchronously.
    let ui_weak = ui.as_weak();
    let theme_appearance = appearance.clone();
    let theme_runtime = runtime.handle().clone();
    ui.on_apply_theme(move |theme_mode, accent| {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        let theme_mode = theme_mode.to_string();
        let accent = accent.to_string();
        if !matches!(theme_mode.as_str(), "light" | "dark" | "system") {
            return;
        }
        if !matches!(accent.as_str(), "blue" | "teal" | "rose" | "amber") {
            return;
        }
        let appearance = theme_appearance.clone();
        let ui = ui.as_weak();
        theme_runtime.spawn(async move {
            let Ok(mut settings) = appearance.get().await else {
                return;
            };
            settings.theme = theme_mode;
            settings.accent = accent;
            let saved = appearance.set(settings).await;
            let applied = saved.unwrap_or_default();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    apply_appearance(&ui, &applied);
                }
            });
        });
    });

    // Bubble/font/wallpaper/locale: each mutates one field, persists, and reapplies.
    {
        let weak = ui.as_weak();
        let store = appearance.clone();
        let handle = runtime.handle().clone();
        ui.on_apply_bubble_style(move |style| {
            let style = style.to_string();
            if !matches!(style.as_str(), "rounded" | "square") {
                return;
            }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else {
                    return;
                };
                settings.bubble_style = style;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        apply_appearance(&ui, &applied);
                    }
                });
            });
        });
    }

    {
        let weak = ui.as_weak();
        let store = appearance.clone();
        let handle = runtime.handle().clone();
        ui.on_apply_chat_font(move |font, size| {
            let font = font.to_string();
            if !matches!(font.as_str(), "system" | "segoe" | "serif" | "mono") {
                return;
            }
            if !(11..=24).contains(&size) {
                return;
            }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else {
                    return;
                };
                settings.chat_font = font;
                settings.chat_font_size = size as i64;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        apply_appearance(&ui, &applied);
                    }
                });
            });
        });
    }

    {
        let weak = ui.as_weak();
        let store = appearance.clone();
        let handle = runtime.handle().clone();
        ui.on_apply_wallpaper(move |name| {
            let name = name.to_string();
            if !matches!(
                name.as_str(),
                "none" | "aurora" | "dusk" | "paper" | "dots" | "grid"
            ) {
                return;
            }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else {
                    return;
                };
                settings.global_wallpaper = name;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        apply_appearance(&ui, &applied);
                    }
                });
            });
        });
    }

    {
        let weak = ui.as_weak();
        let store = appearance.clone();
        let handle = runtime.handle().clone();
        ui.on_apply_locale(move |name| {
            let name = name.to_string();
            if !matches!(name.as_str(), "en" | "ar") {
                return;
            }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else {
                    return;
                };
                settings.locale = name;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        apply_appearance(&ui, &applied);
                    }
                });
            });
        });
    }

    {
        let weak = ui.as_weak();
        let store = appearance.clone();
        let handle = runtime.handle().clone();
        let icon_dir = app_dirs().1.join("appearance-icons");
        ui.on_apply_icon_pack(move |pack| {
            let pack = pack.to_string();
            if !matches!(pack.as_str(), "classic" | "emerald" | "amber") {
                return;
            }
            // Apply the window/taskbar icon immediately (Win32, on this thread).
            let _ = local_data::appearance_icons::apply(&icon_dir, &pack);
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else {
                    return;
                };
                settings.icon_pack = pack;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        apply_appearance(&ui, &applied);
                    }
                });
            });
        });
    }

    let ui_weak = ui.as_weak();
    ui.on_submit_api(move |api_id, api_hash| {
        let api_id = api_id.trim().to_string();
        let api_hash = api_hash.trim().to_string();
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if api_id
            .parse::<u32>()
            .ok()
            .filter(|value| *value > 0)
            .is_none()
        {
            ui.set_error("API ID must be a positive number.".into());
            return;
        }
        if api_hash.len() != 32 || !api_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            ui.set_error("API HASH must be exactly 32 hexadecimal characters.".into());
            return;
        }
        std::env::set_var("TELEGRAM_API_ID", &api_id);
        std::env::set_var("TELEGRAM_API_HASH", &api_hash);
        ui.set_api_ready(true);
        ui.set_error("".into());
        ui.set_status("Enter your phone number to sign in.".into());
    });

    let ui_weak = ui.as_weak();
    let submit_state = state.clone();
    let submit_host = host.clone();
    let submit_runtime = runtime.handle().clone();
    let submit_active = active.clone();
    let submit_chats = chat_list.clone();
    ui.on_submit(move |action, value| {
        let Some(request) = login_request(action.as_str(), value.to_string()) else {
            return;
        };
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
        }
        let state = submit_state.clone();
        let host = submit_host.clone();
        let active = submit_active.clone();
        let chat_list = submit_chats.clone();
        submit_runtime.spawn(async move {
            let result = state.login(request, &host).await;
            let chats = if matches!(&result, Ok(response) if matches!(&response.status, LoginStatus::Authenticated))
            {
                match load_chats(&state).await {
                    Ok(value) => Some(value),
                    Err(error) => {
                        let error_ui = ui.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = error_ui.upgrade() {
                                ui.set_busy(false);
                                ui.set_error(error.into());
                            }
                        });
                        None
                    }
                }
            } else {
                None
            };
            if let Some((account, _)) = &chats {
                let _ = state.ensure_call_listener(account, &host).await;
                spawn_load_folders(
                    &tokio::runtime::Handle::current(),
                    state.clone(),
                    chat_list.clone(),
                    active.clone(),
                    ui.clone(),
                    account.clone(),
                );
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    apply_login_result(&ui, result);
                    if let Some((account, rows)) = chats {
                        show_chats(&ui, rows, account, &active, &chat_list);
                    }
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let status_state = state.clone();
    let status_host = host.clone();
    let status_runtime = runtime.handle().clone();
    let status_active = active.clone();
    let status_chats = chat_list.clone();
    ui.on_check_session(move || {
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
        }
        let state = status_state.clone();
        let host = status_host.clone();
        let active = status_active.clone();
        let chat_list = status_chats.clone();
        status_runtime.spawn(async move {
            let result = state.login(LoginRequest::Status, &host).await;
            let chats = if matches!(&result, Ok(response) if matches!(&response.status, LoginStatus::Authenticated))
            {
                load_chats(&state).await.ok()
            } else {
                None
            };
            if let Some((account, _)) = &chats {
                let _ = state.ensure_call_listener(account, &host).await;
                spawn_load_folders(
                    &tokio::runtime::Handle::current(),
                    state.clone(),
                    chat_list.clone(),
                    active.clone(),
                    ui.clone(),
                    account.clone(),
                );
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    apply_login_result(&ui, result);
                    if let Some((account, rows)) = chats {
                        show_chats(&ui, rows, account, &active, &chat_list);
                    }
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let select_state = state.clone();
    let select_runtime = runtime.handle().clone();
    let select_active = active.clone();
    let select_drafts = draft_tx.clone();
    let select_host = host.clone();
    let select_recorder = recorder.clone();
    ui.on_select_chat(move |index| {
        let Some(window) = ui_weak.upgrade() else {
            return;
        };
        let account_chat = {
            let active = match select_active.lock() {
                Ok(active) => active,
                Err(_) => return,
            };
            let Some(account) = active.account.clone() else {
                return;
            };
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let chats = ui.get_chats();
            let Some(chat) = chats.row_data(index as usize) else {
                return;
            };
            let chat_id = chat.id.to_string();
            (
                account,
                chat_id,
                chat.title.to_string(),
                chat.initials.to_string(),
                chat.tint,
                chat.read_outbox_max,
                chat.kind.to_string(),
                kind_subtitle(chat.kind.as_str()),
                chat.pinned,
                chat.muted,
                chat.archived,
                chat.favorite,
            )
        };
        let token = {
            let Ok(mut active) = select_active.lock() else {
                return;
            };
            if active.chat.as_deref() == Some(account_chat.1.as_str()) {
                return;
            }
            save_composer(&window, &mut active);
            if let Some(write) = current_draft(&window, &active) {
                let _ = select_drafts.send(Some(write));
            }
            active.invalidate();
            active.chat = Some(account_chat.1.clone());
            active.read_outbox_max = account_chat.5;
            let draft = active
                .drafts
                .get(&(account_chat.0.clone(), account_chat.1.clone()))
                .cloned()
                .unwrap_or(ComposerState {
                    target: -1,
                    ..Default::default()
                });
            active.attachments = draft.attachments.clone();
            restore_composer(&window, &draft);
            window.set_busy(
                active
                    .sending
                    .contains(&(account_chat.0.clone(), account_chat.1.clone())),
            );
            let Some(token) = active.token() else {
                return;
            };
            token
        };
        window.set_selected_chat(index);
        window.set_outbox_status("".into());
        window.set_outbox_client("".into());
        refresh_delivery(
            &select_runtime,
            select_state.clone(),
            select_active.clone(),
            window.as_weak(),
        );
        window.set_chat_title(account_chat.2.into());
        window.set_chat_initials(account_chat.3.into());
        window.set_chat_tint(account_chat.4);
        window.set_chat_kind(account_chat.6.into());
        window.set_subtitle(account_chat.7.into());
        window.set_chat_pinned(account_chat.8);
        window.set_chat_muted(account_chat.9);
        window.set_chat_archived(account_chat.10);
        window.set_chat_favorite(account_chat.11);
        window.set_typing(false);
        window.set_group_open(false);
        window.set_bot_open(false);
        window.set_poll_open(false);
        window.set_viewer_open(false);
        window.set_story_open(false);
        reset_chat_options(&window);
        window.set_recording(false);
        if let Ok(active_ref) = select_active.lock() {
            stop_playback(&active_ref.playback, &active_ref.playback_engine);
        }
        if let Ok(mut slot) = select_recorder.lock() {
            if let Some(mut rec) = slot.take() {
                rec.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(handle) = rec.handle.take() {
                    std::thread::spawn(move || {
                        let _ = handle.join();
                    });
                }
            }
        }
        window.set_audio_open(false);
        window.set_audio_playing(false);
        window.set_viewer_is_video(false);
        window.set_viewer_playing(false);
        window.set_chat_wallpaper_set(false);
        window.set_chat_search_open(false);
        window.set_notice("".into());
        window.set_error("".into());
        window.set_history_loading(true);
        window.set_history_has_more(false);
        window.invoke_prepare_message_update(1);
        window.set_messages(ModelRc::new(VecModel::from(Vec::<MessageRow>::new())));

        let ui = ui_weak.clone();
        let state = select_state.clone();
        let active = select_active.clone();
        let host = select_host.clone();
        select_runtime.spawn(async move {
            let cached = state.get_messages(&token.account, &token.chat, None).await;
            if let Ok(drafts) = state.list_drafts(&token.account).await {
                let draft = drafts.into_iter().find(|d| d.chat_id == token.chat);
                let draft_token = token.clone();
                let draft_ui = ui.clone();
                let draft_active = active.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = draft_ui.upgrade() else { return };
                    let Ok(mut active) = draft_active.lock() else {
                        return;
                    };
                    if !active.matches(&draft_token) || active.draft_loaded {
                        return;
                    }
                    active.draft_loaded = true;
                    if !ui.get_draft().is_empty() || ui.get_compose_mode() != 0 || ui.get_busy() {
                        return;
                    }
                    let Some(draft) = draft else { return };
                    ui.set_draft(draft.text.into());
                    if let Some(reply_to) = draft.reply_to_id {
                        ui.set_compose_mode(1);
                        ui.set_selected_message(reply_to);
                        ui.set_reply_preview(format!("Reply to message {reply_to}").into());
                    }
                });
            }
            // Attach previews for media already cached locally (e.g. previously opened media),
            // then apply the cached page.
            let mut cached_previews = Vec::new();
            let cached_ids: Vec<i32> = match &cached {
                Ok(page) => page
                    .messages
                    .iter()
                    .filter(|m| has_previewable_media(m))
                    .map(|m| m.id)
                    .collect(),
                Err(_) => Vec::new(),
            };
            let mut cached_infos = Vec::new();
            for id in cached_ids {
                if let Some(thumb) =
                    cached_media_preview(&state, &token.account, &token.chat, id).await
                {
                    cached_previews.push((id, thumb));
                }
                if let Some(info) = media_info_for(&state, &token.account, &token.chat, id).await {
                    cached_infos.push((id, info));
                }
            }
            let cached_ui = ui.clone();
            let cached_active = active.clone();
            let cached_token = token.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = cached_ui.upgrade() else {
                    return;
                };
                let Ok(mut active) = cached_active.lock() else {
                    return;
                };
                if !active.matches(&cached_token) {
                    return;
                }
                for (id, thumb) in cached_previews {
                    active.previews.insert(id, thumb);
                }
                for (id, info) in cached_infos {
                    active.media_info.insert(id, info);
                }
                if let Ok(page) = cached {
                    apply_history(&ui, &mut active, page, 1);
                    if ui.get_compose_mode() == 1 {
                        if let Some(message) =
                            active.history.messages.get(&ui.get_selected_message())
                        {
                            ui.set_reply_preview(
                                message.text.chars().take(72).collect::<String>().into(),
                            );
                        }
                    }
                }
            });
            let result = state
                .refresh_messages(&token.account, &token.chat, None, &host)
                .await;
            // Cache small photos in the background, then decode previews, so the
            // history stays responsive while media resolves.
            let result = match result {
                Ok(page) => {
                    let cache_ids: Vec<i32> = page
                        .messages
                        .iter()
                        .filter(|m| has_previewable_media(m))
                        .map(|m| m.id)
                        .collect();
                    if !cache_ids.is_empty() {
                        let cache_account = token.account.clone();
                        let cache_chat = token.chat.clone();
                        let cache_state = state.clone();
                        for id in &cache_ids {
                            // Cache stickers regardless of the photo auto-download
                            // policy (they are small and essential to rendering);
                            // photos still pass through the policy check.
                            let _ = rustgram::telegram::media_library::cache_message_media(
                                native_host::State::new(&cache_state),
                                cache_account.clone(),
                                cache_chat.clone(),
                                *id,
                                true,
                            )
                            .await;
                        }
                    }
                    let mut fresh_previews = Vec::new();
                    let mut fresh_infos = Vec::new();
                    for id in &cache_ids {
                        if let Some(thumb) =
                            cached_media_preview(&state, &token.account, &token.chat, *id).await
                        {
                            fresh_previews.push((*id, thumb));
                        }
                        if let Some(info) =
                            media_info_for(&state, &token.account, &token.chat, *id).await
                        {
                            fresh_infos.push((*id, info));
                        }
                    }
                    let pinned_ids: Vec<i32> = state
                        .list_pinned_messages(&token.account, &token.chat, &host)
                        .await
                        .map(|messages| messages.into_iter().map(|m| m.id).collect())
                        .unwrap_or_default();
                    Ok((page, fresh_previews, fresh_infos, pinned_ids))
                }
                Err(error) => Err(error),
            };
            let snap_token = token.clone();
            let snap_ui = ui.clone();
            let snap_state = state.clone();
            let wall_ui = snap_ui.clone();
            let wall_active = active.clone();
            let wall_token = snap_token.clone();
            let ghost_ui = snap_ui.clone();
            let ghost_active = active.clone();
            let ghost_token = snap_token.clone();
            let _ = slint::invoke_from_event_loop(move || {
                {
                    let Some(ui) = ui.upgrade() else {
                        return;
                    };
                    let Ok(mut active) = active.lock() else {
                        return;
                    };
                    if !active.matches(&token) {
                        return;
                    }
                    ui.set_history_loading(false);
                    match result {
                        Ok((page, fresh_previews, fresh_infos, pinned_ids)) => {
                            for (id, thumb) in fresh_previews {
                                active.previews.insert(id, thumb);
                            }
                            for (id, info) in fresh_infos {
                                active.media_info.insert(id, info);
                            }
                            active.pinned_ids = pinned_ids.into_iter().collect();
                            apply_history(&ui, &mut active, page, 0);
                        }
                        Err(error) => {
                            // A cached page may be incomplete while offline. Keep a retry
                            // available even when the local cache has no older rows.
                            ui.set_history_has_more(true);
                            ui.set_error(error.message.into());
                        }
                    }
                }
            });
            // Group and 1:1 calls have separate runtimes; prefer whichever
            // has an active call so switching chats does not hide a live call.
            let snapshot = snap_state.call_state(&snap_token.account).await;
            let snapshot = if matches!(snapshot.phase.as_str(), "idle" | "ended") {
                snap_state.group_call_state(&snap_token.account).await
            } else {
                snapshot
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = snap_ui.upgrade() {
                    let fallback = ui.get_chat_title().to_string();
                    let _ = &snap_token;
                    apply_call_snapshot(&ui, &snapshot, &fallback);
                }
            });
            let wallpaper_asset = rustgram::telegram::media_store::get_chat_wallpaper(
                native_host::State::new(&snap_state),
                wall_token.account.clone(),
                wall_token.chat.clone(),
            )
            .await
            .ok()
            .flatten();
            let wallpaper_thumb = match &wallpaper_asset {
                Some(asset) => {
                    let bytes = rustgram::telegram::media_store::read_media_chunk(
                        native_host::State::new(&snap_state),
                        wall_token.account.clone(),
                        asset.id.clone(),
                        0,
                        2 * 1024 * 1024,
                    )
                    .await
                    .ok();
                    bytes.and_then(|bytes| decode_image(&bytes, "photo", 720))
                }
                None => None,
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = wall_ui.upgrade() {
                    if current_token(&wall_active).as_ref() != Some(&wall_token) {
                        return;
                    }
                    if let Some(thumb) = wallpaper_thumb {
                        ui.set_chat_wallpaper_image(thumb_to_image(&thumb));
                        ui.set_chat_wallpaper_set(true);
                    }
                }
            });
            let chat_exempt = snap_state
                .chat_ghost_exempt(&ghost_token.account, &ghost_token.chat)
                .await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ghost_ui.upgrade() {
                    if current_token(&ghost_active).as_ref() == Some(&ghost_token) {
                        ui.set_chat_ghost_exempt(chat_exempt);
                    }
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let older_state = state.clone();
    let older_active = active.clone();
    let older_host = host.clone();
    let older_runtime = runtime.handle().clone();
    ui.on_load_older(move || {
        let Some(window) = ui_weak.upgrade() else {
            return;
        };
        if window.get_history_loading() {
            return;
        }
        let (token, before) = {
            let Ok(active) = older_active.lock() else {
                return;
            };
            let Some(token) = active.token() else {
                return;
            };
            let before = if active.history.server_initialized {
                active.history.next_before
            } else {
                None // Retry the latest page before advancing an unverified cache cursor.
            };
            (token, before)
        };
        window.set_history_loading(true);
        window.set_error("".into());
        let ui = ui_weak.clone();
        let state = older_state.clone();
        let active = older_active.clone();
        let host = older_host.clone();
        older_runtime.spawn(async move {
            let fetched = state
                .refresh_messages(&token.account, &token.chat, before, &host)
                .await;
            let result = match fetched {
                Ok(page) => {
                    let mut infos = Vec::new();
                    for message in &page.messages {
                        if has_previewable_media(message) {
                            if let Some(info) =
                                media_info_for(&state, &token.account, &token.chat, message.id)
                                    .await
                            {
                                infos.push((message.id, info));
                            }
                        }
                    }
                    Ok((page, infos))
                }
                Err(error) => Err(error),
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = ui.upgrade() else {
                    return;
                };
                let Ok(mut active) = active.lock() else {
                    return;
                };
                if !active.matches(&token) {
                    return;
                }
                ui.set_history_loading(false);
                match result {
                    Ok((page, infos)) => {
                        for (id, info) in infos {
                            active.media_info.insert(id, info);
                        }
                        apply_history(&ui, &mut active, page, if before.is_some() { 2 } else { 0 })
                    }
                    Err(error) => ui.set_error(error.message.into()),
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let attach_state = state.clone();
    let attach_runtime = runtime.handle().clone();
    let attach_active = active.clone();
    let attach_editor = editor_shared.clone();
    ui.on_attach_file(move || {
        let Some(token) = attach_active.lock().ok().and_then(|active| active.token()) else {
            return;
        };
        if ui_weak.upgrade().is_none_or(|ui| ui.get_busy()) {
            return;
        }
        let account = token.account.clone();
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
        }
        let state = attach_state.clone();
        let active = attach_active.clone();
        let attach_editor2 = attach_editor.clone();
        attach_runtime.spawn(async move {
            let picked = tokio::task::spawn_blocking(|| rfd::FileDialog::new().pick_files())
                .await
                .ok()
                .flatten()
                .filter(|paths| !paths.is_empty());
            let Some(mut picked) = picked else {
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui.upgrade() else {
                        return;
                    };
                    let Ok(active) = active.lock() else {
                        return;
                    };
                    if active.matches(&token) {
                        ui.set_busy(false);
                    }
                });
                return;
            };
            if picked.len() > 1 {
                let staged = stage_paths(&state, &account, picked).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui.upgrade() else {
                        return;
                    };
                    ui.set_busy(false);
                    match staged {
                        Ok(new_assets) => {
                            let count = new_assets.len();
                            if let Ok(mut active) = active.lock() {
                                if !active.matches(&token) {
                                    return;
                                }
                                active.attachments.extend(new_assets);
                                set_attachment_ui(&ui, &active.attachments);
                            }
                            ui.set_notice(
                                format!("{count} files attached — press Send to send them.").into(),
                            );
                        }
                        Err(error) => {
                            if let Ok(active) = active.lock() {
                                if active.matches(&token) {
                                    ui.set_error(error.into());
                                }
                            }
                        }
                    }
                });
                return;
            }
            let path = picked.remove(0);
            let kind = media_kind(&path).to_string();
            if kind == "photo" || kind == "video" {
                let is_video = kind == "video";
                let editor_clone = attach_editor2.clone();
                let path_for_editor = path.clone();
                let decoded = if is_video {
                    let duration = probe_duration(&path);
                    let frame_path = path.clone();
                    let frame = tokio::task::spawn_blocking(move || {
                        first_frame_png(&frame_path)
                            .and_then(|bytes| image::load_from_memory(&bytes).ok())
                    })
                    .await
                    .ok()
                    .flatten();
                    frame.map(|img| (img, duration))
                } else {
                    tokio::task::spawn_blocking({
                        let decode_path = path.clone();
                        move || image::open(&decode_path).ok()
                    })
                    .await
                    .ok()
                    .flatten()
                    .map(|img| (img, 0.0))
                };
                if let Some((image, duration)) = decoded {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Ok(mut slot) = editor_clone.lock() {
                            *slot = EditorShared {
                                path: Some(path_for_editor),
                                is_video,
                                image: Some(image),
                                strokes: Vec::new(),
                                current: Vec::new(),
                            };
                        }
                        if let Some(ui) = ui.upgrade() {
                            ui.set_busy(false);
                            ui.set_editor_is_video(is_video);
                            ui.set_ed_rotate(0);
                            ui.set_ed_flip(false);
                            ui.set_ed_crop_square(false);
                            ui.set_ed_brighten(0);
                            ui.set_ed_draw(false);
                            ui.set_ed_trim_start(0.0);
                            ui.set_ed_trim_end(duration as f32);
                            ui.set_ed_duration(duration as f32);
                            ui.set_editor_open(true);
                            if let Ok(slot) = editor_clone.lock() {
                                if slot.image.is_some() {
                                    drop(slot);
                                    render_editor_preview(&ui, &editor_clone);
                                }
                            }
                        }
                    });
                    return;
                }
            }
            let quality = {
                let settings = rustgram::telegram::media_store::get_media_settings(
                    native_host::State::new(&state),
                    account.clone(),
                )
                .await
                .unwrap_or_default();
                if kind == "photo" {
                    settings.photo_quality.clone()
                } else if kind == "video" {
                    settings.video_quality.clone()
                } else {
                    "balanced".to_owned()
                }
            };
            let result = stage_media(
                native_host::State::new(&state),
                account,
                path.to_string_lossy().into_owned(),
                kind,
                quality,
            )
            .await;
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = ui.upgrade() else {
                    return;
                };
                let Ok(mut active) = active.lock() else {
                    return;
                };
                if !active.matches(&token) {
                    return;
                }
                ui.set_busy(false);
                match result {
                    Ok(asset) => {
                        active.attachments.push((asset.id, asset.name, asset.kind));
                        set_attachment_ui(&ui, &active.attachments);
                    }
                    Err(error) => ui.set_error(error.into()),
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let remove_active = active.clone();
    ui.on_remove_attachment(move || {
        if let Ok(mut active) = remove_active.lock() {
            active.attachments.clear();
        }
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_has_attachment(false);
            ui.set_attachment_name("".into());
        }
    });

    let ui_weak = ui.as_weak();
    let send_state = state.clone();
    let send_host = host.clone();
    let send_runtime = runtime.handle().clone();
    let send_active = active.clone();
    let send_drafts = draft_tx.clone();
    let send_effects = effects_list.clone();
    ui.on_send_message(move |text| {
        let Some(window) = ui_weak.upgrade() else {
            return;
        };
        if window.get_busy() {
            return;
        }
        let mode = window.get_compose_mode();
        let target = window.get_selected_message();
        let (token, submitted, client_id, mut attachments, oldest) = {
            let mut active = match send_active.lock() {
                Ok(active) => active,
                Err(_) => return,
            };
            let Some(token) = active.token() else {
                return;
            };
            let submitted = composer(&window, &active);
            active.client_sequence = active.client_sequence.wrapping_add(1);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or_default();
            let attachments = active.attachments.clone();
            (
                token,
                submitted,
                format!("native-{nanos}-{}", active.client_sequence),
                attachments,
                active.history.messages.keys().next().copied(),
            )
        };
        let account = token.account.clone();
        let chat = token.chat.clone();
        let send_silent = window.get_send_silent();
        let send_when_online = window.get_send_when_online();
        let send_schedule_at = i64::from(window.get_send_schedule_at());
        let send_schedule = if send_schedule_at > 0 {
            Some(send_schedule_at)
        } else {
            None
        };
        let send_format: Option<&'static str> = if window.get_send_markdown() {
            Some("markdown")
        } else {
            None
        };
        let effect_id: Option<i64> = {
            let index = window.get_send_effect_index();
            if index >= 0 {
                send_effects
                    .lock()
                    .ok()
                    .and_then(|list| list.get(index as usize).map(|(id, _)| *id))
            } else {
                None
            }
        };
        if (send_schedule.is_some() || send_when_online)
            && (!attachments.is_empty() || window.get_send_effect_index() >= 0 || mode == 2)
        {
            window.set_error("Only plain or formatted text can be scheduled. Remove the attachment or effect, or clear scheduling.".into());
            return;
        }
        if mode == 2 {
            attachments.clear();
        }
        if text.is_empty() && attachments.is_empty() {
            return;
        }
        let ui = ui_weak.clone();
        if let Ok(mut active) = send_active.lock() {
            if !active.sending.insert((account.clone(), chat.clone())) {
                return;
            }
        }
        // Keep the exact composer (including reply/edit/attachment) until the
        // backend accepts it. A failure no longer destroys the user's input.
        window.set_busy(true);
        window.set_error("".into());
        let state = send_state.clone();
        let host = send_host.clone();
        let clear_active = send_active.clone();
        let drafts = send_drafts.clone();
        send_runtime.spawn(async move {
            let caption = text.to_string();
            let mut queued = 0;
            let reply_to = if mode == 1 && target > 0 {
                Some(target)
            } else {
                None
            };
            let result = if let Some(effect_id) = effect_id {
                if attachments.is_empty() && mode == 0 {
                    state
                        .send_message_with_effect(
                            &account,
                            &chat,
                            rustgram::telegram::messaging::SendEffectRequest {
                                text: caption,
                                reply_to_id: reply_to,
                                silent: send_silent,
                                effect_id,
                                format: send_format.map(str::to_owned),
                            },
                            &host,
                        )
                        .await
                        .map(|_| ())
                } else if !attachments.is_empty() {
                    queue_attachments(
                        &state,
                        &host,
                        &account,
                        &chat,
                        &client_id,
                        &attachments,
                        caption,
                        send_format,
                        reply_to,
                        send_silent,
                        &mut queued,
                    )
                    .await
                } else {
                    match mode {
                        2 if target > 0 => state
                            .edit_message(&account, &chat, target, &text, send_format, &host)
                            .await
                            .map(|_| ()),
                        _ => state
                            .send_message(
                                &account,
                                &chat,
                                caption,
                                &client_id,
                                reply_to,
                                send_silent,
                                send_schedule,
                                send_when_online,
                                send_format,
                                &host,
                            )
                            .await
                            .map(|_| ()),
                    }
                }
            } else if !attachments.is_empty() {
                queue_attachments(
                    &state,
                    &host,
                    &account,
                    &chat,
                    &client_id,
                    &attachments,
                    caption,
                    send_format,
                    reply_to,
                    send_silent,
                    &mut queued,
                )
                .await
            } else {
                match mode {
                    2 if target > 0 => state
                        .edit_message(&account, &chat, target, &text, send_format, &host)
                        .await
                        .map(|_| ()),
                    _ => state
                        .send_message(
                            &account,
                            &chat,
                            caption,
                            &client_id,
                            reply_to,
                            send_silent,
                            send_schedule,
                            send_when_online,
                            send_format,
                            &host,
                        )
                        .await
                        .map(|_| ()),
                }
            };
            if (result.is_ok() || queued > 0) && mode != 2 {
                let _ = drafts.send(Some((account.clone(), chat.clone(), String::new(), None)));
            }
            if result.is_ok() && (mode == 1 || mode == 2) && target > 0 {
                let ghost = state.ghost_settings_for(&account).await;
                if ghost.dont_read_messages && !state.chat_ghost_exempt(&account, &chat).await {
                    let _ = state
                        .mark_chat_read_on_interact(&account, &chat, target, &host)
                        .await;
                }
            }
            let page = if result.is_ok() {
                load_messages(&state, &account, &chat, oldest).await.ok()
            } else {
                None
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = ui.upgrade() else {
                    return;
                };
                let Ok(mut active) = clear_active.lock() else {
                    return;
                };
                let key = (account, chat);
                active.finish_send(&key, &submitted, result.is_ok());
                let same_chat = active.account.as_deref() == Some(key.0.as_str())
                    && active.chat.as_deref() == Some(key.1.as_str());
                if queued > 0 || result.is_ok() {
                    if let Some(draft) = active.drafts.get_mut(&key) {
                        consume_queued(draft, &submitted, queued);
                    }
                    if same_chat && (result.is_err() || composer(&ui, &active) != submitted) {
                        let mut draft = composer(&ui, &active);
                        consume_queued(&mut draft, &submitted, queued);
                        active.attachments = draft.attachments.clone();
                        restore_composer(&ui, &draft);
                    }
                }
                if result.is_ok() {
                    if same_chat && composer(&ui, &active) == submitted {
                        active.draft_loaded = true;
                        active.attachments.clear();
                        restore_composer(
                            &ui,
                            &ComposerState {
                                target: -1,
                                ..Default::default()
                            },
                        );
                        ui.set_send_silent(false);
                        ui.set_send_when_online(false);
                        ui.set_send_schedule_at(0);
                        ui.set_send_schedule_label("".into());
                        ui.set_send_effect_index(-1);
                        ui.set_send_effect_label("".into());
                    }
                }
                if same_chat {
                    ui.set_busy(false);
                    if let Err(error) = result {
                        if queued > 0 {
                            ui.set_error(format!("{queued} file(s) queued. Retry the remaining files. {}", error.message).into());
                        } else {
                            ui.set_error(error.message.into());
                        }
                    }
                }
                if active.matches(&token) {
                    if let Some(page) = page {
                        apply_history(&ui, &mut active, page, 0);
                    }
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let refresh_state = state.clone();
    let refresh_runtime = runtime.handle().clone();
    let refresh_active = active.clone();
    let refresh_chats = chat_list.clone();
    ui.on_refresh(move || {
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
        }
        let state = refresh_state.clone();
        let active = refresh_active.clone();
        let chat_list = refresh_chats.clone();
        refresh_runtime.spawn(async move {
            match load_chats(&state).await {
                Ok((account, rows)) => {
                    spawn_load_folders(
                        &tokio::runtime::Handle::current(),
                        state.clone(),
                        chat_list.clone(),
                        active.clone(),
                        ui.clone(),
                        account.clone(),
                    );
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui.upgrade() {
                            show_chats(&ui, rows, account, &active, &chat_list);
                        }
                    });
                }
                Err(error) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui.upgrade() {
                            ui.set_busy(false);
                            ui.set_error(error.into());
                        }
                    });
                }
            }
        });
    });

    let ui_weak = ui.as_weak();
    let sel_active = active.clone();
    ui.on_select_message(move |message_id, outgoing, text, is_audio, has_document| {
        if let Some(ui) = ui_weak.upgrade() {
            let mode = ui.get_compose_mode();
            if mode != 0 {
                ui.set_compose_mode(0);
                ui.set_reply_preview("".into());
                if mode == 2 {
                    ui.set_draft("".into());
                }
            }
            ui.set_selected_message(message_id);
            ui.set_selected_message_outgoing(outgoing);
            ui.set_selected_message_text(text);
            ui.set_selected_message_audio(is_audio);
            ui.set_selected_message_document(has_document);
            ui.set_selected_message_pinned(
                sel_active
                    .lock()
                    .map(|active_ref| active_ref.pinned_ids.contains(&message_id))
                    .unwrap_or(false),
            );
            ui.set_selected_message_edits(
                sel_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| {
                        active_ref
                            .history
                            .messages
                            .get(&message_id)
                            .map(|message| message.edit_history.len() as i32)
                    })
                    .unwrap_or(0),
            );
            ui.set_selected_message_bookmarked(
                sel_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| {
                        active_ref
                            .chat
                            .as_ref()
                            .map(|chat| active_ref.bookmarks.contains(&(chat.clone(), message_id)))
                    })
                    .unwrap_or(false),
            );
            ui.set_confirm_delete(false);
        }
    });

    let ui_weak = ui.as_weak();
    ui.on_reply_message(move || {
        if let Some(ui) = ui_weak.upgrade() {
            let preview = ui.get_selected_message_text();
            let preview: String = preview.chars().take(72).collect();
            ui.set_compose_mode(1);
            ui.set_reply_preview(preview.into());
            ui.set_confirm_delete(false);
        }
    });

    let ui_weak = ui.as_weak();
    let edit_active = active.clone();
    ui.on_edit_message(move || {
        if let Some(ui) = ui_weak.upgrade() {
            if let Ok(mut active) = edit_active.lock() {
                active.attachments.clear();
            }
            let text = ui.get_selected_message_text();
            ui.set_draft(text);
            ui.set_compose_mode(2);
            ui.set_reply_preview("Editing message".into());
            ui.set_confirm_delete(false);
            ui.set_has_attachment(false);
            ui.set_attachment_name("".into());
        }
    });

    let ui_weak = ui.as_weak();
    ui.on_cancel_delete(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_confirm_delete(false);
        }
    });

    let ui_weak = ui.as_weak();
    ui.on_close_actions(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_selected_message(-1);
            ui.set_confirm_delete(false);
            if ui.get_compose_mode() != 0 {
                ui.set_compose_mode(0);
                ui.set_reply_preview("".into());
                ui.set_draft("".into());
            }
        }
    });

    let ui_weak = ui.as_weak();
    ui.on_cancel_compose(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_compose_mode(0);
            ui.set_reply_preview("".into());
            ui.set_draft("".into());
        }
    });

    let ui_weak = ui.as_weak();
    let delete_state = state.clone();
    let delete_host = host.clone();
    let delete_runtime = runtime.handle().clone();
    let delete_active = active.clone();
    ui.on_delete_message(move || {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if !ui.get_confirm_delete() {
            ui.set_confirm_delete(true);
            return;
        }
        let message_id = ui.get_selected_message();
        let for_everyone = ui.get_selected_message_outgoing();
        let (token, oldest) = {
            let Ok(active) = delete_active.lock() else {
                return;
            };
            let Some(token) = active.token() else {
                return;
            };
            (token, active.history.messages.keys().next().copied())
        };
        let account = token.account.clone();
        let chat = token.chat.clone();
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_confirm_delete(false);
            ui.set_error("".into());
        }
        let state = delete_state.clone();
        let active = delete_active.clone();
        let host = delete_host.clone();
        delete_runtime.spawn(async move {
            let result = state
                .delete_message(&account, &chat, message_id, for_everyone, &host)
                .await;
            let rows = if result.is_ok() {
                load_messages(&state, &account, &chat, oldest).await.ok()
            } else {
                None
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = ui.upgrade() else {
                    return;
                };
                let Ok(mut active) = active.lock() else {
                    return;
                };
                if !active.matches(&token) {
                    return;
                }
                match result {
                    Ok(()) => {
                        if ui.get_selected_message() == message_id {
                            ui.set_selected_message(-1);
                            ui.set_compose_mode(0);
                            ui.set_reply_preview("".into());
                        }
                        if let Some(page) = rows {
                            apply_history(&ui, &mut active, page, 0);
                        }
                    }
                    Err(error) => ui.set_error(error.message.into()),
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let folder_active = active.clone();
    let folder_chats = chat_list.clone();
    ui.on_select_folder(move |index| {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        {
            let Ok(mut state) = folder_chats.lock() else {
                return;
            };
            state.folder = index;
        }
        ui.set_selected_folder(index);
        refresh_visible(&ui, &folder_active, &folder_chats);
    });

    let ui_weak = ui.as_weak();
    let search_state = state.clone();
    let search_host = host.clone();
    let search_runtime = runtime.handle().clone();
    let search_active = active.clone();
    ui.on_search(move |query| {
        let query = query.trim().to_string();
        if query.is_empty() {
            return;
        }
        let Some(account) = search_active
            .lock()
            .ok()
            .and_then(|active| active.account.clone())
        else {
            return;
        };
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_search_open(true);
            ui.set_error("".into());
        }
        let state = search_state.clone();
        let host = search_host.clone();
        search_runtime.spawn(async move {
            let result = state
                .search_messages(&account, None, &query, 50, &host)
                .await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    match result {
                        Ok(hits) => {
                            ui.set_search_results(ModelRc::new(VecModel::from(search_rows(hits))));
                        }
                        Err(error) => {
                            ui.set_search_open(false);
                            ui.set_error(error.message.into());
                        }
                    }
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    ui.on_open_result(move |index| {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        let Some(result) = ui.get_search_results().row_data(index as usize) else {
            return;
        };
        let target = result.chat_id.to_string();
        let chats = ui.get_chats();
        if let Some(position) = (0..chats.row_count()).find(|position| {
            chats
                .row_data(*position)
                .is_some_and(|chat| chat.id.as_str() == target)
        }) {
            ui.set_search_open(false);
            ui.set_search_query("".into());
            ui.invoke_select_chat(position as i32);
        } else {
            ui.set_error("That conversation is no longer available.".into());
        }
    });

    let ui_weak = ui.as_weak();
    ui.on_clear_search(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_search_open(false);
            ui.set_search_query("".into());
            ui.set_search_results(ModelRc::new(VecModel::from(Vec::<SearchRow>::new())));
            ui.set_contact_results(ModelRc::new(VecModel::from(Vec::<ContactRow>::new())));
        }
    });

    let ctx = UiContext {
        state: state.clone(),
        host: host.clone(),
        runtime: runtime.handle().clone(),
        active: active.clone(),
    };
    handlers::calls::register(&ui, &ctx);
    handlers::session::register(&ui, &ctx, &playback_dir);
    handlers::secrets::register(&ui, &ctx, recorder.clone(), &playback_dir);
    handlers::transport::register(&ui, &ctx, &playback_dir);
    handlers::organize::register(&ui, &ctx, chat_list.clone());
    handlers::profile::register(&ui, &ctx, &appearance, chat_list.clone());
    handlers::settings::register(
        &ui,
        &ctx,
        app_lock.clone(),
        chat_list.clone(),
        platform_state.clone(),
    );
    handlers::editor::register(&ui, &ctx, editor_shared.clone(), playback_dir.clone());
    handlers::export::register(&ui, &ctx, platform_state.clone());
    handlers::outbox::register(&ui, &ctx);
    handlers::paste::register(&ui, &ctx, editor_shared.clone());
    handlers::groups::register(&ui, &ctx, chat_list.clone());
    handlers::downloads::register(
        &ui,
        &ctx,
        catalog_items.clone(),
        &app_dirs().1.join("playback-cache"),
    );
    handlers::bookmarks::register(&ui, &ctx);
    handlers::rich_media::register(&ui, &ctx);
    handlers::effects::register(
        &ui,
        &ctx,
        &appearance,
        chat_list.clone(),
        effects_list.clone(),
        &playback_dir,
    );
    handlers::stories::register(&ui, &ctx, recorder.clone(), &playback_dir);
    handlers::ghost::register(&ui, &ctx);
    handlers::inline::register(&ui, &ctx);

    let live_ui = ui.as_weak();
    let live_host = host.clone();
    let live_state = state.clone();
    let live_active = active.clone();
    let live_chat_list = chat_list.clone();
    runtime.handle().spawn(async move {
        loop {
            let event = match live_events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    live_events_handle_conversation(
                        &live_ui,
                        &live_state,
                        &live_active,
                        &live_chat_list,
                    )
                    .await;
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            let name = event.name.clone();
            match name.as_str() {
                "telegram://presence" => {
                    let payload = event.payload;
                    let active = live_active.clone();
                    let ui = live_ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = ui.upgrade() else {
                            return;
                        };
                        let Ok(active) = active.lock() else {
                            return;
                        };
                        let Some(chat_id) = payload.get("chat_id").and_then(|value| value.as_i64())
                        else {
                            return;
                        };
                        let action = payload
                            .get("action")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let Some(current) = active.chat.as_deref() else {
                            return;
                        };
                        if !chat_matches(current, chat_id) {
                            return;
                        }
                        match action {
                            "typing" => {
                                ui.set_typing(true);
                                start_typing_expiry(ui.as_weak());
                            }
                            "online" => ui.set_subtitle("online".into()),
                            "offline" => ui.set_subtitle(kind_subtitle("private").into()),
                            _ => {}
                        }
                    });
                }
                "telegram://conversation" => {
                    if event.payload["change"]["kind"] == "outbox" {
                        refresh_delivery(
                            &tokio::runtime::Handle::current(),
                            live_state.clone(),
                            live_active.clone(),
                            live_ui.clone(),
                        );
                        continue;
                    }
                    // Read the connection state from this event before refreshing,
                    // then debounce the many conversation events into one refresh.
                    let connection = event
                        .payload
                        .get("change")
                        .and_then(|change| change.get("state"))
                        .and_then(|state| state.as_str())
                        .map(|state| state == "online");
                    if let Some(online) = connection {
                        let ui = live_ui.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui.upgrade() {
                                ui.set_connected(online);
                            }
                        });
                    }
                    {
                        let change = event.payload.get("change");
                        if change.and_then(|c| c.get("kind")).and_then(|v| v.as_str())
                            == Some("messages")
                            && change
                                .and_then(|c| c.get("notify"))
                                .and_then(|v| v.as_bool())
                                == Some(true)
                        {
                            let chat_id = change
                                .and_then(|c| c.get("chatId"))
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_owned();
                            let title = change
                                .and_then(|c| c.get("chat"))
                                .and_then(|c| c.get("title"))
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_owned();
                            let muted = change
                                .and_then(|c| c.get("chat"))
                                .and_then(|c| c.get("isMuted"))
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let current_chat = live_active
                                .lock()
                                .ok()
                                .and_then(|active_ref| active_ref.chat.clone());
                            if !muted && current_chat.as_deref() != Some(chat_id.as_str()) {
                                let mut notes: Vec<(String, String)> = Vec::new();
                                if let Some(messages) = change
                                    .and_then(|c| c.get("messages"))
                                    .and_then(|v| v.as_array())
                                {
                                    for message in messages {
                                        let outgoing = message
                                            .get("outgoing")
                                            .and_then(|v| v.as_bool())
                                            .unwrap_or(false);
                                        let text = message
                                            .get("text")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or_default()
                                            .trim()
                                            .to_owned();
                                        if !outgoing && !text.is_empty() {
                                            notes.push((
                                                title.clone(),
                                                text.chars().take(140).collect(),
                                            ));
                                        }
                                    }
                                }
                                if !notes.is_empty() {
                                    let ui = live_ui.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(ui) = ui.upgrade() {
                                            if ui.get_desktop_notifications()
                                                && !ui.get_app_locked()
                                                && !ui.get_streamer_mode()
                                            {
                                                for (summary, body) in notes {
                                                    show_toast(summary, body);
                                                }
                                            }
                                        }
                                    });
                                }
                            }
                        }
                    }
                    live_events_handle_conversation(
                        &live_ui,
                        &live_state,
                        &live_active,
                        &live_chat_list,
                    )
                    .await;
                }
                "telegram://login_qr" => {
                    let status_text = event
                        .payload
                        .get("status")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let url = event
                        .payload
                        .get("url")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned);
                    let account_id = event
                        .payload
                        .get("accountId")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned);
                    let message = event
                        .payload
                        .get("message")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned);
                    if let Some(account_id) = account_id {
                        let _ = live_state
                            .ensure_call_listener(&account_id, &live_host)
                            .await;
                        if let Ok((account, rows)) = load_chats(&live_state).await {
                            spawn_load_folders(
                                &tokio::runtime::Handle::current(),
                                live_state.clone(),
                                live_chat_list.clone(),
                                live_active.clone(),
                                live_ui.clone(),
                                account.clone(),
                            );
                            let active2 = live_active.clone();
                            let chats2 = live_chat_list.clone();
                            let ui2 = live_ui.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = ui2.upgrade() {
                                    show_chats(&ui, rows, account, &active2, &chats2);
                                    ui.set_qr_open(false);
                                    ui.set_notice("Signed in with QR code.".into());
                                }
                            });
                        }
                    } else {
                        let status = message.unwrap_or(status_text);
                        let ui = live_ui.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui.upgrade() {
                                if let Some(image) = url.as_deref().and_then(qr_image) {
                                    ui.set_qr_image(image);
                                }
                                if !status.is_empty() {
                                    ui.set_qr_status(status.into());
                                }
                            }
                        });
                    }
                }
                "telegram://download" => {
                    if let Some(account) = current_account(&live_active) {
                        if let Ok(items) = live_state.list_downloads(&account).await {
                            let rows = download_rows(&items);
                            let ui = live_ui.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = ui.upgrade() {
                                    ui.set_download_rows(ModelRc::new(VecModel::from(rows)));
                                }
                            });
                        }
                    }
                }
                "telegram://call" => {
                    let payload = event.payload;
                    let ui = live_ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = ui.upgrade() else {
                            return;
                        };
                        let text = |key: &str| {
                            payload
                                .get(key)
                                .and_then(|value| value.as_str())
                                .unwrap_or_default()
                                .to_owned()
                        };
                        let snapshot = rustgram::telegram::calls::CallSnapshot {
                            account_id: text("account_id"),
                            call_id: payload.get("call_id").and_then(|value| value.as_i64()),
                            user_id: payload.get("user_id").and_then(|value| value.as_i64()),
                            chat_title: payload
                                .get("chatTitle")
                                .and_then(|value| value.as_str())
                                .map(str::to_owned),
                            video: payload
                                .get("video")
                                .and_then(|value| value.as_bool())
                                .unwrap_or(false),
                            direction: text("direction"),
                            phase: text("phase"),
                            muted: payload
                                .get("muted")
                                .and_then(|value| value.as_bool())
                                .unwrap_or(false),
                            connection: text("connection"),
                            error: payload
                                .get("error")
                                .and_then(|value| value.as_str())
                                .map(str::to_owned),
                            started_at: payload.get("started_at").and_then(|value| value.as_i64()),
                        };
                        let fallback = ui.get_call_title().to_string();
                        apply_call_snapshot(&ui, &snapshot, &fallback);
                    });
                }
                _ => {}
            }
        }
    });

    // Apply the saved window/taskbar icon once the event loop has created the
    // native window (the HWND does not exist before run()). A short single-shot
    // timer fires inside the loop after the window is up; keep it alive through
    // run() by binding it to a local that outlives the blocking call.
    let startup_pack = runtime
        .block_on(appearance.get())
        .map(|settings| settings.icon_pack)
        .unwrap_or_else(|_| "classic".to_owned());
    let startup_icon_dir = app_dirs().1.join("appearance-icons");
    let _icon_timer = slint::Timer::default();
    _icon_timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_millis(250),
        move || {
            let _ = local_data::appearance_icons::apply(&startup_icon_dir, &startup_pack);
        },
    );

    // Restore the saved notification-sound preference and window bounds.
    let startup_platform = runtime.block_on(platform_state.get()).unwrap_or_default();
    NOTIFICATION_SOUND.store(
        startup_platform.notification_sound,
        std::sync::atomic::Ordering::SeqCst,
    );
    CLOSE_TO_TRAY.store(
        startup_platform.close_to_tray,
        std::sync::atomic::Ordering::SeqCst,
    );
    if startup_platform.close_to_tray {
        let _ = tray_start(ui.as_weak());
    }
    let startup_window = startup_platform.window;
    let _window_timer = slint::Timer::default();
    _window_timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_millis(400),
        move || {
            if let Some(window) = startup_window {
                local_data::platform::restore_window(&window);
            }
        },
    );

    // Platform ticker: app-lock enforcement (idle auto-lock and
    // lock-on-minimize), deep-link intake, and window-bounds persistence.
    {
        let ticker_lock = app_lock.clone();
        let ticker_host = host.clone();
        let ticker_chats = chat_list.clone();
        let ticker_platform = platform_state.clone();
        let ticker_state = state.clone();
        let ticker_active = active.clone();
        let ticker_ui = ui.as_weak();
        let ticker_link_dir = app_dirs().1;
        runtime.handle().spawn(async move {
            let mut was_minimized = false;
            let mut last_tooltip = String::new();
            let mut last_rect: Option<local_data::platform::WindowRect> = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                // Deep links: the startup argument, or a second instance's
                // link-pending.txt drop file.
                if pending_link.is_none() {
                    let pending_path = ticker_link_dir.join("link-pending.txt");
                    if let Ok(text) = std::fs::read_to_string(&pending_path) {
                        let _ = std::fs::remove_file(&pending_path);
                        pending_link = parse_deep_link(&text);
                    }
                }
                if let Some(link) = pending_link.clone() {
                    if let Some(account) = current_account(&ticker_active) {
                        pending_link = None;
                        match link {
                            DeepLink::OpenUser(name) => {
                                let result = rustgram::telegram::contacts::search_contacts(
                                    native_host::State::new(&ticker_state),
                                    account,
                                    name,
                                )
                                .await;
                                let tick = ticker_ui.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    let Some(ui) = tick.upgrade() else {
                                        return;
                                    };
                                    match result {
                                        Ok(profiles) => {
                                            if let Some(profile) = profiles.first() {
                                                ui.invoke_open_contact(
                                                    profile.user.id.clone().into(),
                                                );
                                            } else {
                                                ui.set_error(
                                                    "No user with that username was found.".into(),
                                                );
                                            }
                                        }
                                        Err(error) => ui.set_error(error.into()),
                                    }
                                });
                            }
                            DeepLink::JoinInvite(hash) => {
                                let tick = ticker_ui.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(ui) = tick.upgrade() {
                                        ui.set_join_target(format!("https://t.me/+{hash}").into());
                                        ui.invoke_join_chat();
                                    }
                                });
                            }
                        }
                    }
                }
                // Persist window bounds when they change.
                if let Some(rect) = local_data::platform::own_window_rect() {
                    if last_rect != Some(rect) {
                        last_rect = Some(rect);
                        let mut settings = ticker_platform.get().await.unwrap_or_default();
                        settings.window = Some(rect);
                        let _ = ticker_platform.set(settings).await;
                    }
                }
                // Mini app: sync webview bounds on the UI thread and prolong
                // the webview session roughly every 50 seconds.
                {
                    let tick = ticker_ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = tick.upgrade() {
                            if ui.get_miniapp_open() {
                                sync_miniapp_bounds(&ui);
                            }
                        }
                    });
                    let due = {
                        let Ok(active_ref) = ticker_active.lock() else {
                            continue;
                        };
                        match (active_ref.account.clone(), active_ref.miniapp_query) {
                            (Some(account), Some(query_id))
                                if active_ref.miniapp_bot != 0
                                    && active_ref
                                        .miniapp_prolonged_at
                                        .is_none_or(|at| at.elapsed().as_secs() >= 50) =>
                            {
                                Some((account, active_ref.miniapp_bot, query_id))
                            }
                            _ => None,
                        }
                    };
                    if let Some((account, bot_id, query_id)) = due {
                        let chat = ticker_active
                            .lock()
                            .ok()
                            .and_then(|active_ref| active_ref.chat.clone())
                            .unwrap_or_default();
                        let result = ticker_state
                            .prolong_web_view(&account, &chat, bot_id, query_id, &ticker_host)
                            .await;
                        match result {
                            Ok(()) => {
                                if let Ok(mut active_ref) = ticker_active.lock() {
                                    active_ref.miniapp_prolonged_at =
                                        Some(std::time::Instant::now());
                                }
                            }
                            Err(_) => {
                                if let Ok(mut active_ref) = ticker_active.lock() {
                                    active_ref.miniapp_query = None;
                                    active_ref.miniapp_bot = 0;
                                    active_ref.miniapp_prolonged_at = None;
                                }
                                let tick = ticker_ui.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    close_miniapp_webview();
                                    if let Some(ui) = tick.upgrade() {
                                        ui.set_miniapp_open(false);
                                        ui.set_miniapp_url("".into());
                                        ui.set_notice("The mini app session ended.".into());
                                    }
                                });
                            }
                        }
                    }
                }
                // Tray tooltip reflects the total unread count.
                {
                    let unread: i32 = ticker_chats
                        .lock()
                        .map(|list| {
                            list.rows
                                .iter()
                                .map(|row| row.unread)
                                .filter(|count| *count > 0)
                                .sum()
                        })
                        .unwrap_or(0);
                    let tip = if unread > 0 {
                        format!("RustGram — {unread} unread")
                    } else {
                        "RustGram".to_owned()
                    };
                    if tip != last_tooltip {
                        last_tooltip = tip.clone();
                        tray_set_tooltip(&tip);
                    }
                }
                // App-lock enforcement.
                let Ok(status) = ticker_lock.status().await else {
                    continue;
                };
                if !status.enabled {
                    was_minimized = false;
                    continue;
                }
                let minimized = local_data::platform::own_window_minimized().unwrap_or(false);
                let minimize_edge = minimized && !was_minimized;
                was_minimized = minimized;
                if status.locked {
                    continue;
                }
                let should_lock = (status.lock_on_minimize && minimize_edge)
                    || (status.auto_lock_seconds > 0
                        && windows_idle_seconds() >= status.auto_lock_seconds as u64);
                if should_lock {
                    if let Ok(locked) = ticker_lock.lock().await {
                        if locked.locked {
                            let ticker = ticker_ui.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = ticker.upgrade() {
                                    ui.set_lock_passcode("".into());
                                    ui.set_app_locked(true);
                                }
                            });
                        }
                    }
                }
            }
        });
    }

    ui.window().on_close_requested(|| {
        if CLOSE_TO_TRAY.load(std::sync::atomic::Ordering::SeqCst) {
            slint::CloseRequestResponse::HideWindow
        } else {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::KeepWindowShown
        }
    });

    let _database = database;
    let result = ui.run();
    draft_timer.stop();
    if let Ok(active) = active.lock() {
        if let Some(write) = current_draft(&ui, &active) {
            let _ = draft_tx.send(Some(write));
        }
    }
    let _ = draft_tx.send(None);
    if let Err(error) = runtime.block_on(draft_worker) {
        eprintln!("Draft worker stopped: {error}");
    }
    result
}

// Coalesce a burst of conversation events, then reconcile the chat list and the
// currently open history once the stream goes quiet for 150 ms.
async fn live_events_handle_conversation(
    live_ui: &Weak<AppWindow>,
    live_state: &Arc<TelegramState>,
    live_active: &SharedActiveChat,
    live_chat_list: &SharedChatList,
) {
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let (Some(account), token, oldest) = ({
        let Ok(active) = live_active.lock() else {
            return;
        };
        (
            active.account.clone(),
            active.token(),
            active.history.messages.keys().next().copied(),
        )
    }) else {
        return;
    };
    let chats = match live_state.get_chats(&account).await {
        Ok(chats) => chats,
        Err(_) => return,
    };
    let all_rows = chat_rows(chats);
    let page = if let Some(token) = &token {
        load_messages(live_state, &account, &token.chat, oldest)
            .await
            .ok()
    } else {
        None
    };
    if let (Some(token), Some(page_ref)) = (&token, &page) {
        let translation = live_active.lock().ok().and_then(|a| {
            (a.matches(token) && a.auto_translate).then(|| {
                (
                    a.translation_generation,
                    a.auto_lang.clone(),
                    a.translations.keys().copied().collect::<HashSet<_>>(),
                )
            })
        });
        if let Some((generation, lang, known)) = translation {
            let mut fresh: Vec<(i32, String)> = Vec::new();
            for message in &page_ref.messages {
                if !live_active
                    .lock()
                    .is_ok_and(|a| a.translating(token, generation))
                {
                    break;
                }
                if !message.outgoing
                    && !message.text.trim().is_empty()
                    && !known.contains(&message.id)
                {
                    if let Ok(translated) = live_state
                        .translate_message(&account, &token.chat, message.id, &lang)
                        .await
                    {
                        fresh.push((message.id, translated));
                    }
                }
            }
            if !fresh.is_empty() {
                if let Ok(mut active_ref) = live_active.lock() {
                    if active_ref.translating(token, generation) {
                        active_ref.translations.extend(fresh);
                    }
                }
            }
        }
    }
    let ui = live_ui.clone();
    let active = live_active.clone();
    let chat_list = live_chat_list.clone();
    let _ = slint::invoke_from_event_loop(move || {
        {
            let Some(ui) = ui.upgrade() else {
                return;
            };
            let Ok(mut active) = active.lock() else {
                return;
            };
            let Ok(mut chat_list) = chat_list.lock() else {
                return;
            };
            if active.account.as_deref() != Some(account.as_str()) {
                return;
            }
            // Filter and select at application time, not before the await:
            // the user may have switched chat or folder in the meantime.
            chat_list.rows = all_rows;
            let rows = filtered_chats(&chat_list.rows, &FolderView::from_state(&chat_list));
            let selected_index = active
                .chat
                .as_ref()
                .and_then(|id| rows.iter().position(|chat| chat.id.as_str() == id));
            ui.set_chats(ModelRc::new(VecModel::from(rows)));
            if let Some(index) = selected_index {
                ui.set_selected_chat(index as i32);
                if let Some(chat) = chat_list
                    .rows
                    .iter()
                    .find(|chat| active.chat.as_deref() == Some(chat.id.as_str()))
                {
                    active.read_outbox_max = chat.read_outbox_max;
                }
                if token.as_ref().is_some_and(|token| active.matches(token)) {
                    ui.set_typing(false);
                    if let Some(page) = page {
                        apply_history(&ui, &mut active, page, 0);
                    }
                }
            } else {
                ui.set_typing(false);
                clear_conversation(&ui, &mut active);
            }
        }
    });
}

// A typing indicator clears itself if no further typing update arrives.
pub(crate) fn start_typing_expiry(ui: Weak<AppWindow>) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(3500));
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui.upgrade() {
                ui.set_typing(false);
            }
        });
    });
}
