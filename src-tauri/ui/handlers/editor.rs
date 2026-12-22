//! Callbacks for the photo/video editor: live preview of rotate/flip/crop/
//! brighten/draw strokes, and sending the edited media as an attachment.

use std::time::{SystemTime, UNIX_EPOCH};

use slint::ComponentHandle;

use crate::app::{
    apply_editor_ops, current_token, render_editor_preview, set_attachment_ui, EditorShared,
    SharedEditor,
};
use crate::handlers::UiContext;
use crate::playback::ffmpeg_missing;
use crate::AppWindow;

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    editor_shared: SharedEditor,
    playback_dir: std::path::PathBuf,
) {
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_preview(move || {
            if let Some(ui) = ed_ui.upgrade() {
                render_editor_preview(&ui, &ed_shared);
            }
        });
    }
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_point(move |x, y| {
            if let Ok(mut slot) = ed_shared.lock() {
                slot.current.push((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
            }
            if let Some(ui) = ed_ui.upgrade() {
                render_editor_preview(&ui, &ed_shared);
            }
        });
    }
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_clear_strokes(move || {
            if let Ok(mut slot) = ed_shared.lock() {
                slot.strokes.clear();
                slot.current.clear();
            }
            if let Some(ui) = ed_ui.upgrade() {
                render_editor_preview(&ui, &ed_shared);
            }
        });
    }
    {
        let ed_ui = ui.as_weak();
        let ed_shared = editor_shared.clone();
        ui.on_editor_cancel(move || {
            if let Ok(mut slot) = ed_shared.lock() {
                *slot = EditorShared::default();
            }
            if let Some(ui) = ed_ui.upgrade() {
                ui.set_editor_open(false);
                ui.set_busy(false);
            }
        });
    }
    {
        let ed_state = ctx.state.clone();
        let ed_active = ctx.active.clone();
        let ed_ui = ui.as_weak();
        let ed_handle = ctx.runtime.clone();
        let ed_shared = editor_shared;
        let ed_dir = playback_dir;
        ui.on_editor_send(move || {
            let Some(token) = current_token(&ed_active) else { return; };
            let Some(ui) = ed_ui.upgrade() else { return; };
            if ui.get_busy() {
                ui.set_notice("Wait for the current send to finish.".into());
                return;
            }
            let (path, is_video, image, strokes) = {
                let Ok(mut slot) = ed_shared.lock() else { return; };
                if !slot.current.is_empty() {
                    let current = std::mem::take(&mut slot.current);
                    slot.strokes.push(current);
                }
                (
                    slot.path.clone(),
                    slot.is_video,
                    slot.image.clone(),
                    slot.strokes.clone(),
                )
            };
            let path = path.unwrap_or_default();
            let rotate = ui.get_ed_rotate();
            let flip = ui.get_ed_flip();
            let crop = ui.get_ed_crop_square();
            let brighten = ui.get_ed_brighten();
            let trim_start = f64::from(ui.get_ed_trim_start());
            let trim_end = f64::from(ui.get_ed_trim_end());
            let state2 = ed_state.clone();
            let active2 = ed_active.clone();
            let ui2 = ed_ui.clone();
            let shared2 = ed_shared.clone();
            let dir2 = ed_dir.clone();
            ui.set_busy(true);
            ed_handle.spawn(async move {
                let staged = if is_video {
                    if trim_end <= trim_start {
                        Err("The trim end must be after the trim start.".to_owned())
                    } else {
                        let input = path.clone();
                        let nanos = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or_default();
                        let output = dir2.join(format!("trim-{nanos}.mp4"));
                        let trimmed = tokio::task::spawn_blocking({
                            let output = output.clone();
                            move || {
                                let status = std::process::Command::new("ffmpeg")
                                    .args(["-y", "-v", "error", "-ss"])
                                    .arg(format!("{trim_start:.3}"))
                                    .arg("-to")
                                    .arg(format!("{trim_end:.3}"))
                                    .arg("-i")
                                    .arg(&input)
                                    .args([
                                        "-c:v",
                                        "libx264",
                                        "-preset",
                                        "veryfast",
                                        "-crf",
                                        "23",
                                        "-c:a",
                                        "aac",
                                    ])
                                    .arg(&output)
                                    .status()
                                    .map_err(|error| ffmpeg_missing(&error))?;
                                if status.success() {
                                    Ok(output)
                                } else {
                                    Err("FFmpeg could not trim this video.".to_owned())
                                }
                            }
                        })
                        .await;
                        match trimmed {
                            Ok(Ok(trimmed_path)) => {
                                let quality = rustgram::telegram::media_store::get_media_settings(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
                                )
                                .await
                                .map(|s| s.video_quality)
                                .unwrap_or_else(|_| "balanced".to_owned());
                                let result = rustgram::telegram::media_store::stage_media(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
                                    trimmed_path.to_string_lossy().into_owned(),
                                    "video".into(),
                                    quality,
                                )
                                .await;
                                let _ = tokio::fs::remove_file(&trimmed_path).await;
                                result
                            }
                            Ok(Err(error)) => Err(error),
                            Err(_) => Err("The trim worker stopped.".to_owned()),
                        }
                    }
                } else if let Some(source) = image {
                    let encoded = tokio::task::spawn_blocking(move || {
                        let edited = apply_editor_ops(
                            &source,
                            rotate,
                            flip,
                            crop,
                            brighten,
                            &strokes,
                        );
                        let mut bytes = Vec::new();
                        edited
                            .write_to(
                                &mut std::io::Cursor::new(&mut bytes),
                                image::ImageFormat::Jpeg,
                            )
                            .ok()?;
                        Some(bytes)
                    })
                    .await
                    .ok()
                    .flatten();
                    match encoded {
                        Some(bytes) => {
                            let quality =
                                rustgram::telegram::media_store::get_media_settings(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
                                )
                                .await
                                .map(|s| s.photo_quality)
                                .unwrap_or_else(|_| "high".to_owned());
                            rustgram::telegram::media_store::stage_media_bytes(
                                native_host::State::new(&state2),
                                token.account.clone(),
                                "photo.jpg".into(),
                                "image/jpeg".into(),
                                "photo".into(),
                                quality,
                                bytes,
                            )
                            .await
                        }
                        None => Err("Could not encode the edited photo.".to_owned()),
                    }
                } else {
                    Err("No photo is loaded in the editor.".to_owned())
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else { return; };
                    ui.set_busy(false);
                    match staged {
                        Ok(asset) => {
                            if current_token(&active2).as_ref() != Some(&token) {
                                ui.set_error(
                                    "The chat changed while editing; the edited media was discarded."
                                        .into(),
                                );
                                return;
                            }
                            if let Ok(mut slot) = shared2.lock() {
                                *slot = EditorShared::default();
                            }
                            ui.set_editor_open(false);
                            if let Ok(mut active_ref) = active2.lock() {
                                active_ref.attachments.push((
                                    asset.id.clone(),
                                    asset.name.clone(),
                                    asset.kind.clone(),
                                ));
                                set_attachment_ui(&ui, &active_ref.attachments);
                            }
                            let draft = ui.get_draft().to_string();
                            ui.invoke_send_message(draft.into());
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
}
