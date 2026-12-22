//! Outbox delivery controls: retry or cancel a queued message.

use slint::ComponentHandle;

use crate::app::{current_token, refresh_delivery};
use crate::handlers::UiContext;
use crate::AppWindow;

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext) {
    let weak = ui.as_weak();
    let active = ctx.active.clone();
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let handle = ctx.runtime.clone();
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
