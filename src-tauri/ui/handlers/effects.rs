//! Message effects, profile photo, crop-and-send, and the desktop
//! notification toggle.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{
    appearance_update, current_account, current_token, ensure_playback_file, set_attachment_ui,
};
use crate::handlers::UiContext;
use crate::{AppWindow, EffectRow};

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    appearance: &rustgram::local_data::appearance::AppearanceState,
    chat_list: crate::app::SharedChatList,
    effects_list: std::sync::Arc<std::sync::Mutex<Vec<(i64, String)>>>,
    playback_dir: &std::path::Path,
) {
    let appearance = appearance.clone();
    let chat_list = chat_list.clone();
    let effects_list = effects_list.clone();
    let playback_dir = playback_dir.to_path_buf();
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let fx_state = state.clone();
        let fx_host = host.clone();
        let fx_active = active.clone();
        let fx_ui = ui.as_weak();
        let fx_handle = runtime.clone();
        let fx_list = effects_list.clone();
        ui.on_load_effects(move || {
            let Some(account) = current_account(&fx_active) else {
                return;
            };
            let state2 = fx_state.clone();
            let host2 = fx_host.clone();
            let ui2 = fx_ui.clone();
            let list2 = fx_list.clone();
            fx_handle.spawn(async move {
                let result = state2.list_message_effects(&account, &host2).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(effects) => {
                            let stored: Vec<(i64, String)> = effects
                                .iter()
                                .map(|effect| (effect.id, effect.emoji.clone()))
                                .collect();
                            let rows: Vec<EffectRow> = effects
                                .iter()
                                .enumerate()
                                .map(|(index, effect)| EffectRow {
                                    index: index as i32,
                                    emoji: effect.emoji.clone().into(),
                                    premium: effect.is_premium,
                                })
                                .collect();
                            if let Ok(mut list_ref) = list2.lock() {
                                *list_ref = stored;
                            }
                            ui.set_effect_rows(ModelRc::new(VecModel::from(rows)));
                        }
                        Err(error) => ui.set_error(error.message.into()),
                    }
                });
            });
        });
    }
    {
        let pp_state = state.clone();
        let pp_active = active.clone();
        let pp_ui = ui.as_weak();
        let pp_handle = runtime.clone();
        ui.on_change_profile_photo(move || {
            let Some(account) = current_account(&pp_active) else {
                return;
            };
            let state2 = pp_state.clone();
            let ui2 = pp_ui.clone();
            pp_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Choose a profile photo")
                        .add_filter("Images", &["jpg", "jpeg", "png", "webp"])
                        .pick_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let result = rustgram::telegram::contacts::set_my_photo(
                    native_host::State::new(&state2),
                    account,
                    path.to_string_lossy().into_owned(),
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
                            ui.set_notice("Profile photo updated.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let rp_state = state.clone();
        let rp_active = active.clone();
        let rp_ui = ui.as_weak();
        let rp_handle = runtime.clone();
        ui.on_remove_profile_photo(move || {
            let Some(account) = current_account(&rp_active) else {
                return;
            };
            let state2 = rp_state.clone();
            let ui2 = rp_ui.clone();
            rp_handle.spawn(async move {
                let result = rustgram::telegram::contacts::remove_my_photo(
                    native_host::State::new(&state2),
                    account,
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
                            ui.set_notice("Profile photo removed.".into());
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
        let ap_active = active.clone();
        let ap_chats = chat_list.clone();
        let ap_handle = runtime.clone();
        ui.on_apply_notifications(move |value| {
            appearance_update(
                &ap_handle,
                ap_store.clone(),
                ap_ui.clone(),
                ap_active.clone(),
                ap_chats.clone(),
                move |settings| settings.desktop_notifications = value,
            );
        });
    }
    {
        let crop_state = state.clone();
        let crop_active = active.clone();
        let crop_ui = ui.as_weak();
        let crop_handle = runtime.clone();
        let crop_dir = playback_dir.clone();
        ui.on_crop_send_photo(move || {
            let Some(token) = current_token(&crop_active) else {
                return;
            };
            let Some(ui) = crop_ui.upgrade() else {
                return;
            };
            if ui.get_busy() {
                ui.set_notice("Wait for the current send to finish.".into());
                return;
            }
            let (message_id, has_asset) = {
                let Ok(active_ref) = crop_active.lock() else {
                    return;
                };
                (
                    active_ref.viewer_ids.get(active_ref.viewer_pos).copied(),
                    active_ref.viewer_asset.is_some(),
                )
            };
            let Some(message_id) = message_id else {
                return;
            };
            if !has_asset {
                ui.set_error("Open a photo first, then crop and send it.".into());
                return;
            }
            let state2 = crop_state.clone();
            let active2 = crop_active.clone();
            let ui2 = crop_ui.clone();
            let dir2 = crop_dir.clone();
            crop_handle.spawn(async move {
                let prepared: Result<Vec<u8>, String> = async {
                    let (path, _asset, _media) = ensure_playback_file(
                        &state2,
                        &token.account,
                        &token.chat,
                        message_id,
                        &dir2,
                    )
                    .await?;
                    let bytes = tokio::fs::read(&path)
                        .await
                        .map_err(|error| format!("Could not read the photo: {error}"))?;
                    let jpeg = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
                        let image = image::load_from_memory(&bytes).ok()?;
                        let size = image.width().min(image.height());
                        if size == 0 {
                            return None;
                        }
                        let cropped = image.crop_imm(
                            (image.width() - size) / 2,
                            (image.height() - size) / 2,
                            size,
                            size,
                        );
                        let mut out = Vec::new();
                        cropped
                            .write_to(
                                &mut std::io::Cursor::new(&mut out),
                                image::ImageFormat::Jpeg,
                            )
                            .ok()?;
                        Some(out)
                    })
                    .await
                    .ok()
                    .flatten();
                    jpeg.ok_or_else(|| "Could not decode this photo.".to_owned())
                }
                .await;
                let staged = match prepared {
                    Ok(jpeg) => {
                        let quality = rustgram::telegram::media_store::get_media_settings(
                            native_host::State::new(&state2),
                            token.account.clone(),
                        )
                        .await
                        .map(|settings| settings.photo_quality)
                        .unwrap_or_else(|_| "high".to_owned());
                        Some(
                            rustgram::telegram::media_store::stage_media_bytes(
                                native_host::State::new(&state2),
                                token.account.clone(),
                                "photo.jpg".into(),
                                "image/jpeg".into(),
                                "photo".into(),
                                quality,
                                jpeg,
                            )
                            .await,
                        )
                    }
                    Err(_) => None,
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match staged {
                        Some(Ok(asset)) => {
                            if let Ok(mut active_ref) = active2.lock() {
                                active_ref.attachments = vec![(
                                    asset.id.clone(),
                                    asset.name.clone(),
                                    asset.kind.clone(),
                                )];
                                set_attachment_ui(&ui, &active_ref.attachments);
                            }
                            ui.set_viewer_open(false);
                            let draft = ui.get_draft().to_string();
                            ui.invoke_send_message(draft.into());
                        }
                        Some(Err(error)) => ui.set_error(error.into()),
                        None => ui.set_error("Could not decode this photo.".into()),
                    }
                });
            });
        });
    }
}
