pub mod app_lock;
pub mod appearance;
pub mod appearance_icons;
pub mod database;
pub mod key;
pub mod legacy;
pub mod migrations;
pub mod platform;
pub mod retention;
pub mod session_storage;

use std::fmt;

#[derive(Clone, Copy, Debug)]
pub enum StartupError {
    Key,
    Database,
    Migration,
    Recovery,
    Busy,
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
}
impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Key => "The local encryption key could not be unlocked. Use the original Windows user profile. RustGram has not replaced your saved data.",
            Self::Database => "The encrypted local database could not be opened or validated. Your saved data has not been reset.",
            Self::Migration => "Local data protection could not be completed. Existing data and migration recovery files have been retained. Close other RustGram instances and try again.",
            Self::Recovery => "The local database and encryption key are incomplete or do not match. Do not delete recovery files. Restore the original Windows profile and complete data directory.",
            Self::Busy => "Another RustGram instance is using this data directory. Close it before continuing.",
            Self::Unsupported => "Protected local storage currently requires Windows.",
        })
    }
}
impl std::error::Error for StartupError {}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

pub fn show_startup_error(message: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let text: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        let title: Vec<u16> = "RustGram — Local data protection"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    eprintln!("{message}");
}
