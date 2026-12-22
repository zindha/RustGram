//! Settings tab callbacks: privacy, ghost mode, proxy, profile editing,
//! account switching/logout, local-data retention, and app lock.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{
    clear_conversation, current_account, fetch_privacy_rows, load_chats, retention_name,
    retention_parse, show_chats, spawn_load_folders, spawn_settings_load, ChatRow,
};
use crate::handlers::UiContext;
use crate::AppWindow;

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    app_lock: std::sync::Arc<rustgram::local_data::app_lock::AppLockState>,
    chat_list: crate::app::SharedChatList,
    platform_state: std::sync::Arc<rustgram::local_data::platform::PlatformState>,
) {
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let load_state = state.clone();
        let load_lock = app_lock.clone();
        let load_platform = platform_state.clone();
        let load_active = active.clone();
        let load_ui = ui.as_weak();
        let load_handle = runtime.clone();
        ui.on_load_settings_data(move || {
            spawn_settings_load(
                &load_handle,
                load_state.clone(),
                load_lock.clone(),
                load_platform.clone(),
                load_active.clone(),
                load_ui.clone(),
            );
        });
    }
    {
        let load_state = state.clone();
        let load_lock = app_lock.clone();
        let load_platform = platform_state.clone();
        let load_active = active.clone();
        let load_ui = ui.as_weak();
        let load_handle = runtime.clone();
        ui.on_load_profile(move || {
            spawn_settings_load(
                &load_handle,
                load_state.clone(),
                load_lock.clone(),
                load_platform.clone(),
                load_active.clone(),
                load_ui.clone(),
            );
        });
    }
    {
        let privacy_state = state.clone();
        let privacy_active = active.clone();
        let privacy_ui = ui.as_weak();
        let privacy_handle = runtime.clone();
        ui.on_set_privacy(move |key, mode| {
            let Some(account) = current_account(&privacy_active) else {
                return;
            };
            let kind = match mode.as_str() {
                "everyone" => "allowAll",
                "contacts" => "allowContacts",
                "nobody" => "disallowAll",
                _ => return,
            };
            let key = key.to_string();
            let state2 = privacy_state.clone();
            let ui2 = privacy_ui.clone();
            privacy_handle.spawn(async move {
                let rules = vec![rustgram::telegram::privacy::PrivacyRuleDto {
                    kind: kind.to_owned(),
                    users: None,
                    chats: None,
                }];
                let result = rustgram::telegram::privacy::set_account_privacy_setting(
                    native_host::State::new(&state2),
                    account.clone(),
                    key,
                    rules,
                )
                .await;
                let rows = if result.is_ok() {
                    fetch_privacy_rows(&state2, &account).await
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            if let Some(rows) = rows {
                                ui.set_privacy_rows(ModelRc::new(VecModel::from(rows)));
                            }
                            ui.set_notice("Privacy updated.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ghost_state = state.clone();
        let ghost_active = active.clone();
        let ghost_ui = ui.as_weak();
        let ghost_handle = runtime.clone();
        ui.on_set_ghost(move |reads, typing, online, dont_read, dont_read_stories| {
            let Some(account) = current_account(&ghost_active) else {
                return;
            };
            let state2 = ghost_state.clone();
            let ui2 = ghost_ui.clone();
            ghost_handle.spawn(async move {
                let settings = rustgram::telegram::privacy::GhostSettings {
                    hide_read_receipts: reads,
                    hide_typing: typing,
                    hide_online: online,
                    dont_read_messages: dont_read,
                    dont_read_stories,
                };
                let result = rustgram::telegram::privacy::set_ghost_settings(
                    native_host::State::new(&state2),
                    account,
                    settings,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => ui.set_notice("Ghost mode updated.".into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let proxy_state = state.clone();
        let proxy_ui = ui.as_weak();
        let proxy_handle = runtime.clone();
        ui.on_save_proxy(move || {
            let Some(ui) = proxy_ui.upgrade() else {
                return;
            };
            let link = if ui.get_proxy_enabled() {
                ui.get_proxy_link().trim().to_string()
            } else {
                String::new()
            };
            let state2 = proxy_state.clone();
            let ui2 = proxy_ui.clone();
            proxy_handle.spawn(async move {
                let result = rustgram::telegram::privacy::set_proxy_settings(
                    native_host::State::new(&state2),
                    Some(link),
                )
                .await;
                let status =
                    rustgram::telegram::privacy::get_proxy_status(native_host::State::new(&state2))
                        .await
                        .ok()
                        .flatten();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(_) => {
                            ui.set_proxy_status(
                                status
                                    .map(|status| {
                                        format!(
                                            "Active proxy: {}://{}:{}",
                                            status.scheme, status.host, status.port
                                        )
                                    })
                                    .unwrap_or_else(|| {
                                        "Proxy saved — restart RustGram to apply it.".to_owned()
                                    })
                                    .into(),
                            );
                            ui.set_notice("Proxy settings saved.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let profile_state = state.clone();
        let profile_active = active.clone();
        let profile_ui = ui.as_weak();
        let profile_handle = runtime.clone();
        ui.on_save_profile(move || {
            let Some(ui) = profile_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&profile_active) else {
                return;
            };
            let first = ui.get_edit_first_name().trim().to_string();
            let last = ui.get_edit_last_name().trim().to_string();
            let bio = ui.get_edit_bio().to_string();
            if first.is_empty() {
                ui.set_error("Enter a first name.".into());
                return;
            }
            let state2 = profile_state.clone();
            let ui2 = profile_ui.clone();
            profile_handle.spawn(async move {
                let result = rustgram::telegram::contacts::update_my_profile(
                    native_host::State::new(&state2),
                    account,
                    Some(first),
                    Some(last),
                    Some(bio),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profile) => {
                            ui.set_profile_name(profile.user.display_name.clone().into());
                            ui.set_profile_username(
                                profile.user.username.clone().unwrap_or_default().into(),
                            );
                            ui.set_profile_bio(profile.bio.clone().unwrap_or_default().into());
                            ui.set_notice("Profile saved.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let username_state = state.clone();
        let username_active = active.clone();
        let username_ui = ui.as_weak();
        let username_handle = runtime.clone();
        ui.on_save_username(move || {
            let Some(ui) = username_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&username_active) else {
                return;
            };
            let name = ui.get_edit_username().trim().to_string();
            let value = if name.is_empty() { None } else { Some(name) };
            let state2 = username_state.clone();
            let ui2 = username_ui.clone();
            username_handle.spawn(async move {
                let result = rustgram::telegram::contacts::set_my_username(
                    native_host::State::new(&state2),
                    account,
                    value,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(profile) => {
                            let username = profile.user.username.clone().unwrap_or_default();
                            ui.set_profile_username(username.clone().into());
                            ui.set_edit_username(username.into());
                            ui.set_username_status("Username saved.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let check_state = state.clone();
        let check_active = active.clone();
        let check_ui = ui.as_weak();
        let check_handle = runtime.clone();
        ui.on_check_username(move |name| {
            let Some(account) = current_account(&check_active) else {
                return;
            };
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            let state2 = check_state.clone();
            let ui2 = check_ui.clone();
            check_handle.spawn(async move {
                let result = rustgram::telegram::contacts::check_username(
                    native_host::State::new(&state2),
                    account,
                    name,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    ui.set_username_status(match result {
                        Ok(true) => "Username is available.".into(),
                        Ok(false) => "That username is already taken.".into(),
                        Err(error) => error.into(),
                    });
                });
            });
        });
    }
    {
        let switch_state = state.clone();
        let switch_host = host.clone();
        let switch_active = active.clone();
        let switch_chats = chat_list.clone();
        let switch_ui = ui.as_weak();
        let switch_handle = runtime.clone();
        ui.on_switch_account(move |account_id| {
            let account_id = account_id.to_string();
            let state2 = switch_state.clone();
            let host2 = switch_host.clone();
            let active2 = switch_active.clone();
            let chats2 = switch_chats.clone();
            let ui2 = switch_ui.clone();
            switch_handle.spawn(async move {
                let switched = state2.switch_account(&account_id).await;
                let loaded = match switched {
                    Ok(_) => load_chats(&state2).await,
                    Err(error) => Err(error),
                };
                if let Ok((account, _)) = &loaded {
                    let _ = state2.ensure_call_listener(account, &host2).await;
                    spawn_load_folders(
                        &tokio::runtime::Handle::current(),
                        state2.clone(),
                        chats2.clone(),
                        active2.clone(),
                        ui2.clone(),
                        account.clone(),
                    );
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match loaded {
                        Ok((account, rows)) => {
                            show_chats(&ui, rows, account, &active2, &chats2);
                            ui.set_notice("Account switched.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let logout_state = state.clone();
        let logout_host = host.clone();
        let logout_active = active.clone();
        let logout_chats = chat_list.clone();
        let logout_ui = ui.as_weak();
        let logout_handle = runtime.clone();
        ui.on_logout_account(move || {
            let Some(account) = current_account(&logout_active) else {
                return;
            };
            let state2 = logout_state.clone();
            let host2 = logout_host.clone();
            let active2 = logout_active.clone();
            let chats2 = logout_chats.clone();
            let ui2 = logout_ui.clone();
            logout_handle.spawn(async move {
                let result = state2.logout(&account, &host2).await;
                let remaining = if result.is_ok() {
                    state2.list_accounts().await.unwrap_or_default()
                } else {
                    Vec::new()
                };
                let loaded = if result.is_ok() && !remaining.is_empty() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                if let Some((next_account, _)) = &loaded {
                    let _ = state2.ensure_call_listener(next_account, &host2).await;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            if let Some((next_account, rows)) = loaded {
                                show_chats(&ui, rows, next_account, &active2, &chats2);
                            } else {
                                if let Ok(mut active_ref) = active2.lock() {
                                    clear_conversation(&ui, &mut active_ref);
                                    active_ref.account = None;
                                }
                                ui.set_chats(ModelRc::new(VecModel::from(Vec::<ChatRow>::new())));
                                ui.set_signed_in(false);
                                ui.set_api_ready(false);
                                ui.set_need_code(false);
                                ui.set_need_password(false);
                                ui.set_status("Enter your phone number to sign in.".into());
                            }
                            ui.set_notice("Signed out of that account.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let retention_state = state.clone();
        let retention_host = host.clone();
        let retention_active = active.clone();
        let retention_ui = ui.as_weak();
        let retention_handle = runtime.clone();
        ui.on_set_retention(move |policy| {
            let Some(account) = current_account(&retention_active) else {
                return;
            };
            let policy = retention_parse(policy.as_str());
            let state2 = retention_state.clone();
            let host2 = retention_host.clone();
            let ui2 = retention_ui.clone();
            retention_handle.spawn(async move {
                let result = state2
                    .set_local_data_retention(&account, policy, &host2)
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(settings) => {
                            ui.set_retention_policy(retention_name(settings.retention).into());
                            ui.set_notice(
                                "Retention updated; older cached history was pruned.".into(),
                            );
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let clear_state = state.clone();
        let clear_host = host.clone();
        let clear_active = active.clone();
        let clear_chats_state = chat_list.clone();
        let clear_ui = ui.as_weak();
        let clear_handle = runtime.clone();
        ui.on_clear_history(move || {
            let Some(account) = current_account(&clear_active) else {
                return;
            };
            let state2 = clear_state.clone();
            let host2 = clear_host.clone();
            let active2 = clear_active.clone();
            let chats2 = clear_chats_state.clone();
            let ui2 = clear_ui.clone();
            clear_handle.spawn(async move {
                let result = state2.clear_cached_history(&account, &host2).await;
                let loaded = if result.is_ok() {
                    load_chats(&state2).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    ui.set_confirm_clear_history(false);
                    match result {
                        Ok(result) => {
                            ui.set_notice(
                                format!("Removed {} cached messages.", result.messages_removed)
                                    .into(),
                            );
                            if let Some((next_account, rows)) = loaded {
                                show_chats(&ui, rows, next_account, &active2, &chats2);
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.clone();
        ui.on_set_lock(move || {
            let Some(ui) = lock_ui.upgrade() else {
                return;
            };
            let passcode = ui.get_lock_new_passcode().to_string();
            let auto = i64::from(ui.get_lock_auto_seconds());
            let minimize = ui.get_lock_on_minimize();
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                let result = lock2
                    .set(
                        rustgram::local_data::app_lock::SecretString::new(passcode),
                        auto,
                        minimize,
                    )
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_lock_enabled(status.enabled);
                            ui.set_lock_new_passcode("".into());
                            ui.set_notice("App lock enabled.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.clone();
        ui.on_disable_lock(move || {
            let Some(ui) = lock_ui.upgrade() else {
                return;
            };
            let passcode = ui.get_lock_new_passcode().to_string();
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                let result = lock2
                    .disable(rustgram::local_data::app_lock::SecretString::new(passcode))
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_lock_enabled(status.enabled);
                            ui.set_lock_new_passcode("".into());
                            ui.set_notice("App lock disabled.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.clone();
        ui.on_lock_now(move || {
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                if let Ok(status) = lock2.lock().await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui2.upgrade() {
                            ui.set_app_locked(status.locked);
                        }
                    });
                }
            });
        });
    }
    {
        let lock_state = app_lock.clone();
        let lock_ui = ui.as_weak();
        let lock_handle = runtime.clone();
        ui.on_unlock_app(move || {
            let Some(ui) = lock_ui.upgrade() else {
                return;
            };
            let passcode = ui.get_lock_passcode().to_string();
            let lock2 = lock_state.clone();
            let ui2 = lock_ui.clone();
            lock_handle.spawn(async move {
                let result = lock2
                    .unlock(rustgram::local_data::app_lock::SecretString::new(passcode))
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(true) => {
                            ui.set_app_locked(false);
                            ui.set_lock_passcode("".into());
                        }
                        Ok(false) => ui.set_error("Incorrect passcode.".into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
}
