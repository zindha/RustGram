//! Call video frames and screen sharing.

use slint::ComponentHandle;

use crate::app::{current_account, rgb_to_image};
use crate::handlers::UiContext;
use crate::AppWindow;

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext) {
    {
        let cf_state = ctx.state.clone();
        let cf_active = ctx.active.clone();
        let cf_ui = ui.as_weak();
        ui.on_call_frame_tick(move || {
            let Some(ui) = cf_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&cf_active) else {
                return;
            };
            // Group calls render from the group runtime; 1:1 calls from the
            // private one. The open panel's direction picks the source.
            let group = ui.get_call_open() && ui.get_call_direction() == "group";
            let (remote, local) = if group {
                (
                    cf_state.group_call_frame(&account, false),
                    cf_state.group_call_frame(&account, true),
                )
            } else {
                (
                    cf_state.call_frame(&account, false),
                    cf_state.call_frame(&account, true),
                )
            };
            if let Some((w, h, rgb)) = remote {
                if w > 0 && h > 0 && rgb.len() == (w * h * 3) as usize {
                    ui.set_call_remote_image(rgb_to_image(&rgb, w, h));
                    ui.set_call_has_remote(true);
                }
            }
            if let Some((w, h, rgb)) = local {
                if w > 0 && h > 0 && rgb.len() == (w * h * 3) as usize {
                    ui.set_call_local_image(rgb_to_image(&rgb, w, h));
                    ui.set_call_has_local(true);
                }
            }
        });
    }
    {
        let ss_state = ctx.state.clone();
        let ss_active = ctx.active.clone();
        let ss_ui = ui.as_weak();
        let ss_handle = ctx.runtime.clone();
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
}
