//! Bookmarks, multi-select message actions, and per-chat auto-translate.

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::{
    apply_history, chat_time, copy_to_clipboard, current_account, current_token, load_messages,
    rebuild_rows,
};
use crate::handlers::UiContext;
use crate::{AppWindow, BookmarkRow};

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext) {
    let state = ctx.state.clone();
    let active = ctx.active.clone();
    let host = ctx.host.clone();
    let runtime = ctx.runtime.clone();
    {
        let bm_state = state.clone();
        let bm_active = active.clone();
        let bm_ui = ui.as_weak();
        let bm_handle = runtime.clone();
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
        let ob_handle = runtime.clone();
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
        let bk_handle = runtime.clone();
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
        let ba_handle = runtime.clone();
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
        let at_handle = runtime.clone();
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
}
