pub mod actions;
pub mod cache;
pub mod calls;
pub mod contacts;
pub mod conversations;
pub mod downloads;
pub mod folders;
pub mod media_library;
pub mod media_store;
pub mod messaging;
pub mod organization;
pub mod outbox;
pub mod polls;
pub mod privacy;
pub mod search;
pub mod secret_chats;
pub mod secret_crypto;
mod secret_wire;
pub mod security;
pub mod social;
pub mod stories;
pub mod updates;
pub mod uploads;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OnceCell, RwLock};
use vaegram::storage::Storage;
use vaegram::{types::Chat, types::User, Client, Error};

use crate::local_data::session_storage::SqliteSessionStorage;

// Deliberately neither Debug nor Serialize: credentials and challenges stay in Rust.
#[derive(Deserialize)]
#[serde(transparent)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }
}

struct ApiCredentials {
    api_id: i32,
    api_hash: SecretString,
}

impl ApiCredentials {
    fn from_env() -> Result<Self, ApiError> {
        let invalid = || {
            ApiError::new(
            "configuration_error",
            "Set valid TELEGRAM_API_ID and TELEGRAM_API_HASH environment variables before launching RustGram.",
        )
        };
        let id = std::env::var("TELEGRAM_API_ID").map_err(|_| invalid())?;
        let hash = std::env::var("TELEGRAM_API_HASH").map_err(|_| invalid())?;
        let api_id = id.parse::<i32>().map_err(|_| invalid())?;
        if api_id <= 0
            || !id.bytes().all(|byte| byte.is_ascii_digit())
            || hash.len() != 32
            || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        Ok(Self {
            api_id,
            api_hash: SecretString(hash),
        })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub code: &'static str,
    pub message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}

impl ApiError {
    fn new(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            retry_after_seconds: None,
        }
    }

    pub fn storage() -> Self {
        Self::new("storage_error", "RustGram cannot access its local session directory. Check your user folder permissions.")
    }

    fn unauthorized() -> Self {
        Self::new(
            "unauthorized",
            "Your Telegram session is not signed in or is no longer valid. Sign in again.",
        )
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum LoginRequest {
    Status,
    Phone { phone: SecretString },
    Code { code: SecretString },
    Password { password: SecretString },
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginStatus {
    Phone,
    Code,
    Password,
    Authenticated,
}

impl LoginStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Phone => "Phone number required",
            Self::Code => "Verification code required",
            Self::Password => "Two-step password required",
            Self::Authenticated => "Signed in",
        }
    }
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub status: LoginStatus,
}

enum PendingLogin {
    Phone,
    Code {
        phone: SecretString,
        hash: SecretString,
    },
    Password,
}

impl PendingLogin {
    fn status(&self) -> LoginStatus {
        match self {
            Self::Phone => LoginStatus::Phone,
            Self::Code { .. } => LoginStatus::Code,
            Self::Password => LoginStatus::Password,
        }
    }

    fn fail(&mut self, error: &Error) -> ApiError {
        let error = map_error(error);
        if matches!(
            error.code,
            "code_expired" | "unauthorized" | "signup_required"
        ) {
            *self = Self::Phone;
        }
        error
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub id: String,
    pub display_name: Option<String>,
    pub active: bool,
}

struct AccountRuntime {
    session: Arc<SqliteSessionStorage>,
    client: OnceCell<Client>,
    updates: updates::SyncService,
    outbox_runtime: outbox::OutboxRuntime,
    last_connection: StdMutex<cache::ConnectionState>,
}

impl AccountRuntime {
    fn new(session: Arc<SqliteSessionStorage>) -> Self {
        Self {
            session,
            client: OnceCell::new(),
            updates: updates::SyncService::default(),
            outbox_runtime: outbox::OutboxRuntime::default(),
            last_connection: StdMutex::new(cache::ConnectionState::Connecting),
        }
    }

    fn stop(&self) {
        self.updates.stop();
        self.outbox_runtime.stop();
    }

    fn connection(&self) -> cache::ConnectionState {
        *self
            .last_connection
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn set_connection(&self, state: cache::ConnectionState) {
        *self
            .last_connection
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = state;
    }
}

struct LoginFlow {
    session: Arc<SqliteSessionStorage>,
    client: Client,
    pending: PendingLogin,
}

pub struct TelegramState {
    data_dir: Result<PathBuf, ApiError>,
    local_pool: sqlx::SqlitePool,
    local_data_gate: Mutex<()>,
    cache: cache::ConversationCache,
    outbox: outbox::OutboxStore,
    downloads: Arc<downloads::DownloadManager>,
    calls: calls::CallManager,
    secret_chats: StdMutex<HashMap<String, secret_chats::SecretChatManager>>,
    accounts: StdRwLock<HashMap<String, Arc<AccountRuntime>>>,
    active_account: RwLock<Option<String>>,
    login: Mutex<Option<LoginFlow>>,
    qr_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    media_stages: StdMutex<HashMap<String, media_store::MediaStage>>,
}

fn pending_namespace() -> Result<String, ApiError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ApiError::storage())?;
    use std::fmt::Write as _;
    let mut key = String::with_capacity(8 + 32);
    key.push_str("pending:");
    for byte in bytes {
        write!(&mut key, "{byte:02x}").expect("string formatting");
    }
    Ok(key)
}

impl TelegramState {
    pub fn new(data_dir: Result<PathBuf, ApiError>, pool: sqlx::SqlitePool) -> Self {
        Self {
            data_dir,
            local_pool: pool.clone(),
            local_data_gate: Mutex::new(()),
            cache: cache::ConversationCache::new(pool.clone()),
            outbox: outbox::OutboxStore::new(pool.clone()),
            downloads: Arc::new(downloads::DownloadManager::new(pool)),
            calls: calls::CallManager::default(),
            secret_chats: StdMutex::new(HashMap::new()),
            accounts: StdRwLock::new(HashMap::new()),
            active_account: RwLock::new(None),
            login: Mutex::new(None),
            qr_task: Mutex::new(None),
            media_stages: StdMutex::new(HashMap::new()),
        }
    }

    pub async fn get_local_data_settings(
        &self,
        account: &str,
    ) -> Result<crate::local_data::retention::LocalDataSettings, String> {
        let _gate = self.local_data_gate.lock().await;
        self.require_cached_account(account).await?;
        crate::local_data::retention::get(&self.local_pool, account).await
    }

    pub async fn set_local_data_retention(
        &self,
        account: &str,
        policy: crate::local_data::retention::RetentionPolicy,
        app: &native_host::AppHandle,
    ) -> Result<crate::local_data::retention::LocalDataSettings, String> {
        let _gate = self.local_data_gate.lock().await;
        self.require_cached_account(account).await?;
        let settings = crate::local_data::retention::set(
            &self.local_pool,
            account,
            policy,
            crate::local_data::now(),
        )
        .await?;
        if !matches!(
            policy,
            crate::local_data::retention::RetentionPolicy::KeepAll
        ) {
            let event =
                crate::local_data::retention::invalidation(&self.local_pool, account).await?;
            conversations::emit_events(app, vec![event]);
        }
        drop(_gate);
        self.media_prune(account).await?;
        Ok(settings)
    }

    pub async fn clear_cached_history(
        &self,
        account: &str,
        app: &native_host::AppHandle,
    ) -> Result<crate::local_data::retention::LocalDataClearResult, String> {
        let _gate = self.local_data_gate.lock().await;
        self.require_cached_account(account).await?;
        let result = crate::local_data::retention::clear(
            &self.local_pool,
            account,
            crate::local_data::now(),
        )
        .await?;
        let event = crate::local_data::retention::invalidation(&self.local_pool, account).await?;
        conversations::emit_events(app, vec![event]);
        drop(_gate);
        self.media_clear_cache(account).await?;
        Ok(result)
    }

    pub async fn export_chat_history(
        &self,
        account: &str,
        chat: &str,
    ) -> Result<(String, String, usize), String> {
        self.require_cached_account(account).await?;
        validate_chat_id(chat).map_err(|error| error.message.to_owned())?;
        let title = self
            .cache
            .chat(account, chat)
            .await?
            .map(|row| row.title)
            .unwrap_or_else(|| chat.to_owned());
        let mut messages = Vec::new();
        let mut before: Option<i32> = None;
        loop {
            let page = self.cache.page(account, chat, before).await?;
            if page.messages.is_empty() {
                break;
            }
            let oldest = page.messages.iter().map(|message| message.id).min();
            let count = page.messages.len();
            messages.extend(page.messages);
            if count < cache::PAGE_SIZE {
                break;
            }
            before = oldest;
            if before.is_none() {
                break;
            }
        }
        messages.sort_by_key(|message| message.id);
        let count = messages.len();
        let json = serde_json::json!({
            "chat": title,
            "chatId": chat,
            "account": account,
            "exportedMessages": count,
            "messages": messages,
        })
        .to_string();
        Ok((json, title, count))
    }

    async fn build_client(&self, session: Arc<SqliteSessionStorage>) -> Result<Client, ApiError> {
        let data_dir = self.data_dir.as_ref().map_err(Clone::clone)?;
        let credentials = ApiCredentials::from_env()?;
        tokio::fs::create_dir_all(data_dir)
            .await
            .map_err(|_| ApiError::storage())?;
        let mut builder = Client::builder("rustgram", credentials.api_id, credentials.api_hash.0)
            .workdir(data_dir)
            .storage_engine(session)
            .ordered(true)
            // Hand flood waits back to the UI rather than silently sleeping/retrying.
            .max_flood_sleeps(0);
        if let Some(proxy) = privacy::configured_proxy(&self.local_pool)
            .await
            .map_err(|_| ApiError::new(
                "proxy_error",
                "The saved proxy configuration is invalid. Disable or correct it in Privacy settings.",
            ))?
        {
            builder = builder.proxy(proxy);
        }
        builder.connect().await.map_err(|error| map_error(&error))
    }

    async fn new_login_flow(&self) -> Result<LoginFlow, ApiError> {
        let namespace = pending_namespace()?;
        let session = Arc::new(SqliteSessionStorage::new_for(
            self.local_pool.clone(),
            &namespace,
        ));
        let client = self.build_client(session.clone()).await?;
        Ok(LoginFlow {
            session,
            client,
            pending: PendingLogin::Phone,
        })
    }

    async fn runtime(&self, account: &str) -> Result<Arc<AccountRuntime>, ApiError> {
        if let Some(runtime) = self
            .accounts
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
            .cloned()
        {
            return Ok(runtime);
        }
        let session = Arc::new(SqliteSessionStorage::new_for(
            self.local_pool.clone(),
            account,
        ));
        let saved = session
            .load_session()
            .await
            .map_err(|_| ApiError::storage())?;
        if !saved.is_some_and(|session| session.user_id.to_string() == account) {
            return Err(ApiError::new(
                "account_mismatch",
                "That Telegram account is not signed in on this device.",
            ));
        }
        let runtime = Arc::new(AccountRuntime::new(session));
        let mut accounts = self
            .accounts
            .write()
            .unwrap_or_else(|error| error.into_inner());
        Ok(accounts
            .entry(account.to_owned())
            .or_insert(runtime)
            .clone())
    }

    async fn client_for(&self, account: &str) -> Result<Client, ApiError> {
        let runtime = self.runtime(account).await?;
        let session = runtime.session.clone();
        runtime
            .client
            .get_or_try_init(|| async { self.build_client(session).await })
            .await?;
        runtime.client.get().cloned().ok_or_else(ApiError::storage)
    }

    async fn authorized_client(&self, account: &str) -> Result<Client, ApiError> {
        let client = self.client_for(account).await?;
        match client.is_authorized().await {
            Ok(true) => Ok(client),
            Ok(false) => {
                self.stop_account(account);
                if let Err(error) = self.cache.mark_needs_login(account).await {
                    eprintln!("[telegram] invalidating cached account: {error}");
                }
                Err(ApiError::unauthorized())
            }
            Err(error) => Err(map_error(&error)),
        }
    }

    async fn activate_login(
        self: &Arc<Self>,
        flow: LoginFlow,
        user: &User,
        app: &native_host::AppHandle,
    ) -> Result<(), ApiError> {
        if user.id <= 0 {
            return Err(ApiError::new(
                "telegram_error",
                "Telegram returned an invalid account identity.",
            ));
        }
        let account = user.id.to_string();
        flow.session
            .rename_account(&account)
            .await
            .map_err(|_| ApiError::storage())?;
        self.register_identity(user).await?;
        self.set_active(&account).await?;
        let runtime = Arc::new(AccountRuntime::new(flow.session));
        let _ = runtime.client.set(flow.client);
        let replaced = {
            let mut accounts = self
                .accounts
                .write()
                .unwrap_or_else(|error| error.into_inner());
            accounts.insert(account.clone(), runtime.clone())
        };
        if let Some(previous) = replaced {
            previous.stop();
            self.secret_chats
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&account);
        }
        if let Err(error) = self.start_runtime(&account, app).await {
            eprintln!("[telegram] account worker startup: {error}");
        }
        Ok(())
    }

    pub async fn begin_add_account(self: &Arc<Self>) -> Result<LoginResponse, ApiError> {
        self.abort_qr_task().await;
        let signed_in = self.signed_in_accounts().await?;
        if signed_in.len() >= 10 {
            return Err(ApiError::new(
                "account_limit",
                "Plus Messenger supports up to 10 signed-in accounts. Log out of one before adding another.",
            ));
        }
        let flow = self.new_login_flow().await?;
        let previous = self.login.lock().await.replace(flow);
        if let Some(previous) = previous {
            let _ = previous.session.delete().await;
        }
        Ok(LoginResponse {
            status: LoginStatus::Phone,
        })
    }

    pub async fn cancel_add_account(&self) {
        self.abort_qr_task().await;
        let previous = self.login.lock().await.take();
        if let Some(previous) = previous {
            let _ = previous.session.delete().await;
        }
    }

    pub(super) async fn abort_qr_task(&self) {
        if let Some(task) = self.qr_task.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
    }

    pub async fn login(
        self: &Arc<Self>,
        request: LoginRequest,
        app: &native_host::AppHandle,
    ) -> Result<LoginResponse, ApiError> {
        match &request {
            LoginRequest::Status => {}
            LoginRequest::Phone { phone } => validate_phone(&phone.0)?,
            LoginRequest::Code { code } => validate_code(&code.0)?,
            LoginRequest::Password { password } => validate_password(&password.0)?,
        }

        let mut guard = self.login.lock().await;
        if guard.is_none() {
            if matches!(request, LoginRequest::Status) {
                if let Some(account) = self.active_account_id().await? {
                    let client = self.client_for(&account).await?;
                    match client.is_authorized().await {
                        Ok(true) => {
                            let user = client.get_me().await.map_err(|error| map_error(&error))?;
                            self.register_identity(&user).await?;
                            self.set_active(&account).await?;
                            return Ok(LoginResponse {
                                status: LoginStatus::Authenticated,
                            });
                        }
                        Ok(false) => {
                            if let Err(error) = self.cache.mark_needs_login(&account).await {
                                eprintln!("[telegram] invalidating revoked account: {error}");
                            }
                            self.stop_account(&account);
                        }
                        Err(error) => return Err(map_error(&error)),
                    }
                }
            }
            *guard = Some(self.new_login_flow().await?);
        }

        let flow = guard.as_mut().expect("login flow was created");
        if flow
            .client
            .is_authorized()
            .await
            .map_err(|error| map_error(&error))?
        {
            let user = flow
                .client
                .get_me()
                .await
                .map_err(|error| flow.pending.fail(&error))?;
            let flow = guard.take().expect("login flow is present");
            self.activate_login(flow, &user, app).await?;
            return Ok(LoginResponse {
                status: LoginStatus::Authenticated,
            });
        }

        let activated = match request {
            LoginRequest::Status => None,
            LoginRequest::Phone { phone } => {
                flow.pending = PendingLogin::Phone;
                match flow.client.send_code(&phone.0).await {
                    Ok(sent) => {
                        flow.pending = PendingLogin::Code {
                            phone,
                            hash: SecretString(sent.phone_code_hash),
                        };
                        None
                    }
                    Err(error) => return Err(flow.pending.fail(&error)),
                }
            }
            LoginRequest::Code { code } => {
                let PendingLogin::Code { phone, hash } = &flow.pending else {
                    return Err(ApiError::new(
                        "auth_step_required",
                        "Request a login code before submitting it. Refresh the sign-in status.",
                    ));
                };
                match flow.client.sign_in(&phone.0, &hash.0, &code.0).await {
                    Ok(user) => Some(user),
                    Err(error) if error.is_session_password_needed() => {
                        flow.pending = PendingLogin::Password;
                        None
                    }
                    Err(error) => return Err(flow.pending.fail(&error)),
                }
            }
            LoginRequest::Password { password } => {
                if !matches!(flow.pending, PendingLogin::Password) {
                    return Err(ApiError::new(
                        "auth_step_required",
                        "Complete the login-code step before submitting a password. Refresh the sign-in status.",
                    ));
                }
                match flow.client.check_password(&password.0).await {
                    Ok(user) => Some(user),
                    Err(error) => return Err(flow.pending.fail(&error)),
                }
            }
        };
        if let Some(user) = activated {
            let flow = guard.take().expect("login flow is present");
            self.activate_login(flow, &user, app).await?;
            return Ok(LoginResponse {
                status: LoginStatus::Authenticated,
            });
        }
        Ok(LoginResponse {
            status: flow.pending.status(),
        })
    }

    pub(super) async fn has_session(&self, account: &str) -> Result<bool, ApiError> {
        let session = SqliteSessionStorage::new_for(self.local_pool.clone(), account)
            .load_session()
            .await
            .map_err(|_| ApiError::storage())?;
        Ok(session.is_some_and(|session| session.user_id.to_string() == account))
    }

    pub(super) async fn signed_in_accounts(&self) -> Result<Vec<String>, ApiError> {
        let mut accounts = Vec::new();
        for account in SqliteSessionStorage::list_signed_in(&self.local_pool)
            .await
            .map_err(|_| ApiError::storage())?
        {
            if self
                .cache
                .account(&account)
                .await
                .map_err(|_| ApiError::storage())?
                .is_some()
            {
                accounts.push(account);
            }
        }
        Ok(accounts)
    }

    pub(super) async fn set_active(&self, account: &str) -> Result<(), ApiError> {
        sqlx::query("INSERT INTO privacy_settings(key,value) VALUES('active_account',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
            .bind(account)
            .execute(&self.local_pool)
            .await
            .map_err(|_| ApiError::storage())?;
        *self.active_account.write().await = Some(account.to_owned());
        Ok(())
    }

    pub(super) async fn active_account_id(&self) -> Result<Option<String>, ApiError> {
        if let Some(account) = self.active_account.read().await.clone() {
            if self.has_session(&account).await?
                && self
                    .cache
                    .account(&account)
                    .await
                    .map_err(|_| ApiError::storage())?
                    .is_some()
            {
                return Ok(Some(account));
            }
        }
        let stored: Option<String> =
            sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key='active_account'")
                .fetch_optional(&self.local_pool)
                .await
                .map_err(|_| ApiError::storage())?;
        if let Some(account) = stored {
            if self.has_session(&account).await?
                && self
                    .cache
                    .account(&account)
                    .await
                    .map_err(|_| ApiError::storage())?
                    .is_some()
            {
                *self.active_account.write().await = Some(account.clone());
                return Ok(Some(account));
            }
        }
        let Some(account) = self.signed_in_accounts().await?.into_iter().next() else {
            return Ok(None);
        };
        self.set_active(&account).await?;
        Ok(Some(account))
    }

    pub async fn list_accounts(&self) -> Result<Vec<AccountInfo>, String> {
        let active = self
            .active_account_id()
            .await
            .map_err(|error| error.message.to_owned())?;
        let mut accounts = Vec::new();
        for id in self
            .signed_in_accounts()
            .await
            .map_err(|error| error.message.to_owned())?
        {
            let display_name = self
                .cache
                .account(&id)
                .await
                .map_err(|_| "Unable to read the saved account list.".to_owned())?
                .and_then(|account| account.display_name);
            accounts.push(AccountInfo {
                active: active.as_deref() == Some(id.as_str()),
                id,
                display_name,
            });
        }
        Ok(accounts)
    }

    pub async fn switch_account(&self, account: &str) -> Result<AccountInfo, String> {
        if !self
            .has_session(account)
            .await
            .map_err(|error| error.message.to_owned())?
        {
            return Err("That Telegram account is not signed in on this device.".into());
        }
        let cached = self
            .cache
            .account(account)
            .await
            .map_err(|_| "Unable to read the saved account.".to_owned())?
            .ok_or_else(|| "Sign in to that account again before switching to it.".to_owned())?;
        self.set_active(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        Ok(AccountInfo {
            id: account.to_owned(),
            display_name: cached.display_name,
            active: true,
        })
    }

    pub async fn logout(
        self: &Arc<Self>,
        account: &str,
        _app: &native_host::AppHandle,
    ) -> Result<(), ApiError> {
        let runtime = self.runtime(account).await?;
        let client = self.client_for(account).await?;
        let _ = self.end_call(account).await;
        runtime.stop();
        self.calls.remove(account);
        self.secret_chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(account);
        match tokio::time::timeout(std::time::Duration::from_secs(15), client.log_out()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(map_error(&error)),
            Err(_) => {
                return Err(ApiError::new(
                    "timeout",
                    "Telegram did not confirm the logout in time. The local session was kept.",
                ))
            }
        }
        {
            let mut accounts = self
                .accounts
                .write()
                .unwrap_or_else(|error| error.into_inner());
            accounts.remove(account);
        }
        if let Err(error) = self.cache.mark_needs_login(account).await {
            eprintln!("[telegram] invalidating logged-out account: {error}");
        }
        if self.active_account.read().await.as_deref() == Some(account) {
            *self.active_account.write().await = None;
            let _ = sqlx::query("DELETE FROM privacy_settings WHERE key='active_account'")
                .execute(&self.local_pool)
                .await;
            if let Some(next) = self.signed_in_accounts().await?.into_iter().next() {
                self.set_active(&next).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn start_runtime(
        self: &Arc<Self>,
        account: &str,
        app: &native_host::AppHandle,
    ) -> Result<(), String> {
        let runtime = self
            .runtime(account)
            .await
            .map_err(|error| error.message.to_owned())?;
        runtime
            .updates
            .start(self.clone(), account.to_owned(), app.clone())
            .await?;
        runtime
            .outbox_runtime
            .start(self.clone(), account.to_owned(), app.clone())
            .await
    }

    pub async fn start_all_accounts(
        self: &Arc<Self>,
        app: &native_host::AppHandle,
    ) -> Result<(), String> {
        for account in self
            .signed_in_accounts()
            .await
            .map_err(|error| error.message.to_owned())?
        {
            if let Err(error) = self.start_runtime(&account, app).await {
                eprintln!("[telegram] account worker startup: {error}");
            }
        }
        Ok(())
    }

    pub(super) fn stop_account(&self, account: &str) {
        self.calls.remove(account);
        self.secret_chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(account);
        if let Some(runtime) = self
            .accounts
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
            .cloned()
        {
            runtime.stop();
        }
    }

    pub(super) fn wake_account(&self, account: &str) {
        if let Some(runtime) = self
            .accounts
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
        {
            runtime.outbox_runtime.wake();
        }
    }

    pub(super) fn set_account_connection(&self, account: &str, state: cache::ConnectionState) {
        if let Some(runtime) = self
            .accounts
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
        {
            runtime.set_connection(state);
        }
    }

    pub(super) fn account_connection(&self, account: &str) -> cache::ConnectionState {
        self.accounts
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
            .map(|runtime| runtime.connection())
            .unwrap_or(cache::ConnectionState::Connecting)
    }

    async fn operation_error(&self, error: &Error) -> ApiError {
        map_error(error)
    }

    pub fn secret_chat(&self, account: &str) -> Option<secret_chats::SecretChatManager> {
        self.secret_chats
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(account)
            .cloned()
    }

    pub async fn request_secret_chat(
        &self,
        account: &str,
        user_id: i64,
        _app: &native_host::AppHandle,
    ) -> Result<(secret_chats::SecretChat, i32), String> {
        let manager = self
            .secret_chat(account)
            .ok_or_else(|| "Secret chat manager not initialized".to_owned())?;
        manager.request_chat(user_id).await
    }

    pub async fn accept_secret_chat(
        &self,
        account: &str,
        chat_id: i64,
    ) -> Result<secret_chats::SecretChat, String> {
        let manager = self
            .secret_chat(account)
            .ok_or_else(|| "Secret chat manager not initialized".to_owned())?;
        manager.accept_chat(chat_id).await
    }

    pub async fn send_secret_message(
        &self,
        account: &str,
        chat_id: i64,
        text: &str,
    ) -> Result<i64, String> {
        self.secret_chat(account)
            .ok_or("Secret chat manager not initialized")?
            .send_message(chat_id, text)
            .await
    }

    pub fn secret_messages(&self, account: &str, chat_id: i64) -> Vec<secret_chats::SecretMessage> {
        self.secret_chat(account)
            .map(|manager| manager.messages(chat_id))
            .unwrap_or_default()
    }

    pub fn list_secret_chats(&self, account: &str) -> Vec<secret_chats::SecretChat> {
        self.secret_chat(account)
            .map(|manager| manager.list_chats())
            .unwrap_or_default()
    }

    pub async fn discard_secret_chat(&self, account: &str, chat_id: i64) -> Result<(), String> {
        let manager = self
            .secret_chat(account)
            .ok_or_else(|| "Secret chat manager not initialized".to_owned())?;
        manager.discard_chat(chat_id).await
    }
}

fn chat_title(chat: &Chat) -> Option<String> {
    if let Some(title) = chat.title.as_deref().filter(|title| !title.is_empty()) {
        return Some(title.to_owned());
    }
    let first = chat.first_name.as_deref().filter(|name| !name.is_empty());
    let last = chat.last_name.as_deref().filter(|name| !name.is_empty());
    match (first, last) {
        (Some(first), Some(last)) => Some(format!("{first} {last}")),
        (Some(name), None) | (None, Some(name)) => Some(name.to_owned()),
        (None, None) => chat
            .username
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
    }
}

fn validate_phone(phone: &str) -> Result<(), ApiError> {
    let bytes = phone.as_bytes();
    if !(3..=16).contains(&bytes.len())
        || bytes[0] != b'+'
        || !(b'1'..=b'9').contains(&bytes[1])
        || !bytes[2..].iter().all(u8::is_ascii_digit)
    {
        return Err(ApiError::new("invalid_phone", "Enter your phone in international E.164 format: + followed by up to 15 digits, without spaces."));
    }
    Ok(())
}

fn validate_code(code: &str) -> Result<(), ApiError> {
    if !(4..=8).contains(&code.len()) || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::new(
            "invalid_code",
            "Enter the 4–8 digit Telegram login code, without spaces.",
        ));
    }
    Ok(())
}

fn validate_password(password: &str) -> Result<(), ApiError> {
    if password.is_empty() || password.len() > 1024 {
        return Err(ApiError::new(
            "invalid_password",
            "Enter a nonempty two-step verification password of at most 1024 UTF-8 bytes.",
        ));
    }
    Ok(())
}

fn validate_chat_id(chat_id: &str) -> Result<i64, ApiError> {
    let digits = chat_id.strip_prefix('-').unwrap_or(chat_id);
    let invalid = || {
        ApiError::new(
            "invalid_chat_id",
            "Choose a valid Telegram chat before sending a message.",
        )
    };
    if chat_id.len() > 20 || digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    let id = chat_id.parse::<i64>().map_err(|_| invalid())?;
    if id == 0 {
        return Err(invalid());
    }
    Ok(id)
}

fn validate_text(text: &str) -> Result<(), ApiError> {
    // UTF-16 matches Telegram's message-length accounting, including surrogate pairs.
    if text.encode_utf16().take(4097).count() > 4096 {
        return Err(ApiError::new(
            "message_too_long",
            "Messages can contain at most 4096 UTF-16 code units.",
        ));
    }
    if text.trim().is_empty() {
        return Err(ApiError::new(
            "empty_message",
            "Write a message before sending.",
        ));
    }
    Ok(())
}

fn map_error(error: &Error) -> ApiError {
    match error {
        Error::Timeout => {
            return ApiError::new(
                "timeout",
                "Telegram did not respond in time. Check your connection.",
            )
        }
        Error::Disconnected => {
            return ApiError::new(
                "connection_error",
                "The connection to Telegram was interrupted.",
            )
        }
        Error::Transport(404) => return ApiError::unauthorized(),
        Error::Io(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::NotConnected
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::NetworkDown
                    | std::io::ErrorKind::NetworkUnreachable
                    | std::io::ErrorKind::HostUnreachable
            ) =>
        {
            return ApiError::new(
                "connection_error",
                "Could not connect to Telegram. Check your network connection.",
            )
        }
        _ => {}
    }
    if let Some(wait) = error.flood_wait() {
        return ApiError {
            code: "flood_wait",
            message: "Telegram is limiting requests. Wait before trying again.",
            retry_after_seconds: Some(
                wait.as_secs()
                    .saturating_add(u64::from(wait.subsec_nanos() != 0)),
            ),
        };
    }
    if error.is("PHONE_CODE_EXPIRED")
        || error.is("PHONE_CODE_HASH_EMPTY")
        || error.is("PHONE_CODE_HASH_INVALID")
    {
        return ApiError::new(
            "code_expired",
            "This login code has expired. Enter your phone number to request a new code.",
        );
    }
    if error.is("PHONE_CODE_INVALID") || error.is("PHONE_CODE_EMPTY") {
        return ApiError::new(
            "invalid_code",
            "That login code was not accepted. Check it and try again.",
        );
    }
    if error.is("PASSWORD_HASH_INVALID") {
        return ApiError::new(
            "invalid_password",
            "That two-step verification password was not accepted. Try again.",
        );
    }
    if error.is("PHONE_NUMBER_INVALID") {
        return ApiError::new(
            "invalid_phone",
            "Telegram did not accept this phone number. Check the country code and number.",
        );
    }
    if error.is("PHONE_NUMBER_BANNED") {
        return ApiError::new(
            "phone_banned",
            "Telegram has banned this phone number. Contact Telegram support.",
        );
    }
    if matches!(error, Error::SignUpRequired) || error.is("PHONE_NUMBER_UNOCCUPIED") {
        return ApiError::new("signup_required", "This number has no Telegram account. Create an account with an official Telegram app first.");
    }
    if error.is("API_ID_INVALID") || error.is("API_ID_PUBLISHED_FLOOD") {
        return ApiError::new("configuration_error", "Telegram rejected the application credentials. Configure your own valid Telegram API credentials and restart RustGram.");
    }
    if error.is("EMAIL_UNCONFIRMED") {
        return ApiError::new(
            "email_unconfirmed",
            "Confirm the code Telegram sent to your recovery email.",
        );
    }
    if error.is("EMAIL_INVALID") {
        return ApiError::new(
            "invalid_email",
            "Telegram rejected that recovery email address.",
        );
    }
    if error.is("SESSION_PASSWORD_NEEDED") || error.is_unauthorized() {
        return ApiError::unauthorized();
    }
    if error.is("CHAT_WRITE_FORBIDDEN")
        || error.is("CHAT_SEND_PLAIN_FORBIDDEN")
        || error.is("CHAT_ADMIN_REQUIRED")
        || error.is("USER_BANNED_IN_CHANNEL")
    {
        return ApiError::new(
            "write_forbidden",
            "You do not have permission to send messages in this chat.",
        );
    }
    if error.is("USER_IS_BLOCKED") || error.is("YOU_BLOCKED_USER") {
        return ApiError::new(
            "user_blocked",
            "Messages cannot be sent because one of these accounts has blocked the other.",
        );
    }
    if error.is("PEER_ID_INVALID")
        || error.is("CHANNEL_PRIVATE")
        || error.is("CHAT_ID_INVALID")
        || matches!(error, Error::PeerNotFound(_) | Error::ChatNotJoined)
    {
        return ApiError::new(
            "chat_unavailable",
            "This chat is unavailable to your account. Refresh the chat list and select it again.",
        );
    }
    if error.is("MESSAGE_TOO_LONG") {
        return ApiError::new(
            "message_too_long",
            "Telegram rejected this message as too long. Shorten it and try again.",
        );
    }
    if error.is("MESSAGE_EMPTY") {
        return ApiError::new("empty_message", "Telegram did not accept an empty message.");
    }
    if error.is("ALLOW_PAYMENT_REQUIRED") || error.is("STARS_PAYMENT_REQUIRED") {
        return ApiError::new("payment_required", "This chat requires a paid message. Sending paid messages is not supported in RustGram.");
    }
    ApiError::new(
        "telegram_error",
        "Telegram could not complete this request. Check your connection and try again.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(code: i32, name: &str) -> vaegram::Error {
        vaegram::Error::Rpc(vaegram::RpcError::new(code, name, None))
    }

    fn pending_code() -> PendingLogin {
        PendingLogin::Code {
            phone: SecretString("+12025550123".into()),
            hash: SecretString("private-challenge".into()),
        }
    }

    #[test]
    fn phone_rejects_non_e164_input_without_normalizing_it() {
        for phone in [
            "12025550123",
            "+02025550123",
            "+1 2025550123",
            "+１２３４",
            "+1234567890123456",
            "+",
            " +12025550123",
        ] {
            assert_eq!(validate_phone(phone).unwrap_err().code, "invalid_phone");
        }
        assert!(validate_phone("+12025550123").is_ok());
        assert!(validate_phone("+123456789012345").is_ok());
    }

    #[test]
    fn code_rejects_non_ascii_digits_and_unbounded_input() {
        for code in ["", "123", "123456789", "12 45", "１２３４５"] {
            assert_eq!(validate_code(code).unwrap_err().code, "invalid_code");
        }
        assert!(validate_code("12345").is_ok());
    }

    #[test]
    fn password_accepts_significant_whitespace_but_is_bounded() {
        assert!(validate_password("  pass phrase  ").is_ok());
        assert!(validate_password(" ").is_ok());
        assert_eq!(validate_password("").unwrap_err().code, "invalid_password");
        assert_eq!(
            validate_password(&"x".repeat(1025)).unwrap_err().code,
            "invalid_password"
        );
    }

    #[test]
    fn chat_ids_preserve_full_i64_precision_and_reject_invalid_values() {
        assert_eq!(validate_chat_id("-1001234567890").unwrap(), -1001234567890);
        assert_eq!(validate_chat_id("9223372036854775807").unwrap(), i64::MAX);
        for id in ["0", "-0", "+12", " 12", "12.0", "9223372036854775808", ""] {
            assert_eq!(validate_chat_id(id).unwrap_err().code, "invalid_chat_id");
        }
    }

    #[test]
    fn messages_enforce_utf16_limit_not_unicode_scalar_count() {
        assert!(validate_text(&"😀".repeat(2048)).is_ok());
        assert_eq!(
            validate_text(&"😀".repeat(2049)).unwrap_err().code,
            "message_too_long"
        );
        assert!(validate_text(&"a".repeat(4096)).is_ok());
        assert_eq!(validate_text(" \n\t").unwrap_err().code, "empty_message");
    }

    #[test]
    fn wrong_code_and_password_keep_the_challenge_retryable() {
        let mut code = pending_code();
        assert_eq!(
            code.fail(&rpc(400, "PHONE_CODE_INVALID")).code,
            "invalid_code"
        );
        assert!(matches!(code, PendingLogin::Code { .. }));
        let mut password = PendingLogin::Password;
        assert_eq!(
            password.fail(&rpc(400, "PASSWORD_HASH_INVALID")).code,
            "invalid_password"
        );
        assert!(matches!(password, PendingLogin::Password));
    }

    #[test]
    fn expired_code_and_revoked_session_discard_pending_secrets() {
        let mut code = pending_code();
        assert_eq!(
            code.fail(&rpc(400, "PHONE_CODE_EXPIRED")).code,
            "code_expired"
        );
        assert!(matches!(code, PendingLogin::Phone));
        let mut password = PendingLogin::Password;
        assert_eq!(
            password.fail(&rpc(401, "SESSION_REVOKED")).code,
            "unauthorized"
        );
        assert!(matches!(password, PendingLogin::Phone));
    }

    #[test]
    fn flood_wait_exposes_only_duration_and_unknown_errors_are_generic() {
        let flood = map_error(&vaegram::Error::Rpc(vaegram::RpcError::new(
            420,
            "FLOOD_WAIT",
            Some(42),
        )));
        assert_eq!(flood.code, "flood_wait");
        assert_eq!(flood.retry_after_seconds, Some(42));
        let unknown = map_error(&rpc(400, "PRIVATE_SERVER_DETAILS"));
        assert_eq!(unknown.code, "telegram_error");
        assert!(!unknown.message.contains("PRIVATE_SERVER_DETAILS"));
    }

    #[test]
    fn recovery_distinguishes_network_failures_from_storage_and_auth_failures() {
        assert_eq!(map_error(&Error::Timeout).code, "timeout");
        assert_eq!(map_error(&Error::Disconnected).code, "connection_error");
        assert_eq!(map_error(&Error::Transport(404)).code, "unauthorized");
        for kind in [
            std::io::ErrorKind::ConnectionRefused,
            std::io::ErrorKind::NetworkUnreachable,
        ] {
            assert_eq!(
                map_error(&Error::Io(std::io::Error::from(kind))).code,
                "connection_error"
            );
        }
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::InvalidData,
        ] {
            assert_eq!(
                map_error(&Error::Io(std::io::Error::from(kind))).code,
                "telegram_error"
            );
        }
    }

    #[tokio::test]
    async fn account_registry_switches_and_excludes_revoked_sessions() {
        use sqlx::sqlite::SqlitePoolOptions;
        use vaegram::storage::{SessionData, Storage};

        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        let state = TelegramState::new(Ok(directory.path().into()), pool);
        for id in [1, 2] {
            let account = id.to_string();
            state
                .cache
                .register_account(&account, None, Some(&format!("Account {id}")))
                .await
                .unwrap();
            let mut session = SessionData::new(2, [id as u8; 256]);
            session.user_id = id;
            SqliteSessionStorage::new_for(state.local_pool.clone(), &account)
                .save_session(&session)
                .await
                .unwrap();
        }
        state.set_active("1").await.unwrap();
        let accounts = state.list_accounts().await.unwrap();
        assert_eq!(accounts.len(), 2);
        assert!(accounts
            .iter()
            .any(|account| account.id == "1" && account.active));
        let selected = state.switch_account("2").await.unwrap();
        assert!(selected.active);
        assert_eq!(
            state
                .get_conversation_bootstrap()
                .await
                .unwrap()
                .unwrap()
                .id,
            "2"
        );
        state.cache.mark_needs_login("2").await.unwrap();
        let accounts = state.list_accounts().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].id, "1");
        assert!(accounts[0].active);
        assert_eq!(
            state
                .get_conversation_bootstrap()
                .await
                .unwrap()
                .unwrap()
                .id,
            "1"
        );
    }
}
