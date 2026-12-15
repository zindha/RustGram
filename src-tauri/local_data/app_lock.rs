use std::sync::atomic::{AtomicBool, Ordering};

use pbkdf2::pbkdf2_hmac;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::SqlitePool;
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use zeroize::{Zeroize, Zeroizing};

const ITERATIONS: u32 = 100_000;
const STORAGE_ERROR: &str = "Could not access the app lock settings.";
const CONFIG_ERROR: &str = "The saved app lock settings could not be validated.";

// Deserialize only: neither Debug nor Serialize may expose an IPC passcode.
#[derive(Deserialize)]
#[serde(transparent)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppLockStatus {
    pub enabled: bool,
    pub locked: bool,
    pub auto_lock_seconds: i64,
    pub lock_on_minimize: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredLock {
    salt: [u8; 16],
    hash: [u8; 32],
    auto_lock_seconds: i64,
    lock_on_minimize: bool,
}

impl Drop for StoredLock {
    fn drop(&mut self) {
        self.salt.zeroize();
        self.hash.zeroize();
    }
}

pub struct AppLockState {
    pool: SqlitePool,
    pub(crate) locked: AtomicBool,
    // Keep database changes and in-memory transitions in the same order.
    operation: Mutex<()>,
}

impl AppLockState {
    pub async fn new(pool: SqlitePool) -> Result<Self, String> {
        let enabled = read_config(&pool).await?.is_some();
        Ok(Self {
            pool,
            locked: AtomicBool::new(enabled),
            operation: Mutex::new(()),
        })
    }

    pub async fn status(&self) -> Result<AppLockStatus, String> {
        let _operation = self.operation.lock().await;
        let config = read_config(&self.pool).await?;
        Ok(self.status_for(config.as_ref()))
    }

    pub async fn set(
        &self,
        passcode: SecretString,
        auto_lock_seconds: i64,
        lock_on_minimize: bool,
    ) -> Result<AppLockStatus, String> {
        validate_passcode(&passcode.0)?;
        validate_auto_lock(auto_lock_seconds)?;
        let _operation = self.operation.lock().await;
        let previous = read_config(&self.pool).await?;
        if previous.is_some() && self.locked.load(Ordering::SeqCst) {
            return Err("Unlock the app before changing its passcode.".into());
        }
        let mut salt = Zeroizing::new([0u8; 16]);
        getrandom::fill(salt.as_mut())
            .map_err(|_| "Could not create a secure app lock salt.".to_string())?;
        let hash = derive_hash(passcode, *salt).await?;
        let config = StoredLock {
            salt: *salt,
            hash: *hash,
            auto_lock_seconds,
            lock_on_minimize,
        };
        let json =
            Zeroizing::new(serde_json::to_string(&config).map_err(|_| STORAGE_ERROR.to_string())?);
        sqlx::query("INSERT INTO privacy_settings (key, value) VALUES ('app_lock', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(json.as_str())
            .execute(&self.pool)
            .await
            .map_err(|_| STORAGE_ERROR.to_string())?;
        self.locked.store(false, Ordering::SeqCst);
        Ok(self.status_for(Some(&config)))
    }

    pub async fn disable(&self, passcode: SecretString) -> Result<AppLockStatus, String> {
        validate_passcode(&passcode.0)?;
        let _operation = self.operation.lock().await;
        let config = read_config(&self.pool)
            .await?
            .ok_or_else(|| "App lock is not enabled.".to_string())?;
        if !verify(passcode, &config).await? {
            return Err("The passcode is incorrect.".into());
        }
        sqlx::query("DELETE FROM privacy_settings WHERE key = 'app_lock'")
            .execute(&self.pool)
            .await
            .map_err(|_| STORAGE_ERROR.to_string())?;
        self.locked.store(false, Ordering::SeqCst);
        Ok(self.status_for(None))
    }

    pub async fn unlock(&self, passcode: SecretString) -> Result<bool, String> {
        validate_passcode(&passcode.0)?;
        let _operation = self.operation.lock().await;
        let Some(config) = read_config(&self.pool).await? else {
            return Ok(false);
        };
        let correct = verify(passcode, &config).await?;
        if correct {
            self.locked.store(false, Ordering::SeqCst);
        }
        Ok(correct)
    }

    pub async fn lock(&self) -> Result<AppLockStatus, String> {
        let _operation = self.operation.lock().await;
        let config = read_config(&self.pool).await?;
        self.locked.store(config.is_some(), Ordering::SeqCst);
        Ok(self.status_for(config.as_ref()))
    }

    fn status_for(&self, config: Option<&StoredLock>) -> AppLockStatus {
        AppLockStatus {
            enabled: config.is_some(),
            locked: config.is_some() && self.locked.load(Ordering::SeqCst),
            auto_lock_seconds: config.map_or(0, |config| config.auto_lock_seconds),
            lock_on_minimize: config.is_some_and(|config| config.lock_on_minimize),
        }
    }
}

fn validate_passcode(passcode: &str) -> Result<(), String> {
    if !(6..=128).contains(&passcode.chars().count()) || passcode.chars().any(char::is_control) {
        return Err("Use a passcode of 6 to 128 characters without control characters.".into());
    }
    Ok(())
}

fn validate_auto_lock(seconds: i64) -> Result<(), String> {
    if seconds != 0 && !(15..=86_400).contains(&seconds) {
        return Err("Auto-lock must be off or between 15 and 86400 seconds.".into());
    }
    Ok(())
}

async fn read_config(pool: &SqlitePool) -> Result<Option<StoredLock>, String> {
    let json: Option<String> =
        sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key = 'app_lock'")
            .fetch_optional(pool)
            .await
            .map_err(|_| STORAGE_ERROR.to_string())?;
    let Some(json) = json.map(Zeroizing::new) else {
        return Ok(None);
    };
    let config: StoredLock =
        serde_json::from_str(json.as_str()).map_err(|_| CONFIG_ERROR.to_string())?;
    validate_auto_lock(config.auto_lock_seconds).map_err(|_| CONFIG_ERROR.to_string())?;
    Ok(Some(config))
}

async fn derive_hash(
    passcode: SecretString,
    salt: [u8; 16],
) -> Result<Zeroizing<[u8; 32]>, String> {
    tokio::task::spawn_blocking(move || {
        let salt = Zeroizing::new(salt);
        let mut hash = Zeroizing::new([0u8; 32]);
        pbkdf2_hmac::<Sha256>(
            passcode.0.as_bytes(),
            salt.as_ref(),
            ITERATIONS,
            hash.as_mut(),
        );
        hash
    })
    .await
    .map_err(|_| "Could not verify the app passcode.".to_string())
}

async fn verify(passcode: SecretString, config: &StoredLock) -> Result<bool, String> {
    let candidate = derive_hash(passcode, config.salt).await?;
    Ok(bool::from(candidate[..].ct_eq(&config.hash[..])))
}

#[native_host::command]
pub async fn get_app_lock_status(
    state: native_host::State<'_, AppLockState>,
) -> Result<AppLockStatus, String> {
    state.status().await
}

#[native_host::command]
pub async fn set_app_lock(
    state: native_host::State<'_, AppLockState>,
    passcode: SecretString,
    auto_lock_seconds: i64,
    lock_on_minimize: bool,
) -> Result<AppLockStatus, String> {
    state
        .set(passcode, auto_lock_seconds, lock_on_minimize)
        .await
}

#[native_host::command]
pub async fn disable_app_lock(
    state: native_host::State<'_, AppLockState>,
    passcode: SecretString,
) -> Result<AppLockStatus, String> {
    state.disable(passcode).await
}

#[native_host::command]
pub async fn unlock_app(
    state: native_host::State<'_, AppLockState>,
    passcode: SecretString,
) -> Result<bool, String> {
    state.unlock(passcode).await
}

#[native_host::command]
pub async fn lock_app(
    state: native_host::State<'_, AppLockState>,
) -> Result<AppLockStatus, String> {
    state.lock().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    fn secret(value: &str) -> SecretString {
        SecretString(value.to_owned())
    }

    async fn state() -> AppLockState {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE privacy_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        AppLockState::new(pool).await.unwrap()
    }

    #[tokio::test]
    async fn set_verify_wrong_and_restart_locked() {
        let state = state().await;
        assert!(!state.status().await.unwrap().enabled);
        let configured = state.set(secret("passcode-123"), 60, true).await.unwrap();
        assert!(configured.enabled);
        assert!(!configured.locked);
        assert_eq!(configured.auto_lock_seconds, 60);
        assert!(configured.lock_on_minimize);

        let restarted = AppLockState::new(state.pool.clone()).await.unwrap();
        assert!(restarted.status().await.unwrap().locked);
        assert!(!restarted.unlock(secret("wrong-code")).await.unwrap());
        assert!(restarted.status().await.unwrap().locked);
        assert!(restarted
            .set(secret("replacement"), 60, false)
            .await
            .is_err());
        assert!(restarted.unlock(secret("passcode-123")).await.unwrap());
        assert!(!restarted.status().await.unwrap().locked);
        assert!(restarted.lock().await.unwrap().locked);
    }

    #[tokio::test]
    async fn disable_requires_correct_passcode_and_removes_verifier() {
        let state = state().await;
        state.set(secret("my-passcode"), 0, false).await.unwrap();
        state.lock().await.unwrap();
        assert!(state.disable(secret("wrong-code")).await.is_err());
        assert!(state.status().await.unwrap().enabled);
        let disabled = state.disable(secret("my-passcode")).await.unwrap();
        assert!(!disabled.enabled);
        assert!(!disabled.locked);
        assert!(!state.lock().await.unwrap().locked);
        let stored: Option<String> =
            sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key = 'app_lock'")
                .fetch_optional(&state.pool)
                .await
                .unwrap();
        assert!(stored.is_none());
        assert!(
            !AppLockState::new(state.pool.clone())
                .await
                .unwrap()
                .status()
                .await
                .unwrap()
                .enabled
        );
    }

    #[tokio::test]
    async fn storage_and_status_never_expose_plaintext_or_verifier() {
        let state = state().await;
        state
            .set(secret("distinct-passcode-8472"), 15, true)
            .await
            .unwrap();
        let stored: String =
            sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key = 'app_lock'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert!(!stored.contains("distinct-passcode-8472"));
        let record: serde_json::Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(record["salt"].as_array().unwrap().len(), 16);
        assert_eq!(record["hash"].as_array().unwrap().len(), 32);
        let status = serde_json::to_value(state.status().await.unwrap()).unwrap();
        assert_eq!(
            status,
            serde_json::json!({
                "enabled": true, "locked": false, "autoLockSeconds": 15, "lockOnMinimize": true
            })
        );
        assert!(state
            .unlock(secret("distinct-passcode-8472"))
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn validation_rejects_invalid_values_without_enabling_lock() {
        let state = state().await;
        for invalid in ["", "12345", "12345\n", "abcdef\u{7f}"] {
            assert!(state.set(secret(invalid), 15, false).await.is_err());
        }
        assert!(state
            .set(secret(&"a".repeat(129)), 15, false)
            .await
            .is_err());
        for invalid in [-1, 1, 14, 86401] {
            assert!(state.set(secret("123456"), invalid, false).await.is_err());
        }
        assert!(!state.status().await.unwrap().enabled);
        state
            .set(secret(&"界".repeat(128)), 86400, false)
            .await
            .unwrap();
        assert!(state.unlock(secret(&"界".repeat(128))).await.unwrap());
    }

    #[tokio::test]
    async fn malformed_stored_configuration_fails_closed() {
        let state = state().await;
        sqlx::query("INSERT INTO privacy_settings (key, value) VALUES ('app_lock', '{}')")
            .execute(&state.pool)
            .await
            .unwrap();
        assert!(AppLockState::new(state.pool.clone()).await.is_err());
        assert!(state.status().await.is_err());
        assert!(state.unlock(secret("123456")).await.is_err());
    }
}
