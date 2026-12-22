//! UI layer of the RustGram binary. `app` is the entry point that wires the
//! Slint window to the Telegram backend; the other modules are split out of it
//! by concern.

mod app;
mod appearance;
#[cfg(test)]
mod appearance_tests;
#[cfg(test)]
mod conversation_tests;
mod deep_link;
mod handlers;
mod media_thumb;
mod platform;
pub(crate) mod playback;
mod tray;

pub use app::*;

fn main() -> Result<(), slint::PlatformError> {
    app::main()
}
