use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::io::Write as _;
use native_host::Emitter;
use tokio::task::JoinHandle;
use vaegram::Client;

use super::actions::{commit_download, prepare_download, rpc_error, validate_message_id};
use super::{validate_chat_id, TelegramState};
use crate::local_data::migrations::{Migration, MigrationKind};

pub fn migrations() -> Vec<Migration> {
    vec![
        Migration {
            version: 15,
            description: "download_ledger",
            kind: MigrationKind::Up,
            sql: "CREATE TABLE IF NOT EXISTS download_ledger (
            id TEXT PRIMARY KEY, account_id TEXT NOT NULL, temp_dir TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );",
        },
        Migration {
            version: 19,
            description: "persistent_download_records",
            kind: MigrationKind::Up,
            sql: "CREATE TABLE download_records (
            account_id TEXT NOT NULL, id TEXT NOT NULL, document_id INTEGER NOT NULL,
            revision INTEGER NOT NULL, item_json TEXT NOT NULL,
            PRIMARY KEY(account_id,id)
        );",
        },
    ]
}

fn temp_prefix(id: &str) -> String {
    format!(".rustgram-download-{id}-")
}

async fn forget_ledger(pool: &SqlitePool, id: &str) {
    if let Err(error) = sqlx::query("DELETE FROM download_ledger WHERE id=?")
        .bind(id)
        .execute(pool)
        .await
    {
        eprintln!(
            "[downloads] ledger cleanup failed (code {:?})",
            error.as_database_error().map(|e| e.code())
        );
    }
}

pub async fn cleanup_startup(pool: &SqlitePool) -> Result<(), String> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT id,temp_dir FROM download_ledger")
        .fetch_all(pool)
        .await
        .map_err(|_| "Could not read the download ledger.".to_owned())?;
    for (id, directory) in rows {
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            let _ = sqlx::query("DELETE FROM download_ledger WHERE id=?")
                .bind(&id)
                .execute(pool)
                .await;
            continue;
        }
        let directory = PathBuf::from(directory);
        if !directory.is_absolute() {
            let _ = sqlx::query("DELETE FROM download_ledger WHERE id=?")
                .bind(&id)
                .execute(pool)
                .await;
            continue;
        }
        let prefix = temp_prefix(&id);
        let clean = match tokio::fs::read_dir(&directory).await {
            Ok(mut entries) => {
                let mut clean = true;
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with(&prefix) {
                        if let Err(error) = tokio::fs::remove_file(entry.path()).await {
                            eprintln!("[downloads] startup temp cleanup failed: {error}");
                            clean = false;
                        }
                    }
                }
                clean
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => {
                eprintln!("[downloads] startup download directory unavailable: {error}");
                false
            }
        };
        if clean {
            forget_ledger(pool, &id).await;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadItem {
    pub id: String,
    pub account_id: String,
    pub chat_id: String,
    pub message_id: i32,
    pub file_name: String,
    pub destination: String,
    pub state: DownloadState,
    pub transferred: u64,
    pub total: u64,
    pub error: Option<String>,
    pub can_cancel: bool,
    pub can_retry: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub revision: u64,
}

impl DownloadItem {
    fn new(
        account_id: String,
        chat_id: String,
        message_id: i32,
        file_name: String,
        destination: String,
    ) -> Result<Self, String> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)
            .map_err(|_| "Could not generate a secure download ID.".to_owned())?;
        use std::fmt::Write;
        let mut id = String::with_capacity(32);
        for byte in bytes {
            write!(&mut id, "{byte:02x}").expect("string formatting");
        }
        let now = crate::local_data::now();
        Ok(Self {
            id,
            account_id,
            chat_id,
            message_id,
            file_name,
            destination,
            state: DownloadState::Queued,
            transferred: 0,
            total: 0,
            error: None,
            can_cancel: true,
            can_retry: false,
            created_at: now,
            updated_at: now,
            revision: 1,
        })
    }

    fn set_state(&mut self, state: DownloadState) {
        self.state = state;
        self.can_cancel = matches!(
            state,
            DownloadState::Queued | DownloadState::Downloading | DownloadState::Paused
        );
        self.can_retry = matches!(
            state,
            DownloadState::Failed | DownloadState::Cancelled | DownloadState::Paused
        );
        self.revision = self.revision.saturating_add(1);
        self.updated_at = crate::local_data::now();
    }
}

struct Entry {
    item: DownloadItem,
    document_id: i64,
    generation: u64,
    task: Option<JoinHandle<()>>,
    partial: Option<tempfile::TempPath>,
}

impl Entry {
    fn new(item: DownloadItem, document_id: i64) -> Self {
        Self {
            item,
            document_id,
            generation: 0,
            task: None,
            partial: None,
        }
    }
    fn pause(&mut self) -> Result<Option<JoinHandle<()>>, String> {
        if !matches!(
            self.item.state,
            DownloadState::Queued | DownloadState::Downloading
        ) {
            return Err("Only an active download can be paused.".into());
        }
        self.item.set_state(DownloadState::Paused);
        let task = self.task.take();
        if let Some(task) = &task {
            task.abort();
        }
        Ok(task)
    }
    fn cancel(&mut self) -> Result<Option<JoinHandle<()>>, String> {
        if !self.item.can_cancel {
            return Err("This download cannot be cancelled.".into());
        }
        self.item.set_state(DownloadState::Cancelled);
        let task = self.task.take();
        if let Some(task) = &task {
            task.abort();
        }
        Ok(task)
    }
    fn retry(&mut self) -> Result<(), String> {
        if !self.item.can_retry {
            return Err("This download cannot be retried.".into());
        }
        self.generation += 1;
        if self.item.state != DownloadState::Paused {
            self.item.transferred = 0;
            self.item.total = 0;
            self.partial.take();
        }
        self.item.error = None;
        self.item.set_state(DownloadState::Queued);
        Ok(())
    }
    fn finish(&mut self, generation: u64, result: Result<(), String>) -> bool {
        if self.generation != generation
            || !matches!(
                self.item.state,
                DownloadState::Queued | DownloadState::Downloading
            )
        {
            return false;
        }
        match result {
            Ok(()) => self.item.set_state(DownloadState::Completed),
            Err(error) => {
                self.item.error = Some(error);
                self.item.set_state(DownloadState::Failed);
            }
        }
        true
    }
}

#[derive(Default)]
pub struct DownloadManager {
    entries: Mutex<HashMap<(String, String), Entry>>,
    pool: Option<SqlitePool>,
    control: tokio::sync::Mutex<()>,
}

impl DownloadManager {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            pool: Some(pool),
            control: tokio::sync::Mutex::new(()),
        }
    }

    async fn persist(&self, item: &DownloadItem, document_id: i64) -> Result<(), String> {
        let Some(pool) = &self.pool else {
            return Ok(());
        };
        persist_record(pool, item, document_id).await
    }

    fn schedule_persist(&self, item: &DownloadItem, document_id: i64) {
        if let Some(pool) = self.pool.clone() {
            let item = item.clone();
            tokio::spawn(async move {
                if persist_record(&pool, &item, document_id).await.is_err() {
                    eprintln!("[downloads] could not save transfer status");
                }
            });
        }
    }

    async fn restore(&self, account: &str) -> Result<(), String> {
        let Some(pool) = &self.pool else {
            return Ok(());
        };
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT item_json,document_id FROM download_records WHERE account_id=?")
                .bind(account)
                .fetch_all(pool)
                .await
                .map_err(|_| "Could not read saved downloads.".to_owned())?;
        let mut entries = self.entries.lock().expect("download manager lock");
        for (json, document_id) in rows {
            let mut item: DownloadItem = serde_json::from_str(&json)
                .map_err(|_| "A saved download record is invalid.".to_owned())?;
            if item.account_id != account {
                return Err("The saved download owner is invalid.".into());
            }
            if entries.contains_key(&(account.to_owned(), item.id.clone())) {
                continue;
            }
            if matches!(
                item.state,
                DownloadState::Queued | DownloadState::Downloading | DownloadState::Paused
            ) {
                item.transferred = 0;
                item.error = Some("The previous transfer stopped when RustGram closed. Retry to download it again safely.".into());
                item.set_state(DownloadState::Failed);
            }
            entries.insert(
                (account.to_owned(), item.id.clone()),
                Entry::new(item, document_id),
            );
        }
        Ok(())
    }
    async fn record(&self, item: &DownloadItem) -> Result<(), String> {
        let Some(pool) = &self.pool else {
            return Ok(());
        };
        let directory = Path::new(&item.destination)
            .parent()
            .ok_or_else(|| "The download destination has no parent folder.".to_owned())?;
        let directory = directory
            .to_str()
            .ok_or_else(|| "The download folder cannot be represented as text.".to_owned())?;
        sqlx::query("INSERT INTO download_ledger(id,account_id,temp_dir,created_at) VALUES(?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET account_id=excluded.account_id,temp_dir=excluded.temp_dir,created_at=excluded.created_at")
            .bind(&item.id)
            .bind(&item.account_id)
            .bind(directory)
            .bind(item.created_at)
            .execute(pool)
            .await
            .map_err(|_| "Could not record the download for crash cleanup.".to_owned())?;
        Ok(())
    }

    async fn forget(&self, id: &str) {
        if let Some(pool) = &self.pool {
            forget_ledger(pool, id).await;
        }
    }
}

async fn persist_record(
    pool: &SqlitePool,
    item: &DownloadItem,
    document_id: i64,
) -> Result<(), String> {
    let json =
        serde_json::to_string(item).map_err(|_| "Could not encode download status.".to_owned())?;
    sqlx::query("INSERT INTO download_records(account_id,id,document_id,revision,item_json) VALUES(?,?,?,?,?)
        ON CONFLICT(account_id,id) DO UPDATE SET document_id=excluded.document_id,revision=excluded.revision,item_json=excluded.item_json
        WHERE excluded.revision>=download_records.revision")
        .bind(&item.account_id).bind(&item.id).bind(document_id).bind(item.revision as i64).bind(json)
        .execute(pool).await.map_err(|_| "Could not save download status.".to_owned())?;
    Ok(())
}

impl Drop for DownloadManager {
    fn drop(&mut self) {
        if let Ok(entries) = self.entries.get_mut() {
            for entry in entries.values_mut() {
                if let Some(task) = entry.task.take() {
                    task.abort();
                }
            }
        }
    }
}

#[derive(Default)]
struct ProgressThrottle {
    last: Option<(Instant, Option<u64>)>,
}

impl ProgressThrottle {
    fn allow(&mut self, now: Instant, done: u64, total: u64) -> bool {
        let percent =
            (total != 0).then(|| ((u128::from(done) * 100 / u128::from(total)).min(100)) as u64);
        if self.last.is_some_and(|(last, previous)| {
            now.duration_since(last) < Duration::from_millis(100) && previous == percent
        }) {
            return false;
        }
        self.last = Some((now, percent));
        true
    }
}

fn emit(app: &native_host::AppHandle, item: &DownloadItem) {
    let _ = app.emit("telegram://download", item);
}

impl DownloadManager {
    fn spawn(self: &Arc<Self>, entry: &mut Entry, client: Client, app: native_host::AppHandle) {
        let manager = Arc::downgrade(self);
        let item = entry.item.clone();
        let generation = entry.generation;
        let document_id = entry.document_id;
        entry.task = Some(tokio::spawn(async move {
            let key = (item.account_id.clone(), item.id.clone());
            if !update(&manager, &key, generation, &app, |entry| {
                entry.item.set_state(DownloadState::Downloading)
            }) {
                return;
            }
            let result = download(
                &manager,
                &key,
                generation,
                document_id,
                &client,
                &item,
                &app,
            )
            .await;
            if let Err(error) = result {
                update(&manager, &key, generation, &app, |entry| {
                    entry.finish(generation, Err(error));
                    entry.partial.take();
                });
            }
            if let Some(manager) = manager.upgrade() {
                manager.forget(&item.id).await;
            }
        }));
    }
}

fn update(
    manager: &Weak<DownloadManager>,
    key: &(String, String),
    generation: u64,
    app: &native_host::AppHandle,
    change: impl FnOnce(&mut Entry),
) -> bool {
    let Some(manager) = manager.upgrade() else {
        return false;
    };
    let mut entries = manager.entries.lock().expect("download manager lock");
    let Some(entry) = entries.get_mut(key) else {
        return false;
    };
    if entry.generation != generation
        || !matches!(
            entry.item.state,
            DownloadState::Queued | DownloadState::Downloading
        )
    {
        return false;
    }
    change(entry);
    manager.schedule_persist(&entry.item, entry.document_id);
    emit(app, &entry.item);
    true
}

async fn download(
    manager: &Weak<DownloadManager>,
    key: &(String, String),
    generation: u64,
    document_id: i64,
    client: &Client,
    item: &DownloadItem,
    app: &native_host::AppHandle,
) -> Result<(), String> {
    let destination = PathBuf::from(&item.destination);
    let directory = destination.parent().expect("validated destination");
    let chat_id = validate_chat_id(&item.chat_id).map_err(|error| error.message.to_owned())?;
    let (message, filename, resolved, current_document) =
        prepare_download(client, chat_id, item.message_id, directory).await?;
    if filename != item.file_name || resolved != destination || current_document != document_id {
        return Err(
            "The document or destination changed. Refresh the messages and try again.".into(),
        );
    }
    let Some(owner) = manager.upgrade() else {
        return Err("The download manager closed.".into());
    };
    let partial = {
        let mut entries = owner.entries.lock().expect("download manager lock");
        let entry = entries.get_mut(key).ok_or("Download no longer exists.")?;
        if entry.generation != generation || entry.item.state != DownloadState::Downloading {
            return Ok(());
        }
        if entry.partial.is_none() {
            entry.partial = Some(
                tempfile::Builder::new()
                    .prefix(&temp_prefix(&item.id))
                    .tempfile_in(directory)
                    .map_err(|_| "Could not create a file in the selected folder.".to_owned())?
                    .into_temp_path(),
            );
        }
        entry
            .partial
            .as_ref()
            .expect("created partial file")
            .to_path_buf()
    };
    drop(owner);
    // Bounded synchronous writes have no detached buffered I/O after task abort;
    // pause waits for the task before reading this exact byte offset again.
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&partial)
        .map_err(|_| "Could not open the partial download.".to_owned())?;
    let start = file
        .metadata()
        .map_err(|_| "Could not inspect the partial download.".to_owned())?
        .len();
    let mut transferred = start;
    let mut throttle = ProgressThrottle::default();
    let mut stream = message
        .download()
        .offset(start)
        .progress(|_, total| {
            if let Some(owner) = manager.upgrade() {
                let mut entries = owner.entries.lock().expect("download manager lock");
                if let Some(entry) = entries.get_mut(key) {
                    if entry.generation == generation
                        && entry.item.state == DownloadState::Downloading
                    {
                        entry.item.total = if total > 0 {
                            start.saturating_add(total)
                        } else {
                            0
                        };
                    }
                }
            }
        })
        .stream();
    while let Some(chunk) = stream
        .next()
        .await
        .map_err(|error| rpc_error("Download", &error))?
    {
        file.write_all(&chunk)
            .map_err(|_| "Could not write the selected download file.".to_owned())?;
        transferred = transferred.saturating_add(chunk.len() as u64);
        let Some(owner) = manager.upgrade() else {
            return Ok(());
        };
        let mut rows = owner.entries.lock().expect("download manager lock");
        if let Some(entry) = rows.get_mut(key) {
            if entry.generation != generation || entry.item.state != DownloadState::Downloading {
                return Ok(());
            }
            entry.item.transferred = transferred;
            if throttle.allow(Instant::now(), transferred, entry.item.total) {
                entry.item.revision = entry.item.revision.saturating_add(1);
                owner.schedule_persist(&entry.item, entry.document_id);
                emit(app, &entry.item);
            }
        }
    }
    file.sync_all()
        .map_err(|_| "Could not flush the downloaded file.".to_owned())?;
    drop(file);
    // Commit and completion share cancellation's lock: cancellation can never win and then be overwritten.
    let Some(manager) = manager.upgrade() else {
        return Ok(());
    };
    let mut entries = manager.entries.lock().expect("download manager lock");
    if let Some(entry) = entries.get_mut(key) {
        if entry.generation == generation && entry.item.state == DownloadState::Downloading {
            let temporary = entry.partial.take().expect("owned partial file");
            let result = commit_download(temporary, &destination);
            entry.item.transferred = transferred;
            entry.finish(generation, result);
            manager.schedule_persist(&entry.item, entry.document_id);
            emit(app, &entry.item);
        }
    }
    Ok(())
}

impl TelegramState {
    pub async fn start_document_download(
        &self,
        account_id: &str,
        chat_id: &str,
        message_id: i32,
        save_dir: &str,
        app: &native_host::AppHandle,
    ) -> Result<DownloadItem, String> {
        let chat = validate_chat_id(chat_id).map_err(|error| error.message.to_owned())?;
        validate_message_id(message_id)?;
        let client = self
            .sync_client(account_id)
            .await
            .map_err(|error| error.message.to_owned())?;
        let (_, filename, destination, document_id) =
            prepare_download(&client, chat, message_id, Path::new(save_dir)).await?;
        let item = DownloadItem::new(
            account_id.to_owned(),
            chat_id.to_owned(),
            message_id,
            filename,
            destination
                .to_str()
                .expect("validated text path")
                .to_owned(),
        )?;
        self.downloads.record(&item).await?;
        self.downloads.persist(&item, document_id).await?;
        let key = (account_id.to_owned(), item.id.clone());
        let mut entries = self
            .downloads
            .entries
            .lock()
            .expect("download manager lock");
        entries.insert(key.clone(), Entry::new(item.clone(), document_id));
        let entry = entries.get_mut(&key).expect("inserted download entry");
        self.downloads.spawn(entry, client, app.clone());
        emit(app, &entry.item);
        Ok(entry.item.clone())
    }

    pub async fn list_downloads(&self, account_id: &str) -> Result<Vec<DownloadItem>, String> {
        self.require_cached_account(account_id).await?;
        self.downloads.restore(account_id).await?;
        let entries = self
            .downloads
            .entries
            .lock()
            .expect("download manager lock");
        let mut items: Vec<_> = entries
            .values()
            .filter(|entry| entry.item.account_id == account_id)
            .map(|entry| entry.item.clone())
            .collect();
        items.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(items)
    }

    pub async fn cancel_download(
        &self,
        account_id: &str,
        download_id: &str,
        app: &native_host::AppHandle,
    ) -> Result<DownloadItem, String> {
        self.require_cached_account(account_id).await?;
        let _control = self.downloads.control.lock().await;
        let (item, task) = {
            let mut entries = self
                .downloads
                .entries
                .lock()
                .expect("download manager lock");
            let entry = entries
                .get_mut(&(account_id.to_owned(), download_id.to_owned()))
                .ok_or_else(|| "Download not found for this account.".to_owned())?;
            let task = entry.cancel()?;
            emit(app, &entry.item);
            (entry.item.clone(), task)
        };
        if let Some(task) = task {
            let _ = task.await;
        }
        self.downloads.forget(download_id).await;
        {
            let mut entries = self
                .downloads
                .entries
                .lock()
                .expect("download manager lock");
            if let Some(entry) = entries.get_mut(&(account_id.to_owned(), download_id.to_owned())) {
                entry.partial.take();
                self.downloads
                    .schedule_persist(&entry.item, entry.document_id);
            }
        }
        Ok(item)
    }

    pub async fn pause_download(
        &self,
        account_id: &str,
        download_id: &str,
        app: &native_host::AppHandle,
    ) -> Result<DownloadItem, String> {
        self.require_cached_account(account_id).await?;
        let _control = self.downloads.control.lock().await;
        let (item, task, document_id) = {
            let mut entries = self
                .downloads
                .entries
                .lock()
                .expect("download manager lock");
            let entry = entries
                .get_mut(&(account_id.to_owned(), download_id.to_owned()))
                .ok_or("Download not found for this account.")?;
            let task = entry.pause()?;
            emit(app, &entry.item);
            (entry.item.clone(), task, entry.document_id)
        };
        if let Some(task) = task {
            let _ = task.await;
        }
        self.downloads.persist(&item, document_id).await?;
        Ok(item)
    }

    pub async fn retry_download(
        &self,
        account_id: &str,
        download_id: &str,
        app: &native_host::AppHandle,
    ) -> Result<DownloadItem, String> {
        let _control = self.downloads.control.lock().await;
        let client = self
            .sync_client(account_id)
            .await
            .map_err(|error| error.message.to_owned())?;
        self.downloads.restore(account_id).await?;
        let (item, generation, previous_task) = {
            let mut entries = self
                .downloads
                .entries
                .lock()
                .expect("download manager lock");
            let entry = entries
                .get_mut(&(account_id.to_owned(), download_id.to_owned()))
                .ok_or_else(|| "Download not found for this account.".to_owned())?;
            entry.retry()?;
            (entry.item.clone(), entry.generation, entry.task.take())
        };
        // A failed task may still be removing its old crash ledger. Join it
        // before recording the next attempt so it cannot erase the new ledger.
        if let Some(task) = previous_task {
            let _ = task.await;
        }
        if let Err(error) = self.downloads.record(&item).await {
            let mut entries = self
                .downloads
                .entries
                .lock()
                .expect("download manager lock");
            if let Some(entry) = entries.get_mut(&(account_id.to_owned(), download_id.to_owned())) {
                if entry.generation == generation {
                    entry.item.error = Some(error.clone());
                    entry.item.set_state(DownloadState::Failed);
                    self.downloads
                        .schedule_persist(&entry.item, entry.document_id);
                    emit(app, &entry.item);
                }
            }
            return Err(error);
        }
        let mut entries = self
            .downloads
            .entries
            .lock()
            .expect("download manager lock");
        let entry = entries
            .get_mut(&(account_id.to_owned(), download_id.to_owned()))
            .ok_or_else(|| "Download not found for this account.".to_owned())?;
        if entry.generation != generation {
            return Err("The download changed before the retry started.".into());
        }
        emit(app, &entry.item);
        self.downloads.spawn(entry, client, app.clone());
        Ok(entry.item.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_blocks_late_completion_and_resume_keeps_partial_identity() {
        let mut entry = Entry::new(item(), 42);
        let id = entry.item.id.clone();
        entry.item.transferred = 4096;
        entry.pause().unwrap();
        assert_eq!(entry.item.state, DownloadState::Paused);
        assert!(!entry.finish(0, Ok(())));
        entry.retry().unwrap();
        assert_eq!(entry.item.id, id);
        assert_eq!(entry.item.transferred, 4096);
        assert!(entry.finish(1, Ok(())));
    }

    #[tokio::test]
    async fn persisted_records_recover_interrupted_transfers_without_crossing_accounts() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for migration in migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        let manager = DownloadManager::new(pool.clone());
        let mut original = item();
        original.set_state(DownloadState::Downloading);
        original.transferred = 128;
        manager.persist(&original, 42).await.unwrap();
        let restored = DownloadManager::new(pool);
        restored.restore("other").await.unwrap();
        assert!(restored.entries.lock().unwrap().is_empty());
        restored.restore("account").await.unwrap();
        let entries = restored.entries.lock().unwrap();
        let entry = entries
            .get(&("account".into(), original.id.clone()))
            .unwrap();
        assert_eq!(entry.item.state, DownloadState::Failed);
        assert_eq!(entry.item.transferred, 0);
        assert!(entry.item.can_retry);
        assert_eq!(entry.item.destination, original.destination);
        assert_eq!(entry.document_id, 42);
    }

    #[tokio::test]
    async fn older_progress_cannot_overwrite_a_persisted_completion() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for migration in migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        let manager = DownloadManager::new(pool.clone());
        let mut old = item();
        old.set_state(DownloadState::Downloading);
        let mut completed = old.clone();
        completed.set_state(DownloadState::Completed);
        manager.persist(&completed, 42).await.unwrap();
        manager.persist(&old, 42).await.unwrap();
        let saved: String = sqlx::query_scalar("SELECT item_json FROM download_records")
            .fetch_one(&pool)
            .await
            .unwrap();
        let saved: DownloadItem = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved.state, DownloadState::Completed);
    }

    fn item() -> DownloadItem {
        DownloadItem::new(
            "account".into(),
            "123".into(),
            1,
            "file.bin".into(),
            "destination".into(),
        )
        .unwrap()
    }
    #[tokio::test]
    async fn cancelling_drops_incomplete_tempfile_before_return() {
        let directory = tempfile::tempdir().unwrap();
        let temporary = tempfile::Builder::new()
            .prefix(".rustgram-download-")
            .tempfile_in(directory.path())
            .unwrap()
            .into_temp_path();
        let path = temporary.to_path_buf();
        let (started, ready) = tokio::sync::oneshot::channel();
        let mut entry = Entry::new(item(), 42);
        entry.task = Some(tokio::spawn(async move {
            let _temporary = temporary;
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        }));
        ready.await.unwrap();
        assert!(path.exists());
        let task = entry.cancel().unwrap().unwrap();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!path.exists());
        assert!(!entry.finish(0, Ok(())));
    }

    #[tokio::test]
    async fn manager_shutdown_aborts_owned_downloads_and_drops_tempfiles() {
        let directory = tempfile::tempdir().unwrap();
        let temporary = tempfile::NamedTempFile::new_in(directory.path())
            .unwrap()
            .into_temp_path();
        let path = temporary.to_path_buf();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (dropped, cleanup) = tokio::sync::oneshot::channel();
        struct Cleanup(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.take().unwrap().send(());
            }
        }
        let manager = DownloadManager::default();
        let mut entry = Entry::new(item(), 42);
        entry.task = Some(tokio::spawn(async move {
            let _cleanup = Cleanup(Some(dropped));
            let _temporary = temporary;
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        }));
        manager
            .entries
            .lock()
            .unwrap()
            .insert(("account".into(), entry.item.id.clone()), entry);
        ready.await.unwrap();
        drop(manager);
        cleanup.await.unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn cancel_prevents_completion_and_retry_preserves_identity() {
        let mut entry = Entry::new(item(), 42);
        assert!(entry.cancel().is_ok());
        assert!(!entry.finish(0, Ok(())));
        assert_eq!(entry.item.state, DownloadState::Cancelled);
        let original = entry.item.clone();
        entry.retry().unwrap();
        assert_eq!(entry.item.id, original.id);
        assert_eq!(entry.item.destination, original.destination);
        assert_eq!(entry.item.file_name, original.file_name);
        assert!(!entry.finish(0, Ok(())));
        assert!(entry.finish(1, Ok(())));
        assert_eq!(entry.item.state, DownloadState::Completed);
        assert!(entry.cancel().is_err());
        assert!(entry.retry().is_err());
    }

    #[test]
    fn active_download_cannot_retry_and_failure_can() {
        let mut entry = Entry::new(item(), 42);
        assert!(entry.retry().is_err());
        entry.item.set_state(DownloadState::Downloading);
        assert!(entry.retry().is_err());
        assert!(entry.finish(0, Err("Failed safely".into())));
        assert!(entry.item.can_retry);
        assert!(!entry.item.can_cancel);
        assert!(entry.cancel().is_err());
        entry.retry().unwrap();
        assert_eq!(entry.item.state, DownloadState::Queued);
        assert_eq!(entry.item.error, None);
        assert_eq!(entry.item.transferred, 0);
    }

    #[test]
    fn ids_are_unique_lowercase_secure_hex() {
        let ids: std::collections::HashSet<_> = (0..1024).map(|_| item().id).collect();
        assert_eq!(ids.len(), 1024);
        assert!(ids.iter().all(|id| id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))));
    }

    #[tokio::test]
    async fn startup_cleanup_removes_only_recorded_download_temp_files() {
        let directory = tempfile::tempdir().unwrap();
        let id = "0123456789abcdef";
        let prefix = temp_prefix(id);
        let stale = directory.path().join(format!("{prefix}random.part"));
        let nested = directory.path().join(format!("{prefix}other"));
        let unrelated = directory
            .path()
            .join(".rustgram-download-other-random.part");
        std::fs::write(&stale, b"partial").unwrap();
        std::fs::write(&nested, b"partial").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE download_ledger (
                id TEXT PRIMARY KEY, account_id TEXT NOT NULL, temp_dir TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO download_ledger(id,account_id,temp_dir,created_at) VALUES(?,?,?,1)",
        )
        .bind(id)
        .bind("account")
        .bind(directory.path().to_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
        cleanup_startup(&pool).await.unwrap();
        assert!(!stale.exists());
        assert!(!nested.exists());
        assert!(unrelated.exists());
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM download_ledger")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn progress_is_throttled_but_percentage_changes_emit() {
        let start = Instant::now();
        let mut throttle = ProgressThrottle::default();
        assert!(throttle.allow(start, 1, 1000));
        assert!(!throttle.allow(start + Duration::from_millis(1), 2, 1000));
        assert!(throttle.allow(start + Duration::from_millis(2), 10, 1000));
        assert!(!throttle.allow(start + Duration::from_millis(3), 11, 1000));
        assert!(throttle.allow(start + Duration::from_millis(102), 11, 1000));
        let mut unknown = ProgressThrottle::default();
        assert!(unknown.allow(start, 1, 0));
        assert!(!unknown.allow(start + Duration::from_millis(1), 2, 0));
        assert!(unknown.allow(start + Duration::from_millis(100), 3, 0));
    }
}
