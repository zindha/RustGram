use std::sync::Arc;

use native_host::State;
use serde::{Deserialize, Serialize};
use vaegram::{
    enums::ReportReason,
    types::{Chat, InputPhoneContact, User},
    Client,
};

use super::{
    map_error,
    media_store::MediaAsset,
    social::{map_user, ManagedUser},
    TelegramState,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedProfile {
    pub user: ManagedUser,
    pub bio: Option<String>,
    pub common_chats_count: Option<i64>,
    pub photo: Option<MediaAsset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportContact {
    pub phone: String,
    pub first_name: String,
    pub last_name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedPage {
    pub items: Vec<ManagedUser>,
    pub next_offset: i64,
    pub has_more: bool,
}

fn sdk_error(error: vaegram::Error) -> String {
    map_error(&error).message.to_owned()
}

async fn account_client(state: &TelegramState, account: &str) -> Result<Client, String> {
    state
        .require_cached_account(account)
        .await
        .map_err(|_| "Sign in to that saved account before managing contacts.".to_owned())?;
    state
        .sync_client(account)
        .await
        .map_err(|error| error.message.to_owned())
}

fn decimal_id(value: &str) -> Result<i64, String> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Enter a valid Telegram identifier.".into());
    }
    value
        .parse::<i64>()
        .ok()
        .filter(|id| *id != 0 && *id != i64::MIN)
        .ok_or_else(|| "Enter a valid Telegram identifier.".into())
}

fn user_id(value: &str) -> Result<i64, String> {
    decimal_id(value).and_then(|id| {
        if id > 0 {
            Ok(id)
        } else {
            Err("Choose a Telegram user.".into())
        }
    })
}

fn validate_username(value: &str) -> Result<&str, String> {
    let name = value.strip_prefix('@').unwrap_or(value);
    if !(5..=32).contains(&name.len())
        || !name.as_bytes()[0].is_ascii_alphabetic()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("Usernames must have 5–32 ASCII letters, digits or underscores and start with a letter.".into());
    }
    Ok(name)
}

fn validate_phone(phone: &str) -> Result<(), String> {
    let Some(digits) = phone.strip_prefix('+') else {
        return Err("Use an E.164 phone number beginning with + and a country code.".into());
    };
    if !(2..=15).contains(&digits.len())
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Use an E.164 phone number beginning with + and a country code.".into());
    }
    Ok(())
}

fn validate_name(name: &str, required: bool) -> Result<(), String> {
    if (required && name.trim().is_empty())
        || name.chars().any(char::is_control)
        || name.chars().take(65).count() > 64
    {
        return Err("Names must contain at most 64 characters without control characters; a first name is required.".into());
    }
    Ok(())
}

fn validate_page(offset: i64, limit: i64) -> Result<(i32, usize), String> {
    if !(0..=i32::MAX as i64 - 201).contains(&offset) || !(1..=200).contains(&limit) {
        return Err("Use a nonnegative offset and a limit between 1 and 200.".into());
    }
    Ok((offset as i32, limit as usize))
}

fn parse_reason(reason: &str) -> Result<ReportReason, String> {
    match reason {
        "spam" => Ok(ReportReason::Spam),
        "violence" => Ok(ReportReason::Violence),
        "pornography" => Ok(ReportReason::Pornography),
        "child_abuse" => Ok(ReportReason::ChildAbuse),
        "other" => Ok(ReportReason::Other),
        _ => Err("Choose a supported report reason.".into()),
    }
}

fn account_photo(account: &str, photo: Option<MediaAsset>) -> Option<MediaAsset> {
    photo.filter(|asset| asset.account_id == account)
}

fn profile_dto(
    mut user: ManagedUser,
    bio: Option<String>,
    common_chats_count: Option<i64>,
    blocked: Option<bool>,
    photo: Option<MediaAsset>,
) -> ManagedProfile {
    if let Some(blocked) = blocked {
        user.is_blocked = blocked;
    }
    ManagedProfile {
        user,
        bio,
        common_chats_count,
        photo,
    }
}

// File ids never enter through IPC: obtain them from this account's freshly fetched SDK objects.
async fn import_photo(
    state: &TelegramState,
    account: &str,
    client: &Client,
    file_id: Option<String>,
) -> Option<MediaAsset> {
    let file_id = file_id?;
    const CAP: u64 = 8 * 1024 * 1024;
    let (sender, receiver) = tokio::sync::mpsc::channel(2);
    let producer = async {
        let mut stream = client
            .download_media(file_id.as_str())
            .limit(CAP + 1)
            .stream();
        let mut received = 0u64;
        loop {
            match stream.next().await {
                Ok(Some(chunk)) => {
                    received = received.saturating_add(chunk.len() as u64);
                    if received > CAP {
                        let _ = sender
                            .send(Err("Profile photo exceeds the download limit.".into()))
                            .await;
                        break;
                    }
                    if sender.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    let _ = sender
                        .send(Err("Telegram profile photo could not be downloaded.".into()))
                        .await;
                    break;
                }
            }
        }
        drop(sender);
    };
    let importer =
        state.media_import_stream(account, "profile.jpg", "image/jpeg", "photo", receiver);
    tokio::pin!(producer, importer);
    let result = tokio::select! {
        result = &mut importer => result,
        _ = &mut producer => importer.await,
    };
    account_photo(account, result.ok())
}

async fn full_profile(
    state: &TelegramState,
    account: &str,
    client: &Client,
    chat: Chat,
) -> Result<ManagedProfile, String> {
    if chat.id <= 0 {
        return Err("Use chat details for a group or channel profile.".into());
    }
    let user = client
        .get_users([chat.id])
        .await
        .map_err(sdk_error)?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| "Telegram did not return that user profile.".to_owned())?;
    let photo = import_photo(
        state,
        account,
        client,
        chat.photo.as_ref().map(|photo| photo.big_file_id()),
    )
    .await;
    let common = chat
        .full_info
        .as_ref()
        .and_then(|info| info.common_chats_count)
        .map(i64::from);
    let blocked = chat.full_info.as_ref().map(|info| info.is_blocked);
    Ok(profile_dto(
        map_user(&user),
        chat.bio,
        common,
        blocked,
        photo,
    ))
}

fn user_profiles(users: Vec<User>) -> Vec<ManagedProfile> {
    // Lists expose `hasPhoto`; encrypted photo bytes are fetched only when a
    // profile is opened, avoiding automatic bulk downloads/flood limits.
    users
        .into_iter()
        .map(|user| profile_dto(map_user(&user), None, None, None, None))
        .collect()
}

#[native_host::command]
pub async fn get_user_profile(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_id: String,
) -> Result<ManagedProfile, String> {
    let id = self::user_id(&user_id)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(id).await.map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn get_chat_profile(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
) -> Result<ManagedProfile, String> {
    let id = decimal_id(&chat_id)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(id).await.map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn get_my_profile(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<ManagedProfile, String> {
    let client = account_client(&state, &account_id).await?;
    let me = client.get_me().await.map_err(sdk_error)?;
    let chat = client.get_chat(me.id).await.map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn update_my_profile(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    first_name: Option<String>,
    last_name: Option<String>,
    bio: Option<String>,
) -> Result<ManagedProfile, String> {
    if first_name.is_none() && last_name.is_none() && bio.is_none() {
        return Err("Choose a profile field to update.".into());
    }
    if let Some(name) = &first_name {
        validate_name(name, true)?;
    }
    if let Some(name) = &last_name {
        validate_name(name, false)?;
    }
    if bio
        .as_ref()
        .is_some_and(|bio| bio.chars().take(141).count() > 140 || bio.contains('\0'))
    {
        return Err(
            "A biography may contain at most 140 characters and no null characters.".into(),
        );
    }
    let client = account_client(&state, &account_id).await?;
    let mut request = client.update_profile();
    if let Some(name) = first_name {
        request = request.first_name(name);
    }
    if let Some(name) = last_name {
        request = request.last_name(name);
    }
    if let Some(bio) = bio {
        request = request.bio(bio);
    }
    let me = request.await.map_err(sdk_error)?;
    let chat = client.get_chat(me.id).await.map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn set_my_photo(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    path: String,
) -> Result<ManagedProfile, String> {
    let client = account_client(&state, &account_id).await?;
    client
        .set_profile_photo(std::path::Path::new(&path))
        .await
        .map_err(sdk_error)?;
    let me = client.get_me().await.map_err(sdk_error)?;
    let chat = client.get_chat(me.id).await.map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn remove_my_photo(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<ManagedProfile, String> {
    let client = account_client(&state, &account_id).await?;
    client.remove_profile_photo().await.map_err(sdk_error)?;
    let me = client.get_me().await.map_err(sdk_error)?;
    let chat = client.get_chat(me.id).await.map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn set_my_username(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    username: Option<String>,
) -> Result<ManagedProfile, String> {
    let name = username
        .as_deref()
        .map(validate_username)
        .transpose()?
        .unwrap_or("");
    let client = account_client(&state, &account_id).await?;
    let me = client.set_username(name).await.map_err(sdk_error)?;
    let chat = client.get_chat(me.id).await.map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn check_username(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    username: String,
) -> Result<bool, String> {
    let name = validate_username(&username)?;
    let client = account_client(&state, &account_id).await?;
    client.check_username("me", name).await.map_err(sdk_error)
}

#[native_host::command]
pub async fn resolve_username(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    username: String,
) -> Result<ManagedProfile, String> {
    let name = validate_username(&username)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client
        .get_chat(format!("@{name}"))
        .await
        .map_err(sdk_error)?;
    full_profile(&state, &account_id, &client, chat).await
}

#[native_host::command]
pub async fn list_contacts(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
) -> Result<Vec<ManagedProfile>, String> {
    let client = account_client(&state, &account_id).await?;
    let users = client.get_contacts().await.map_err(sdk_error)?;
    Ok(user_profiles(users))
}

#[native_host::command]
pub async fn search_contacts(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    query: String,
) -> Result<Vec<ManagedProfile>, String> {
    if query.trim().is_empty()
        || query.chars().take(257).count() > 256
        || query.chars().any(char::is_control)
    {
        return Err(
            "Enter a contact search of 1–256 characters without control characters.".into(),
        );
    }
    let client = account_client(&state, &account_id).await?;
    let found = client
        .search_contacts(&query, 100)
        .await
        .map_err(sdk_error)?;
    let ids: Vec<i64> = found
        .my_results
        .into_iter()
        .filter(|chat| chat.id > 0)
        .map(|chat| chat.id)
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let users = client
        .get_users(ids)
        .await
        .map_err(sdk_error)?
        .into_iter()
        .flatten()
        .filter(|user| user.is_contact)
        .collect();
    Ok(user_profiles(users))
}

#[native_host::command]
pub async fn add_contact(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_id: String,
    first_name: String,
    last_name: String,
    phone: Option<String>,
    share_phone: bool,
) -> Result<(), String> {
    let id = self::user_id(&user_id)?;
    validate_name(&first_name, true)?;
    validate_name(&last_name, false)?;
    if let Some(phone) = &phone {
        validate_phone(phone)?;
    }
    let client = account_client(&state, &account_id).await?;
    let mut request = client.add_contact(id, first_name).last_name(last_name);
    if let Some(phone) = phone {
        request = request.phone_number(phone);
    }
    if share_phone {
        request = request.share_phone_number();
    }
    request.await.map_err(sdk_error)
}

#[native_host::command]
pub async fn delete_contacts(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_ids: Vec<String>,
) -> Result<(), String> {
    if user_ids.is_empty() || user_ids.len() > 1000 {
        return Err("Choose between 1 and 1000 contacts.".into());
    }
    let ids = user_ids
        .iter()
        .map(|id| user_id(id))
        .collect::<Result<Vec<_>, _>>()?;
    let client = account_client(&state, &account_id).await?;
    client.delete_contacts(ids).await.map_err(sdk_error)
}

// The caller supplies the entire explicit import; no OS address book is read.
#[native_host::command]
pub async fn import_phone_contacts(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    contacts: Vec<ImportContact>,
) -> Result<Vec<ManagedProfile>, String> {
    if contacts.is_empty() || contacts.len() > 1000 {
        return Err("Import between 1 and 1000 explicitly selected contacts.".into());
    }
    let mut input = Vec::with_capacity(contacts.len());
    for contact in contacts {
        validate_phone(&contact.phone)?;
        validate_name(&contact.first_name, true)?;
        validate_name(&contact.last_name, false)?;
        input.push(
            InputPhoneContact::new(contact.phone, contact.first_name).last_name(contact.last_name),
        );
    }
    let client = account_client(&state, &account_id).await?;
    let users = client.import_contacts(&input).await.map_err(sdk_error)?;
    Ok(user_profiles(users))
}

#[native_host::command]
pub async fn list_blocked(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    offset: i64,
    limit: i64,
) -> Result<BlockedPage, String> {
    let (start, count) = validate_page(offset, limit)?;
    let client = account_client(&state, &account_id).await?;
    let chats = client
        .get_blocked_message_senders()
        .offset(start)
        .limit(count + 1)
        .await
        .map_err(sdk_error)?;
    let has_more = chats.len() > count;
    let consumed = chats.len().min(count);
    let ids: Vec<_> = chats
        .into_iter()
        .take(count)
        .filter(|chat| chat.id > 0)
        .map(|chat| chat.id)
        .collect();
    let mut items = Vec::with_capacity(ids.len());
    if !ids.is_empty() {
        for user in client
            .get_users(ids)
            .await
            .map_err(sdk_error)?
            .into_iter()
            .flatten()
        {
            let mut user = map_user(&user);
            user.is_blocked = true;
            items.push(user);
        }
    }
    Ok(BlockedPage {
        items,
        next_offset: offset + consumed as i64,
        has_more,
    })
}

#[native_host::command]
pub async fn block_user(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_id: String,
) -> Result<(), String> {
    let id = self::user_id(&user_id)?;
    let client = account_client(&state, &account_id).await?;
    client.block_user(id).await.map_err(sdk_error)
}

#[native_host::command]
pub async fn unblock_user(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_id: String,
) -> Result<(), String> {
    let id = self::user_id(&user_id)?;
    let client = account_client(&state, &account_id).await?;
    client.unblock_user(id).await.map_err(sdk_error)
}

async fn report(client: &Client, id: i64, reason: ReportReason) -> Result<(), String> {
    if reason == ReportReason::Spam {
        client.report_spam(id).await.map_err(sdk_error)
    } else {
        client.report_chat(id, reason, "").await.map_err(sdk_error)
    }
}

#[native_host::command]
pub async fn report_user(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    user_id: String,
    reason: String,
) -> Result<(), String> {
    let id = self::user_id(&user_id)?;
    let reason = parse_reason(&reason)?;
    let client = account_client(&state, &account_id).await?;
    report(&client, id, reason).await
}

#[native_host::command]
pub async fn report_chat(
    state: State<'_, Arc<TelegramState>>,
    account_id: String,
    chat_id: String,
    reason: String,
) -> Result<(), String> {
    let id = decimal_id(&chat_id)?;
    let reason = parse_reason(&reason)?;
    let client = account_client(&state, &account_id).await?;
    report(&client, id, reason).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames_reject_urls_unicode_and_invalid_boundaries() {
        assert_eq!(validate_username("@Alice_123").unwrap(), "Alice_123");
        for name in [
            "",
            "abcd",
            "1alice",
            "alice!",
            "álîce",
            "https://t.me/alice",
            "@@alice",
        ] {
            assert!(validate_username(name).is_err(), "{name}");
        }
        assert!(validate_username(&"a".repeat(33)).is_err());
    }

    #[test]
    fn phone_requires_international_e164_without_separators() {
        assert!(validate_phone("+14155552671").is_ok());
        assert!(validate_phone("+123456789012345").is_ok());
        for phone in [
            "",
            "14155552671",
            "+012345",
            "+1 4155552671",
            "+1-4155552671",
            "+１２３４５",
            "+1234567890123456",
        ] {
            assert!(validate_phone(phone).is_err(), "{phone}");
        }
    }

    #[test]
    fn report_reasons_are_explicit_not_a_fallback() {
        for (input, expected) in [
            ("spam", ReportReason::Spam),
            ("violence", ReportReason::Violence),
            ("pornography", ReportReason::Pornography),
            ("child_abuse", ReportReason::ChildAbuse),
            ("other", ReportReason::Other),
        ] {
            assert_eq!(parse_reason(input).unwrap(), expected);
        }
        assert!(parse_reason("unknown").is_err());
        assert!(parse_reason("SPAM").is_err());
    }

    fn user() -> ManagedUser {
        ManagedUser {
            id: "42".into(),
            display_name: "Alice Smith".into(),
            username: Some("alice".into()),
            phone: None,
            is_contact: true,
            is_mutual_contact: true,
            is_bot: false,
            is_premium: true,
            is_verified: true,
            is_deleted: false,
            is_blocked: false,
            has_photo: true,
        }
    }

    #[test]
    fn profile_mapping_preserves_text_when_photo_fails() {
        let profile = profile_dto(user(), Some("Biography".into()), Some(3), Some(true), None);
        let json = serde_json::to_value(profile).unwrap();
        assert_eq!(json["user"]["displayName"], "Alice Smith");
        assert_eq!(json["user"]["isBlocked"], true);
        assert_eq!(json["user"]["hasPhoto"], true);
        assert_eq!(json["bio"], "Biography");
        assert_eq!(json["commonChatsCount"], 3);
        assert!(json["photo"].is_null());
    }

    #[test]
    fn profile_rejects_photo_owned_by_another_account() {
        let photo = MediaAsset {
            id: "asset".into(),
            account_id: "2".into(),
            name: "profile.jpg".into(),
            mime_type: "image/jpeg".into(),
            kind: "photo".into(),
            size: 10,
            duration: 0.,
            width: 0,
            height: 0,
            protected: false,
        };
        assert!(account_photo("1", Some(photo.clone())).is_none());
        assert_eq!(account_photo("2", Some(photo)).unwrap().id, "asset");
    }

    #[test]
    fn ids_names_and_pages_reject_ambiguous_inputs() {
        for id in ["0", "-1", "+1", " 1", "1e3", "9223372036854775808"] {
            assert!(user_id(id).is_err());
        }
        assert_eq!(user_id("42").unwrap(), 42);
        assert!(validate_name("", true).is_err());
        assert!(validate_name("A\nB", true).is_err());
        assert!(validate_name("", false).is_ok());
        assert!(validate_page(-1, 50).is_err());
        assert!(validate_page(0, 0).is_err());
        assert!(validate_page(0, 201).is_err());
        assert!(validate_page(0, 200).is_ok());
    }
}
