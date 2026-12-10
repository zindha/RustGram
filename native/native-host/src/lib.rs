use std::ops::Deref;

use serde::Serialize;

pub use native_macros::command;

/// Events emitted by the Telegram backend for the native UI.
#[derive(Clone, Debug)]
pub struct HostEvent {
    pub name: String,
    pub payload: serde_json::Value,
}

#[derive(Clone)]
pub struct AppHandle {
    sender: tokio::sync::broadcast::Sender<HostEvent>,
}

impl AppHandle {
    pub fn new(sender: tokio::sync::broadcast::Sender<HostEvent>) -> Self {
        Self { sender }
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<HostEvent> {
        self.sender.subscribe()
    }
}

impl Emitter for AppHandle {
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), serde_json::Error> {
        let payload = serde_json::to_value(payload)?;
        let _ = self.sender.send(HostEvent {
            name: event.to_owned(),
            payload,
        });
        Ok(())
    }
}

pub trait Emitter {
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), serde_json::Error>;
}

pub struct State<'a, T> {
    inner: &'a T,
}

impl<'a, T> State<'a, T> {
    pub fn new(inner: &'a T) -> Self {
        Self { inner }
    }
}

impl<T> Deref for State<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.inner
    }
}

pub mod async_runtime {
    pub use tokio::task::spawn;
    pub use tokio::task::spawn_blocking;

    pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Handle::current().block_on(future)
    }
}
