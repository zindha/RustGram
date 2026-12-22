//! Rich message media actions: external links, poll add/stop, paid media
//! unlock, checklist tasks and checklist sending.

use slint::ComponentHandle;

use crate::app::{apply_history, current_token, load_messages, open_url_external};
use crate::handlers::UiContext;
use crate::AppWindow;

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext) {
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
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
        let pa_handle = runtime.clone();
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
        let sp_handle = runtime.clone();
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
        let up_handle = runtime.clone();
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
        let tt_handle = runtime.clone();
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
        let cl_handle = runtime.clone();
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
}
