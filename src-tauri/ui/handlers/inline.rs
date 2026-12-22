//! Inline bot queries, location sending, story interactions, and gifts.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{
    apply_history, current_account, current_token, load_messages, spawn_inline_query,
};
use crate::handlers::UiContext;
use crate::{AppWindow, GiftRow};

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext) {
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let iq_state = state.clone();
        let iq_host = host.clone();
        let iq_active = active.clone();
        let iq_ui = ui.as_weak();
        let iq_handle = runtime.clone();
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
        let ip_handle = runtime.clone();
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
        let loc_handle = runtime.clone();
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
        let sr_handle = runtime.clone();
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
        let spin_handle = runtime.clone();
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
        let srp_handle = runtime.clone();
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
        let lg_handle = runtime.clone();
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
        let sg_handle = runtime.clone();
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
}
