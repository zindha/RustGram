//! Ghost-mode completion: anti-recall toggle, per-chat ghost exception, and
//! the local edit/delete history.

use slint::ComponentHandle;

use crate::app::{current_account, current_token};
use crate::handlers::UiContext;
use crate::AppWindow;

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext) {
    let state = ctx.state.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let ar_state = state.clone();
        let ar_active = active.clone();
        let ar_ui = ui.as_weak();
        let ar_handle = runtime.clone();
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
        let gt_handle = runtime.clone();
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
}
