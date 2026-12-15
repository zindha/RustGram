use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

const KEY: &str = "platform";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlatformSettings {
    #[serde(default)]
    pub launch_on_startup: bool,
    #[serde(default = "default_true")]
    pub notification_sound: bool,
    #[serde(default)]
    pub close_to_tray: bool,
    #[serde(default)]
    pub window: Option<WindowRect>,
}

impl Default for PlatformSettings {
    fn default() -> Self {
        Self {
            launch_on_startup: false,
            notification_sound: true,
            close_to_tray: false,
            window: None,
        }
    }
}

fn default_true() -> bool {
    true
}

impl PlatformSettings {
    fn validate(&self) -> Result<(), String> {
        if let Some(window) = &self.window {
            if !(320..=16384).contains(&window.width)
                || !(240..=16384).contains(&window.height)
                || window.x.abs() > 65536
                || window.y.abs() > 65536
            {
                return Err("Saved window bounds are invalid.".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct PlatformState {
    pool: SqlitePool,
}

impl PlatformState {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn get(&self) -> Result<PlatformSettings, String> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM privacy_settings WHERE key=?")
                .bind(KEY)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| "Could not read platform settings.".to_owned())?;
        let Some(value) = value else {
            return Ok(PlatformSettings::default());
        };
        let settings: PlatformSettings = serde_json::from_str(&value)
            .map_err(|_| "Saved platform settings are invalid.".to_owned())?;
        settings.validate()?;
        Ok(settings)
    }

    pub async fn set(&self, settings: PlatformSettings) -> Result<PlatformSettings, String> {
        settings.validate()?;
        let value = serde_json::to_string(&settings)
            .map_err(|_| "Could not encode platform settings.".to_owned())?;
        sqlx::query(
            "INSERT INTO privacy_settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        )
        .bind(KEY)
        .bind(value)
        .execute(&self.pool)
        .await
        .map_err(|_| "Could not save platform settings.".to_owned())?;
        Ok(settings)
    }
}

// --- Single instance -------------------------------------------------------

static SINGLE_INSTANCE_MUTEX: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
pub fn acquire_single_instance() -> bool {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "RustGramSingleInstance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return true;
    }
    SINGLE_INSTANCE_MUTEX.store(handle as usize, Ordering::SeqCst);
    (unsafe { GetLastError() }) != ERROR_ALREADY_EXISTS
}

#[cfg(not(windows))]
pub fn acquire_single_instance() -> bool {
    true
}

// --- Window enumeration helpers -------------------------------------------

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsZoomed,
    };

    pub struct CollectContext {
        pub process: u32,
        pub only_own: bool,
        pub out: Vec<HWND>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: lparam is the &mut CollectContext passed to EnumWindows.
        let context = unsafe { &mut *(lparam as *mut CollectContext) };
        let mut process = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut process) };
        let wanted = if context.only_own {
            process == context.process
        } else {
            process != context.process
        };
        if wanted {
            context.out.push(hwnd);
        }
        1
    }

    pub fn collect(only_own: bool) -> Vec<HWND> {
        let mut context = CollectContext {
            process: std::process::id(),
            only_own,
            out: Vec::new(),
        };
        // SAFETY: the callback and context outlive the synchronous enumeration.
        unsafe {
            EnumWindows(Some(enum_cb), &mut context as *mut CollectContext as LPARAM);
        }
        context.out
    }

    pub fn rect(hwnd: HWND) -> Option<RECT> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if (unsafe { GetWindowRect(hwnd, &mut rect) }) == 0 {
            return None;
        }
        Some(rect)
    }

    pub fn is_minimized(hwnd: HWND) -> bool {
        (unsafe { IsIconic(hwnd) }) != 0
    }

    pub fn is_maximized(hwnd: HWND) -> bool {
        (unsafe { IsZoomed(hwnd) }) != 0
    }

    pub fn largest_own_window() -> Option<HWND> {
        let mut best: Option<(HWND, i64)> = None;
        for hwnd in collect(true) {
            if let Some(rect) = rect(hwnd) {
                let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
                if area > 0 && best.is_none_or(|(_, best_area)| area > best_area) {
                    best = Some((hwnd, area));
                }
            }
        }
        best.map(|(hwnd, _)| hwnd)
    }

    pub fn client_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if (unsafe { GetClientRect(hwnd, &mut rect) }) == 0 {
            return None;
        }
        let mut point = POINT { x: 0, y: 0 };
        if (unsafe { ClientToScreen(hwnd, &mut point) }) == 0 {
            return None;
        }
        Some((
            point.x,
            point.y,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ))
    }

    pub fn window_title(hwnd: HWND) -> String {
        let mut buffer = [0u16; 128];
        let length = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        if length <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buffer[..length as usize])
    }
}

#[cfg(windows)]
pub fn own_window_minimized() -> Option<bool> {
    let hwnd = win::largest_own_window()?;
    Some(win::is_minimized(hwnd))
}

#[cfg(not(windows))]
pub fn own_window_minimized() -> Option<bool> {
    None
}

#[cfg(windows)]
pub fn own_window_hwnd() -> Option<usize> {
    win::largest_own_window().map(|hwnd| hwnd as usize)
}

#[cfg(not(windows))]
pub fn own_window_hwnd() -> Option<usize> {
    None
}

#[cfg(windows)]
pub fn focus_own_window() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    let Some(hwnd) = win::largest_own_window() else {
        return;
    };
    if win::is_minimized(hwnd) {
        unsafe { ShowWindow(hwnd, SW_RESTORE) };
    }
    unsafe { SetForegroundWindow(hwnd) };
}

#[cfg(not(windows))]
pub fn focus_own_window() {}

#[cfg(windows)]
pub fn own_window_client_rect() -> Option<(i32, i32, i32, i32)> {
    let hwnd = win::largest_own_window()?;
    win::client_rect(hwnd)
}

#[cfg(not(windows))]
pub fn own_window_client_rect() -> Option<(i32, i32, i32, i32)> {
    None
}

#[cfg(windows)]
pub fn own_window_rect() -> Option<WindowRect> {
    let hwnd = win::largest_own_window()?;
    if win::is_minimized(hwnd) {
        return None;
    }
    let rect = win::rect(hwnd)?;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(WindowRect {
        x: rect.left,
        y: rect.top,
        width,
        height,
        maximized: win::is_maximized(hwnd),
    })
}

#[cfg(not(windows))]
pub fn own_window_rect() -> Option<WindowRect> {
    None
}

#[cfg(windows)]
pub fn restore_window(saved: &WindowRect) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE,
    };
    let Some(hwnd) = win::largest_own_window() else {
        return;
    };
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            saved.x,
            saved.y,
            saved.width,
            saved.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if saved.maximized {
            ShowWindow(hwnd, SW_MAXIMIZE);
        }
    }
}

#[cfg(not(windows))]
pub fn restore_window(_saved: &WindowRect) {}

#[cfg(windows)]
pub fn focus_existing_window() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    for hwnd in win::collect(false) {
        if win::window_title(hwnd) == "RustGram" {
            if win::is_minimized(hwnd) {
                unsafe { ShowWindow(hwnd, SW_RESTORE) };
            }
            unsafe { SetForegroundWindow(hwnd) };
            return;
        }
    }
}

#[cfg(not(windows))]
pub fn focus_existing_window() {}

// --- Registry: launch on startup and URL protocols -------------------------

#[cfg(windows)]
mod registry {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_CREATE_SUB_KEY, KEY_QUERY_VALUE,
        KEY_SET_VALUE, REG_SZ,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn create_key(path: &str) -> Result<HKEY, String> {
        let path_wide = wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        let result = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path_wide.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_SET_VALUE | KEY_QUERY_VALUE | KEY_CREATE_SUB_KEY,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            )
        };
        if result != ERROR_SUCCESS || key.is_null() {
            return Err("Could not open the Windows settings registry key.".into());
        }
        Ok(key)
    }

    fn open_key(path: &str, access: u32) -> Result<HKEY, String> {
        let path_wide = wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        let result =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path_wide.as_ptr(), 0, access, &mut key) };
        if result != ERROR_SUCCESS || key.is_null() {
            return Err("Could not open the Windows settings registry key.".into());
        }
        Ok(key)
    }

    fn close(key: HKEY) {
        unsafe { RegCloseKey(key) };
    }

    fn set_sz(key: HKEY, name: &str, value: &str) -> Result<(), String> {
        let name_wide = wide(name);
        let value_wide = wide(value);
        let bytes = unsafe {
            std::slice::from_raw_parts(value_wide.as_ptr().cast::<u8>(), value_wide.len() * 2)
        };
        let result = unsafe {
            RegSetValueExW(
                key,
                name_wide.as_ptr(),
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        };
        if result != ERROR_SUCCESS {
            return Err("Could not write the Windows settings registry value.".into());
        }
        Ok(())
    }

    fn query_sz(key: HKEY, name: &str) -> Option<String> {
        let name_wide = wide(name);
        let mut size: u32 = 0;
        let result = unsafe {
            RegQueryValueExW(
                key,
                name_wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if result != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        let mut read_size = buffer.len() as u32;
        let result = unsafe {
            RegQueryValueExW(
                key,
                name_wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                buffer.as_mut_ptr(),
                &mut read_size,
            )
        };
        if result != ERROR_SUCCESS {
            return None;
        }
        buffer.truncate(read_size as usize);
        let units: Vec<u16> = buffer
            .chunks(2)
            .filter_map(|chunk| {
                chunk
                    .first()
                    .zip(chunk.get(1))
                    .map(|(lo, hi)| u16::from_le_bytes([*lo, *hi]))
            })
            .collect();
        let text = String::from_utf16_lossy(&units);
        Some(text.trim_end_matches('\0').to_owned())
    }

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "RustGram";

    fn exe_path() -> Result<String, String> {
        std::env::current_exe()
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|_| "Could not locate the RustGram executable.".to_owned())
    }

    pub fn set_launch_on_startup(enabled: bool) -> Result<(), String> {
        let key = create_key(RUN_KEY)?;
        let result = if enabled {
            let command = format!("\"{}\"", exe_path()?);
            set_sz(key, VALUE_NAME, &command)
        } else {
            let name_wide = wide(VALUE_NAME);
            let code = unsafe { RegDeleteValueW(key, name_wide.as_ptr()) };
            if code == ERROR_SUCCESS {
                Ok(())
            } else {
                Err("Could not remove the startup registry value.".into())
            }
        };
        close(key);
        result
    }

    pub fn launch_on_startup_enabled() -> bool {
        let Ok(key) = open_key(RUN_KEY, KEY_QUERY_VALUE) else {
            return false;
        };
        let value = query_sz(key, VALUE_NAME);
        close(key);
        value.is_some_and(|text| !text.is_empty())
    }

    pub fn register_url_protocols() -> Result<(), String> {
        let command = format!("\"{}\" \"%1\"", exe_path()?);
        for scheme in ["tg", "telegram"] {
            let root = create_key(&format!(r"Software\Classes\{scheme}"))?;
            let root_result = set_sz(root, "URL Protocol", "")
                .and_then(|_| set_sz(root, "", &format!("RustGram ({scheme}:// links)")));
            close(root);
            root_result?;
            let command_key =
                create_key(&format!(r"Software\Classes\{scheme}\shell\open\command"))?;
            let command_result = set_sz(command_key, "", &command);
            close(command_key);
            command_result?;
        }
        Ok(())
    }

    pub fn url_protocols_registered() -> bool {
        let Ok(exe) = exe_path() else {
            return false;
        };
        let expected = format!("\"{exe}\" \"%1\"");
        ["tg", "telegram"].iter().all(|scheme| {
            let path = format!(r"Software\Classes\{scheme}\shell\open\command");
            let Ok(key) = open_key(&path, KEY_QUERY_VALUE) else {
                return false;
            };
            let value = query_sz(key, "");
            close(key);
            value.is_some_and(|command| command.eq_ignore_ascii_case(&expected))
        })
    }
}

#[cfg(windows)]
pub fn set_launch_on_startup(enabled: bool) -> Result<(), String> {
    registry::set_launch_on_startup(enabled)
}

#[cfg(not(windows))]
pub fn set_launch_on_startup(_enabled: bool) -> Result<(), String> {
    Err("Launch on startup requires Windows.".into())
}

#[cfg(windows)]
pub fn launch_on_startup_enabled() -> bool {
    registry::launch_on_startup_enabled()
}

#[cfg(not(windows))]
pub fn launch_on_startup_enabled() -> bool {
    false
}

#[cfg(windows)]
pub fn register_url_protocols() -> Result<(), String> {
    registry::register_url_protocols()
}

#[cfg(not(windows))]
pub fn register_url_protocols() -> Result<(), String> {
    Err("tg:// link registration requires Windows.".into())
}

#[cfg(windows)]
pub fn url_protocols_registered() -> bool {
    registry::url_protocols_registered()
}

#[cfg(not(windows))]
pub fn url_protocols_registered() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_settings_round_trip_defaults() {
        let settings = PlatformSettings::default();
        assert!(!settings.launch_on_startup);
        assert!(settings.notification_sound);
        assert!(settings.window.is_none());
        let value = serde_json::to_string(&settings).unwrap();
        let parsed: PlatformSettings = serde_json::from_str(&value).unwrap();
        assert_eq!(parsed, settings);
    }

    #[test]
    fn invalid_window_bounds_are_rejected() {
        let settings = PlatformSettings {
            window: Some(WindowRect {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                maximized: false,
            }),
            ..PlatformSettings::default()
        };
        assert!(settings.validate().is_err());
    }
}
