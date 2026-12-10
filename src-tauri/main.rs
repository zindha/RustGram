slint::include_modules!();

mod local_data;
mod telegram;

use std::path::PathBuf;
use std::sync::Arc;

use local_data::migrations::{Migration, MigrationKind};
use slint::ComponentHandle;
use telegram::{ApiError, LoginRequest, LoginResponse, SecretString, TelegramState};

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

fn migrations() -> Vec<Migration> {
    let mut migrations = vec![
        Migration {
            version: 1,
            description: "create_privacy_settings",
            sql: "CREATE TABLE IF NOT EXISTS privacy_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );",
            kind: MigrationKind::Up,
        },
        Migration {
            version: 2,
            description: "create_custom_categories",
            sql: "CREATE TABLE IF NOT EXISTS custom_categories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                position INTEGER NOT NULL DEFAULT 0
            );",
            kind: MigrationKind::Up,
        },
        Migration {
            version: 3,
            description: "create_chat_custom_category",
            sql: "CREATE TABLE IF NOT EXISTS chat_custom_category (
                chat_id INTEGER NOT NULL,
                category_id INTEGER NOT NULL REFERENCES custom_categories(id) ON DELETE CASCADE,
                PRIMARY KEY(chat_id, category_id)
            );",
            kind: MigrationKind::Up,
        },
        Migration {
            version: 4,
            description: "create_accounts",
            sql: "CREATE TABLE IF NOT EXISTS accounts (
                id TEXT PRIMARY KEY,
                phone TEXT NOT NULL,
                display_name TEXT,
                created_at INTEGER NOT NULL
            );",
            kind: MigrationKind::Up,
        },
    ];
    migrations.extend(telegram::cache::migrations());
    migrations.extend(telegram::outbox::store::migrations());
    migrations.push(Migration {
        version: 7,
        description: "protected_telegram_session",
        sql: local_data::session_storage::SCHEMA,
        kind: MigrationKind::Up,
    });
    migrations.push(Migration {
        version: 8,
        description: "local_data_retention",
        sql: local_data::retention::SCHEMA,
        kind: MigrationKind::Up,
    });
    migrations.push(Migration {
        version: 9,
        description: "multi_account_sessions",
        sql: local_data::session_storage::MIGRATION_SQL,
        kind: MigrationKind::Up,
    });
    migrations.push(telegram::organization::migration());
    migrations.extend(telegram::messaging::migrations());
    migrations.extend(telegram::downloads::migrations());
    migrations.extend(telegram::media_store::migrations());
    migrations.extend(telegram::outbox::store::media_migrations());
    migrations.extend(telegram::media_library::migrations());
    migrations.sort_by_key(|migration| migration.version);
    migrations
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
