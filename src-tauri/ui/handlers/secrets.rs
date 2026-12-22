//! Secret chats use an independent composer, outside the cloud draft and outbox paths.
use super::{secret_scope::Scope, UiContext};
use crate::{
    app::{current_account, current_token},
    AppWindow, SecretLine, SecretRow,
};
use rustgram::telegram::{
    secret_chats::{EncryptedChatState, SecretChat},
    TelegramState,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::sync::{Arc, Mutex};

const TIMER_SECONDS: [i32; 8] = [0, 5, 10, 30, 60, 3600, 86400, 604800];

fn focused(ui: &AppWindow) -> bool {
    if !ui.window().is_visible()
        || ui.window().is_minimized()
        || ui.get_streamer_mode()
        || ui.get_app_locked()
        || !ui.get_secret_open()
    {
        return false;
    }
    #[cfg(windows)]
    {
        // SAFETY: GetForegroundWindow takes no arguments. Compare the opaque handle only.
        let foreground =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        !foreground.is_null()
            && rustgram::local_data::platform::own_window_hwnd() == Some(foreground as usize)
    }
    #[cfg(not(windows))]
    {
        ui.get_secret_input_focused()
    }
}

fn title(ui: &AppWindow, user: i64) -> String {
    let id = user.to_string();
    ui.get_chats()
        .iter()
        .find(|c| c.id.as_str() == id)
        .map_or_else(|| format!("ID {user}"), |c| format!("{} · {user}", c.title))
}

fn reset(ui: &AppWindow) {
    ui.set_secret_busy(false);
    ui.set_secret_draft("".into());
    ui.set_secret_title("".into());
    ui.set_secret_error("".into());
    ui.set_secret_lines(ModelRc::default());
    ui.set_secret_rows(ModelRc::default());
    ui.set_secret_page("inbox".into());
}

fn refresh(ui: &AppWindow, state: &TelegramState, scope: &Scope, chats: &[SecretChat]) {
    if ui.get_secret_page() == "inbox" {
        let rows: Vec<_> = chats
            .iter()
            .map(|chat| SecretRow {
                id: chat.chat_id as i32,
                title: title(ui, chat.user_id).into(),
                ready: chat.state == EncryptedChatState::Ready,
                incoming: !chat.originator,
            })
            .collect();
        if !ui.get_secret_rows().iter().eq(rows.iter().cloned()) {
            ui.set_secret_rows(ModelRc::new(VecModel::from(rows)));
        }
        return;
    }
    if ui.get_secret_page() == "start" {
        return;
    }
    let Some(chat) = chats.iter().find(|c| c.chat_id == scope.id) else {
        reset(ui);
        return;
    };
    ui.set_secret_title(title(ui, chat.user_id).into());
    if chat.state == EncryptedChatState::Ready {
        ui.set_secret_page(if chat.read_only { "read-only" } else { "ready" }.into());
        ui.set_secret_ttl(chat.ttl);
        if !ui.get_secret_busy() {
            ui.set_secret_timer_index(
                TIMER_SECONDS
                    .iter()
                    .position(|&n| n == chat.ttl)
                    .map_or(-1, |i| i as i32),
            );
        }
        let lines: Vec<_> = state
            .secret_chat(&scope.account)
            .map(|manager| manager.visible_messages(scope.id, focused(ui)))
            .unwrap_or_default()
            .into_iter()
            .map(|m| SecretLine {
                remaining: m.remaining().map_or(-1, |seconds| seconds as i32),
                timed: m.ttl > 0,
                body: m.text.into(),
                outgoing: m.outgoing,
            })
            .collect();
        if !ui.get_secret_lines().iter().eq(lines.iter().cloned()) {
            ui.set_secret_lines(ModelRc::new(VecModel::from(lines)));
        }
    } else {
        ui.set_secret_page(
            if chat.originator {
                "waiting"
            } else {
                "incoming"
            }
            .into(),
        );
    }
}

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext) {
    let scope = Arc::new(Mutex::new(Scope::new("", 0, 0)));
    let weak = ui.as_weak();
    let active = ctx.active.clone();
    let state = ctx.state.clone();
    let current = scope.clone();
    ui.on_secret_refresh(move || {
        let Some(ui) = weak.upgrade() else { return };
        let account = current_account(&active).unwrap_or_default();
        let mut chats = state.list_secret_chats(&account);
        chats.sort_by_key(|c| {
            (
                c.originator || c.state != EncryptedChatState::Pending,
                c.chat_id,
            )
        });
        ui.set_secret_pending(
            chats
                .iter()
                .any(|c| !c.originator && c.state == EncryptedChatState::Pending),
        );
        if !ui.get_secret_open() {
            return;
        }
        let view = current.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if account != view.account || ui.get_app_locked() || !ui.get_signed_in() {
            ui.invoke_secret_action("close".into(), 0);
        } else if !ui.get_secret_busy()
            || matches!(ui.get_secret_page().as_str(), "ready" | "read-only")
        {
            refresh(&ui, &state, &view, &chats);
        }
    });

    let weak = ui.as_weak();
    let active = ctx.active.clone();
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let runtime = ctx.runtime.clone();
    ui.on_secret_action(move |action, id| {
        let Some(ui) = weak.upgrade() else { return };
        // clear_conversation already holds the active chat lock when closing.
        let account = if action == "close" {
            String::new()
        } else {
            current_account(&active).unwrap_or_default()
        };
        let mut view = scope.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if action == "close"
            || account.is_empty()
            || !ui.get_signed_in()
            || ui.get_app_locked()
            || (ui.get_secret_open() && view.account != account)
        {
            *scope.lock().unwrap_or_else(|e| e.into_inner()) = Scope::new("", 0, view.epoch + 1);
            ui.set_secret_open(false);
            ui.set_secret_pending(false);
            reset(&ui);
            return;
        }
        if ui.get_secret_busy() {
            return;
        }
        if matches!(action.as_str(), "inbox" | "private" | "select") {
            if state.secret_chat(&account).is_none() {
                ui.set_error("Secret chats are unavailable. Check the connection and local storage before trying again.".into());
                return;
            }
            let mut selected = i64::from(id);
            let mut page = if action == "inbox" {
                "inbox"
            } else {
                "waiting"
            };
            let mut heading = String::new();
            if action == "private" {
                let Some(token) = current_token(&active).filter(|t| t.account == account) else {
                    return;
                };
                let Some(user) = token.chat.parse::<i64>().ok().filter(|id| *id > 0) else {
                    return;
                };
                let chats: Vec<_> = state
                    .list_secret_chats(&account)
                    .into_iter()
                    // Legacy history stays accessible through the sidebar inbox.
                    .filter(|chat| chat.user_id == user && !chat.read_only)
                    .collect();
                match chats.as_slice() {
                    [] => {
                        page = "start";
                        selected = user;
                        heading = title(&ui, user);
                    }
                    [chat] => selected = chat.chat_id,
                    _ => page = "inbox",
                }
            }
            *scope.lock().unwrap_or_else(|e| e.into_inner()) =
                Scope::new(&account, selected, view.epoch + 1);
            reset(&ui);
            ui.set_secret_title(heading.into());
            ui.set_secret_page(page.into());
            ui.set_secret_open(true);
            ui.invoke_secret_refresh();
            return;
        }
        if !ui.get_secret_open() || view.account != account {
            return;
        }
        let page = ui.get_secret_page();
        let text = match (action.as_str(), page.as_str()) {
            ("send", "ready") if !ui.get_secret_draft().trim().is_empty() => {
                ui.get_secret_draft().to_string()
            }
            ("timer", "ready") if TIMER_SECONDS.get(id as usize).is_some()=>String::new(),
            ("request", "start")
            | ("accept", "incoming")
            | ("discard", "incoming" | "waiting" | "ready" | "read-only") => String::new(),
            _ => return,
        };
        ui.set_secret_busy(true);
        ui.set_secret_error("".into());
        let state = state.clone();
        let host = host.clone();
        let active = active.clone();
        let scope = scope.clone();
        let weak = weak.clone();
        let action = action.to_string();
        runtime.spawn(async move {
            let result = match action.as_str() {
                "timer"=>match state.secret_chat(&account){
                    Some(manager)=>manager.set_timer(view.id,TIMER_SECONDS[id as usize]).await.map(|()|view.id),
                    None=>Err("Secret chat unavailable".into()),
                },
                "request" => state
                    .request_secret_chat(&account, view.id, &host)
                    .await
                    .map(|(chat, _)| chat.chat_id),
                "accept" => state
                    .accept_secret_chat(&account, view.id)
                    .await
                    .map(|chat| chat.chat_id),
                "send" => state
                    .send_secret_message(&account, view.id, &text)
                    .await
                    .map(|_| view.id),
                _ => state
                    .discard_secret_chat(&account, view.id)
                    .await
                    .map(|()| view.id),
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                let current = scope.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if view != current
                    || !ui.get_secret_open()
                    || current_account(&active).as_deref() != Some(account.as_str())
                    || ui.get_app_locked()
                {
                    return;
                }
                ui.set_secret_busy(false);
                if action == "send" && view.clear_draft(&current, result.is_ok()) {
                    ui.set_secret_draft("".into());
                }
                match result {
                    Ok(_) if action == "discard" => {
                        reset(&ui);
                    }
                    Ok(chat_id) => {
                        view.id = chat_id;
                        *scope.lock().unwrap_or_else(|e| e.into_inner()) = view;
                        if action == "request" {
                            ui.set_secret_page("waiting".into());
                        }
                    }
                    Err(error) => ui.set_secret_error(error.into()),
                }
                ui.invoke_secret_refresh();
            });
        });
    });
}
