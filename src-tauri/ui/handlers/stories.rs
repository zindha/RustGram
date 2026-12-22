//! Stories: tray, viewer, upload; voice recording and the mini app window.

use slint::{ComponentHandle, Model};

use crate::app::{
    apply_history, close_miniapp_webview, current_account, current_token, load_messages,
    rgb_to_image, set_attachment_ui, spawn_load_stories, spawn_show_story, stop_story_video,
};
use crate::handlers::UiContext;
use crate::playback::{
    fmt_time, probe_duration, start_recording, start_round_recording, transcode_to_ogg,
    SharedRecorder,
};
use crate::AppWindow;

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    recorder: SharedRecorder,
    playback_dir: &std::path::Path,
) {
    let recorder = recorder.clone();
    let playback_dir = playback_dir.to_path_buf();
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let st_state = state.clone();
        let st_active = active.clone();
        let st_ui = ui.as_weak();
        let st_handle = runtime.clone();
        let st_dir = playback_dir.clone();
        ui.on_open_stories(move |chat_id| {
            let (account, generation) = {
                let Ok(mut active) = st_active.lock() else {
                    return;
                };
                let Some(account) = active.account.clone() else {
                    return;
                };
                (account, active.next_story_request())
            };
            let chat_id = chat_id.to_string();
            let title = st_ui
                .upgrade()
                .and_then(|ui| {
                    let groups = ui.get_story_groups();
                    (0..groups.row_count()).find_map(|i| {
                        groups.row_data(i).and_then(|group| {
                            if group.chat_id.as_str() == chat_id.as_str() {
                                Some(group.title.to_string())
                            } else {
                                None
                            }
                        })
                    })
                })
                .unwrap_or_else(|| chat_id.clone());
            let state2 = st_state.clone();
            let active2 = st_active.clone();
            let ui2 = st_ui.clone();
            let handle2 = st_handle.clone();
            let dir2 = st_dir.clone();
            st_handle.spawn(async move {
                match state2.chat_stories(&account, &chat_id).await {
                    Ok(items) => {
                        {
                            let Ok(mut active_ref) = active2.lock() else {
                                return;
                            };
                            if active_ref.account.as_deref() != Some(account.as_str())
                                || active_ref.story_generation != generation
                            {
                                return;
                            }
                            active_ref.story_ids = items.iter().map(|item| item.story_id).collect();
                            active_ref.story_items = items;
                            active_ref.story_chat = Some(chat_id.clone());
                            active_ref.story_title = title;
                            active_ref.story_pos = 0;
                        }
                        spawn_show_story(&handle2, state2, active2, ui2, dir2, generation);
                    }
                    Err(error) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if !active2
                                .lock()
                                .is_ok_and(|a| a.story_generation == generation)
                            {
                                return;
                            }
                            if let Some(ui) = ui2.upgrade() {
                                ui.set_error(error.message.into());
                            }
                        });
                    }
                }
            });
        });
    }
    {
        let sn_active = active.clone();
        let sn_state = state.clone();
        let sn_ui = ui.as_weak();
        let sn_handle = runtime.clone();
        let sn_dir = playback_dir.clone();
        ui.on_story_next(move || {
            let moved = {
                let Ok(mut active_ref) = sn_active.lock() else {
                    return;
                };
                if active_ref.story_pos + 1 < active_ref.story_ids.len() {
                    active_ref.story_pos += 1;
                    Some(active_ref.next_story_request())
                } else {
                    None
                }
            };
            if let Some(generation) = moved {
                if let Some(ui) = sn_ui.upgrade() {
                    ui.set_story_loading(true);
                }
                spawn_show_story(
                    &sn_handle,
                    sn_state.clone(),
                    sn_active.clone(),
                    sn_ui.clone(),
                    sn_dir.clone(),
                    generation,
                );
            }
        });
    }
    {
        let sp_state2 = state.clone();
        let sp_active = active.clone();
        let sp_ui = ui.as_weak();
        let sp_handle = runtime.clone();
        let sp_dir = playback_dir.clone();
        ui.on_story_prev(move || {
            let moved = {
                let Ok(mut active_ref) = sp_active.lock() else {
                    return;
                };
                if active_ref.story_pos > 0 {
                    active_ref.story_pos -= 1;
                    Some(active_ref.next_story_request())
                } else {
                    None
                }
            };
            if let Some(generation) = moved {
                if let Some(ui) = sp_ui.upgrade() {
                    ui.set_story_loading(true);
                }
                spawn_show_story(
                    &sp_handle,
                    sp_state2.clone(),
                    sp_active.clone(),
                    sp_ui.clone(),
                    sp_dir.clone(),
                    generation,
                );
            }
        });
    }
    {
        let sc_active = active.clone();
        let sc_ui = ui.as_weak();
        ui.on_story_close(move || {
            if let Ok(mut active_ref) = sc_active.lock() {
                active_ref.next_story_request();
                active_ref.story_chat = None;
                if let Some(mut session) = active_ref.story_video.take() {
                    stop_story_video(&mut session);
                }
            }
            if let Some(ui) = sc_ui.upgrade() {
                ui.set_story_is_video(false);
                ui.set_story_open(false);
            }
        });
    }
    {
        let stv_active = active.clone();
        let stv_ui = ui.as_weak();
        ui.on_story_video_tick(move || {
            let Some(ui) = stv_ui.upgrade() else {
                return;
            };
            let Ok(mut active_ref) = stv_active.lock() else {
                return;
            };
            let Some(session) = active_ref.story_video.as_mut() else {
                return;
            };
            let (width, height) = (session.width, session.height);
            let mut latest: Option<Vec<u8>> = None;
            let mut ended = session.ended;
            if let Some(rx) = session.rx.as_ref() {
                loop {
                    match rx.try_recv() {
                        Ok(frame) => latest = Some(frame),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            ended = true;
                            break;
                        }
                    }
                }
            }
            if let Some(frame) = &latest {
                session.frames_shown += 1;
                ui.set_story_image(rgb_to_image(frame, width, height));
            }
            if ended {
                session.ended = true;
                if let Some(mut session) = active_ref.story_video.take() {
                    stop_story_video(&mut session);
                }
                ui.set_story_is_video(false);
            }
        });
    }
    {
        let mc_active = active.clone();
        let mc_ui = ui.as_weak();
        ui.on_miniapp_close(move || {
            close_miniapp_webview();
            if let Ok(mut active_ref) = mc_active.lock() {
                active_ref.miniapp_query = None;
                active_ref.miniapp_bot = 0;
                active_ref.miniapp_prolonged_at = None;
            }
            if let Some(ui) = mc_ui.upgrade() {
                ui.set_miniapp_open(false);
                ui.set_miniapp_url("".into());
            }
        });
    }
    {
        let up_state = state.clone();
        let up_active = active.clone();
        let up_ui = ui.as_weak();
        let up_handle = runtime.clone();
        ui.on_upload_story(move || {
            let Some(account) = current_account(&up_active) else {
                return;
            };
            let caption = up_ui
                .upgrade()
                .map(|ui| ui.get_draft().trim().to_string())
                .unwrap_or_default();
            let state2 = up_state.clone();
            let active2 = up_active.clone();
            let ui2 = up_ui.clone();
            let handle2 = up_handle.clone();
            up_handle.spawn(async move {
                let path = tokio::task::spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("Choose a story photo or video")
                        .add_filter(
                            "Media",
                            &["jpg", "jpeg", "png", "webp", "mp4", "mov", "mkv"],
                        )
                        .pick_file()
                })
                .await
                .ok()
                .flatten();
                let Some(path) = path else {
                    return;
                };
                let lower = path.to_string_lossy().to_ascii_lowercase();
                let is_video = [".mp4", ".mov", ".mkv", ".webm"]
                    .iter()
                    .any(|ext| lower.ends_with(ext));
                let duration = if is_video { probe_duration(&path) } else { 0.0 };
                let result = state2
                    .send_story(
                        &account,
                        &path.to_string_lossy(),
                        is_video,
                        duration,
                        &caption,
                    )
                    .await;
                let succeeded = result.is_ok();
                let shown_error = match &result {
                    Ok(_) => None,
                    Err(error) => Some(error.message.to_owned()),
                };
                let reload_ui = ui2.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui2.upgrade() {
                        match &shown_error {
                            None => ui.set_notice("Story posted.".into()),
                            Some(error) => ui.set_error(error.clone().into()),
                        }
                    }
                });
                if succeeded {
                    spawn_load_stories(&handle2, state2, active2, reload_ui);
                }
            });
        });
    }
    {
        let rec_state = state.clone();
        let rec_host = host.clone();
        let rec_active = active.clone();
        let rec_ui = ui.as_weak();
        let rec_handle = runtime.clone();
        let rec_dir = playback_dir.clone();
        let rec_shared = recorder.clone();
        ui.on_toggle_record(move || {
            let Some(token) = current_token(&rec_active) else {
                return;
            };
            let Some(ui) = rec_ui.upgrade() else {
                return;
            };
            let was_recording = rec_shared
                .lock()
                .map(|slot| slot.is_some())
                .unwrap_or(false);
            if was_recording {
                let rec = match rec_shared.lock() {
                    Ok(mut slot) => slot.take(),
                    Err(_) => None,
                };
                let Some(mut rec) = rec else {
                    return;
                };
                rec.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let round = rec.round;
                ui.set_recording(false);
                ui.set_recording_round(false);
                let join_handle = rec.handle.take();
                let wav_path = rec.path.clone();
                let duration_secs = rec.started.elapsed().as_secs() as i32;
                let state2 = rec_state.clone();
                let host2 = rec_host.clone();
                let active2 = rec_active.clone();
                let ui2 = rec_ui.clone();
                let dir2 = rec_dir.clone();
                let rec_handle2 = rec_handle.clone();
                // Slint weak references can only be upgraded on this thread.
                let busy_at_stop = ui.get_busy();
                rec_handle.spawn(async move {
                    let recorded = tokio::task::spawn_blocking(move || {
                        join_handle
                            .map(|handle| handle.join().ok().and_then(|result| result.ok()))
                            .unwrap_or_default()
                    })
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(wav_path);
                    let busy = busy_at_stop
                        || active2.lock().map_or(true, |active| {
                            active
                                .sending
                                .contains(&(token.account.clone(), token.chat.clone()))
                        });
                    // A round recording is already an MP4; send or stage it
                    // directly. A voice recording transcodes WAV to Ogg/Opus.
                    enum VoiceOutcome {
                        Sent,
                        Staged(Result<rustgram::telegram::media_store::MediaAsset, String>),
                        Failed(String),
                    }
                    let outcome = if round {
                        if busy {
                            VoiceOutcome::Staged(
                                rustgram::telegram::media_store::stage_media(
                                    native_host::State::new(&state2),
                                    token.account.clone(),
                                    recorded.to_string_lossy().into_owned(),
                                    "round".into(),
                                    "balanced".into(),
                                )
                                .await,
                            )
                        } else {
                            match state2
                                .send_video_note(
                                    &token.account,
                                    &token.chat,
                                    &recorded,
                                    duration_secs,
                                    &host2,
                                )
                                .await
                            {
                                Ok(_) => VoiceOutcome::Sent,
                                Err(error) => VoiceOutcome::Failed(error.message.to_owned()),
                            }
                        }
                    } else {
                        let ogg_path = recorded.with_extension("ogg");
                        let transcoded = {
                            let input = recorded.clone();
                            let output = ogg_path.clone();
                            tokio::task::spawn_blocking(move || transcode_to_ogg(&input, &output))
                                .await
                                .ok()
                        };
                        match transcoded {
                            Some(Ok(())) => {
                                if busy {
                                    VoiceOutcome::Staged(
                                        rustgram::telegram::media_store::stage_media(
                                            native_host::State::new(&state2),
                                            token.account.clone(),
                                            ogg_path.to_string_lossy().into_owned(),
                                            "audio".into(),
                                            "balanced".into(),
                                        )
                                        .await,
                                    )
                                } else {
                                    match state2
                                        .send_voice_note(
                                            &token.account,
                                            &token.chat,
                                            &ogg_path,
                                            duration_secs,
                                            &host2,
                                        )
                                        .await
                                    {
                                        Ok(_) => VoiceOutcome::Sent,
                                        Err(error) => {
                                            VoiceOutcome::Failed(error.message.to_owned())
                                        }
                                    }
                                }
                            }
                            _ => VoiceOutcome::Failed(
                                "Could not encode the voice message.".to_owned(),
                            ),
                        }
                    };
                    let _ = tokio::fs::remove_file(&recorded).await;
                    let _ = dir2;
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = ui2.upgrade() else {
                            return;
                        };
                        let kind = if round {
                            "Round video"
                        } else {
                            "Voice message"
                        };
                        if current_token(&active2).as_ref() != Some(&token) {
                            ui.set_notice(format!("{kind} handled in the previous chat.").into());
                            return;
                        }
                        match outcome {
                            VoiceOutcome::Sent => {
                                ui.set_notice(format!("{kind} sent.").into());
                                // Refresh history so the note appears.
                                let state3 = state2.clone();
                                let active3 = active2.clone();
                                let ui3 = ui.as_weak();
                                let token3 = token.clone();
                                rec_handle2.spawn(async move {
                                    let oldest = active3.lock().ok().and_then(|active_ref| {
                                        active_ref.history.messages.keys().next().copied()
                                    });
                                    let page = load_messages(
                                        &state3,
                                        &token3.account,
                                        &token3.chat,
                                        oldest,
                                    )
                                    .await
                                    .ok();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        let Some(ui) = ui3.upgrade() else {
                                            return;
                                        };
                                        let Ok(mut active_ref) = active3.lock() else {
                                            return;
                                        };
                                        if !active_ref.matches(&token3) {
                                            return;
                                        }
                                        if let Some(page) = page {
                                            apply_history(&ui, &mut active_ref, page, 0);
                                        }
                                    });
                                });
                            }
                            VoiceOutcome::Staged(Ok(asset)) => {
                                ui.set_notice(
                                    format!("{kind} staged — press Send when ready.").into(),
                                );
                                if let Ok(mut active_ref) = active2.lock() {
                                    active_ref.attachments.push((
                                        asset.id.clone(),
                                        asset.name.clone(),
                                        asset.kind.clone(),
                                    ));
                                    set_attachment_ui(&ui, &active_ref.attachments);
                                }
                            }
                            VoiceOutcome::Staged(Err(error)) => ui.set_error(error.into()),
                            VoiceOutcome::Failed(message) => ui.set_error(message.into()),
                        }
                    });
                });
                return;
            }
            if let Err(error) = std::fs::create_dir_all(&rec_dir) {
                ui.set_error(format!("Could not create the recording folder: {error}").into());
                return;
            }
            match start_recording(&rec_dir) {
                Ok(recording) => {
                    if let Ok(mut slot) = rec_shared.lock() {
                        *slot = Some(recording);
                    }
                    ui.set_recording(true);
                    ui.set_recording_round(false);
                    ui.set_record_time_text("0:00".into());
                }
                Err(error) => ui.set_error(error.into()),
            }
        });
    }
    {
        let rec_active = active.clone();
        let rec_ui = ui.as_weak();
        let rec_dir = playback_dir.clone();
        let rec_shared = recorder.clone();
        ui.on_toggle_round_record(move || {
            if current_token(&rec_active).is_none() {
                return;
            }
            let Some(ui) = rec_ui.upgrade() else {
                return;
            };
            if rec_shared
                .lock()
                .map(|slot| slot.is_some())
                .unwrap_or(false)
            {
                return;
            }
            if let Err(error) = std::fs::create_dir_all(&rec_dir) {
                ui.set_error(format!("Could not create the recording folder: {error}").into());
                return;
            }
            match start_round_recording(&rec_dir) {
                Ok(recording) => {
                    if let Ok(mut slot) = rec_shared.lock() {
                        *slot = Some(recording);
                    }
                    ui.set_recording(true);
                    ui.set_recording_round(true);
                    ui.set_record_time_text("0:00".into());
                }
                Err(error) => ui.set_error(error.into()),
            }
        });
    }
    {
        let tick_rec = recorder.clone();
        let tick_ui = ui.as_weak();
        ui.on_record_tick(move || {
            let Some(ui) = tick_ui.upgrade() else {
                return;
            };
            let elapsed = tick_rec
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().map(|rec| rec.started.elapsed().as_secs_f64()))
                .unwrap_or(0.0);
            ui.set_record_time_text(fmt_time(elapsed).into());
        });
    }
}
