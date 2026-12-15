use serde::Serialize;
use vaegram::enums::PollType;
use vaegram::types::Poll;

use super::cache::ConversationMessage;
use super::conversations::{emit_events, project_chat, project_message};
use super::{validate_chat_id, ApiError, TelegramState};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PollOptionView {
    pub text: String,
    pub votes: i32,
    pub correct: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PollView {
    pub id: i64,
    pub question: String,
    pub options: Vec<PollOptionView>,
    pub total_voters: i32,
    pub closed: bool,
    pub anonymous: bool,
    pub multiple: bool,
    pub quiz: bool,
    pub correct_option_ids: Vec<usize>,
    pub explanation: Option<String>,
    pub chosen_option_ids: Vec<usize>,
}

pub(super) fn project_poll(poll: &Poll) -> PollView {
    PollView {
        id: poll.id,
        question: poll.question.clone(),
        options: poll
            .options
            .iter()
            .enumerate()
            .map(|(index, option)| PollOptionView {
                text: option.text.clone(),
                votes: option.voter_count,
                correct: poll.correct_option_ids.contains(&index),
            })
            .collect(),
        total_voters: poll.total_voter_count,
        closed: poll.is_closed,
        anonymous: poll.is_anonymous,
        multiple: poll.allows_multiple_answers,
        quiz: poll.kind == PollType::Quiz,
        correct_option_ids: poll.correct_option_ids.clone(),
        explanation: poll.explanation.clone(),
        chosen_option_ids: Vec::new(),
    }
}

fn validate_poll(
    question: &str,
    options: &[String],
    correct: Option<&[u32]>,
) -> Result<(), ApiError> {
    let question = question.trim();
    if question.is_empty() || question.encode_utf16().count() > 300 {
        return Err(ApiError::new(
            "invalid_poll",
            "A poll question must contain between 1 and 300 characters.",
        ));
    }
    if !(2..=12).contains(&options.len()) {
        return Err(ApiError::new(
            "invalid_poll",
            "A poll needs between 2 and 12 answer options.",
        ));
    }
    if options.iter().any(|option| {
        let option = option.trim();
        option.is_empty() || option.encode_utf16().count() > 100
    }) {
        return Err(ApiError::new(
            "invalid_poll",
            "Poll options must contain between 1 and 100 characters.",
        ));
    }
    if let Some(correct) = correct {
        if correct.is_empty() || correct.iter().any(|index| *index as usize >= options.len()) {
            return Err(ApiError::new(
                "invalid_poll",
                "Choose at least one valid correct option for this quiz.",
            ));
        }
    }
    Ok(())
}

impl TelegramState {
    async fn poll_client(&self, account: &str) -> Result<vaegram::Client, ApiError> {
        self.require_cached_account(account)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        let client = self.sync_client(account).await?;
        if !client.is_connected() {
            return Err(ApiError::new(
                "connection_error",
                "Reconnect to Telegram before using polls.",
            ));
        }
        Ok(client)
    }

    pub async fn send_poll(
        &self,
        account: &str,
        chat: &str,
        question: &str,
        options: Vec<String>,
        anonymous: bool,
        multiple: bool,
        correct: Option<Vec<u32>>,
        explanation: Option<String>,
        app: &native_host::AppHandle,
    ) -> Result<ConversationMessage, ApiError> {
        validate_poll(question, &options, correct.as_deref())?;
        let chat_id = validate_chat_id(chat)?;
        let client = self.poll_client(account).await?;
        let question = question.trim().to_owned();
        let options: Vec<String> = options
            .into_iter()
            .map(|option| option.trim().to_owned())
            .collect();
        let mut request = client.send_poll(chat_id, question, options);
        if !anonymous {
            request = request.public_voters();
        }
        if multiple {
            request = request.allows_multiple_answers();
        }
        if let Some(correct) = correct {
            request = request.quiz(correct.into_iter().map(|index| index as i32));
        }
        if let Some(explanation) = explanation.filter(|value| !value.trim().is_empty()) {
            request = request.explanation(explanation);
        }
        let message = match request.await {
            Ok(message) => message,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        let projected = project_message(account, &message);
        let events = self
            .cache
            .apply_live_message(
                account,
                project_chat(account, &message.chat),
                projected.clone(),
                true,
            )
            .await
            .map_err(|_| ApiError::new("cache_error", "Could not save the poll locally."))?;
        emit_events(app, events);
        Ok(projected)
    }

    pub async fn vote_poll(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        positions: Vec<u32>,
        app: &native_host::AppHandle,
    ) -> Result<PollView, ApiError> {
        if message_id <= 0 || positions.is_empty() {
            return Err(ApiError::new(
                "invalid_poll_vote",
                "Choose at least one poll option.",
            ));
        }
        let chat_id = validate_chat_id(chat)?;
        let client = self.poll_client(account).await?;
        let positions: Vec<usize> = positions.into_iter().map(|value| value as usize).collect();
        if let Err(error) = client.vote_poll(chat_id, message_id, &positions).await {
            return Err(self.conversation_error(account, app, &error).await);
        }
        let poll = match client.get_poll_results(chat_id, message_id).await {
            Ok(poll) => poll,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        // Refresh the cached message so the poll counts survive a reload,
        // recording this account's choice (the SDK Poll drops chosen state).
        if let Ok(messages) = client.get_messages(chat_id, &[message_id]).await {
            if let Some(message) = messages.into_iter().flatten().next() {
                let mut projected = project_message(account, &message);
                if let Some(cached_poll) = &mut projected.poll {
                    cached_poll.chosen_option_ids =
                        positions.iter().map(|index| *index as i32).collect();
                }
                let _ = self
                    .cache
                    .apply_live_message(
                        account,
                        project_chat(account, &message.chat),
                        projected,
                        false,
                    )
                    .await
                    .map(|events| emit_events(app, events));
            }
        }
        let mut view = project_poll(&poll);
        view.chosen_option_ids = positions;
        Ok(view)
    }

    pub async fn get_poll(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        app: &native_host::AppHandle,
    ) -> Result<PollView, ApiError> {
        if message_id <= 0 {
            return Err(ApiError::new(
                "invalid_message_id",
                "Choose a valid poll message.",
            ));
        }
        let chat_id = validate_chat_id(chat)?;
        let client = self.poll_client(account).await?;
        let poll = match client.get_poll_results(chat_id, message_id).await {
            Ok(poll) => poll,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        Ok(project_poll(&poll))
    }

    pub async fn add_poll_option(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        option: &str,
        app: &native_host::AppHandle,
    ) -> Result<PollView, ApiError> {
        let option = option.trim();
        if option.is_empty() || option.encode_utf16().count() > 100 {
            return Err(ApiError::new(
                "invalid_poll_option",
                "Poll options must contain between 1 and 100 characters.",
            ));
        }
        if message_id <= 0 {
            return Err(ApiError::new(
                "invalid_message_id",
                "Choose a valid poll message.",
            ));
        }
        let chat_id = validate_chat_id(chat)?;
        let client = self.poll_client(account).await?;
        let text = vaegram::types::Text::new().plain(option.to_owned());
        if let Err(error) = client.add_poll_option(chat_id, message_id, text).await {
            return Err(self.conversation_error(account, app, &error).await);
        }
        self.refresh_poll_message(account, chat_id, message_id, app)
            .await;
        let poll = match client.get_poll_results(chat_id, message_id).await {
            Ok(poll) => poll,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        Ok(project_poll(&poll))
    }

    pub async fn stop_poll(
        &self,
        account: &str,
        chat: &str,
        message_id: i32,
        app: &native_host::AppHandle,
    ) -> Result<PollView, ApiError> {
        if message_id <= 0 {
            return Err(ApiError::new(
                "invalid_message_id",
                "Choose a valid poll message.",
            ));
        }
        let chat_id = validate_chat_id(chat)?;
        let client = self.poll_client(account).await?;
        let message = match client.stop_poll(chat_id, message_id).await {
            Ok(message) => message,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        if let Some(poll) = message.poll() {
            let poll = project_poll(poll);
            if let Ok(events) = self
                .cache
                .apply_live_message(
                    account,
                    project_chat(account, &message.chat),
                    project_message(account, &message),
                    false,
                )
                .await
            {
                emit_events(app, events);
            }
            return Ok(poll);
        }
        let poll = match client.get_poll_results(chat_id, message_id).await {
            Ok(poll) => poll,
            Err(error) => return Err(self.conversation_error(account, app, &error).await),
        };
        Ok(project_poll(&poll))
    }

    async fn refresh_poll_message(
        &self,
        account: &str,
        chat_id: i64,
        message_id: i32,
        app: &native_host::AppHandle,
    ) {
        let Ok(client) = self.poll_client(account).await else {
            return;
        };
        if let Ok(messages) = client.get_messages(chat_id, &[message_id]).await {
            if let Some(message) = messages.into_iter().flatten().next() {
                let _ = self
                    .cache
                    .apply_live_message(
                        account,
                        project_chat(account, &message.chat),
                        project_message(account, &message),
                        false,
                    )
                    .await
                    .map(|events| emit_events(app, events));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_poll_bounds() {
        assert!(validate_poll("Question?", &["a".into(), "b".into()], None).is_ok());
        assert!(validate_poll("", &["a".into(), "b".into()], None).is_err());
        assert!(validate_poll("Question?", &["a".into()], None).is_err());
        assert!(validate_poll("Question?", &[String::new(), "b".into()], None).is_err());
        assert!(validate_poll("Question?", &["a".into(), "b".into()], Some(&[2])).is_err());
    }
}
