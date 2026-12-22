//! Groups: details, members, invites, join requests, leaving, and creating a
//! new group or channel from the sidebar.

use slint::ComponentHandle;

use crate::app::{
    apply_group, current_account, current_token, fetch_group, load_chats, parse_id_list,
    show_chats, spawn_group_reload,
};
use crate::handlers::UiContext;
use crate::AppWindow;

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext, chat_list: crate::app::SharedChatList) {
    let state = ctx.state.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let group_state = state.clone();
        let group_active = active.clone();
        let group_ui = ui.as_weak();
        let group_handle = runtime.clone();
        ui.on_load_group(move || {
            let Some(token) = current_token(&group_active) else {
                return;
            };
            spawn_group_reload(
                &group_handle,
                group_state.clone(),
                group_active.clone(),
                group_ui.clone(),
                token,
            );
        });
    }
    {
        let perm_state = state.clone();
        let perm_active = active.clone();
        let perm_ui = ui.as_weak();
        let perm_handle = runtime.clone();
        ui.on_group_set_permission(move |key, allowed| {
            let Some(token) = current_token(&perm_active) else {
                return;
            };
            let key = key.to_string();
            let state2 = perm_state.clone();
            let active2 = perm_active.clone();
            let ui2 = perm_ui.clone();
            let handle2 = perm_handle.clone();
            perm_handle.spawn(async move {
                let result = async {
                    let details = rustgram::telegram::social::get_chat_details(
                        native_host::State::new(&state2),
                        token.account.clone(),
                        token.chat.clone(),
                    )
                    .await?;
                    let mut rights = details.default_permissions.ok_or_else(|| {
                        "This chat has no editable default permissions.".to_owned()
                    })?;
                    match key.as_str() {
                        "send_messages" => rights.send_messages = allowed,
                        "send_photos" => rights.send_photos = allowed,
                        "send_videos" => rights.send_videos = allowed,
                        "send_other" => rights.send_other = allowed,
                        "send_polls" => rights.send_polls = allowed,
                        "add_web_page_previews" => rights.add_web_page_previews = allowed,
                        "react_to_messages" => rights.react_to_messages = allowed,
                        "invite_users" => rights.invite_users = allowed,
                        "pin_messages" => rights.pin_messages = allowed,
                        "change_info" => rights.change_info = allowed,
                        "manage_topics" => rights.manage_topics = allowed,
                        _ => return Err("This permission cannot be edited here.".to_owned()),
                    }
                    rustgram::telegram::social::set_chat_permissions(
                        native_host::State::new(&state2),
                        token.account.clone(),
                        token.chat.clone(),
                        rights,
                    )
                    .await
                }
                .await;
                let succeeded = result.is_ok();
                let shown: Result<&str, String> = match &result {
                    Ok(()) => Ok("Permissions updated."),
                    Err(error) => Err(error.clone()),
                };
                let reloaded = if succeeded {
                    fetch_group(&state2, &token.account, &token.chat).await.ok()
                } else {
                    None
                };
                let needs_reload = succeeded && reloaded.is_none();
                let reload_ui = ui2.clone();
                let reload_active = active2.clone();
                let reload_token = token.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        if current_token(&active2).as_ref() == Some(&token) {
                            if let Some(data) = reloaded {
                                apply_group(&ui, &data);
                            }
                        }
                        match shown {
                            Ok(text) => ui.set_notice(text.into()),
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
                if needs_reload {
                    spawn_group_reload(&handle2, state2, reload_active, reload_ui, reload_token);
                }
            });
        });
    }
    {
        let title_state = state.clone();
        let title_active = active.clone();
        let title_ui = ui.as_weak();
        let title_handle = runtime.clone();
        ui.on_group_save_title(move || {
            let Some(token) = current_token(&title_active) else {
                return;
            };
            let Some(ui) = title_ui.upgrade() else {
                return;
            };
            let new_title = ui.get_group_edit_title().trim().to_string();
            if new_title.is_empty() {
                ui.set_error("Enter a group title.".into());
                return;
            }
            let state2 = title_state.clone();
            let active2 = title_active.clone();
            let ui2 = title_ui.clone();
            let handle2 = title_handle.clone();
            title_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_title(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    new_title,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Title saved.".to_owned()),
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
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let desc_state = state.clone();
        let desc_active = active.clone();
        let desc_ui = ui.as_weak();
        let desc_handle = runtime.clone();
        ui.on_group_save_description(move || {
            let Some(token) = current_token(&desc_active) else {
                return;
            };
            let Some(ui) = desc_ui.upgrade() else {
                return;
            };
            let description = ui.get_group_edit_description().to_string();
            let state2 = desc_state.clone();
            let active2 = desc_active.clone();
            let ui2 = desc_ui.clone();
            let handle2 = desc_handle.clone();
            desc_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_description(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    description,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Description saved.".to_owned()),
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
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let uname_state = state.clone();
        let uname_active = active.clone();
        let uname_ui = ui.as_weak();
        let uname_handle = runtime.clone();
        ui.on_group_save_username(move || {
            let Some(token) = current_token(&uname_active) else {
                return;
            };
            let Some(ui) = uname_ui.upgrade() else {
                return;
            };
            let raw = ui.get_group_edit_username().trim().to_string();
            let value = if raw.is_empty() { None } else { Some(raw) };
            let state2 = uname_state.clone();
            let active2 = uname_active.clone();
            let ui2 = uname_ui.clone();
            let handle2 = uname_handle.clone();
            uname_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_username(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    value,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Username saved.".to_owned()),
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
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let slow_state = state.clone();
        let slow_active = active.clone();
        let slow_ui = ui.as_weak();
        let slow_handle = runtime.clone();
        ui.on_group_set_slow_mode(move |seconds| {
            let Some(token) = current_token(&slow_active) else {
                return;
            };
            let state2 = slow_state.clone();
            let ui2 = slow_ui.clone();
            slow_handle.spawn(async move {
                let result = rustgram::telegram::social::set_chat_slow_mode(
                    native_host::State::new(&state2),
                    token.account,
                    token.chat,
                    i64::from(seconds),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_group_slow_mode(seconds);
                            ui.set_notice("Slow mode updated.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let invite_state = state.clone();
        let invite_active = active.clone();
        let invite_ui = ui.as_weak();
        let invite_handle = runtime.clone();
        ui.on_group_create_invite(move || {
            let Some(token) = current_token(&invite_active) else {
                return;
            };
            let state2 = invite_state.clone();
            let active2 = invite_active.clone();
            let ui2 = invite_ui.clone();
            let handle2 = invite_handle.clone();
            invite_handle.spawn(async move {
                let result = rustgram::telegram::social::create_invite_link(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    None,
                    None,
                    None,
                    false,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(link) => Ok(link.link.clone()),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown {
                            Ok(link) => {
                                ui.set_group_invite_link(link.clone().into());
                                ui.set_notice("Invite link created.".into());
                            }
                            Err(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let revoke_state = state.clone();
        let revoke_active = active.clone();
        let revoke_ui = ui.as_weak();
        let revoke_handle = runtime.clone();
        ui.on_group_revoke_invite(move |link| {
            let Some(token) = current_token(&revoke_active) else {
                return;
            };
            let link = link.to_string();
            let state2 = revoke_state.clone();
            let active2 = revoke_active.clone();
            let ui2 = revoke_ui.clone();
            let handle2 = revoke_handle.clone();
            revoke_handle.spawn(async move {
                let result = rustgram::telegram::social::revoke_invite_link(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    link,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Invite link revoked.".to_owned()),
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
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let add_state = state.clone();
        let add_active = active.clone();
        let add_ui = ui.as_weak();
        let add_handle = runtime.clone();
        ui.on_group_add_members(move || {
            let Some(token) = current_token(&add_active) else {
                return;
            };
            let Some(ui) = add_ui.upgrade() else {
                return;
            };
            let ids = parse_id_list(&ui.get_group_add_ids());
            if ids.is_empty() {
                ui.set_error("Enter at least one user ID.".into());
                return;
            }
            let state2 = add_state.clone();
            let active2 = add_active.clone();
            let ui2 = add_ui.clone();
            let handle2 = add_handle.clone();
            add_handle.spawn(async move {
                let result = rustgram::telegram::social::add_members(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    ids,
                    0,
                )
                .await;
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(failed) => Ok(if failed.is_empty() {
                        "Members added.".to_owned()
                    } else {
                        format!("{} member(s) could not be added.", failed.len())
                    }),
                    Err(error) => Err(error.clone()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match &shown {
                        Ok(text) => {
                            ui.set_group_add_ids("".into());
                            ui.set_notice(text.clone().into());
                        }
                        Err(error) => ui.set_error(error.clone().into()),
                    }
                });
                if succeeded {
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let member_state = state.clone();
        let member_active = active.clone();
        let member_ui = ui.as_weak();
        let member_handle = runtime.clone();
        ui.on_group_member_action(move |action, user_id| {
            let Some(token) = current_token(&member_active) else {
                return;
            };
            let action = action.to_string();
            let user_id = user_id.to_string();
            let state2 = member_state.clone();
            let active2 = member_active.clone();
            let ui2 = member_ui.clone();
            let handle2 = member_handle.clone();
            member_handle.spawn(async move {
                let account = token.account.clone();
                let chat = token.chat.clone();
                let result = match action.as_str() {
                    "promote" => {
                        let rights = rustgram::telegram::social::AdminRights {
                            anonymous: false,
                            manage_chat: true,
                            delete_messages: true,
                            manage_video_chats: false,
                            restrict_members: true,
                            promote_members: true,
                            change_info: true,
                            invite_users: true,
                            post_stories: false,
                            edit_stories: false,
                            delete_stories: false,
                            post_messages: true,
                            edit_messages: true,
                            pin_messages: true,
                            manage_topics: true,
                            manage_direct_messages: false,
                            manage_tags: false,
                            send_welcome_messages: false,
                        };
                        rustgram::telegram::social::promote_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                            rights,
                            None,
                        )
                        .await
                    }
                    "demote" => {
                        rustgram::telegram::social::demote_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                        )
                        .await
                    }
                    "remove" => {
                        rustgram::telegram::social::remove_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                        )
                        .await
                    }
                    "ban" => {
                        rustgram::telegram::social::ban_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                            None,
                            false,
                        )
                        .await
                    }
                    "unban" => {
                        rustgram::telegram::social::unban_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                        )
                        .await
                    }
                    "restrict" => {
                        let rights = rustgram::telegram::social::MemberRights {
                            send_messages: false,
                            send_audios: false,
                            send_documents: false,
                            send_photos: false,
                            send_videos: false,
                            send_video_notes: false,
                            send_voice_notes: false,
                            send_polls: false,
                            send_other: false,
                            add_web_page_previews: false,
                            react_to_messages: false,
                            change_info: false,
                            invite_users: false,
                            pin_messages: false,
                            manage_topics: false,
                        };
                        rustgram::telegram::social::restrict_member(
                            native_host::State::new(&state2),
                            account,
                            chat,
                            user_id,
                            rights,
                            None,
                        )
                        .await
                    }
                    _ => Ok(()),
                };
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Member updated.".to_owned()),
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
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let join_state = state.clone();
        let join_active = active.clone();
        let join_ui = ui.as_weak();
        let join_handle = runtime.clone();
        ui.on_group_join_action(move |action, user_id| {
            let Some(token) = current_token(&join_active) else {
                return;
            };
            let action = action.to_string();
            let user_id = user_id.to_string();
            let state2 = join_state.clone();
            let active2 = join_active.clone();
            let ui2 = join_ui.clone();
            let handle2 = join_handle.clone();
            join_handle.spawn(async move {
                let result = match action.as_str() {
                    "approve" => {
                        rustgram::telegram::social::approve_join_request(
                            native_host::State::new(&state2),
                            token.account.clone(),
                            token.chat.clone(),
                            user_id,
                        )
                        .await
                    }
                    _ => {
                        rustgram::telegram::social::decline_join_request(
                            native_host::State::new(&state2),
                            token.account.clone(),
                            token.chat.clone(),
                            user_id,
                        )
                        .await
                    }
                };
                let succeeded = result.is_ok();
                let shown: Result<String, String> = match &result {
                    Ok(()) => Ok("Join request handled.".to_owned()),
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
                    spawn_group_reload(&handle2, state2, active2, reload_ui, token);
                }
            });
        });
    }
    {
        let leave_state = state.clone();
        let leave_active = active.clone();
        let leave_chats = chat_list.clone();
        let leave_ui = ui.as_weak();
        let leave_handle = runtime.clone();
        ui.on_group_leave(move || {
            let Some(token) = current_token(&leave_active) else {
                return;
            };
            let state2 = leave_state.clone();
            let active2 = leave_active.clone();
            let chats2 = leave_chats.clone();
            let ui2 = leave_ui.clone();
            leave_handle.spawn(async move {
                let result = rustgram::telegram::social::leave_chat(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                )
                .await;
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
                        Ok(()) => {
                            ui.set_group_open(false);
                            ui.set_notice("You left the group.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let new_state = state.clone();
        let new_active = active.clone();
        let new_chats = chat_list.clone();
        let new_ui = ui.as_weak();
        let new_handle = runtime.clone();
        ui.on_create_group(move || {
            let Some(ui) = new_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&new_active) else {
                return;
            };
            let title = ui.get_new_group_title().trim().to_string();
            let ids = parse_id_list(&ui.get_new_group_ids());
            if title.is_empty() || ids.is_empty() {
                ui.set_error("A group needs a title and at least one member ID.".into());
                return;
            }
            let state2 = new_state.clone();
            let active2 = new_active.clone();
            let chats2 = new_chats.clone();
            let ui2 = new_ui.clone();
            new_handle.spawn(async move {
                let result = rustgram::telegram::social::create_group(
                    native_host::State::new(&state2),
                    account,
                    title,
                    ids,
                )
                .await;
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
                        Ok(_) => {
                            ui.set_new_chat_open(false);
                            ui.set_new_group_title("".into());
                            ui.set_new_group_ids("".into());
                            ui.set_notice("Group created.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let new_state = state.clone();
        let new_active = active.clone();
        let new_chats = chat_list.clone();
        let new_ui = ui.as_weak();
        let new_handle = runtime.clone();
        ui.on_create_channel(move || {
            let Some(ui) = new_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&new_active) else {
                return;
            };
            let title = ui.get_new_channel_title().trim().to_string();
            let about = ui.get_new_channel_about().to_string();
            let broadcast = ui.get_new_channel_broadcast();
            if title.is_empty() {
                ui.set_error("Enter a channel title.".into());
                return;
            }
            let state2 = new_state.clone();
            let active2 = new_active.clone();
            let chats2 = new_chats.clone();
            let ui2 = new_ui.clone();
            new_handle.spawn(async move {
                let result = rustgram::telegram::social::create_channel(
                    native_host::State::new(&state2),
                    account,
                    title,
                    about,
                    broadcast,
                )
                .await;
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
                        Ok(_) => {
                            ui.set_new_chat_open(false);
                            ui.set_new_channel_title("".into());
                            ui.set_new_channel_about("".into());
                            ui.set_notice("Channel created.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let join_new_state = state.clone();
        let join_new_active = active.clone();
        let join_new_chats = chat_list.clone();
        let join_new_ui = ui.as_weak();
        let join_new_handle = runtime.clone();
        ui.on_join_chat(move || {
            let Some(ui) = join_new_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&join_new_active) else {
                return;
            };
            let target = ui.get_join_target().trim().to_string();
            if target.is_empty() {
                ui.set_error("Enter a username or invite link.".into());
                return;
            }
            let state2 = join_new_state.clone();
            let active2 = join_new_active.clone();
            let chats2 = join_new_chats.clone();
            let ui2 = join_new_ui.clone();
            join_new_handle.spawn(async move {
                let result = rustgram::telegram::social::join_chat(
                    native_host::State::new(&state2),
                    account,
                    target,
                )
                .await;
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
                        Ok(_) => {
                            ui.set_new_chat_open(false);
                            ui.set_join_target("".into());
                            ui.set_notice("Joined.".into());
                            if let Some((account, rows)) = loaded {
                                show_chats(&ui, rows, account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
}
