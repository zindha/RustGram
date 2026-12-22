//! Polls, the media viewer, calls, and chat-scoped/contact search.

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::{
    apply_call_snapshot, apply_history, avatar_tint, current_account, current_token, initials,
    load_messages, message_rows, search_rows, show_viewer_at, spawn_poll_vote, PollVoteJob,
};
use crate::handlers::UiContext;
use crate::media_thumb::{cached_media_preview, has_previewable_media, media_info_for};
use crate::playback::stop_video_playback;
use crate::{AppWindow, ContactRow};

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext, playback_dir: &std::path::Path) {
    let playback_dir = playback_dir.to_path_buf();
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let vote_state = state.clone();
        let vote_host = host.clone();
        let vote_active = active.clone();
        let vote_ui = ui.as_weak();
        let vote_handle = runtime.clone();
        ui.on_vote_poll(move |message_id, option| {
            let Some(token) = current_token(&vote_active) else {
                return;
            };
            let (multiple, closed, oldest) = {
                let Ok(active_ref) = vote_active.lock() else {
                    return;
                };
                let Some(message) = active_ref.history.messages.get(&message_id) else {
                    return;
                };
                let Some(poll) = &message.poll else {
                    return;
                };
                (
                    poll.multiple,
                    poll.closed,
                    active_ref.history.messages.keys().next().copied(),
                )
            };
            if closed {
                return;
            }
            if multiple {
                let rows = {
                    let Ok(mut active_ref) = vote_active.lock() else {
                        return;
                    };
                    let entry = active_ref.poll_choices.entry(message_id).or_default();
                    if entry.contains(&option) {
                        entry.retain(|value| *value != option);
                    } else {
                        entry.push(option);
                    }
                    message_rows(
                        active_ref.history.messages.values().cloned().collect(),
                        active_ref.read_outbox_max,
                        &active_ref.previews,
                        &active_ref.poll_choices,
                        &active_ref.media_info,
                        &active_ref.msg_bulk,
                        &active_ref.translations,
                    )
                };
                if let Some(ui) = vote_ui.upgrade() {
                    ui.invoke_prepare_message_update(0);
                    ui.set_messages(ModelRc::new(VecModel::from(rows)));
                }
                return;
            }
            if let Ok(mut active_ref) = vote_active.lock() {
                active_ref.poll_choices.insert(message_id, vec![option]);
            }
            spawn_poll_vote(
                &vote_handle,
                PollVoteJob {
                    state: vote_state.clone(),
                    host: vote_host.clone(),
                    active: vote_active.clone(),
                    ui_weak: vote_ui.clone(),
                    token,
                    message_id,
                    positions: vec![option as u32],
                    oldest,
                },
            );
        });
    }
    {
        let submit_state = state.clone();
        let submit_host = host.clone();
        let submit_active = active.clone();
        let submit_ui = ui.as_weak();
        let submit_handle = runtime.clone();
        ui.on_submit_poll_vote(move |message_id| {
            let Some(token) = current_token(&submit_active) else {
                return;
            };
            let (positions, oldest) = {
                let Ok(active_ref) = submit_active.lock() else {
                    return;
                };
                let positions: Vec<i32> = active_ref
                    .poll_choices
                    .get(&message_id)
                    .cloned()
                    .unwrap_or_default();
                (
                    positions,
                    active_ref.history.messages.keys().next().copied(),
                )
            };
            if positions.is_empty() {
                if let Some(ui) = submit_ui.upgrade() {
                    ui.set_notice("Choose at least one option first.".into());
                }
                return;
            }
            spawn_poll_vote(
                &submit_handle,
                PollVoteJob {
                    state: submit_state.clone(),
                    host: submit_host.clone(),
                    active: submit_active.clone(),
                    ui_weak: submit_ui.clone(),
                    token,
                    message_id,
                    positions: positions.into_iter().map(|value| value as u32).collect(),
                    oldest,
                },
            );
        });
    }
    {
        let poll_state = state.clone();
        let poll_host = host.clone();
        let poll_active = active.clone();
        let poll_ui = ui.as_weak();
        let poll_handle = runtime.clone();
        ui.on_submit_poll(move || {
            let Some(ui) = poll_ui.upgrade() else {
                return;
            };
            let Some(token) = current_token(&poll_active) else {
                return;
            };
            let question = ui.get_poll_question().trim().to_string();
            let options: Vec<String> = [
                ui.get_poll_opt_a(),
                ui.get_poll_opt_b(),
                ui.get_poll_opt_c(),
                ui.get_poll_opt_d(),
            ]
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
            if question.is_empty() || options.len() < 2 {
                ui.set_error("A poll needs a question and at least two options.".into());
                return;
            }
            let anonymous = ui.get_poll_anonymous();
            let multiple = ui.get_poll_multiple();
            let quiz = ui.get_poll_quiz();
            let correct = if quiz {
                Some(vec![
                    ui.get_poll_correct().clamp(0, options.len() as i32 - 1) as u32,
                ])
            } else {
                None
            };
            let explanation_raw = ui.get_poll_explanation().trim().to_string();
            let explanation = if explanation_raw.is_empty() {
                None
            } else {
                Some(explanation_raw)
            };
            let oldest = {
                poll_active
                    .lock()
                    .ok()
                    .and_then(|active_ref| active_ref.history.messages.keys().next().copied())
            };
            let state2 = poll_state.clone();
            let host2 = poll_host.clone();
            let active2 = poll_active.clone();
            let ui2 = poll_ui.clone();
            poll_handle.spawn(async move {
                let result = state2
                    .send_poll(
                        &token.account,
                        &token.chat,
                        &question,
                        options,
                        anonymous,
                        multiple,
                        correct,
                        explanation,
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
                            ui.set_poll_open(false);
                            ui.set_poll_question("".into());
                            ui.set_poll_opt_a("".into());
                            ui.set_poll_opt_b("".into());
                            ui.set_poll_opt_c("".into());
                            ui.set_poll_opt_d("".into());
                            ui.set_poll_explanation("".into());
                            ui.set_poll_correct(0);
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

    // --- Media viewer: full-size image with prev/next through the history. ---
    {
        let media_state = state.clone();
        let media_active = active.clone();
        let media_ui = ui.as_weak();
        let media_handle = runtime.clone();
        let media_dir = playback_dir.clone();
        ui.on_open_media(move |message_id| {
            let Some(token) = current_token(&media_active) else {
                return;
            };
            {
                let Ok(mut active_ref) = media_active.lock() else {
                    return;
                };
                let mut ids: Vec<i32> = active_ref
                    .history
                    .messages
                    .values()
                    .filter(|message| has_previewable_media(message))
                    .map(|message| message.id)
                    .collect();
                if !ids.contains(&message_id) {
                    ids = vec![message_id];
                }
                active_ref.viewer_pos = ids.iter().position(|id| *id == message_id).unwrap_or(0);
                active_ref.viewer_ids = ids;
            }
            show_viewer_at(
                &media_handle,
                media_state.clone(),
                media_active.clone(),
                media_ui.clone(),
                token,
                media_dir.clone(),
            );
        });
    }
    {
        let prev_active = active.clone();
        let prev_state = state.clone();
        let prev_ui = ui.as_weak();
        let prev_handle = runtime.clone();
        let prev_dir = playback_dir.clone();
        ui.on_media_prev(move || {
            let Some(token) = current_token(&prev_active) else {
                return;
            };
            {
                let Ok(mut active_ref) = prev_active.lock() else {
                    return;
                };
                active_ref.viewer_pos = active_ref.viewer_pos.saturating_sub(1);
            }
            show_viewer_at(
                &prev_handle,
                prev_state.clone(),
                prev_active.clone(),
                prev_ui.clone(),
                token,
                prev_dir.clone(),
            );
        });
    }
    {
        let next_active = active.clone();
        let next_state = state.clone();
        let next_ui = ui.as_weak();
        let next_handle = runtime.clone();
        let next_dir = playback_dir.clone();
        ui.on_media_next(move || {
            let Some(token) = current_token(&next_active) else {
                return;
            };
            {
                let Ok(mut active_ref) = next_active.lock() else {
                    return;
                };
                if active_ref.viewer_pos + 1 < active_ref.viewer_ids.len() {
                    active_ref.viewer_pos += 1;
                }
            }
            show_viewer_at(
                &next_handle,
                next_state.clone(),
                next_active.clone(),
                next_ui.clone(),
                token,
                next_dir.clone(),
            );
        });
    }
    {
        let close_ui = ui.as_weak();
        let close_active = active.clone();
        ui.on_close_viewer(move || {
            if let Ok(active_ref) = close_active.lock() {
                stop_video_playback(&active_ref.playback, &active_ref.playback_engine);
            }
            if let Some(ui) = close_ui.upgrade() {
                ui.set_viewer_open(false);
                ui.set_viewer_is_video(false);
                ui.set_viewer_playing(false);
            }
        });
    }

    // --- Calls: start/answer/end/mute through the ntgcalls backend. ---
    {
        let call_state = state.clone();
        let call_host = host.clone();
        let call_active = active.clone();
        let call_ui = ui.as_weak();
        let call_handle = runtime.clone();
        ui.on_start_call(move |video| {
            let Some(token) = current_token(&call_active) else {
                return;
            };
            let Some(user_id) = token.chat.parse::<i64>().ok().filter(|id| *id > 0) else {
                if let Some(ui) = call_ui.upgrade() {
                    ui.set_error("Voice and video calls are available in private chats.".into());
                }
                return;
            };
            let title = call_ui
                .upgrade()
                .map(|ui| ui.get_chat_title().to_string())
                .unwrap_or_default();
            let state2 = call_state.clone();
            let host2 = call_host.clone();
            let ui2 = call_ui.clone();
            call_handle.spawn(async move {
                let result = state2
                    .start_call(&token.account, user_id, video, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &title),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let join_state = state.clone();
        let join_host = host.clone();
        let join_active = active.clone();
        let join_ui = ui.as_weak();
        let join_handle = runtime.clone();
        ui.on_join_group_call(move |video| {
            let Some(token) = current_token(&join_active) else {
                return;
            };
            let Ok(chat_id) = token.chat.parse::<i64>() else {
                return;
            };
            let title = join_ui
                .upgrade()
                .map(|ui| ui.get_chat_title().to_string())
                .unwrap_or_default();
            let state2 = join_state.clone();
            let host2 = join_host.clone();
            let ui2 = join_ui.clone();
            join_handle.spawn(async move {
                let result = state2
                    .join_group_call(&token.account, chat_id, video, false, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &title),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let answer_state = state.clone();
        let answer_active = active.clone();
        let answer_ui = ui.as_weak();
        let answer_handle = runtime.clone();
        ui.on_answer_call(move |video| {
            let Some(account) = current_account(&answer_active) else {
                return;
            };
            let state2 = answer_state.clone();
            let ui2 = answer_ui.clone();
            answer_handle.spawn(async move {
                let result = state2.answer_call(&account, video).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let fallback = ui.get_call_title().to_string();
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &fallback),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let end_state = state.clone();
        let end_active = active.clone();
        let end_ui = ui.as_weak();
        let end_handle = runtime.clone();
        ui.on_end_call(move || {
            let Some(account) = current_account(&end_active) else {
                return;
            };
            let group = end_ui
                .upgrade()
                .map(|ui| ui.get_call_direction() == "group")
                .unwrap_or(false);
            let state2 = end_state.clone();
            let ui2 = end_ui.clone();
            end_handle.spawn(async move {
                let result = if group {
                    state2.leave_group_call(&account).await
                } else {
                    state2.end_call(&account).await
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let fallback = ui.get_call_title().to_string();
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &fallback),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let mute_state = state.clone();
        let mute_active = active.clone();
        let mute_ui = ui.as_weak();
        let mute_handle = runtime.clone();
        ui.on_toggle_mute(move || {
            let Some(account) = current_account(&mute_active) else {
                return;
            };
            let muted = mute_ui
                .upgrade()
                .map(|ui| ui.get_call_muted())
                .unwrap_or(false);
            let group = mute_ui
                .upgrade()
                .map(|ui| ui.get_call_direction() == "group")
                .unwrap_or(false);
            let state2 = mute_state.clone();
            let ui2 = mute_ui.clone();
            mute_handle.spawn(async move {
                let result = if group {
                    state2.set_group_call_muted(&account, !muted).await
                } else {
                    state2.set_call_muted(&account, !muted).await
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    let fallback = ui.get_call_title().to_string();
                    match result {
                        Ok(snapshot) => apply_call_snapshot(&ui, &snapshot, &fallback),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }

    // --- Chat-scoped search and contact search. ---
    {
        let chat_search_state = state.clone();
        let chat_search_host = host.clone();
        let chat_search_active = active.clone();
        let chat_search_ui = ui.as_weak();
        let chat_search_handle = runtime.clone();
        ui.on_chat_search(move |query| {
            let query = query.trim().to_string();
            if query.is_empty() {
                return;
            }
            let Some(token) = current_token(&chat_search_active) else {
                return;
            };
            let state2 = chat_search_state.clone();
            let host2 = chat_search_host.clone();
            let active2 = chat_search_active.clone();
            let ui2 = chat_search_ui.clone();
            chat_search_handle.spawn(async move {
                let result = state2
                    .search_messages(&token.account, Some(&token.chat), &query, 50, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if current_token(&active2).as_ref() != Some(&token) {
                        return;
                    }
                    match result {
                        Ok(hits) => {
                            ui.set_chat_search_open(true);
                            ui.set_chat_search_results(ModelRc::new(VecModel::from(search_rows(
                                hits,
                            ))));
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let ctx_state = state.clone();
        let ctx_host = host.clone();
        let ctx_active = active.clone();
        let ctx_ui = ui.as_weak();
        let ctx_handle = runtime.clone();
        ui.on_open_chat_search_result(move |index| {
            let Some(ui) = ctx_ui.upgrade() else {
                return;
            };
            let Some(result) = ui.get_chat_search_results().row_data(index as usize) else {
                return;
            };
            let Some(token) = current_token(&ctx_active) else {
                return;
            };
            let chat_id = result.chat_id.to_string();
            let message_id = result.message_id;
            let state2 = ctx_state.clone();
            let host2 = ctx_host.clone();
            let active2 = ctx_active.clone();
            let ui2 = ctx_ui.clone();
            ctx_handle.spawn(async move {
                let fetched = state2
                    .get_message_context(&token.account, &chat_id, message_id, 50, &host2)
                    .await;
                let prepared = match fetched {
                    Ok(messages) => {
                        let mut previews = Vec::new();
                        let mut infos = Vec::new();
                        for message in &messages {
                            if has_previewable_media(message) {
                                if let Some(info) =
                                    media_info_for(&state2, &token.account, &token.chat, message.id)
                                        .await
                                {
                                    infos.push((message.id, info));
                                }
                                if let Some(thumb) = cached_media_preview(
                                    &state2,
                                    &token.account,
                                    &token.chat,
                                    message.id,
                                )
                                .await
                                {
                                    previews.push((message.id, thumb));
                                }
                            }
                        }
                        Ok((messages, previews, infos))
                    }
                    Err(error) => Err(error),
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
                    match prepared {
                        Ok((messages, previews, infos)) => {
                            for (id, thumb) in previews {
                                active_ref.previews.insert(id, thumb);
                            }
                            for (id, info) in infos {
                                active_ref.media_info.insert(id, info);
                            }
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
                            ui.set_chat_search_open(false);
                            apply_history(&ui, &mut active_ref, page, 1);
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let contact_state = state.clone();
        let contact_active = active.clone();
        let contact_ui = ui.as_weak();
        let contact_handle = runtime.clone();
        ui.on_search_contacts(move |query| {
            let query = query.trim().to_string();
            if query.is_empty() {
                return;
            }
            let Some(account) = current_account(&contact_active) else {
                return;
            };
            let state2 = contact_state.clone();
            let ui2 = contact_ui.clone();
            contact_handle.spawn(async move {
                let result = rustgram::telegram::contacts::search_contacts(
                    native_host::State::new(&state2),
                    account,
                    query,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profiles) => {
                            let rows = profiles
                                .into_iter()
                                .enumerate()
                                .map(|(index, profile)| {
                                    let subtitle = profile
                                        .user
                                        .username
                                        .as_deref()
                                        .map(|username| format!("@{username}"))
                                        .or_else(|| profile.user.phone.clone())
                                        .unwrap_or_default();
                                    ContactRow {
                                        id: profile.user.id.into(),
                                        name: profile.user.display_name.clone().into(),
                                        subtitle: subtitle.into(),
                                        initials: initials(&profile.user.display_name).into(),
                                        tint: avatar_tint(index),
                                    }
                                })
                                .collect::<Vec<_>>();
                            ui.set_search_open(true);
                            ui.set_contact_results(ModelRc::new(VecModel::from(rows)));
                        }
                        Err(error) => {
                            ui.set_search_open(false);
                            ui.set_error(error.into());
                        }
                    }
                });
            });
        });
    }
    {
        let open_contact_ui = ui.as_weak();
        ui.on_open_contact(move |user_id| {
            let Some(ui) = open_contact_ui.upgrade() else { return; };
            let chats = ui.get_chats();
            let position = (0..chats.row_count()).find(|position| {
                chats
                    .row_data(*position)
                    .is_some_and(|chat| chat.id.as_str() == user_id.as_str())
            });
            match position {
                Some(position) => {
                    ui.set_search_open(false);
                    ui.set_search_query("".into());
                    ui.invoke_select_chat(position as i32);
                }
                None => ui.set_error(
                    "No conversation with this contact yet. It will appear here when they message you."
                        .into(),
                ),
            }
        });
    }
}
