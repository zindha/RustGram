slint::include_modules!();

#[cfg(test)]
mod conversation_tests;
#[cfg(test)]
mod appearance_tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rustgram::telegram::cache::{ConversationMessage, MessagePage};
use std::time::{SystemTime, UNIX_EPOCH};

use rustgram::local_data;
use rustgram::telegram::media_store::stage_media;
use rustgram::telegram::uploads::queue_media;
use rustgram::telegram::{
    ApiError, LoginRequest, LoginResponse, LoginStatus, SecretString, TelegramState,
};
use animato::{Easing, Tween, Update};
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
        || current.parse::<i64>().map(|value| value == chat_id).unwrap_or(false)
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
    attachment: Option<(String, String)>,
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
                if page.next_before_id.is_some() { self.next_before = page.next_before_id; }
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
    attachment: Option<(String, String)>,
    client_sequence: u64,
    generation: u64,
    read_outbox_max: i32,
    previews: HashMap<i32, MediaThumb>,
    history: HistoryWindow,
    drafts: HashMap<(String, String), ComposerState>,
    sending: HashSet<(String, String)>,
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
        self.previews.clear();
        self.history = HistoryWindow::default();
        self.attachment = None;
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
        attachment: active.attachment.clone(),
    }
}

fn save_composer(ui: &AppWindow, active: &mut ActiveChat) {
    if let Some(token) = active.token() {
        let draft = composer(ui, active);
        active.drafts.insert((token.account, token.chat), draft);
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
    ui.set_has_attachment(draft.attachment.is_some());
    ui.set_attachment_name(draft.attachment.as_ref().map(|(_, name)| name.clone()).unwrap_or_default().into());
}

fn clear_conversation(ui: &AppWindow, active: &mut ActiveChat) {
    save_composer(ui, active);
    active.invalidate();
    active.chat = None;
    ui.set_busy(false);
    ui.set_history_loading(false);
    ui.set_history_has_more(false);
    ui.set_selected_chat(-1);
    ui.set_chat_title("Select a conversation".into());
    ui.set_chat_kind("".into());
    ui.set_chat_initials("".into());
    restore_composer(ui, &ComposerState { target: -1, ..Default::default() });
    ui.invoke_prepare_message_update(1);
    ui.set_messages(ModelRc::new(VecModel::from(Vec::<MessageRow>::new())));
}

fn apply_history(ui: &AppWindow, active: &mut ActiveChat, page: MessagePage, mode: i32) {
    if active.history.apply(page, mode == 2) {
        let rows = message_rows(
            active.history.messages.values().cloned().collect(),
            active.read_outbox_max,
            &active.previews,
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
}

type SharedChatList = Arc<Mutex<ChatListState>>;

fn folder_matches(chat: &ChatRow, folder: i32) -> bool {
    match folder {
        0 => !chat.archived,
        1 => !chat.archived && chat.unread > 0,
        2 => !chat.archived && (chat.kind.as_str() == "group" || chat.kind.as_str() == "supergroup"),
        3 => !chat.archived && chat.kind.as_str() == "channel",
        4 => !chat.archived && chat.kind.as_str() == "bot",
        5 => chat.archived,
        _ => true,
    }
}

fn filtered_chats(rows: &[ChatRow], folder: i32) -> Vec<ChatRow> {
    rows.iter()
        .filter(|chat| folder_matches(chat, folder))
        .enumerate()
        .map(|(index, chat)| {
            let mut chat = chat.clone();
            chat.index = index as i32;
            chat
        })
        .collect()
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
        if matches!(ch, '\\' | '*' | '_' | '`' | '~' | '[' | ']' | '<' | '>' | '#' | '&') {
            out.push('\\');
        }
        out.push(ch);
    }
}

// Build a CommonMark string that preserves the message's formatting entities.
fn entities_to_markdown(text: &str, entities: &[rustgram::telegram::cache::MessageEntityView]) -> String {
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
    let close = |kind: &str, entity: &rustgram::telegram::cache::MessageEntityView| -> Option<String> {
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
                    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("tg://")
                })
                .map(|url| format!("]({url})"))
                .unwrap_or_default(),
            _ => return None,
        })
    };

    let mut items: Vec<(usize, usize, i64, String, String)> = Vec::new();
    for (order, entity) in entities.iter().enumerate() {
        let Some((start, end)) = span(entity) else { continue; };
        let (Some(open_md), Some(close_md)) = (open(&entity.kind), close(&entity.kind, entity)) else {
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
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD,
    };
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
    // `system` follows the OS light/dark preference.
    let dark = resolve_theme(theme);
    let (accent, accent_strong, accent_soft) = match accent {
        "teal" => (rgb(13, 148, 136), rgb(15, 118, 110), dark.then(|| rgb(19, 78, 74)).unwrap_or(rgb(204, 251, 241))),
        "rose" => (rgb(225, 29, 72), rgb(190, 18, 60), dark.then(|| rgb(76, 5, 25)).unwrap_or(rgb(255, 228, 230))),
        "amber" => (rgb(217, 119, 6), rgb(180, 83, 9), dark.then(|| rgb(69, 26, 3)).unwrap_or(rgb(254, 243, 199))),
        _ => (rgb(37, 99, 235), rgb(29, 78, 216), dark.then(|| rgb(30, 58, 138)).unwrap_or(rgb(232, 238, 252))),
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
            if dark { rgb(0x17, 0x22, 0x36) } else { rgb(0xE7, 0xEC, 0xF3) }
        }
        _ => {
            if dark { rgb(15, 23, 42) } else { rgb(241, 245, 249) }
        }
    }
}

fn apply_appearance(ui: &AppWindow, settings: &local_data::appearance::AppearanceSettings) {
    let dark = resolve_theme(&settings.theme);
    let palette = palette_for(&settings.theme, &settings.accent);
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
    theme.set_bubble_radius(if settings.bubble_style == "square" { 5.0 } else { 14.0 });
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
    // `load_from_memory` decodes the first frame of animated GIF/WebP, which is
    // exactly what we want for a static preview.
    let image = image::load_from_memory(bytes).ok()?;
    let thumb = image.thumbnail(THUMB_MAX, THUMB_MAX).to_rgba8();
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
                format!("{} new message{}", chat.unread_count, if chat.unread_count == 1 { "" } else { "s" }).into()
            } else {
                chat.chat_type.into()
            },
            time: chat_time(chat.last_message_date).into(),
            initials: initials(&chat.title).into(),
            tint: avatar_tint(index),
            unread: chat.unread_count,
            read_outbox_max: chat.read_outbox_max_id,
        })
        .collect()
}

fn media_label(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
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
) -> Vec<MessageRow> {
    let mut previous_day: Option<i64> = None;
    messages
        .into_iter()
        .map(|message| {
            let preview = previews.get(&message.id);
            let markdown = match (
                message
                    .document_name
                    .as_deref()
                    .map(media_label),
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
                    format!("_{head}_\n{}", entities_to_markdown(&message.text, &message.entities))
                }
                (None, _) => entities_to_markdown(&message.text, &message.entities),
            };
            let styled = styled_from_markdown(&markdown);
            let span = (message.text.chars().count().max(1) as f32 * 7.2 + 40.0).clamp(160.0, 560.0) as i32;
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
            MessageRow {
                id: message.id,
                span,
                text: message.text.into(),
                styled,
                meta: message_meta(message.date).into(),
                outgoing: message.outgoing,
                delivered,
                day_start,
                day_label: if day_start { day_label(message.date).into() } else { "".into() },
                reactions: ModelRc::new(VecModel::from(reactions)),
                image: preview.map(thumb_to_image).unwrap_or_default(),
                has_media: preview.is_some(),
                media_kind: preview.map(|preview| preview.kind.clone()).unwrap_or_default().into(),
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
                title: hit.chat_title.into(),
                text: text.into(),
                time: message_meta(hit.message.date).into(),
            }
        })
        .collect()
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
    while window.has_more && oldest.is_some_and(|oldest| window.next_before_id.is_some_and(|id| id > oldest)) {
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

fn show_chats(ui: &AppWindow, chats: Vec<ChatRow>, account: String, active: &SharedActiveChat, chat_list: &SharedChatList) {
    let reveal = !ui.get_signed_in();
    let folder = chat_list.lock().map(|state| state.folder).unwrap_or(0);
    let visible = filtered_chats(&chats, folder);
    let retained = active
        .lock()
        .ok()
        .and_then(|state| state.chat.clone());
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
    let database = match runtime.block_on(local_data::legacy::open(&config_dir, &data_dir)) {
        Ok(database) => database,
        Err(error) => {
            local_data::show_startup_error(&error.to_string());
            return Ok(());
        }
    };
    let pool = database.pool.clone();
    let state = Arc::new(TelegramState::new(Ok(data_dir), pool.clone()));
    let appearance = local_data::appearance::AppearanceState::new(pool);
    let (sender, _) = tokio::sync::broadcast::channel(256);
    let host = native_host::AppHandle::new(sender);
    let mut live_events = host.subscribe();
    let active: SharedActiveChat = Arc::new(Mutex::new(ActiveChat::default()));
    let chat_list: SharedChatList = Arc::new(Mutex::new(ChatListState::default()));

    let ui = AppWindow::new()?;
    // Make sure Indic scripts have a fallback font before the first layout.
    register_script_fallbacks();
    // Apply the persisted appearance (theme, accent, font, scale, bubble, chat
    // font, wallpaper) before the first frame so it never flashes defaults.
    if let Ok(settings) = runtime.block_on(appearance.get()) {
        apply_appearance(&ui, &settings);
    }
    ui.set_api_id(std::env::var("TELEGRAM_API_ID").unwrap_or_default().into());
    ui.set_api_hash(std::env::var("TELEGRAM_API_HASH").unwrap_or_default().into());
    ui.set_api_ready(false);
    ui.set_status("Enter your Telegram API credentials to continue.".into());
    ui.set_folders(ModelRc::new(VecModel::from(vec![
        FolderRow { index: 0, title: "All".into() },
        FolderRow { index: 1, title: "Unread".into() },
        FolderRow { index: 2, title: "Groups".into() },
        FolderRow { index: 3, title: "Channels".into() },
        FolderRow { index: 5, title: "Archived".into() },
    ])));

    // Quick theme controls: repaint immediately, then persist asynchronously.
    let ui_weak = ui.as_weak();
    let theme_appearance = appearance.clone();
    let theme_runtime = runtime.handle().clone();
    ui.on_apply_theme(move |theme_mode, accent| {
        let Some(ui) = ui_weak.upgrade() else { return; };
        let theme_mode = theme_mode.to_string();
        let accent = accent.to_string();
        if !matches!(theme_mode.as_str(), "light" | "dark" | "system") { return; }
        if !matches!(accent.as_str(), "blue" | "teal" | "rose" | "amber") { return; }
        let appearance = theme_appearance.clone();
        let ui = ui.as_weak();
        theme_runtime.spawn(async move {
            let Ok(mut settings) = appearance.get().await else { return; };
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
            if !matches!(style.as_str(), "rounded" | "square") { return; }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else { return; };
                settings.bubble_style = style;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() { apply_appearance(&ui, &applied); }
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
            if !matches!(font.as_str(), "system" | "segoe" | "serif" | "mono") { return; }
            if !(11..=24).contains(&size) { return; }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else { return; };
                settings.chat_font = font;
                settings.chat_font_size = size as i64;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() { apply_appearance(&ui, &applied); }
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
            if !matches!(name.as_str(), "none" | "aurora" | "dusk" | "paper" | "dots" | "grid") { return; }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else { return; };
                settings.global_wallpaper = name;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() { apply_appearance(&ui, &applied); }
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
            if !matches!(name.as_str(), "en" | "ar") { return; }
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else { return; };
                settings.locale = name;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() { apply_appearance(&ui, &applied); }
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
            if !matches!(pack.as_str(), "classic" | "emerald" | "amber") { return; }
            // Apply the window/taskbar icon immediately (Win32, on this thread).
            let _ = local_data::appearance_icons::apply(&icon_dir, &pack);
            let store = store.clone();
            let weak = weak.clone();
            handle.spawn(async move {
                let Ok(mut settings) = store.get().await else { return; };
                settings.icon_pack = pack;
                let applied = store.set(settings).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() { apply_appearance(&ui, &applied); }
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
        if api_id.parse::<u32>().ok().filter(|value| *value > 0).is_none() {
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
    let select_host = host.clone();
    ui.on_select_chat(move |index| {
        let Some(window) = ui_weak.upgrade() else { return; };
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
            )
        };
        let token = {
            let Ok(mut active) = select_active.lock() else { return; };
            if active.chat.as_deref() == Some(account_chat.1.as_str()) { return; }
            save_composer(&window, &mut active);
            active.invalidate();
            active.chat = Some(account_chat.1.clone());
            active.read_outbox_max = account_chat.5;
            let draft = active.drafts.get(&(account_chat.0.clone(), account_chat.1.clone())).cloned()
                .unwrap_or(ComposerState { target: -1, ..Default::default() });
            active.attachment = draft.attachment.clone();
            restore_composer(&window, &draft);
            window.set_busy(active.sending.contains(&(account_chat.0.clone(), account_chat.1.clone())));
            active.token().unwrap()
        };
        window.set_selected_chat(index);
        window.set_chat_title(account_chat.2.into());
        window.set_chat_initials(account_chat.3.into());
        window.set_chat_tint(account_chat.4);
        window.set_chat_kind(account_chat.6.into());
        window.set_subtitle(account_chat.7.into());
        window.set_typing(false);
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
            for id in cached_ids {
                if let Some(thumb) = cached_media_preview(&state, &token.account, &token.chat, id).await {
                    cached_previews.push((id, thumb));
                }
            }
            let cached_ui = ui.clone();
            let cached_active = active.clone();
            let cached_token = token.clone();
            let _ = slint::invoke_from_event_loop(move || {
                {
                    let Some(ui) = cached_ui.upgrade() else { return; };
                    let Ok(mut active) = cached_active.lock() else { return; };
                    if !active.matches(&cached_token) { return; }
                    for (id, thumb) in cached_previews { active.previews.insert(id, thumb); }
                    if let Ok(page) = cached { apply_history(&ui, &mut active, page, 1); }
                }
            });
            let result = state.refresh_messages(&token.account, &token.chat, None, &host).await;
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
                    for id in &cache_ids {
                        if let Some(thumb) = cached_media_preview(&state, &token.account, &token.chat, *id).await {
                            fresh_previews.push((*id, thumb));
                        }
                    }
                    Ok((page, fresh_previews))
                }
                Err(error) => Err(error),
            };
            let _ = slint::invoke_from_event_loop(move || {
                {
                    let Some(ui) = ui.upgrade() else { return; };
                    let Ok(mut active) = active.lock() else { return; };
                    if !active.matches(&token) { return; }
                    ui.set_history_loading(false);
                    match result {
                        Ok((page, fresh_previews)) => {
                            for (id, thumb) in fresh_previews { active.previews.insert(id, thumb); }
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
        });
    });

    let ui_weak = ui.as_weak();
    let older_state = state.clone();
    let older_active = active.clone();
    let older_host = host.clone();
    let older_runtime = runtime.handle().clone();
    ui.on_load_older(move || {
        let Some(window) = ui_weak.upgrade() else { return; };
        if window.get_history_loading() { return; }
        let (token, before) = {
            let Ok(active) = older_active.lock() else { return; };
            let Some(token) = active.token() else { return; };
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
            let result = state.refresh_messages(&token.account, &token.chat, before, &host).await;
            let _ = slint::invoke_from_event_loop(move || {
                {
                    let Some(ui) = ui.upgrade() else { return; };
                    let Ok(mut active) = active.lock() else { return; };
                    if !active.matches(&token) { return; }
                    ui.set_history_loading(false);
                    match result {
                        Ok(page) => apply_history(&ui, &mut active, page, if before.is_some() { 2 } else { 0 }),
                        Err(error) => ui.set_error(error.message.into()),
                    }
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let attach_state = state.clone();
    let attach_runtime = runtime.handle().clone();
    let attach_active = active.clone();
    ui.on_attach_file(move || {
        let Some(token) = attach_active.lock().ok().and_then(|active| active.token()) else { return; };
        if ui_weak.upgrade().is_none_or(|ui| ui.get_busy()) { return; }
        let account = token.account.clone();
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
        }
        let state = attach_state.clone();
        let active = attach_active.clone();
        attach_runtime.spawn(async move {
            let path = tokio::task::spawn_blocking(|| rfd::FileDialog::new().pick_file())
                .await
                .ok()
                .flatten();
            let Some(path) = path else {
                let _ = slint::invoke_from_event_loop(move || {
                    {
                        let Some(ui) = ui.upgrade() else { return; };
                        let Ok(active) = active.lock() else { return; };
                        if active.matches(&token) { ui.set_busy(false); }
                    }
                });
                return;
            };
            let kind = media_kind(&path).to_string();
            let result = stage_media(
                native_host::State::new(&state),
                account,
                path.to_string_lossy().into_owned(),
                kind,
                "balanced".to_string(),
            )
            .await;
            let _ = slint::invoke_from_event_loop(move || {
                {
                    let Some(ui) = ui.upgrade() else { return; };
                    let Ok(mut active) = active.lock() else { return; };
                    if !active.matches(&token) { return; }
                    ui.set_busy(false);
                    match result {
                        Ok(asset) => {
                            active.attachment = Some((asset.id, asset.name.clone()));
                            ui.set_attachment_name(asset.name.into());
                            ui.set_has_attachment(true);
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let remove_active = active.clone();
    ui.on_remove_attachment(move || {
        if let Ok(mut active) = remove_active.lock() {
            active.attachment = None;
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
    ui.on_send_message(move |text| {
        let Some(window) = ui_weak.upgrade() else { return; };
        if window.get_busy() { return; }
        let mode = window.get_compose_mode();
        let target = window.get_selected_message();
        let (token, submitted, client_id, mut attachment, oldest) = {
            let mut active = match send_active.lock() {
                Ok(active) => active,
                Err(_) => return,
            };
            let Some(token) = active.token() else { return; };
            let submitted = composer(&window, &active);
            active.client_sequence = active.client_sequence.wrapping_add(1);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or_default();
            let attachment = active.attachment.clone();
            (
                token,
                submitted,
                format!("native-{nanos}-{}", active.client_sequence),
                attachment,
                active.history.messages.keys().next().copied(),
            )
        };
        let account = token.account.clone();
        let chat = token.chat.clone();
        if mode == 2 {
            attachment = None;
        }
        if text.is_empty() && attachment.is_none() {
            return;
        }
        let ui = ui_weak.clone();
        if let Ok(mut active) = send_active.lock() {
            if !active.sending.insert((account.clone(), chat.clone())) { return; }
        }
        // Keep the exact composer (including reply/edit/attachment) until the
        // backend accepts it. A failure no longer destroys the user's input.
        window.set_busy(true);
        window.set_error("".into());
        let state = send_state.clone();
        let host = send_host.clone();
        let clear_active = send_active.clone();
        send_runtime.spawn(async move {
            let caption = text.to_string();
            let reply_to = if mode == 1 && target > 0 {
                Some(target)
            } else {
                None
            };
            let result = if let Some((asset_id, _)) = attachment {
                queue_media(
                    native_host::State::new(&state),
                    host.clone(),
                    account.clone(),
                    chat.clone(),
                    client_id.clone(),
                    vec![asset_id],
                    caption,
                    "plain".into(),
                    reply_to,
                    false,
                )
                .await
                .map(|_| ())
            } else {
                match mode {
                    2 if target > 0 => state
                        .edit_message(&account, &chat, target, &text, None, &host)
                        .await
                        .map(|_| ()),
                    _ => state
                        .send_message(
                            &account, &chat, caption, &client_id, reply_to, false, None, false,
                            None, &host,
                        )
                        .await
                        .map(|_| ()),
                }
            };
            let page = if result.is_ok() {
                load_messages(&state, &account, &chat, oldest).await.ok()
            } else {
                None
            };
            let _ = slint::invoke_from_event_loop(move || {
                {
                    let Some(ui) = ui.upgrade() else { return; };
                    let Ok(mut active) = clear_active.lock() else { return; };
                    let key = (account, chat);
                    active.finish_send(&key, &submitted, result.is_ok());
                    let same_chat = active.account.as_deref() == Some(key.0.as_str())
                        && active.chat.as_deref() == Some(key.1.as_str());
                    if result.is_ok() {
                        if same_chat && composer(&ui, &active) == submitted {
                            active.attachment = None;
                            restore_composer(&ui, &ComposerState { target: -1, ..Default::default() });
                        }
                    }
                    if same_chat {
                        ui.set_busy(false);
                        if let Err(error) = result { ui.set_error(error.message.into()); }
                    }
                    if active.matches(&token) {
                        if let Some(page) = page { apply_history(&ui, &mut active, page, 0); }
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
    ui.on_select_message(move |message_id, outgoing, text| {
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
                active.attachment = None;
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
            let Ok(active) = delete_active.lock() else { return; };
            let Some(token) = active.token() else { return; };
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
                {
                    let Some(ui) = ui.upgrade() else { return; };
                    let Ok(mut active) = active.lock() else { return; };
                    if !active.matches(&token) { return; }
                    match result {
                        Ok(()) => {
                            if ui.get_selected_message() == message_id {
                                ui.set_selected_message(-1);
                                ui.set_compose_mode(0);
                                ui.set_reply_preview("".into());
                            }
                            if let Some(page) = rows { apply_history(&ui, &mut active, page, 0); }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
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
        let (visible, retained) = {
            let mut state = match folder_chats.lock() {
                Ok(state) => state,
                Err(_) => return,
            };
            state.folder = index;
            let retained = folder_active
                .lock()
                .ok()
                .and_then(|active| active.chat.clone());
            (filtered_chats(&state.rows, index), retained)
        };
        let selected = retained
            .as_ref()
            .and_then(|id| visible.iter().position(|chat| chat.id.as_str() == id))
            .map(|position| position as i32);
        ui.set_selected_folder(index);
        ui.set_chats(ModelRc::new(VecModel::from(visible)));
        if let Some(index) = selected {
            ui.set_selected_chat(index);
        } else {
            if let Ok(mut active) = folder_active.lock() {
                clear_conversation(&ui, &mut active);
            }
        }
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
        }
    });

    let live_ui = ui.as_weak();
    let live_state = state.clone();
    let live_active = active.clone();
    let live_chat_list = chat_list.clone();
    runtime.handle().spawn(async move {
        loop {
            let event = match live_events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    live_events_handle_conversation(&live_ui, &live_state, &live_active, &live_chat_list).await;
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
                        let Some(ui) = ui.upgrade() else { return; };
                        let Ok(active) = active.lock() else { return; };
                        let Some(chat_id) = payload.get("chat_id").and_then(|value| value.as_i64()) else { return; };
                        let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or_default();
                        let Some(current) = active.chat.as_deref() else { return; };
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
                    live_events_handle_conversation(&live_ui, &live_state, &live_active, &live_chat_list).await;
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

    let _database = database;
    let _runtime = runtime;
    ui.run()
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
        let Ok(active) = live_active.lock() else { return; };
        (active.account.clone(), active.token(), active.history.messages.keys().next().copied())
    }) else { return; };
    let chats = match live_state.get_chats(&account).await {
        Ok(chats) => chats,
        Err(_) => return,
    };
    let all_rows = chat_rows(chats);
    let page = if let Some(token) = &token {
        load_messages(live_state, &account, &token.chat, oldest).await.ok()
    } else { None };
    let ui = live_ui.clone();
    let active = live_active.clone();
    let chat_list = live_chat_list.clone();
    let _ = slint::invoke_from_event_loop(move || {
        {
            let Some(ui) = ui.upgrade() else { return; };
            let Ok(mut active) = active.lock() else { return; };
            let Ok(mut chat_list) = chat_list.lock() else { return; };
            if active.account.as_deref() != Some(account.as_str()) { return; }
            // Filter and select at application time, not before the await:
            // the user may have switched chat or folder in the meantime.
            chat_list.rows = all_rows;
            let rows = filtered_chats(&chat_list.rows, chat_list.folder);
            let selected_index = active.chat.as_ref().and_then(|id| rows.iter().position(|chat| chat.id.as_str() == id));
            ui.set_chats(ModelRc::new(VecModel::from(rows)));
            if let Some(index) = selected_index {
                ui.set_selected_chat(index as i32);
                if let Some(chat) = chat_list.rows.iter().find(|chat| active.chat.as_deref() == Some(chat.id.as_str())) {
                    active.read_outbox_max = chat.read_outbox_max;
                }
                if token.as_ref().is_some_and(|token| active.matches(token)) {
                    ui.set_typing(false);
                    if let Some(page) = page { apply_history(&ui, &mut active, page, 0); }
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
