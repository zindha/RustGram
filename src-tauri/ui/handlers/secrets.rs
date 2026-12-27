//! Secret chats use an independent composer, outside the cloud draft and outbox paths.
use super::{secret_scope::Scope, UiContext};
use crate::{
    app::{current_account, current_token, playback_handles},
    playback::{
        fmt_time, start_recording, start_round_recording, transcode_to_ogg, PlaybackState,
        SharedRecorder,
    },
    AppWindow, SecretLine, SecretRow,
};
use rustgram::telegram::{
    secret_chats::{self, EncryptedChatState, SecretChat},
    TelegramState,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::sync::{Arc, Mutex};

const TIMER_SECONDS: [i32; 8] = [0, 5, 10, 30, 60, 3600, 86400, 604800];

/// Telegram-style four-emoji visualization of the shared-key fingerprint.
/// Both clients derive the same picture from the same 64-bit fingerprint.
fn key_visual_id(fingerprint: i64) -> String {
    if fingerprint == 0 {
        return String::new();
    }
    // Subset of the official emoji used by Telegram clients for key visualization.
    const EMOJI: [&str; 32] = [
        "😀", "😏", "😬", "😱", "😺", "😸", "😻", "😽", "😼", "🙈", "🙉", "🙊", "👶", "👧", "👦",
        "👩", "👨", "👵", "👴", "👦", "👧", "👱", "👩", "👨", "👩", "👨", "👮", "👷", "💂", "👶",
        "👼", "🎁",
    ];
    let bits = fingerprint.to_le_bytes();
    (0..4)
        .map(|i| {
            let index = ((bits[i * 2] as usize) | ((bits[i * 2 + 1] as usize & 0x7) << 8)) % 32;
            EMOJI[index]
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn focused(ui: &AppWindow) -> bool {
    if !ui.window().is_visible()
        || ui.window().is_minimized()
        || ui.get_streamer_mode()
        || ui.get_app_locked()
        || !ui.get_secret_open()
    {
        return false;
    }
    #[cfg(windows)]
    {
        // SAFETY: GetForegroundWindow takes no arguments. Compare the opaque handle only.
        let foreground =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        !foreground.is_null()
            && rustgram::local_data::platform::own_window_hwnd() == Some(foreground as usize)
    }
    #[cfg(not(windows))]
    {
        ui.get_secret_input_focused()
    }
}

/// True on the tick when PrintScreen went down since the previous tick.
#[cfg(windows)]
fn screenshot_pressed() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WAS_DOWN: AtomicBool = AtomicBool::new(false);
    // SAFETY: GetAsyncKeyState takes only the virtual-key code. VK_SNAPSHOT is
    // the PrintScreen key; the short reports key state since the last call.
    let down = unsafe {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
            windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SNAPSHOT as i32,
        ) != 0
    };
    let was = WAS_DOWN.swap(down, Ordering::Relaxed);
    down && !was
}

#[cfg(not(windows))]
fn screenshot_pressed() -> bool {
    false
}

fn title(ui: &AppWindow, user: i64) -> String {
    let id = user.to_string();
    ui.get_chats()
        .iter()
        .find(|c| c.id.as_str() == id)
        .map_or_else(|| format!("ID {user}"), |c| format!("{} · {user}", c.title))
}

fn reset(ui: &AppWindow) {
    ui.set_secret_progress(-1);
    ui.set_secret_file_id("".into());
    ui.set_secret_removal("".into());
    ui.set_secret_busy(false);
    ui.set_secret_draft("".into());
    ui.set_secret_title("".into());
    ui.set_secret_error("".into());
    ui.set_secret_lines(ModelRc::default());
    ui.set_secret_rows(ModelRc::default());
    ui.set_secret_page("inbox".into());
    ui.set_secret_recording(false);
    ui.set_secret_round(false);
    ui.set_secret_record_time_text("0:00".into());
    ui.set_secret_key_id("".into());
    ui.set_secret_notice("".into());
}

fn refresh(ui: &AppWindow, state: &TelegramState, scope: &Scope, chats: &[SecretChat]) {
    if ui.get_secret_page() == "inbox" {
        let rows: Vec<_> = chats
            .iter()
            .map(|chat| SecretRow {
                id: chat.chat_id as i32,
                title: title(ui, chat.user_id).into(),
                ready: chat.state == EncryptedChatState::Ready,
                incoming: !chat.originator,
            })
            .collect();
        if !ui.get_secret_rows().iter().eq(rows.iter().cloned()) {
            ui.set_secret_rows(ModelRc::new(VecModel::from(rows)));
        }
        return;
    }
    if ui.get_secret_page() == "start" {
        return;
    }
    let Some(chat) = chats.iter().find(|c| c.chat_id == scope.id) else {
        reset(ui);
        return;
    };
    ui.set_secret_title(title(ui, chat.user_id).into());
    ui.set_secret_key_id(key_visual_id(chat.key_fingerprint).into());
    ui.set_secret_notice(
        state
            .secret_chat(&scope.account)
            .and_then(|manager| manager.latest_notice(scope.id))
            .unwrap_or_default()
            .into(),
    );
    if chat.state == EncryptedChatState::Ready {
        ui.set_secret_page(if chat.read_only { "read-only" } else { "ready" }.into());
        ui.set_secret_ttl(chat.ttl);
        if !ui.get_secret_busy() {
            ui.set_secret_timer_index(
                TIMER_SECONDS
                    .iter()
                    .position(|&n| n == chat.ttl)
                    .map_or(-1, |i| i as i32),
            );
        }
        let lines: Vec<_> = state
            .secret_chat(&scope.account)
            .map(|manager| {
                manager.warm_previews(&scope.account, scope.id);
                manager
                    .visible_messages(scope.id, focused(ui))
                    .into_iter()
                    .map(|m| {
                        let decoded = (m.has_file()
                            && m.attachment().is_none_or(|(name, _)| {
                                image::ImageFormat::from_path(name).is_ok()
                            }))
                        .then(|| manager.preview(&scope.account, scope.id, m.random_id))
                        .flatten();
                        let image = decoded.map(|thumb| {
                            let buffer =
                                slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                                    &thumb.rgba,
                                    thumb.width,
                                    thumb.height,
                                );
                            slint::Image::from_rgba8(buffer)
                        });
                        let name = m.attachment().map_or("", |a| a.0);
                        let kind = if name.ends_with(".ogg") {
                            "Voice message"
                        } else if name.ends_with(".mp4") {
                            "Round video"
                        } else {
                            ""
                        };
                        SecretLine {
                            image: image.unwrap_or_default(),
                            filename: name.into(),
                            file_size: m.attachment().map_or(0, |a| a.1 as i32),
                            unavailable: m.unavailable,
                            message_id: m.random_id.to_string().into(),
                            remaining: m.remaining().map_or(-1, |seconds| seconds as i32),
                            timed: m.ttl > 0,
                            body: if kind.is_empty() {
                                m.text
                            } else {
                                kind.to_owned()
                            }
                            .into(),
                            outgoing: m.outgoing,
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let pending = ui.get_secret_removal();
        if !pending.is_empty()
            && pending != "clear"
            && !lines.iter().any(|m| m.message_id == pending)
        {
            ui.set_secret_removal("".into());
        }
        let images_changed = ui
            .get_secret_lines()
            .iter()
            .zip(lines.iter())
            .any(|(old, new)| old.image != new.image);
        if images_changed || !ui.get_secret_lines().iter().eq(lines.iter().cloned()) {
            ui.set_secret_lines(ModelRc::new(VecModel::from(lines)));
        }
    } else {
        ui.set_secret_page(
            if chat.originator {
                "waiting"
            } else {
                "incoming"
            }
            .into(),
        );
    }
}

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    recorder: SharedRecorder,
    playback_dir: &std::path::Path,
) {
    let recorder = recorder.clone();
    let playback_dir = playback_dir.to_path_buf();
    let scope = Arc::new(Mutex::new(Scope::new("", 0, 0)));
    let weak = ui.as_weak();
    let tick_rec = recorder.clone();
    let tick_ui = weak.clone();
    let active = ctx.active.clone();
    let state = ctx.state.clone();
    let current = scope.clone();
    ui.on_secret_refresh(move || {
        let Some(ui) = weak.upgrade() else { return };
        let account = current_account(&active).unwrap_or_default();
        let mut chats = state.list_secret_chats(&account);
        chats.sort_by_key(|c| {
            (
                c.originator || c.state != EncryptedChatState::Pending,
                c.chat_id,
            )
        });
        ui.set_secret_pending(
            chats
                .iter()
                .any(|c| !c.originator && c.state == EncryptedChatState::Pending),
        );
        if !ui.get_secret_open() {
            return;
        }
        let view = current.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if account != view.account || ui.get_app_locked() || !ui.get_signed_in() {
            ui.invoke_secret_action("close".into(), 0);
        } else if !ui.get_secret_busy()
            || matches!(ui.get_secret_page().as_str(), "ready" | "read-only")
        {
            refresh(&ui, &state, &view, &chats);
        }
    });

    let weak = ui.as_weak();
    let active = ctx.active.clone();
    let state = ctx.state.clone();
    let host = ctx.host.clone();
    let runtime = ctx.runtime.clone();
    let shot_scope = scope.clone();
    let shot_state = state.clone();
    let shot_runtime = ctx.runtime.clone();
    let tick_active = ctx.active.clone();
    ui.on_secret_action(move |action, id| {
        let Some(ui) = weak.upgrade() else { return };
        // clear_conversation already holds the active chat lock when closing.
        let account = if action == "close" {
            String::new()
        } else {
            current_account(&active).unwrap_or_default()
        };
        let mut view = scope.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if action == "close"
            || account.is_empty()
            || !ui.get_signed_in()
            || ui.get_app_locked()
            || (ui.get_secret_open() && view.account != account)
        {
            *scope.lock().unwrap_or_else(|e| e.into_inner()) = Scope::new("", 0, view.epoch + 1);
            if ui.get_secret_open() && ui.get_viewer_open() && ui.get_viewer_is_video() {
                if let Some((playback, engine)) = playback_handles(&active) {
                    crate::playback::stop_playback(&playback, &engine);
                }
                ui.set_viewer_open(false);
                ui.set_viewer_is_video(false);
            }
            ui.set_secret_open(false);
            ui.set_secret_pending(false);
            reset(&ui);
            return;
        }
        if ui.get_secret_busy() {
            return;
        }
        if matches!(action.as_str(), "inbox" | "private" | "select") {
            if state.secret_chat(&account).is_none() {
                ui.set_error("Secret chats are unavailable. Check the connection and local storage before trying again.".into());
                return;
            }
            let mut selected = i64::from(id);
            let mut page = if action == "inbox" {
                "inbox"
            } else {
                "waiting"
            };
            let mut heading = String::new();
            if action == "private" {
                let Some(token) = current_token(&active).filter(|t| t.account == account) else {
                    return;
                };
                let Some(user) = token.chat.parse::<i64>().ok().filter(|id| *id > 0) else {
                    return;
                };
                let chats: Vec<_> = state
                    .list_secret_chats(&account)
                    .into_iter()
                    // Legacy history stays accessible through the sidebar inbox.
                    .filter(|chat| chat.user_id == user && !chat.read_only)
                    .collect();
                match chats.as_slice() {
                    [] => {
                        page = "start";
                        selected = user;
                        heading = title(&ui, user);
                    }
                    [chat] => selected = chat.chat_id,
                    _ => page = "inbox",
                }
            }
            *scope.lock().unwrap_or_else(|e| e.into_inner()) =
                Scope::new(&account, selected, view.epoch + 1);
            reset(&ui);
            ui.set_secret_title(heading.into());
            ui.set_secret_page(page.into());
            ui.set_secret_open(true);
            ui.invoke_secret_refresh();
            return;
        }
        if !ui.get_secret_open() || view.account != account {
            return;
        }
        let page = ui.get_secret_page();
        let pending=ui.get_secret_removal();
        let mut target=0i64;
        let question=ui.get_secret_file_question().to_string();
        let text = match (action.as_str(), page.as_str()) {
            ("attach","ready")=>String::new(),
            ("voice","ready")=>String::new(),
            ("round","ready")=>String::new(),
            ("play","ready"|"read-only")=>{
                let selected=ui.get_secret_file_id();
                let Some(line)=ui.get_secret_lines().iter().find(|m|m.message_id==selected && m.filename.ends_with(".mp4")) else{return};
                let Ok(value)=selected.parse::<i64>() else{return};target=value;
                String::new()
            }
            ("save-file","ready")=>{
                let selected=ui.get_secret_file_id();
                let Some(line)=ui.get_secret_lines().iter().find(|m|m.message_id==selected && !m.filename.is_empty()) else{return};
                let Ok(value)=selected.parse::<i64>() else{return};target=value;
                line.filename.to_string()
            }
            ("delete","ready") if ui.get_secret_lines().iter().any(|m|m.message_id==pending)=>{
                let Ok(value)=pending.parse::<i64>() else {return};
                target=value;
                String::new()
            }
            ("clear","ready") if pending=="clear"=>String::new(),
            ("send", "ready") if !ui.get_secret_draft().trim().is_empty() => {
                ui.get_secret_draft().to_string()
            }
            ("timer", "ready") if TIMER_SECONDS.get(id as usize).is_some()=>String::new(),
            ("screenshot", "ready") => String::new(),
            ("request", "start")
            | ("accept", "incoming")
            | ("discard", "incoming" | "waiting" | "ready" | "read-only") => String::new(),
            _ => return,
        };
        ui.set_secret_removal("".into());
        ui.set_secret_busy(true);
        ui.set_secret_error("".into());
        let state = state.clone();
        let host = host.clone();
        let active = active.clone();
        let scope = scope.clone();
        let weak = weak.clone();
        let action = action.to_string();
        let recorder = recorder.clone();
        let playback_dir = playback_dir.clone();
        let result_weak = weak.clone();
        runtime.spawn(async move {
            let result = match action.as_str() {
                "voice"|"round" => async {
                    let manager=state.secret_chat(&account).ok_or("Secret chat unavailable")?;
                    let valid=|| {
                        let same_view=*scope.lock().unwrap_or_else(|e|e.into_inner())==view;
                        same_view && current_account(&active).as_deref()==Some(account.as_str()) && state.secret_chat(&account).is_some_and(|live|manager.same_session(&live))
                    };
                    let progress={let scope=scope.clone();let view=view.clone();let weak=weak.clone();move |n:usize|{
                        let scope=scope.clone();let view=view.clone();let weak=weak.clone();
                        let _=slint::invoke_from_event_loop(move||{
                            if *scope.lock().unwrap_or_else(|e|e.into_inner())==view {
                                if let Some(ui)=weak.upgrade(){ui.set_secret_progress(n as i32);}
                            }
                        });
                    }};
                    let round=action=="round";
                    let recording = recorder.lock().map(|slot| slot.is_some()).unwrap_or(false);
                    if !recording {
                        if let Err(error)=std::fs::create_dir_all(&playback_dir){
                            return Err(format!("Could not create the recording folder: {error}"));
                        }
                        let recording=if round {
                            start_round_recording(&playback_dir)
                        } else {
                            start_recording(&playback_dir)
                        }?;
                        if let Ok(mut slot)=recorder.lock(){*slot=Some(recording);}
                        let _=slint::invoke_from_event_loop(move||{
                            if let Some(ui)=weak.upgrade(){
                                ui.set_secret_recording(true);
                                ui.set_secret_round(round);
                                ui.set_secret_record_time_text("0:00".into());
                            }
                        });
                        return Ok(view.id);
                    }
                    let Some(mut rec)=recorder.lock().ok().and_then(|mut slot|slot.take()) else {
                        return Err("The microphone stopped unexpectedly.".into());
                    };
                    rec.stop.store(true,std::sync::atomic::Ordering::Relaxed);
                    let round=rec.round;
                    let duration_secs=rec.started.elapsed().as_secs();
                    let join_handle=rec.handle.take();
                    let recorded_path=rec.path.clone();
                    let _=slint::invoke_from_event_loop(move||{
                        if let Some(ui)=weak.upgrade(){
                            ui.set_secret_recording(false);
                            ui.set_secret_round(false);
                        }
                    });
                    let recorded=tokio::task::spawn_blocking(move||{
                        join_handle.and_then(|handle|handle.join().ok().and_then(|result|result.ok()))
                    }).await.ok().flatten().unwrap_or(recorded_path);
                    if !valid(){return Ok(view.id);}
                    if duration_secs<1{return Err("Hold the microphone for at least one second.".into());}
                    if round {
                        // A round recording is already a 240x240 MP4; send it directly.
                        let size=tokio::fs::metadata(&recorded).await.map_err(|_|"Cannot read the recorded video")?.len() as usize;
                        let sent=manager.send_file(view.id,&recorded,size,valid,progress).await;
                        let _=tokio::fs::remove_file(&recorded).await;
                        sent?;
                        return Ok(view.id);
                    }
                    let ogg_path=recorded.with_extension("ogg");
                    let transcode={
                        let input=recorded.clone();
                        let output=ogg_path.clone();
                        tokio::task::spawn_blocking(move||transcode_to_ogg(&input,&output)).await
                    };
                    let _=tokio::fs::remove_file(&recorded).await;
                    match transcode {
                        Ok(Ok(()))=>{
                            let size=tokio::fs::metadata(&ogg_path).await.map_err(|_|"Cannot read the recorded voice")?.len() as usize;
                            let sent=manager.send_file(view.id,&ogg_path,size,valid,progress).await;
                            let _=tokio::fs::remove_file(&ogg_path).await;
                            sent?;
                        }
                        _=>return Err("Could not encode the voice message.".into()),
                    }
                    Ok(view.id)
                }.await,
                "attach"|"save-file"=>async {
                    let manager=state.secret_chat(&account).ok_or("Secret chat unavailable")?;
                    let valid=|| {
                        let same_view=*scope.lock().unwrap_or_else(|e|e.into_inner())==view;
                        same_view && current_account(&active).as_deref()==Some(account.as_str()) && state.secret_chat(&account).is_some_and(|live|manager.same_session(&live))
                    };
                    let progress={let scope=scope.clone();let view=view.clone();let weak=weak.clone();move |n:usize|{
                        let scope=scope.clone();let view=view.clone();let weak=weak.clone();
                        let _=slint::invoke_from_event_loop(move||{
                            if *scope.lock().unwrap_or_else(|e|e.into_inner())==view {
                                if let Some(ui)=weak.upgrade(){ui.set_secret_progress(n as i32);}
                            }
                        });
                    }};
                    if action=="attach" {
                        let Some(file)=rfd::AsyncFileDialog::new().pick_file().await else{return Ok(view.id)};
                        if !valid(){return Ok(view.id);}
                        let meta=tokio::fs::metadata(file.path()).await.map_err(|_|"Cannot read file information")?;
                        if !meta.is_file() || !(1..=secret_chats::MAX_SIZE).contains(&(meta.len() as usize)){return Err("Select a file from 1 byte to 2 GiB".to_string());}
                        let confirm=rfd::AsyncMessageDialog::new().set_title(&question).set_description(format!("{}\n{} · {} bytes",question,file.file_name(),meta.len())).set_buttons(rfd::MessageButtons::OkCancel).show().await;
                        if confirm!=rfd::MessageDialogResult::Ok || !valid(){return Ok(view.id);}
                        progress(0);manager.send_file(view.id,file.path(),meta.len() as usize,valid,progress).await?;
                    }else{
                        let Some(file)=rfd::AsyncFileDialog::new().set_file_name(&text).save_file().await else{return Ok(view.id)};
                        progress(0);manager.save_file(view.id,target,file.path(),valid,progress).await?;
                    }
                    Ok(view.id)
                }.await,
                "play"=>async {
                    let manager=state.secret_chat(&account).ok_or("Secret chat unavailable")?;
                    let valid=|| {
                        let same_view=*scope.lock().unwrap_or_else(|e|e.into_inner())==view;
                        same_view && current_account(&active).as_deref()==Some(account.as_str()) && state.secret_chat(&account).is_some_and(|live|manager.same_session(&live))
                    };
                    let progress={let scope=scope.clone();let view=view.clone();let weak=weak.clone();move |n:usize|{
                        let scope=scope.clone();let view=view.clone();let weak=weak.clone();
                        let _=slint::invoke_from_event_loop(move||{
                            if *scope.lock().unwrap_or_else(|e|e.into_inner())==view {
                                if let Some(ui)=weak.upgrade(){ui.set_secret_progress(n as i32);}
                            }
                        });
                    }};
                    progress(0);
                    let path=manager.read_to_playback(view.id,target,&playback_dir,progress).await?;
                    if !valid(){let _=std::fs::remove_file(&path);return Ok(view.id);}
                    let probed={
                        let input=path.clone();
                        tokio::task::spawn_blocking(move || crate::playback::probe_media(&input))
                            .await
                            .map_err(|e| e.to_string())??
                    };
                    if probed.width==0 {
                        crate::playback::remove_quiet(&path);
                        return Err("This file has no video track.".into());
                    }
                    let (playback,engine)=playback_handles(&active).ok_or("Playback is unavailable.")?;
                    crate::playback::stop_playback(&playback,&engine);
                    let (width,height)=crate::app::fit_dims(probed.width,probed.height,false);
                    let fps=probed.fps.clamp(1.0,60.0);
                    let mut wav_path=None;
                    if probed.has_audio {
                        let wav=path.with_extension("wav");
                        let input=path.clone();
                        let output=wav.clone();
                        if matches!(tokio::task::spawn_blocking(move || crate::playback::transcode_to_wav(&input,&output)).await, Ok(Ok(()))){
                            wav_path=Some(wav);
                        }
                    }
                    let (child,rx)=crate::app::spawn_video_decoder(&path,0.0,width,height,fps)?;
                    if let Some(wav)=&wav_path {
                        let mut engine_ref=engine.lock().unwrap_or_else(|e|e.into_inner());
                        if let Err(error)=engine_ref.play_at(wav,0.0,1.0,false){
                            eprintln!("[playback] video soundtrack unavailable: {error}");
                        }
                    }
                    *playback.lock().unwrap_or_else(|e|e.into_inner())=PlaybackState::Video(Box::new(crate::playback::VideoSession{
                        source_path:path,
                        wav_path,
                        child:Some(child),
                        rx:Some(rx),
                        width,
                        height,
                        fps,
                        duration:probed.duration.max(0.0),
                        frames_shown:0,
                        playing:true,
                        muted:false,
                        ended:false,
                    }));
                    let duration=probed.duration.max(0.0);
                    let _=slint::invoke_from_event_loop(move||{
                        let Some(ui)=weak.upgrade() else {return};
                        ui.set_viewer_is_video(true);
                        ui.set_viewer_playing(true);
                        ui.set_viewer_title("Round video".into());
                        ui.set_viewer_duration(duration as f32);
                        ui.set_viewer_position(0.0);
                        ui.set_viewer_time_text(format!("0:00 / {}",fmt_time(duration)).into());
                        ui.set_viewer_muted(false);
                        ui.set_viewer_note("".into());
                        ui.set_viewer_open(true);
                    });
                    Ok(view.id)
                }.await,
                "delete"|"clear"=>match state.secret_chat(&account){
                    Some(manager)=>if action=="delete" {
                        manager.delete_message(view.id,target).await
                    } else {
                        manager.clear_history(view.id).await
                    }.map(|()|view.id),
                    None=>Err("Secret chat unavailable".into()),
                },
                "timer"=>match state.secret_chat(&account){
                    Some(manager)=>manager.set_timer(view.id,TIMER_SECONDS[id as usize]).await.map(|()|view.id),
                    None=>Err("Secret chat unavailable".into()),
                },
                "screenshot"=>match state.secret_chat(&account){
                    Some(manager)=>manager.notify_screenshot(view.id).await.map(|()|view.id),
                    None=>Err("Secret chat unavailable".into()),
                },
                "request" => state
                    .request_secret_chat(&account, view.id, &host)
                    .await
                    .map(|(chat, _)| chat.chat_id),
                "accept" => state
                    .accept_secret_chat(&account, view.id)
                    .await
                    .map(|chat| chat.chat_id),
                "send" => state
                    .send_secret_message(&account, view.id, &text)
                    .await
                    .map(|_| view.id),
                "discard" => state
                    .discard_secret_chat(&account, view.id)
                    .await
                    .map(|()| view.id),
                _=>Err("Unknown secret chat action".into()),
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = result_weak.upgrade() else { return };
                let current = scope.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if view != current
                    || !ui.get_secret_open()
                    || current_account(&active).as_deref() != Some(account.as_str())
                    || ui.get_app_locked()
                {
                    return;
                }
                ui.set_secret_busy(false);
                ui.set_secret_progress(-1);
                if action == "send" && view.clear_draft(&current, result.is_ok()) {
                    ui.set_secret_draft("".into());
                }
                match result {
                    Ok(_) if action == "discard" => {
                        if let Some(manager) = state.secret_chat(&account) {
                            manager.forget_chat_previews(view.id);
                        }
                        reset(&ui);
                    }
                    Ok(chat_id) => {
                        if action == "delete" {
                            if let Some(manager) = state.secret_chat(&account) {
                                manager.forget_preview(chat_id, target);
                            }
                        }
                        if action == "clear" {
                            if let Some(manager) = state.secret_chat(&account) {
                                manager.forget_chat_previews(chat_id);
                            }
                        }
                        view.id = chat_id;
                        *scope.lock().unwrap_or_else(|e| e.into_inner()) = view;
                        if action == "request" {
                            ui.set_secret_page("waiting".into());
                        }
                    }
                    Err(error) => ui.set_secret_error(error.into()),
                }
                ui.invoke_secret_refresh();
            });
        });
    });
    {
        let shot_scope = shot_scope.clone();
        let shot_state = shot_state.clone();
        let shot_runtime = shot_runtime.clone();
        ui.on_secret_record_tick(move || {
            let Some(ui) = tick_ui.upgrade() else {
                return;
            };
            let elapsed = tick_rec
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().map(|rec| rec.started.elapsed().as_secs_f64()))
                .unwrap_or(0.0);
            ui.set_secret_record_time_text(fmt_time(elapsed).into());
            // Detect PrintScreen while the secret panel is open and tell the peer.
            if !ui.get_secret_open()
                || ui.get_app_locked()
                || ui.get_streamer_mode()
                || !screenshot_pressed()
            {
                return;
            }
            let account = current_account(&tick_active).unwrap_or_default();
            let view = shot_scope.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if account.is_empty()
                || view.account != account
                || !matches!(ui.get_secret_page().as_str(), "ready" | "read-only")
            {
                return;
            }
            let Some(manager) = shot_state.secret_chat(&account) else {
                return;
            };
            shot_runtime.spawn(async move {
                let _ = manager.notify_screenshot(view.id).await;
            });
        });
    }
}
