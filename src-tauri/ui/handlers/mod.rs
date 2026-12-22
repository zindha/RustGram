//! Callback registration split out of `app::main`, one module per feature.
//!
//! `main` builds the shared application objects once, wraps the ones nearly
//! every handler needs in [`UiContext`], and calls each feature's `register`.

use std::sync::Arc;

use rustgram::telegram::TelegramState;

use crate::app::SharedActiveChat;

pub(crate) mod bookmarks;
pub(crate) mod calls;
pub(crate) mod downloads;
pub(crate) mod editor;
pub(crate) mod effects;
pub(crate) mod export;
pub(crate) mod ghost;
pub(crate) mod groups;
pub(crate) mod inline;
pub(crate) mod organize;
pub(crate) mod outbox;
pub(crate) mod paste;
pub(crate) mod profile;
pub(crate) mod rich_media;
mod secret_scope;
pub(crate) mod secrets;
pub(crate) mod session;
pub(crate) mod settings;
pub(crate) mod stories;
pub(crate) mod transport;

pub(crate) struct UiContext {
    pub(crate) state: Arc<TelegramState>,
    pub(crate) host: native_host::AppHandle,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) active: SharedActiveChat,
}
