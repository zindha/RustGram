use super::{map_error, TelegramState};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use vaegram::enums::{ChatMemberStatus, ChatMembersFilter, ChatType};
use vaegram::types::{
    Chat, ChatInviteLink, ChatMember, ChatPermissions, ChatPrivileges, ForumTopic, PeerRef, User,
};
use vaegram::{Client, Error};

type AccountState<'a> = native_host::State<'a, Arc<TelegramState>>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedUser {
    pub id: String,
    pub display_name: String,
    pub username: Option<String>,
    pub phone: Option<String>,
    pub is_contact: bool,
    pub is_mutual_contact: bool,
    pub is_bot: bool,
    pub is_premium: bool,
    pub is_verified: bool,
    pub is_deleted: bool,
    pub is_blocked: bool,
    pub has_photo: bool,
}

pub(crate) fn map_user(user: &User) -> ManagedUser {
    let mut display_name = user.first_name.clone();
    if let Some(last) = user.last_name.as_deref().filter(|v| !v.is_empty()) {
        if !display_name.is_empty() {
            display_name.push(' ');
        }
        display_name.push_str(last);
    }
    if display_name.is_empty() {
        display_name = if user.is_deleted {
            "Deleted account".into()
        } else {
            user.id.to_string()
        };
    }
    ManagedUser {
        id: user.id.to_string(),
        display_name,
        username: user.username.clone(),
        phone: user.phone_number.clone(),
        is_contact: user.is_contact,
        is_mutual_contact: user.is_mutual_contact,
        is_bot: user.is_bot,
        is_premium: user.is_premium,
        is_verified: user.is_verified,
        is_deleted: user.is_deleted,
        // A User does not carry full-profile block state. Profile commands fill this separately.
        is_blocked: false,
        has_photo: user.photo.is_some(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemberRights {
    pub send_messages: bool,
    pub send_audios: bool,
    pub send_documents: bool,
    pub send_photos: bool,
    pub send_videos: bool,
    pub send_video_notes: bool,
    pub send_voice_notes: bool,
    pub send_polls: bool,
    pub send_other: bool,
    pub add_web_page_previews: bool,
    pub react_to_messages: bool,
    pub change_info: bool,
    pub invite_users: bool,
    pub pin_messages: bool,
    pub manage_topics: bool,
}

impl From<ChatPermissions> for MemberRights {
    fn from(rights: ChatPermissions) -> Self {
        Self {
            send_messages: rights.can_send_messages,
            send_audios: rights.can_send_audios,
            send_documents: rights.can_send_documents,
            send_photos: rights.can_send_photos,
            send_videos: rights.can_send_videos,
            send_video_notes: rights.can_send_video_notes,
            send_voice_notes: rights.can_send_voice_notes,
            send_polls: rights.can_send_polls,
            send_other: rights.can_send_other_messages,
            add_web_page_previews: rights.can_add_web_page_previews,
            react_to_messages: rights.can_react_to_messages,
            change_info: rights.can_change_info,
            invite_users: rights.can_invite_users,
            pin_messages: rights.can_pin_messages,
            manage_topics: rights.can_manage_topics,
        }
    }
}

impl MemberRights {
    fn to_sdk(&self, can_edit_tag: bool) -> ChatPermissions {
        let mut rights = ChatPermissions::default();
        rights.can_send_messages = self.send_messages;
        rights.can_send_audios = self.send_audios;
        rights.can_send_documents = self.send_documents;
        rights.can_send_photos = self.send_photos;
        rights.can_send_videos = self.send_videos;
        rights.can_send_video_notes = self.send_video_notes;
        rights.can_send_voice_notes = self.send_voice_notes;
        rights.can_send_polls = self.send_polls;
        rights.can_send_other_messages = self.send_other;
        rights.can_add_web_page_previews = self.add_web_page_previews;
        rights.can_react_to_messages = self.react_to_messages;
        rights.can_change_info = self.change_info;
        rights.can_invite_users = self.invite_users;
        rights.can_pin_messages = self.pin_messages;
        rights.can_manage_topics = self.manage_topics;
        rights.can_edit_tag = can_edit_tag;
        rights
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminRights {
    pub anonymous: bool,
    pub manage_chat: bool,
    pub delete_messages: bool,
    pub manage_video_chats: bool,
    pub restrict_members: bool,
    pub promote_members: bool,
    pub change_info: bool,
    pub invite_users: bool,
    pub post_stories: bool,
    pub edit_stories: bool,
    pub delete_stories: bool,
    pub post_messages: bool,
    pub edit_messages: bool,
    pub pin_messages: bool,
    pub manage_topics: bool,
    pub manage_direct_messages: bool,
    pub manage_tags: bool,
    pub send_welcome_messages: bool,
}

impl From<ChatPrivileges> for AdminRights {
    fn from(rights: ChatPrivileges) -> Self {
        Self {
            anonymous: rights.is_anonymous,
            manage_chat: rights.can_manage_chat,
            delete_messages: rights.can_delete_messages,
            manage_video_chats: rights.can_manage_video_chats,
            restrict_members: rights.can_restrict_members,
            promote_members: rights.can_promote_members,
            change_info: rights.can_change_info,
            invite_users: rights.can_invite_users,
            post_stories: rights.can_post_stories,
            edit_stories: rights.can_edit_stories,
            delete_stories: rights.can_delete_stories,
            post_messages: rights.can_post_messages,
            edit_messages: rights.can_edit_messages,
            pin_messages: rights.can_pin_messages,
            manage_topics: rights.can_manage_topics,
            manage_direct_messages: rights.can_manage_direct_messages,
            manage_tags: rights.can_manage_tags,
            send_welcome_messages: rights.can_send_welcome_messages,
        }
    }
}

impl AdminRights {
    fn to_sdk(&self) -> ChatPrivileges {
        let mut rights = ChatPrivileges::default();
        rights.is_anonymous = self.anonymous;
        rights.can_manage_chat = self.manage_chat;
        rights.can_delete_messages = self.delete_messages;
        rights.can_manage_video_chats = self.manage_video_chats;
        rights.can_restrict_members = self.restrict_members;
        rights.can_promote_members = self.promote_members;
        rights.can_change_info = self.change_info;
        rights.can_invite_users = self.invite_users;
        rights.can_post_stories = self.post_stories;
        rights.can_edit_stories = self.edit_stories;
        rights.can_delete_stories = self.delete_stories;
        rights.can_post_messages = self.post_messages;
        rights.can_edit_messages = self.edit_messages;
        rights.can_pin_messages = self.pin_messages;
        rights.can_manage_topics = self.manage_topics;
        rights.can_manage_direct_messages = self.manage_direct_messages;
        rights.can_manage_tags = self.manage_tags;
        rights.can_send_welcome_messages = self.send_welcome_messages;
        rights
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedMember {
    pub user: ManagedUser,
    pub status: &'static str,
    pub is_member: bool,
    pub custom_title: Option<String>,
    pub joined_date: Option<i64>,
    pub until_date: Option<i64>,
    pub can_be_edited: bool,
    pub privileges: Option<AdminRights>,
    pub permissions: Option<MemberRights>,
}

fn member_status(status: ChatMemberStatus) -> &'static str {
    match status {
        ChatMemberStatus::Owner => "owner",
        ChatMemberStatus::Administrator => "administrator",
        ChatMemberStatus::Member => "member",
        ChatMemberStatus::Restricted => "restricted",
        ChatMemberStatus::Left => "left",
        ChatMemberStatus::Banned => "banned",
        _ => "left",
    }
}

fn map_member(member: ChatMember) -> ManagedMember {
    ManagedMember {
        user: map_user(&member.user),
        status: member_status(member.status),
        is_member: member.is_member,
        custom_title: member.custom_title,
        joined_date: member.joined_date.map(i64::from),
        until_date: member.until_date.map(i64::from),
        can_be_edited: member.can_be_edited,
        privileges: member.privileges.map(AdminRights::from),
        permissions: member.permissions.map(MemberRights::from),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedChat {
    pub account_id: String,
    pub id: String,
    pub kind: String,
    pub title: String,
    pub username: Option<String>,
    pub description: Option<String>,
    pub invite_link: Option<String>,
    pub members_count: Option<i64>,
    pub is_forum: bool,
    pub is_admin: bool,
    pub is_creator: bool,
    pub join_by_request: bool,
    pub slow_mode_seconds: i64,
    pub default_permissions: Option<MemberRights>,
    pub my_privileges: Option<AdminRights>,
}

pub(crate) fn map_chat(account_id: &str, chat: &Chat) -> ManagedChat {
    ManagedChat {
        account_id: account_id.into(),
        id: chat.id.to_string(),
        kind: match chat.kind {
            ChatType::Private => "private",
            ChatType::Bot => "bot",
            ChatType::Group => "group",
            ChatType::Supergroup => "supergroup",
            ChatType::Channel => "channel",
            _ => "private",
        }
        .into(),
        title: super::chat_title(chat).unwrap_or_else(|| chat.id.to_string()),
        username: chat.username.clone(),
        description: chat.description.clone(),
        invite_link: chat.invite_link.clone(),
        members_count: chat.members_count.map(i64::from),
        is_forum: chat.is_forum,
        is_admin: chat.is_admin,
        is_creator: chat.is_creator,
        join_by_request: chat.join_by_request,
        slow_mode_seconds: chat
            .full_info
            .as_ref()
            .and_then(|info| info.slow_mode_delay)
            .map(i64::from)
            .unwrap_or(0),
        default_permissions: chat.permissions.map(MemberRights::from),
        my_privileges: chat.privileges.map(AdminRights::from),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberPage {
    pub items: Vec<ManagedMember>,
    pub next_offset: i64,
    pub has_more: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedMember {
    pub id: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedInviteLink {
    pub link: String,
    pub name: Option<String>,
    pub creator: ManagedUser,
    pub created_at: i64,
    pub expire_at: Option<i64>,
    pub member_limit: Option<i64>,
    pub member_count: Option<i64>,
    pub pending_count: Option<i64>,
    pub request_approval: bool,
    pub is_primary: bool,
    pub is_revoked: bool,
}

fn map_invite(link: ChatInviteLink) -> ManagedInviteLink {
    ManagedInviteLink {
        link: link.invite_link,
        name: link.name,
        creator: map_user(&link.creator),
        created_at: i64::from(link.date),
        expire_at: link.expire_date.map(i64::from),
        member_limit: link.member_limit.map(i64::from),
        member_count: link.member_count.map(i64::from),
        pending_count: link.pending_join_request_count.map(i64::from),
        request_approval: link.creates_join_request,
        is_primary: link.is_primary,
        is_revoked: link.is_revoked,
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedJoinRequest {
    pub user: ManagedUser,
    pub created_at: i64,
    pub bio: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedTopic {
    pub id: i64,
    pub title: String,
    pub icon_color: i64,
    pub icon_emoji_id: Option<String>,
    pub created_at: i64,
    pub top_message_id: i64,
    pub unread_count: i64,
    pub is_closed: bool,
    pub is_pinned: bool,
    pub is_hidden: bool,
    pub is_mine: bool,
}

fn map_topic(topic: ForumTopic) -> ManagedTopic {
    ManagedTopic {
        id: i64::from(topic.id),
        title: topic.title,
        icon_color: i64::from(topic.icon_color),
        icon_emoji_id: topic.icon_emoji_id.map(|id| id.to_string()),
        created_at: i64::from(topic.date),
        top_message_id: i64::from(topic.top_message_id),
        unread_count: i64::from(topic.unread_messages_count),
        is_closed: topic.is_closed,
        is_pinned: topic.is_pinned,
        is_hidden: topic.is_hidden,
        is_mine: topic.is_mine,
    }
}

fn social_error(error: Error) -> String {
    if error.is("CHAT_ADMIN_REQUIRED")
        || error.is("RIGHT_FORBIDDEN")
        || error.is("CHAT_WRITE_FORBIDDEN")
    {
        return "Telegram denied this action. Refresh the chat and check your administrator permissions.".into();
    }
    if error.is("INVITE_REQUEST_SENT") {
        return "Your join request was submitted. Wait for administrator approval; do not submit it again.".into();
    }
    if matches!(&error, Error::GuardBotApprovalRequired { .. }) {
        return "This chat requires guard-bot approval. Complete the approval in an official Telegram app.".into();
    }
    if error.is("INVITE_HASH_EXPIRED") || error.is("INVITE_HASH_INVALID") {
        return "This invite link is invalid or expired. Ask an administrator for a new link."
            .into();
    }
    if error.is("USERNAME_INVALID")
        || error.is("USERNAME_OCCUPIED")
        || error.is("USERNAME_NOT_OCCUPIED")
    {
        return "Telegram did not accept this username. Check its spelling and availability."
            .into();
    }
    if error.is("USER_PRIVACY_RESTRICTED") || error.is("USER_NOT_MUTUAL_CONTACT") {
        return "This user's privacy settings prevent adding them. Share an invite link instead."
            .into();
    }
    if error.is("USER_NOT_PARTICIPANT") {
        return "This user is no longer a member. Refresh the member list.".into();
    }
    if matches!(&error, Error::InvalidArgument(_)) {
        return "This operation is not supported for this chat type. Use a supergroup or check the selected settings.".into();
    }
    map_error(&error).message.into()
}

fn mutation_error(error: Error) -> String {
    let mapped = map_error(&error);
    let message = social_error(error);
    if matches!(mapped.code, "timeout" | "connection_error")
        || (mapped.code == "telegram_error" && message == mapped.message)
    {
        "Telegram did not confirm the outcome. Refresh the chat and check its state before repeating this action.".into()
    } else {
        message
    }
}

async fn account_client(state: &TelegramState, account: &str) -> Result<Client, String> {
    parse_id(account, true)?;
    state
        .require_cached_account(account)
        .await
        .map_err(|_| "This account has no accessible saved session. Sign in again.".to_owned())?;
    state
        .sync_client(account)
        .await
        .map_err(|error| error.message.to_owned())
}

fn parse_id(value: &str, user: bool) -> Result<i64, String> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Enter a decimal Telegram id.".into());
    }
    let id = value
        .parse::<i64>()
        .map_err(|_| "Telegram id is outside the supported range.".to_owned())?;
    if id == 0 || id == i64::MIN || (user && id < 0) {
        return Err("Select a valid Telegram id for this operation.".into());
    }
    Ok(id)
}

fn validate_limit(limit: i64) -> Result<usize, String> {
    if !(1..=200).contains(&limit) {
        return Err("Limit must be between 1 and 200.".into());
    }
    Ok(limit as usize)
}

fn validate_offset(offset: i64) -> Result<i32, String> {
    if offset < 0 {
        return Err("Offset cannot be negative.".into());
    }
    i32::try_from(offset).map_err(|_| "Offset is outside the supported range.".into())
}

fn date(value: Option<i64>) -> Result<i32, String> {
    let value = value.unwrap_or(0);
    if value < 0 {
        return Err("Dates must be nonnegative Unix timestamps.".into());
    }
    i32::try_from(value).map_err(|_| "Date is outside the supported Telegram range.".into())
}

fn title_text(title: &str, max: usize) -> Result<(), String> {
    if title.trim().is_empty() || title.chars().count() > max {
        return Err("Enter a nonempty title within Telegram's length limit.".into());
    }
    Ok(())
}

fn user_ids(ids: &[String]) -> Result<Vec<i64>, String> {
    if ids.is_empty() || ids.len() > 200 {
        return Err("Select between 1 and 200 users.".into());
    }
    let mut parsed = Vec::with_capacity(ids.len());
    for id in ids {
        let id = parse_id(id, true)?;
        if !parsed.contains(&id) {
            parsed.push(id);
        }
    }
    Ok(parsed)
}

fn valid_username(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphabetic()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_join_target(target: &str) -> Result<PeerRef, String> {
    let invalid =
        || "Enter a public username or an official t.me / tg://join invite link.".to_owned();
    let value = target.trim();
    let invite = |hash: &str| {
        if hash.is_empty()
            || hash.len() > 256
            || !hash
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            Err(invalid())
        } else {
            Ok(PeerRef::Invite(hash.into()))
        }
    };
    if let Some(hash) = value.strip_prefix("tg://join?invite=") {
        return invite(hash);
    }
    let path = value
        .strip_prefix("https://t.me/")
        .or_else(|| value.strip_prefix("http://t.me/"))
        .or_else(|| value.strip_prefix("t.me/"));
    let value = path.unwrap_or(value).trim_end_matches('/');
    if let Some(hash) = value
        .strip_prefix('+')
        .or_else(|| value.strip_prefix("joinchat/"))
    {
        return invite(hash);
    }
    let username = value.strip_prefix('@').unwrap_or(value);
    if !valid_username(username) {
        return Err(invalid());
    }
    Ok(PeerRef::Username(username.into()))
}

fn member_filter(filter: &str) -> Result<ChatMembersFilter, String> {
    match filter {
        "all" => Ok(ChatMembersFilter::Search),
        "admins" => Ok(ChatMembersFilter::Administrators),
        "bots" => Ok(ChatMembersFilter::Bots),
        "restricted" => Ok(ChatMembersFilter::Restricted),
        "banned" => Ok(ChatMembersFilter::Banned),
        _ => Err("Unknown member filter.".into()),
    }
}

fn member_matches(member: &ChatMember, filter: &str, query: &str) -> bool {
    let selected = match filter {
        "admins" => matches!(
            member.status,
            ChatMemberStatus::Owner | ChatMemberStatus::Administrator
        ),
        "bots" => member.user.is_bot,
        "restricted" => member.status == ChatMemberStatus::Restricted,
        "banned" => member.status == ChatMemberStatus::Banned,
        _ => true,
    };
    selected
        && (query.is_empty()
            || member.user.first_name.to_lowercase().contains(query)
            || member
                .user
                .last_name
                .as_deref()
                .is_some_and(|name| name.to_lowercase().contains(query))
            || member
                .user
                .username
                .as_deref()
                .is_some_and(|name| name.to_lowercase().contains(query)))
}

#[native_host::command]
pub async fn create_group(
    state: AccountState<'_>,
    account_id: String,
    title: String,
    user_ids: Vec<String>,
) -> Result<ManagedChat, String> {
    title_text(&title, 128)?;
    let users = self::user_ids(&user_ids)?;
    let client = account_client(&state, &account_id).await?;
    let created = client
        .create_group(title, users)
        .await
        .map_err(mutation_error)?;
    if !created.failed_members.is_empty() {
        return Err("The group was created, but Telegram could not add every selected user. Refresh your chats and its member list; do not create the group again.".into());
    }
    Ok(map_chat(&account_id, &created.chat))
}

#[native_host::command]
pub async fn create_channel(
    state: AccountState<'_>,
    account_id: String,
    title: String,
    about: String,
    broadcast: bool,
) -> Result<ManagedChat, String> {
    title_text(&title, 128)?;
    if about.chars().count() > 255 {
        return Err("Descriptions must not exceed 255 characters.".into());
    }
    let client = account_client(&state, &account_id).await?;
    let chat = if broadcast {
        client.create_channel(title, about).await
    } else {
        client.create_supergroup(title, about).await
    }
    .map_err(mutation_error)?;
    Ok(map_chat(&account_id, &chat))
}

#[native_host::command]
pub async fn join_chat(
    state: AccountState<'_>,
    account_id: String,
    target: String,
) -> Result<ManagedChat, String> {
    let target = parse_join_target(&target)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.join_chat(target).await.map_err(mutation_error)?;
    Ok(map_chat(&account_id, &chat))
}

#[native_host::command]
pub async fn get_chat_details(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
) -> Result<ManagedChat, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(chat_id).await.map_err(social_error)?;
    Ok(map_chat(&account_id, &chat))
}

#[native_host::command]
pub async fn leave_chat(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    client.leave_chat(chat_id).await.map_err(mutation_error)
}

#[native_host::command]
pub async fn set_chat_title(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    title: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    title_text(&title, 128)?;
    let client = account_client(&state, &account_id).await?;
    client
        .set_chat_title(chat_id, title)
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn set_chat_description(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    description: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    if description.chars().count() > 255 {
        return Err("Descriptions must not exceed 255 characters.".into());
    }
    let client = account_client(&state, &account_id).await?;
    client
        .set_chat_description(chat_id, description)
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn set_chat_username(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    username: Option<String>,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    if username
        .as_deref()
        .is_some_and(|name| !valid_username(name))
    {
        return Err(
            "Enter a valid public username without @, or clear it to make the chat private.".into(),
        );
    }
    let client = account_client(&state, &account_id).await?;
    client
        .set_chat_username(chat_id, username.as_deref())
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn set_chat_slow_mode(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    seconds: i64,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    if ![0, 10, 30, 60, 300, 900, 3600].contains(&seconds) {
        return Err(
            "Choose a supported slow-mode delay: 0, 10, 30, 60, 300, 900 or 3600 seconds.".into(),
        );
    }
    let client = account_client(&state, &account_id).await?;
    client
        .set_slow_mode(chat_id, Some(seconds as i32))
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn set_chat_permissions(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    rights: MemberRights,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(chat_id).await.map_err(social_error)?;
    // Preserve the SDK's newer member-tag permission, which this frontend contract cannot edit.
    let edit_tag = chat.permissions.is_some_and(|p| p.can_edit_tag);
    client
        .set_chat_permissions(chat_id, rights.to_sdk(edit_tag))
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn list_members(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    query: String,
    filter: String,
    offset: i64,
    limit: i64,
) -> Result<MemberPage, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let limit = validate_limit(limit)?;
    let wire_offset = validate_offset(offset)?;
    let sdk_filter = member_filter(&filter)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(chat_id).await.map_err(social_error)?;
    let query_lower = query.to_lowercase();
    // Basic groups ignore both SDK filters and queries. Filter before slicing so offsets remain meaningful.
    if chat.kind == ChatType::Group {
        let members = client
            .get_chat_members(chat_id)
            .await
            .map_err(social_error)?;
        let mut items: Vec<_> = members
            .into_iter()
            .filter(|m| member_matches(m, &filter, &query_lower))
            .skip(wire_offset as usize)
            .take(limit + 1)
            .map(map_member)
            .collect();
        let has_more = items.len() > limit;
        items.truncate(limit);
        return Ok(MemberPage {
            next_offset: offset + items.len() as i64,
            items,
            has_more,
        });
    }
    // SDK ignores the query for admins and bots. Apply it locally and use the unfiltered server cursor.
    let local_query = matches!(
        sdk_filter,
        ChatMembersFilter::Administrators | ChatMembersFilter::Bots
    );
    let mut pager = client
        .get_chat_members(chat_id)
        .filter(sdk_filter)
        .query(query)
        .offset(wire_offset);
    let mut items = Vec::with_capacity(limit);
    let mut consumed = 0i64;
    let mut has_more = false;
    while let Some(member) = pager.next().await.map_err(social_error)? {
        if local_query && !member_matches(&member, &filter, &query_lower) {
            consumed += 1;
            continue;
        }
        if items.len() == limit {
            has_more = true;
            break;
        }
        consumed += 1;
        items.push(map_member(member));
    }
    Ok(MemberPage {
        items,
        next_offset: offset + consumed,
        has_more,
    })
}

#[native_host::command]
pub async fn list_administrators(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
) -> Result<Vec<ManagedMember>, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    Ok(client
        .get_chat_administrators(chat_id)
        .return_bots()
        .await
        .map_err(social_error)?
        .into_iter()
        .map(map_member)
        .collect())
}

#[native_host::command]
pub async fn add_members(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_ids: Vec<String>,
    forward_limit: i64,
) -> Result<Vec<FailedMember>, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let users = self::user_ids(&user_ids)?;
    if !(0..=100).contains(&forward_limit) {
        return Err("Forward limit must be between 0 and 100.".into());
    }
    let client = account_client(&state, &account_id).await?;
    let mut failed = Vec::new();
    // One SDK call per user retains honest per-user outcomes even when basic-group additions partially fail.
    for user in users {
        match client.add_chat_members(chat_id, [user], forward_limit as usize).await {
            Ok(missing) => failed.extend(missing.into_iter().map(|m| FailedMember {
                id: m.user_id.to_string(),
                message: if m.premium_would_allow_invite || m.premium_required_to_send_messages {
                    "Telegram requires Premium to invite this user. Share an invite link instead.".into()
                } else { "Telegram could not add this user. Check their privacy settings or share an invite link.".into() },
            })),
            Err(error) => failed.push(FailedMember { id: user.to_string(), message: mutation_error(error) }),
        }
    }
    Ok(failed)
}

#[native_host::command]
pub async fn remove_member(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    let client = account_client(&state, &account_id).await?;
    let member = client
        .get_chat_member(chat_id, user_id)
        .await
        .map_err(social_error)?;
    if !member.is_member {
        return Err("This user is not a current member. Use Unban to lift an existing ban.".into());
    }
    client.remove_chat_member(chat_id, user_id).await.map_err(|error| {
        let message = social_error(error);
        format!("Removal was not fully confirmed; the user may remain banned. Refresh their member status before taking another action. {message}")
    })
}

#[native_host::command]
pub async fn promote_member(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
    rights: AdminRights,
    title: Option<String>,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    if title.as_deref().is_some_and(|v| v.chars().count() > 16) {
        return Err("Administrator titles must not exceed 16 characters.".into());
    }
    let client = account_client(&state, &account_id).await?;
    let mut request = client.promote_chat_member(chat_id, user_id, rights.to_sdk());
    if let Some(title) = title {
        request = request.title(title);
    }
    request.await.map_err(mutation_error)
}

#[native_host::command]
pub async fn demote_member(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    let client = account_client(&state, &account_id).await?;
    client
        .promote_chat_member(chat_id, user_id, ChatPrivileges::default())
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn restrict_member(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
    rights: MemberRights,
    until_date: Option<i64>,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    let until_date = restriction_date(until_date)?;
    let client = account_client(&state, &account_id).await?;
    let member = client
        .get_chat_member(chat_id, user_id)
        .await
        .map_err(social_error)?;
    let edit_tag = match member.permissions {
        Some(permissions) => permissions.can_edit_tag,
        // An unrestricted member has no stored override. Preserve the chat's
        // default instead of silently revoking tag editing.
        None => client
            .get_chat(chat_id)
            .await
            .map_err(social_error)?
            .permissions
            .is_some_and(|permissions| permissions.can_edit_tag),
    };
    client
        .restrict_chat_member(chat_id, user_id, rights.to_sdk(edit_tag))
        .until_date(until_date)
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn ban_member(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
    until_date: Option<i64>,
    revoke_messages: bool,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    let until_date = restriction_date(until_date)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(chat_id).await.map_err(social_error)?;
    if chat.kind == ChatType::Group {
        return Err("Basic groups have no ban list. Remove the member instead, or use a supergroup to ban them.".into());
    }
    client
        .ban_chat_member(chat_id, user_id)
        .until_date(until_date)
        .await
        .map_err(mutation_error)?;
    if revoke_messages {
        client.delete_user_history(chat_id, user_id).await.map_err(|_| "The user was banned, but deletion of their messages was not confirmed. Refresh the chat before attempting deletion again.".to_owned())?;
    }
    Ok(())
}

#[native_host::command]
pub async fn unban_member(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    let client = account_client(&state, &account_id).await?;
    client
        .unban_chat_member(chat_id, user_id)
        .only_if_banned()
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn get_primary_invite_link(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
) -> Result<Option<String>, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    Ok(client
        .get_chat(chat_id)
        .await
        .map_err(social_error)?
        .invite_link)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteQr {
    pub link: String,
    pub svg: String,
}

#[native_host::command]
pub async fn get_invite_qr(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    link: Option<String>,
) -> Result<InviteQr, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(chat_id).await.map_err(social_error)?;
    let link = link
        .or(chat.invite_link)
        .ok_or_else(|| "This chat has no invite link yet. Create one first.".to_owned())?;
    if !link.starts_with("https://t.me/") && !link.starts_with("tg://") {
        return Err("Only Telegram invite links can be rendered as a QR code.".into());
    }
    let svg = super::security::qr_svg(&link)
        .map_err(|_| "The invite link could not be rendered as a QR code.".to_owned())?;
    Ok(InviteQr { link, svg })
}

#[native_host::command]
pub async fn list_invite_links(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
) -> Result<Vec<ManagedInviteLink>, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    let chat = client.get_chat(chat_id).await.map_err(social_error)?;
    // Owners can inspect every creator's links; other administrators can manage only their own.
    let admins = if chat.is_creator {
        client
            .get_chat_admins_with_invite_links(chat_id)
            .await
            .map_err(social_error)?
            .into_iter()
            .map(|entry| PeerRef::Id(entry.admin.id))
            .collect::<Vec<_>>()
    } else {
        vec![PeerRef::Me]
    };
    let mut links = Vec::new();
    for admin in admins {
        links.extend(
            client
                .get_chat_admin_invite_links(chat_id, admin.clone())
                .await
                .map_err(social_error)?,
        );
        links.extend(
            client
                .get_chat_admin_invite_links(chat_id, admin)
                .revoked()
                .await
                .map_err(social_error)?,
        );
    }
    Ok(links.into_iter().map(map_invite).collect())
}

#[native_host::command]
pub async fn create_invite_link(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    name: Option<String>,
    expire_date: Option<i64>,
    member_limit: Option<i64>,
    request_approval: bool,
) -> Result<ManagedInviteLink, String> {
    let chat_id = parse_id(&chat_id, false)?;
    if name.as_deref().is_some_and(|v| v.chars().count() > 32) {
        return Err("Invite names must not exceed 32 characters.".into());
    }
    let expiry = expire_date.map(|v| date(Some(v))).transpose()?;
    if let Some(expiry) = expiry {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| {
                "The system clock is invalid. Correct it before setting an expiry.".to_owned()
            })?
            .as_secs();
        if expiry as u64 <= now {
            return Err(
                "Invite expiry must be in the future, or leave it unset for no expiry.".into(),
            );
        }
    }
    if let Some(limit) = member_limit {
        if !(1..=99999).contains(&limit) {
            return Err("Invite member limit must be between 1 and 99999.".into());
        }
        if request_approval {
            return Err("Approval-required links cannot also have a member limit.".into());
        }
    }
    let client = account_client(&state, &account_id).await?;
    let mut request = client.create_chat_invite_link(chat_id);
    if let Some(name) = name {
        request = request.name(name);
    }
    if let Some(expiry) = expiry {
        request = request.expire_date(expiry);
    }
    if let Some(limit) = member_limit {
        request = request.member_limit(limit as usize);
    }
    if request_approval {
        request = request.creates_join_request();
    }
    let mut link = request.await.map_err(mutation_error)?;
    // The export response has only the creator id; fetch the actual creator rather than showing an empty name.
    link.creator = client.get_me().await.map_err(|_| "The invite was created, but its creator profile could not be loaded. Refresh the invite list; do not create it again.".to_owned())?;
    Ok(map_invite(link))
}

#[native_host::command]
pub async fn revoke_invite_link(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    link: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    if !matches!(parse_join_target(&link)?, PeerRef::Invite(_)) {
        return Err("Select a valid Telegram invite link to revoke.".into());
    }
    let client = account_client(&state, &account_id).await?;
    client
        .revoke_chat_invite_link(chat_id, link)
        .await
        .map_err(mutation_error)?;
    Ok(())
}

#[native_host::command]
pub async fn list_join_requests(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    query: String,
    limit: i64,
) -> Result<Vec<ManagedJoinRequest>, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let limit = validate_limit(limit)?;
    let client = account_client(&state, &account_id).await?;
    Ok(client
        .get_chat_join_requests(chat_id)
        .query(query)
        .limit(limit)
        .await
        .map_err(social_error)?
        .into_iter()
        .map(|request| ManagedJoinRequest {
            user: map_user(&request.user),
            created_at: i64::from(request.date),
            bio: request.bio,
        })
        .collect())
}

#[native_host::command]
pub async fn approve_join_request(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    let client = account_client(&state, &account_id).await?;
    client
        .approve_chat_join_request(chat_id, user_id)
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn decline_join_request(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    user_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let user_id = parse_id(&user_id, true)?;
    let client = account_client(&state, &account_id).await?;
    client
        .decline_chat_join_request(chat_id, user_id)
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn approve_all_join_requests(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    // One server-side bulk operation: never claim that individually retried requests all succeeded.
    client
        .approve_all_chat_join_requests(chat_id, None)
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn decline_all_join_requests(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let client = account_client(&state, &account_id).await?;
    // One server-side bulk operation: never claim that individually retried requests all succeeded.
    client
        .decline_all_chat_join_requests(chat_id, None)
        .await
        .map_err(mutation_error)
}

#[native_host::command]
pub async fn list_forum_topics(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    query: String,
    limit: i64,
) -> Result<Vec<ManagedTopic>, String> {
    let chat_id = parse_id(&chat_id, false)?;
    let limit = validate_limit(limit)?;
    let client = account_client(&state, &account_id).await?;
    // The SDK pager has no query setter. Scan lazily, retaining only matching topics up to the requested limit.
    let query = query.to_lowercase();
    let mut pager = client.get_forum_topics(chat_id);
    let mut topics = Vec::with_capacity(limit);
    while topics.len() < limit {
        let Some(topic) = pager.next().await.map_err(social_error)? else {
            break;
        };
        if query.is_empty() || topic.title.to_lowercase().contains(&query) {
            topics.push(map_topic(topic));
        }
    }
    Ok(topics)
}

#[native_host::command]
pub async fn create_forum_topic(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    title: String,
) -> Result<ManagedTopic, String> {
    let chat_id = parse_id(&chat_id, false)?;
    title_text(&title, 128)?;
    let client = account_client(&state, &account_id).await?;
    Ok(map_topic(
        client
            .create_forum_topic(chat_id, title)
            .await
            .map_err(mutation_error)?,
    ))
}

#[native_host::command]
pub async fn edit_forum_topic(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    topic_id: i64,
    title: Option<String>,
    closed: Option<bool>,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let topic_id = positive_topic_id(topic_id)?;
    if let Some(title) = title.as_deref() {
        title_text(title, 128)?;
    }
    if title.is_none() && closed.is_none() {
        return Err("Select a topic change to apply.".into());
    }
    let client = account_client(&state, &account_id).await?;
    // The typed edit builder's closed setter is private. A single raw request keeps rename/close atomic.
    let peer = client.resolve_peer(chat_id).await.map_err(social_error)?;
    client
        .invoke(&vaegram::raw::functions::messages::EditForumTopic {
            peer,
            topic_id,
            title,
            icon_emoji_id: None,
            closed,
            hidden: None,
        })
        .await
        .map_err(mutation_error)?;
    Ok(())
}

#[native_host::command]
pub async fn delete_forum_topic(
    state: AccountState<'_>,
    account_id: String,
    chat_id: String,
    topic_id: i64,
) -> Result<(), String> {
    let chat_id = parse_id(&chat_id, false)?;
    let topic_id = positive_topic_id(topic_id)?;
    if topic_id == 1 {
        return Err("The General topic cannot be deleted. Hide or close it instead.".into());
    }
    let client = account_client(&state, &account_id).await?;
    client
        .delete_forum_topic(chat_id, topic_id)
        .await
        .map_err(mutation_error)
}

fn restriction_date(value: Option<i64>) -> Result<i32, String> {
    let value = date(value)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| {
            "The system clock is invalid. Correct it before setting an expiry.".to_owned()
        })?
        .as_secs() as i64;
    validate_restriction_date(value, now)?;
    Ok(value)
}

fn validate_restriction_date(value: i32, now: i64) -> Result<(), String> {
    if value != 0 && !(30..=366 * 86400).contains(&(i64::from(value) - now)) {
        return Err("Choose an expiry between 30 seconds and 366 days from now, or no expiry for a permanent restriction.".into());
    }
    Ok(())
}

fn positive_topic_id(topic_id: i64) -> Result<i32, String> {
    if topic_id <= 0 {
        return Err("Select a valid forum topic.".into());
    }
    i32::try_from(topic_id).map_err(|_| "Topic id is outside the supported range.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_public_names_and_official_invites() {
        for input in [
            "@rustgram",
            "rustgram",
            "t.me/rustgram",
            "https://t.me/rustgram/",
        ] {
            assert_eq!(
                parse_join_target(input).unwrap(),
                PeerRef::Username("rustgram".into())
            );
        }
        for input in [
            "+Ab_9-x",
            "t.me/+Ab_9-x",
            "https://t.me/joinchat/Ab_9-x",
            "tg://join?invite=Ab_9-x",
        ] {
            assert_eq!(
                parse_join_target(input).unwrap(),
                PeerRef::Invite("Ab_9-x".into())
            );
        }
    }

    #[test]
    fn rejects_foreign_origins_and_ambiguous_join_targets() {
        for input in [
            "",
            "https://evil.test/rustgram",
            "https://t.me.evil.test/name",
            "https://t.me@evil.test/name",
            "t.me/name/42",
            "tg://join?invite=a&invite=b",
            "t.me/+",
            "t.me/joinchat/a/b",
            "t.me/name?x=1",
            "123456",
            "t.me/%2fname",
            "https://t.me:443/name",
            "t.me/../name",
            "tg://resolve?domain=name",
        ] {
            assert!(parse_join_target(input).is_err(), "accepted {input}");
        }
    }

    #[test]
    fn validates_page_and_wire_boundaries() {
        assert_eq!(validate_limit(1).unwrap(), 1);
        assert_eq!(validate_limit(200).unwrap(), 200);
        for value in [i64::MIN, -1, 0, 201, i64::MAX] {
            assert!(validate_limit(value).is_err());
        }
        assert!(validate_offset(-1).is_err());
        assert!(validate_offset(i64::from(i32::MAX) + 1).is_err());
        assert!(parse_id("+12", true).is_err());
        assert!(parse_id("0", false).is_err());
        assert!(parse_id("-12", true).is_err());
        assert_eq!(parse_id("-100123", false).unwrap(), -100123);
    }

    #[test]
    fn maps_member_filters_and_every_sdk_status() {
        assert_eq!(member_filter("all").unwrap(), ChatMembersFilter::Search);
        assert_eq!(
            member_filter("admins").unwrap(),
            ChatMembersFilter::Administrators
        );
        assert_eq!(member_filter("bots").unwrap(), ChatMembersFilter::Bots);
        assert_eq!(
            member_filter("restricted").unwrap(),
            ChatMembersFilter::Restricted
        );
        assert_eq!(member_filter("banned").unwrap(), ChatMembersFilter::Banned);
        assert!(member_filter("recent").is_err());
        for (status, expected) in [
            (ChatMemberStatus::Owner, "owner"),
            (ChatMemberStatus::Administrator, "administrator"),
            (ChatMemberStatus::Member, "member"),
            (ChatMemberStatus::Restricted, "restricted"),
            (ChatMemberStatus::Left, "left"),
            (ChatMemberStatus::Banned, "banned"),
        ] {
            assert_eq!(member_status(status), expected);
        }
    }

    #[test]
    fn preserves_independent_permissions_and_unrepresented_member_tag_right() {
        let mut permissions = ChatPermissions::default();
        permissions.can_send_photos = true;
        permissions.can_react_to_messages = true;
        permissions.can_edit_tag = true;
        let rights = MemberRights::from(permissions);
        assert!(rights.send_photos);
        assert!(!rights.send_messages);
        let mapped = rights.to_sdk(permissions.can_edit_tag);
        assert_eq!(mapped, permissions);
        let mut privileges = ChatPrivileges::default();
        privileges.can_manage_tags = true;
        privileges.can_send_welcome_messages = true;
        privileges.is_anonymous = true;
        assert_eq!(AdminRights::from(privileges).to_sdk(), privileges);
    }

    #[test]
    fn refuses_timed_restrictions_that_telegram_would_make_permanent() {
        let now = 1_800_000_000;
        assert!(validate_restriction_date(0, now).is_ok());
        assert!(validate_restriction_date((now + 30) as i32, now).is_ok());
        assert!(validate_restriction_date((now + 366 * 86400) as i32, now).is_ok());
        for value in [now - 1, now + 29, now + 366 * 86400 + 1] {
            assert!(validate_restriction_date(value as i32, now).is_err());
        }
        assert!(date(Some(-1)).is_err());
        assert!(date(Some(i64::MAX)).is_err());
    }

    #[test]
    fn ambiguous_mutations_do_not_offer_blind_retry() {
        let message = mutation_error(Error::Timeout);
        assert!(message.contains("check its state"));
        assert!(!message.contains("try again"));
        let message = social_error(Error::InvalidArgument("private diagnostic and invite hash"));
        assert!(!message.contains("private diagnostic"));
        assert!(!message.contains("invite hash"));
    }
}
