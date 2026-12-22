//! Audio playback (music and voice messages) and video playback transport.

use slint::ComponentHandle;

use crate::app::{
    current_token, playback_handles, rgb_to_image, seek_video_locked, spawn_play_audio,
    toggle_audio_session, PlayAudioJob,
};
use crate::handlers::UiContext;
use crate::playback::{fmt_time, stop_playback, PlaybackState};
use crate::AppWindow;

pub(crate) fn register(ui: &AppWindow, ctx: &UiContext, playback_dir: &std::path::Path) {
    let playback_dir = playback_dir.to_path_buf();
    let state = ctx.state.clone();
    let active = ctx.active.clone();
    let runtime = ctx.runtime.clone();
    {
        let pa_state = state.clone();
        let pa_active = active.clone();
        let pa_ui = ui.as_weak();
        let pa_handle = runtime.clone();
        let pa_dir = playback_dir.clone();
        ui.on_play_audio(move |message_id| {
            let Some(token) = current_token(&pa_active) else {
                return;
            };
            let Some((playback, engine)) = playback_handles(&pa_active) else {
                return;
            };
            let is_current = {
                match playback.lock() {
                    Ok(state_ref) => {
                        matches!(&*state_ref, PlaybackState::Audio(s) if s.message_id == message_id)
                    }
                    Err(_) => false,
                }
            };
            if is_current {
                if let Some(playing) = toggle_audio_session(&playback, &engine) {
                    if let Some(ui) = pa_ui.upgrade() {
                        ui.set_audio_playing(playing);
                    }
                }
                return;
            }
            spawn_play_audio(
                &pa_handle,
                PlayAudioJob {
                    state: pa_state.clone(),
                    playback,
                    engine,
                    dir: pa_dir.clone(),
                    active: pa_active.clone(),
                    ui_weak: pa_ui.clone(),
                    token,
                    message_id,
                },
            );
        });
    }
    {
        let ta_active = active.clone();
        let ta_ui = ui.as_weak();
        ui.on_toggle_audio(move || {
            let Some((playback, engine)) = playback_handles(&ta_active) else {
                return;
            };
            if let Some(playing) = toggle_audio_session(&playback, &engine) {
                if let Some(ui) = ta_ui.upgrade() {
                    ui.set_audio_playing(playing);
                }
            }
        });
    }
    {
        let sa_active = active.clone();
        let sa_ui = ui.as_weak();
        ui.on_seek_audio(move |value| {
            let Some((playback, engine)) = playback_handles(&sa_active) else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Audio(session) = &mut *state_ref else {
                    return;
                };
                // The slider's changed signal also fires for ticker-driven
                // updates while playing; only restart the sink for real seeks.
                if session.playing && (f64::from(value) - session.position()).abs() < 0.75 {
                    return;
                }
                let clamped = (value as f64).clamp(0.0, session.duration.max(0.0));
                session.base_pos = clamped;
                session.since = if session.playing {
                    Some(std::time::Instant::now())
                } else {
                    None
                };
                (
                    clamped,
                    session.duration,
                    session.wav_path.clone(),
                    session.playing,
                    session.volume(),
                )
            };
            let (clamped, duration, wav_path, playing, volume) = computed;
            if let Ok(mut engine_ref) = engine.lock() {
                let _ = engine_ref.play_at(&wav_path, clamped, volume, !playing);
            }
            if let Some(ui) = sa_ui.upgrade() {
                ui.set_audio_position(clamped as f32);
                ui.set_audio_time_text(
                    format!("{} / {}", fmt_time(clamped), fmt_time(duration)).into(),
                );
            }
        });
    }
    {
        let sta_active = active.clone();
        let sta_ui = ui.as_weak();
        ui.on_stop_audio(move || {
            if let Some((playback, engine)) = playback_handles(&sta_active) {
                stop_playback(&playback, &engine);
            }
            if let Some(ui) = sta_ui.upgrade() {
                ui.set_audio_open(false);
                ui.set_audio_playing(false);
                ui.set_audio_position(0.0);
            }
        });
    }
    {
        let tam_active = active.clone();
        let tam_ui = ui.as_weak();
        ui.on_toggle_audio_mute(move || {
            let Some((playback, engine)) = playback_handles(&tam_active) else {
                return;
            };
            let toggled = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Audio(session) = &mut *state_ref else {
                    return;
                };
                session.muted = !session.muted;
                (session.muted, session.volume())
            };
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.set_volume(toggled.1);
            }
            if let Some(ui) = tam_ui.upgrade() {
                ui.set_audio_muted(toggled.0);
            }
        });
    }
    {
        let at_active = active.clone();
        let at_ui = ui.as_weak();
        ui.on_audio_tick(move || {
            let Some((playback, engine)) = playback_handles(&at_active) else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Audio(session) = &mut *state_ref else {
                    return;
                };
                let pos = session.position();
                let ended =
                    session.playing && session.duration > 0.0 && pos >= session.duration - 0.05;
                if ended {
                    session.base_pos = session.duration;
                    session.since = None;
                    session.playing = false;
                }
                (pos, session.duration, session.playing, ended)
            };
            let (pos, duration, playing, ended) = computed;
            if ended {
                if let Ok(mut engine_ref) = engine.lock() {
                    engine_ref.stop();
                }
            }
            if let Some(ui) = at_ui.upgrade() {
                ui.set_audio_position(pos as f32);
                ui.set_audio_time_text(
                    format!("{} / {}", fmt_time(pos), fmt_time(duration)).into(),
                );
                ui.set_audio_playing(playing);
            }
        });
    }
    {
        let nav_state = state.clone();
        let nav_active = active.clone();
        let nav_ui = ui.as_weak();
        let nav_handle = runtime.clone();
        let nav_dir = playback_dir.clone();
        let neighbor = move |delta: i32| {
            let Some(token) = current_token(&nav_active) else {
                return;
            };
            let Some((playback, engine)) = playback_handles(&nav_active) else {
                return;
            };
            let current = {
                match playback.lock() {
                    Ok(state_ref) => match &*state_ref {
                        PlaybackState::Audio(session) => Some(session.message_id),
                        _ => None,
                    },
                    Err(_) => None,
                }
            };
            let ids: Vec<i32> = {
                let Ok(active_ref) = nav_active.lock() else {
                    return;
                };
                active_ref
                    .history
                    .messages
                    .values()
                    .filter(|message| {
                        let by_info = active_ref
                            .media_info
                            .get(&message.id)
                            .is_some_and(|info| matches!(info.kind.as_str(), "audio" | "voice"));
                        let by_name = message
                            .document_name
                            .as_deref()
                            .map(|name| {
                                let lower = name.to_ascii_lowercase();
                                [".mp3", ".m4a", ".wav", ".ogg", ".opus", ".flac", ".aac"]
                                    .iter()
                                    .any(|ext| lower.ends_with(ext))
                            })
                            .unwrap_or(false);
                        by_info || by_name
                    })
                    .map(|message| message.id)
                    .collect()
            };
            let Some(current) = current else {
                return;
            };
            let Some(index) = ids.iter().position(|id| *id == current) else {
                return;
            };
            let next = (index as i32 + delta).clamp(0, ids.len() as i32 - 1);
            let Some(next_id) = ids.get(next as usize).copied() else {
                return;
            };
            if next_id == current {
                return;
            }
            spawn_play_audio(
                &nav_handle,
                PlayAudioJob {
                    state: nav_state.clone(),
                    playback,
                    engine,
                    dir: nav_dir.clone(),
                    active: nav_active.clone(),
                    ui_weak: nav_ui.clone(),
                    token,
                    message_id: next_id,
                },
            );
        };
        ui.on_audio_prev(move || neighbor(-1));
    }
    {
        let nav_state = state.clone();
        let nav_active = active.clone();
        let nav_ui = ui.as_weak();
        let nav_handle = runtime.clone();
        let nav_dir = playback_dir.clone();
        let neighbor = move |delta: i32| {
            let Some(token) = current_token(&nav_active) else {
                return;
            };
            let Some((playback, engine)) = playback_handles(&nav_active) else {
                return;
            };
            let current = {
                match playback.lock() {
                    Ok(state_ref) => match &*state_ref {
                        PlaybackState::Audio(session) => Some(session.message_id),
                        _ => None,
                    },
                    Err(_) => None,
                }
            };
            let ids: Vec<i32> = {
                let Ok(active_ref) = nav_active.lock() else {
                    return;
                };
                active_ref
                    .history
                    .messages
                    .values()
                    .filter(|message| {
                        let by_info = active_ref
                            .media_info
                            .get(&message.id)
                            .is_some_and(|info| matches!(info.kind.as_str(), "audio" | "voice"));
                        let by_name = message
                            .document_name
                            .as_deref()
                            .map(|name| {
                                let lower = name.to_ascii_lowercase();
                                [".mp3", ".m4a", ".wav", ".ogg", ".opus", ".flac", ".aac"]
                                    .iter()
                                    .any(|ext| lower.ends_with(ext))
                            })
                            .unwrap_or(false);
                        by_info || by_name
                    })
                    .map(|message| message.id)
                    .collect()
            };
            let Some(current) = current else {
                return;
            };
            let Some(index) = ids.iter().position(|id| *id == current) else {
                return;
            };
            let next = (index as i32 + delta).clamp(0, ids.len() as i32 - 1);
            let Some(next_id) = ids.get(next as usize).copied() else {
                return;
            };
            if next_id == current {
                return;
            }
            spawn_play_audio(
                &nav_handle,
                PlayAudioJob {
                    state: nav_state.clone(),
                    playback,
                    engine,
                    dir: nav_dir.clone(),
                    active: nav_active.clone(),
                    ui_weak: nav_ui.clone(),
                    token,
                    message_id: next_id,
                },
            );
        };
        ui.on_audio_next(move || neighbor(1));
    }
    {
        let vt_active = active.clone();
        let vt_ui = ui.as_weak();
        ui.on_video_tick(move || {
            let Some((playback, engine)) = playback_handles(&vt_active) else {
                return;
            };
            let Some(ui) = vt_ui.upgrade() else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                let mut latest: Option<Vec<u8>> = None;
                let mut ended_now = false;
                if let Some(rx) = &session.rx {
                    loop {
                        match rx.try_recv() {
                            Ok(frame) => {
                                latest = Some(frame);
                                session.frames_shown += 1;
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                ended_now = true;
                                break;
                            }
                        }
                    }
                }
                if ended_now {
                    session.ended = true;
                }
                let pos = if session.fps > 0.0 {
                    ((session.frames_shown as f64) / session.fps).min(session.duration)
                } else {
                    0.0
                };
                (
                    latest,
                    session.width,
                    session.height,
                    pos,
                    session.duration,
                    session.ended && session.playing,
                )
            };
            let (latest, width, height, pos, duration, ended_while_playing) = computed;
            if let Some(frame) = latest {
                if width > 0 && height > 0 {
                    ui.set_viewer_image(rgb_to_image(&frame, width, height));
                }
            }
            ui.set_viewer_position(pos as f32);
            ui.set_viewer_time_text(format!("{} / {}", fmt_time(pos), fmt_time(duration)).into());
            if ended_while_playing {
                if let Ok(mut state_ref) = playback.lock() {
                    if let PlaybackState::Video(session) = &mut *state_ref {
                        session.playing = false;
                    }
                }
                if let Ok(mut engine_ref) = engine.lock() {
                    engine_ref.stop();
                }
                ui.set_viewer_playing(false);
            }
        });
    }
    {
        let tv_active = active.clone();
        let tv_ui = ui.as_weak();
        ui.on_toggle_video_play(move || {
            let Some((playback, engine)) = playback_handles(&tv_active) else {
                return;
            };
            enum Act {
                Pause,
                Resume,
                Restart,
            }
            let (act, playing) = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                let pos = if session.fps > 0.0 {
                    (session.frames_shown as f64) / session.fps
                } else {
                    0.0
                };
                if session.playing {
                    session.playing = false;
                    (Act::Pause, false)
                } else if session.ended
                    || (session.duration > 0.0 && pos >= session.duration - 0.05)
                {
                    session.playing = true;
                    let _ = seek_video_locked(session, &engine, 0.0);
                    (Act::Restart, true)
                } else {
                    session.playing = true;
                    (Act::Resume, true)
                }
            };
            let restarted = matches!(act, Act::Restart);
            match act {
                Act::Pause => {
                    if let Ok(mut engine_ref) = engine.lock() {
                        engine_ref.pause();
                    }
                }
                Act::Resume => {
                    if let Ok(mut engine_ref) = engine.lock() {
                        engine_ref.resume();
                    }
                }
                Act::Restart => {}
            }
            if let Some(ui) = tv_ui.upgrade() {
                ui.set_viewer_playing(playing);
                if restarted {
                    ui.set_viewer_position(0.0);
                    let duration = {
                        match playback.lock() {
                            Ok(state_ref) => match &*state_ref {
                                PlaybackState::Video(session) => session.duration,
                                _ => 0.0,
                            },
                            Err(_) => 0.0,
                        }
                    };
                    ui.set_viewer_time_text(format!("0:00 / {}", fmt_time(duration)).into());
                }
            }
        });
    }
    {
        let sv_active = active.clone();
        let sv_ui = ui.as_weak();
        ui.on_seek_video(move |value| {
            let Some((playback, engine)) = playback_handles(&sv_active) else {
                return;
            };
            let computed = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                // Ignore ticker-driven slider updates; restart only for seeks.
                let current = if session.fps > 0.0 {
                    (session.frames_shown as f64) / session.fps
                } else {
                    0.0
                };
                if session.playing && (f64::from(value) - current).abs() < 0.75 {
                    return;
                }
                let clamped = (value as f64).clamp(0.0, session.duration.max(0.0));
                let result = seek_video_locked(session, &engine, clamped);
                (clamped, session.duration, result)
            };
            let (clamped, duration, result) = computed;
            if let Some(ui) = sv_ui.upgrade() {
                match result {
                    Ok(()) => {
                        ui.set_viewer_position(clamped as f32);
                        ui.set_viewer_time_text(
                            format!("{} / {}", fmt_time(clamped), fmt_time(duration)).into(),
                        );
                    }
                    Err(error) => ui.set_error(error.into()),
                }
            }
        });
    }
    {
        let tvm_active = active.clone();
        let tvm_ui = ui.as_weak();
        ui.on_toggle_video_mute(move || {
            let Some((playback, engine)) = playback_handles(&tvm_active) else {
                return;
            };
            let toggled = {
                let Ok(mut state_ref) = playback.lock() else {
                    return;
                };
                let PlaybackState::Video(session) = &mut *state_ref else {
                    return;
                };
                session.muted = !session.muted;
                (session.muted, if session.muted { 0.0 } else { 1.0 })
            };
            if let Ok(mut engine_ref) = engine.lock() {
                engine_ref.set_volume(toggled.1);
            }
            if let Some(ui) = tvm_ui.upgrade() {
                ui.set_viewer_muted(toggled.0);
            }
        });
    }
}
