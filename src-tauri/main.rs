slint::include_modules!();

#[cfg(test)]
mod appearance_tests;
#[cfg(test)]
mod conversation_tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rustgram::telegram::cache::{ConversationMessage, MessagePage};
use std::time::{SystemTime, UNIX_EPOCH};

use animato::{Easing, Tween, Update};
use rustgram::local_data;
use rustgram::telegram::media_store::stage_media;
use rustgram::telegram::uploads::queue_media;
use rustgram::telegram::{
    ApiError, LoginRequest, LoginResponse, LoginStatus, SecretString, TelegramState,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};

fn start_reveal(ui: slint::Weak<AppWindow>) {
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

fn media_kind(path: &std::path::Path) -> &'static str {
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

fn initials(title: &str) -> String {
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

fn chat_time(date: i64) -> String {
    chrono::DateTime::from_timestamp(date, 0)
        .map(|value| value.format("%H:%M").to_string())
        .unwrap_or_default()
}

fn avatar_tint(index: usize) -> slint::Color {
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
struct ViewToken {
    account: String,
    chat: String,
    generation: u64,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct ComposerState {
    text: String,
    mode: i32,
    target: i32,
    target_text: String,
    target_outgoing: bool,
    preview: String,
    attachments: Vec<(String, String, String)>,
}

#[derive(Default)]
struct HistoryWindow {
    messages: BTreeMap<i32, ConversationMessage>,
    revision: i64,
    next_before: Option<i32>,
    has_more: bool,
    server_initialized: bool,
}

impl HistoryWindow {
    // A cache window is authoritative only for its covered range. Keep older
    // pages if a live refresh started before an older-page request completed.
    fn apply(&mut self, page: MessagePage, older: bool) -> bool {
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
struct ActiveChat {
    account: Option<String>,
    chat: Option<String>,
    attachments: Vec<(String, String, String)>,
    client_sequence: u64,
    generation: u64,
    read_outbox_max: i32,
    draft_loaded: bool,
    outbox_revision: u64,
    previews: HashMap<i32, MediaThumb>,
    media_info: HashMap<i32, MediaMeta>,
    playback: SharedPlayback,
    playback_engine: SharedEngine,
    history: HistoryWindow,
    drafts: HashMap<(String, String), ComposerState>,
    sending: HashSet<(String, String)>,
    // Poll selections made in this session, keyed by message id. The cached
    // poll payload carries no "chosen" state, so votes live here until reload.
    poll_choices: HashMap<i32, Vec<i32>>,
    pinned_ids: HashSet<i32>,
    // Media-bearing message ids in the open history, for viewer navigation.
    viewer_ids: Vec<i32>,
    viewer_pos: usize,
    viewer_asset: Option<String>,
    story_chat: Option<String>,
    story_title: String,
    story_ids: Vec<i32>,
    story_items: Vec<rustgram::telegram::stories::StoryItemView>,
    story_pos: usize,
    story_generation: u64,
    bookmarks: HashSet<(String, i32)>,
    msg_bulk: HashSet<i32>,
    msg_bulk_mode: bool,
    translations: HashMap<i32, String>,
    auto_translate: bool,
    auto_lang: String,
    translation_generation: u64,
    inline_query_id: i64,
    inline_results: Vec<(String, String)>,
    gifts: Vec<rustgram::telegram::messaging::GiftView>,
    miniapp_bot: i64,
    miniapp_query: Option<i64>,
    miniapp_prolonged_at: Option<std::time::Instant>,
    story_video: Option<Box<VideoSession>>,
}

impl ActiveChat {
    fn token(&self) -> Option<ViewToken> {
        Some(ViewToken {
            account: self.account.clone()?,
            chat: self.chat.clone()?,
            generation: self.generation,
        })
    }

    fn matches(&self, token: &ViewToken) -> bool {
        self.token().as_ref() == Some(token)
    }

    fn invalidate(&mut self) {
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

    fn translating(&self, token: &ViewToken, generation: u64) -> bool {
        self.matches(token) && self.auto_translate && self.translation_generation == generation
    }

    fn next_story_request(&mut self) -> u64 {
        self.story_generation = self.story_generation.wrapping_add(1);
        self.story_generation
    }

    fn story_matches(&self, generation: u64, account: &str, chat: &str, id: i32) -> bool {
        self.story_generation == generation
            && self.account.as_deref() == Some(account)
            && self.story_chat.as_deref() == Some(chat)
            && self.story_ids.get(self.story_pos) == Some(&id)
    }

    fn finish_send(&mut self, key: &(String, String), submitted: &ComposerState, accepted: bool) {
        self.sending.remove(key);
        if accepted && self.drafts.get(key) == Some(submitted) {
            self.drafts.remove(key);
        }
    }
}

type SharedActiveChat = Arc<Mutex<ActiveChat>>;

fn composer(ui: &AppWindow, active: &ActiveChat) -> ComposerState {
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

fn save_composer(ui: &AppWindow, active: &mut ActiveChat) {
    if let Some(token) = active.token() {
        let draft = composer(ui, active);
        active.drafts.insert((token.account, token.chat), draft);
    }
}

type DraftWrite = (String, String, String, Option<i32>);

fn draft_write(active: &ActiveChat, text: String, mode: i32, target: i32) -> Option<DraftWrite> {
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

fn current_draft(ui: &AppWindow, active: &ActiveChat) -> Option<DraftWrite> {
    draft_write(
        active,
        ui.get_draft().to_string(),
        ui.get_compose_mode(),
        ui.get_selected_message(),
    )
}

fn attachment_label(attachments: &[(String, String, String)]) -> String {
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

fn set_attachment_ui(ui: &AppWindow, attachments: &[(String, String, String)]) {
    ui.set_has_attachment(!attachments.is_empty());
    ui.set_attachment_name(attachment_label(attachments).into());
}

async fn stage_paths(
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

fn album_kinds_ok(attachments: &[(String, String, String)]) -> bool {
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
fn consume_queued(draft: &mut ComposerState, submitted: &ComposerState, count: usize) {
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

#[allow(clippy::too_many_arguments)]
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

fn restore_composer(ui: &AppWindow, draft: &ComposerState) {
    ui.set_draft(draft.text.clone().into());
    ui.set_compose_mode(draft.mode);
    ui.set_selected_message(draft.target);
    ui.set_selected_message_text(draft.target_text.clone().into());
    ui.set_selected_message_outgoing(draft.target_outgoing);
    ui.set_reply_preview(draft.preview.clone().into());
    ui.set_confirm_delete(false);
    set_attachment_ui(ui, &draft.attachments);
}

fn reset_chat_options(ui: &AppWindow) {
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
    ui.set_translation_language(if ui.get_locale_name() == "ar" {
        "en".into()
    } else {
        ui.get_locale_name()
    });
}

fn clear_conversation(ui: &AppWindow, active: &mut ActiveChat) {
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

fn rebuild_rows(ui: &AppWindow, active: &ActiveChat) {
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

fn apply_history(ui: &AppWindow, active: &mut ActiveChat, page: MessagePage, mode: i32) {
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
struct ChatListState {
    rows: Vec<ChatRow>,
    folder: i32,
    categories: Vec<rustgram::telegram::organization::ChatCategory>,
    server_folders: Vec<rustgram::telegram::folders::FolderInfo>,
    bulk: HashSet<String>,
    bulk_mode: bool,
    sort: String,
}

type SharedChatList = Arc<Mutex<ChatListState>>;

struct FolderView<'a> {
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

fn server_folder_matches(info: &rustgram::telegram::folders::FolderInfo, chat: &ChatRow) -> bool {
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

fn folder_matches(chat: &ChatRow, view: &FolderView<'_>) -> bool {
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

fn filtered_chats(rows: &[ChatRow], view: &FolderView<'_>) -> Vec<ChatRow> {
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

fn builtin_folders() -> Vec<FolderRow> {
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

fn set_folders_model(ui: &AppWindow, chat_list: &SharedChatList) {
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

fn refresh_visible(ui: &AppWindow, active: &SharedActiveChat, chat_list: &SharedChatList) {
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

fn spawn_load_folders(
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

fn spawn_load_categories(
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

fn app_dirs() -> (std::path::PathBuf, std::path::PathBuf) {
    let config_base = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let data_base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    (
        config_base.join("com.rustgram.desktop"),
        data_base.join("com.rustgram.desktop"),
    )
}

fn login_request(action: &str, value: String) -> Option<LoginRequest> {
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

// A resolved palette that the Slint Theme global is populated from.
#[derive(Clone, Copy)]
struct Palette {
    ink: slint::Color,
    body: slint::Color,
    muted: slint::Color,
    faint: slint::Color,
    line: slint::Color,
    canvas: slint::Color,
    surface: slint::Color,
    sidebar: slint::Color,
    accent: slint::Color,
    accent_strong: slint::Color,
    accent_soft: slint::Color,
    danger: slint::Color,
    bubble_in: slint::Color,
    hover: slint::Color,
    selection: slint::Color,
}

fn rgb(r: u8, g: u8, b: u8) -> slint::Color {
    slint::Color::from_rgb_u8(r, g, b)
}

// Whether Windows is currently using dark app mode, for theme = "system".
// Reads AppsUseLightTheme (the "default app mode" setting); falls back to the
// DWM accent colorization luminance if the key is unavailable, and to light.
#[cfg(windows)]
fn system_prefers_dark() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = to_wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: pointers reference valid, correctly sized locals.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut _,
            &mut size,
        )
    };
    if status == 0 {
        // AppsUseLightTheme: 0 = dark, 1 = light.
        return data == 0;
    }
    system_prefers_dark_dwm()
}

#[cfg(windows)]
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn system_prefers_dark_dwm() -> bool {
    use windows_sys::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut color: u32 = 0;
    let mut opaque: windows_sys::core::BOOL = 0;
    // SAFETY: out-parameters are valid for the duration of the call.
    let ok = unsafe { DwmGetColorizationColor(&mut color, &mut opaque) } == 0;
    if !ok {
        return false;
    }
    let r = ((color >> 16) & 0xFF) as f32;
    let g = ((color >> 8) & 0xFF) as f32;
    let b = (color & 0xFF) as f32;
    // Rec. 601 luma; the threshold matches Windows' perceived-dark boundary.
    (0.299 * r + 0.587 * g + 0.114 * b) < 128.0
}

#[cfg(not(windows))]
fn system_prefers_dark() -> bool {
    false
}

// Seconds since the last keyboard/mouse input anywhere on the system, via
// GetLastInputInfo. Used to enforce the app-lock auto-lock delay.
#[cfg(windows)]
fn windows_idle_seconds() -> u64 {
    #[repr(C)]
    struct LastInputInfo {
        cb_size: u32,
        dw_time: u32,
    }
    extern "system" {
        fn GetLastInputInfo(info: *mut LastInputInfo) -> i32;
        fn GetTickCount64() -> u64;
    }
    let mut info = LastInputInfo {
        cb_size: std::mem::size_of::<LastInputInfo>() as u32,
        dw_time: 0,
    };
    // SAFETY: `info` is a valid, correctly sized LASTINPUTINFO for the call.
    let ok = unsafe { GetLastInputInfo(&mut info) };
    if ok == 0 {
        return 0;
    }
    // SAFETY: GetTickCount64 takes no arguments and has no preconditions.
    let now = unsafe { GetTickCount64() };
    now.saturating_sub(u64::from(info.dw_time)) / 1000
}

#[cfg(not(windows))]
fn windows_idle_seconds() -> u64 {
    0
}

// --- tg:// / telegram:// / t.me deep links ---------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum DeepLink {
    OpenUser(String),
    JoinInvite(String),
}

fn valid_link_name(text: &str) -> bool {
    text.len() >= 3
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn valid_invite_hash(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn parse_deep_link(arg: &str) -> Option<DeepLink> {
    let trimmed = arg.trim();
    let question = trimmed.find('?').unwrap_or(trimmed.len());
    let (base, query) = trimmed.split_at(question);
    let params: Vec<(&str, &str)> = query
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .collect();
    let host_and_path = base
        .strip_prefix("tg://")
        .or_else(|| base.strip_prefix("telegram://"))
        .or_else(|| base.strip_prefix("https://t.me/"))
        .or_else(|| base.strip_prefix("http://t.me/"))
        .or_else(|| base.strip_prefix("https://telegram.me/"))
        .or_else(|| base.strip_prefix("http://telegram.me/"))?;
    let segments: Vec<&str> = host_and_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if let Some((_, value)) = params.iter().find(|(key, _)| *key == "domain") {
        let name = value.trim().trim_start_matches('@');
        if valid_link_name(name) {
            return Some(DeepLink::OpenUser(name.to_owned()));
        }
        return None;
    }
    if let Some((_, value)) = params.iter().find(|(key, _)| *key == "invite") {
        let hash = value.trim();
        if valid_invite_hash(hash) {
            return Some(DeepLink::JoinInvite(hash.to_owned()));
        }
        return None;
    }
    match segments.as_slice() {
        ["resolve", name] if valid_link_name(name) => Some(DeepLink::OpenUser((*name).to_owned())),
        ["join", hash] if valid_invite_hash(hash) => Some(DeepLink::JoinInvite((*hash).to_owned())),
        ["joinchat", hash] if valid_invite_hash(hash) => {
            Some(DeepLink::JoinInvite((*hash).to_owned()))
        }
        [first] if first.starts_with('+') && valid_invite_hash(&first[1..]) => {
            Some(DeepLink::JoinInvite(first[1..].to_owned()))
        }
        [name] if valid_link_name(name) => Some(DeepLink::OpenUser((*name).to_owned())),
        _ => None,
    }
}

// Register OS fonts that cover non-Latin scripts as script fallbacks so Tamil,
// Hindi, Telugu, and Bengali text renders even when the chosen UI/chat font
// (e.g. Segoe UI) has no Indic glyphs. Slint's generic fallback chain resolves
// to the system UI font, which does not cover these scripts.
fn register_script_fallbacks() {
    use slint::fontique_012::fontique;
    let mut collection = slint::fontique_012::shared_collection();
    // Windows ships Nirmala UI (Nirmala.ttc) covering all Indic scripts.
    const INDIC_FAMILIES: &[&str] = &["Nirmala UI", "Nirmala UI Semilight"];
    // ISO 15924 tags: Tamil, Devanagari, Telugu, Bengali, Gujarati, Kannada,
    // Malayalam, Gurmukhi, Oriya, Sinhala, plus the generic Indic-block runs.
    const SCRIPTS: &[[u8; 4]] = &[
        *b"Taml", *b"Deva", *b"Telu", *b"Beng", *b"Gujr", *b"Knda", *b"Mlym", *b"Guru", *b"Orya",
        *b"Sinh",
    ];
    let families: Vec<_> = INDIC_FAMILIES
        .iter()
        .filter_map(|name| collection.family_id(name))
        .collect();
    if families.is_empty() {
        return;
    }
    for script in SCRIPTS {
        collection.append_fallbacks(
            fontique::FallbackKey::new(fontique::Script::from_bytes(*script), None),
            families.iter().copied(),
        );
    }
}

// Resolve "system" to a concrete light/dark choice using the OS.
fn resolve_theme(theme: &str) -> bool {
    match theme {
        "dark" => true,
        "light" => false,
        _ => system_prefers_dark(),
    }
}

fn palette_for(theme: &str, accent: &str) -> Palette {
    palette_for_inner(theme, accent)
}

fn palette_for_hc(theme: &str, accent: &str, high_contrast: bool) -> Palette {
    if !high_contrast {
        return palette_for(theme, accent);
    }
    let mut palette = palette_for_inner(theme, accent);
    if high_contrast {
        let dark = resolve_theme(theme);
        if dark {
            palette.muted = rgb(203, 213, 225);
            palette.faint = rgb(226, 232, 240);
            palette.line = rgb(100, 116, 139);
        } else {
            palette.ink = rgb(0, 0, 0);
            palette.body = rgb(15, 23, 42);
            palette.muted = rgb(51, 65, 85);
            palette.faint = rgb(71, 85, 105);
            palette.line = rgb(148, 163, 184);
        }
    }
    palette
}

fn palette_for_inner(theme: &str, accent: &str) -> Palette {
    // `system` follows the OS light/dark preference.
    let dark = resolve_theme(theme);
    let (accent, accent_strong, accent_soft) = match accent {
        "teal" => (
            rgb(13, 148, 136),
            rgb(15, 118, 110),
            dark.then(|| rgb(19, 78, 74)).unwrap_or(rgb(204, 251, 241)),
        ),
        "rose" => (
            rgb(225, 29, 72),
            rgb(190, 18, 60),
            dark.then(|| rgb(76, 5, 25)).unwrap_or(rgb(255, 228, 230)),
        ),
        "amber" => (
            rgb(217, 119, 6),
            rgb(180, 83, 9),
            dark.then(|| rgb(69, 26, 3)).unwrap_or(rgb(254, 243, 199)),
        ),
        _ => (
            rgb(37, 99, 235),
            rgb(29, 78, 216),
            dark.then(|| rgb(30, 58, 138)).unwrap_or(rgb(232, 238, 252)),
        ),
    };
    if dark {
        Palette {
            ink: rgb(226, 232, 240),
            body: rgb(203, 213, 225),
            muted: rgb(148, 163, 184),
            faint: rgb(100, 116, 139),
            line: rgb(51, 65, 85),
            canvas: rgb(15, 23, 42),
            surface: rgb(30, 41, 59),
            sidebar: rgb(15, 23, 42),
            accent,
            accent_strong,
            accent_soft,
            danger: rgb(248, 113, 113),
            bubble_in: rgb(30, 41, 59),
            hover: rgb(51, 65, 85),
            selection: rgb(30, 58, 138),
        }
    } else {
        Palette {
            ink: rgb(11, 18, 32),
            body: rgb(51, 65, 85),
            muted: rgb(100, 116, 139),
            faint: rgb(148, 163, 184),
            line: rgb(226, 232, 240),
            canvas: rgb(241, 245, 249),
            surface: rgb(255, 255, 255),
            sidebar: rgb(248, 250, 252),
            accent,
            accent_strong,
            accent_soft,
            danger: rgb(180, 35, 24),
            bubble_in: rgb(255, 255, 255),
            hover: rgb(241, 245, 249),
            selection: rgb(241, 245, 249),
        }
    }
}

fn font_family(name: &str) -> String {
    match name {
        "segoe" => "Segoe UI Variable Text".to_owned(),
        "serif" => "Georgia".to_owned(),
        "mono" => "Cascadia Mono".to_owned(),
        _ => "Segoe UI Variable Text".to_owned(),
    }
}

// The chat pane backdrop color for the selected global wallpaper. Solid tints
// stand in for the richer gradients the old webview drew.
fn wallpaper_color(name: &str, dark: bool) -> slint::Color {
    match name {
        "aurora" => rgb(0x0E, 0x3A, 0x4E),
        "dusk" => rgb(0x3B, 0x1F, 0x4E),
        "paper" => rgb(0xF5, 0xF0, 0xE6),
        "dots" | "grid" => {
            if dark {
                rgb(0x17, 0x22, 0x36)
            } else {
                rgb(0xE7, 0xEC, 0xF3)
            }
        }
        _ => {
            if dark {
                rgb(15, 23, 42)
            } else {
                rgb(241, 245, 249)
            }
        }
    }
}

fn apply_appearance(ui: &AppWindow, settings: &local_data::appearance::AppearanceSettings) {
    let dark = resolve_theme(&settings.theme);
    let palette = palette_for_hc(&settings.theme, &settings.accent, settings.high_contrast);
    let theme = ui.global::<Theme>();
    theme.set_ink(palette.ink);
    theme.set_body(palette.body);
    theme.set_muted(palette.muted);
    theme.set_faint(palette.faint);
    theme.set_line(palette.line);
    theme.set_canvas(palette.canvas);
    theme.set_surface(palette.surface);
    theme.set_sidebar(palette.sidebar);
    theme.set_accent(palette.accent);
    theme.set_accent_strong(palette.accent_strong);
    theme.set_accent_soft(palette.accent_soft);
    theme.set_danger(palette.danger);
    theme.set_bubble_in(palette.bubble_in);
    theme.set_hover(palette.hover);
    theme.set_selection(palette.selection);
    theme.set_font(font_family(&settings.ui_font).into());
    theme.set_scale((settings.font_scale as f32 / 100.0).clamp(0.8, 1.4));
    theme.set_bubble_radius(if settings.bubble_style == "square" {
        5.0
    } else {
        14.0
    });
    theme.set_chat_font(font_family(&settings.chat_font).into());
    theme.set_chat_font_size(settings.chat_font_size as f32);
    theme.set_wallpaper(wallpaper_color(&settings.global_wallpaper, dark));
    ui.set_theme_mode(settings.theme.clone().into());
    ui.set_accent_name(settings.accent.clone().into());
    ui.set_bubble_style(settings.bubble_style.clone().into());
    ui.set_chat_font_name(settings.chat_font.clone().into());
    ui.set_chat_font_size(settings.chat_font_size as i32);
    ui.set_wallpaper_name(settings.global_wallpaper.clone().into());
    ui.set_icon_pack_name(settings.icon_pack.clone().into());
    ui.set_locale_name(settings.locale.clone().into());
    // Arabic mirrors the layout (see AppWindow.rtl); the locale is the source of truth.
    theme.set_rtl(settings.locale == "ar");
    {
        let hidden = &settings.hidden_tabs;
        let has = |name: &str| hidden.iter().any(|tab| tab == name);
        ui.set_hidden_tabs_state(TabsHidden {
            all: has("All"),
            unread: has("Unread"),
            users: has("Users"),
            groups: has("Groups"),
            channels: has("Channels"),
            bots: has("Bots"),
            favorites: has("Favorites"),
            admin: has("Admin"),
            archived: has("Archive"),
        });
    }
    theme.set_reduce_motion(settings.reduced_motion);
    ui.set_ui_font_name(settings.ui_font.clone().into());
    ui.set_font_scale_value(settings.font_scale as i32);
    ui.set_reduce_motion_name(settings.reduced_motion);
    ui.set_high_contrast_name(settings.high_contrast);
    ui.set_desktop_notifications(settings.desktop_notifications);
    ui.set_show_chat_counter(settings.show_chat_counter);
    ui.set_sidebar_density_name(settings.sidebar_density.clone().into());
    ui.set_check_style_name(settings.check_style.clone().into());
    ui.set_chat_sort_name(settings.chat_sort.clone().into());
}

// Decoded preview kept as raw RGBA so it stays Send/Sync; the slint::Image is
// built on the UI thread when rows are constructed.
#[derive(Clone)]
struct MediaThumb {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    kind: String,
}

// Longest side of a stored preview; keeps decoding cheap and memory bounded.
const THUMB_MAX: u32 = 360;

fn decode_thumbnail(bytes: &[u8], kind: &str) -> Option<MediaThumb> {
    decode_image(bytes, kind, THUMB_MAX)
}

// Decode with the longest side capped at `max` (thumbnail previews vs. the
// full-screen media viewer). `load_from_memory` decodes the first frame of
// animated GIF/WebP, which is exactly what a static preview wants.
fn decode_image(bytes: &[u8], kind: &str, max: u32) -> Option<MediaThumb> {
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

fn thumb_to_image(thumb: &MediaThumb) -> slint::Image {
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
fn has_previewable_media(message: &rustgram::telegram::cache::ConversationMessage) -> bool {
    message.has_document || message.document_name.is_some()
}

// If the message's media is already cached locally, read and decode a preview.
// This uses the local-only metadata path so it never triggers a network fetch.
async fn cached_media_preview(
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

fn chat_rows(chats: Vec<rustgram::telegram::cache::ConversationChat>) -> Vec<ChatRow> {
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

fn message_rows(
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

fn search_rows(hits: Vec<rustgram::telegram::search::SearchHit>) -> Vec<SearchRow> {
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

fn current_account(active: &SharedActiveChat) -> Option<String> {
    active.lock().ok().and_then(|state| state.account.clone())
}

fn current_token(active: &SharedActiveChat) -> Option<ViewToken> {
    active.lock().ok().and_then(|state| state.token())
}

fn refresh_delivery(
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

fn parse_id_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

fn privacy_label(key: &str) -> &'static str {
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
fn privacy_mode(rules: &[rustgram::telegram::privacy::PrivacyRuleDto]) -> &'static str {
    match rules.first().map(|rule| rule.kind.as_str()) {
        Some("allowAll") => "everyone",
        Some("allowContacts") => "contacts",
        Some("disallowAll") => "nobody",
        _ => "custom",
    }
}

async fn fetch_privacy_rows(state: &Arc<TelegramState>, account: &str) -> Option<Vec<PrivacyRow>> {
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

fn retention_name(policy: rustgram::local_data::retention::RetentionPolicy) -> &'static str {
    use rustgram::local_data::retention::RetentionPolicy;
    match policy {
        RetentionPolicy::KeepAll => "keep_all",
        RetentionPolicy::Days30 => "days_30",
        RetentionPolicy::Days90 => "days_90",
        RetentionPolicy::Days365 => "days_365",
    }
}

fn retention_parse(value: &str) -> rustgram::local_data::retention::RetentionPolicy {
    use rustgram::local_data::retention::RetentionPolicy;
    match value {
        "days_30" => RetentionPolicy::Days30,
        "days_90" => RetentionPolicy::Days90,
        "days_365" => RetentionPolicy::Days365,
        _ => RetentionPolicy::KeepAll,
    }
}

fn apply_call_snapshot(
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
        .user_id
        .and_then(|user_id| {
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
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| fallback_title.to_owned());
    if ui.get_call_title().is_empty() || snapshot.user_id.is_some() {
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
fn show_viewer_at(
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

struct GroupData {
    details: rustgram::telegram::social::ManagedChat,
    members: Vec<MemberRow>,
    invites: Vec<InviteRow>,
    requests: Vec<JoinRequestRow>,
    welcomes: Vec<String>,
}

async fn fetch_group(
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

fn apply_group(ui: &AppWindow, data: &GroupData) {
    ui.set_group_title(data.details.title.clone().into());
    ui.set_group_description(data.details.description.clone().unwrap_or_default().into());
    ui.set_group_username(data.details.username.clone().unwrap_or_default().into());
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
    ui.set_group_edit_title(data.details.title.clone().into());
    ui.set_group_edit_description(data.details.description.clone().unwrap_or_default().into());
    ui.set_group_edit_username(data.details.username.clone().unwrap_or_default().into());
    ui.set_group_slow_mode(data.details.slow_mode_seconds as i32);
    ui.set_group_members(ModelRc::new(VecModel::from(data.members.clone())));
    ui.set_group_invites(ModelRc::new(VecModel::from(data.invites.clone())));
    ui.set_group_join_requests(ModelRc::new(VecModel::from(data.requests.clone())));
    ui.set_group_welcomes(ModelRc::new(VecModel::from(
        data.welcomes
            .iter()
            .map(|text| slint::SharedString::from(text.as_str()))
            .collect::<Vec<_>>(),
    )));
}

struct PollVoteJob {
    state: Arc<TelegramState>,
    host: native_host::AppHandle,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    token: ViewToken,
    message_id: i32,
    positions: Vec<u32>,
    oldest: Option<i32>,
}

// --- Media playback: ffmpeg decoding + rodio output. ---

#[derive(Clone)]
struct MediaMeta {
    kind: String,
    name: String,
}

fn fmt_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (hours, minutes, secs) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

struct AudioSession {
    message_id: i32,
    wav_path: std::path::PathBuf,
    source_path: std::path::PathBuf,
    duration: f64,
    base_pos: f64,
    since: Option<std::time::Instant>,
    playing: bool,
    muted: bool,
}

impl AudioSession {
    fn position(&self) -> f64 {
        let pos = self.base_pos
            + self
                .since
                .map(|started| started.elapsed().as_secs_f64())
                .unwrap_or(0.0);
        pos.min(self.duration.max(0.0))
    }

    fn volume(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            1.0
        }
    }
}

struct VideoSession {
    source_path: std::path::PathBuf,
    wav_path: Option<std::path::PathBuf>,
    child: Option<std::process::Child>,
    rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>,
    width: u32,
    height: u32,
    fps: f64,
    duration: f64,
    frames_shown: u64,
    playing: bool,
    muted: bool,
    ended: bool,
}

#[derive(Default)]
enum PlaybackState {
    #[default]
    Idle,
    Audio(Box<AudioSession>),
    Video(Box<VideoSession>),
}

type SharedPlayback = Arc<Mutex<PlaybackState>>;

#[derive(Default)]
struct AudioEngine {
    stream: Option<rodio::OutputStream>,
    handle: Option<rodio::OutputStreamHandle>,
    sink: Option<rodio::Sink>,
}

type SharedEngine = Arc<Mutex<AudioEngine>>;

// SAFETY: AudioEngine is only ever accessed behind a Mutex, so the rodio
// output stream is never touched concurrently. OutputStream is !Send only
// because of a raw pointer; cpal's underlying stream is thread-safe.
unsafe impl Send for AudioEngine {}

impl AudioEngine {
    fn play_at(
        &mut self,
        path: &std::path::Path,
        offset: f64,
        volume: f32,
        paused: bool,
    ) -> Result<(), String> {
        if self.handle.is_none() {
            let (stream, handle) = rodio::OutputStream::try_default()
                .map_err(|error| format!("No audio output device is available: {error}"))?;
            self.stream = Some(stream);
            self.handle = Some(handle);
        }
        let handle = self
            .handle
            .as_ref()
            .expect("output handle was just created");
        let sink = rodio::Sink::try_new(handle).map_err(|error| error.to_string())?;
        let file = std::fs::File::open(path)
            .map_err(|error| format!("Could not open the audio file: {error}"))?;
        let decoder = rodio::Decoder::new(file)
            .map_err(|error| format!("Could not decode the audio: {error}"))?;
        use rodio::Source as _;
        let source = decoder.skip_duration(std::time::Duration::from_secs_f64(offset.max(0.0)));
        sink.append(source);
        sink.set_volume(volume);
        if paused {
            sink.pause();
        }
        self.sink = Some(sink);
        Ok(())
    }

    fn pause(&mut self) {
        if let Some(sink) = &self.sink {
            sink.pause();
        }
    }

    fn resume(&mut self) {
        if let Some(sink) = &self.sink {
            sink.play();
        }
    }

    fn stop(&mut self) {
        if let Some(sink) = self.sink.take() {
            sink.stop();
        }
    }

    fn set_volume(&mut self, volume: f32) {
        if let Some(sink) = &self.sink {
            sink.set_volume(volume);
        }
    }
}

fn remove_quiet(path: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("[playback] removing temporary file: {error}");
        }
    }
}

fn stop_playback(playback: &SharedPlayback, engine: &SharedEngine) {
    let state = std::mem::take(&mut *playback.lock().unwrap_or_else(|error| error.into_inner()));
    match state {
        PlaybackState::Idle => {}
        PlaybackState::Audio(session) => {
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.stop();
            }
            remove_quiet(&session.wav_path);
            remove_quiet(&session.source_path);
        }
        PlaybackState::Video(mut session) => {
            if let Some(mut child) = session.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            drop(session.rx.take());
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.stop();
            }
            if let Some(wav) = &session.wav_path {
                remove_quiet(wav);
            }
            remove_quiet(&session.source_path);
        }
    }
}

fn stop_video_playback(playback: &SharedPlayback, engine: &SharedEngine) {
    let state = std::mem::take(&mut *playback.lock().unwrap_or_else(|error| error.into_inner()));
    match state {
        PlaybackState::Video(mut session) => {
            if let Some(mut child) = session.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            drop(session.rx.take());
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.stop();
            }
            if let Some(wav) = &session.wav_path {
                remove_quiet(wav);
            }
            remove_quiet(&session.source_path);
        }
        other => {
            *playback.lock().unwrap_or_else(|error| error.into_inner()) = other;
        }
    }
}

// --- Voice recording (cpal input -> WAV -> Ogg/Opus for sending). ---

struct Recording {
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<Result<std::path::PathBuf, String>>>,
    started: std::time::Instant,
    path: std::path::PathBuf,
}

type SharedRecorder = Arc<Mutex<Option<Recording>>>;

fn write_wav(
    path: &std::path::Path,
    samples: &[f32],
    rate: u32,
    channels: u16,
) -> Result<(), String> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(path)
        .map_err(|error| format!("Could not create the recording file: {error}"))?;
    let data_bytes = (samples.len() * 2) as u32;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&rate.to_le_bytes());
    header.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    header.extend_from_slice(&(channels * 2).to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    file.write_all(&header)
        .map_err(|error| format!("Could not write the recording: {error}"))?;
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        pcm.extend_from_slice(&value.to_le_bytes());
    }
    file.write_all(&pcm)
        .map_err(|error| format!("Could not write the recording: {error}"))?;
    Ok(())
}

fn build_record_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    buffer: Arc<Mutex<Vec<f32>>>,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    use cpal::traits::{DeviceTrait, StreamTrait};
    let stream = device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                if let Ok(mut target) = buffer.lock() {
                    target.extend(
                        data.iter()
                            .map(|sample| <f32 as cpal::FromSample<T>>::from_sample_(*sample)),
                    );
                }
            },
            move |error| eprintln!("[record] {error}"),
            None,
        )
        .map_err(|error| format!("Could not open the microphone stream: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("Could not start recording: {error}"))?;
    Ok(stream)
}

fn start_recording(dir: &std::path::Path) -> Result<Recording, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let path = dir.join(format!("voice-{nanos}.wav"));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_thread = stop.clone();
    let path_thread = path.clone();
    let buffer: Arc<Mutex<Vec<f32>>> = Arc::default();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let handle = std::thread::spawn(move || {
        use cpal::traits::{DeviceTrait, HostTrait};
        let run = |ready_tx: std::sync::mpsc::Sender<Result<(), String>>| {
            let host = cpal::default_host();
            let device = host
                .default_input_device()
                .ok_or_else(|| "No microphone was found.".to_owned())?;
            let config = device
                .default_input_config()
                .map_err(|error| format!("Could not open the microphone: {error}"))?;
            let rate = config.sample_rate().0;
            let channels = config.channels();
            let format = config.sample_format();
            let stream_config: cpal::StreamConfig = config.into();
            let stream = match format {
                cpal::SampleFormat::F32 => {
                    build_record_stream::<f32>(&device, &stream_config, buffer.clone())?
                }
                cpal::SampleFormat::I16 => {
                    build_record_stream::<i16>(&device, &stream_config, buffer.clone())?
                }
                cpal::SampleFormat::U16 => {
                    build_record_stream::<u16>(&device, &stream_config, buffer.clone())?
                }
                other => {
                    return Err(format!("Unsupported microphone format: {other:?}"));
                }
            };
            let _ = ready_tx.send(Ok(()));
            while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            drop(stream);
            let data = buffer.lock().map(|data| data.clone()).unwrap_or_default();
            write_wav(&path_thread, &data, rate, channels)?;
            Ok(path_thread)
        };
        match run(ready_tx) {
            Ok(path) => Ok(path),
            Err(error) => Err(error),
        }
    });
    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let _ = handle.join();
            return Err(error);
        }
        Err(_) => {
            let _ = handle.join();
            return Err("The microphone thread stopped unexpectedly.".to_owned());
        }
    }
    Ok(Recording {
        stop,
        handle: Some(handle),
        started: std::time::Instant::now(),
        path,
    })
}

fn transcode_to_ogg(input: &std::path::Path, output: &std::path::Path) -> Result<(), String> {
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(input)
        .args(["-vn", "-c:a", "libopus", "-b:a", "32k"])
        .arg(output)
        .status()
        .map_err(|error| ffmpeg_missing(&error))?;
    if !status.success() {
        return Err("FFmpeg could not encode the voice message.".to_owned());
    }
    Ok(())
}

fn first_frame_png(path: &std::path::Path) -> Option<Vec<u8>> {
    let output = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-ss", "1", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .output()
        .ok()?;
    if output.status.success() && !output.stdout.is_empty() {
        Some(output.stdout)
    } else {
        None
    }
}

fn spawn_load_stories(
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

fn create_miniapp_webview(ui: &AppWindow, url: &str) -> Result<(), String> {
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

fn close_miniapp_webview() {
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

static CLOSE_TO_TRAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
const TRAY_CALLBACK: u32 = 0x0401;
#[cfg(windows)]
const TRAY_CMD_OPEN: usize = 1001;
#[cfg(windows)]
const TRAY_CMD_QUIT: usize = 1002;

#[cfg(windows)]
struct TrayHandle {
    hwnd: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
static TRAY_STATE: Mutex<Option<TrayHandle>> = Mutex::new(None);
#[cfg(windows)]
static TRAY_UI: Mutex<Option<Weak<AppWindow>>> = Mutex::new(None);

#[cfg(windows)]
fn tray_show_window() {
    let ui_weak = TRAY_UI.lock().ok().and_then(|slot| slot.clone());
    if let Some(weak) = ui_weak {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.window().show();
                local_data::platform::focus_own_window();
            }
        });
    }
}

#[cfg(windows)]
fn tray_quit() {
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
}

#[cfg(windows)]
unsafe fn tray_context_menu(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, SetForegroundWindow,
        TrackPopupMenu, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    };
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let open_text: Vec<u16> = "Open RustGram".encode_utf16().chain([0]).collect();
    let quit_text: Vec<u16> = "Quit RustGram".encode_utf16().chain([0]).collect();
    AppendMenuW(menu, MF_STRING, TRAY_CMD_OPEN, open_text.as_ptr());
    AppendMenuW(menu, MF_STRING, TRAY_CMD_QUIT, quit_text.as_ptr());
    let mut point = POINT { x: 0, y: 0 };
    GetCursorPos(&mut point);
    SetForegroundWindow(hwnd);
    let command = TrackPopupMenu(
        menu,
        TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
        point.x,
        point.y,
        0,
        hwnd,
        std::ptr::null_mut(),
    );
    DestroyMenu(menu);
    if command as usize == TRAY_CMD_OPEN {
        tray_show_window();
    } else if command as usize == TRAY_CMD_QUIT {
        tray_quit();
    }
}

#[cfg(windows)]
unsafe extern "system" fn tray_wndproc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, PostQuitMessage, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK,
        WM_RBUTTONUP,
    };
    match msg {
        TRAY_CALLBACK => {
            let mouse = (lparam as usize & 0xffff) as u32;
            if mouse == WM_LBUTTONDBLCLK {
                tray_show_window();
            } else if mouse == WM_RBUTTONUP {
                unsafe { tray_context_menu(hwnd) };
            }
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(windows)]
fn tray_load_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        LoadIconW, LoadImageW, IDI_APPLICATION, IMAGE_ICON, LR_LOADFROMFILE,
    };
    let base = app_dirs().1.join("appearance-icons");
    if let Ok(entries) = std::fs::read_dir(&base) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_ico = path.extension().map(|ext| ext == "ico").unwrap_or(false);
            if is_ico && path.to_string_lossy().contains("classic") {
                #[cfg(windows)]
                let wide: Vec<u16> = {
                    use std::os::windows::ffi::OsStrExt;
                    path.as_os_str().encode_wide().chain([0]).collect()
                };
                let icon = unsafe {
                    LoadImageW(
                        std::ptr::null_mut(),
                        wide.as_ptr(),
                        IMAGE_ICON,
                        32,
                        32,
                        LR_LOADFROMFILE,
                    )
                };
                if !icon.is_null() {
                    return icon;
                }
            }
        }
    }
    unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
}

#[cfg(windows)]
fn tray_copy_tip(data: &mut windows_sys::Win32::UI::Shell::NOTIFYICONDATAW, text: &str) {
    let units: Vec<u16> = text.encode_utf16().take(127).collect();
    data.szTip[..units.len()].copy_from_slice(&units);
}

#[cfg(windows)]
fn tray_thread_main() -> Result<windows_sys::Win32::Foundation::HWND, String> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_SETVERSION,
        NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, RegisterClassW, HWND_MESSAGE, WNDCLASSW,
    };
    let class_name: Vec<u16> = "RustGramTray".encode_utf16().chain([0]).collect();
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let mut window_class: WNDCLASSW = unsafe { std::mem::zeroed() };
    window_class.lpfnWndProc = Some(tray_wndproc);
    window_class.hInstance = instance;
    window_class.lpszClassName = class_name.as_ptr();
    unsafe { RegisterClassW(&window_class) };
    let hwnd: HWND = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err("Could not create the tray window.".into());
    }
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = TRAY_CALLBACK;
    data.hIcon = tray_load_icon();
    tray_copy_tip(&mut data, "RustGram");
    if (unsafe { Shell_NotifyIconW(NIM_ADD, &data) }) == 0 {
        unsafe { DestroyWindow(hwnd) };
        return Err("Could not add the tray icon.".into());
    }
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    Ok(hwnd)
}

#[cfg(windows)]
fn tray_start(ui_weak: Weak<AppWindow>) -> Result<(), String> {
    {
        let mut slot = TRAY_UI
            .lock()
            .map_err(|_| "Tray state lock failed.".to_owned())?;
        *slot = Some(ui_weak);
    }
    {
        let state = TRAY_STATE
            .lock()
            .map_err(|_| "Tray state lock failed.".to_owned())?;
        if state.is_some() {
            return Ok(());
        }
    }
    let (sender, receiver) = std::sync::mpsc::channel::<Result<usize, String>>();
    let thread = std::thread::spawn(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, TranslateMessage, MSG,
        };
        let _ = sender.send(tray_thread_main().map(|hwnd| hwnd as usize));
        let mut message: MSG = unsafe { std::mem::zeroed() };
        loop {
            let result = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
            if result <= 0 {
                break;
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    });
    match receiver.recv() {
        Ok(Ok(hwnd)) => {
            let mut state = TRAY_STATE
                .lock()
                .map_err(|_| "Tray state lock failed.".to_owned())?;
            *state = Some(TrayHandle {
                hwnd,
                thread: Some(thread),
            });
            Ok(())
        }
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => {
            let _ = thread.join();
            Err("The tray thread stopped.".into())
        }
    }
}

#[cfg(windows)]
fn tray_stop() {
    let handle = TRAY_STATE.lock().ok().and_then(|mut slot| slot.take());
    if let Some(mut handle) = handle {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        unsafe {
            PostMessageW(handle.hwnd as *mut std::ffi::c_void, WM_CLOSE, 0, 0);
        }
        if let Some(thread) = handle.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
fn tray_set_tooltip(text: &str) {
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_TIP, NIM_MODIFY, NOTIFYICONDATAW};
    let hwnd = {
        let Ok(state) = TRAY_STATE.lock() else {
            return;
        };
        match state.as_ref() {
            Some(handle) => handle.hwnd,
            None => return,
        }
    };
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd as *mut std::ffi::c_void;
    data.uID = 1;
    data.uFlags = NIF_TIP;
    tray_copy_tip(&mut data, text);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

#[cfg(not(windows))]
fn tray_start(_ui_weak: Weak<AppWindow>) -> Result<(), String> {
    Err("The system tray requires Windows.".into())
}

#[cfg(not(windows))]
fn tray_stop() {}

#[cfg(not(windows))]
fn tray_set_tooltip(_text: &str) {}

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

#[allow(clippy::too_many_arguments)]
fn spawn_inline_query(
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

fn spawn_show_story(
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

fn ffmpeg_missing(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        "FFmpeg was not found. Install FFmpeg and add it to PATH.".to_owned()
    } else {
        format!("Could not start FFmpeg: {error}")
    }
}

struct ProbeInfo {
    width: u32,
    height: u32,
    fps: f64,
    duration: f64,
    has_audio: bool,
}

fn probe_media(path: &std::path::Path) -> Result<ProbeInfo, String> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,width,height,r_frame_rate",
            "-show_entries",
            "format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|error| ffmpeg_missing(&error))?;
    if !output.status.success() {
        return Err("ffprobe could not read this media file.".to_owned());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "ffprobe returned invalid data.")?;
    let mut info = ProbeInfo {
        width: 0,
        height: 0,
        fps: 0.0,
        duration: value["format"]["duration"]
            .as_str()
            .and_then(|text| text.parse::<f64>().ok())
            .unwrap_or(0.0),
        has_audio: false,
    };
    if let Some(streams) = value["streams"].as_array() {
        for stream in streams {
            match stream["codec_type"].as_str() {
                Some("audio") => info.has_audio = true,
                Some("video") if info.width == 0 => {
                    info.width = stream["width"].as_u64().unwrap_or(0) as u32;
                    info.height = stream["height"].as_u64().unwrap_or(0) as u32;
                    if let Some(rate) = stream["r_frame_rate"].as_str() {
                        let mut parts = rate.split('/');
                        let num: f64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
                        let den: f64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1.0);
                        if den > 0.0 {
                            info.fps = num / den;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(info)
}

fn probe_duration(path: &std::path::Path) -> f64 {
    probe_media(path).map(|info| info.duration).unwrap_or(0.0)
}

fn transcode_to_wav(input: &std::path::Path, output: &std::path::Path) -> Result<(), String> {
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(input)
        .args(["-vn", "-c:a", "pcm_s16le", "-ar", "44100", "-ac", "2"])
        .arg(output)
        .status()
        .map_err(|error| ffmpeg_missing(&error))?;
    if !status.success() {
        return Err("FFmpeg could not decode the audio track.".to_owned());
    }
    Ok(())
}

fn stop_story_video(session: &mut VideoSession) {
    if let Some(child) = session.child.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
    session.child = None;
    session.rx = None;
    let _ = std::fs::remove_file(&session.source_path);
}

fn spawn_video_decoder(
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

fn fit_dims(width: u32, height: u32, original: bool) -> (u32, u32) {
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

fn rgb_to_image(rgb: &[u8], width: u32, height: u32) -> slint::Image {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for pixel in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(pixel);
        rgba.push(255);
    }
    let buffer =
        slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, width, height);
    slint::Image::from_rgba8(buffer)
}

async fn ensure_playback_file(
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

fn seek_video_locked(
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

struct VideoJob {
    state: Arc<TelegramState>,
    playback: SharedPlayback,
    engine: SharedEngine,
    dir: std::path::PathBuf,
    account: String,
    chat: String,
    message_id: i32,
    original: bool,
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

fn playback_handles(active: &SharedActiveChat) -> Option<(SharedPlayback, SharedEngine)> {
    active.lock().ok().map(|active_ref| {
        (
            active_ref.playback.clone(),
            active_ref.playback_engine.clone(),
        )
    })
}

fn toggle_audio_session(playback: &SharedPlayback, engine: &SharedEngine) -> Option<bool> {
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

struct PlayAudioJob {
    state: Arc<TelegramState>,
    playback: SharedPlayback,
    engine: SharedEngine,
    dir: std::path::PathBuf,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    token: ViewToken,
    message_id: i32,
}

static NOTIFICATION_SOUND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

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

fn copy_to_clipboard(text: String) {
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

fn open_url_external(url: String) {
    std::thread::spawn(move || {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .status();
    });
}

fn spawn_play_audio(handle: &tokio::runtime::Handle, job: PlayAudioJob) {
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

async fn media_info_for(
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

fn appearance_update<F>(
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

fn spawn_load_contacts_and_blocked(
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

fn session_rows(info: &rustgram::telegram::security::ActiveSessionsInfo) -> Vec<SessionRow> {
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

fn qr_image(data: &str) -> Option<slint::Image> {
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
struct EditorShared {
    path: Option<std::path::PathBuf>,
    is_video: bool,
    image: Option<image::DynamicImage>,
    strokes: Vec<Vec<(f32, f32)>>,
    current: Vec<(f32, f32)>,
}

type SharedEditor = Arc<Mutex<EditorShared>>;

fn apply_editor_ops(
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

fn render_editor_preview(ui: &AppWindow, shared: &SharedEditor) {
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

fn open_editor_with_image(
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

enum ClipboardPaste {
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
fn read_clipboard_paste() -> Option<ClipboardPaste> {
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

fn spawn_poll_vote(handle: &tokio::runtime::Handle, job: PollVoteJob) {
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

fn fmt_bytes(bytes: i64) -> String {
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

fn download_rows(items: &[rustgram::telegram::downloads::DownloadItem]) -> Vec<DownloadRow> {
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

type SharedCatalog = Arc<Mutex<Vec<rustgram::telegram::media_library::MediaCatalogItem>>>;

struct CatalogJob {
    state: Arc<TelegramState>,
    active: SharedActiveChat,
    ui_weak: Weak<AppWindow>,
    catalog_items: SharedCatalog,
    tab: String,
    query: String,
    pack: String,
}

fn spawn_load_catalog(handle: &tokio::runtime::Handle, job: CatalogJob) {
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

fn spawn_settings_load(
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

fn spawn_group_reload(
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
                Err(error) => ui.set_error(error.into()),
            }
        });
    });
}

async fn load_chats(state: &Arc<TelegramState>) -> Result<(String, Vec<ChatRow>), String> {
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

async fn load_messages(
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

fn show_chats(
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

fn apply_login_result(ui: &AppWindow, result: Result<LoginResponse, ApiError>) -> bool {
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

fn main() -> Result<(), slint::PlatformError> {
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
            active.token().unwrap()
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
            let snapshot = snap_state.call_state(&snap_token.account).await;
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

    // --- Polls: vote on existing polls and compose new ones. ---
    {
        let vote_state = state.clone();
        let vote_host = host.clone();
        let vote_active = active.clone();
        let vote_ui = ui.as_weak();
        let vote_handle = runtime.handle().clone();
        ui.on_vote_poll(move |message_id, option| {
            let Some(token) = current_token(&vote_active) else {
                return;
            };
            let (multiple, closed, oldest) = {
                let Ok(active_ref) = vote_active.lock() else {
                    return;
                };
                let Some(message) = active_ref.history.messages.get(&message_id) else {
                    return;
                };
                let Some(poll) = &message.poll else {
                    return;
                };
                (
                    poll.multiple,
                    poll.closed,
                    active_ref.history.messages.keys().next().copied(),
                )
            };
            if closed {
                return;
            }
            if multiple {
                let rows = {
                    let Ok(mut active_ref) = vote_active.lock() else {
                        return;
                    };
                    let entry = active_ref.poll_choices.entry(message_id).or_default();
                    if entry.contains(&option) {
                        entry.retain(|value| *value != option);
                    } else {
                        entry.push(option);
                    }
                    message_rows(
                        active_ref.history.messages.values().cloned().collect(),
                        active_ref.read_outbox_max,
                        &active_ref.previews,
                        &active_ref.poll_choices,
                        &active_ref.media_info,
                        &active_ref.msg_bulk,
                        &active_ref.translations,
                    )
                };
                if let Some(ui) = vote_ui.upgrade() {
                    ui.invoke_prepare_message_update(0);
                    ui.set_messages(ModelRc::new(VecModel::from(rows)));
                }
                return;
            }
            if let Ok(mut active_ref) = vote_active.lock() {
                active_ref.poll_choices.insert(message_id, vec![option]);
            }
            spawn_poll_vote(
                &vote_handle,
                PollVoteJob {
                    state: vote_state.clone(),
                    host: vote_host.clone(),
                    active: vote_active.clone(),
                    ui_weak: vote_ui.clone(),
                    token,
                    message_id,
                    positions: vec![option as u32],
                    oldest,
                },
            );
        });
    }
    {
        let submit_state = state.clone();
        let submit_host = host.clone();
        let submit_active = active.clone();
        let submit_ui = ui.as_weak();
        let submit_handle = runtime.handle().clone();
        ui.on_submit_poll_vote(move |message_id| {
            let Some(token) = current_token(&submit_active) else {
                return;
            };
            let (positions, oldest) = {
                let Ok(active_ref) = submit_active.lock() else {
                    return;
                };
                let positions: Vec<i32> = active_ref
                    .poll_choices
                    .get(&message_id)
                    .cloned()
                    .unwrap_or_default();
                (
                    positions,
                    active_ref.history.messages.keys().next().copied(),
                )
            };
            if positions.is_empty() {
                if let Some(ui) = submit_ui.upgrade() {
                    ui.set_notice("Choose at least one option first.".into());
                }
                return;
            }
            spawn_poll_vote(
                &submit_handle,
                PollVoteJob {
                    state: submit_state.clone(),
                    host: submit_host.clone(),
                    active: submit_active.clone(),
                    ui_weak: submit_ui.clone(),
                    token,
                    message_id,
                    positions: positions.into_iter().map(|value| value as u32).collect(),
                    oldest,
                },
            );
        });
    }
    {
        let poll_state = state.clone();
        let poll_host = host.clone();
        let poll_active = active.clone();
        let poll_ui = ui.as_weak();
        let poll_handle = runtime.handle().clone();
        ui.on_submit_poll(move || {
            let Some(ui) = poll_ui.upgrade() else {
                return;
            };
            let Some(token) = current_token(&poll_active) else {
                return;
            };
            let question = ui.get_poll_question().trim().to_string();
            let options: Vec<String> = [
                ui.get_poll_opt_a(),
                ui.get_poll_opt_b(),
                ui.get_poll_opt_c(),
                ui.get_poll_opt_d(),
            ]
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
            if question.is_empty() || options.len() < 2 {
                ui.set_error("A poll needs a question and at least two options.".into());
                return;
            }
            let anonymous = ui.get_poll_anonymous();
            let multiple = ui.get_poll_multiple();
            let quiz = ui.get_poll_quiz();
            let correct = if quiz {
                Some(vec![
                    ui.get_poll_correct().clamp(0, options.len() as i32 - 1) as u32,
                ])
            } else {
                None
            };
            let explanation_raw = ui.get_poll_explanation().trim().to_string();
            let explanation = if explanation_raw.is_empty() {
                None
            } else {
                Some(explanation_raw)
            };
            let oldest = {
                poll_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = poll_state.clone();
            let host2 = poll_host.clone();
            let active2 = poll_active.clone();
            let ui2 = poll_ui.clone();
            poll_handle.spawn(async move {
                let result = state2
                    .send_poll(
                        &token.account,
                        &token.chat,
                        &question,
                        options,
                        anonymous,
                        multiple,
                        correct,
                        explanation,
                        &host2,
                    )
                    .await;
                let page = if result.is_ok() {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(_) => {
                            ui.set_poll_open(false);
                            ui.set_poll_question("".into());
                            ui.set_poll_opt_a("".into());
                            ui.set_poll_opt_b("".into());
                            ui.set_poll_opt_c("".into());
                            ui.set_poll_opt_d("".into());
                            ui.set_poll_explanation("".into());
                            ui.set_poll_correct(0);
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }

    // --- Media viewer: full-size image with prev/next through the history. ---
    {
        let media_state = state.clone();
        let media_active = active.clone();
        let media_ui = ui.as_weak();
        let media_handle = runtime.handle().clone();
        let media_dir = playback_dir.clone();
        ui.on_open_media(move |message_id| {
            let Some(token) = current_token(&media_active) else {
                return;
            };
            {
                let Ok(mut active_ref) = media_active.lock() else {
                    return;
                };
                let mut ids: Vec<i32> = active_ref
                    .history
                    .messages
                    .values()
                    .filter(|message| has_previewable_media(message))
                    .map(|message| message.id)
                    .collect();
                if !ids.contains(&message_id) {
                    ids = vec![message_id];
                }
                active_ref.viewer_pos = ids.iter().position(|id| *id == message_id).unwrap_or(0);
                active_ref.viewer_ids = ids;
            }
            show_viewer_at(
                &media_handle,
                media_state.clone(),
                media_active.clone(),
                media_ui.clone(),
                token,
                media_dir.clone(),
            );
        });
    }
    {
        let prev_active = active.clone();
        let prev_state = state.clone();
        let prev_ui = ui.as_weak();
        let prev_handle = runtime.handle().clone();
        let prev_dir = playback_dir.clone();
        ui.on_media_prev(move || {
            let Some(token) = current_token(&prev_active) else {
                return;
            };
            {
                let Ok(mut active_ref) = prev_active.lock() else {
                    return;
                };
                active_ref.viewer_pos = active_ref.viewer_pos.saturating_sub(1);
            }
            show_viewer_at(
                &prev_handle,
                prev_state.clone(),
                prev_active.clone(),
                prev_ui.clone(),
                token,
                prev_dir.clone(),
            );
        });
    }
    {
        let next_active = active.clone();
        let next_state = state.clone();
        let next_ui = ui.as_weak();
        let next_handle = runtime.handle().clone();
        let next_dir = playback_dir.clone();
        ui.on_media_next(move || {
            let Some(token) = current_token(&next_active) else {
                return;
            };
            {
                let Ok(mut active_ref) = next_active.lock() else {
                    return;
                };
                if active_ref.viewer_pos + 1 < active_ref.viewer_ids.len() {
                    active_ref.viewer_pos += 1;
                }
            }
            show_viewer_at(
                &next_handle,
                next_state.clone(),
                next_active.clone(),
                next_ui.clone(),
                token,
                next_dir.clone(),
            );
        });
    }
    {
        let close_ui = ui.as_weak();
        let close_active = active.clone();
        ui.on_close_viewer(move || {
            if let Ok(active_ref) = close_active.lock() {
                stop_video_playback(&active_ref.playback, &active_ref.playback_engine);
            }
            if let Some(ui) = close_ui.upgrade() {
                ui.set_viewer_open(false);
                ui.set_viewer_is_video(false);
                ui.set_viewer_playing(false);
            }
        });
    }

    // --- Calls: start/answer/end/mute through the ntgcalls backend. ---
    {
        let call_state = state.clone();
        let call_host = host.clone();
        let call_active = active.clone();
        let call_ui = ui.as_weak();
        let call_handle = runtime.handle().clone();
        ui.on_start_call(move |video| {
            let Some(token) = current_token(&call_active) else {
                return;
            };
            let Some(user_id) = token.chat.parse::<i64>().ok().filter(|id| *id > 0) else {
                if let Some(ui) = call_ui.upgrade() {
                    ui.set_error("Voice and video calls are available in private chats.".into());
                }
                return;
            };
            let title = call_ui
                .upgrade()
                .map(|ui| ui.get_chat_title().to_string())
                .unwrap_or_default();
            let state2 = call_state.clone();
            let host2 = call_host.clone();
            let ui2 = call_ui.clone();
            call_handle.spawn(async move {
                let result = state2
                    .start_call(&token.account, user_id, video, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &title),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let answer_state = state.clone();
        let answer_active = active.clone();
        let answer_ui = ui.as_weak();
        let answer_handle = runtime.handle().clone();
        ui.on_answer_call(move |video| {
            let Some(account) = current_account(&answer_active) else {
                return;
            };
            let state2 = answer_state.clone();
            let ui2 = answer_ui.clone();
            answer_handle.spawn(async move {
                let result = state2.answer_call(&account, video).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let fallback = ui.get_call_title().to_string();
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &fallback),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let end_state = state.clone();
        let end_active = active.clone();
        let end_ui = ui.as_weak();
        let end_handle = runtime.handle().clone();
        ui.on_end_call(move || {
            let Some(account) = current_account(&end_active) else {
                return;
            };
            let state2 = end_state.clone();
            let ui2 = end_ui.clone();
            end_handle.spawn(async move {
                let result = state2.end_call(&account).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let fallback = ui.get_call_title().to_string();
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &fallback),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let mute_state = state.clone();
        let mute_active = active.clone();
        let mute_ui = ui.as_weak();
        let mute_handle = runtime.handle().clone();
        ui.on_toggle_mute(move || {
            let Some(account) = current_account(&mute_active) else {
                return;
            };
            let muted = mute_ui
                .upgrade()
                .map(|ui| ui.get_call_muted())
                .unwrap_or(false);
            let state2 = mute_state.clone();
            let ui2 = mute_ui.clone();
            mute_handle.spawn(async move {
                let result = state2.set_call_muted(&account, !muted).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let fallback = ui.get_call_title().to_string();
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &fallback),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- Chat-scoped search and contact search. ---
    {
        let chat_search_state = state.clone();
        let chat_search_host = host.clone();
        let chat_search_active = active.clone();
        let chat_search_ui = ui.as_weak();
        let chat_search_handle = runtime.handle().clone();
        ui.on_chat_search(move |query| {
            let query = query.trim().to_string();
            if query.is_empty() {
                return;
            }
            let Some(token) = current_token(&chat_search_active) else {
                return;
            };
            let state2 = chat_search_state.clone();
            let host2 = chat_search_host.clone();
            let active2 = chat_search_active.clone();
            let ui2 = chat_search_ui.clone();
            chat_search_handle.spawn(async move {
                let result = state2
                    .search_messages(&token.account, Some(&token.chat), &query, 50, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if current_token(&active2).as_ref() != Some(&token) {
                        return;
                    }
                    match result {
                        Ok(hits) => {
                            ui.set_chat_search_open(true);
                            ui.set_chat_search_results(ModelRc::new(VecModel::from(search_rows(
                                hits,
                            ))));
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let ctx_state = state.clone();
        let ctx_host = host.clone();
        let ctx_active = active.clone();
        let ctx_ui = ui.as_weak();
        let ctx_handle = runtime.handle().clone();
        ui.on_open_chat_search_result(move |index| {
            let Some(ui) = ctx_ui.upgrade() else {
                return;
            };
            let Some(result) = ui.get_chat_search_results().row_data(index as usize) else {
                return;
            };
            let Some(token) = current_token(&ctx_active) else {
                return;
            };
            let chat_id = result.chat_id.to_string();
            let message_id = result.message_id;
            let state2 = ctx_state.clone();
            let host2 = ctx_host.clone();
            let active2 = ctx_active.clone();
            let ui2 = ctx_ui.clone();
            ctx_handle.spawn(async move {
                let fetched = state2
                    .get_message_context(&token.account, &chat_id, message_id, 50, &host2)
                    .await;
                let prepared = match fetched {
                    Ok(messages) => {
                        let mut previews = Vec::new();
                        let mut infos = Vec::new();
                        for message in &messages {
                            if has_previewable_media(message) {
                                if let Some(info) =
                                    media_info_for(&state2, &token.account, &token.chat, message.id)
                                        .await
                                {
                                    infos.push((message.id, info));
                                }
                                if let Some(thumb) = cached_media_preview(
                                    &state2,
                                    &token.account,
                                    &token.chat,
                                    message.id,
                                )
                                .await
                                {
                                    previews.push((message.id, thumb));
                                }
                            }
                        }
                        Ok((messages, previews, infos))
                    }
                    Err(error) => Err(error),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match prepared {
                        Ok((messages, previews, infos)) => {
                            for (id, thumb) in previews {
                                active_ref.previews.insert(id, thumb);
                            }
                            for (id, info) in infos {
                                active_ref.media_info.insert(id, info);
                            }
                            let first = messages.first().map(|message| message.id);
                            let page = rustgram::telegram::cache::MessagePage {
                                account_id: token.account.clone(),
                                chat_id: token.chat.clone(),
                                next_before_id: first,
                                has_more: true,
                                revision: active_ref.history.revision,
                                source: rustgram::telegram::cache::PageSource::Server,
                                messages,
                                deleted_ids: Vec::new(),
                            };
                            ui.set_chat_search_open(false);
                            apply_history(&ui, &mut active_ref, page, 1);
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let contact_state = state.clone();
        let contact_active = active.clone();
        let contact_ui = ui.as_weak();
        let contact_handle = runtime.handle().clone();
        ui.on_search_contacts(move |query| {
            let query = query.trim().to_string();
            if query.is_empty() {
                return;
            }
            let Some(account) = current_account(&contact_active) else {
                return;
            };
            let state2 = contact_state.clone();
            let ui2 = contact_ui.clone();
            contact_handle.spawn(async move {
                let result = rustgram::telegram::contacts::search_contacts(
                    native_host::State::new(&state2),
                    account,
                    query,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profiles) => {
                            let rows = profiles
                                .into_iter()
                                .enumerate()
                                .map(|(index, profile)| {
                                    let subtitle = profile
                                        .user
                                        .username
                                        .as_deref()
                                        .map(|username| format!("@{username}"))
                                        .or_else(|| profile.user.phone.clone())
                                        .unwrap_or_default();
                                    ContactRow {
                                        id: profile.user.id.into(),
                                        name: profile.user.display_name.clone().into(),
                                        subtitle: subtitle.into(),
                                        initials: initials(&profile.user.display_name).into(),
                                        tint: avatar_tint(index),
                                    }
                                })
                                .collect::<Vec<_>>();
                            ui.set_search_open(true);
                            ui.set_contact_results(ModelRc::new(VecModel::from(rows)));
                        }
                        Err(error) => {
                            ui.set_search_open(false);
                            ui.set_error(error.into());
                        }
                    }
                });
            });
        });
    }
    {
        let open_contact_ui = ui.as_weak();
        ui.on_open_contact(move |user_id| {
            let Some(ui) = open_contact_ui.upgrade() else { return; };
            let chats = ui.get_chats();
            let position = (0..chats.row_count()).find(|position| {
                chats
                    .row_data(*position)
                    .is_some_and(|chat| chat.id.as_str() == user_id.as_str())
            });
            match position {
                Some(position) => {
                    ui.set_search_open(false);
                    ui.set_search_query("".into());
                    ui.invoke_select_chat(position as i32);
                }
                None => ui.set_error(
                    "No conversation with this contact yet. It will appear here when they message you."
                        .into(),
                ),
            }
        });
    }

    // --- Settings: privacy, ghost mode, proxy, profile, accounts, lock. ---
    {
        let load_state = state.clone();
        let load_lock = app_lock.clone();
        let load_platform = platform_state.clone();
        let load_active = active.clone();
        let load_ui = ui.as_weak();
        let load_handle = runtime.handle().clone();
        ui.on_load_settings_data(move || {
            spawn_settings_load(
                &load_handle,
                load_state.clone(),
                load_lock.clone(),
                load_platform.clone(),
                load_active.clone(),
                load_ui.clone(),
            );
        });
    }
    {
        let load_state = state.clone();
        let load_lock = app_lock.clone();
        let load_platform = platform_state.clone();
        let load_active = active.clone();
        let load_ui = ui.as_weak();
        let load_handle = runtime.handle().clone();
        ui.on_load_profile(move || {
            spawn_settings_load(
                &load_handle,
                load_state.clone(),
                load_lock.clone(),
                load_platform.clone(),
                load_active.clone(),
                load_ui.clone(),
            );
        });
    }
    {
        let privacy_state = state.clone();
        let privacy_active = active.clone();
        let privacy_ui = ui.as_weak();
        let privacy_handle = runtime.handle().clone();
        ui.on_set_privacy(move |key, mode| {
            let Some(account) = current_account(&privacy_active) else {
                return;
            };
            let kind = match mode.as_str() {
                "everyone" => "allowAll",
                "contacts" => "allowContacts",
                "nobody" => "disallowAll",
                _ => return,
            };
            let key = key.to_string();
            let state2 = privacy_state.clone();
            let ui2 = privacy_ui.clone();
            privacy_handle.spawn(async move {
                let rules = vec![rustgram::telegram::privacy::PrivacyRuleDto {
                    kind: kind.to_owned(),
                    users: None,
                    chats: None,
                }];
                let result = rustgram::telegram::privacy::set_account_privacy_setting(
                    native_host::State::new(&state2),
                    account.clone(),
                    key,
                    rules,
                )
                .await;
                let rows = if result.is_ok() {
                    fetch_privacy_rows(&state2, &account).await
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            if let Some(rows) = rows {
                                ui.set_privacy_rows(ModelRc::new(VecModel::from(rows)));
                            }
                            ui.set_notice("Privacy updated.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ghost_state = state.clone();
        let ghost_active = active.clone();
        let ghost_ui = ui.as_weak();
        let ghost_handle = runtime.handle().clone();
        ui.on_set_ghost(move |reads, typing, online, dont_read, dont_read_stories| {
            let Some(account) = current_account(&ghost_active) else {
                return;
            };
            let state2 = ghost_state.clone();
            let ui2 = ghost_ui.clone();
            ghost_handle.spawn(async move {
                let settings = rustgram::telegram::privacy::GhostSettings {
                    hide_read_receipts: reads,
                    hide_typing: typing,
                    hide_online: online,
                    dont_read_messages: dont_read,
                    dont_read_stories,
                };
                let result = rustgram::telegram::privacy::set_ghost_settings(
                    native_host::State::new(&state2),
                    account,
                    settings,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => ui.set_notice("Ghost mode updated.".into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let proxy_state = state.clone();
        let proxy_ui = ui.as_weak();
        let proxy_handle = runtime.handle().clone();
        ui.on_save_proxy(move || {
            let Some(ui) = proxy_ui.upgrade() else {
                return;
            };
            let link = if ui.get_proxy_enabled() {
                ui.get_proxy_link().trim().to_string()
            } else {
                String::new()
            };
            let state2 = proxy_state.clone();
            let ui2 = proxy_ui.clone();
            proxy_handle.spawn(async move {
                let result = rustgram::telegram::privacy::set_proxy_settings(
                    native_host::State::new(&state2),
                    Some(link),
                )
                .await;
                let status =
                    rustgram::telegram::privacy::get_proxy_status(native_host::State::new(&state2))
                        .await
                        .ok()
                        .flatten();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            ui.set_proxy_status(
                                status
                                    .map(|status| {
                                        format!(
                                            "Active proxy: {}://{}:{}",
                                            status.scheme, status.host, status.port
                                        )
                                    })
                                    .unwrap_or_else(|| {
                                        "Proxy saved — restart RustGram to apply it.".to_owned()
                                    })
                                    .into(),
                            );
                            ui.set_notice("Proxy settings saved.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let profile_state = state.clone();
        let profile_active = active.clone();
        let profile_ui = ui.as_weak();
        let profile_handle = runtime.handle().clone();
        ui.on_save_profile(move || {
            let Some(ui) = profile_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&profile_active) else {
                return;
            };
            let first = ui.get_edit_first_name().trim().to_string();
            let last = ui.get_edit_last_name().trim().to_string();
            let bio = ui.get_edit_bio().to_string();
            if first.is_empty() {
                ui.set_error("Enter a first name.".into());
                return;
            }
            let state2 = profile_state.clone();
            let ui2 = profile_ui.clone();
            profile_handle.spawn(async move {
                let result = rustgram::telegram::contacts::update_my_profile(
                    native_host::State::new(&state2),
                    account,
                    Some(first),
                    Some(last),
                    Some(bio),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profile) => {
                            ui.set_profile_name(profile.user.display_name.clone().into());
                            ui.set_profile_username(
                                profile.user.username.clone().unwrap_or_default().into(),
                            );
                            ui.set_profile_bio(profile.bio.clone().unwrap_or_default().into());
                            ui.set_notice("Profile saved.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let username_state = state.clone();
        let username_active = active.clone();
        let username_ui = ui.as_weak();
        let username_handle = runtime.handle().clone();
        ui.on_save_username(move || {
            let Some(ui) = username_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&username_active) else {
                return;
            };
            let name = ui.get_edit_username().trim().to_string();
            let value = if name.is_empty() { None } else { Some(name) };
            let state2 = username_state.clone();
            let ui2 = username_ui.clone();
            username_handle.spawn(async move {
                let result = rustgram::telegram::contacts::set_my_username(
                    native_host::State::new(&state2),
                    account,
                    value,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profile) => {
                            let username = profile.user.username.clone().unwrap_or_default();
                            ui.set_profile_username(username.clone().into());
                            ui.set_edit_username(username.into());
                            ui.set_username_status("Username saved.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let check_state = state.clone();
        let check_active = active.clone();
        let check_ui = ui.as_weak();
        let check_handle = runtime.handle().clone();
        ui.on_check_username(move |name| {
            let Some(account) = current_account(&check_active) else {
                return;
            };
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            let state2 = check_state.clone();
            let ui2 = check_ui.clone();
            check_handle.spawn(async move {
                let result = rustgram::telegram::contacts::check_username(
                    native_host::State::new(&state2),
                    account,
                    name,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    ui.set_username_status(match result {
                        Ok(true) => "Username is available.".into(),
                        Ok(false) => "That username is already taken.".into(),
                        Err(error) => error.into(),
                    });
                });
            });
        });
    }
    {
        let switch_state = state.clone();
        let switch_host = host.clone();
        let switch_active = active.clone();
        let switch_chats = chat_list.clone();
        let switch_ui = ui.as_weak();
        let switch_handle = runtime.handle().clone();
        ui.on_switch_account(move |account_id| {
            let account_id = account_id.to_string();
            let state2 = switch_state.clone();
            let host2 = switch_host.clone();
            let active2 = switch_active.clone();
            let chats2 = switch_chats.clone();
            let ui2 = switch_ui.clone();
            switch_handle.spawn(async move {
                let switched = state2.switch_account(&account_id).await;
                let loaded = match switched {
                    Ok(_) => load_chats(&state2).await,
                    Err(error) => Err(error),
                };
                if let Ok((account, _)) = &loaded {
                    let _ = state2.ensure_call_listener(account, &host2).await;
                    spawn_load_folders(
                        &tokio::runtime::Handle::current(),
                        state2.clone(),
                        chats2.clone(),
                        active2.clone(),
                        ui2.clone(),
                        account.clone(),
                    );
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match loaded {
                        Ok((account, rows)) => {
                            show_chats(&ui, rows, account, &active2, &chats2);
                            ui.set_notice("Account switched.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let logout_state = state.clone();
        let logout_host = host.clone();
        let logout_active = active.clone();
        let logout_chats = chat_list.clone();
        let logout_ui = ui.as_weak();
        let logout_handle = runtime.handle().clone();
        ui.on_logout_account(move || {
            let Some(account) = current_account(&logout_active) else {
                return;
            };
            let state2 = logout_state.clone();
            let host2 = logout_host.clone();
            let active2 = logout_active.clone();
            let chats2 = logout_chats.clone();
            let ui2 = logout_ui.clone();
            logout_handle.spawn(async move {
                let result = state2.logout(&account, &host2).await;
                let remaining = if result.is_ok() {
                    state2.list_accounts().await.unwrap_or_default()
                } else {
                    Vec::new()
                };
                let loaded = if result.is_ok() && !remaining.is_empty() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                if let Some((next_account, _)) = &loaded {
                    let _ = state2.ensure_call_listener(next_account, &host2).await;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            if let Some((next_account, rows)) = loaded {
                                show_chats(&ui, rows, next_account, &active2, &chats2);
                            } else {
                                if let Ok(mut active_ref) = active2.lock() {
                                    clear_conversation(&ui, &mut active_ref);
                                    active_ref.account = None;
                                }
                                ui.set_chats(ModelRc::new(VecModel::from(Vec::<ChatRow>::new())));
                                ui.set_signed_in(false);
                                ui.set_api_ready(false);
                                ui.set_need_code(false);
                                ui.set_need_password(false);
                                ui.set_status("Enter your phone number to sign in.".into());
                            }
                            ui.set_notice("Signed out of that account.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let retention_state = state.clone();
        let retention_host = host.clone();
        let retention_active = active.clone();
        let retention_ui = ui.as_weak();
        let retention_handle = runtime.handle().clone();
        ui.on_set_retention(move |policy| {
            let Some(account) = current_account(&retention_active) else {
                return;
            };
            let policy = retention_parse(policy.as_str());
            let state2 = retention_state.clone();
            let host2 = retention_host.clone();
            let ui2 = retention_ui.clone();
            retention_handle.spawn(async move {
                let result = state2
                    .set_local_data_retention(&account, policy, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(settings) => {
                            ui.set_retention_policy(retention_name(settings.retention).into());
                            ui.set_notice(
                                "Retention updated; older cached history was pruned.".into(),
                            );
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let clear_state = state.clone();
        let clear_host = host.clone();
        let clear_active = active.clone();
        let clear_chats_state = chat_list.clone();
        let clear_ui = ui.as_weak();
        let clear_handle = runtime.handle().clone();
        ui.on_clear_history(move || {
            let Some(account) = current_account(&clear_active) else {
                return;
            };
            let state2 = clear_state.clone();
            let host2 = clear_host.clone();
            let active2 = clear_active.clone();
            let chats2 = clear_chats_state.clone();
            let ui2 = clear_ui.clone();
            clear_handle.spawn(async move {
                let result = state2.clear_cached_history(&account, &host2).await;
                let loaded = if result.is_ok() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    ui.set_confirm_clear_history(false);
                    match result {
                        Ok(result) => {
                            ui.set_notice(
                                format!("Removed {} cached messages.", result.messages_removed)
                                    .into(),
                            );
                            if let Some((next_account, rows)) = loaded {
                                show_chats(&ui, rows, next_account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.handle().clone();
        ui.on_set_lock(move || {
            let Some(ui) = lock_ui.upgrade() else {
                return;
            };
            let passcode = ui.get_lock_new_passcode().to_string();
            let auto = i64::from(ui.get_lock_auto_seconds());
            let minimize = ui.get_lock_on_minimize();
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                let result = lock2
                    .set(
                        rustgram::local_data::app_lock::SecretString::new(passcode),
                        auto,
                        minimize,
                    )
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_lock_enabled(status.enabled);
                            ui.set_lock_new_passcode("".into());
                            ui.set_notice("App lock enabled.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.handle().clone();
        ui.on_disable_lock(move || {
            let Some(ui) = lock_ui.upgrade() else {
                return;
            };
            let passcode = ui.get_lock_new_passcode().to_string();
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                let result = lock2
                    .disable(rustgram::local_data::app_lock::SecretString::new(passcode))
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_lock_enabled(status.enabled);
                            ui.set_lock_new_passcode("".into());
                            ui.set_notice("App lock disabled.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.handle().clone();
        ui.on_lock_now(move || {
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                if let Ok(status) = lock2.lock().await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui2.upgrade() {
                            ui.set_app_locked(status.locked);
                        }
                    });
                }
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.handle().clone();
        ui.on_unlock_app(move || {
            let Some(ui) = lock_ui.upgrade() else {
                return;
            };
            let passcode = ui.get_lock_passcode().to_string();
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                let result = lock2
                    .unlock(rustgram::local_data::app_lock::SecretString::new(passcode))
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(true) => {
                            ui.set_app_locked(false);
                            ui.set_lock_passcode("".into());
                        }
                        Ok(false) => ui.set_error("Incorrect passcode.".into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- Groups: details, members, invites, join requests, leaving. ---
    {
        let group_state = state.clone();
        let group_active = active.clone();
        let group_ui = ui.as_weak();
        let group_handle = runtime.handle().clone();
        ui.on_load_group(move || {
            let Some(token) = current_token(&group_active) else {
                return;
            };
            spawn_group_reload(
                &group_handle,
                group_state.clone(),
                group_active.clone(),
                group_ui.clone(),
                token,
            );
        });
    }
    {
        let title_state = state.clone();
        let title_active = active.clone();
        let title_ui = ui.as_weak();
        let title_handle = runtime.handle().clone();
        ui.on_group_save_title(move || {
            let Some(token) = current_token(&title_active) else {
                return;
            };
            let Some(ui) = title_ui.upgrade() else {
                return;
            };
            let new_title = ui.get_group_edit_title().trim().to_string();
            if new_title.is_empty() {
                ui.set_error("Enter a group title.".into());
                return;
            }
            let state2 = title_state.clone();
            let active2 = title_active.clone();
            let ui2 = title_ui.clone();
            let handle2 = title_handle.clone();
            title_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_title(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    new_title,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Title saved.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let desc_state = state.clone();
        let desc_active = active.clone();
        let desc_ui = ui.as_weak();
        let desc_handle = runtime.handle().clone();
        ui.on_group_save_description(move || {
            let Some(token) = current_token(&desc_active) else {
                return;
            };
            let Some(ui) = desc_ui.upgrade() else {
                return;
            };
            let description = ui.get_group_edit_description().to_string();
            let state2 = desc_state.clone();
            let active2 = desc_active.clone();
            let ui2 = desc_ui.clone();
            let handle2 = desc_handle.clone();
            desc_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_description(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    description,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Description saved.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let uname_state = state.clone();
        let uname_active = active.clone();
        let uname_ui = ui.as_weak();
        let uname_handle = runtime.handle().clone();
        ui.on_group_save_username(move || {
            let Some(token) = current_token(&uname_active) else {
                return;
            };
            let Some(ui) = uname_ui.upgrade() else {
                return;
            };
            let raw = ui.get_group_edit_username().trim().to_string();
            let value = if raw.is_empty() { None } else { Some(raw) };
            let state2 = uname_state.clone();
            let active2 = uname_active.clone();
            let ui2 = uname_ui.clone();
            let handle2 = uname_handle.clone();
            uname_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_username(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    value,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Username saved.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let slow_state = state.clone();
        let slow_active = active.clone();
        let slow_ui = ui.as_weak();
        let slow_handle = runtime.handle().clone();
        ui.on_group_set_slow_mode(move |seconds| {
            let Some(token) = current_token(&slow_active) else {
                return;
            };
            let state2 = slow_state.clone();
            let ui2 = slow_ui.clone();
            slow_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_slow_mode(
                    native_host::State::new(&state2),
                    token.account,
                    token.chat,
                    i64::from(seconds),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_group_slow_mode(seconds);
                            ui.set_notice("Slow mode updated.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let invite_state = state.clone();
        let invite_active = active.clone();
        let invite_ui = ui.as_weak();
        let invite_handle = runtime.handle().clone();
        ui.on_group_create_invite(move || {
            let Some(token) = current_token(&invite_active) else {
                return;
            };
            let state2 = invite_state.clone();
            let active2 = invite_active.clone();
            let ui2 = invite_ui.clone();
            let handle2 = invite_handle.clone();
            invite_handle.spawn(async move {
                let result = rustgram::telegram::social::create_invite_link(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    None,
                    None,
                    None,
                    false,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(link) => Ok(link.link.clone()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(link) => {
                                ui.set_group_invite_link(link.clone().into());
                                ui.set_notice("Invite link created.".into());
                            }
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let revoke_state = state.clone();
        let revoke_active = active.clone();
        let revoke_ui = ui.as_weak();
        let revoke_handle = runtime.handle().clone();
        ui.on_group_revoke_invite(move |link| {
            let Some(token) = current_token(&revoke_active) else {
                return;
            };
            let link = link.to_string();
            let state2 = revoke_state.clone();
            let active2 = revoke_active.clone();
            let ui2 = revoke_ui.clone();
            let handle2 = revoke_handle.clone();
            revoke_handle.spawn(async move {
                let result = rustgram::telegram::social::revoke_invite_link(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    link,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Invite link revoked.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let add_state = state.clone();
        let add_active = active.clone();
        let add_ui = ui.as_weak();
        let add_handle = runtime.handle().clone();
        ui.on_group_add_members(move || {
            let Some(token) = current_token(&add_active) else {
                return;
            };
            let Some(ui) = add_ui.upgrade() else {
                return;
            };
            let ids = parse_id_list(&ui.get_group_add_ids());
            if ids.is_empty() {
                ui.set_error("Enter at least one user ID.".into());
                return;
            }
            let state2 = add_state.clone();
            let active2 = add_active.clone();
            let ui2 = add_ui.clone();
            let handle2 = add_handle.clone();
            add_handle.spawn(async move {
                let result = rustgram::telegram::social::add_members(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    ids,
                    0,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(failed) => Ok(if failed.is_empty() {
                        "Members added.".to_owned()
                    } else {
                        format!("{} member(s) could not be added.", failed.len())
                    }),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match &shown {
                        Ok(text) => {
                            ui.set_group_add_ids("".into());
                            ui.set_notice(text.clone().into());
                        }
                        Err(error) => ui.set_error(error.clone().into()),
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let member_state = state.clone();
        let member_active = active.clone();
        let member_ui = ui.as_weak();
        let member_handle = runtime.handle().clone();
        ui.on_group_member_action(move |action, user_id| {
            let Some(token) = current_token(&member_active) else {
                return;
            };
            let action = action.to_string();
            let user_id = user_id.to_string();
            let state2 = member_state.clone();
            let active2 = member_active.clone();
            let ui2 = member_ui.clone();
            let handle2 = member_handle.clone();
            member_handle.spawn(async move {
                let account = token.account.clone();
                let chat = token.chat.clone();
                let result = match action.as_str() {
                    "promote" => {
                        let rights = rustgram::telegram::social::AdminRights {
                            anonymous: false,
                            manage_chat: true,
                            delete_messages: true,
                            manage_video_chats: false,
                            restrict_members: true,
                            promote_members: true,
                            change_info: true,
                            invite_users: true,
                            post_stories: false,
                            edit_stories: false,
                            delete_stories: false,
                            post_messages: true,
                            edit_messages: true,
                            pin_messages: true,
                            manage_topics: true,
                            manage_direct_messages: false,
                            manage_tags: false,
                            send_welcome_messages: false,
                        };
                        rustgram::telegram::social::promote_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                            rights,
                            None,
                        )
                        .await
                    }
                    "demote" => {
                        rustgram::telegram::social::demote_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                        )
                        .await
                    }
                    "remove" => {
                        rustgram::telegram::social::remove_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                        )
                        .await
                    }
                    "ban" => {
                        rustgram::telegram::social::ban_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                            None,
                            false,
                        )
                        .await
                    }
                    "unban" => {
                        rustgram::telegram::social::unban_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                        )
                        .await
                    }
                    "restrict" => {
                        let rights = rustgram::telegram::social::MemberRights {
                            send_messages: false,
                            send_audios: false,
                            send_documents: false,
                            send_photos: false,
                            send_videos: false,
                            send_video_notes: false,
                            send_voice_notes: false,
                            send_polls: false,
                            send_other: false,
                            add_web_page_previews: false,
                            react_to_messages: false,
                            change_info: false,
                            invite_users: false,
                            pin_messages: false,
                            manage_topics: false,
                        };
                        rustgram::telegram::social::restrict_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                            rights,
                            None,
                        )
                        .await
                    }
                    _ => Ok(()),
                };
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Member updated.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let join_state = state.clone();
        let join_active = active.clone();
        let join_ui = ui.as_weak();
        let join_handle = runtime.handle().clone();
        ui.on_group_join_action(move |action, user_id| {
            let Some(token) = current_token(&join_active) else {
                return;
            };
            let action = action.to_string();
            let user_id = user_id.to_string();
            let state2 = join_state.clone();
            let active2 = join_active.clone();
            let ui2 = join_ui.clone();
            let handle2 = join_handle.clone();
            join_handle.spawn(async move {
                let result = match action.as_str() {
                    "approve" => {
                        rustgram::telegram::social::approve_join_request(
                            native_host::State::new(&state2),
                            token.account.clone(),
                            token.chat.clone(),
                            user_id,
                        )
                        .await
                    }
                    _ => {
                        rustgram::telegram::social::decline_join_request(
                            native_host::State::new(&state2),
                            token.account.clone(),
                            token.chat.clone(),
                            user_id,
                        )
                        .await
                    }
                };
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Join request handled.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let leave_state = state.clone();
        let leave_active = active.clone();
        let leave_chats = chat_list.clone();
        let leave_ui = ui.as_weak();
        let leave_handle = runtime.handle().clone();
        ui.on_group_leave(move || {
            let Some(token) = current_token(&leave_active) else {
                return;
            };
            let state2 = leave_state.clone();
            let active2 = leave_active.clone();
            let chats2 = leave_chats.clone();
            let ui2 = leave_ui.clone();
            leave_handle.spawn(async move {
                let result = rustgram::telegram::social::leave_chat(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                )
                .await;
                let loaded = if result.is_ok() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_group_open(false);
                            ui.set_notice("You left the group.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- New group / channel / join from the sidebar. ---
    {
        let new_state = state.clone();
        let new_active = active.clone();
        let new_chats = chat_list.clone();
        let new_ui = ui.as_weak();
        let new_handle = runtime.handle().clone();
        ui.on_create_group(move || {
            let Some(ui) = new_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&new_active) else {
                return;
            };
            let title = ui.get_new_group_title().trim().to_string();
            let ids = parse_id_list(&ui.get_new_group_ids());
            if title.is_empty() || ids.is_empty() {
                ui.set_error("A group needs a title and at least one member ID.".into());
                return;
            }
            let state2 = new_state.clone();
            let active2 = new_active.clone();
            let chats2 = new_chats.clone();
            let ui2 = new_ui.clone();
            new_handle.spawn(async move {
                let result = rustgram::telegram::social::create_group(
                    native_host::State::new(&state2),
                    account,
                    title,
                    ids,
                )
                .await;
                let loaded = if result.is_ok() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            ui.set_new_chat_open(false);
                            ui.set_new_group_title("".into());
                            ui.set_new_group_ids("".into());
                            ui.set_notice("Group created.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let new_state = state.clone();
        let new_active = active.clone();
        let new_chats = chat_list.clone();
        let new_ui = ui.as_weak();
        let new_handle = runtime.handle().clone();
        ui.on_create_channel(move || {
            let Some(ui) = new_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&new_active) else {
                return;
            };
            let title = ui.get_new_channel_title().trim().to_string();
            let about = ui.get_new_channel_about().to_string();
            let broadcast = ui.get_new_channel_broadcast();
            if title.is_empty() {
                ui.set_error("Enter a channel title.".into());
                return;
            }
            let state2 = new_state.clone();
            let active2 = new_active.clone();
            let chats2 = new_chats.clone();
            let ui2 = new_ui.clone();
            new_handle.spawn(async move {
                let result = rustgram::telegram::social::create_channel(
                    native_host::State::new(&state2),
                    account,
                    title,
                    about,
                    broadcast,
                )
                .await;
                let loaded = if result.is_ok() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            ui.set_new_chat_open(false);
                            ui.set_new_channel_title("".into());
                            ui.set_new_channel_about("".into());
                            ui.set_notice("Channel created.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let join_new_state = state.clone();
        let join_new_active = active.clone();
        let join_new_chats = chat_list.clone();
        let join_new_ui = ui.as_weak();
        let join_new_handle = runtime.handle().clone();
        ui.on_join_chat(move || {
            let Some(ui) = join_new_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&join_new_active) else {
                return;
            };
            let target = ui.get_join_target().trim().to_string();
            if target.is_empty() {
                ui.set_error("Enter a username or invite link.".into());
                return;
            }
            let state2 = join_new_state.clone();
            let active2 = join_new_active.clone();
            let chats2 = join_new_chats.clone();
            let ui2 = join_new_ui.clone();
            join_new_handle.spawn(async move {
                let result = rustgram::telegram::social::join_chat(
                    native_host::State::new(&state2),
                    account,
                    target,
                )
                .await;
                let loaded = if result.is_ok() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            ui.set_new_chat_open(false);
                            ui.set_join_target("".into());
                            ui.set_notice("Joined.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- Audio playback (music and voice) and video playback transport. ---
    {
        let pa_state = state.clone();
        let pa_active = active.clone();
        let pa_ui = ui.as_weak();
        let pa_handle = runtime.handle().clone();
        let pa_dir = playback_dir.clone();
        ui.on_play_audio(move |message_id| {
            let Some(token) = current_token(&pa_active) else {
                return;
            };
            let Some((playback, engine)) = playback_handles(&pa_active) else {
                return;
            };
            let is_current = {
                match playback.lock() {
                    Ok(state_ref) => {
                        matches!(&*state_ref, PlaybackState::Audio(s) if s.message_id == message_id)
                    }
                    Err(_) => false,
                }
            };
            if is_current {
                if let Some(playing) = toggle_audio_session(&playback, &engine) {
                    if let Some(ui) = pa_ui.upgrade() {
                        ui.set_audio_playing(playing);
                    }
                }
                return;
            }
            spawn_play_audio(
                &pa_handle,
                PlayAudioJob {
                    state: pa_state.clone(),
                    playback,
                    engine,
                    dir: pa_dir.clone(),
                    active: pa_active.clone(),
                    ui_weak: pa_ui.clone(),
                    token,
                    message_id,
                },
            );
        });
    }
    {
        let ta_active = active.clone();
        let ta_ui = ui.as_weak();
        ui.on_toggle_audio(move || {
            let Some((playback, engine)) = playback_handles(&ta_active) else {
                return;
            };
            if let Some(playing) = toggle_audio_session(&playback, &engine) {
                if let Some(ui) = ta_ui.upgrade() {
                    ui.set_audio_playing(playing);
                }
            }
        });
    }
    {
        let sa_active = active.clone();
        let sa_ui = ui.as_weak();
        ui.on_seek_audio(move |value| {
            let Some((playback, engine)) = playback_handles(&sa_active) else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Audio(session) = &mut *state_ref else {
                    return;
                };
                // The slider's changed signal also fires for ticker-driven
                // updates while playing; only restart the sink for real seeks.
                if session.playing && (f64::from(value) - session.position()).abs() < 0.75 {
                    return;
                }
                let clamped = (value as f64).clamp(0.0, session.duration.max(0.0));
                session.base_pos = clamped;
                session.since = if session.playing {
                    Some(std::time::Instant::now())
                } else {
                    None
                };
                (
                    clamped,
                    session.duration,
                    session.wav_path.clone(),
                    session.playing,
                    session.volume(),
                )
            };
            let (clamped, duration, wav_path, playing, volume) = computed;
            if let Ok(mut engine_ref) = engine.lock() {
                let _ = engine_ref.play_at(&wav_path, clamped, volume, !playing);
            }
            if let Some(ui) = sa_ui.upgrade() {
                ui.set_audio_position(clamped as f32);
                ui.set_audio_time_text(
                    format!("{} / {}", fmt_time(clamped), fmt_time(duration)).into(),
                );
            }
        });
    }
    {
        let sta_active = active.clone();
        let sta_ui = ui.as_weak();
        ui.on_stop_audio(move || {
            if let Some((playback, engine)) = playback_handles(&sta_active) {
                stop_playback(&playback, &engine);
            }
            if let Some(ui) = sta_ui.upgrade() {
                ui.set_audio_open(false);
                ui.set_audio_playing(false);
                ui.set_audio_position(0.0);
            }
        });
    }
    {
        let tam_active = active.clone();
        let tam_ui = ui.as_weak();
        ui.on_toggle_audio_mute(move || {
            let Some((playback, engine)) = playback_handles(&tam_active) else {
                return;
            };
            let toggled = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Audio(session) = &mut *state_ref else {
                    return;
                };
                session.muted = !session.muted;
                (session.muted, session.volume())
            };
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.set_volume(toggled.1);
            }
            if let Some(ui) = tam_ui.upgrade() {
                ui.set_audio_muted(toggled.0);
            }
        });
    }
    {
        let at_active = active.clone();
        let at_ui = ui.as_weak();
        ui.on_audio_tick(move || {
            let Some((playback, engine)) = playback_handles(&at_active) else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Audio(session) = &mut *state_ref else {
                    return;
                };
                let pos = session.position();
                let ended =
                    session.playing && session.duration > 0.0 && pos >= session.duration - 0.05;
                if ended {
                    session.base_pos = session.duration;
                    session.since = None;
                    session.playing = false;
                }
                (pos, session.duration, session.playing, ended)
            };
            let (pos, duration, playing, ended) = computed;
            if ended {
                if let Ok(mut engine_ref) = engine.lock() {
                    engine_ref.stop();
                }
            }
            if let Some(ui) = at_ui.upgrade() {
                ui.set_audio_position(pos as f32);
                ui.set_audio_time_text(
                    format!("{} / {}", fmt_time(pos), fmt_time(duration)).into(),
                );
                ui.set_audio_playing(playing);
            }
        });
    }
    {
        let nav_state = state.clone();
        let nav_active = active.clone();
        let nav_ui = ui.as_weak();
        let nav_handle = runtime.handle().clone();
        let nav_dir = playback_dir.clone();
        let neighbor = move |delta: i32| {
            let Some(token) = current_token(&nav_active) else {
                return;
            };
            let Some((playback, engine)) = playback_handles(&nav_active) else {
                return;
            };
            let current = {
                match playback.lock() {
                    Ok(state_ref) => match &*state_ref {
                        PlaybackState::Audio(session) => Some(session.message_id),
                        _ => None,
                    },
                    Err(_) => None,
                }
            };
            let ids: Vec<i32> = {
                let Ok(active_ref) = nav_active.lock() else {
                    return;
                };
                active_ref
                    .history
                    .messages
                    .values()
                    .filter(|message| {
                        let by_info = active_ref
                            .media_info
                            .get(&message.id)
                            .is_some_and(|info| matches!(info.kind.as_str(), "audio" | "voice"));
                        let by_name = message
                            .document_name
                            .as_deref()
                            .map(|name| {
                                let lower = name.to_ascii_lowercase();
                                [".mp3", ".m4a", ".wav", ".ogg", ".opus", ".flac", ".aac"]
                                    .iter()
                                    .any(|ext| lower.ends_with(ext))
                            })
                            .unwrap_or(false);
                        by_info || by_name
                    })
                    .map(|message| message.id)
                    .collect()
            };
            let Some(current) = current else {
                return;
            };
            let Some(index) = ids.iter().position(|id| *id == current) else {
                return;
            };
            let next = (index as i32 + delta).clamp(0, ids.len() as i32 - 1);
            let Some(next_id) = ids.get(next as usize).copied() else {
                return;
            };
            if next_id == current {
                return;
            }
            spawn_play_audio(
                &nav_handle,
                PlayAudioJob {
                    state: nav_state.clone(),
                    playback,
                    engine,
                    dir: nav_dir.clone(),
                    active: nav_active.clone(),
                    ui_weak: nav_ui.clone(),
                    token,
                    message_id: next_id,
                },
            );
        };
        ui.on_audio_prev(move || neighbor(-1));
    }
    {
        let nav_state = state.clone();
        let nav_active = active.clone();
        let nav_ui = ui.as_weak();
        let nav_handle = runtime.handle().clone();
        let nav_dir = playback_dir.clone();
        let neighbor = move |delta: i32| {
            let Some(token) = current_token(&nav_active) else {
                return;
            };
            let Some((playback, engine)) = playback_handles(&nav_active) else {
                return;
            };
            let current = {
                match playback.lock() {
                    Ok(state_ref) => match &*state_ref {
                        PlaybackState::Audio(session) => Some(session.message_id),
                        _ => None,
                    },
                    Err(_) => None,
                }
            };
            let ids: Vec<i32> = {
                let Ok(active_ref) = nav_active.lock() else {
                    return;
                };
                active_ref
                    .history
                    .messages
                    .values()
                    .filter(|message| {
                        let by_info = active_ref
                            .media_info
                            .get(&message.id)
                            .is_some_and(|info| matches!(info.kind.as_str(), "audio" | "voice"));
                        let by_name = message
                            .document_name
                            .as_deref()
                            .map(|name| {
                                let lower = name.to_ascii_lowercase();
                                [".mp3", ".m4a", ".wav", ".ogg", ".opus", ".flac", ".aac"]
                                    .iter()
                                    .any(|ext| lower.ends_with(ext))
                            })
                            .unwrap_or(false);
                        by_info || by_name
                    })
                    .map(|message| message.id)
                    .collect()
            };
            let Some(current) = current else {
                return;
            };
            let Some(index) = ids.iter().position(|id| *id == current) else {
                return;
            };
            let next = (index as i32 + delta).clamp(0, ids.len() as i32 - 1);
            let Some(next_id) = ids.get(next as usize).copied() else {
                return;
            };
            if next_id == current {
                return;
            }
            spawn_play_audio(
                &nav_handle,
                PlayAudioJob {
                    state: nav_state.clone(),
                    playback,
                    engine,
                    dir: nav_dir.clone(),
                    active: nav_active.clone(),
                    ui_weak: nav_ui.clone(),
                    token,
                    message_id: next_id,
                },
            );
        };
        ui.on_audio_next(move || neighbor(1));
    }
    {
        let vt_active = active.clone();
        let vt_ui = ui.as_weak();
        ui.on_video_tick(move || {
            let Some((playback, engine)) = playback_handles(&vt_active) else {
                return;
            };
            let Some(ui) = vt_ui.upgrade() else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                let mut latest: Option<Vec<u8>> = None;
                let mut ended_now = false;
                if let Some(rx) = &session.rx {
                    loop {
                        match rx.try_recv() {
                            Ok(frame) => {
                                latest = Some(frame);
                                session.frames_shown += 1;
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                ended_now = true;
                                break;
                            }
                        }
                    }
                }
                if ended_now {
                    session.ended = true;
                }
                let pos = if session.fps > 0.0 {
                    ((session.frames_shown as f64) / session.fps).min(session.duration)
                } else {
                    0.0
                };
                (
                    latest,
                    session.width,
                    session.height,
                    pos,
                    session.duration,
                    session.ended && session.playing,
                )
            };
            let (latest, width, height, pos, duration, ended_while_playing) = computed;
            if let Some(frame) = latest {
                if width > 0 && height > 0 {
                    ui.set_viewer_image(rgb_to_image(&frame, width, height));
                }
            }
            ui.set_viewer_position(pos as f32);
            ui.set_viewer_time_text(format!("{} / {}", fmt_time(pos), fmt_time(duration)).into());
            if ended_while_playing {
                if let Ok(mut state_ref) = playback.lock() {
                    if let PlaybackState::Video(session) = &mut *state_ref {
                        session.playing = false;
                    }
                }
                if let Ok(mut engine_ref) = engine.lock() {
                    engine_ref.stop();
                }
                ui.set_viewer_playing(false);
            }
        });
    }
    {
        let tv_active = active.clone();
        let tv_ui = ui.as_weak();
        ui.on_toggle_video_play(move || {
            let Some((playback, engine)) = playback_handles(&tv_active) else {
                return;
            };
            enum Act {
                Pause,
                Resume,
                Restart,
            }
            let (act, playing) = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                let pos = if session.fps > 0.0 {
                    (session.frames_shown as f64) / session.fps
                } else {
                    0.0
                };
                if session.playing {
                    session.playing = false;
                    (Act::Pause, false)
                } else if session.ended
                    || (session.duration > 0.0 && pos >= session.duration - 0.05)
                {
                    session.playing = true;
                    let _ = seek_video_locked(session, &engine, 0.0);
                    (Act::Restart, true)
                } else {
                    session.playing = true;
                    (Act::Resume, true)
                }
            };
            let restarted = matches!(act, Act::Restart);
            match act {
                Act::Pause => {
                    if let Ok(mut engine_ref) = engine.lock() {
                        engine_ref.pause();
                    }
                }
                Act::Resume => {
                    if let Ok(mut engine_ref) = engine.lock() {
                        engine_ref.resume();
                    }
                }
                Act::Restart => {}
            }
            if let Some(ui) = tv_ui.upgrade() {
                ui.set_viewer_playing(playing);
                if restarted {
                    ui.set_viewer_position(0.0);
                    let duration = {
                        match playback.lock() {
                            Ok(state_ref) => match &*state_ref {
                                PlaybackState::Video(session) => session.duration,
                                _ => 0.0,
                            },
                            Err(_) => 0.0,
                        }
                    };
                    ui.set_viewer_time_text(format!("0:00 / {}", fmt_time(duration)).into());
                }
            }
        });
    }
    {
        let sv_active = active.clone();
        let sv_ui = ui.as_weak();
        ui.on_seek_video(move |value| {
            let Some((playback, engine)) = playback_handles(&sv_active) else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                // Ignore ticker-driven slider updates; restart only for seeks.
                let current = if session.fps > 0.0 {
                    (session.frames_shown as f64) / session.fps
                } else {
                    0.0
                };
                if session.playing && (f64::from(value) - current).abs() < 0.75 {
                    return;
                }
                let clamped = (value as f64).clamp(0.0, session.duration.max(0.0));
                let result = seek_video_locked(session, &engine, clamped);
                (clamped, session.duration, result)
            };
            let (clamped, duration, result) = computed;
            if let Some(ui) = sv_ui.upgrade() {
                match result {
                    Ok(()) => {
                        ui.set_viewer_position(clamped as f32);
                        ui.set_viewer_time_text(
                            format!("{} / {}", fmt_time(clamped), fmt_time(duration)).into(),
                        );
                    }
                    Err(error) => ui.set_error(error.into()),
                }
            }
        });
    }
    {
        let tvm_active = active.clone();
        let tvm_ui = ui.as_weak();
        ui.on_toggle_video_mute(move || {
            let Some((playback, engine)) = playback_handles(&tvm_active) else {
                return;
            };
            let toggled = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                session.muted = !session.muted;
                (session.muted, if session.muted { 0.0 } else { 1.0 })
            };
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.set_volume(toggled.1);
            }
            if let Some(ui) = tvm_ui.upgrade() {
                ui.set_viewer_muted(toggled.0);
            }
        });
    }

    // --- Chat organization: bulk select, per-chat flags, categories. ---
    {
        let bulk_ui = ui.as_weak();
        let bulk_active = active.clone();
        let bulk_chats = chat_list.clone();
        ui.on_toggle_bulk_mode(move || {
            let (mode, count) = {
                let Ok(mut state_ref) = bulk_chats.lock() else {
                    return;
                };
                state_ref.bulk_mode = !state_ref.bulk_mode;
                if !state_ref.bulk_mode {
                    state_ref.bulk.clear();
                }
                (state_ref.bulk_mode, state_ref.bulk.len())
            };
            if let Some(ui) = bulk_ui.upgrade() {
                ui.set_bulk_mode(mode);
                ui.set_bulk_count(count as i32);
                refresh_visible(&ui, &bulk_active, &bulk_chats);
            }
        });
    }
    {
        let bulk_ui = ui.as_weak();
        let bulk_active = active.clone();
        let bulk_chats = chat_list.clone();
        ui.on_toggle_bulk_chat(move |chat_id| {
            let count = {
                let Ok(mut state_ref) = bulk_chats.lock() else {
                    return;
                };
                let id = chat_id.to_string();
                if state_ref.bulk.contains(&id) {
                    state_ref.bulk.remove(&id);
                } else {
                    state_ref.bulk.insert(id);
                }
                state_ref.bulk.len()
            };
            if let Some(ui) = bulk_ui.upgrade() {
                ui.set_bulk_count(count as i32);
                refresh_visible(&ui, &bulk_active, &bulk_chats);
            }
        });
    }
    {
        let bulk_state = state.clone();
        let bulk_host = host.clone();
        let bulk_active = active.clone();
        let bulk_chats = chat_list.clone();
        let bulk_ui = ui.as_weak();
        let bulk_handle = runtime.handle().clone();
        ui.on_bulk_action(move |action| {
            let action = action.to_string();
            let ids: Vec<String> = {
                let Ok(state_ref) = bulk_chats.lock() else {
                    return;
                };
                state_ref.bulk.iter().cloned().collect()
            };
            if ids.is_empty() {
                return;
            }
            let Some(account) = current_account(&bulk_active) else {
                return;
            };
            let state2 = bulk_state.clone();
            let host2 = bulk_host.clone();
            let active2 = bulk_active.clone();
            let chats2 = bulk_chats.clone();
            let ui2 = bulk_ui.clone();
            bulk_handle.spawn(async move {
                let mut first_error: Option<String> = None;
                for chat in &ids {
                    let result: Result<(), String> = match action.as_str() {
                        "read" => state2
                            .mark_chat_read(&account, chat, i32::MAX, &host2)
                            .await
                            .map(|_| ())
                            .map_err(|error| error.message.to_owned()),
                        "mute" => state2
                            .set_chat_muted(&account, chat, true, None, &host2)
                            .await
                            .map(|_| ()),
                        "unmute" => state2
                            .set_chat_muted(&account, chat, false, None, &host2)
                            .await
                            .map(|_| ()),
                        "archive" => state2
                            .set_chat_archived(&account, chat, true, &host2)
                            .await
                            .map(|_| ()),
                        "unarchive" => state2
                            .set_chat_archived(&account, chat, false, &host2)
                            .await
                            .map(|_| ()),
                        "pin" => state2
                            .set_chat_pinned(&account, chat, true, &host2)
                            .await
                            .map(|_| ()),
                        "unpin" => state2
                            .set_chat_pinned(&account, chat, false, &host2)
                            .await
                            .map(|_| ()),
                        _ => Ok(()),
                    };
                    if let Err(error) = result {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
                let loaded = load_chats(&state2).await.ok();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    {
                        let Ok(mut state_ref) = chats2.lock() else {
                            return;
                        };
                        state_ref.bulk.clear();
                        state_ref.bulk_mode = false;
                    }
                    ui.set_bulk_mode(false);
                    ui.set_bulk_count(0);
                    if let Some((next_account, rows)) = loaded {
                        show_chats(&ui, rows, next_account, &active2, &chats2);
                    }
                    match first_error {
                        Some(error) => ui.set_error(error.into()),
                        None => ui.set_notice("Chats updated.".into()),
                    }
                });
            });
        });
    }
    {
        let act_state = state.clone();
        let act_host = host.clone();
        let act_active = active.clone();
        let act_chats = chat_list.clone();
        let act_ui = ui.as_weak();
        let act_handle = runtime.handle().clone();
        ui.on_chat_action(move |action| {
            let Some(token) = current_token(&act_active) else {
                return;
            };
            let action = action.to_string();
            let state2 = act_state.clone();
            let host2 = act_host.clone();
            let active2 = act_active.clone();
            let chats2 = act_chats.clone();
            let ui2 = act_ui.clone();
            act_handle.spawn(async move {
                let result: Result<_, String> = match action.as_str() {
                    "pin" => {
                        state2
                            .set_chat_pinned(&token.account, &token.chat, true, &host2)
                            .await
                    }
                    "unpin" => {
                        state2
                            .set_chat_pinned(&token.account, &token.chat, false, &host2)
                            .await
                    }
                    "mute" => {
                        state2
                            .set_chat_muted(&token.account, &token.chat, true, None, &host2)
                            .await
                    }
                    "unmute" => {
                        state2
                            .set_chat_muted(&token.account, &token.chat, false, None, &host2)
                            .await
                    }
                    "archive" => {
                        state2
                            .set_chat_archived(&token.account, &token.chat, true, &host2)
                            .await
                    }
                    "unarchive" => {
                        state2
                            .set_chat_archived(&token.account, &token.chat, false, &host2)
                            .await
                    }
                    "favorite" => {
                        state2
                            .set_chat_favorite(&token.account, &token.chat, true, &host2)
                            .await
                    }
                    "unfavorite" => {
                        state2
                            .set_chat_favorite(&token.account, &token.chat, false, &host2)
                            .await
                    }
                    "unread" => {
                        state2
                            .mark_chat_unread(&token.account, &token.chat, &host2)
                            .await
                    }
                    _ => Err("Unknown chat action.".to_owned()),
                };
                let loaded = if result.is_ok() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(chat) => {
                            ui.set_chat_pinned(chat.is_pinned);
                            ui.set_chat_muted(chat.is_muted);
                            ui.set_chat_archived(chat.is_archived);
                            ui.set_chat_favorite(chat.is_favorite);
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                                ui.set_chat_pinned(chat.is_pinned);
                                ui.set_chat_muted(chat.is_muted);
                                ui.set_chat_archived(chat.is_archived);
                                ui.set_chat_favorite(chat.is_favorite);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let cat_state = state.clone();
        let cat_active = active.clone();
        let cat_chats = chat_list.clone();
        let cat_ui = ui.as_weak();
        let cat_handle = runtime.handle().clone();
        ui.on_load_categories(move || {
            spawn_load_categories(
                &cat_handle,
                cat_state.clone(),
                cat_active.clone(),
                cat_chats.clone(),
                cat_ui.clone(),
            );
        });
    }
    {
        let cat_state = state.clone();
        let cat_active = active.clone();
        let cat_chats = chat_list.clone();
        let cat_ui = ui.as_weak();
        let cat_handle = runtime.handle().clone();
        ui.on_create_category(move || {
            let Some(ui) = cat_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&cat_active) else {
                return;
            };
            let name = ui.get_new_category_name().trim().to_string();
            if name.is_empty() {
                ui.set_error("Enter a category name.".into());
                return;
            }
            let state2 = cat_state.clone();
            let active2 = cat_active.clone();
            let chats2 = cat_chats.clone();
            let ui2 = cat_ui.clone();
            let handle2 = cat_handle.clone();
            cat_handle.spawn(async move {
                let result = state2.create_chat_category(&account, &name).await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(_) => Ok("Category created.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => {
                                ui.set_new_category_name("".into());
                                ui.set_notice(text.clone().into());
                            }
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_categories(&handle2, state2, active2, chats2, reload_ui);
                }
            });
        });
    }
    {
        let cat_state = state.clone();
        let cat_active = active.clone();
        let cat_chats = chat_list.clone();
        let cat_ui = ui.as_weak();
        let cat_handle = runtime.handle().clone();
        ui.on_delete_category(move |category_id| {
            let Some(account) = current_account(&cat_active) else {
                return;
            };
            let state2 = cat_state.clone();
            let active2 = cat_active.clone();
            let chats2 = cat_chats.clone();
            let ui2 = cat_ui.clone();
            let handle2 = cat_handle.clone();
            cat_handle.spawn(async move {
                let result = state2
                    .delete_chat_category(&account, i64::from(category_id))
                    .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Category deleted.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_categories(&handle2, state2, active2, chats2, reload_ui);
                }
            });
        });
    }
    {
        let cat_state = state.clone();
        let cat_active = active.clone();
        let cat_chats = chat_list.clone();
        let cat_ui = ui.as_weak();
        let cat_handle = runtime.handle().clone();
        ui.on_assign_category(move |category_id, assigned| {
            let Some(token) = current_token(&cat_active) else {
                return;
            };
            let state2 = cat_state.clone();
            let active2 = cat_active.clone();
            let chats2 = cat_chats.clone();
            let ui2 = cat_ui.clone();
            let handle2 = cat_handle.clone();
            cat_handle.spawn(async move {
                let result = state2
                    .assign_chat_category(
                        &token.account,
                        i64::from(category_id),
                        &token.chat,
                        assigned,
                    )
                    .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(_) => Ok("Category updated.".to_owned()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(text) => ui.set_notice(text.clone().into()),
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_categories(&handle2, state2, active2, chats2, reload_ui);
                }
            });
        });
    }

    // --- Message actions: reactions, forward, pin, copy, save, translate. ---
    {
        let react_state = state.clone();
        let react_host = host.clone();
        let react_active = active.clone();
        let react_ui = ui.as_weak();
        let react_handle = runtime.handle().clone();
        ui.on_toggle_reaction(move |message_id, emoji| {
            let Some(token) = current_token(&react_active) else {
                return;
            };
            let chosen = {
                let Ok(active_ref) = react_active.lock() else {
                    return;
                };
                active_ref
                    .history
                    .messages
                    .get(&message_id)
                    .and_then(|message| {
                        message
                            .reactions
                            .iter()
                            .find(|reaction| reaction.emoji == emoji.as_str())
                    })
                    .map(|reaction| reaction.chosen)
                    .unwrap_or(false)
            };
            let oldest = {
                react_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let emoji = emoji.to_string();
            let state2 = react_state.clone();
            let host2 = react_host.clone();
            let active2 = react_active.clone();
            let ui2 = react_ui.clone();
            react_handle.spawn(async move {
                let result = state2
                    .set_message_reaction(
                        &token.account,
                        &token.chat,
                        message_id,
                        &emoji,
                        !chosen,
                        &host2,
                    )
                    .await;
                if result.is_ok() {
                    let ghost = state2.ghost_settings_for(&token.account).await;
                    if ghost.dont_read_messages
                        && !state2.chat_ghost_exempt(&token.account, &token.chat).await
                    {
                        let _ = state2
                            .mark_chat_read_on_interact(
                                &token.account,
                                &token.chat,
                                message_id,
                                &host2,
                            )
                            .await;
                    }
                }
                let page = if result.is_ok() {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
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
        });
    }
    {
        let fwd_state = state.clone();
        let fwd_active = active.clone();
        let fwd_ui = ui.as_weak();
        let fwd_handle = runtime.handle().clone();
        ui.on_forward_to(move |chat_id| {
            let Some(token) = current_token(&fwd_active) else {
                return;
            };
            let Some(ui) = fwd_ui.upgrade() else {
                return;
            };
            let bulk_ids: Vec<i32> = {
                let Ok(active_ref) = fwd_active.lock() else {
                    return;
                };
                if active_ref.msg_bulk_mode && !active_ref.msg_bulk.is_empty() {
                    active_ref.msg_bulk.iter().copied().collect()
                } else {
                    vec![ui.get_selected_message()]
                }
            };
            if bulk_ids.iter().any(|id| *id <= 0) {
                return;
            }
            let target = chat_id.to_string();
            let state2 = fwd_state.clone();
            let ui2 = fwd_ui.clone();
            let active2 = fwd_active.clone();
            fwd_handle.spawn(async move {
                let mut first_error: Option<String> = None;
                let mut last_new_id = 0;
                for message_id in &bulk_ids {
                    match state2
                        .forward_without_author(&token.account, &token.chat, *message_id, &target)
                        .await
                    {
                        Ok(new_id) => last_new_id = new_id,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
                let was_bulk = bulk_ids.len() > 1;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match first_error {
                        None => {
                            ui.set_forward_open(false);
                            if was_bulk {
                                if let Ok(mut active_ref) = active2.lock() {
                                    active_ref.msg_bulk.clear();
                                    active_ref.msg_bulk_mode = false;
                                }
                                ui.set_msg_bulk_mode(false);
                                ui.set_msg_bulk_count(0);
                                ui.set_notice(
                                    format!(
                                        "Forwarded {} messages (last as {last_new_id}).",
                                        bulk_ids.len()
                                    )
                                    .into(),
                                );
                            } else {
                                ui.set_notice(
                                    format!("Forwarded as message {last_new_id}.").into(),
                                );
                            }
                        }
                        Some(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let pin_state = state.clone();
        let pin_host = host.clone();
        let pin_active = active.clone();
        let pin_ui = ui.as_weak();
        let pin_handle = runtime.handle().clone();
        ui.on_pin_selected(move || {
            let Some(token) = current_token(&pin_active) else {
                return;
            };
            let Some(ui) = pin_ui.upgrade() else {
                return;
            };
            let message_id = ui.get_selected_message();
            if message_id <= 0 {
                return;
            }
            let pinned = ui.get_selected_message_pinned();
            let state2 = pin_state.clone();
            let host2 = pin_host.clone();
            let active2 = pin_active.clone();
            let ui2 = pin_ui.clone();
            pin_handle.spawn(async move {
                let result = state2
                    .set_message_pinned(&token.account, &token.chat, message_id, !pinned, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_selected_message_pinned(!pinned);
                            if let Ok(mut active_ref) = active2.lock() {
                                if !pinned {
                                    active_ref.pinned_ids.insert(message_id);
                                } else {
                                    active_ref.pinned_ids.remove(&message_id);
                                }
                            }
                            ui.set_notice(if pinned {
                                "Message unpinned.".into()
                            } else {
                                "Message pinned.".into()
                            });
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let copy_ui = ui.as_weak();
        ui.on_copy_selected(move || {
            if let Some(ui) = copy_ui.upgrade() {
                copy_to_clipboard(ui.get_selected_message_text().to_string());
                ui.set_notice("Copied to clipboard.".into());
            }
        });
    }
    {
        let save_state = state.clone();
        let save_host = host.clone();
        let save_active = active.clone();
        let save_ui = ui.as_weak();
        let save_handle = runtime.handle().clone();
        ui.on_save_selected(move || {
            let Some(token) = current_token(&save_active) else {
                return;
            };
            let Some(ui) = save_ui.upgrade() else {
                return;
            };
            let message_id = ui.get_selected_message();
            if message_id <= 0 {
                return;
            }
            let state2 = save_state.clone();
            let host2 = save_host.clone();
            let ui2 = save_ui.clone();
            save_handle.spawn(async move {
                let dir = tokio::task::spawn_blocking(|| rfd::FileDialog::new().pick_folder())
                    .await
                    .ok()
                    .flatten();
                let Some(dir) = dir else { return };
                let result = state2
                    .start_document_download(
                        &token.account,
                        &token.chat,
                        message_id,
                        &dir.to_string_lossy(),
                        &host2,
                    )
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            ui.set_notice("Download started — open Downloads to track it.".into())
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let tr_state = state.clone();
        let tr_active = active.clone();
        let tr_ui = ui.as_weak();
        let tr_handle = runtime.handle().clone();
        ui.on_translate_selected(move |lang| {
            let Some(token) = current_token(&tr_active) else {
                return;
            };
            let Some(ui) = tr_ui.upgrade() else {
                return;
            };
            let message_id = ui.get_selected_message();
            if message_id <= 0 {
                return;
            }
            let lang = lang.to_string();
            let state2 = tr_state.clone();
            let ui2 = tr_ui.clone();
            tr_handle.spawn(async move {
                let result = state2
                    .translate_message(&token.account, &token.chat, message_id, &lang)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(text) => ui.set_message_info(text.into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ts_state = state.clone();
        let ts_active = active.clone();
        let ts_ui = ui.as_weak();
        let ts_handle = runtime.handle().clone();
        ui.on_transcribe_selected(move || {
            let Some(token) = current_token(&ts_active) else {
                return;
            };
            let Some(ui) = ts_ui.upgrade() else {
                return;
            };
            let message_id = ui.get_selected_message();
            if message_id <= 0 {
                return;
            }
            let state2 = ts_state.clone();
            let ui2 = ts_ui.clone();
            ts_handle.spawn(async move {
                let result = state2
                    .transcribe_audio(&token.account, &token.chat, message_id)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(text) => ui.set_message_info(text.into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let btn_state = state.clone();
        let btn_host = host.clone();
        let btn_active = active.clone();
        let btn_ui = ui.as_weak();
        let btn_handle = runtime.handle().clone();
        ui.on_press_button(move |message_id, action, value| {
            let Some(token) = current_token(&btn_active) else {
                return;
            };
            match action.as_str() {
                "url" => open_url_external(value.to_string()),
                "copy" => {
                    copy_to_clipboard(value.to_string());
                    if let Some(ui) = btn_ui.upgrade() {
                        ui.set_notice("Copied to clipboard.".into());
                    }
                }
                "callback" => {
                    let value = value.to_string();
                    let state2 = btn_state.clone();
                    let ui2 = btn_ui.clone();
                    btn_handle.spawn(async move {
                        let result = state2
                            .press_bot_button(&token.account, &token.chat, message_id, &value)
                            .await;
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(ui) = ui2.upgrade() else {
                                return;
                            };
                            match result {
                                Ok(answer) => {
                                    if let Some(url) = answer.url {
                                        open_url_external(url);
                                    }
                                    if let Some(text) = answer.message.filter(|t| !t.is_empty()) {
                                        ui.set_message_info(text.into());
                                    }
                                }
                                Err(error) => ui.set_error(error.into()),
                            }
                        });
                    });
                }
                "webapp" => {
                    let url = value.to_string();
                    let Ok(bot_id) = token.chat.parse::<i64>() else {
                        if let Some(ui) = btn_ui.upgrade() {
                            ui.set_error("This button is not tied to a bot.".into());
                        }
                        return;
                    };
                    let state2 = btn_state.clone();
                    let host2 = btn_host.clone();
                    let ui2 = btn_ui.clone();
                    let active2 = btn_active.clone();
                    btn_handle.spawn(async move {
                        let result = state2
                            .open_web_view(&token.account, &token.chat, bot_id, Some(&url), &host2)
                            .await;
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(ui) = ui2.upgrade() else {
                                return;
                            };
                            match result {
                                Ok((open_url, query_id)) => {
                                    if ui.get_streamer_mode() || ui.get_app_locked() {
                                        return;
                                    }
                                    match create_miniapp_webview(&ui, &open_url) {
                                        Ok(()) => {
                                            if let Ok(mut active_ref) = active2.lock() {
                                                active_ref.miniapp_bot = bot_id;
                                                active_ref.miniapp_query = query_id;
                                                active_ref.miniapp_prolonged_at =
                                                    Some(std::time::Instant::now());
                                            }
                                            ui.set_miniapp_url(open_url.into());
                                            ui.set_miniapp_open(true);
                                        }
                                        Err(_) => open_url_external(open_url),
                                    }
                                }
                                Err(error) => ui.set_error(error.message.into()),
                            }
                        });
                    });
                }
                "user" => {
                    if let Some(ui) = btn_ui.upgrade() {
                        ui.invoke_open_contact(value.to_string().into());
                    }
                }
                "inline-current" => {
                    spawn_inline_query(
                        &btn_handle,
                        btn_state.clone(),
                        btn_host.clone(),
                        btn_active.clone(),
                        btn_ui.clone(),
                        token.clone(),
                        token.chat.clone(),
                        value.to_string(),
                    );
                }
                _ => {
                    if let Some(ui) = btn_ui.upgrade() {
                        ui.set_notice("This button type is not supported.".into());
                    }
                }
            }
        });
    }
    {
        let cmds_state = state.clone();
        let cmds_active = active.clone();
        let cmds_ui = ui.as_weak();
        let cmds_handle = runtime.handle().clone();
        ui.on_load_bot_commands(move || {
            let Some(token) = current_token(&cmds_active) else {
                return;
            };
            let Ok(user_id) = token.chat.parse::<i64>() else {
                return;
            };
            let state2 = cmds_state.clone();
            let ui2 = cmds_ui.clone();
            cmds_handle.spawn(async move {
                let result = state2.bot_commands(&token.account, user_id).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(commands) => {
                            ui.set_bot_commands(ModelRc::new(VecModel::from(
                                commands
                                    .into_iter()
                                    .map(|command| CommandRow {
                                        command: command.command.into(),
                                        description: command.description.into(),
                                    })
                                    .collect::<Vec<_>>(),
                            )));
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let cmd_ui = ui.as_weak();
        ui.on_bot_command_picked(move |command| {
            if let Some(ui) = cmd_ui.upgrade() {
                ui.set_draft(format!("/{command} ").into());
                ui.set_commands_open(false);
            }
        });
    }
    {
        let sched_ui = ui.as_weak();
        ui.on_schedule_preset(move |preset| {
            let Some(ui) = sched_ui.upgrade() else {
                return;
            };
            let now = chrono::Local::now();
            let (at, label): (i64, &str) = match preset.as_str() {
                "1h" => (now.timestamp() + 3600, "In 1h"),
                "3h" => (now.timestamp() + 3 * 3600, "In 3h"),
                "tomorrow" => {
                    let tomorrow = now.date_naive() + chrono::Duration::days(1);
                    let parsed = tomorrow
                        .and_hms_opt(9, 0, 0)
                        .and_then(|time| time.and_local_timezone(chrono::Local).single());
                    (
                        parsed
                            .map(|d| d.timestamp())
                            .unwrap_or(now.timestamp() + 86400),
                        "Tomorrow 09:00",
                    )
                }
                _ => (0, ""),
            };
            ui.set_send_schedule_at(at as i32);
            ui.set_send_schedule_label(label.into());
            ui.set_send_when_online(preset.as_str() == "online");
            ui.set_schedule_open(false);
        });
    }

    // --- Downloads manager, chat gallery, sticker/GIF panel, media settings. ---
    {
        let dl_state = state.clone();
        let dl_active = active.clone();
        let dl_ui = ui.as_weak();
        let dl_handle = runtime.handle().clone();
        ui.on_load_downloads(move || {
            let Some(account) = current_account(&dl_active) else {
                return;
            };
            let state2 = dl_state.clone();
            let ui2 = dl_ui.clone();
            dl_handle.spawn(async move {
                let result = state2.list_downloads(&account).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(items) => {
                            ui.set_download_rows(ModelRc::new(VecModel::from(download_rows(
                                &items,
                            ))));
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let dla_state = state.clone();
        let dla_host = host.clone();
        let dla_active = active.clone();
        let dla_ui = ui.as_weak();
        let dla_handle = runtime.handle().clone();
        ui.on_download_action(move |action, download_id| {
            let Some(account) = current_account(&dla_active) else {
                return;
            };
            let action = action.to_string();
            let download_id = download_id.to_string();
            let state2 = dla_state.clone();
            let host2 = dla_host.clone();
            let ui2 = dla_ui.clone();
            dla_handle.spawn(async move {
                let result = match action.as_str() {
                    "pause" => state2
                        .pause_download(&account, &download_id, &host2)
                        .await
                        .map(|_| ()),
                    "cancel" => state2
                        .cancel_download(&account, &download_id, &host2)
                        .await
                        .map(|_| ()),
                    _ => state2
                        .retry_download(&account, &download_id, &host2)
                        .await
                        .map(|_| ()),
                };
                let items = state2.list_downloads(&account).await.ok();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if let Some(items) = items {
                        ui.set_download_rows(ModelRc::new(VecModel::from(download_rows(&items))));
                    }
                    if let Err(error) = result {
                        ui.set_error(error.into());
                    }
                });
            });
        });
    }
    {
        let gal_state = state.clone();
        let gal_active = active.clone();
        let gal_ui = ui.as_weak();
        let gal_handle = runtime.handle().clone();
        ui.on_load_gallery(move |filter| {
            let Some(token) = current_token(&gal_active) else {
                return;
            };
            let filter = filter.to_string();
            let state2 = gal_state.clone();
            let active2 = gal_active.clone();
            let ui2 = gal_ui.clone();
            gal_handle.spawn(async move {
                let result = rustgram::telegram::media_library::get_media_gallery(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    filter,
                    None,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if current_token(&active2).as_ref() != Some(&token) {
                        return;
                    }
                    match result {
                        Ok(gallery) => {
                            ui.set_gallery_rows(ModelRc::new(VecModel::from(
                                gallery
                                    .items
                                    .into_iter()
                                    .map(|item| GalleryRow {
                                        message_id: item.message_id,
                                        kind: item.kind.clone().into(),
                                        name: item.name.clone().into(),
                                        meta: if item.duration > 0.0 {
                                            format!(
                                                "{} · {}",
                                                fmt_bytes(item.size),
                                                fmt_time(item.duration)
                                            )
                                            .into()
                                        } else {
                                            fmt_bytes(item.size).into()
                                        },
                                    })
                                    .collect::<Vec<_>>(),
                            )));
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let go_state = state.clone();
        let go_host = host.clone();
        let go_active = active.clone();
        let go_ui = ui.as_weak();
        let go_handle = runtime.handle().clone();
        let go_dir = playback_dir.clone();
        ui.on_gallery_open_item(move |message_id| {
            let Some(token) = current_token(&go_active) else {
                return;
            };
            let state2 = go_state.clone();
            let host2 = go_host.clone();
            let active2 = go_active.clone();
            let ui2 = go_ui.clone();
            let handle2 = go_handle.clone();
            let dir2 = go_dir.clone();
            go_handle.spawn(async move {
                let in_history = {
                    let Ok(active_ref) = active2.lock() else {
                        return;
                    };
                    active_ref.history.messages.contains_key(&message_id)
                };
                if !in_history {
                    let fetched = state2
                        .get_message_context(&token.account, &token.chat, message_id, 50, &host2)
                        .await;
                    let prepared = match fetched {
                        Ok(messages) => {
                            let mut previews = Vec::new();
                            let mut infos = Vec::new();
                            for message in &messages {
                                if has_previewable_media(message) {
                                    if let Some(info) = media_info_for(
                                        &state2,
                                        &token.account,
                                        &token.chat,
                                        message.id,
                                    )
                                    .await
                                    {
                                        infos.push((message.id, info));
                                    }
                                    if let Some(thumb) = cached_media_preview(
                                        &state2,
                                        &token.account,
                                        &token.chat,
                                        message.id,
                                    )
                                    .await
                                    {
                                        previews.push((message.id, thumb));
                                    }
                                }
                            }
                            Ok((messages, previews, infos))
                        }
                        Err(error) => Err(error),
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = ui2.upgrade() else {
                            return;
                        };
                        let Ok(mut active_ref) = active2.lock() else {
                            return;
                        };
                        if !active_ref.matches(&token) {
                            return;
                        }
                        match prepared {
                            Ok((messages, previews, infos)) => {
                                for (id, thumb) in previews {
                                    active_ref.previews.insert(id, thumb);
                                }
                                for (id, info) in infos {
                                    active_ref.media_info.insert(id, info);
                                }
                                let first = messages.first().map(|message| message.id);
                                let page = rustgram::telegram::cache::MessagePage {
                                    account_id: token.account.clone(),
                                    chat_id: token.chat.clone(),
                                    next_before_id: first,
                                    has_more: true,
                                    revision: active_ref.history.revision,
                                    source: rustgram::telegram::cache::PageSource::Server,
                                    messages,
                                    deleted_ids: Vec::new(),
                                };
                                apply_history(&ui, &mut active_ref, page, 1);
                                let mut ids: Vec<i32> = active_ref
                                    .history
                                    .messages
                                    .values()
                                    .filter(|message| has_previewable_media(message))
                                    .map(|message| message.id)
                                    .collect();
                                if !ids.contains(&message_id) {
                                    ids = vec![message_id];
                                }
                                active_ref.viewer_pos =
                                    ids.iter().position(|id| *id == message_id).unwrap_or(0);
                                active_ref.viewer_ids = ids;
                                drop(active_ref);
                                ui.set_gallery_open(false);
                                show_viewer_at(
                                    &handle2,
                                    state2.clone(),
                                    active2.clone(),
                                    ui2.clone(),
                                    token.clone(),
                                    dir2.clone(),
                                );
                            }
                            Err(error) => ui.set_error(error.message.into()),
                        }
                    });
                } else {
                    {
                        let Ok(mut active_ref) = active2.lock() else {
                            return;
                        };
                        if !active_ref.matches(&token) {
                            return;
                        }
                        let mut ids: Vec<i32> = active_ref
                            .history
                            .messages
                            .values()
                            .filter(|message| has_previewable_media(message))
                            .map(|message| message.id)
                            .collect();
                        if !ids.contains(&message_id) {
                            ids = vec![message_id];
                        }
                        active_ref.viewer_pos =
                            ids.iter().position(|id| *id == message_id).unwrap_or(0);
                        active_ref.viewer_ids = ids;
                    }
                    let ui_close = ui2.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_close.upgrade() {
                            ui.set_gallery_open(false);
                        }
                    });
                    show_viewer_at(&handle2, state2, active2, ui2, token, dir2);
                }
            });
        });
    }
    {
        let cat_state = state.clone();
        let cat_active = active.clone();
        let cat_ui = ui.as_weak();
        let cat_handle = runtime.handle().clone();
        let cat_items = catalog_items.clone();
        ui.on_load_catalog(move || {
            let Some(ui) = cat_ui.upgrade() else {
                return;
            };
            spawn_load_catalog(
                &cat_handle,
                CatalogJob {
                    state: cat_state.clone(),
                    active: cat_active.clone(),
                    ui_weak: cat_ui.clone(),
                    catalog_items: cat_items.clone(),
                    tab: ui.get_sticker_tab().to_string(),
                    query: ui.get_sticker_query().to_string(),
                    pack: ui.get_selected_pack().to_string(),
                },
            );
        });
    }
    {
        let pack_state = state.clone();
        let pack_active = active.clone();
        let pack_ui = ui.as_weak();
        let pack_handle = runtime.handle().clone();
        let pack_items = catalog_items.clone();
        ui.on_pack_picked(move |short_name| {
            let Some(ui) = pack_ui.upgrade() else {
                return;
            };
            ui.set_selected_pack(short_name.clone());
            spawn_load_catalog(
                &pack_handle,
                CatalogJob {
                    state: pack_state.clone(),
                    active: pack_active.clone(),
                    ui_weak: pack_ui.clone(),
                    catalog_items: pack_items.clone(),
                    tab: ui.get_sticker_tab().to_string(),
                    query: ui.get_sticker_query().to_string(),
                    pack: short_name.to_string(),
                },
            );
        });
    }
    {
        let pick_state = state.clone();
        let pick_active = active.clone();
        let pick_ui = ui.as_weak();
        let pick_handle = runtime.handle().clone();
        let pick_items = catalog_items.clone();
        ui.on_catalog_pick(move |index| {
            let Some(token) = current_token(&pick_active) else {
                return;
            };
            let item = {
                let Ok(stored) = pick_items.lock() else {
                    return;
                };
                stored.get(index as usize).cloned()
            };
            let Some(item) = item else {
                return;
            };
            let state2 = pick_state.clone();
            let active2 = pick_active.clone();
            let ui2 = pick_ui.clone();
            pick_handle.spawn(async move {
                let result = rustgram::telegram::media_library::stage_catalog_media(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    item,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(asset) => {
                            if let Ok(mut active_ref) = active2.lock() {
                                active_ref.attachments = vec![(
                                    asset.id.clone(),
                                    asset.name.clone(),
                                    asset.kind.clone(),
                                )];
                                set_attachment_ui(&ui, &active_ref.attachments);
                            }
                            ui.set_sticker_open(false);
                            let draft = ui.get_draft().to_string();
                            ui.invoke_send_message(draft.into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let fav_state = state.clone();
        let fav_active = active.clone();
        let fav_ui = ui.as_weak();
        let fav_handle = runtime.handle().clone();
        let fav_items = catalog_items.clone();
        ui.on_catalog_favorite(move |index, favorite| {
            let item = {
                let Ok(stored) = fav_items.lock() else {
                    return;
                };
                stored.get(index as usize).cloned()
            };
            let Some(item) = item else {
                return;
            };
            let Some(ui) = fav_ui.upgrade() else {
                return;
            };
            let tab = ui.get_sticker_tab().to_string();
            let query = ui.get_sticker_query().to_string();
            let pack = ui.get_selected_pack().to_string();
            let state2 = fav_state.clone();
            let ui2 = fav_ui.clone();
            let fav_active2 = fav_active.clone();
            let fav_handle2 = fav_handle.clone();
            let fav_items2 = fav_items.clone();
            fav_handle.spawn(async move {
                let account = current_account(&fav_active2);
                if let Some(account) = account {
                    let result = rustgram::telegram::media_library::set_media_favorite(
                        native_host::State::new(&state2),
                        account,
                        item,
                        favorite,
                    )
                    .await;
                    let succeeded = result.is_ok();
                    let shown_error = result.err();
                    let reload_ui = ui2.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui2.upgrade() {
                            if let Some(error) = &shown_error {
                                ui.set_error(error.clone().into());
                            }
                        }
                    });
                    if succeeded {
                        spawn_load_catalog(
                            &fav_handle2,
                            CatalogJob {
                                state: state2,
                                active: fav_active2.clone(),
                                ui_weak: reload_ui,
                                catalog_items: fav_items2.clone(),
                                tab,
                                query,
                                pack,
                            },
                        );
                    }
                }
            });
        });
    }
    {
        let ms_state = state.clone();
        let ms_active = active.clone();
        let ms_ui = ui.as_weak();
        let ms_handle = runtime.handle().clone();
        ui.on_save_media_settings(move || {
            let Some(ui) = ms_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&ms_active) else {
                return;
            };
            let photo_quality = ui.get_ms_photo_quality().to_string();
            let video_quality = ui.get_ms_video_quality().to_string();
            let auto_download = ui.get_ms_auto_download();
            let photos = ui.get_ms_photos();
            let videos = ui.get_ms_videos();
            let audio = ui.get_ms_audio();
            let documents = ui.get_ms_documents();
            let allow_metered = ui.get_ms_allow_metered();
            let max_bytes = i64::from(ui.get_ms_max_bytes());
            let state2 = ms_state.clone();
            let ui2 = ms_ui.clone();
            ms_handle.spawn(async move {
                let current = rustgram::telegram::media_store::get_media_settings(
                    native_host::State::new(&state2),
                    account.clone(),
                )
                .await
                .unwrap_or_default();
                let settings = rustgram::telegram::media_store::MediaSettings {
                    photo_quality,
                    video_quality,
                    auto_download,
                    photos,
                    videos,
                    audio,
                    documents,
                    max_auto_download_bytes: max_bytes,
                    allow_metered,
                    emoji_style: current.emoji_style,
                    emoji_size: current.emoji_size,
                };
                let result = rustgram::telegram::media_store::set_media_settings(
                    native_host::State::new(&state2),
                    account,
                    settings,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => ui.set_notice("Media settings saved.".into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let cm_state = state.clone();
        let cm_active = active.clone();
        let cm_ui = ui.as_weak();
        let cm_handle = runtime.handle().clone();
        ui.on_clear_media_cache(move || {
            let Some(account) = current_account(&cm_active) else {
                return;
            };
            let state2 = cm_state.clone();
            let ui2 = cm_ui.clone();
            cm_handle.spawn(async move {
                let result = rustgram::telegram::media_store::clear_media_cache(
                    native_host::State::new(&state2),
                    account.clone(),
                )
                .await;
                let usage = rustgram::telegram::media_store::media_cache_usage(
                    native_host::State::new(&state2),
                    account,
                )
                .await
                .ok();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(cleared) => {
                            ui.set_notice(
                                format!(
                                    "Cleared {} of media cache ({} files).",
                                    fmt_bytes(cleared.bytes),
                                    cleared.files
                                )
                                .into(),
                            );
                            if let Some(usage) = usage {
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
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let wp_state = state.clone();
        let wp_active = active.clone();
        let wp_ui = ui.as_weak();
        let wp_handle = runtime.handle().clone();
        ui.on_set_wallpaper(move || {
            let Some(token) = current_token(&wp_active) else {
                return;
            };
            let asset = {
                let Ok(active_ref) = wp_active.lock() else {
                    return;
                };
                active_ref.viewer_asset.clone()
            };
            let Some(asset) = asset else {
                if let Some(ui) = wp_ui.upgrade() {
                    ui.set_error("Open a photo first, then set it as wallpaper.".into());
                }
                return;
            };
            let state2 = wp_state.clone();
            let active2 = wp_active.clone();
            let ui2 = wp_ui.clone();
            wp_handle.spawn(async move {
                let result = rustgram::telegram::media_store::set_chat_wallpaper(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    Some(asset),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if current_token(&active2).as_ref() != Some(&token) {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            let image = ui.get_viewer_image();
                            ui.set_chat_wallpaper_image(image);
                            ui.set_chat_wallpaper_set(true);
                            ui.set_notice("Wallpaper set for this chat.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let cw_state = state.clone();
        let cw_active = active.clone();
        let cw_ui = ui.as_weak();
        let cw_handle = runtime.handle().clone();
        ui.on_clear_wallpaper(move || {
            let Some(token) = current_token(&cw_active) else {
                return;
            };
            let state2 = cw_state.clone();
            let ui2 = cw_ui.clone();
            cw_handle.spawn(async move {
                let result = rustgram::telegram::media_store::set_chat_wallpaper(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    None,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_chat_wallpaper_set(false);
                            ui.set_notice("Custom wallpaper cleared.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- Contacts/profiles, security (2FA/sessions/QR), appearance extras. ---
    {
        let lc_state = state.clone();
        let lc_active = active.clone();
        let lc_ui = ui.as_weak();
        let lc_handle = runtime.handle().clone();
        ui.on_load_contacts(move || {
            spawn_load_contacts_and_blocked(
                &lc_handle,
                lc_state.clone(),
                lc_active.clone(),
                lc_ui.clone(),
            );
        });
    }
    {
        let lb_state = state.clone();
        let lb_active = active.clone();
        let lb_ui = ui.as_weak();
        let lb_handle = runtime.handle().clone();
        ui.on_load_blocked(move || {
            spawn_load_contacts_and_blocked(
                &lb_handle,
                lb_state.clone(),
                lb_active.clone(),
                lb_ui.clone(),
            );
        });
    }
    {
        let prof_state = state.clone();
        let prof_active = active.clone();
        let prof_ui = ui.as_weak();
        let prof_handle = runtime.handle().clone();
        ui.on_open_contact_profile(move |user_id| {
            let Some(account) = current_account(&prof_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = prof_state.clone();
            let ui2 = prof_ui.clone();
            prof_handle.spawn(async move {
                let result = rustgram::telegram::contacts::get_user_profile(
                    native_host::State::new(&state2),
                    account.clone(),
                    user_id.clone(),
                )
                .await;
                let thumb = match &result {
                    Ok(profile) => match &profile.photo {
                        Some(asset) => {
                            let bytes = rustgram::telegram::media_store::read_media_chunk(
                                native_host::State::new(&state2),
                                account.clone(),
                                asset.id.clone(),
                                0,
                                8 * 1024 * 1024,
                            )
                            .await
                            .ok();
                            bytes.and_then(|bytes| decode_image(&bytes, "photo", 360))
                        }
                        None => None,
                    },
                    Err(_) => None,
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profile) => {
                            ui.set_view_user_id(profile.user.id.clone().into());
                            ui.set_view_name(profile.user.display_name.clone().into());
                            ui.set_view_username(
                                profile.user.username.clone().unwrap_or_default().into(),
                            );
                            ui.set_view_phone(
                                profile.user.phone.clone().unwrap_or_default().into(),
                            );
                            ui.set_view_bio(profile.bio.clone().unwrap_or_default().into());
                            ui.set_view_common(
                                profile
                                    .common_chats_count
                                    .map(|count| format!("{count} chats in common"))
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_view_blocked(profile.user.is_blocked);
                            ui.set_view_is_contact(profile.user.is_contact);
                            match thumb {
                                Some(thumb) => {
                                    ui.set_view_photo_image(thumb_to_image(&thumb));
                                    ui.set_view_has_photo(true);
                                }
                                None => ui.set_view_has_photo(false),
                            }
                            ui.set_profile_open(true);
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let bc_state = state.clone();
        let bc_active = active.clone();
        let bc_ui = ui.as_weak();
        let bc_handle = runtime.handle().clone();
        ui.on_block_contact(move |user_id| {
            let Some(account) = current_account(&bc_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = bc_state.clone();
            let ui2 = bc_ui.clone();
            let bc_active2 = bc_active.clone();
            bc_handle.spawn(async move {
                let result = rustgram::telegram::contacts::block_user(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_view_blocked(true);
                                ui.set_notice("User blocked.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        bc_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let ub_state = state.clone();
        let ub_active = active.clone();
        let ub_ui = ui.as_weak();
        let ub_handle = runtime.handle().clone();
        ui.on_unblock_contact(move |user_id| {
            let Some(account) = current_account(&ub_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = ub_state.clone();
            let ui2 = ub_ui.clone();
            let ub_active2 = ub_active.clone();
            ub_handle.spawn(async move {
                let result = rustgram::telegram::contacts::unblock_user(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_view_blocked(false);
                                ui.set_notice("User unblocked.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        ub_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let rp_state = state.clone();
        let rp_active = active.clone();
        let rp_ui = ui.as_weak();
        let rp_handle = runtime.handle().clone();
        ui.on_report_contact(move |user_id| {
            let Some(account) = current_account(&rp_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = rp_state.clone();
            let ui2 = rp_ui.clone();
            rp_handle.spawn(async move {
                let result = rustgram::telegram::contacts::report_user(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                    "spam".into(),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => ui.set_notice("Reported as spam.".into()),
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let dc_state = state.clone();
        let dc_active = active.clone();
        let dc_ui = ui.as_weak();
        let dc_handle = runtime.handle().clone();
        ui.on_delete_contact(move |user_id| {
            let Some(account) = current_account(&dc_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = dc_state.clone();
            let ui2 = dc_ui.clone();
            let dc_active2 = dc_active.clone();
            dc_handle.spawn(async move {
                let result = rustgram::telegram::contacts::delete_contacts(
                    native_host::State::new(&state2),
                    account,
                    vec![user_id],
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_profile_open(false);
                                ui.set_notice("Contact deleted.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        dc_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let ac_state = state.clone();
        let ac_active = active.clone();
        let ac_ui = ui.as_weak();
        let ac_handle = runtime.handle().clone();
        ui.on_add_contact(move || {
            let Some(ui) = ac_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&ac_active) else {
                return;
            };
            let user_id = ui.get_ac_user_id().trim().to_string();
            let first = ui.get_ac_first().trim().to_string();
            let last = ui.get_ac_last().trim().to_string();
            let phone_raw = ui.get_ac_phone().trim().to_string();
            let phone = if phone_raw.is_empty() {
                None
            } else {
                Some(phone_raw)
            };
            let share = ui.get_ac_share_phone();
            if user_id.is_empty() || first.is_empty() {
                ui.set_error("Enter a user ID and first name.".into());
                return;
            }
            let state2 = ac_state.clone();
            let ui2 = ac_ui.clone();
            let ac_active2 = ac_active.clone();
            ac_handle.spawn(async move {
                let result = rustgram::telegram::contacts::add_contact(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                    first,
                    last,
                    phone,
                    share,
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_ac_user_id("".into());
                                ui.set_ac_first("".into());
                                ui.set_ac_last("".into());
                                ui.set_ac_phone("".into());
                                ui.set_notice("Contact added.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        ac_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let ic_state = state.clone();
        let ic_active = active.clone();
        let ic_ui = ui.as_weak();
        let ic_handle = runtime.handle().clone();
        ui.on_import_contact(move || {
            let Some(ui) = ic_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&ic_active) else {
                return;
            };
            let phone = ui.get_ic_phone().trim().to_string();
            let first = ui.get_ic_first().trim().to_string();
            let last = ui.get_ic_last().trim().to_string();
            if phone.is_empty() || first.is_empty() {
                ui.set_error("Enter a phone number and first name.".into());
                return;
            }
            let state2 = ic_state.clone();
            let ui2 = ic_ui.clone();
            let ic_active2 = ic_active.clone();
            ic_handle.spawn(async move {
                let result = rustgram::telegram::contacts::import_phone_contacts(
                    native_host::State::new(&state2),
                    account,
                    vec![rustgram::telegram::contacts::ImportContact {
                        phone,
                        first_name: first,
                        last_name: last,
                    }],
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_ic_phone("".into());
                                ui.set_ic_first("".into());
                                ui.set_ic_last("".into());
                                ui.set_notice("Contact imported.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        ic_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.handle().clone();
        let apply_status =
            move |ui: &AppWindow, status: &rustgram::telegram::security::TwoFactorStatus| {
                ui.set_sec_2fa_enabled(status.enabled);
                ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                ui.set_sec_email_pattern(
                    status
                        .email_unconfirmed_pattern
                        .clone()
                        .unwrap_or_default()
                        .into(),
                );
            };
        let _ = &apply_status;
        ui.on_sec_enable(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let password = ui.get_sec_new_password().to_string();
            let hint_raw = ui.get_sec_new_hint().trim().to_string();
            let email_raw = ui.get_sec_new_email().trim().to_string();
            if password.is_empty() {
                ui.set_error("Enter a two-step password.".into());
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::EnableTwoFactorRequest {
                    password: SecretString::new(password),
                    hint: if hint_raw.is_empty() {
                        None
                    } else {
                        Some(hint_raw)
                    },
                    email: if email_raw.is_empty() {
                        None
                    } else {
                        Some(email_raw)
                    },
                };
                let result = state2.enable_two_factor(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_2fa_enabled(status.enabled);
                            ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_new_password("".into());
                            ui.set_sec_new_hint("".into());
                            ui.set_sec_new_email("".into());
                            ui.set_notice("Two-step verification enabled.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.handle().clone();
        ui.on_sec_change(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let current = ui.get_sec_change_current().to_string();
            let new_password = ui.get_sec_change_new().to_string();
            let hint_raw = ui.get_sec_change_hint().trim().to_string();
            if current.is_empty() || new_password.is_empty() {
                ui.set_error("Enter the current and new passwords.".into());
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::ChangeTwoFactorRequest {
                    current_password: SecretString::new(current),
                    new_password: SecretString::new(new_password),
                    hint: if hint_raw.is_empty() {
                        None
                    } else {
                        Some(hint_raw)
                    },
                };
                let result = state2.change_two_factor(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_2fa_enabled(status.enabled);
                            ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_change_current("".into());
                            ui.set_sec_change_new("".into());
                            ui.set_sec_change_hint("".into());
                            ui.set_notice("Two-step password changed.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.handle().clone();
        ui.on_sec_disable(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let password = ui.get_sec_disable_password().to_string();
            if password.is_empty() {
                ui.set_error("Enter your current password.".into());
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::DisableTwoFactorRequest {
                    password: SecretString::new(password),
                };
                let result = state2.disable_two_factor(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_2fa_enabled(status.enabled);
                            ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_disable_password("".into());
                            ui.set_notice("Two-step verification disabled.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.handle().clone();
        ui.on_sec_confirm_email(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let code = ui.get_sec_email_code().trim().to_string();
            if code.is_empty() {
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::ConfirmTwoFactorEmailRequest {
                    code: SecretString::new(code),
                };
                let result = state2.confirm_two_factor_email(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_email_code("".into());
                            ui.set_notice("Recovery email confirmed.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let st_state = state.clone();
        let st_active = active.clone();
        let st_ui = ui.as_weak();
        let st_handle = runtime.handle().clone();
        ui.on_sec_terminate(move |session_id| {
            let Some(account) = current_account(&st_active) else {
                return;
            };
            let session_id = session_id.to_string();
            let state2 = st_state.clone();
            let ui2 = st_ui.clone();
            let handle2 = st_handle.clone();
            st_handle.spawn(async move {
                let result = state2.terminate_active_session(&account, &session_id).await;
                let sessions = if result.is_ok() {
                    state2.list_active_sessions(&account).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_notice("Session terminated.".into());
                            if let Some(sessions) = sessions {
                                ui.set_session_rows(ModelRc::new(VecModel::from(session_rows(
                                    &sessions,
                                ))));
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
                let _ = handle2;
            });
        });
    }
    {
        let st_state = state.clone();
        let st_active = active.clone();
        let st_ui = ui.as_weak();
        let st_handle = runtime.handle().clone();
        ui.on_sec_terminate_others(move || {
            let Some(account) = current_account(&st_active) else {
                return;
            };
            let state2 = st_state.clone();
            let ui2 = st_ui.clone();
            st_handle.spawn(async move {
                let result = state2.terminate_other_sessions(&account).await;
                let sessions = if result.is_ok() {
                    state2.list_active_sessions(&account).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_notice("Other sessions terminated.".into());
                            if let Some(sessions) = sessions {
                                ui.set_session_rows(ModelRc::new(VecModel::from(session_rows(
                                    &sessions,
                                ))));
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let qr_state = state.clone();
        let qr_host = host.clone();
        let qr_ui = ui.as_weak();
        let qr_handle = runtime.handle().clone();
        ui.on_qr_start(move || {
            let state2 = qr_state.clone();
            let host2 = qr_host.clone();
            let ui2 = qr_ui.clone();
            qr_handle.spawn(async move {
                let result = state2.start_qr_login(&host2).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(info) => {
                            ui.set_qr_open(true);
                            if let Some(image) = qr_image(&info.url) {
                                ui.set_qr_image(image);
                            }
                            ui.set_qr_status(
                                format!("Waiting for scan… code expires in {}s.", info.expires)
                                    .into(),
                            );
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let qr_state = state.clone();
        let qr_ui = ui.as_weak();
        let qr_handle = runtime.handle().clone();
        ui.on_qr_cancel(move || {
            let state2 = qr_state.clone();
            let ui2 = qr_ui.clone();
            qr_handle.spawn(async move {
                let _ = state2.cancel_qr_login().await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        ui.set_qr_open(false);
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_font_scale(move |scale| {
            if !(80..=140).contains(&scale) {
                return;
            }
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.font_scale = i64::from(scale),
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_ui_font(move |font| {
            let font = font.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.ui_font = font,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_density(move |density| {
            let density = density.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.sidebar_density = density,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_check_style(move |style| {
            let style = style.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.check_style = style,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_show_counter(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.show_chat_counter = value,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_reduced_motion(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.reduced_motion = value,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_high_contrast(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.high_contrast = value,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_chat_sort(move |sort| {
            let sort = sort.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.chat_sort = sort,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_hidden_tab(move |name, hidden| {
            let name = name.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| {
                    settings.hidden_tabs.retain(|tab| tab != &name);
                    if hidden {
                        settings.hidden_tabs.push(name);
                    }
                },
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_handle = runtime.handle().clone();
        ui.on_export_appearance(move || {
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            ap_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Export RustGram settings backup")
                        .add_filter("RustGram settings backup", &["rustgram"])
                        .set_file_name("rustgram-settings.rustgram")
                        .save_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let result = store.export(&path).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => ui.set_notice("Settings backup exported.".into()),
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_import_appearance(move || {
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            let active2 = ap_active.clone();
            let chats2 = ap_chats.clone();
            ap_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Import RustGram settings backup")
                        .add_filter("RustGram settings backup", &["rustgram"])
                        .pick_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let result = store.import(&path).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(applied) => {
                            apply_appearance(&ui, &applied);
                            if let Ok(mut state_ref) = chats2.lock() {
                                state_ref.sort = applied.chat_sort.clone();
                            }
                            set_folders_model(&ui, &chats2);
                            refresh_visible(&ui, &active2, &chats2);
                            ui.set_notice("Settings backup imported.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_handle = runtime.handle().clone();
        ui.on_export_theme_link(move || {
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            ap_handle.spawn(async move {
                let result =
                    local_data::appearance::export_theme_link(native_host::State::new(&store))
                        .await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(link) => {
                                copy_to_clipboard(link.clone());
                                ui.set_theme_link_text(link.into());
                                ui.set_notice("Theme link created and copied.".into());
                            }
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_import_theme_link(move || {
            let Some(ui) = ap_ui.upgrade() else {
                return;
            };
            let link = ui.get_theme_link_text().trim().to_string();
            if link.is_empty() {
                return;
            }
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            let active2 = ap_active.clone();
            let chats2 = ap_chats.clone();
            ap_handle.spawn(async move {
                let result = local_data::appearance::import_theme_link(
                    native_host::State::new(&store),
                    link,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(applied) => {
                            apply_appearance(&ui, &applied);
                            if let Ok(mut state_ref) = chats2.lock() {
                                state_ref.sort = applied.chat_sort.clone();
                            }
                            set_folders_model(&ui, &chats2);
                            refresh_visible(&ui, &active2, &chats2);
                            ui.set_notice("Theme link applied.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- Rich message media actions: links, poll editing, checklists. ---
    ui.on_open_external(move |url| {
        open_url_external(url.to_string());
    });
    {
        let add_ui = ui.as_weak();
        ui.on_start_poll_add(move |message_id| {
            if let Some(ui) = add_ui.upgrade() {
                ui.set_poll_add_for(message_id);
                ui.set_poll_add_text("".into());
            }
        });
    }
    {
        let pa_state = state.clone();
        let pa_host = host.clone();
        let pa_active = active.clone();
        let pa_ui = ui.as_weak();
        let pa_handle = runtime.handle().clone();
        ui.on_poll_add_submit(move || {
            let Some(token) = current_token(&pa_active) else {
                return;
            };
            let Some(ui) = pa_ui.upgrade() else {
                return;
            };
            let message_id = ui.get_poll_add_for();
            let text = ui.get_poll_add_text().trim().to_string();
            if message_id <= 0 || text.is_empty() {
                return;
            }
            let oldest = {
                pa_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = pa_state.clone();
            let host2 = pa_host.clone();
            let active2 = pa_active.clone();
            let ui2 = pa_ui.clone();
            pa_handle.spawn(async move {
                let result = state2
                    .add_poll_option(&token.account, &token.chat, message_id, &text, &host2)
                    .await;
                let page = if result.is_ok() {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(_) => {
                            ui.set_poll_add_for(-1);
                            ui.set_poll_add_text("".into());
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sp_state = state.clone();
        let sp_host = host.clone();
        let sp_active = active.clone();
        let sp_ui = ui.as_weak();
        let sp_handle = runtime.handle().clone();
        ui.on_stop_poll(move |message_id| {
            let Some(token) = current_token(&sp_active) else {
                return;
            };
            let oldest = {
                sp_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = sp_state.clone();
            let host2 = sp_host.clone();
            let active2 = sp_active.clone();
            let ui2 = sp_ui.clone();
            sp_handle.spawn(async move {
                let result = state2
                    .stop_poll(&token.account, &token.chat, message_id, &host2)
                    .await;
                let page = if result.is_ok() {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(_) => {
                            ui.set_notice("Poll stopped.".into());
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let up_state = state.clone();
        let up_host = host.clone();
        let up_active = active.clone();
        let up_ui = ui.as_weak();
        let up_handle = runtime.handle().clone();
        ui.on_unlock_paid(move |message_id| {
            let Some(token) = current_token(&up_active) else {
                return;
            };
            let Some(ui) = up_ui.upgrade() else {
                return;
            };
            if ui.get_busy() {
                return;
            }
            if ui.get_paid_confirm_id() != message_id {
                ui.set_paid_confirm_id(message_id);
                ui.set_notice("Tap Unlock again to spend Stars on this paid media.".into());
                return;
            }
            ui.set_paid_confirm_id(-1);
            let oldest = {
                up_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = up_state.clone();
            let host2 = up_host.clone();
            let active2 = up_active.clone();
            let ui2 = up_ui.clone();
            ui.set_busy(true);
            up_handle.spawn(async move {
                let result = state2
                    .unlock_paid_media(&token.account, &token.chat, message_id, &host2)
                    .await;
                let page = if result.is_ok() {
                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    ui.set_busy(false);
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            ui.set_notice("Paid media unlocked.".into());
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let tt_state = state.clone();
        let tt_host = host.clone();
        let tt_active = active.clone();
        let tt_ui = ui.as_weak();
        let tt_handle = runtime.handle().clone();
        ui.on_toggle_task(move |message_id, task_id, done| {
            let Some(token) = current_token(&tt_active) else {
                return;
            };
            let Some(ui) = tt_ui.upgrade() else {
                return;
            };
            if ui.get_busy() {
                return;
            }
            let oldest = {
                tt_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = tt_state.clone();
            let host2 = tt_host.clone();
            let active2 = tt_active.clone();
            let ui2 = tt_ui.clone();
            tt_handle.spawn(async move {
                let result = state2
                    .toggle_checklist_task(
                        &token.account,
                        &token.chat,
                        message_id,
                        task_id,
                        done,
                        &host2,
                    )
                    .await;
                let page = if result.is_ok() {
                    // Give the sync updates a moment to land in the cache.
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let cl_state = state.clone();
        let cl_host = host.clone();
        let cl_active = active.clone();
        let cl_ui = ui.as_weak();
        let cl_handle = runtime.handle().clone();
        ui.on_send_checklist_msg(move || {
            let Some(token) = current_token(&cl_active) else {
                return;
            };
            let Some(ui) = cl_ui.upgrade() else {
                return;
            };
            let title = ui.get_checklist_title().trim().to_string();
            let tasks: Vec<String> = ui
                .get_checklist_tasks_text()
                .split([';', '\n'])
                .map(|task| task.trim().to_string())
                .filter(|task| !task.is_empty())
                .collect();
            let others_add = ui.get_checklist_others_add();
            let others_mark = ui.get_checklist_others_mark();
            if title.is_empty() || tasks.is_empty() {
                ui.set_error("A checklist needs a title and at least one task.".into());
                return;
            }
            let oldest = {
                cl_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = cl_state.clone();
            let host2 = cl_host.clone();
            let active2 = cl_active.clone();
            let ui2 = cl_ui.clone();
            cl_handle.spawn(async move {
                let result = state2
                    .send_checklist(
                        &token.account,
                        &token.chat,
                        rustgram::telegram::messaging::SendChecklistRequest {
                            title,
                            tasks,
                            others_can_add: others_add,
                            others_can_mark: others_mark,
                        },
                        &host2,
                    )
                    .await;
                let page = if result.is_ok() {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(_) => {
                            ui.set_checklist_open(false);
                            ui.set_checklist_title("".into());
                            ui.set_checklist_tasks_text("".into());
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }

    // --- Message effects, profile photo, crop-send, notification toggle. ---
    {
        let fx_state = state.clone();
        let fx_host = host.clone();
        let fx_active = active.clone();
        let fx_ui = ui.as_weak();
        let fx_handle = runtime.handle().clone();
        let fx_list = effects_list.clone();
        ui.on_load_effects(move || {
            let Some(account) = current_account(&fx_active) else {
                return;
            };
            let state2 = fx_state.clone();
            let host2 = fx_host.clone();
            let ui2 = fx_ui.clone();
            let list2 = fx_list.clone();
            fx_handle.spawn(async move {
                let result = state2.list_message_effects(&account, &host2).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(effects) => {
                            let stored: Vec<(i64, String)> = effects
                                .iter()
                                .map(|effect| (effect.id, effect.emoji.clone()))
                                .collect();
                            let rows: Vec<EffectRow> = effects
                                .iter()
                                .enumerate()
                                .map(|(index, effect)| EffectRow {
                                    index: index as i32,
                                    emoji: effect.emoji.clone().into(),
                                    premium: effect.is_premium,
                                })
                                .collect();
                            if let Ok(mut list_ref) = list2.lock() {
                                *list_ref = stored;
                            }
                            ui.set_effect_rows(ModelRc::new(VecModel::from(rows)));
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let pp_state = state.clone();
        let pp_active = active.clone();
        let pp_ui = ui.as_weak();
        let pp_handle = runtime.handle().clone();
        ui.on_change_profile_photo(move || {
            let Some(account) = current_account(&pp_active) else {
                return;
            };
            let state2 = pp_state.clone();
            let ui2 = pp_ui.clone();
            pp_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Choose a profile photo")
                        .add_filter("Images", &["jpg", "jpeg", "png", "webp"])
                        .pick_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let result = rustgram::telegram::contacts::set_my_photo(
                    native_host::State::new(&state2),
                    account,
                    path.to_string_lossy().into_owned(),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profile) => {
                            ui.set_profile_name(profile.user.display_name.clone().into());
                            ui.set_profile_username(
                                profile.user.username.clone().unwrap_or_default().into(),
                            );
                            ui.set_profile_bio(profile.bio.clone().unwrap_or_default().into());
                            ui.set_notice("Profile photo updated.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let rp_state = state.clone();
        let rp_active = active.clone();
        let rp_ui = ui.as_weak();
        let rp_handle = runtime.handle().clone();
        ui.on_remove_profile_photo(move || {
            let Some(account) = current_account(&rp_active) else {
                return;
            };
            let state2 = rp_state.clone();
            let ui2 = rp_ui.clone();
            rp_handle.spawn(async move {
                let result = rustgram::telegram::contacts::remove_my_photo(
                    native_host::State::new(&state2),
                    account,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profile) => {
                            ui.set_profile_name(profile.user.display_name.clone().into());
                            ui.set_profile_username(
                                profile.user.username.clone().unwrap_or_default().into(),
                            );
                            ui.set_profile_bio(profile.bio.clone().unwrap_or_default().into());
                            ui.set_notice("Profile photo removed.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.handle().clone();
        ui.on_apply_notifications(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.desktop_notifications = value,
            );
        });
    }
    {
        let crop_state = state.clone();
        let crop_active = active.clone();
        let crop_ui = ui.as_weak();
        let crop_handle = runtime.handle().clone();
        let crop_dir = playback_dir.clone();
        ui.on_crop_send_photo(move || {
            let Some(token) = current_token(&crop_active) else {
                return;
            };
            let Some(ui) = crop_ui.upgrade() else {
                return;
            };
            if ui.get_busy() {
                ui.set_notice("Wait for the current send to finish.".into());
                return;
            }
            let (message_id, has_asset) = {
                let Ok(active_ref) = crop_active.lock() else {
                    return;
                };
                (
                    active_ref.viewer_ids.get(active_ref.viewer_pos).copied(),
                    active_ref.viewer_asset.is_some(),
                )
            };
            let Some(message_id) = message_id else {
                return;
            };
            if !has_asset {
                ui.set_error("Open a photo first, then crop and send it.".into());
                return;
            }
            let state2 = crop_state.clone();
            let active2 = crop_active.clone();
            let ui2 = crop_ui.clone();
            let dir2 = crop_dir.clone();
            crop_handle.spawn(async move {
                let prepared: Result<Vec<u8>, String> = async {
                    let (path, _asset, _media) = ensure_playback_file(
                        &state2,
                        &token.account,
                        &token.chat,
                        message_id,
                        &dir2,
                    )
                    .await?;
                    let bytes = tokio::fs::read(&path)
                        .await
                        .map_err(|error| format!("Could not read the photo: {error}"))?;
                    let jpeg = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
                        let image = image::load_from_memory(&bytes).ok()?;
                        let size = image.width().min(image.height());
                        if size == 0 {
                            return None;
                        }
                        let cropped = image.crop_imm(
                            (image.width() - size) / 2,
                            (image.height() - size) / 2,
                            size,
                            size,
                        );
                        let mut out = Vec::new();
                        cropped
                            .write_to(
                                &mut std::io::Cursor::new(&mut out),
                                image::ImageFormat::Jpeg,
                            )
                            .ok()?;
                        Some(out)
                    })
                    .await
                    .ok()
                    .flatten();
                    jpeg.ok_or_else(|| "Could not decode this photo.".to_owned())
                }
                .await;
                let staged = match prepared {
                    Ok(jpeg) => {
                        let quality = rustgram::telegram::media_store::get_media_settings(
                            native_host::State::new(&state2),
                            token.account.clone(),
                        )
                        .await
                        .map(|settings| settings.photo_quality)
                        .unwrap_or_else(|_| "high".to_owned());
                        Some(
                            rustgram::telegram::media_store::stage_media_bytes(
                                native_host::State::new(&state2),
                                token.account.clone(),
                                "photo.jpg".into(),
                                "image/jpeg".into(),
                                "photo".into(),
                                quality,
                                jpeg,
                            )
                            .await,
                        )
                    }
                    Err(_) => None,
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match staged {
                        Some(Ok(asset)) => {
                            if let Ok(mut active_ref) = active2.lock() {
                                active_ref.attachments = vec![(
                                    asset.id.clone(),
                                    asset.name.clone(),
                                    asset.kind.clone(),
                                )];
                                set_attachment_ui(&ui, &active_ref.attachments);
                            }
                            ui.set_viewer_open(false);
                            let draft = ui.get_draft().to_string();
                            ui.invoke_send_message(draft.into());
                        }
                        Some(Err(error)) => ui.set_error(error.into()),
                        None => ui.set_error("Could not decode this photo.".into()),
                    }
                });
            });
        });
    }

    // --- Stories: tray, viewer, upload. Voice recording. ---
    {
        let st_state = state.clone();
        let st_active = active.clone();
        let st_ui = ui.as_weak();
        let st_handle = runtime.handle().clone();
        let st_dir = playback_dir.clone();
        ui.on_open_stories(move |chat_id| {
            let (account, generation) = {
                let Ok(mut active) = st_active.lock() else {
                    return;
                };
                let Some(account) = active.account.clone() else {
                    return;
                };
                (account, active.next_story_request())
            };
            let chat_id = chat_id.to_string();
            let title = st_ui
                .upgrade()
                .and_then(|ui| {
                    let groups = ui.get_story_groups();
                    (0..groups.row_count()).find_map(|i| {
                        groups.row_data(i).and_then(|group| {
                            if group.chat_id.as_str() == chat_id.as_str() {
                                Some(group.title.to_string())
                            } else {
                                None
                            }
                        })
                    })
                })
                .unwrap_or_else(|| chat_id.clone());
            let state2 = st_state.clone();
            let active2 = st_active.clone();
            let ui2 = st_ui.clone();
            let handle2 = st_handle.clone();
            let dir2 = st_dir.clone();
            st_handle.spawn(async move {
                match state2.chat_stories(&account, &chat_id).await {
                    Ok(items) => {
                        {
                            let Ok(mut active_ref) = active2.lock() else {
                                return;
                            };
                            if active_ref.account.as_deref() != Some(account.as_str())
                                || active_ref.story_generation != generation
                            {
                                return;
                            }
                            active_ref.story_ids = items.iter().map(|item| item.story_id).collect();
                            active_ref.story_items = items;
                            active_ref.story_chat = Some(chat_id.clone());
                            active_ref.story_title = title;
                            active_ref.story_pos = 0;
                        }
                        spawn_show_story(&handle2, state2, active2, ui2, dir2, generation);
                    }
                    Err(error) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if !active2
                                .lock()
                                .is_ok_and(|a| a.story_generation == generation)
                            {
                                return;
                            }
                            if let Some(ui) = ui2.upgrade() {
                                ui.set_error(error.message.into());
                            }
                        });
                    }
                }
            });
        });
    }
    {
        let sn_active = active.clone();
        let sn_state = state.clone();
        let sn_ui = ui.as_weak();
        let sn_handle = runtime.handle().clone();
        let sn_dir = playback_dir.clone();
        ui.on_story_next(move || {
            let moved = {
                let Ok(mut active_ref) = sn_active.lock() else {
                    return;
                };
                if active_ref.story_pos + 1 < active_ref.story_ids.len() {
                    active_ref.story_pos += 1;
                    Some(active_ref.next_story_request())
                } else {
                    None
                }
            };
            if let Some(generation) = moved {
                if let Some(ui) = sn_ui.upgrade() {
                    ui.set_story_loading(true);
                }
                spawn_show_story(
                    &sn_handle,
                    sn_state.clone(),
                    sn_active.clone(),
                    sn_ui.clone(),
                    sn_dir.clone(),
                    generation,
                );
            }
        });
    }
    {
        let sp_state2 = state.clone();
        let sp_active = active.clone();
        let sp_ui = ui.as_weak();
        let sp_handle = runtime.handle().clone();
        let sp_dir = playback_dir.clone();
        ui.on_story_prev(move || {
            let moved = {
                let Ok(mut active_ref) = sp_active.lock() else {
                    return;
                };
                if active_ref.story_pos > 0 {
                    active_ref.story_pos -= 1;
                    Some(active_ref.next_story_request())
                } else {
                    None
                }
            };
            if let Some(generation) = moved {
                if let Some(ui) = sp_ui.upgrade() {
                    ui.set_story_loading(true);
                }
                spawn_show_story(
                    &sp_handle,
                    sp_state2.clone(),
                    sp_active.clone(),
                    sp_ui.clone(),
                    sp_dir.clone(),
                    generation,
                );
            }
        });
    }
    {
        let sc_active = active.clone();
        let sc_ui = ui.as_weak();
        ui.on_story_close(move || {
            if let Ok(mut active_ref) = sc_active.lock() {
                active_ref.next_story_request();
                active_ref.story_chat = None;
                if let Some(mut session) = active_ref.story_video.take() {
                    stop_story_video(&mut session);
                }
            }
            if let Some(ui) = sc_ui.upgrade() {
                ui.set_story_is_video(false);
                ui.set_story_open(false);
            }
        });
    }
    {
        let stv_active = active.clone();
        let stv_ui = ui.as_weak();
        ui.on_story_video_tick(move || {
            let Some(ui) = stv_ui.upgrade() else {
                return;
            };
            let Ok(mut active_ref) = stv_active.lock() else {
                return;
            };
            let Some(session) = active_ref.story_video.as_mut() else {
                return;
            };
            let (width, height) = (session.width, session.height);
            let mut latest: Option<Vec<u8>> = None;
            let mut ended = session.ended;
            if let Some(rx) = session.rx.as_ref() {
                loop {
                    match rx.try_recv() {
                        Ok(frame) => latest = Some(frame),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            ended = true;
                            break;
                        }
                    }
                }
            }
            if let Some(frame) = &latest {
                session.frames_shown += 1;
                ui.set_story_image(rgb_to_image(frame, width, height));
            }
            if ended {
                session.ended = true;
                if let Some(mut session) = active_ref.story_video.take() {
                    stop_story_video(&mut session);
                }
                ui.set_story_is_video(false);
            }
        });
    }
    {
        let mc_active = active.clone();
        let mc_ui = ui.as_weak();
        ui.on_miniapp_close(move || {
            close_miniapp_webview();
            if let Ok(mut active_ref) = mc_active.lock() {
                active_ref.miniapp_query = None;
                active_ref.miniapp_bot = 0;
                active_ref.miniapp_prolonged_at = None;
            }
            if let Some(ui) = mc_ui.upgrade() {
                ui.set_miniapp_open(false);
                ui.set_miniapp_url("".into());
            }
        });
    }
    {
        let up_state = state.clone();
        let up_active = active.clone();
        let up_ui = ui.as_weak();
        let up_handle = runtime.handle().clone();
        ui.on_upload_story(move || {
            let Some(account) = current_account(&up_active) else {
                return;
            };
            let caption = up_ui
                .upgrade()
                .map(|ui| ui.get_draft().trim().to_string())
                .unwrap_or_default();
            let state2 = up_state.clone();
            let active2 = up_active.clone();
            let ui2 = up_ui.clone();
            let handle2 = up_handle.clone();
            up_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Choose a story photo or video")
                        .add_filter(
                            "Media",
                            &["jpg", "jpeg", "png", "webp", "mp4", "mov", "mkv"],
                        )
                        .pick_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let lower = path.to_string_lossy().to_ascii_lowercase();
                let is_video = [".mp4", ".mov", ".mkv", ".webm"]
                    .iter()
                    .any(|ext| lower.ends_with(ext));
                let duration = if is_video { probe_duration(&path) } else { 0.0 };
                let result = state2
                    .send_story(
                        &account,
                        &path.to_string_lossy(),
                        is_video,
                        duration,
                        &caption,
                    )
                    .await;
                let succeeded = result.is_ok();
                let shown_error = match &result {
                    Ok(_) => None,
                    Err(error) => Some(error.message.to_owned()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => ui.set_notice("Story posted.".into()),
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_stories(&handle2, state2, active2, reload_ui);
                }
            });
        });
    }
    {
        let rec_state = state.clone();
        let rec_host = host.clone();
        let rec_active = active.clone();
        let rec_ui = ui.as_weak();
        let rec_handle = runtime.handle().clone();
        let rec_dir = playback_dir.clone();
        let rec_shared = recorder.clone();
        ui.on_toggle_record(move || {
            let Some(token) = current_token(&rec_active) else {
                return;
            };
            let Some(ui) = rec_ui.upgrade() else {
                return;
            };
            let was_recording = rec_shared
                .lock()
                .map(|slot| slot.is_some())
                .unwrap_or(false);
            if was_recording {
                let rec = match rec_shared.lock() {
                    Ok(mut slot) => slot.take(),
                    Err(_) => None,
                };
                let Some(mut rec) = rec else {
                    return;
                };
                rec.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                ui.set_recording(false);
                let join_handle = rec.handle.take();
                let wav_path = rec.path.clone();
                let duration_secs = rec.started.elapsed().as_secs() as i32;
                let state2 = rec_state.clone();
                let host2 = rec_host.clone();
                let active2 = rec_active.clone();
                let ui2 = rec_ui.clone();
                let dir2 = rec_dir.clone();
                let rec_handle2 = rec_handle.clone();
                // Slint weak references can only be upgraded on this thread.
                let busy_at_stop = ui.get_busy();
                rec_handle.spawn(async move {
                    let wav = tokio::task::spawn_blocking(move || {
                        join_handle
                            .map(|handle| handle.join().ok().and_then(|result| result.ok()))
                            .unwrap_or_default()
                    })
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(wav_path);
                    let ogg_path = wav.with_extension("ogg");
                    let transcoded = {
                        let input = wav.clone();
                        let output = ogg_path.clone();
                        tokio::task::spawn_blocking(move || transcode_to_ogg(&input, &output))
                            .await
                            .ok()
                    };
                    let busy = busy_at_stop
                        || active2.lock().map_or(true, |active| {
                            active
                                .sending
                                .contains(&(token.account.clone(), token.chat.clone()))
                        });
                    enum VoiceOutcome {
                        Sent,
                        Staged(Result<rustgram::telegram::media_store::MediaAsset, String>),
                        Failed(String),
                    }
                    let outcome = match transcoded {
                        Some(Ok(())) => {
                            if busy {
                                VoiceOutcome::Staged(
                                    rustgram::telegram::media_store::stage_media(
                                        native_host::State::new(&state2),
                                        token.account.clone(),
                                        ogg_path.to_string_lossy().into_owned(),
                                        "audio".into(),
                                        "balanced".into(),
                                    )
                                    .await,
                                )
                            } else {
                                match state2
                                    .send_voice_note(
                                        &token.account,
                                        &token.chat,
                                        &ogg_path,
                                        duration_secs,
                                        &host2,
                                    )
                                    .await
                                {
                                    Ok(_) => VoiceOutcome::Sent,
                                    Err(error) => VoiceOutcome::Failed(error.message.to_owned()),
                                }
                            }
                        }
                        _ => VoiceOutcome::Failed("Could not encode the voice message.".to_owned()),
                    };
                    let _ = tokio::fs::remove_file(&wav).await;
                    let _ = tokio::fs::remove_file(&ogg_path).await;
                    let _ = dir2;
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = ui2.upgrade() else {
                            return;
                        };
                        if current_token(&active2).as_ref() != Some(&token) {
                            ui.set_notice("Voice message handled in the previous chat.".into());
                            return;
                        }
                        match outcome {
                            VoiceOutcome::Sent => {
                                ui.set_notice("Voice message sent.".into());
                                // Refresh history so the voice note appears.
                                let state3 = state2.clone();
                                let active3 = active2.clone();
                                let ui3 = ui.as_weak();
                                let token3 = token.clone();
                                rec_handle2.spawn(async move {
                                    let oldest = active3.lock().ok().and_then(|active_ref| {
                                        active_ref.history.messages.keys().next().copied()
                                    });
                                    let page = load_messages(
                                        &state3,
                                        &token3.account,
                                        &token3.chat,
                                        oldest,
                                    )
                                    .await
                                    .ok();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        let Some(ui) = ui3.upgrade() else {
                                            return;
                                        };
                                        let Ok(mut active_ref) = active3.lock() else {
                                            return;
                                        };
                                        if !active_ref.matches(&token3) {
                                            return;
                                        }
                                        if let Some(page) = page {
                                            apply_history(&ui, &mut active_ref, page, 0);
                                        }
                                    });
                                });
                            }
                            VoiceOutcome::Staged(Ok(asset)) => {
                                ui.set_notice(
                                    "Voice message staged — press Send when ready.".into(),
                                );
                                if let Ok(mut active_ref) = active2.lock() {
                                    active_ref.attachments.push((
                                        asset.id.clone(),
                                        asset.name.clone(),
                                        asset.kind.clone(),
                                    ));
                                    set_attachment_ui(&ui, &active_ref.attachments);
                                }
                            }
                            VoiceOutcome::Staged(Err(error)) => ui.set_error(error.into()),
                            VoiceOutcome::Failed(message) => ui.set_error(message.into()),
                        }
                    });
                });
                return;
            }
            if let Err(error) = std::fs::create_dir_all(&rec_dir) {
                ui.set_error(format!("Could not create the recording folder: {error}").into());
                return;
            }
            match start_recording(&rec_dir) {
                Ok(recording) => {
                    if let Ok(mut slot) = rec_shared.lock() {
                        *slot = Some(recording);
                    }
                    ui.set_recording(true);
                    ui.set_record_time_text("0:00".into());
                }
                Err(error) => ui.set_error(error.into()),
            }
        });
    }
    {
        let tick_rec = recorder.clone();
        let tick_ui = ui.as_weak();
        ui.on_record_tick(move || {
            let Some(ui) = tick_ui.upgrade() else {
                return;
            };
            let elapsed = tick_rec
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().map(|rec| rec.started.elapsed().as_secs_f64()))
                .unwrap_or(0.0);
            ui.set_record_time_text(fmt_time(elapsed).into());
        });
    }

    // --- Ghost completion: anti-recall toggle, per-chat exception, history. ---
    {
        let ar_state = state.clone();
        let ar_active = active.clone();
        let ar_ui = ui.as_weak();
        let ar_handle = runtime.handle().clone();
        ui.on_apply_anti_recall(move |value| {
            let Some(account) = current_account(&ar_active) else {
                return;
            };
            if let Some(ui) = ar_ui.upgrade() {
                ui.set_anti_recall(value);
            }
            let state2 = ar_state.clone();
            let ui2 = ar_ui.clone();
            ar_handle.spawn(async move {
                let result = state2.set_anti_recall(&account, value).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => ui.set_notice(if value {
                                "Deleted and edited messages will be kept locally.".into()
                            } else {
                                "Anti-recall off; deletions apply immediately.".into()
                            }),
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let gt_state = state.clone();
        let gt_active = active.clone();
        let gt_ui = ui.as_weak();
        let gt_handle = runtime.handle().clone();
        ui.on_toggle_ghost_chat(move || {
            let Some(token) = current_token(&gt_active) else {
                return;
            };
            let Some(ui) = gt_ui.upgrade() else {
                return;
            };
            let exempt = !ui.get_chat_ghost_exempt();
            let state2 = gt_state.clone();
            let ui2 = gt_ui.clone();
            gt_handle.spawn(async move {
                let result = state2
                    .set_chat_ghost_exempt(&token.account, &token.chat, exempt)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => {
                                ui.set_chat_ghost_exempt(exempt);
                                ui.set_notice(if exempt {
                                    "Ghost mode is off for this chat.".into()
                                } else {
                                    "Ghost mode applies to this chat again.".into()
                                });
                            }
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let hist_ui = ui.as_weak();
        let hist_active = active.clone();
        ui.on_show_edit_history(move || {
            if let Some(ui) = hist_ui.upgrade() {
                let message_id = ui.get_selected_message();
                let history = hist_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.get(&message_id).cloned())
                    .map(|message| message.edit_history)
                    .unwrap_or_default();
                if history.is_empty() {
                    ui.set_notice("No earlier versions kept.".into());
                } else {
                    ui.set_message_info(history.join("\n---\n").into());
                }
            }
        });
    }

    // --- Bookmarks, multi-select messages, auto-translate. ---
    {
        let bm_state = state.clone();
        let bm_active = active.clone();
        let bm_ui = ui.as_weak();
        let bm_handle = runtime.handle().clone();
        ui.on_load_bookmarks(move || {
            let Some(account) = current_account(&bm_active) else {
                return;
            };
            let state2 = bm_state.clone();
            let ui2 = bm_ui.clone();
            bm_handle.spawn(async move {
                let result = state2.list_bookmarks(&account).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(views) => {
                            ui.set_bookmark_rows(ModelRc::new(VecModel::from(
                                views
                                    .into_iter()
                                    .map(|view| BookmarkRow {
                                        chat_id: view.chat_id.clone().into(),
                                        message_id: view.message_id,
                                        title: view.chat_title.clone().into(),
                                        text: view
                                            .text
                                            .chars()
                                            .take(120)
                                            .collect::<String>()
                                            .into(),
                                        date_label: chat_time(view.date).into(),
                                    })
                                    .collect::<Vec<_>>(),
                            )));
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let ob_state = state.clone();
        let ob_host = host.clone();
        let ob_active = active.clone();
        let ob_ui = ui.as_weak();
        let ob_handle = runtime.handle().clone();
        ui.on_open_bookmark(move |chat_id, message_id| {
            let Some(ui) = ob_ui.upgrade() else {
                return;
            };
            let chat_id = chat_id.to_string();
            let current = ob_active
                .lock()
                .ok()
                .and_then(|active_ref| active_ref.chat.clone());
            if current.as_deref() != Some(chat_id.as_str()) {
                let find_position = |ui: &AppWindow| {
                    let chats = ui.get_chats();
                    (0..chats.row_count()).find(|position| {
                        chats
                            .row_data(*position)
                            .is_some_and(|chat| chat.id.as_str() == chat_id.as_str())
                    })
                };
                if let Some(position) = find_position(&ui) {
                    ui.invoke_select_chat(position as i32);
                } else {
                    ui.invoke_select_folder(0);
                    if let Some(position) = find_position(&ui) {
                        ui.invoke_select_chat(position as i32);
                    } else {
                        ui.set_error("That conversation is no longer available.".into());
                        return;
                    }
                }
            }
            let Some(token) = current_token(&ob_active) else {
                return;
            };
            let state2 = ob_state.clone();
            let host2 = ob_host.clone();
            let active2 = ob_active.clone();
            let ui2 = ob_ui.clone();
            ob_handle.spawn(async move {
                let fetched = state2
                    .get_message_context(&token.account, &token.chat, message_id, 50, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match fetched {
                        Ok(messages) => {
                            let first = messages.first().map(|message| message.id);
                            let page = rustgram::telegram::cache::MessagePage {
                                account_id: token.account.clone(),
                                chat_id: token.chat.clone(),
                                next_before_id: first,
                                has_more: true,
                                revision: active_ref.history.revision,
                                source: rustgram::telegram::cache::PageSource::Server,
                                messages,
                                deleted_ids: Vec::new(),
                            };
                            ui.set_bookmarks_open(false);
                            apply_history(&ui, &mut active_ref, page, 1);
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let bk_state = state.clone();
        let bk_active = active.clone();
        let bk_ui = ui.as_weak();
        let bk_handle = runtime.handle().clone();
        ui.on_bookmark_selected(move || {
            let Some(token) = current_token(&bk_active) else {
                return;
            };
            let Some(ui) = bk_ui.upgrade() else {
                return;
            };
            let message_id = ui.get_selected_message();
            if message_id <= 0 {
                return;
            }
            let bookmarked = !ui.get_selected_message_bookmarked();
            let state2 = bk_state.clone();
            let active2 = bk_active.clone();
            let ui2 = bk_ui.clone();
            bk_handle.spawn(async move {
                let result = state2
                    .set_bookmark(&token.account, &token.chat, message_id, bookmarked)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_selected_message_bookmarked(bookmarked);
                            if let Ok(mut active_ref) = active2.lock() {
                                let key = (token.chat.clone(), message_id);
                                if bookmarked {
                                    active_ref.bookmarks.insert(key);
                                } else {
                                    active_ref.bookmarks.remove(&key);
                                }
                            }
                            ui.set_notice(if bookmarked {
                                "Bookmarked.".into()
                            } else {
                                "Bookmark removed.".into()
                            });
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let mb_active = active.clone();
        let mb_ui = ui.as_weak();
        ui.on_toggle_msg_bulk_mode(move || {
            let Some(ui) = mb_ui.upgrade() else {
                return;
            };
            let mode = {
                let Ok(mut active_ref) = mb_active.lock() else {
                    return;
                };
                active_ref.msg_bulk_mode = !active_ref.msg_bulk_mode;
                if !active_ref.msg_bulk_mode {
                    active_ref.msg_bulk.clear();
                }
                let mode = active_ref.msg_bulk_mode;
                rebuild_rows(&ui, &active_ref);
                mode
            };
            ui.set_msg_bulk_mode(mode);
            ui.set_msg_bulk_count(0);
        });
    }
    {
        let tb_active = active.clone();
        let tb_ui = ui.as_weak();
        ui.on_toggle_bulk_msg(move |message_id| {
            let Some(ui) = tb_ui.upgrade() else {
                return;
            };
            let count = {
                let Ok(mut active_ref) = tb_active.lock() else {
                    return;
                };
                if active_ref.msg_bulk.contains(&message_id) {
                    active_ref.msg_bulk.remove(&message_id);
                } else {
                    active_ref.msg_bulk.insert(message_id);
                }
                let count = active_ref.msg_bulk.len();
                rebuild_rows(&ui, &active_ref);
                count
            };
            ui.set_msg_bulk_count(count as i32);
        });
    }
    {
        let ba_state = state.clone();
        let ba_host = host.clone();
        let ba_active = active.clone();
        let ba_ui = ui.as_weak();
        let ba_handle = runtime.handle().clone();
        ui.on_bulk_msg_action(move |action| {
            let Some(token) = current_token(&ba_active) else {
                return;
            };
            let action = action.to_string();
            let ids: Vec<i32> = {
                let Ok(active_ref) = ba_active.lock() else {
                    return;
                };
                let mut ids: Vec<i32> = active_ref.msg_bulk.iter().copied().collect();
                ids.sort_unstable();
                ids
            };
            if ids.is_empty() {
                return;
            }
            if action == "copy" {
                let text = {
                    let Ok(active_ref) = ba_active.lock() else {
                        return;
                    };
                    ids.iter()
                        .filter_map(|id| active_ref.history.messages.get(id))
                        .map(|message| message.text.clone())
                        .collect::<Vec<_>>()
                        .join("\n\n")
                };
                copy_to_clipboard(text);
                if let Some(ui) = ba_ui.upgrade() {
                    ui.set_notice(format!("Copied {} messages.", ids.len()).into());
                }
                return;
            }
            let state2 = ba_state.clone();
            let host2 = ba_host.clone();
            let active2 = ba_active.clone();
            let ui2 = ba_ui.clone();
            ba_handle.spawn(async move {
                let mut first_error: Option<String> = None;
                match action.as_str() {
                    "bookmark" => {
                        for id in &ids {
                            if let Err(error) = state2
                                .set_bookmark(&token.account, &token.chat, *id, true)
                                .await
                            {
                                if first_error.is_none() {
                                    first_error = Some(error.message.to_owned());
                                }
                            }
                        }
                    }
                    "delete" => {
                        for id in &ids {
                            let outgoing = {
                                let Ok(active_ref) = active2.lock() else {
                                    continue;
                                };
                                active_ref
                                    .history
                                    .messages
                                    .get(id)
                                    .map(|message| message.outgoing)
                                    .unwrap_or(false)
                            };
                            if let Err(error) = state2
                                .delete_message(&token.account, &token.chat, *id, outgoing, &host2)
                                .await
                            {
                                if first_error.is_none() {
                                    first_error = Some(error.message.to_owned());
                                }
                            }
                        }
                    }
                    _ => {}
                }
                let oldest = {
                    active2
                        .lock()
                        .ok()
                        .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
                };
                let page = if action == "delete" {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    if action == "bookmark" && first_error.is_none() {
                        for id in &ids {
                            active_ref.bookmarks.insert((token.chat.clone(), *id));
                        }
                    }
                    if action == "delete" {
                        active_ref.msg_bulk.clear();
                        active_ref.msg_bulk_mode = false;
                        ui.set_msg_bulk_mode(false);
                        ui.set_msg_bulk_count(0);
                        if let Some(page) = page {
                            apply_history(&ui, &mut active_ref, page, 0);
                        }
                    }
                    match first_error {
                        Some(error) => ui.set_error(error.into()),
                        None => ui.set_notice(
                            format!(
                                "{} {} messages.",
                                match action.as_str() {
                                    "bookmark" => "Bookmarked",
                                    "delete" => "Deleted",
                                    _ => "Updated",
                                },
                                ids.len()
                            )
                            .into(),
                        ),
                    }
                });
            });
        });
    }
    {
        let at_state = state.clone();
        let at_active = active.clone();
        let at_ui = ui.as_weak();
        let at_handle = runtime.handle().clone();
        ui.on_toggle_auto_translate(move || {
            let Some(token) = current_token(&at_active) else {
                return;
            };
            let Some(ui) = at_ui.upgrade() else {
                return;
            };
            let lang = ui.get_translation_language().trim().to_ascii_lowercase();
            if !ui.get_auto_translate_on()
                && (lang.len() != 2 || !lang.bytes().all(|b| b.is_ascii_alphabetic()))
            {
                ui.set_error("Enter a two-letter language code, such as en, ar or fr.".into());
                return;
            }
            let (turning_on, generation) = {
                let Ok(mut active_ref) = at_active.lock() else {
                    return;
                };
                active_ref.translation_generation =
                    active_ref.translation_generation.wrapping_add(1);
                active_ref.translations.clear();
                active_ref.auto_translate = !active_ref.auto_translate;
                if active_ref.auto_translate {
                    active_ref.auto_lang = lang.clone();
                }
                rebuild_rows(&ui, &active_ref);
                (active_ref.auto_translate, active_ref.translation_generation)
            };
            ui.set_translation_language(lang.clone().into());
            ui.set_auto_translate_on(turning_on);
            if !turning_on {
                return;
            }
            let targets: Vec<i32> = {
                let Ok(active_ref) = at_active.lock() else {
                    return;
                };
                let mut ids: Vec<i32> = active_ref
                    .history
                    .messages
                    .values()
                    .filter(|message| {
                        !message.outgoing
                            && !message.text.trim().is_empty()
                            && !active_ref.translations.contains_key(&message.id)
                    })
                    .map(|message| message.id)
                    .collect();
                ids.sort_unstable();
                let skip = ids.len().saturating_sub(30);
                ids.drain(..skip);
                ids
            };
            let state2 = at_state.clone();
            let active2 = at_active.clone();
            let ui2 = at_ui.clone();
            at_handle.spawn(async move {
                let mut fresh: Vec<(i32, String)> = Vec::new();
                for id in &targets {
                    if !active2
                        .lock()
                        .is_ok_and(|a| a.translating(&token, generation))
                    {
                        return;
                    }
                    if let Ok(translated) = state2
                        .translate_message(&token.account, &token.chat, *id, &lang)
                        .await
                    {
                        fresh.push((*id, translated));
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.translating(&token, generation) {
                        return;
                    }
                    for (id, translated) in fresh {
                        active_ref.translations.insert(id, translated);
                    }
                    rebuild_rows(&ui, &active_ref);
                });
            });
        });
    }

    // --- Inline bot queries, location sending, story interactions, gifts. ---
    {
        let iq_state = state.clone();
        let iq_host = host.clone();
        let iq_active = active.clone();
        let iq_ui = ui.as_weak();
        let iq_handle = runtime.handle().clone();
        ui.on_inline_search(move || {
            let Some(token) = current_token(&iq_active) else {
                return;
            };
            let Some(ui) = iq_ui.upgrade() else {
                return;
            };
            let draft = ui.get_draft().trim().to_string();
            let Some(rest) = draft.strip_prefix('@') else {
                ui.set_error("Type @botname followed by a query in the composer first.".into());
                return;
            };
            let (bot, query) = match rest.split_once(char::is_whitespace) {
                Some((bot, query)) => (bot.trim(), query.trim()),
                None => (rest.trim(), ""),
            };
            if bot.is_empty() {
                ui.set_error("Type @botname followed by a query in the composer first.".into());
                return;
            }
            let bot = bot.to_string();
            let query = query.to_string();
            spawn_inline_query(
                &iq_handle,
                iq_state.clone(),
                iq_host.clone(),
                iq_active.clone(),
                iq_ui.clone(),
                token,
                bot,
                query,
            );
        });
    }
    {
        let ip_state = state.clone();
        let ip_host = host.clone();
        let ip_active = active.clone();
        let ip_ui = ui.as_weak();
        let ip_handle = runtime.handle().clone();
        ui.on_inline_pick(move |index| {
            let Some(token) = current_token(&ip_active) else {
                return;
            };
            let (query_id, result_id) = {
                let Ok(active_ref) = ip_active.lock() else {
                    return;
                };
                let Some((id, _)) = active_ref.inline_results.get(index as usize) else {
                    return;
                };
                (active_ref.inline_query_id, id.clone())
            };
            let oldest = {
                ip_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = ip_state.clone();
            let host2 = ip_host.clone();
            let active2 = ip_active.clone();
            let ui2 = ip_ui.clone();
            ip_handle.spawn(async move {
                let result = state2
                    .send_inline_result(&token.account, &token.chat, query_id, &result_id, &host2)
                    .await;
                let page = if result.is_ok() {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(_) => {
                            ui.set_inline_open(false);
                            ui.set_draft("".into());
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let loc_state = state.clone();
        let loc_host = host.clone();
        let loc_active = active.clone();
        let loc_ui = ui.as_weak();
        let loc_handle = runtime.handle().clone();
        ui.on_send_location_msg(move || {
            let Some(token) = current_token(&loc_active) else {
                return;
            };
            let Some(ui) = loc_ui.upgrade() else {
                return;
            };
            let lat_text = ui.get_loc_lat().trim().to_string();
            let lon_text = ui.get_loc_lon().trim().to_string();
            let (Ok(latitude), Ok(longitude)) = (lat_text.parse::<f64>(), lon_text.parse::<f64>())
            else {
                ui.set_error("Enter numeric latitude and longitude values.".into());
                return;
            };
            let live = ui.get_loc_live();
            let live_period = if live > 0 { Some(live) } else { None };
            let oldest = {
                loc_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = loc_state.clone();
            let host2 = loc_host.clone();
            let active2 = loc_active.clone();
            let ui2 = loc_ui.clone();
            loc_handle.spawn(async move {
                let result = state2
                    .send_location(
                        &token.account,
                        &token.chat,
                        latitude,
                        longitude,
                        live_period,
                        &host2,
                    )
                    .await;
                let page = if result.is_ok() {
                    load_messages(&state2, &token.account, &token.chat, oldest)
                        .await
                        .ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.matches(&token) {
                        return;
                    }
                    match result {
                        Ok(_) => {
                            ui.set_location_open(false);
                            if let Some(page) = page {
                                apply_history(&ui, &mut active_ref, page, 0);
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sr_state = state.clone();
        let sr_active = active.clone();
        let sr_ui = ui.as_weak();
        let sr_handle = runtime.handle().clone();
        ui.on_story_react(move |emoji| {
            if !sr_ui
                .upgrade()
                .is_some_and(|ui| ui.get_story_open() && !ui.get_story_loading())
            {
                return;
            }
            let snapshot = {
                let Ok(active_ref) = sr_active.lock() else {
                    return;
                };
                let (Some(account), Some(chat_id), Some(story_id)) = (
                    active_ref.account.clone(),
                    active_ref.story_chat.clone(),
                    active_ref.story_ids.get(active_ref.story_pos).copied(),
                ) else {
                    return;
                };
                (account, chat_id, story_id)
            };
            let (account, chat_id, story_id) = snapshot;
            let emoji = emoji.to_string();
            let state2 = sr_state.clone();
            let ui2 = sr_ui.clone();
            sr_handle.spawn(async move {
                let result = state2
                    .set_story_reaction(&account, &chat_id, story_id, &emoji)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => ui.set_notice("Story reaction sent.".into()),
                            Err(error) => ui.set_error(error.message.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let spin_state = state.clone();
        let spin_active = active.clone();
        let spin_ui = ui.as_weak();
        let spin_handle = runtime.handle().clone();
        ui.on_story_pin(move || {
            if !spin_ui
                .upgrade()
                .is_some_and(|ui| ui.get_story_open() && !ui.get_story_loading())
            {
                return;
            }
            let snapshot = {
                let Ok(active_ref) = spin_active.lock() else {
                    return;
                };
                let (Some(account), Some(chat_id), Some(story_id)) = (
                    active_ref.account.clone(),
                    active_ref.story_chat.clone(),
                    active_ref.story_ids.get(active_ref.story_pos).copied(),
                ) else {
                    return;
                };
                let pinned = active_ref
                    .story_items
                    .get(active_ref.story_pos)
                    .map(|item| item.pinned)
                    .unwrap_or(false);
                (
                    account,
                    chat_id,
                    story_id,
                    pinned,
                    active_ref.story_pos,
                    active_ref.story_generation,
                )
            };
            let (account, chat_id, story_id, pinned, pos, generation) = snapshot;
            let state2 = spin_state.clone();
            let active2 = spin_active.clone();
            let ui2 = spin_ui.clone();
            spin_handle.spawn(async move {
                let result = state2
                    .pin_story(&account, &chat_id, story_id, !pinned)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let Ok(mut active_ref) = active2.lock() else {
                        return;
                    };
                    if !active_ref.story_matches(generation, &account, &chat_id, story_id) {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            ui.set_story_pinned(!pinned);
                            if let Some(item) = active_ref.story_items.get_mut(pos) {
                                item.pinned = !pinned;
                            }
                            ui.set_notice(if pinned {
                                "Story unpinned.".into()
                            } else {
                                "Story pinned to profile.".into()
                            });
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let srp_active = active.clone();
        let srp_ui = ui.as_weak();
        let srp_state = state.clone();
        let srp_host = host.clone();
        let srp_handle = runtime.handle().clone();
        ui.on_story_reply_start(move || {
            let Some(ui) = srp_ui.upgrade() else { return };
            let text = ui.get_story_reply_text().to_string();
            if !ui.get_story_open()
                || ui.get_story_loading()
                || ui.get_story_reply_busy()
                || text.trim().is_empty()
            {
                return;
            }
            let (account, chat_id, story_id, generation) = {
                let Ok(active_ref) = srp_active.lock() else {
                    return;
                };
                let (Some(account), Some(chat_id), Some(story_id)) = (
                    active_ref.account.clone(),
                    active_ref.story_chat.clone(),
                    active_ref.story_ids.get(active_ref.story_pos).copied(),
                ) else {
                    return;
                };
                if ui.get_displayed_story_id() != story_id {
                    ui.set_story_reply_status("Wait for the selected story to load.".into());
                    return;
                }
                (account, chat_id, story_id, active_ref.story_generation)
            };
            ui.set_story_reply_busy(true);
            ui.set_story_reply_status("".into());
            let state = srp_state.clone();
            let host = srp_host.clone();
            let active = srp_active.clone();
            let weak = srp_ui.clone();
            srp_handle.spawn(async move {
                let result = state
                    .send_story_reply(&account, &chat_id, story_id, &text, &host)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    ui.set_story_reply_busy(false);
                    let Ok(current) = active.lock() else { return };
                    if !current.story_matches(generation, &account, &chat_id, story_id) {
                        return;
                    }
                    match result {
                        Ok(_) => {
                            ui.set_story_reply_text("".into());
                            ui.set_story_reply_status("Reply sent".into());
                        }
                        Err(error) => ui.set_story_reply_status(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let lg_state = state.clone();
        let lg_host = host.clone();
        let lg_active = active.clone();
        let lg_ui = ui.as_weak();
        let lg_handle = runtime.handle().clone();
        ui.on_load_gifts(move || {
            let Some(account) = current_account(&lg_active) else {
                return;
            };
            let state2 = lg_state.clone();
            let host2 = lg_host.clone();
            let active2 = lg_active.clone();
            let ui2 = lg_ui.clone();
            lg_handle.spawn(async move {
                let result = state2.list_gifts(&account, &host2).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(gifts) => {
                            let rows: Vec<GiftRow> = gifts
                                .iter()
                                .enumerate()
                                .map(|(index, gift)| GiftRow {
                                    index: index as i32,
                                    emoji: gift.emoji.clone().into(),
                                    title: gift.title.clone().into(),
                                    stars: gift.stars as i32,
                                    sold_out: gift.sold_out,
                                })
                                .collect();
                            if let Ok(mut active_ref) = active2.lock() {
                                active_ref.gifts = gifts;
                            }
                            ui.set_gift_rows(ModelRc::new(VecModel::from(rows)));
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sg_state = state.clone();
        let sg_host = host.clone();
        let sg_active = active.clone();
        let sg_ui = ui.as_weak();
        let sg_handle = runtime.handle().clone();
        ui.on_send_gift(move |index| {
            let Some(ui) = sg_ui.upgrade() else {
                return;
            };
            let target = ui.get_view_user_id().to_string();
            if target.is_empty() {
                ui.set_error("Open a user profile first.".into());
                return;
            }
            let gift_id = {
                let Ok(active_ref) = sg_active.lock() else {
                    return;
                };
                active_ref.gifts.get(index as usize).map(|gift| gift.id)
            };
            let Some(gift_id) = gift_id else {
                return;
            };
            let Some(account) = current_account(&sg_active) else {
                return;
            };
            let state2 = sg_state.clone();
            let host2 = sg_host.clone();
            let ui2 = sg_ui.clone();
            sg_handle.spawn(async move {
                let result = state2.send_gift(&account, &target, gift_id, &host2).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_gifts_open(false);
                            ui.set_notice("Gift sent.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }

    // --- Call video frames and screen sharing. ---
    {
        let cf_state = state.clone();
        let cf_active = active.clone();
        let cf_ui = ui.as_weak();
        ui.on_call_frame_tick(move || {
            let Some(ui) = cf_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&cf_active) else {
                return;
            };
            if let Some((w, h, rgb)) = cf_state.call_frame(&account, false) {
                if w > 0 && h > 0 && rgb.len() == (w * h * 3) as usize {
                    ui.set_call_remote_image(rgb_to_image(&rgb, w, h));
                    ui.set_call_has_remote(true);
                }
            }
            if let Some((w, h, rgb)) = cf_state.call_frame(&account, true) {
                if w > 0 && h > 0 && rgb.len() == (w * h * 3) as usize {
                    ui.set_call_local_image(rgb_to_image(&rgb, w, h));
                    ui.set_call_has_local(true);
                }
            }
        });
    }
    {
        let ss_state = state.clone();
        let ss_active = active.clone();
        let ss_ui = ui.as_weak();
        let ss_handle = runtime.handle().clone();
        ui.on_toggle_screen_share(move || {
            let Some(account) = current_account(&ss_active) else {
                return;
            };
            let Some(ui) = ss_ui.upgrade() else {
                return;
            };
            let enabled = !ui.get_call_sharing();
            let state2 = ss_state.clone();
            let ui2 = ss_ui.clone();
            ss_handle.spawn(async move {
                let result = state2.set_call_screen_share(&account, enabled).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => ui.set_call_sharing(enabled),
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }

    // --- Photo/video editor. ---
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_preview(move || {
            if let Some(ui) = ed_ui.upgrade() {
                render_editor_preview(&ui, &ed_shared);
            }
        });
    }
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_point(move |x, y| {
            if let Ok(mut slot) = ed_shared.lock() {
                slot.current.push((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
            }
            if let Some(ui) = ed_ui.upgrade() {
                render_editor_preview(&ui, &ed_shared);
            }
        });
    }
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_clear_strokes(move || {
            if let Ok(mut slot) = ed_shared.lock() {
                slot.strokes.clear();
                slot.current.clear();
            }
            if let Some(ui) = ed_ui.upgrade() {
                render_editor_preview(&ui, &ed_shared);
            }
        });
    }
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_cancel(move || {
            if let Ok(mut slot) = ed_shared.lock() {
                *slot = EditorShared::default();
            }
            if let Some(ui) = ed_ui.upgrade() {
                ui.set_editor_open(false);
                ui.set_busy(false);
            }
        });
    }
    {
        let ed_state = state.clone();
        let ed_active = active.clone();
        let ed_ui = ui.as_weak();
        let ed_handle = runtime.handle().clone();
        let ed_shared = editor_shared.clone();
        let ed_dir = playback_dir.clone();
        ui.on_editor_send(move || {
            let Some(token) = current_token(&ed_active) else { return; };
            let Some(ui) = ed_ui.upgrade() else { return; };
            if ui.get_busy() {
                ui.set_notice("Wait for the current send to finish.".into());
                return;
            }
            let (path, is_video, image, strokes) = {
                let Ok(mut slot) = ed_shared.lock() else { return; };
                if !slot.current.is_empty() {
                    let current = std::mem::take(&mut slot.current);
                    slot.strokes.push(current);
                }
                (
                    slot.path.clone(),
                    slot.is_video,
                    slot.image.clone(),
                    slot.strokes.clone(),
                )
            };
            let path = path.unwrap_or_default();
            let rotate = ui.get_ed_rotate();
            let flip = ui.get_ed_flip();
            let crop = ui.get_ed_crop_square();
            let brighten = ui.get_ed_brighten();
            let trim_start = f64::from(ui.get_ed_trim_start());
            let trim_end = f64::from(ui.get_ed_trim_end());
            let state2 = ed_state.clone();
            let active2 = ed_active.clone();
            let ui2 = ed_ui.clone();
            let shared2 = ed_shared.clone();
            let dir2 = ed_dir.clone();
            ui.set_busy(true);
            ed_handle.spawn(async move {
                let staged = if is_video {
                    if trim_end <= trim_start {
                        Err("The trim end must be after the trim start.".to_owned())
                    } else {
                        let input = path.clone();
                        let nanos = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or_default();
                        let output = dir2.join(format!("trim-{nanos}.mp4"));
                        let trimmed = tokio::task::spawn_blocking({
                            let output = output.clone();
                            move || {
                                let status = std::process::Command::new("ffmpeg")
                                    .args(["-y", "-v", "error", "-ss"])
                                    .arg(format!("{trim_start:.3}"))
                                    .arg("-to")
                                    .arg(format!("{trim_end:.3}"))
                                    .arg("-i")
                                    .arg(&input)
                                    .args([
                                        "-c:v",
                                        "libx264",
                                        "-preset",
                                        "veryfast",
                                        "-crf",
                                        "23",
                                        "-c:a",
                                        "aac",
                                    ])
                                    .arg(&output)
                                    .status()
                                    .map_err(|error| ffmpeg_missing(&error))?;
                                if status.success() {
                                    Ok(output)
                                } else {
                                    Err("FFmpeg could not trim this video.".to_owned())
                                }
                            }
                        })
                        .await;
                        match trimmed {
                            Ok(Ok(trimmed_path)) => {
                                let quality = rustgram::telegram::media_store::get_media_settings(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
                                )
                                .await
                                .map(|s| s.video_quality)
                                .unwrap_or_else(|_| "balanced".to_owned());
                                let result = rustgram::telegram::media_store::stage_media(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
                                    trimmed_path.to_string_lossy().into_owned(),
                                    "video".into(),
                                    quality,
                                )
                                .await;
                                let _ = tokio::fs::remove_file(&trimmed_path).await;
                                result
                            }
                            Ok(Err(error)) => Err(error),
                            Err(_) => Err("The trim worker stopped.".to_owned()),
                        }
                    }
                } else if let Some(source) = image {
                    let encoded = tokio::task::spawn_blocking(move || {
                        let edited = apply_editor_ops(
                            &source,
                            rotate,
                            flip,
                            crop,
                            brighten,
                            &strokes,
                        );
                        let mut bytes = Vec::new();
                        edited
                            .write_to(
                                &mut std::io::Cursor::new(&mut bytes),
                                image::ImageFormat::Jpeg,
                            )
                            .ok()?;
                        Some(bytes)
                    })
                    .await
                    .ok()
                    .flatten();
                    match encoded {
                        Some(bytes) => {
                            let quality =
                                rustgram::telegram::media_store::get_media_settings(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
                                )
                                .await
                                .map(|s| s.photo_quality)
                                .unwrap_or_else(|_| "high".to_owned());
                            rustgram::telegram::media_store::stage_media_bytes(
                                native_host::State::new(&state2),
                                token.account.clone(),
                                "photo.jpg".into(),
                                "image/jpeg".into(),
                                "photo".into(),
                                quality,
                                bytes,
                            )
                            .await
                        }
                        None => Err("Could not encode the edited photo.".to_owned()),
                    }
                } else {
                    Err("No photo is loaded in the editor.".to_owned())
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else { return; };
                    ui.set_busy(false);
                    match staged {
                        Ok(asset) => {
                            if current_token(&active2).as_ref() != Some(&token) {
                                ui.set_error(
                                    "The chat changed while editing; the edited media was discarded."
                                        .into(),
                                );
                                return;
                            }
                            if let Ok(mut slot) = shared2.lock() {
                                *slot = EditorShared::default();
                            }
                            ui.set_editor_open(false);
                            if let Ok(mut active_ref) = active2.lock() {
                                active_ref.attachments.push((
                                    asset.id.clone(),
                                    asset.name.clone(),
                                    asset.kind.clone(),
                                ));
                                set_attachment_ui(&ui, &active_ref.attachments);
                            }
                            let draft = ui.get_draft().to_string();
                            ui.invoke_send_message(draft.into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- Chat export and platform settings. ---
    {
        let ex_state = state.clone();
        let ex_active = active.clone();
        let ex_ui = ui.as_weak();
        let ex_handle = runtime.handle().clone();
        ui.on_export_chat(move || {
            let Some(token) = current_token(&ex_active) else {
                return;
            };
            let Some(ui) = ex_ui.upgrade() else {
                return;
            };
            if ui.get_busy() {
                ui.set_notice("Wait for the current operation to finish.".into());
                return;
            }
            let state2 = ex_state.clone();
            let ui2 = ex_ui.clone();
            ui.set_busy(true);
            ex_handle.spawn(async move {
                let exported = state2
                    .export_chat_history(&token.account, &token.chat)
                    .await;
                let saved = match exported {
                    Ok((json, title, count)) => {
                        let written = tokio::task::spawn_blocking(move || {
                            let path = rfd::FileDialog::new()
                                .set_title("Export chat history")
                                .set_file_name("rustgram-export.json")
                                .save_file()
                                .ok_or_else(|| "Export cancelled.".to_owned())?;
                            std::fs::write(&path, json.as_bytes())
                                .map_err(|_| "Could not write the export file.".to_owned())?;
                            Ok::<std::path::PathBuf, String>(path)
                        })
                        .await;
                        match written {
                            Ok(Ok(path)) => Ok(format!(
                                "Exported {} messages from {} to {}.",
                                count,
                                title,
                                path.display()
                            )),
                            Ok(Err(error)) => Err(error),
                            Err(_) => Err("The export worker stopped.".to_owned()),
                        }
                    }
                    Err(error) => Err(error),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    ui.set_busy(false);
                    match saved {
                        Ok(text) => ui.set_notice(text.into()),
                        Err(error) if error == "Export cancelled." => {
                            ui.set_notice("Export cancelled.".into())
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ps_state = platform_state.clone();
        let ps_ui = ui.as_weak();
        let ps_handle = runtime.handle().clone();
        ui.on_toggle_platform_startup(move || {
            let Some(ui) = ps_ui.upgrade() else {
                return;
            };
            let enabled = !ui.get_platform_launch();
            let platform2 = ps_state.clone();
            let ui2 = ps_ui.clone();
            ps_handle.spawn(async move {
                let registry = tokio::task::spawn_blocking(move || {
                    local_data::platform::set_launch_on_startup(enabled)
                })
                .await;
                let result = match registry {
                    Ok(Ok(())) => {
                        let mut settings = platform2.get().await.unwrap_or_default();
                        settings.launch_on_startup = enabled;
                        platform2.set(settings).await.map(|_| ())
                    }
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err("The settings worker stopped.".to_owned()),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_platform_launch(enabled);
                            ui.set_notice(
                                if enabled {
                                    "RustGram will launch on Windows startup."
                                } else {
                                    "Launch on startup is off."
                                }
                                .into(),
                            );
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let snd_state = platform_state.clone();
        let snd_ui = ui.as_weak();
        let snd_handle = runtime.handle().clone();
        ui.on_toggle_platform_sound(move || {
            let Some(ui) = snd_ui.upgrade() else {
                return;
            };
            let enabled = !ui.get_platform_sound();
            ui.set_platform_sound(enabled);
            NOTIFICATION_SOUND.store(enabled, std::sync::atomic::Ordering::SeqCst);
            let platform2 = snd_state.clone();
            snd_handle.spawn(async move {
                let mut settings = platform2.get().await.unwrap_or_default();
                settings.notification_sound = enabled;
                let _ = platform2.set(settings).await;
            });
        });
    }
    {
        let link_ui = ui.as_weak();
        ui.on_register_deep_links(move || {
            let Some(ui) = link_ui.upgrade() else {
                return;
            };
            match local_data::platform::register_url_protocols() {
                Ok(()) => {
                    ui.set_platform_links_text(
                        "tg:// and telegram:// links open in RustGram.".into(),
                    );
                    ui.set_notice("tg:// links are registered.".into());
                }
                Err(error) => ui.set_error(error.into()),
            }
        });
    }

    {
        let ct_state = platform_state.clone();
        let ct_ui = ui.as_weak();
        let ct_handle = runtime.handle().clone();
        ui.on_toggle_close_tray(move || {
            let Some(ui) = ct_ui.upgrade() else {
                return;
            };
            let enabled = !ui.get_platform_close_tray();
            if enabled {
                if let Err(error) = tray_start(ct_ui.clone()) {
                    ui.set_error(error.into());
                    return;
                }
            } else {
                tray_stop();
                let _ = ui.window().show();
                local_data::platform::focus_own_window();
            }
            ui.set_platform_close_tray(enabled);
            CLOSE_TO_TRAY.store(enabled, std::sync::atomic::Ordering::SeqCst);
            let platform2 = ct_state.clone();
            ct_handle.spawn(async move {
                let mut settings = platform2.get().await.unwrap_or_default();
                settings.close_to_tray = enabled;
                let _ = platform2.set(settings).await;
            });
        });
    }

    // --- Paste-to-send: clipboard files and bitmaps into the composer. ---
    {
        let p_state = state.clone();
        let p_active = active.clone();
        let p_editor = editor_shared.clone();
        let p_ui = ui.as_weak();
        let p_handle = runtime.handle().clone();
        ui.on_paste_clipboard(move || -> bool {
            let Some(token) = current_token(&p_active) else {
                return false;
            };
            let Some(ui) = p_ui.upgrade() else { return false; };
            if ui.get_busy() || ui.get_editor_open() {
                return false;
            }
            let Some(paste) = read_clipboard_paste() else {
                return false;
            };
            match paste {
                ClipboardPaste::Image(image) => {
                    open_editor_with_image(&ui, &p_editor, None, false, image, 0.0);
                    true
                }
                ClipboardPaste::Files(paths) => {
                    if paths.is_empty() {
                        return false;
                    }
                    let state2 = p_state.clone();
                    let active2 = p_active.clone();
                    let editor2 = p_editor.clone();
                    let ui2 = p_ui.clone();
                    ui.set_busy(true);
                    p_handle.spawn(async move {
                        if paths.len() > 1 {
                            let staged =
                                stage_paths(&state2, &token.account, paths).await;
                            let _ = slint::invoke_from_event_loop(move || {
                                let Some(ui) = ui2.upgrade() else { return; };
                                ui.set_busy(false);
                                if current_token(&active2).as_ref() != Some(&token) {
                                    return;
                                }
                                match staged {
                                    Ok(new_assets) => {
                                        let count = new_assets.len();
                                        if let Ok(mut active_ref) = active2.lock() {
                                            active_ref.attachments.extend(new_assets);
                                            set_attachment_ui(
                                                &ui,
                                                &active_ref.attachments,
                                            );
                                        }
                                        ui.set_notice(
                                            format!(
                                                "{count} files attached. Press Send to send them."
                                            )
                                            .into(),
                                        );
                                    }
                                    Err(error) => ui.set_error(error.into()),
                                }
                            });
                            return;
                        }
                        let path = paths.into_iter().next().expect("non-empty checked");
                        let kind = media_kind(&path).to_string();
                        let mut opened = false;
                        if kind == "photo" || kind == "video" {
                            let is_video = kind == "video";
                            let decoded = if is_video {
                                let duration = probe_duration(&path);
                                let frame_path = path.clone();
                                tokio::task::spawn_blocking(move || {
                                    first_frame_png(&frame_path)
                                        .and_then(|bytes| image::load_from_memory(&bytes).ok())
                                })
                                .await
                                .ok()
                                .flatten()
                                .map(|img| (img, duration))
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
                                let token_editor = token.clone();
                                let path_editor = path.clone();
                                let ui_editor = ui2.clone();
                                let active_editor = active2.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    let Some(ui) = ui_editor.upgrade() else { return; };
                                    ui.set_busy(false);
                                    if current_token(&active_editor).as_ref()
                                        != Some(&token_editor)
                                    {
                                        ui.set_error(
                                            "The chat changed while pasting; the pasted media was discarded."
                                                .into(),
                                        );
                                        return;
                                    }
                                    open_editor_with_image(
                                        &ui,
                                        &editor2,
                                        Some(path_editor),
                                        is_video,
                                        image,
                                        duration,
                                    );
                                });
                                opened = true;
                            }
                        }
                        if opened {
                            return;
                        }
                        let quality = {
                            let settings =
                                rustgram::telegram::media_store::get_media_settings(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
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
                            native_host::State::new(&state2),
                            token.account.clone(),
                            path.to_string_lossy().into_owned(),
                            kind,
                            quality,
                        )
                        .await;
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(ui) = ui2.upgrade() else { return; };
                            ui.set_busy(false);
                            if current_token(&active2).as_ref() != Some(&token) {
                                return;
                            }
                            let Ok(mut active_ref) = active2.lock() else {
                                return;
                            };
                            match result {
                                Ok(asset) => {
                                    active_ref
                                        .attachments
                                        .push((asset.id, asset.name, asset.kind));
                                    set_attachment_ui(&ui, &active_ref.attachments);
                                    ui.set_notice(
                                        "Pasted file attached. Press Send to send it."
                                            .into(),
                                    );
                                }
                                Err(error) => ui.set_error(error.into()),
                            }
                        });
                    });
                    true
                }
            }
        });
    }

    {
        let weak = ui.as_weak();
        let active = active.clone();
        let state = state.clone();
        let host = host.clone();
        let handle = runtime.handle().clone();
        ui.on_resolve_outbox(move |client, retry| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(token) = current_token(&active) else {
                return;
            };
            if client.is_empty() || ui.get_outbox_client() != client {
                return;
            }
            ui.set_outbox_retry(false);
            ui.set_outbox_cancel(false);
            let state = state.clone();
            let active = active.clone();
            let host = host.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let result = if retry {
                    state
                        .retry_outbox(&token.account, client.as_str(), &host)
                        .await
                } else {
                    state
                        .cancel_outbox(&token.account, client.as_str(), &host)
                        .await
                };
                if let Err(error) = result {
                    refresh_delivery(
                        &tokio::runtime::Handle::current(),
                        state,
                        active.clone(),
                        weak.clone(),
                    );
                    let _ = slint::invoke_from_event_loop(move || {
                        if active.lock().is_ok_and(|current| current.matches(&token)) {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_error(error.into());
                            }
                        }
                    });
                }
            });
        });
    }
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
fn start_typing_expiry(ui: Weak<AppWindow>) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(3500));
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui.upgrade() {
                ui.set_typing(false);
            }
        });
    });
}
