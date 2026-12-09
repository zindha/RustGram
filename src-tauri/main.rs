#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod local_data;
mod persistence;
mod telegram;

use local_data::migrations::{Migration, MigrationKind};
use local_data::retention::{LocalDataClearResult, LocalDataSettings, RetentionPolicy};
use persistence::{CategoryInfo, PersistenceState};
use std::sync::Arc;
use tauri::{Manager, State};
use telegram::cache::{CachedAccount, ConversationChat, MessagePage};
use telegram::outbox::OutboxItem;
use telegram::security::{
    ActiveSessionsInfo, ChangeTwoFactorRequest, ConfirmTwoFactorEmailRequest,
    DisableTwoFactorRequest, EnableTwoFactorRequest, QrLoginInfo, TwoFactorStatus,
};
use telegram::{AccountInfo, ApiError, LoginRequest, LoginResponse, TelegramState};

#[tauri::command]
async fn login(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    request: LoginRequest,
) -> Result<LoginResponse, ApiError> {
    state.inner().clone().login(request, &app).await
}

#[tauri::command]
async fn begin_add_account(
    state: State<'_, Arc<TelegramState>>,
) -> Result<LoginResponse, ApiError> {
    state.inner().clone().begin_add_account().await
}

#[tauri::command]
async fn cancel_add_account(state: State<'_, Arc<TelegramState>>) -> Result<(), String> {
    state.cancel_add_account().await;
    Ok(())
}

#[tauri::command]
async fn list_accounts(state: State<'_, Arc<TelegramState>>) -> Result<Vec<AccountInfo>, String> {
    state.list_accounts().await
}

#[tauri::command]
async fn get_two_factor_status(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<TwoFactorStatus, ApiError> {
    state.get_two_factor_status(&account_id).await
}

#[tauri::command]
async fn enable_two_factor(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    request: EnableTwoFactorRequest,
) -> Result<TwoFactorStatus, ApiError> {
    state.enable_two_factor(&account_id, request).await
}

#[tauri::command]
async fn change_two_factor(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    request: ChangeTwoFactorRequest,
) -> Result<TwoFactorStatus, ApiError> {
    state.change_two_factor(&account_id, request).await
}

#[tauri::command]
async fn disable_two_factor(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    request: DisableTwoFactorRequest,
) -> Result<TwoFactorStatus, ApiError> {
    state.disable_two_factor(&account_id, request).await
}

#[tauri::command]
async fn confirm_two_factor_email(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    request: ConfirmTwoFactorEmailRequest,
) -> Result<TwoFactorStatus, ApiError> {
    state.confirm_two_factor_email(&account_id, request).await
}

#[tauri::command]
async fn list_active_sessions(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<ActiveSessionsInfo, ApiError> {
    state.list_active_sessions(&account_id).await
}

#[tauri::command]
async fn terminate_active_session(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    session_id: String,
) -> Result<(), ApiError> {
    state
        .terminate_active_session(&account_id, &session_id)
        .await
}

#[tauri::command]
async fn terminate_other_sessions(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<(), ApiError> {
    state.terminate_other_sessions(&account_id).await
}

#[tauri::command]
async fn start_qr_login(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
) -> Result<QrLoginInfo, ApiError> {
    state.inner().clone().start_qr_login(&app).await
}

#[tauri::command]
async fn cancel_qr_login(state: State<'_, Arc<TelegramState>>) -> Result<(), String> {
    state.cancel_qr_login().await;
    Ok(())
}

#[tauri::command]
async fn switch_account(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<AccountInfo, String> {
    state.switch_account(&account_id).await
}

#[tauri::command]
async fn logout(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<(), ApiError> {
    state.inner().clone().logout(&account_id, &app).await
}

#[tauri::command]
async fn get_chats(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<ConversationChat>, String> {
    state.get_chats(&account_id).await
}

#[tauri::command]
async fn set_chat_pinned(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    pinned: bool,
) -> Result<ConversationChat, String> {
    state
        .set_chat_pinned(&account_id, &chat_id, pinned, &app)
        .await
}

#[tauri::command]
async fn set_chat_muted(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    muted: bool,
    until: Option<i64>,
) -> Result<ConversationChat, String> {
    state
        .set_chat_muted(&account_id, &chat_id, muted, until, &app)
        .await
}

#[tauri::command]
async fn set_chat_archived(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    archived: bool,
) -> Result<ConversationChat, String> {
    state
        .set_chat_archived(&account_id, &chat_id, archived, &app)
        .await
}

#[tauri::command]
async fn set_chat_favorite(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    favorite: bool,
) -> Result<ConversationChat, String> {
    state
        .set_chat_favorite(&account_id, &chat_id, favorite, &app)
        .await
}

#[tauri::command]
async fn mark_chat_unread(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<ConversationChat, String> {
    state.mark_chat_unread(&account_id, &chat_id, &app).await
}

#[tauri::command]
async fn refresh_chat_notifications(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<ConversationChat, String> {
    state
        .refresh_chat_notifications(&account_id, &chat_id, &app)
        .await
}

#[tauri::command]
async fn list_chat_categories(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<telegram::organization::ChatCategory>, String> {
    state.list_chat_categories(&account_id).await
}

#[tauri::command]
async fn create_chat_category(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    name: String,
) -> Result<telegram::organization::ChatCategory, String> {
    state.create_chat_category(&account_id, &name).await
}

#[tauri::command]
async fn delete_chat_category(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    category_id: i64,
) -> Result<(), String> {
    state.delete_chat_category(&account_id, category_id).await
}

#[tauri::command]
async fn assign_chat_category(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    category_id: i64,
    chat_id: String,
    assigned: bool,
) -> Result<telegram::organization::ChatCategory, String> {
    state
        .assign_chat_category(&account_id, category_id, &chat_id, assigned)
        .await
}

#[tauri::command]
async fn send_message(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    text: String,
    client_id: String,
    reply_to_id: Option<i32>,
    silent: Option<bool>,
    schedule_date: Option<i64>,
    send_when_online: Option<bool>,
    format: Option<String>,
) -> Result<OutboxItem, ApiError> {
    state
        .send_message(
            &account_id,
            &chat_id,
            text,
            &client_id,
            reply_to_id,
            silent.unwrap_or(false),
            schedule_date,
            send_when_online.unwrap_or(false),
            format.as_deref(),
            &app,
        )
        .await
}

#[tauri::command]
async fn edit_message(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    text: String,
    format: Option<String>,
) -> Result<telegram::cache::ConversationMessage, ApiError> {
    state
        .edit_message(
            &account_id,
            &chat_id,
            message_id,
            &text,
            format.as_deref(),
            &app,
        )
        .await
}

#[tauri::command]
async fn delete_message(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    for_everyone: bool,
) -> Result<(), ApiError> {
    state
        .delete_message(&account_id, &chat_id, message_id, for_everyone, &app)
        .await
}

#[tauri::command]
async fn get_call_state(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<telegram::calls::CallSnapshot, String> {
    Ok(state.call_state(&account_id).await)
}

#[tauri::command]
async fn start_call(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_id: i64,
    video: bool,
) -> Result<telegram::calls::CallSnapshot, String> {
    state.inner().start_call(&account_id, user_id, video, &app).await
}

#[tauri::command]
async fn answer_call(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    video: bool,
) -> Result<telegram::calls::CallSnapshot, String> {
    state.inner().answer_call(&account_id, video).await
}

#[tauri::command]
async fn end_call(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<telegram::calls::CallSnapshot, String> {
    state.end_call(&account_id).await
}

#[tauri::command]
async fn set_call_muted(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    muted: bool,
) -> Result<telegram::calls::CallSnapshot, String> {
    state.set_call_muted(&account_id, muted).await
}

#[tauri::command]
async fn translate_message(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    to_lang: String,
) -> Result<String, String> {
    state
        .translate_message(&account_id, &chat_id, message_id, &to_lang)
        .await
}

#[tauri::command]
async fn transcribe_audio(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
) -> Result<String, String> {
    state
        .transcribe_audio(&account_id, &chat_id, message_id)
        .await
}

#[tauri::command]
async fn add_poll_option(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    option: String,
) -> Result<telegram::polls::PollView, ApiError> {
    state
        .add_poll_option(&account_id, &chat_id, message_id, &option, &app)
        .await
}

#[tauri::command]
async fn stop_poll(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
) -> Result<telegram::polls::PollView, ApiError> {
    state
        .stop_poll(&account_id, &chat_id, message_id, &app)
        .await
}

#[tauri::command]
async fn press_bot_button(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    data: String,
) -> Result<telegram::calls::BotCallbackResult, String> {
    state
        .press_bot_button(&account_id, &chat_id, message_id, &data)
        .await
}

#[tauri::command]
async fn bot_commands(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_id: i64,
) -> Result<Vec<telegram::calls::BotCommandView>, String> {
    state.bot_commands(&account_id, user_id).await
}

#[tauri::command]
async fn welcome_messages(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<Vec<telegram::calls::WelcomeMessageView>, String> {
    state.welcome_messages(&account_id, &chat_id).await
}

#[tauri::command]
async fn get_pinned_message(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<Option<telegram::cache::ConversationMessage>, ApiError> {
    state.get_pinned_message(&account_id, &chat_id, &app).await
}

#[tauri::command]
async fn set_message_pinned(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    pinned: bool,
) -> Result<(), ApiError> {
    state
        .set_message_pinned(&account_id, &chat_id, message_id, pinned, &app)
        .await
}

#[tauri::command]
async fn list_drafts(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<telegram::messaging::ChatDraft>, ApiError> {
    state.list_drafts(&account_id).await
}

#[tauri::command]
async fn save_draft(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    text: String,
    reply_to_id: Option<i32>,
) -> Result<Option<telegram::messaging::ChatDraft>, ApiError> {
    state
        .save_draft(&account_id, &chat_id, &text, reply_to_id)
        .await
}

#[tauri::command]
async fn delete_draft(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<(), ApiError> {
    state.delete_draft(&account_id, &chat_id).await
}

#[tauri::command]
async fn search_messages(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: Option<String>,
    query: String,
    limit: u16,
) -> Result<Vec<telegram::search::SearchHit>, ApiError> {
    state
        .search_messages(&account_id, chat_id.as_deref(), &query, limit, &app)
        .await
}

#[tauri::command]
async fn get_message_context(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    limit: u16,
) -> Result<Vec<telegram::cache::ConversationMessage>, ApiError> {
    state
        .get_message_context(&account_id, &chat_id, message_id, limit, &app)
        .await
}

#[tauri::command]
async fn list_pinned_messages(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<Vec<telegram::cache::ConversationMessage>, ApiError> {
    state
        .list_pinned_messages(&account_id, &chat_id, &app)
        .await
}

#[tauri::command]
async fn resolve_message_link(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    link: String,
) -> Result<telegram::search::ResolvedMessageLink, ApiError> {
    state.resolve_message_link(&account_id, &link, &app).await
}

#[tauri::command]
async fn set_message_reaction(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    emoji: String,
    active: bool,
) -> Result<telegram::cache::ConversationMessage, ApiError> {
    state
        .set_message_reaction(&account_id, &chat_id, message_id, &emoji, active, &app)
        .await
}

#[tauri::command]
async fn send_poll(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    question: String,
    options: Vec<String>,
    anonymous: bool,
    multiple: bool,
    correct: Option<Vec<u32>>,
    explanation: Option<String>,
) -> Result<telegram::cache::ConversationMessage, ApiError> {
    state
        .send_poll(
            &account_id,
            &chat_id,
            &question,
            options,
            anonymous,
            multiple,
            correct,
            explanation,
            &app,
        )
        .await
}

#[tauri::command]
async fn vote_poll(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    options: Vec<u32>,
) -> Result<telegram::polls::PollView, ApiError> {
    state
        .vote_poll(&account_id, &chat_id, message_id, options, &app)
        .await
}

#[tauri::command]
async fn get_poll(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
) -> Result<telegram::polls::PollView, ApiError> {
    state
        .get_poll(&account_id, &chat_id, message_id, &app)
        .await
}

#[tauri::command]
async fn list_outbox(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<OutboxItem>, String> {
    state.list_outbox(&account_id).await
}

#[tauri::command]
async fn retry_outbox(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    client_id: String,
) -> Result<OutboxItem, String> {
    state.retry_outbox(&account_id, &client_id, &app).await
}

#[tauri::command]
async fn cancel_outbox(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    client_id: String,
) -> Result<OutboxItem, String> {
    state.cancel_outbox(&account_id, &client_id, &app).await
}

#[tauri::command]
async fn get_local_data_settings(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<LocalDataSettings, String> {
    state.get_local_data_settings(&account_id).await
}

#[tauri::command]
async fn set_local_data_retention(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    retention: RetentionPolicy,
) -> Result<LocalDataSettings, String> {
    state
        .set_local_data_retention(&account_id, retention, &app)
        .await
}

#[tauri::command]
async fn clear_cached_history(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<LocalDataClearResult, String> {
    state.clear_cached_history(&account_id, &app).await
}

#[tauri::command]
async fn get_privacy_setting(
    state: State<'_, PersistenceState>,
    key: String,
) -> Result<Option<String>, String> {
    state.get_privacy_setting(&key).await
}

#[tauri::command]
async fn set_privacy_setting(
    state: State<'_, PersistenceState>,
    key: String,
    value: String,
) -> Result<(), String> {
    state.set_privacy_setting(&key, &value).await
}

#[tauri::command]
async fn create_category(state: State<'_, PersistenceState>, name: String) -> Result<i64, String> {
    state.create_category(&name).await
}

#[tauri::command]
async fn list_categories(state: State<'_, PersistenceState>) -> Result<Vec<CategoryInfo>, String> {
    state.list_categories().await
}

#[tauri::command]
async fn delete_category(state: State<'_, PersistenceState>, id: i64) -> Result<(), String> {
    state.delete_category(id).await
}

#[tauri::command]
async fn assign_chat_to_category(
    state: State<'_, PersistenceState>,
    chat_id: i64,
    category_id: i64,
) -> Result<(), String> {
    state.assign_chat_to_category(chat_id, category_id).await
}

#[tauri::command]
async fn remove_chat_from_category(
    state: State<'_, PersistenceState>,
    chat_id: i64,
    category_id: i64,
) -> Result<(), String> {
    state.remove_chat_from_category(chat_id, category_id).await
}

#[tauri::command]
async fn get_chats_for_category(
    state: State<'_, PersistenceState>,
    category_id: i64,
) -> Result<Vec<i64>, String> {
    state.get_chats_for_category(category_id).await
}

#[tauri::command]
async fn get_current_account_id(state: State<'_, Arc<TelegramState>>) -> Result<String, ApiError> {
    state.get_current_account_id().await
}

#[tauri::command]
async fn get_conversation_bootstrap(
    state: State<'_, Arc<TelegramState>>,
) -> Result<Option<CachedAccount>, String> {
    state.get_conversation_bootstrap().await
}

#[tauri::command]
async fn get_messages(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    before_id: Option<i32>,
) -> Result<MessagePage, String> {
    state.get_messages(&account_id, &chat_id, before_id).await
}

#[tauri::command]
async fn refresh_chats(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<ConversationChat>, ApiError> {
    state.refresh_chats(&account_id, &app).await
}

#[tauri::command]
async fn refresh_messages(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    before_id: Option<i32>,
) -> Result<MessagePage, ApiError> {
    state
        .refresh_messages(&account_id, &chat_id, before_id, &app)
        .await
}

#[tauri::command]
async fn mark_chat_read(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    max_id: i32,
) -> Result<(), ApiError> {
    state
        .mark_chat_read(&account_id, &chat_id, max_id, &app)
        .await
}

#[tauri::command]
async fn forward_without_author(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    from_chat_id: String,
    message_id: i32,
    to_chat_id: String,
) -> Result<i32, String> {
    let id = state
        .forward_without_author(&account_id, &from_chat_id, message_id, &to_chat_id)
        .await?;
    state
        .inner()
        .refresh_forwarded(app, account_id, to_chat_id, id);
    Ok(id)
}

#[tauri::command]
async fn save_document_original(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    save_dir: String,
) -> Result<String, String> {
    state
        .save_document_original(&account_id, &chat_id, message_id, &save_dir)
        .await
}

#[tauri::command]
async fn start_document_download(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    message_id: i32,
    save_dir: String,
) -> Result<telegram::downloads::DownloadItem, String> {
    state
        .start_document_download(&account_id, &chat_id, message_id, &save_dir, &app)
        .await
}

#[tauri::command]
async fn list_downloads(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<telegram::downloads::DownloadItem>, String> {
    state.list_downloads(&account_id).await
}

#[tauri::command]
async fn cancel_download(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    download_id: String,
) -> Result<telegram::downloads::DownloadItem, String> {
    state.cancel_download(&account_id, &download_id, &app).await
}

#[tauri::command]
async fn retry_download(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    download_id: String,
) -> Result<telegram::downloads::DownloadItem, String> {
    state.retry_download(&account_id, &download_id, &app).await
}

#[tauri::command]
async fn pause_download(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    download_id: String,
) -> Result<telegram::downloads::DownloadItem, String> {
    state.pause_download(&account_id, &download_id, &app).await
}

#[tauri::command]
async fn get_telegram_folders(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<telegram::folders::FolderInfo>, String> {
    state.get_telegram_folders(&account_id).await
}

#[tauri::command]
async fn init_updates(
    app: tauri::AppHandle,
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<(), String> {
    state.inner().init_updates(&account_id, app).await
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

fn main() {
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let config_dir = app.path().app_config_dir()?;
            let data_dir = app.path().app_local_data_dir()?;
            let storage =
                tauri::async_runtime::block_on(local_data::legacy::open(&config_dir, &data_dir))
                    .inspect_err(|error| local_data::show_startup_error(&error.to_string()))?;
            tauri::async_runtime::block_on(local_data::retention::prune_startup(
                &storage.pool,
                local_data::now(),
            ))
            .map_err(std::io::Error::other)?;
            let pool = storage.pool.clone();
            if let Err(error) =
                tauri::async_runtime::block_on(telegram::downloads::cleanup_startup(&pool))
            {
                eprintln!("[downloads] startup cleanup: {error}");
            }
            tauri::async_runtime::block_on(
                local_data::session_storage::SqliteSessionStorage::clear_pending(&pool),
            )
            .map_err(std::io::Error::other)?;
            let app_lock = tauri::async_runtime::block_on(local_data::app_lock::AppLockState::new(
                pool.clone(),
            ))
            .map_err(std::io::Error::other)?;
            app.manage(app_lock);
            let appearance = local_data::appearance::AppearanceState::new(pool.clone());
            match tauri::async_runtime::block_on(appearance.get()) {
                Ok(settings) => {
                    if let Err(error) = local_data::appearance_icons::apply(app.handle(), &settings.icon_pack) {
                        eprintln!("[appearance] startup icon: {error}");
                    }
                }
                Err(error) => {
                    eprintln!("[appearance] startup settings: {error}");
                    if let Err(error) = local_data::appearance_icons::apply(app.handle(), "classic") {
                        eprintln!("[appearance] default startup icon: {error}");
                    }
                }
            }
            app.manage(appearance);
            app.manage(storage);
            app.manage(PersistenceState::new(pool.clone()));
            let telegram = Arc::new(TelegramState::new(Ok(data_dir), pool));
            let startup = telegram.clone();
            let handle = app.handle().clone();
            tauri::async_runtime::block_on(telegram.media_startup_cleanup())
                .map_err(std::io::Error::other)?;
            app.manage(telegram);
            tauri::async_runtime::spawn(async move {
                if let Err(error) = startup.start_all_accounts(&handle).await {
                    eprintln!("[telegram] saved-account startup: {error}");
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                window.state::<Arc<TelegramState>>().stop_updates();
            }
        })
        .invoke_handler(tauri::generate_handler![
            login,
            begin_add_account,
            cancel_add_account,
            list_accounts,
            get_two_factor_status,
            enable_two_factor,
            change_two_factor,
            disable_two_factor,
            confirm_two_factor_email,
            list_active_sessions,
            terminate_active_session,
            terminate_other_sessions,
            start_qr_login,
            cancel_qr_login,
            switch_account,
            logout,
            get_chats,
            set_chat_pinned,
            set_chat_muted,
            set_chat_archived,
            set_chat_favorite,
            mark_chat_unread,
            refresh_chat_notifications,
            list_chat_categories,
            create_chat_category,
            delete_chat_category,
            assign_chat_category,
            send_message,
            edit_message,
            delete_message,
            get_pinned_message,
            set_message_pinned,
            list_drafts,
            save_draft,
            delete_draft,
            search_messages,
            get_message_context,
            list_pinned_messages,
            resolve_message_link,
            set_message_reaction,
            send_poll,
            vote_poll,
            get_poll,
            list_outbox,
            retry_outbox,
            cancel_outbox,
            get_current_account_id,
            get_conversation_bootstrap,
            refresh_chats,
            refresh_messages,
            mark_chat_read,
            get_messages,
            forward_without_author,
            save_document_original,
            start_document_download,
            list_downloads,
            cancel_download,
            retry_download,
            pause_download,
            telegram::media_store::stage_media,
            telegram::media_store::stage_media_bytes,
            telegram::media_store::begin_media_stage,
            telegram::media_store::append_media_stage_chunk,
            telegram::media_store::finish_media_stage,
            telegram::media_store::cancel_media_stage,
            telegram::media_store::read_media_chunk,
            telegram::media_store::get_media_settings,
            telegram::media_store::set_media_settings,
            telegram::media_store::media_cache_usage,
            telegram::media_store::clear_media_cache,
            telegram::media_store::set_chat_wallpaper,
            telegram::media_store::get_chat_wallpaper,
            telegram::uploads::queue_media,
            telegram::media_library::get_message_media,
            telegram::media_library::cache_message_media,
            telegram::media_library::get_media_gallery,
            telegram::media_library::list_sticker_packs,
            telegram::media_library::search_media_catalog,
            telegram::media_library::cache_catalog_media,
            telegram::media_library::stage_catalog_media,
            telegram::media_library::set_media_favorite,
            telegram::social::create_group,
            telegram::social::create_channel,
            telegram::social::join_chat,
            telegram::social::leave_chat,
            telegram::social::get_chat_details,
            telegram::social::set_chat_title,
            telegram::social::set_chat_description,
            telegram::social::set_chat_username,
            telegram::social::set_chat_slow_mode,
            telegram::social::set_chat_permissions,
            telegram::social::list_members,
            telegram::social::list_administrators,
            telegram::social::add_members,
            telegram::social::remove_member,
            telegram::social::promote_member,
            telegram::social::demote_member,
            telegram::social::restrict_member,
            telegram::social::ban_member,
            telegram::social::unban_member,
            telegram::social::get_primary_invite_link,
            telegram::social::get_invite_qr,
            telegram::social::list_invite_links,
            telegram::social::create_invite_link,
            telegram::social::revoke_invite_link,
            telegram::social::list_join_requests,
            telegram::social::approve_join_request,
            telegram::social::approve_all_join_requests,
            telegram::social::decline_join_request,
            telegram::social::decline_all_join_requests,
            telegram::social::list_forum_topics,
            telegram::social::create_forum_topic,
            telegram::social::edit_forum_topic,
            telegram::social::delete_forum_topic,
            telegram::contacts::get_user_profile,
            telegram::contacts::get_chat_profile,
            telegram::contacts::get_my_profile,
            telegram::contacts::update_my_profile,
            telegram::contacts::set_my_username,
            telegram::contacts::check_username,
            telegram::contacts::resolve_username,
            telegram::contacts::list_contacts,
            telegram::contacts::search_contacts,
            telegram::contacts::add_contact,
            telegram::contacts::delete_contacts,
            telegram::contacts::import_phone_contacts,
            telegram::contacts::list_blocked,
            telegram::contacts::block_user,
            telegram::contacts::unblock_user,
            telegram::contacts::report_user,
            telegram::contacts::report_chat,
            telegram::privacy::get_account_privacy_setting,
            telegram::privacy::get_all_account_privacy_settings,
            telegram::privacy::set_account_privacy_setting,
            telegram::privacy::get_ghost_settings,
            telegram::privacy::set_ghost_settings,
            telegram::privacy::get_proxy_settings,
            telegram::privacy::set_proxy_settings,
            telegram::privacy::get_proxy_status,
            telegram::privacy::get_connection_diagnostics,
            local_data::appearance::get_appearance_settings,
            local_data::appearance::set_appearance_settings,
            local_data::appearance::export_appearance_settings,
            local_data::appearance::import_appearance_settings,
            local_data::appearance::export_theme_link,
            local_data::appearance::import_theme_link,
            local_data::appearance::set_app_icon,
            local_data::appearance::update_app_shortcut,
            get_call_state,
            start_call,
            answer_call,
            end_call,
            set_call_muted,
            translate_message,
            transcribe_audio,
            add_poll_option,
            stop_poll,
            press_bot_button,
            bot_commands,
            welcome_messages,
            local_data::app_lock::get_app_lock_status,
            local_data::app_lock::set_app_lock,
            local_data::app_lock::disable_app_lock,
            local_data::app_lock::unlock_app,
            local_data::app_lock::lock_app,
            get_telegram_folders,
            init_updates,
            get_local_data_settings,
            set_local_data_retention,
            clear_cached_history,
            get_privacy_setting,
            set_privacy_setting,
            create_category,
            list_categories,
            delete_category,
            assign_chat_to_category,
            remove_chat_from_category,
            get_chats_for_category
        ])
        .run(tauri::generate_context!());

    if result.is_err() {
        eprintln!("RustGram could not start its desktop window.");
        std::process::exit(1);
    }
}
