use std::sync::Arc;

use native_host::Emitter;
use vaegram::types::{Chat, Message, User};
use vaegram::Client;

use base64::Engine as _;

use super::cache::{
    CachedAccount, ConnectionState, ConversationChange, ConversationChat, ConversationEvent,
    ConversationMessage, MessageChecklist, MessageChecklistTask, MessageContact, MessageLocation,
    MessagePage, MessagePaidMedia, MessagePoll, MessagePollOption, MessageReaction, MessageWebPage,
    PAGE_SIZE,
};
use super::{chat_title, validate_chat_id, AccountRuntime, ApiError, TelegramState};

fn cache_error(error: String) -> ApiError {
    eprintln!("[telegram] conversation persistence: {error}");
    ApiError::new(
        "cache_error",
        "RustGram could not access its local conversation cache.",
    )
}

pub(super) fn project_reactions(
    reactions: Option<&vaegram::types::MessageReactions>,
) -> Vec<MessageReaction> {
    reactions
        .into_iter()
        .flat_map(|reactions| reactions.reactions.iter())
        .filter_map(|reaction| match &reaction.kind {
            vaegram::types::ReactionType::Emoji(emoji) => Some(MessageReaction {
                emoji: emoji.clone(),
                count: reaction.total_count,
                chosen: reaction.chosen_order.is_some(),
            }),
            _ => None,
        })
        .collect()
}

fn project_poll(poll: &vaegram::types::Poll) -> MessagePoll {
    let correct_option_ids: Vec<i32> = poll
        .correct_option_ids
        .iter()
        .map(|index| *index as i32)
        .collect();
    MessagePoll {
        id: poll.id,
        question: poll.question.clone(),
        options: poll
            .options
            .iter()
            .enumerate()
            .map(|(index, option)| MessagePollOption {
                text: option.text.clone(),
                votes: option.voter_count,
                correct: correct_option_ids.contains(&(index as i32)),
            })
            .collect(),
        total_voters: poll.total_voter_count,
        closed: poll.is_closed,
        anonymous: poll.is_anonymous,
        multiple: poll.allows_multiple_answers,
        quiz: matches!(poll.kind, vaegram::enums::PollType::Quiz),
        correct_option_ids,
        explanation: poll.explanation.clone(),
        chosen_option_ids: Vec::new(),
    }
}

fn push_rich_line(out: &mut String, line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(line);
}

fn flatten_rich_block(block: &vaegram::types::RichBlock, out: &mut String) {
    use vaegram::types::RichBlockKind as K;
    match block.kind() {
        K::Paragraph(text) | K::Footer(text) | K::Thinking(text) => {
            push_rich_line(out, &text.text());
        }
        K::Heading { level, text, .. } => {
            push_rich_line(
                out,
                &format!("{} {}", "#".repeat(level.max(1) as usize), text.text()),
            );
        }
        K::Preformatted { text, .. } => {
            push_rich_line(out, &format!("```\n{}\n```", text.text()));
        }
        K::Divider => push_rich_line(out, "---"),
        K::Math(source) => push_rich_line(out, &format!("`{source}`")),
        K::List(items) => {
            for item in &items {
                let mut inner = String::new();
                for child in item.content() {
                    flatten_rich_block(child, &mut inner);
                }
                let marker = if item.has_checkbox() {
                    if item.is_checked() {
                        "[x]"
                    } else {
                        "[ ]"
                    }
                } else {
                    item.label()
                };
                push_rich_line(out, &format!("{marker} {}", inner.replace('\n', " ")));
            }
        }
        K::BlockQuote { blocks, credit, .. } => {
            let mut inner = String::new();
            for child in &blocks {
                flatten_rich_block(child, &mut inner);
            }
            for line in inner.lines() {
                push_rich_line(out, &format!("> {line}"));
            }
            if let Some(credit) = credit {
                push_rich_line(out, &format!("> — {}", credit.text()));
            }
        }
        K::ExpandableBlockQuote { text, .. } | K::PullQuote { text, .. } => {
            push_rich_line(out, &format!("> {}", text.text()));
        }
        K::Table { title, rows, .. } => {
            if let Some(title) = title {
                push_rich_line(out, &title.text());
            }
            for row in &rows {
                let cells: Vec<String> = row
                    .iter()
                    .filter_map(|cell| cell.text())
                    .map(|text| text.text())
                    .collect();
                push_rich_line(out, &cells.join(" | "));
            }
        }
        K::Details {
            summary, blocks, ..
        } => {
            push_rich_line(out, &summary.text());
            for child in &blocks {
                flatten_rich_block(child, out);
            }
        }
        K::Map {
            location, caption, ..
        } => {
            push_rich_line(
                out,
                &format!("📍 {:.6}, {:.6}", location.latitude, location.longitude),
            );
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        K::Buttons { buttons, .. } => {
            let labels: Vec<&str> = buttons.iter().map(|button| button.text()).collect();
            push_rich_line(out, &labels.join(" · "));
        }
        K::Collage {
            blocks, caption, ..
        }
        | K::Slideshow {
            blocks, caption, ..
        } => {
            for child in &blocks {
                flatten_rich_block(child, out);
            }
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        K::Photo { caption, .. } => {
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        K::Video { caption, .. } => {
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        K::Animation { caption, .. } => {
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        K::Audio { caption, .. } => {
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        K::VoiceNote { caption, .. } => {
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        K::Document { caption, .. } => {
            if let Some(caption) = caption {
                push_rich_line(out, &caption.text.text());
            }
        }
        _ => {}
    }
}

fn flatten_rich(rich: &vaegram::types::RichMessage) -> String {
    let mut out = String::new();
    for block in rich.blocks() {
        flatten_rich_block(&block, &mut out);
    }
    out.trim().to_owned()
}

fn project_location(message: &Message) -> Option<MessageLocation> {
    if let Some(venue) = message.venue() {
        return Some(MessageLocation {
            latitude: format!("{:.6}", venue.location.latitude),
            longitude: format!("{:.6}", venue.location.longitude),
            live_period: venue.location.live_period,
            title: Some(venue.title.clone()),
            address: Some(venue.address.clone()),
        });
    }
    message.location().map(|location| MessageLocation {
        latitude: format!("{:.6}", location.latitude),
        longitude: format!("{:.6}", location.longitude),
        live_period: location.live_period,
        title: None,
        address: None,
    })
}

fn project_inline_keyboard(
    markup: Option<vaegram::types::ReplyMarkup>,
) -> Vec<Vec<super::cache::InlineKeyboardButtonView>> {
    let Some(vaegram::types::ReplyMarkup::Inline(markup)) = markup else {
        return Vec::new();
    };
    markup
        .rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|button| {
                    let (action, value) = match button.action {
                        vaegram::types::InlineAction::Callback(data) => ("callback", Some(data)),
                        vaegram::types::InlineAction::CallbackWithPassword(data) => {
                            ("callback", Some(data))
                        }
                        vaegram::types::InlineAction::Url(url) => ("url", Some(url)),
                        vaegram::types::InlineAction::LoginUrl(login) => ("url", Some(login.url)),
                        vaegram::types::InlineAction::CopyText(text) => ("copy", Some(text)),
                        vaegram::types::InlineAction::WebApp(info) => ("webapp", Some(info.url)),
                        vaegram::types::InlineAction::UserProfile(id) => {
                            ("user", Some(id.to_string()))
                        }
                        vaegram::types::InlineAction::SwitchInlineQueryCurrentChat(query) => {
                            ("inline-current", Some(query))
                        }
                        vaegram::types::InlineAction::SwitchInlineQuery(query) => {
                            ("inline-current", Some(query))
                        }
                        vaegram::types::InlineAction::Disabled => ("disabled", None),
                        _ => ("unsupported", None),
                    };
                    super::cache::InlineKeyboardButtonView {
                        text: button.text,
                        action: action.into(),
                        value,
                    }
                })
                .collect()
        })
        .collect()
}

pub(super) fn project_message(account: &str, message: &Message) -> ConversationMessage {
    let (has_document, document_name) = super::actions::document_metadata(message.media.as_ref());
    let text = if let Some(caption) = message.caption() {
        caption.to_owned()
    } else if let Some(rich) = &message.rich_message {
        let flattened = flatten_rich(rich);
        if flattened.is_empty() {
            message.text().to_owned()
        } else {
            flattened
        }
    } else {
        message.text().to_owned()
    };
    ConversationMessage {
        account_id: account.into(),
        id: message.id,
        chat_id: message.chat.id.to_string(),
        text,
        entities: super::messaging::project_entities(if message.caption().is_some() {
            message.caption_entities().unwrap_or_default()
        } else {
            message.entities().unwrap_or_default()
        }),
        outgoing: message.outgoing,
        document_name: document_name.map(str::to_owned),
        has_document,
        date: i64::from(message.date),
        edit_date: message.edit_date.map(i64::from),
        revision: 0,
        reply_to_id: message.reply_to_message_id,
        quote_text: message.quote.as_ref().map(|quote| quote.text.clone()),
        reactions: project_reactions(message.reactions.as_ref()),
        poll: message.poll().map(project_poll),
        inline_keyboard: project_inline_keyboard(message.reply_markup()),
        webpage: message.web_page.as_ref().map(|page| MessageWebPage {
            url: page.url.clone(),
            display_url: page.display_url.clone(),
            site_name: page.site_name.clone(),
            title: page.title.clone(),
            description: page.description.clone(),
        }),
        location: project_location(message),
        contact: message.contact().map(|contact| MessageContact {
            phone_number: contact.phone_number.clone(),
            first_name: contact.first_name.clone(),
            last_name: contact.last_name.clone(),
            user_id: contact.user_id,
        }),
        deleted_local: false,
        edit_history: Vec::new(),
        paid_media: message.media.as_ref().and_then(|media| match media {
            vaegram::types::Media::PaidMedia(info) => {
                let (purchased, kind, preview_b64) = match info.paid_media.first() {
                    Some(vaegram::types::PaidMedia::Photo(_)) => (true, "photo", None),
                    Some(vaegram::types::PaidMedia::Video(_)) => (true, "video", None),
                    Some(vaegram::types::PaidMedia::LivePhoto(_)) => (true, "live_photo", None),
                    Some(vaegram::types::PaidMedia::Preview { thumbnail, .. }) => (
                        false,
                        "preview",
                        thumbnail.as_ref().map(|thumb| {
                            base64::engine::general_purpose::STANDARD.encode(thumb.to_jpeg())
                        }),
                    ),
                    _ => (false, "media", None),
                };
                Some(MessagePaidMedia {
                    stars: info.star_count,
                    purchased,
                    kind: kind.to_owned(),
                    preview_b64,
                })
            }
            _ => None,
        }),
        checklist: message.checklist().map(|checklist| MessageChecklist {
            title: checklist.title.clone(),
            others_can_add: checklist.others_can_add_tasks,
            others_can_mark: checklist.others_can_mark_tasks_as_done,
            tasks: checklist
                .tasks
                .iter()
                .map(|task| MessageChecklistTask {
                    id: task.id,
                    text: task.text.clone(),
                    done: task.completion_date.is_some(),
                })
                .collect(),
        }),
    }
}

fn project_chat_type(kind: vaegram::enums::ChatType) -> &'static str {
    use vaegram::enums::ChatType;
    match kind {
        ChatType::Private => "private",
        ChatType::Bot => "bot",
        ChatType::Group => "group",
        ChatType::Supergroup => "supergroup",
        ChatType::Channel => "channel",
        _ => "private",
    }
}

pub(super) fn project_chat(account: &str, chat: &Chat) -> ConversationChat {
    let id = chat.id.to_string();
    ConversationChat {
        account_id: account.into(),
        title: chat_title(chat).unwrap_or_else(|| id.clone()),
        id,
        unread_count: 0,
        read_inbox_max_id: 0,
        read_outbox_max_id: 0,
        last_message_id: 0,
        last_message_date: 0,
        revision: 0,
        chat_type: project_chat_type(chat.kind).into(),
        is_pinned: false,
        is_archived: false,
        is_muted: false,
        is_favorite: false,
        is_admin: chat.is_admin,
        is_creator: chat.is_creator,
        mute_until: None,
    }
}

pub(super) fn emit_events(app: &native_host::AppHandle, events: Vec<ConversationEvent>) {
    for event in events {
        if let Err(error) = app.emit("telegram://conversation", &event) {
            eprintln!("[telegram] conversation event delivery: {error}");
        }
    }
}

impl TelegramState {
    pub async fn get_conversation_bootstrap(&self) -> Result<Option<CachedAccount>, String> {
        let Some(account) = self
            .active_account_id()
            .await
            .map_err(|error| error.message.to_owned())?
        else {
            return Ok(None);
        };
        if !self
            .has_session(&account)
            .await
            .map_err(|error| error.message.to_owned())?
        {
            return Ok(None);
        }
        self.cache
            .account(&account)
            .await
            .map_err(|_| "Unable to read the saved account.".to_owned())
    }

    pub(super) async fn require_cached_account(&self, account: &str) -> Result<(), String> {
        if !self
            .has_session(account)
            .await
            .map_err(|error| error.message.to_owned())?
        {
            return Err("That account does not own a saved Telegram session.".into());
        }
        if self.cache.account(account).await?.is_none() {
            return Err("Sign in again before opening cached conversations.".into());
        }
        Ok(())
    }

    pub(super) async fn register_identity(&self, user: &User) -> Result<(), ApiError> {
        let display_name = match (
            user.first_name.as_str(),
            user.last_name.as_deref().filter(|name| !name.is_empty()),
        ) {
            ("", last) => last.map(str::to_owned),
            (first, Some(last)) => Some(format!("{first} {last}")),
            (first, None) => Some(first.to_owned()),
        };
        self.cache
            .register_account(
                &user.id.to_string(),
                user.phone_number.as_deref(),
                display_name.as_deref(),
            )
            .await
            .map_err(cache_error)
    }

    pub async fn get_current_account_id(&self) -> Result<String, ApiError> {
        let account = self
            .active_account_id()
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        if !self.has_session(&account).await? {
            return Err(ApiError::unauthorized());
        }
        if self
            .cache
            .account(&account)
            .await
            .map_err(|_| ApiError::storage())?
            .is_none()
        {
            return Err(ApiError::unauthorized());
        }
        Ok(account)
    }

    pub(super) async fn sync_client(&self, account: &str) -> Result<Client, ApiError> {
        let result = async {
            let client = self.authorized_client(account).await?;
            let user = match client.get_me().await {
                Ok(user) => user,
                Err(error) => return Err(self.operation_error(&error).await),
            };
            super::actions::ensure_account(account, user.id).map_err(|_| {
                ApiError::new(
                    "account_mismatch",
                    "That account is not the currently signed-in Telegram account.",
                )
            })?;
            self.register_identity(&user).await?;
            Ok(client)
        }
        .await;
        if result
            .as_ref()
            .is_err_and(|error| error.code == "unauthorized")
        {
            if let Err(error) = self.cache.mark_needs_login(account).await {
                eprintln!("[telegram] invalidating cached account: {error}");
            }
            self.stop_account(account);
        }
        result
    }

    pub(super) async fn conversation_error(
        &self,
        account: &str,
        app: &native_host::AppHandle,
        error: &vaegram::Error,
    ) -> ApiError {
        eprintln!("[telegram] conversation request: {error:?}");
        let error = self.operation_error(error).await;
        if error.code == "unauthorized" {
            if let Err(error) = self.cache.mark_needs_login(account).await {
                eprintln!("[telegram] invalidating cached account: {error}");
            }
            self.emit_control(
                app,
                account,
                ConversationChange::Connection {
                    state: ConnectionState::AuthenticationRequired,
                    detail: Some(error.message.into()),
                },
            )
            .await;
            self.stop_account(account);
        }
        error
    }

    async fn emit_control(
        &self,
        app: &native_host::AppHandle,
        account: &str,
        change: ConversationChange,
    ) {
        if let ConversationChange::Connection { state, .. } = &change {
            self.set_account_connection(account, *state);
        }
        let revision = self.cache.revision(account).await.unwrap_or(0);
        emit_events(
            app,
            vec![ConversationEvent {
                account_id: account.into(),
                revision,
                change,
            }],
        );
    }

    pub async fn get_chats(&self, account: &str) -> Result<Vec<ConversationChat>, String> {
        self.require_cached_account(account).await?;
        self.cache.chats(account).await
    }

    pub async fn get_messages(
        &self,
        account: &str,
        chat: &str,
        before: Option<i32>,
    ) -> Result<MessagePage, String> {
        validate_chat_id(chat).map_err(|error| error.message.to_owned())?;
        self.require_cached_account(account).await?;
        self.cache.page(account, chat, before).await
    }

    pub(super) async fn sync_dialogs(
        &self,
        client: &Client,
        account: &str,
        app: &native_host::AppHandle,
    ) -> Result<(), String> {
        for archived in [false, true] {
            // Observe before each folder's first RPC: later live commits win.
            let observed = self.cache.revision(account).await?;
            let mut dialogs = if archived {
                client.get_dialogs().chat_list(1)
            } else {
                client.get_dialogs()
            };
            let mut chats = Vec::with_capacity(PAGE_SIZE);
            let mut messages = Vec::with_capacity(PAGE_SIZE);
            loop {
                let dialog = match dialogs.next().await {
                    Ok(dialog) => dialog,
                    Err(error) => {
                        return Err(self
                            .conversation_error(account, app, &error)
                            .await
                            .message
                            .into())
                    }
                };
                let Some(dialog) = dialog else { break };
                let mut chat = project_chat(account, &dialog.chat);
                chat.is_pinned = dialog.is_pinned;
                chat.is_archived = archived;
                chat.unread_count = dialog
                    .unread_messages_count
                    .max(i32::from(dialog.is_marked_as_unread));
                chat.read_inbox_max_id = dialog.last_read_inbox_message_id;
                chat.read_outbox_max_id = dialog.last_read_outbox_message_id;
                if let Some(message) = dialog.top_message.as_ref() {
                    chat.last_message_id = message.id;
                    chat.last_message_date = i64::from(message.date);
                    messages.push(project_message(account, message));
                }
                chats.push(chat);
                if chats.len() == PAGE_SIZE {
                    emit_events(
                        app,
                        self.cache
                            .apply_dialogs(
                                account,
                                std::mem::take(&mut chats),
                                std::mem::take(&mut messages),
                                observed,
                            )
                            .await?,
                    );
                }
            }
            if !chats.is_empty() {
                emit_events(
                    app,
                    self.cache
                        .apply_dialogs(account, chats, messages, observed)
                        .await?,
                );
            }
        }
        self.note_outbox_cache(account, app).await;
        Ok(())
    }

    pub async fn refresh_chats(
        &self,
        account: &str,
        app: &native_host::AppHandle,
    ) -> Result<Vec<ConversationChat>, ApiError> {
        let client = self.sync_client(account).await?;
        self.sync_dialogs(&client, account, app)
            .await
            .map_err(|_| {
                ApiError::new("sync_error", "Could not reconcile Telegram conversations.")
            })?;
        self.emit_control(app, account, ConversationChange::Resync { chat_id: None })
            .await;
        self.cache.chats(account).await.map_err(cache_error)
    }

    pub async fn refresh_messages(
        &self,
        account: &str,
        chat: &str,
        before: Option<i32>,
        app: &native_host::AppHandle,
    ) -> Result<MessagePage, ApiError> {
        let id = validate_chat_id(chat)?;
        if before.is_some_and(|id| id <= 0) {
            return Err(ApiError::new(
                "invalid_cursor",
                "Message cursor must be positive.",
            ));
        }
        let client = self.sync_client(account).await?;
        let observed = self.cache.revision(account).await.map_err(cache_error)?;
        let mut history = client.get_chat_history(id).limit(PAGE_SIZE);
        if let Some(before) = before {
            history = history.offset_id(before);
        }
        let messages = match history.await {
            Ok(messages) => messages,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        let page = self
            .cache
            .apply_snapshot(
                account,
                chat,
                messages
                    .iter()
                    .map(|message| project_message(account, message))
                    .collect(),
                before,
                observed,
            )
            .await
            .map_err(cache_error)?;
        self.note_outbox_cache(account, app).await;
        Ok(page)
    }

    pub async fn mark_chat_read(
        &self,
        account: &str,
        chat: &str,
        max_id: i32,
        app: &native_host::AppHandle,
    ) -> Result<(), ApiError> {
        self.mark_chat_read_inner(account, chat, max_id, app, false)
            .await
    }

    /// Like [`Self::mark_chat_read`] but always sends the receipt: used when
    /// the user replies or reacts in a ghost-mode chat ("read on interact").
    pub async fn mark_chat_read_on_interact(
        &self,
        account: &str,
        chat: &str,
        max_id: i32,
        app: &native_host::AppHandle,
    ) -> Result<(), ApiError> {
        self.mark_chat_read_inner(account, chat, max_id, app, true)
            .await
    }

    async fn mark_chat_read_inner(
        &self,
        account: &str,
        chat: &str,
        max_id: i32,
        app: &native_host::AppHandle,
        force: bool,
    ) -> Result<(), ApiError> {
        let id = validate_chat_id(chat)?;
        if max_id <= 0 {
            return Err(ApiError::new(
                "invalid_message",
                "Select a valid message to mark as read.",
            ));
        }
        let ghost = super::privacy::ghost_for(&self.local_pool, account).await;
        let exempt = super::privacy::chat_ghost_exempt(&self.local_pool, account, chat).await;
        let suppressed =
            !force && !exempt && (ghost.hide_read_receipts || ghost.dont_read_messages);
        if !suppressed {
            let client = self.sync_client(account).await?;
            if !client.is_connected() {
                return Err(ApiError::new(
                    "connection_error",
                    "Reconnect to Telegram before marking messages as read.",
                ));
            }
            if let Err(error) = client.read_chat_history(id, max_id).await {
                return Err(self.conversation_error(account, app, &error).await);
            }
        }
        emit_events(
            app,
            self.cache
                .apply_read(account, chat, false, max_id, None)
                .await
                .map_err(cache_error)?,
        );
        Ok(())
    }

    pub async fn init_updates(
        self: &Arc<Self>,
        account: &str,
        app: native_host::AppHandle,
    ) -> Result<(), String> {
        self.require_cached_account(account).await?;
        self.start_runtime(account, &app).await?;
        let revision = self.cache.revision(account).await.unwrap_or(0);
        emit_events(
            &app,
            vec![ConversationEvent {
                account_id: account.into(),
                revision,
                change: ConversationChange::Connection {
                    state: self.account_connection(account),
                    detail: None,
                },
            }],
        );
        Ok(())
    }

    pub fn stop_updates(&self) {
        let runtimes: Vec<Arc<AccountRuntime>> = self
            .accounts
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect();
        for runtime in runtimes {
            runtime.stop();
        }
    }

    pub(super) async fn cache_sent(
        &self,
        account: &str,
        message: &Message,
        app: &native_host::AppHandle,
    ) {
        match self
            .cache
            .apply_live_message(
                account,
                project_chat(account, &message.chat),
                project_message(account, message),
                true,
            )
            .await
        {
            Ok(events) => emit_events(app, events),
            Err(error) => {
                eprintln!("[telegram] caching a delivered message: {error}");
                // Delivery succeeded. Never report it as a failed send and invite duplicates.
                self.emit_control(app, account, ConversationChange::Connection {
                    state: ConnectionState::Error,
                    detail: Some("Message delivered, but its local cache could not be updated. Refresh to reconcile.".into()),
                }).await;
            }
        }
    }

    pub fn refresh_forwarded(
        self: &Arc<Self>,
        app: native_host::AppHandle,
        account: String,
        chat: String,
        message_id: i32,
    ) {
        let state = self.clone();
        tokio::spawn(async move {
            let result = tokio::time::timeout(std::time::Duration::from_secs(15), async {
                let client = state
                    .sync_client(&account)
                    .await
                    .map_err(|error| error.message.to_owned())?;
                let id = validate_chat_id(&chat).map_err(|error| error.message.to_owned())?;
                let message = super::actions::load_message(&client, id, message_id).await?;
                state.cache_sent(&account, &message, &app).await;
                Ok::<(), String>(())
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                eprintln!("[telegram] could not cache an already-delivered forward");
            }
            state
                .emit_control(
                    &app,
                    &account,
                    ConversationChange::Resync {
                        chat_id: Some(chat),
                    },
                )
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;
    use vaegram::storage::{SessionData, Storage};

    #[test]
    fn projection_classifies_all_supported_chat_kinds() {
        use vaegram::enums::ChatType;
        for (kind, expected) in [
            (ChatType::Private, "private"),
            (ChatType::Bot, "bot"),
            (ChatType::Group, "group"),
            (ChatType::Supergroup, "supergroup"),
            (ChatType::Channel, "channel"),
        ] {
            assert_eq!(project_chat_type(kind), expected);
        }
    }
    async fn state(directory: &std::path::Path) -> TelegramState {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for migration in crate::migrations() {
            sqlx::raw_sql(migration.sql).execute(&pool).await.unwrap();
        }
        TelegramState::new(Ok(directory.into()), pool)
    }

    #[tokio::test]
    async fn clean_bootstrap_does_not_create_a_session_or_connect() {
        let directory = tempfile::tempdir().unwrap();
        let state = state(directory.path()).await;
        assert_eq!(state.get_conversation_bootstrap().await.unwrap(), None);
        assert!(state.accounts.read().unwrap().is_empty());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn cached_access_requires_the_saved_session_owner_and_valid_account() {
        let directory = tempfile::tempdir().unwrap();
        let state = state(directory.path()).await;
        state
            .cache
            .register_account("1", None, Some("First"))
            .await
            .unwrap();
        state
            .cache
            .register_account("2", None, Some("Second"))
            .await
            .unwrap();
        let storage = crate::local_data::session_storage::SqliteSessionStorage::new_for(
            state.local_pool.clone(),
            "1",
        );
        let mut session = SessionData::new(2, [0; 256]);
        session.user_id = 1;
        storage.save_session(&session).await.unwrap();
        assert_eq!(
            state
                .get_conversation_bootstrap()
                .await
                .unwrap()
                .unwrap()
                .id,
            "1"
        );
        assert!(state.get_chats("2").await.is_err());
        assert!(state.list_outbox("2").await.is_err());
        assert!(state.get_messages("2", "7", None).await.is_err());
        assert!(state.get_chats("1").await.is_ok());
        let Err(error) = state.sync_client("2").await else {
            panic!("a different account must be rejected before connecting")
        };
        assert_eq!(error.code, "account_mismatch");
        assert!(state.accounts.read().unwrap().is_empty());
        state.cache.mark_needs_login("1").await.unwrap();
        assert_eq!(state.get_conversation_bootstrap().await.unwrap(), None);
        assert!(state.get_chats("1").await.is_err());
    }
}
