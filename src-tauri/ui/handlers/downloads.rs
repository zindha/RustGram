//! Downloads manager, chat gallery, sticker/GIF panel, and media settings.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{
    apply_history, current_account, current_token, download_rows, fmt_bytes, set_attachment_ui,
    show_viewer_at, spawn_load_catalog, CatalogJob, GalleryRow, SharedCatalog,
};
use crate::handlers::UiContext;
use crate::media_thumb::{cached_media_preview, has_previewable_media, media_info_for};
use crate::playback::fmt_time;
use crate::AppWindow;

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    catalog_items: SharedCatalog,
    playback_dir: &std::path::Path,
) {
    let host = ctx.host.clone();
    let state = ctx.state.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    let catalog_items = catalog_items.clone();
    let playback_dir = playback_dir.to_path_buf();
    {
        let dl_state = state.clone();
        let dl_active = active.clone();
        let dl_ui = ui.as_weak();
        let dl_handle = runtime.clone();
        ui.on_load_downloads(move || {
            let Some(account) = current_account(&dl_active) else {
                return;
            };
            let state2 = dl_state.clone();
            let ui2 = dl_ui.clone();
            dl_handle.spawn(async move {
                let result = state2.list_downloads(&account).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(items) => {
                            ui.set_download_rows(ModelRc::new(VecModel::from(download_rows(
                                &items,
                            ))));
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let dla_state = state.clone();
        let dla_host = host.clone();
        let dla_active = active.clone();
        let dla_ui = ui.as_weak();
        let dla_handle = runtime.clone();
        ui.on_download_action(move |action, download_id| {
            let Some(account) = current_account(&dla_active) else {
                return;
            };
            let action = action.to_string();
            let download_id = download_id.to_string();
            let state2 = dla_state.clone();
            let host2 = dla_host.clone();
            let ui2 = dla_ui.clone();
            dla_handle.spawn(async move {
                let result = match action.as_str() {
                    "pause" => state2
                        .pause_download(&account, &download_id, &host2)
                        .await
                        .map(|_| ()),
                    "cancel" => state2
                        .cancel_download(&account, &download_id, &host2)
                        .await
                        .map(|_| ()),
                    _ => state2
                        .retry_download(&account, &download_id, &host2)
                        .await
                        .map(|_| ()),
                };
                let items = state2.list_downloads(&account).await.ok();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if let Some(items) = items {
                        ui.set_download_rows(ModelRc::new(VecModel::from(download_rows(&items))));
                    }
                    if let Err(error) = result {
                        ui.set_error(error.into());
                    }
                });
            });
        });
    }
    {
        let gal_state = state.clone();
        let gal_active = active.clone();
        let gal_ui = ui.as_weak();
        let gal_handle = runtime.clone();
        ui.on_load_gallery(move |filter| {
            let Some(token) = current_token(&gal_active) else {
                return;
            };
            let filter = filter.to_string();
            let state2 = gal_state.clone();
            let active2 = gal_active.clone();
            let ui2 = gal_ui.clone();
            gal_handle.spawn(async move {
                let result = rustgram::telegram::media_library::get_media_gallery(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    filter,
                    None,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if current_token(&active2).as_ref() != Some(&token) {
                        return;
                    }
                    match result {
                        Ok(gallery) => {
                            ui.set_gallery_rows(ModelRc::new(VecModel::from(
                                gallery
                                    .items
                                    .into_iter()
                                    .map(|item| GalleryRow {
                                        message_id: item.message_id,
                                        kind: item.kind.clone().into(),
                                        name: item.name.clone().into(),
                                        meta: if item.duration > 0.0 {
                                            format!(
                                                "{} · {}",
                                                fmt_bytes(item.size),
                                                fmt_time(item.duration)
                                            )
                                            .into()
                                        } else {
                                            fmt_bytes(item.size).into()
                                        },
                                    })
                                    .collect::<Vec<_>>(),
                            )));
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let go_state = state.clone();
        let go_host = host.clone();
        let go_active = active.clone();
        let go_ui = ui.as_weak();
        let go_handle = runtime.clone();
        let go_dir = playback_dir.clone();
        ui.on_gallery_open_item(move |message_id| {
            let Some(token) = current_token(&go_active) else {
                return;
            };
            let state2 = go_state.clone();
            let host2 = go_host.clone();
            let active2 = go_active.clone();
            let ui2 = go_ui.clone();
            let handle2 = go_handle.clone();
            let dir2 = go_dir.clone();
            go_handle.spawn(async move {
                let in_history = {
                    let Ok(active_ref) = active2.lock() else {
                        return;
                    };
                    active_ref.history.messages.contains_key(&message_id)
                };
                if !in_history {
                    let fetched = state2
                        .get_message_context(&token.account, &token.chat, message_id, 50, &host2)
                        .await;
                    let prepared = match fetched {
                        Ok(messages) => {
                            let mut previews = Vec::new();
                            let mut infos = Vec::new();
                            for message in &messages {
                                if has_previewable_media(message) {
                                    if let Some(info) = media_info_for(
                                        &state2,
                                        &token.account,
                                        &token.chat,
                                        message.id,
                                    )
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
                                apply_history(&ui, &mut active_ref, page, 1);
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
                                active_ref.viewer_pos =
                                    ids.iter().position(|id| *id == message_id).unwrap_or(0);
                                active_ref.viewer_ids = ids;
                                drop(active_ref);
                                ui.set_gallery_open(false);
                                show_viewer_at(
                                    &handle2,
                                    state2.clone(),
                                    active2.clone(),
                                    ui2.clone(),
                                    token.clone(),
                                    dir2.clone(),
                                );
                            }
                            Err(error) => ui.set_error(error.message.into()),
                        }
                    });
                } else {
                    {
                        let Ok(mut active_ref) = active2.lock() else {
                            return;
                        };
                        if !active_ref.matches(&token) {
                            return;
                        }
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
                        active_ref.viewer_pos =
                            ids.iter().position(|id| *id == message_id).unwrap_or(0);
                        active_ref.viewer_ids = ids;
                    }
                    let ui_close = ui2.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_close.upgrade() {
                            ui.set_gallery_open(false);
                        }
                    });
                    show_viewer_at(&handle2, state2, active2, ui2, token, dir2);
                }
            });
        });
    }
    {
        let cat_state = state.clone();
        let cat_active = active.clone();
        let cat_ui = ui.as_weak();
        let cat_handle = runtime.clone();
        let cat_items = catalog_items.clone();
        ui.on_load_catalog(move || {
            let Some(ui) = cat_ui.upgrade() else {
                return;
            };
            spawn_load_catalog(
                &cat_handle,
                CatalogJob {
                    state: cat_state.clone(),
                    active: cat_active.clone(),
                    ui_weak: cat_ui.clone(),
                    catalog_items: cat_items.clone(),
                    tab: ui.get_sticker_tab().to_string(),
                    query: ui.get_sticker_query().to_string(),
                    pack: ui.get_selected_pack().to_string(),
                },
            );
        });
    }
    {
        let pack_state = state.clone();
        let pack_active = active.clone();
        let pack_ui = ui.as_weak();
        let pack_handle = runtime.clone();
        let pack_items = catalog_items.clone();
        ui.on_pack_picked(move |short_name| {
            let Some(ui) = pack_ui.upgrade() else {
                return;
            };
            ui.set_selected_pack(short_name.clone());
            spawn_load_catalog(
                &pack_handle,
                CatalogJob {
                    state: pack_state.clone(),
                    active: pack_active.clone(),
                    ui_weak: pack_ui.clone(),
                    catalog_items: pack_items.clone(),
                    tab: ui.get_sticker_tab().to_string(),
                    query: ui.get_sticker_query().to_string(),
                    pack: short_name.to_string(),
                },
            );
        });
    }
    {
        let pick_state = state.clone();
        let pick_active = active.clone();
        let pick_ui = ui.as_weak();
        let pick_handle = runtime.clone();
        let pick_items = catalog_items.clone();
        ui.on_catalog_pick(move |index| {
            let Some(token) = current_token(&pick_active) else {
                return;
            };
            let item = {
                let Ok(stored) = pick_items.lock() else {
                    return;
                };
                stored.get(index as usize).cloned()
            };
            let Some(item) = item else {
                return;
            };
            let state2 = pick_state.clone();
            let active2 = pick_active.clone();
            let ui2 = pick_ui.clone();
            pick_handle.spawn(async move {
                let result = rustgram::telegram::media_library::stage_catalog_media(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    item,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(asset) => {
                            if let Ok(mut active_ref) = active2.lock() {
                                active_ref.attachments = vec![(
                                    asset.id.clone(),
                                    asset.name.clone(),
                                    asset.kind.clone(),
                                )];
                                set_attachment_ui(&ui, &active_ref.attachments);
                            }
                            ui.set_sticker_open(false);
                            let draft = ui.get_draft().to_string();
                            ui.invoke_send_message(draft.into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let fav_state = state.clone();
        let fav_active = active.clone();
        let fav_ui = ui.as_weak();
        let fav_handle = runtime.clone();
        let fav_items = catalog_items.clone();
        ui.on_catalog_favorite(move |index, favorite| {
            let item = {
                let Ok(stored) = fav_items.lock() else {
                    return;
                };
                stored.get(index as usize).cloned()
            };
            let Some(item) = item else {
                return;
            };
            let Some(ui) = fav_ui.upgrade() else {
                return;
            };
            let tab = ui.get_sticker_tab().to_string();
            let query = ui.get_sticker_query().to_string();
            let pack = ui.get_selected_pack().to_string();
            let state2 = fav_state.clone();
            let ui2 = fav_ui.clone();
            let fav_active2 = fav_active.clone();
            let fav_handle2 = fav_handle.clone();
            let fav_items2 = fav_items.clone();
            fav_handle.spawn(async move {
                let account = current_account(&fav_active2);
                if let Some(account) = account {
                    let result = rustgram::telegram::media_library::set_media_favorite(
                        native_host::State::new(&state2),
                        account,
                        item,
                        favorite,
                    )
                    .await;
                    let succeeded = result.is_ok();
                    let shown_error = result.err();
                    let reload_ui = ui2.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui2.upgrade() {
                            if let Some(error) = &shown_error {
                                ui.set_error(error.clone().into());
                            }
                        }
                    });
                    if succeeded {
                        spawn_load_catalog(
                            &fav_handle2,
                            CatalogJob {
                                state: state2,
                                active: fav_active2.clone(),
                                ui_weak: reload_ui,
                                catalog_items: fav_items2.clone(),
                                tab,
                                query,
                                pack,
                            },
                        );
                    }
                }
            });
        });
    }
    {
        let ms_state = state.clone();
        let ms_active = active.clone();
        let ms_ui = ui.as_weak();
        let ms_handle = runtime.clone();
        ui.on_save_media_settings(move || {
            let Some(ui) = ms_ui.upgrade() else {
                return;
            };
            let Some(account) = current_account(&ms_active) else {
                return;
            };
            let photo_quality = ui.get_ms_photo_quality().to_string();
            let video_quality = ui.get_ms_video_quality().to_string();
            let auto_download = ui.get_ms_auto_download();
            let photos = ui.get_ms_photos();
            let videos = ui.get_ms_videos();
            let audio = ui.get_ms_audio();
            let documents = ui.get_ms_documents();
            let allow_metered = ui.get_ms_allow_metered();
            let max_bytes = i64::from(ui.get_ms_max_bytes());
            let state2 = ms_state.clone();
            let ui2 = ms_ui.clone();
            ms_handle.spawn(async move {
                let current = rustgram::telegram::media_store::get_media_settings(
                    native_host::State::new(&state2),
                    account.clone(),
                )
                .await
                .unwrap_or_default();
                let settings = rustgram::telegram::media_store::MediaSettings {
                    photo_quality,
                    video_quality,
                    auto_download,
                    photos,
                    videos,
                    audio,
                    documents,
                    max_auto_download_bytes: max_bytes,
                    allow_metered,
                    emoji_style: current.emoji_style,
                    emoji_size: current.emoji_size,
                };
                let result = rustgram::telegram::media_store::set_media_settings(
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
                        Ok(_) => ui.set_notice("Media settings saved.".into()),
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let cm_state = state.clone();
        let cm_active = active.clone();
        let cm_ui = ui.as_weak();
        let cm_handle = runtime.clone();
        ui.on_clear_media_cache(move || {
            let Some(account) = current_account(&cm_active) else {
                return;
            };
            let state2 = cm_state.clone();
            let ui2 = cm_ui.clone();
            cm_handle.spawn(async move {
                let result = rustgram::telegram::media_store::clear_media_cache(
                    native_host::State::new(&state2),
                    account.clone(),
                )
                .await;
                let usage = rustgram::telegram::media_store::media_cache_usage(
                    native_host::State::new(&state2),
                    account,
                )
                .await
                .ok();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(cleared) => {
                            ui.set_notice(
                                format!(
                                    "Cleared {} of media cache ({} files).",
                                    fmt_bytes(cleared.bytes),
                                    cleared.files
                                )
                                .into(),
                            );
                            if let Some(usage) = usage {
                                ui.set_media_usage_text(
                                    format!(
                                        "Media cache: {} in {} files ({} pinned).",
                                        fmt_bytes(usage.bytes),
                                        usage.files,
                                        fmt_bytes(usage.pinned_bytes)
                                    )
                                    .into(),
                                );
                            }
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let wp_state = state.clone();
        let wp_active = active.clone();
        let wp_ui = ui.as_weak();
        let wp_handle = runtime.clone();
        ui.on_set_wallpaper(move || {
            let Some(token) = current_token(&wp_active) else {
                return;
            };
            let asset = {
                let Ok(active_ref) = wp_active.lock() else {
                    return;
                };
                active_ref.viewer_asset.clone()
            };
            let Some(asset) = asset else {
                if let Some(ui) = wp_ui.upgrade() {
                    ui.set_error("Open a photo first, then set it as wallpaper.".into());
                }
                return;
            };
            let state2 = wp_state.clone();
            let active2 = wp_active.clone();
            let ui2 = wp_ui.clone();
            wp_handle.spawn(async move {
                let result = rustgram::telegram::media_store::set_chat_wallpaper(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    Some(asset),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    if current_token(&active2).as_ref() != Some(&token) {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            let image = ui.get_viewer_image();
                            ui.set_chat_wallpaper_image(image);
                            ui.set_chat_wallpaper_set(true);
                            ui.set_notice("Wallpaper set for this chat.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let cw_state = state.clone();
        let cw_active = active.clone();
        let cw_ui = ui.as_weak();
        let cw_handle = runtime.clone();
        ui.on_clear_wallpaper(move || {
            let Some(token) = current_token(&cw_active) else {
                return;
            };
            let state2 = cw_state.clone();
            let ui2 = cw_ui.clone();
            cw_handle.spawn(async move {
                let result = rustgram::telegram::media_store::set_chat_wallpaper(
                    native_host::State::new(&state2),
                    token.account.clone(),
                    token.chat.clone(),
                    None,
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_chat_wallpaper_set(false);
                            ui.set_notice("Custom wallpaper cleared.".into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
}
