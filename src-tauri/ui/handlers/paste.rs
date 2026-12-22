//! Paste-to-send: clipboard files and bitmaps into the composer.

use slint::ComponentHandle;

use rustgram::telegram::media_store::stage_media;

use crate::app::{
    current_token, media_kind, open_editor_with_image, read_clipboard_paste, set_attachment_ui,
    stage_paths, ClipboardPaste, SharedEditor,
};
use crate::handlers::UiContext;
use crate::playback::{first_frame_png, probe_duration};
use crate::AppWindow;

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext, editor_shared: SharedEditor) {
    let p_state = ctx.state.clone();
    let p_active = ctx.active.clone();
    let p_editor = editor_shared;
    let p_ui = ui.as_weak();
    let p_handle = ctx.runtime.clone();
    ui.on_paste_clipboard(move || -> bool {
        let Some(token) = current_token(&p_active) else {
            return false;
        };
        let Some(ui) = p_ui.upgrade() else { return false; };
        if ui.get_busy() || ui.get_editor_open() {
            return false;
        }
        let Some(paste) = read_clipboard_paste() else {
            return false;
        };
        match paste {
            ClipboardPaste::Image(image) => {
                open_editor_with_image(&ui, &p_editor, None, false, image, 0.0);
                true
            }
            ClipboardPaste::Files(paths) => {
                if paths.is_empty() {
                    return false;
                }
                let state2 = p_state.clone();
                let active2 = p_active.clone();
                let editor2 = p_editor.clone();
                let ui2 = p_ui.clone();
                ui.set_busy(true);
                p_handle.spawn(async move {
                    if paths.len() > 1 {
                        let staged =
                            stage_paths(&state2, &token.account, paths).await;
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(ui) = ui2.upgrade() else { return; };
                            ui.set_busy(false);
                            if current_token(&active2).as_ref() != Some(&token) {
                                return;
                            }
                            match staged {
                                Ok(new_assets) => {
                                    let count = new_assets.len();
                                    if let Ok(mut active_ref) = active2.lock() {
                                        active_ref.attachments.extend(new_assets);
                                        set_attachment_ui(
                                            &ui,
                                            &active_ref.attachments,
                                        );
                                    }
                                    ui.set_notice(
                                        format!(
                                            "{count} files attached. Press Send to send them."
                                        )
                                        .into(),
                                    );
                                }
                                Err(error) => ui.set_error(error.into()),
                            }
                        });
                        return;
                    }
                    let path = paths.into_iter().next().expect("non-empty checked");
                    let kind = media_kind(&path).to_string();
                    let mut opened = false;
                    if kind == "photo" || kind == "video" {
                        let is_video = kind == "video";
                        let decoded = if is_video {
                            let duration = probe_duration(&path);
                            let frame_path = path.clone();
                            tokio::task::spawn_blocking(move || {
                                first_frame_png(&frame_path)
                                    .and_then(|bytes| image::load_from_memory(&bytes).ok())
                            })
                            .await
                            .ok()
                            .flatten()
                            .map(|img| (img, duration))
                        } else {
                            tokio::task::spawn_blocking({
                                let decode_path = path.clone();
                                move || image::open(&decode_path).ok()
                            })
                            .await
                            .ok()
                            .flatten()
                            .map(|img| (img, 0.0))
                        };
                        if let Some((image, duration)) = decoded {
                            let token_editor = token.clone();
                            let path_editor = path.clone();
                            let ui_editor = ui2.clone();
                            let active_editor = active2.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                let Some(ui) = ui_editor.upgrade() else { return; };
                                ui.set_busy(false);
                                if current_token(&active_editor).as_ref()
                                    != Some(&token_editor)
                                {
                                    ui.set_error(
                                        "The chat changed while pasting; the pasted media was discarded."
                                            .into(),
                                    );
                                    return;
                                }
                                open_editor_with_image(
                                    &ui,
                                    &editor2,
                                    Some(path_editor),
                                    is_video,
                                    image,
                                    duration,
                                );
                            });
                            opened = true;
                        }
                    }
                    if opened {
                        return;
                    }
                    let quality = {
                        let settings =
                            rustgram::telegram::media_store::get_media_settings(
                                native_host::State::new(&state2),
                                token.account.clone(),
                            )
                            .await
                            .unwrap_or_default();
                        if kind == "photo" {
                            settings.photo_quality.clone()
                        } else if kind == "video" {
                            settings.video_quality.clone()
                        } else {
                            "balanced".to_owned()
                        }
                    };
                    let result = stage_media(
                        native_host::State::new(&state2),
                        token.account.clone(),
                        path.to_string_lossy().into_owned(),
                        kind,
                        quality,
                    )
                    .await;
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = ui2.upgrade() else { return; };
                        ui.set_busy(false);
                        if current_token(&active2).as_ref() != Some(&token) {
                            return;
                        }
                        let Ok(mut active_ref) = active2.lock() else {
                            return;
                        };
                        match result {
                            Ok(asset) => {
                                active_ref
                                    .attachments
                                    .push((asset.id, asset.name, asset.kind));
                                set_attachment_ui(&ui, &active_ref.attachments);
                                ui.set_notice(
                                    "Pasted file attached. Press Send to send it."
                                        .into(),
                                );
                            }
                            Err(error) => ui.set_error(error.into()),
                        }
                    });
                });
                true
            }
        }
    });
}
