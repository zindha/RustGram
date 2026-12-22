//! Contacts and profiles, security (two-step verification, active sessions,
//! QR sign-in), and the remaining appearance controls.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{
    appearance_update, copy_to_clipboard, current_account, qr_image, refresh_visible, session_rows,
    set_folders_model, spawn_load_contacts_and_blocked,
};
use crate::appearance::apply_appearance;
use crate::handlers::UiContext;
use crate::media_thumb::{decode_image, thumb_to_image};
use crate::AppWindow;
use rustgram::telegram::SecretString;

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    appearance: &rustgram::local_data::appearance::AppearanceState,
    chat_list: crate::app::SharedChatList,
) {
    let appearance = appearance.clone();
    let chat_list = chat_list.clone();
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let lc_state = state.clone();
        let lc_active = active.clone();
        let lc_ui = ui.as_weak();
        let lc_handle = runtime.clone();
        ui.on_load_contacts(move || {
            spawn_load_contacts_and_blocked(
                &lc_handle,
                lc_state.clone(),
                lc_active.clone(),
                lc_ui.clone(),
            );
        });
    }
    {
        let lb_state = state.clone();
        let lb_active = active.clone();
        let lb_ui = ui.as_weak();
        let lb_handle = runtime.clone();
        ui.on_load_blocked(move || {
            spawn_load_contacts_and_blocked(
                &lb_handle,
                lb_state.clone(),
                lb_active.clone(),
                lb_ui.clone(),
            );
        });
    }
    {
        let prof_state = state.clone();
        let prof_active = active.clone();
        let prof_ui = ui.as_weak();
        let prof_handle = runtime.clone();
        ui.on_open_contact_profile(move |user_id| {
            let Some(account) = current_account(&prof_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = prof_state.clone();
            let ui2 = prof_ui.clone();
            prof_handle.spawn(async move {
                let result = rustgram::telegram::contacts::get_user_profile(
                    native_host::State::new(&state2),
                    account.clone(),
                    user_id.clone(),
                )
                .await;
                let thumb = match &result {
                    Ok(profile) => match &profile.photo {
                        Some(asset) => {
                            let bytes = rustgram::telegram::media_store::read_media_chunk(
                                native_host::State::new(&state2),
                                account.clone(),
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
                    match result {
                        Ok(profile) => {
                            ui.set_view_user_id(profile.user.id.clone().into());
                            ui.set_view_name(profile.user.display_name.clone().into());
                            ui.set_view_username(
                                profile.user.username.clone().unwrap_or_default().into(),
                            );
                            ui.set_view_phone(
                                profile.user.phone.clone().unwrap_or_default().into(),
                            );
                            ui.set_view_bio(profile.bio.clone().unwrap_or_default().into());
                            ui.set_view_common(
                                profile
                                    .common_chats_count
                                    .map(|count| format!("{count} chats in common"))
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_view_blocked(profile.user.is_blocked);
                            ui.set_view_is_contact(profile.user.is_contact);
                            match thumb {
                                Some(thumb) => {
                                    ui.set_view_photo_image(thumb_to_image(&thumb));
                                    ui.set_view_has_photo(true);
                                }
                                None => ui.set_view_has_photo(false),
                            }
                            ui.set_profile_open(true);
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let bc_state = state.clone();
        let bc_active = active.clone();
        let bc_ui = ui.as_weak();
        let bc_handle = runtime.clone();
        ui.on_block_contact(move |user_id| {
            let Some(account) = current_account(&bc_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = bc_state.clone();
            let ui2 = bc_ui.clone();
            let bc_active2 = bc_active.clone();
            bc_handle.spawn(async move {
                let result = rustgram::telegram::contacts::block_user(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_view_blocked(true);
                                ui.set_bot_blocked(true);
                                ui.set_notice("User blocked.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        bc_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let ub_state = state.clone();
        let ub_active = active.clone();
        let ub_ui = ui.as_weak();
        let ub_handle = runtime.clone();
        ui.on_unblock_contact(move |user_id| {
            let Some(account) = current_account(&ub_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = ub_state.clone();
            let ui2 = ub_ui.clone();
            let ub_active2 = ub_active.clone();
            ub_handle.spawn(async move {
                let result = rustgram::telegram::contacts::unblock_user(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_view_blocked(false);
                                ui.set_bot_blocked(false);
                                ui.set_notice("User unblocked.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        ub_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let rp_state = state.clone();
        let rp_active = active.clone();
        let rp_ui = ui.as_weak();
        let rp_handle = runtime.clone();
        ui.on_report_contact(move |user_id| {
            let Some(account) = current_account(&rp_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = rp_state.clone();
            let ui2 = rp_ui.clone();
            rp_handle.spawn(async move {
                let result = rustgram::telegram::contacts::report_user(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                    "spam".into(),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => ui.set_notice("Reported as spam.".into()),
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let dc_state = state.clone();
        let dc_active = active.clone();
        let dc_ui = ui.as_weak();
        let dc_handle = runtime.clone();
        ui.on_delete_contact(move |user_id| {
            let Some(account) = current_account(&dc_active) else {
                return;
            };
            let user_id = user_id.to_string();
            let state2 = dc_state.clone();
            let ui2 = dc_ui.clone();
            let dc_active2 = dc_active.clone();
            dc_handle.spawn(async move {
                let result = rustgram::telegram::contacts::delete_contacts(
                    native_host::State::new(&state2),
                    account,
                    vec![user_id],
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_profile_open(false);
                                ui.set_notice("Contact deleted.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        dc_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let ac_state = state.clone();
        let ac_active = active.clone();
        let ac_ui = ui.as_weak();
        let ac_handle = runtime.clone();
        ui.on_add_contact(move || {
            let Some(ui) = ac_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&ac_active) else {
                return;
            };
            let user_id = ui.get_ac_user_id().trim().to_string();
            let first = ui.get_ac_first().trim().to_string();
            let last = ui.get_ac_last().trim().to_string();
            let phone_raw = ui.get_ac_phone().trim().to_string();
            let phone = if phone_raw.is_empty() {
                None
            } else {
                Some(phone_raw)
            };
            let share = ui.get_ac_share_phone();
            if user_id.is_empty() || first.is_empty() {
                ui.set_error("Enter a user ID and first name.".into());
                return;
            }
            let state2 = ac_state.clone();
            let ui2 = ac_ui.clone();
            let ac_active2 = ac_active.clone();
            ac_handle.spawn(async move {
                let result = rustgram::telegram::contacts::add_contact(
                    native_host::State::new(&state2),
                    account,
                    user_id,
                    first,
                    last,
                    phone,
                    share,
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_ac_user_id("".into());
                                ui.set_ac_first("".into());
                                ui.set_ac_last("".into());
                                ui.set_ac_phone("".into());
                                ui.set_notice("Contact added.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        ac_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let ic_state = state.clone();
        let ic_active = active.clone();
        let ic_ui = ui.as_weak();
        let ic_handle = runtime.clone();
        ui.on_import_contact(move || {
            let Some(ui) = ic_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&ic_active) else {
                return;
            };
            let phone = ui.get_ic_phone().trim().to_string();
            let first = ui.get_ic_first().trim().to_string();
            let last = ui.get_ic_last().trim().to_string();
            if phone.is_empty() || first.is_empty() {
                ui.set_error("Enter a phone number and first name.".into());
                return;
            }
            let state2 = ic_state.clone();
            let ui2 = ic_ui.clone();
            let ic_active2 = ic_active.clone();
            ic_handle.spawn(async move {
                let result = rustgram::telegram::contacts::import_phone_contacts(
                    native_host::State::new(&state2),
                    account,
                    vec![rustgram::telegram::contacts::ImportContact {
                        phone,
                        first_name: first,
                        last_name: last,
                    }],
                )
                .await;
                let succeeded = result.is_ok();
                let shown_error = result.err();
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => {
                                ui.set_ic_phone("".into());
                                ui.set_ic_first("".into());
                                ui.set_ic_last("".into());
                                ui.set_notice("Contact imported.".into());
                            }
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_contacts_and_blocked(
                        &tokio::runtime::Handle::current(),
                        state2,
                        ic_active2,
                        reload_ui,
                    );
                }
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.clone();
        let apply_status =
            move |ui: &AppWindow, status: &rustgram::telegram::security::TwoFactorStatus| {
                ui.set_sec_2fa_enabled(status.enabled);
                ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                ui.set_sec_email_pattern(
                    status
                        .email_unconfirmed_pattern
                        .clone()
                        .unwrap_or_default()
                        .into(),
                );
            };
        let _ = &apply_status;
        ui.on_sec_enable(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let password = ui.get_sec_new_password().to_string();
            let hint_raw = ui.get_sec_new_hint().trim().to_string();
            let email_raw = ui.get_sec_new_email().trim().to_string();
            if password.is_empty() {
                ui.set_error("Enter a two-step password.".into());
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::EnableTwoFactorRequest {
                    password: SecretString::new(password),
                    hint: if hint_raw.is_empty() {
                        None
                    } else {
                        Some(hint_raw)
                    },
                    email: if email_raw.is_empty() {
                        None
                    } else {
                        Some(email_raw)
                    },
                };
                let result = state2.enable_two_factor(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_2fa_enabled(status.enabled);
                            ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_new_password("".into());
                            ui.set_sec_new_hint("".into());
                            ui.set_sec_new_email("".into());
                            ui.set_notice("Two-step verification enabled.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.clone();
        ui.on_sec_change(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let current = ui.get_sec_change_current().to_string();
            let new_password = ui.get_sec_change_new().to_string();
            let hint_raw = ui.get_sec_change_hint().trim().to_string();
            if current.is_empty() || new_password.is_empty() {
                ui.set_error("Enter the current and new passwords.".into());
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::ChangeTwoFactorRequest {
                    current_password: SecretString::new(current),
                    new_password: SecretString::new(new_password),
                    hint: if hint_raw.is_empty() {
                        None
                    } else {
                        Some(hint_raw)
                    },
                };
                let result = state2.change_two_factor(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_2fa_enabled(status.enabled);
                            ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_change_current("".into());
                            ui.set_sec_change_new("".into());
                            ui.set_sec_change_hint("".into());
                            ui.set_notice("Two-step password changed.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.clone();
        ui.on_sec_disable(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let password = ui.get_sec_disable_password().to_string();
            if password.is_empty() {
                ui.set_error("Enter your current password.".into());
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::DisableTwoFactorRequest {
                    password: SecretString::new(password),
                };
                let result = state2.disable_two_factor(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_2fa_enabled(status.enabled);
                            ui.set_sec_2fa_hint(status.hint.clone().unwrap_or_default().into());
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_disable_password("".into());
                            ui.set_notice("Two-step verification disabled.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let sec_state = state.clone();
        let sec_active = active.clone();
        let sec_ui = ui.as_weak();
        let sec_handle = runtime.clone();
        ui.on_sec_confirm_email(move || {
            let Some(ui) = sec_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&sec_active) else {
                return;
            };
            let code = ui.get_sec_email_code().trim().to_string();
            if code.is_empty() {
                return;
            }
            let state2 = sec_state.clone();
            let ui2 = sec_ui.clone();
            sec_handle.spawn(async move {
                let request = rustgram::telegram::security::ConfirmTwoFactorEmailRequest {
                    code: SecretString::new(code),
                };
                let result = state2.confirm_two_factor_email(&account, request).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(status) => {
                            ui.set_sec_email_pattern(
                                status
                                    .email_unconfirmed_pattern
                                    .clone()
                                    .unwrap_or_default()
                                    .into(),
                            );
                            ui.set_sec_email_code("".into());
                            ui.set_notice("Recovery email confirmed.".into());
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let st_state = state.clone();
        let st_active = active.clone();
        let st_ui = ui.as_weak();
        let st_handle = runtime.clone();
        ui.on_sec_terminate(move |session_id| {
            let Some(account) = current_account(&st_active) else {
                return;
            };
            let session_id = session_id.to_string();
            let state2 = st_state.clone();
            let ui2 = st_ui.clone();
            let handle2 = st_handle.clone();
            st_handle.spawn(async move {
                let result = state2.terminate_active_session(&account, &session_id).await;
                let sessions = if result.is_ok() {
                    state2.list_active_sessions(&account).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_notice("Session terminated.".into());
                            if let Some(sessions) = sessions {
                                ui.set_session_rows(ModelRc::new(VecModel::from(session_rows(
                                    &sessions,
                                ))));
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
                let _ = handle2;
            });
        });
    }
    {
        let st_state = state.clone();
        let st_active = active.clone();
        let st_ui = ui.as_weak();
        let st_handle = runtime.clone();
        ui.on_sec_terminate_others(move || {
            let Some(account) = current_account(&st_active) else {
                return;
            };
            let state2 = st_state.clone();
            let ui2 = st_ui.clone();
            st_handle.spawn(async move {
                let result = state2.terminate_other_sessions(&account).await;
                let sessions = if result.is_ok() {
                    state2.list_active_sessions(&account).await.ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_notice("Other sessions terminated.".into());
                            if let Some(sessions) = sessions {
                                ui.set_session_rows(ModelRc::new(VecModel::from(session_rows(
                                    &sessions,
                                ))));
                            }
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let qr_state = state.clone();
        let qr_host = host.clone();
        let qr_ui = ui.as_weak();
        let qr_handle = runtime.clone();
        ui.on_qr_start(move || {
            let state2 = qr_state.clone();
            let host2 = qr_host.clone();
            let ui2 = qr_ui.clone();
            qr_handle.spawn(async move {
                let result = state2.start_qr_login(&host2).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(info) => {
                            ui.set_qr_open(true);
                            if let Some(image) = qr_image(&info.url) {
                                ui.set_qr_image(image);
                            }
                            ui.set_qr_status(
                                format!("Waiting for scan… code expires in {}s.", info.expires)
                                    .into(),
                            );
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let qr_state = state.clone();
        let qr_ui = ui.as_weak();
        let qr_handle = runtime.clone();
        ui.on_qr_cancel(move || {
            let state2 = qr_state.clone();
            let ui2 = qr_ui.clone();
            qr_handle.spawn(async move {
                let _ = state2.cancel_qr_login().await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        ui.set_qr_open(false);
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_font_scale(move |scale| {
            if !(80..=140).contains(&scale) {
                return;
            }
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.font_scale = i64::from(scale),
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_ui_font(move |font| {
            let font = font.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.ui_font = font,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_density(move |density| {
            let density = density.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.sidebar_density = density,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_check_style(move |style| {
            let style = style.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.check_style = style,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_show_counter(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.show_chat_counter = value,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_reduced_motion(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.reduced_motion = value,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_high_contrast(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.high_contrast = value,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_chat_sort(move |sort| {
            let sort = sort.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.chat_sort = sort,
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_hidden_tab(move |name, hidden| {
            let name = name.to_string();
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| {
                    settings.hidden_tabs.retain(|tab| tab != &name);
                    if hidden {
                        settings.hidden_tabs.push(name);
                    }
                },
            );
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_handle = runtime.clone();
        ui.on_export_appearance(move || {
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            ap_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Export RustGram settings backup")
                        .add_filter("RustGram settings backup", &["rustgram"])
                        .set_file_name("rustgram-settings.rustgram")
                        .save_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let result = store.export(&path).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(()) => ui.set_notice("Settings backup exported.".into()),
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_import_appearance(move || {
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            let active2 = ap_active.clone();
            let chats2 = ap_chats.clone();
            ap_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Import RustGram settings backup")
                        .add_filter("RustGram settings backup", &["rustgram"])
                        .pick_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let result = store.import(&path).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(applied) => {
                            apply_appearance(&ui, &applied);
                            if let Ok(mut state_ref) = chats2.lock() {
                                state_ref.sort = applied.chat_sort.clone();
                            }
                            set_folders_model(&ui, &chats2);
                            refresh_visible(&ui, &active2, &chats2);
                            ui.set_notice("Settings backup imported.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_handle = runtime.clone();
        ui.on_export_theme_link(move || {
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            ap_handle.spawn(async move {
                let result = rustgram::local_data::appearance::export_theme_link(
                    native_host::State::new(&store),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match result {
                            Ok(link) => {
                                copy_to_clipboard(link.clone());
                                ui.set_theme_link_text(link.into());
                                ui.set_notice("Theme link created and copied.".into());
                            }
                            Err(error) => ui.set_error(error.into()),
                        }
                    }
                });
            });
        });
    }
    {
        let ap_store = appearance.clone();
        let ap_ui = ui.as_weak();
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_import_theme_link(move || {
            let Some(ui) = ap_ui.upgrade() else {
                return;
            };
            let link = ui.get_theme_link_text().trim().to_string();
            if link.is_empty() {
                return;
            }
            let store = ap_store.clone();
            let ui2 = ap_ui.clone();
            let active2 = ap_active.clone();
            let chats2 = ap_chats.clone();
            ap_handle.spawn(async move {
                let result = rustgram::local_data::appearance::import_theme_link(
                    native_host::State::new(&store),
                    link,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(applied) => {
                            apply_appearance(&ui, &applied);
                            if let Ok(mut state_ref) = chats2.lock() {
                                state_ref.sort = applied.chat_sort.clone();
                            }
                            set_folders_model(&ui, &chats2);
                            refresh_visible(&ui, &active2, &chats2);
                            ui.set_notice("Theme link applied.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
}
