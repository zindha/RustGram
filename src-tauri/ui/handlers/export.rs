//! Chat export (JSON of the open chat's cached history) and the platform
//! settings toggles: launch on startup, notification sound, deep-link
//! registration and close-to-tray.

use slint::ComponentHandle;

use rustgram::local_data;

use crate::app::{current_token, NOTIFICATION_SOUND};
use crate::handlers::UiContext;
use crate::tray::{tray_start, tray_stop, CLOSE_TO_TRAY};
use crate::AppWindow;

pub(crate) fn register(
    ui: &AppWindow,
    ctx: &UiContext,
    platform_state: std::sync::Arc<local_data::platform::PlatformState>,
) {
    {
        let ex_state = ctx.state.clone();
        let ex_active = ctx.active.clone();
        let ex_ui = ui.as_weak();
        let ex_handle = ctx.runtime.clone();
        ui.on_export_chat(move || {
            let Some(token) = current_token(&ex_active) else {
                return;
            };
            let Some(ui) = ex_ui.upgrade() else {
                return;
            };
            if ui.get_busy() {
                ui.set_notice("Wait for the current operation to finish.".into());
                return;
            }
            let state2 = ex_state.clone();
            let ui2 = ex_ui.clone();
            ui.set_busy(true);
            ex_handle.spawn(async move {
                let exported = state2
                    .export_chat_history(&token.account, &token.chat)
                    .await;
                let saved = match exported {
                    Ok((json, title, count)) => {
                        let written = tokio::task::spawn_blocking(move || {
                            let path = rfd::FileDialog::new()
                                .set_title("Export chat history")
                                .set_file_name("rustgram-export.json")
                                .save_file()
                                .ok_or_else(|| "Export cancelled.".to_owned())?;
                            std::fs::write(&path, json.as_bytes())
                                .map_err(|_| "Could not write the export file.".to_owned())?;
                            Ok::<std::path::PathBuf, String>(path)
                        })
                        .await;
                        match written {
                            Ok(Ok(path)) => Ok(format!(
                                "Exported {} messages from {} to {}.",
                                count,
                                title,
                                path.display()
                            )),
                            Ok(Err(error)) => Err(error),
                            Err(_) => Err("The export worker stopped.".to_owned()),
                        }
                    }
                    Err(error) => Err(error),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    ui.set_busy(false);
                    match saved {
                        Ok(text) => ui.set_notice(text.into()),
                        Err(error) if error == "Export cancelled." => {
                            ui.set_notice("Export cancelled.".into())
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let ps_state = platform_state.clone();
        let ps_ui = ui.as_weak();
        let ps_handle = ctx.runtime.clone();
        ui.on_toggle_platform_startup(move || {
            let Some(ui) = ps_ui.upgrade() else {
                return;
            };
            let enabled = !ui.get_platform_launch();
            let platform2 = ps_state.clone();
            let ui2 = ps_ui.clone();
            ps_handle.spawn(async move {
                let registry = tokio::task::spawn_blocking(move || {
                    local_data::platform::set_launch_on_startup(enabled)
                })
                .await;
                let result = match registry {
                    Ok(Ok(())) => {
                        let mut settings = platform2.get().await.unwrap_or_default();
                        settings.launch_on_startup = enabled;
                        platform2.set(settings).await.map(|_| ())
                    }
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err("The settings worker stopped.".to_owned()),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui2.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_platform_launch(enabled);
                            ui.set_notice(
                                if enabled {
                                    "RustGram will launch on Windows startup."
                                } else {
                                    "Launch on startup is off."
                                }
                                .into(),
                            );
                        }
                        Err(error) => ui.set_error(error.into()),
                    }
                });
            });
        });
    }
    {
        let snd_state = platform_state.clone();
        let snd_ui = ui.as_weak();
        let snd_handle = ctx.runtime.clone();
        ui.on_toggle_platform_sound(move || {
            let Some(ui) = snd_ui.upgrade() else {
                return;
            };
            let enabled = !ui.get_platform_sound();
            ui.set_platform_sound(enabled);
            NOTIFICATION_SOUND.store(enabled, std::sync::atomic::Ordering::SeqCst);
            let platform2 = snd_state.clone();
            snd_handle.spawn(async move {
                let mut settings = platform2.get().await.unwrap_or_default();
                settings.notification_sound = enabled;
                let _ = platform2.set(settings).await;
            });
        });
    }
    {
        let link_ui = ui.as_weak();
        ui.on_register_deep_links(move || {
            let Some(ui) = link_ui.upgrade() else {
                return;
            };
            match local_data::platform::register_url_protocols() {
                Ok(()) => {
                    ui.set_platform_links_text(
                        "tg:// and telegram:// links open in RustGram.".into(),
                    );
                    ui.set_notice("tg:// links are registered.".into());
                }
                Err(error) => ui.set_error(error.into()),
            }
        });
    }
    {
        let ct_state = platform_state;
        let ct_ui = ui.as_weak();
        let ct_handle = ctx.runtime.clone();
        ui.on_toggle_close_tray(move || {
            let Some(ui) = ct_ui.upgrade() else {
                return;
            };
            let enabled = !ui.get_platform_close_tray();
            if enabled {
                if let Err(error) = tray_start(ct_ui.clone()) {
                    ui.set_error(error.into());
                    return;
                }
            } else {
                tray_stop();
                let _ = ui.window().show();
                local_data::platform::focus_own_window();
            }
            ui.set_platform_close_tray(enabled);
            CLOSE_TO_TRAY.store(enabled, std::sync::atomic::Ordering::SeqCst);
            let platform2 = ct_state.clone();
            ct_handle.spawn(async move {
                let mut settings = platform2.get().await.unwrap_or_default();
                settings.close_to_tray = enabled;
                let _ = platform2.set(settings).await;
            });
        });
    }
}
