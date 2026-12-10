slint::include_modules!();

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rustgram::local_data;
use rustgram::telegram::media_store::stage_media;
use rustgram::telegram::uploads::queue_media;
use rustgram::telegram::{
    ApiError, LoginRequest, LoginResponse, LoginStatus, SecretString, TelegramState,
};
use animato::{Easing, Tween, Update};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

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

#[derive(Default)]
struct ActiveChat {
    account: Option<String>,
    chat: Option<String>,
    attachment: Option<(String, String)>,
    client_sequence: u64,
}

type SharedActiveChat = Arc<Mutex<ActiveChat>>;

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

fn message_rows(messages: Vec<rustgram::telegram::cache::ConversationMessage>) -> Vec<MessageRow> {
    messages
        .into_iter()
        .map(|message| {
            let text = match (message.document_name.as_deref().map(media_label), message.text.is_empty()) {
                (Some(label), true) => format!("{} · {}", label, message.document_name.unwrap_or_default()),
                (Some(label), false) => format!("{} — {}", label, message.text),
                (None, _) => message.text,
            };
            let span = (text.chars().count() as f32 * 7.2 + 36.0).clamp(160.0, 560.0) as i32;
            MessageRow {
                id: message.id,
                span,
                text: text.into(),
                meta: message_meta(message.date).into(),
                outgoing: message.outgoing,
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
) -> Result<Vec<MessageRow>, String> {
    let page = state.get_messages(account, chat, None).await?;
    Ok(message_rows(page.messages))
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
    } else {
        ui.set_selected_chat(-1);
        ui.set_chat_title("Select a conversation".into());
        ui.set_chat_kind("".into());
        ui.set_chat_initials("".into());
        ui.set_messages(ModelRc::new(VecModel::from(Vec::<MessageRow>::new())));
    }

    if let Ok(mut state) = chat_list.lock() {
        state.rows = chats;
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
    let state = Arc::new(TelegramState::new(Ok(data_dir), pool));
    let (sender, _) = tokio::sync::broadcast::channel(256);
    let host = native_host::AppHandle::new(sender);
    let mut live_events = host.subscribe();
    let active: SharedActiveChat = Arc::new(Mutex::new(ActiveChat::default()));
    let chat_list: SharedChatList = Arc::new(Mutex::new(ChatListState::default()));

    let ui = AppWindow::new()?;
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
    ui.on_select_chat(move |index| {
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
            )
        };
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_selected_chat(index);
            ui.set_chat_title(account_chat.2.clone().into());
            ui.set_chat_initials(account_chat.3.clone().into());
            ui.set_chat_tint(account_chat.4);
            ui.set_chat_kind("Telegram".into());
            ui.set_has_attachment(false);
            ui.set_attachment_name("".into());
            ui.set_busy(true);
            ui.set_error("".into());
        }
        if let Ok(mut active) = select_active.lock() {
            active.chat = Some(account_chat.1.clone());
            active.attachment = None;
        }
        let state = select_state.clone();
        let runtime = select_runtime.clone();
        runtime.spawn(async move {
            let result = load_messages(&state, &account_chat.0, &account_chat.1).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_busy(false);
                    match result {
                        Ok(rows) => ui.set_messages(ModelRc::new(VecModel::from(rows))),
                        Err(error) => ui.set_error(error.into()),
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
        let Some(account) = attach_active
            .lock()
            .ok()
            .and_then(|active| active.account.clone())
        else {
            return;
        };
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
                    if let Some(ui) = ui.upgrade() {
                        ui.set_busy(false);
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
                if let Some(ui) = ui.upgrade() {
                    ui.set_busy(false);
                    match result {
                        Ok(asset) => {
                            if let Ok(mut active) = active.lock() {
                                active.attachment = Some((asset.id, asset.name.clone()));
                            }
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
        let (mode, target) = ui_weak
            .upgrade()
            .map(|ui| (ui.get_compose_mode(), ui.get_selected_message()))
            .unwrap_or((0, -1));
        let (account, chat, client_id, mut attachment) = {
            let mut active = match send_active.lock() {
                Ok(active) => active,
                Err(_) => return,
            };
            let (Some(account), Some(chat)) = (active.account.clone(), active.chat.clone()) else {
                return;
            };
            active.client_sequence = active.client_sequence.wrapping_add(1);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or_default();
            let attachment = active.attachment.clone();
            (
                account,
                chat,
                format!("native-{nanos}-{}", active.client_sequence),
                attachment,
            )
        };
        if mode == 2 {
            attachment = None;
        }
        if text.is_empty() && attachment.is_none() {
            return;
        }
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
            ui.set_draft("".into());
        }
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
            let rows = if result.is_ok() {
                load_messages(&state, &account, &chat).await.ok()
            } else {
                None
            };
            if result.is_ok() {
                if let Ok(mut active) = clear_active.lock() {
                    active.attachment = None;
                }
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_busy(false);
                    if let Err(error) = result {
                        ui.set_error(error.message.into());
                    } else {
                        ui.set_compose_mode(0);
                        ui.set_reply_preview("".into());
                        ui.set_selected_message(-1);
                        ui.set_confirm_delete(false);
                        ui.set_has_attachment(false);
                        ui.set_attachment_name("".into());
                    }
                    if let Some(rows) = rows {
                        ui.set_messages(ModelRc::new(VecModel::from(rows)));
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
        let (account, chat) = {
            let active = match delete_active.lock() {
                Ok(active) => active,
                Err(_) => return,
            };
            let (Some(account), Some(chat)) = (active.account.clone(), active.chat.clone()) else {
                return;
            };
            (account, chat)
        };
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_confirm_delete(false);
            ui.set_error("".into());
        }
        let state = delete_state.clone();
        let host = delete_host.clone();
        delete_runtime.spawn(async move {
            let result = state
                .delete_message(&account, &chat, message_id, for_everyone, &host)
                .await;
            let rows = if result.is_ok() {
                load_messages(&state, &account, &chat).await.ok()
            } else {
                None
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    match result {
                        Ok(()) => {
                            ui.set_selected_message(-1);
                            ui.set_compose_mode(0);
                            ui.set_reply_preview("".into());
                            if let Some(rows) = rows {
                                ui.set_messages(ModelRc::new(VecModel::from(rows)));
                            }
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
                active.chat = None;
            }
            ui.set_selected_chat(-1);
            ui.set_chat_title("Select a conversation".into());
            ui.set_chat_kind("".into());
            ui.set_chat_initials("".into());
            ui.set_messages(ModelRc::new(VecModel::from(Vec::<MessageRow>::new())));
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
            match live_events.recv().await {
                Ok(event) if event.name == "telegram://conversation" => {}
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            while live_events.try_recv().is_ok() {}

            let (Some(account), selected_chat) = ({
                let active = match live_active.lock() {
                    Ok(active) => active,
                    Err(_) => break,
                };
                (active.account.clone(), active.chat.clone())
            }) else {
                continue;
            };
            let chats = match live_state.get_chats(&account).await {
                Ok(chats) => chats,
                Err(_) => continue,
            };
            let all_rows = chat_rows(chats);
            let folder = live_chat_list
                .lock()
                .map(|state| state.folder)
                .unwrap_or(0);
            let rows = filtered_chats(&all_rows, folder);
            if let Ok(mut state) = live_chat_list.lock() {
                state.rows = all_rows;
            }
            let selected_index = selected_chat
                .as_ref()
                .and_then(|id| rows.iter().position(|chat| chat.id.as_str() == id));
            if selected_chat.is_some() && selected_index.is_none() {
                if let Ok(mut active) = live_active.lock() {
                    active.chat = None;
                }
            }
            let messages = if let Some(index) = selected_index {
                let chat = rows[index].id.to_string();
                live_state
                    .get_messages(&account, &chat, None)
                    .await
                    .ok()
                    .map(|page| message_rows(page.messages))
            } else {
                None
            };
            let ui = live_ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_chats(ModelRc::new(VecModel::from(rows)));
                    match selected_index {
                        Some(index) => ui.set_selected_chat(index as i32),
                        None => {
                            ui.set_selected_chat(-1);
                            ui.set_messages(ModelRc::new(VecModel::from(Vec::<MessageRow>::new())));
                            ui.set_chat_title("Select a conversation".into());
                            ui.set_chat_kind("".into());
                            ui.set_chat_initials("".into());
                        }
                    }
                    if let Some(messages) = messages {
                        ui.set_messages(ModelRc::new(VecModel::from(messages)));
                    }
                }
            });
        }
    });

    let _database = database;
    let _runtime = runtime;
    ui.run()
}
