slint::include_modules!();

use std::path::PathBuf;
use std::sync::Arc;

use slint::ComponentHandle;
use rustgram::local_data;
use rustgram::telegram::{ApiError, LoginRequest, LoginResponse, SecretString, TelegramState};

fn app_dirs() -> (PathBuf, PathBuf) {
    let config_base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let data_base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    (
        config_base.join("com.rustgram.desktop"),
        data_base.join("com.rustgram.desktop"),
    )
}

fn login_request(action: &str, value: String) -> Option<LoginRequest> {
    match action {
        "phone" => Some(LoginRequest::Phone {
            phone: SecretString::new(value),
        }),
        "code" => Some(LoginRequest::Code {
            code: SecretString::new(value),
        }),
        "password" => Some(LoginRequest::Password {
            password: SecretString::new(value),
        }),
        _ => None,
    }
}

fn apply_login_result(ui: &AppWindow, result: Result<LoginResponse, ApiError>) {
    ui.set_busy(false);
    match result {
        Ok(response) => {
            ui.set_status(response.status.as_str().into());
            ui.set_error("".into());
        }
        Err(error) => {
            ui.set_error(error.message.into());
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let (config_dir, data_dir) = app_dirs();
    let database = match runtime.block_on(local_data::legacy::open(&config_dir, &data_dir)) {
        Ok(database) => database,
        Err(error) => {
            local_data::show_startup_error(&error.to_string());
            return Ok(());
        }
    };
    let pool = database.pool.clone();
    let state = Arc::new(TelegramState::new(Ok(data_dir), pool));
    let (sender, _) = tokio::sync::broadcast::channel(256);
    let host = native_host::AppHandle::new(sender);

    let ui = AppWindow::new()?;

    let ui_weak = ui.as_weak();
    let submit_state = state.clone();
    let submit_host = host.clone();
    let submit_runtime = runtime.handle().clone();
    ui.on_submit(move |action, value| {
        let Some(request) = login_request(action.as_str(), value.to_string()) else {
            return;
        };
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
        }
        let state = submit_state.clone();
        let host = submit_host.clone();
        submit_runtime.spawn(async move {
            let result = state.login(request, &host).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    apply_login_result(&ui, result);
                }
            });
        });
    });

    let ui_weak = ui.as_weak();
    let status_state = state.clone();
    let status_host = host.clone();
    let status_runtime = runtime.handle().clone();
    ui.on_check_session(move || {
        let ui = ui_weak.clone();
        if let Some(ui) = ui.upgrade() {
            ui.set_busy(true);
            ui.set_error("".into());
        }
        let state = status_state.clone();
        let host = status_host.clone();
        status_runtime.spawn(async move {
            let result = state.login(LoginRequest::Status, &host).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    apply_login_result(&ui, result);
                }
            });
        });
    });

    let _database = database;
    let _runtime = runtime;
    ui.run()
}
