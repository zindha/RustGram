//! Chat organization (bulk select, pin/mute/archive/favorite, custom
//! categories) and message actions (reactions, forward, pin, copy, save,
//! translate, transcribe, inline keyboard buttons, bot commands/profile).

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{
    apply_history, copy_to_clipboard, create_miniapp_webview, current_account, current_token,
    load_chats, load_messages, open_url_external, refresh_visible, show_chats, spawn_inline_query,
    spawn_load_categories,
};
use crate::handlers::UiContext;
use crate::media_thumb::{decode_image, thumb_to_image};
use crate::{AppWindow, CommandRow};

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext, chat_list: crate::app::SharedChatList) {
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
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
        let bulk_handle = runtime.clone();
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
        let act_handle = runtime.clone();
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
        let cat_handle = runtime.clone();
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
        let cat_handle = runtime.clone();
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
        let cat_handle = runtime.clone();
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
        let cat_handle = runtime.clone();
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
        let react_handle = runtime.clone();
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
        let fwd_handle = runtime.clone();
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
        let pin_handle = runtime.clone();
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
        let save_handle = runtime.clone();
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
        let tr_handle = runtime.clone();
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
        let ts_handle = runtime.clone();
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
        let btn_handle = runtime.clone();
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
        let cmds_handle = runtime.clone();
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
                ui.set_bot_open(false);
            }
        });
    }
    {
        let bot_state = state.clone();
        let bot_active = active.clone();
        let bot_ui = ui.as_weak();
        let bot_handle = runtime.clone();
        ui.on_load_bot_profile(move || {
            let Some(token) = current_token(&bot_active) else {
                return;
            };
            let Ok(user_id) = token.chat.parse::<i64>() else {
                return;
            };
            let state2 = bot_state.clone();
            let ui2 = bot_ui.clone();
            let active2 = bot_active.clone();
            bot_handle.spawn(async move {
                let profile = rustgram::telegram::contacts::get_user_profile(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    user_id.to_string(),
                )
                .await;
                let details = state2.bot_details(&token.account, user_id).await;
                let thumb = match &profile {
                    Ok(profile) => match &profile.photo {
                        Some(asset) => {
                            let bytes = rustgram::telegram::media_store::read_media_chunk(
                                native_host::State::new(&state2),
                                token.account.clone(),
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
                    if current_token(&active2).as_ref() != Some(&token) {
                        return;
                    }
                    let mut failed = false;
                    match profile {
                        Ok(profile) => {
                            ui.set_bot_id(profile.user.id.clone().into());
                            ui.set_bot_name(profile.user.display_name.clone().into());
                            ui.set_bot_username(
                                profile.user.username.clone().unwrap_or_default().into(),
                            );
                            ui.set_bot_bio(profile.bio.clone().unwrap_or_default().into());
                            ui.set_bot_verified(profile.user.is_verified);
                            ui.set_bot_blocked(profile.user.is_blocked);
                            ui.set_bot_is_contact(profile.user.is_contact);
                            ui.set_bot_common(
                                profile
                                    .common_chats_count
                                    .map(|count| format!("{count} chats in common"))
                                    .unwrap_or_default()
                                    .into(),
                            );
                            match thumb {
                                Some(thumb) => {
                                    ui.set_bot_photo_image(thumb_to_image(&thumb));
                                    ui.set_bot_has_photo(true);
                                }
                                None => ui.set_bot_has_photo(false),
                            }
                        }
                        Err(error) => {
                            failed = true;
                            ui.set_error(error.into());
                        }
                    }
                    match details {
                        Ok(details) => {
                            ui.set_bot_description(details.description.unwrap_or_default().into());
                            ui.set_bot_commands(ModelRc::new(VecModel::from(
                                details
                                    .commands
                                    .into_iter()
                                    .map(|command| CommandRow {
                                        command: command.command.into(),
                                        description: command.description.into(),
                                    })
                                    .collect::<Vec<_>>(),
                            )));
                        }
                        Err(error) => {
                            if !failed {
                                ui.set_error(error.into());
                            }
                        }
                    }
                    ui.set_bot_loading(false);
                });
            });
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
}
