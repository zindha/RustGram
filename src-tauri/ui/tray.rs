//! Windows tray icon: a dedicated Win32 thread with its own message loop,
//! a context menu (open/quit), an unread-count tooltip, and close-to-tray
//! handling. Other platforms get no-op stubs.
use std::sync::Mutex;

use crate::platform::app_dirs;
use crate::AppWindow;
use slint::{ComponentHandle, Weak};

pub(crate) static CLOSE_TO_TRAY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
const TRAY_CALLBACK: u32 = 0x0401;
#[cfg(windows)]
const TRAY_CMD_OPEN: usize = 1001;
#[cfg(windows)]
const TRAY_CMD_QUIT: usize = 1002;

#[cfg(windows)]
struct TrayHandle {
    hwnd: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
static TRAY_STATE: Mutex<Option<TrayHandle>> = Mutex::new(None);
#[cfg(windows)]
static TRAY_UI: Mutex<Option<Weak<AppWindow>>> = Mutex::new(None);

#[cfg(windows)]
fn tray_show_window() {
    let ui_weak = TRAY_UI.lock().ok().and_then(|slot| slot.clone());
    if let Some(weak) = ui_weak {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.window().show();
                rustgram::local_data::platform::focus_own_window();
            }
        });
    }
}

#[cfg(windows)]
fn tray_quit() {
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
}

#[cfg(windows)]
unsafe fn tray_context_menu(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, SetForegroundWindow,
        TrackPopupMenu, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    };
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let open_text: Vec<u16> = "Open RustGram".encode_utf16().chain([0]).collect();
    let quit_text: Vec<u16> = "Quit RustGram".encode_utf16().chain([0]).collect();
    AppendMenuW(menu, MF_STRING, TRAY_CMD_OPEN, open_text.as_ptr());
    AppendMenuW(menu, MF_STRING, TRAY_CMD_QUIT, quit_text.as_ptr());
    let mut point = POINT { x: 0, y: 0 };
    GetCursorPos(&mut point);
    SetForegroundWindow(hwnd);
    let command = TrackPopupMenu(
        menu,
        TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
        point.x,
        point.y,
        0,
        hwnd,
        std::ptr::null_mut(),
    );
    DestroyMenu(menu);
    if command as usize == TRAY_CMD_OPEN {
        tray_show_window();
    } else if command as usize == TRAY_CMD_QUIT {
        tray_quit();
    }
}

#[cfg(windows)]
unsafe extern "system" fn tray_wndproc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, PostQuitMessage, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK,
        WM_RBUTTONUP,
    };
    match msg {
        TRAY_CALLBACK => {
            let mouse = (lparam as usize & 0xffff) as u32;
            if mouse == WM_LBUTTONDBLCLK {
                tray_show_window();
            } else if mouse == WM_RBUTTONUP {
                unsafe { tray_context_menu(hwnd) };
            }
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(windows)]
fn tray_load_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        LoadIconW, LoadImageW, IDI_APPLICATION, IMAGE_ICON, LR_LOADFROMFILE,
    };
    let base = app_dirs().1.join("appearance-icons");
    if let Ok(entries) = std::fs::read_dir(&base) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_ico = path.extension().map(|ext| ext == "ico").unwrap_or(false);
            if is_ico && path.to_string_lossy().contains("classic") {
                #[cfg(windows)]
                let wide: Vec<u16> = {
                    use std::os::windows::ffi::OsStrExt;
                    path.as_os_str().encode_wide().chain([0]).collect()
                };
                let icon = unsafe {
                    LoadImageW(
                        std::ptr::null_mut(),
                        wide.as_ptr(),
                        IMAGE_ICON,
                        32,
                        32,
                        LR_LOADFROMFILE,
                    )
                };
                if !icon.is_null() {
                    return icon;
                }
            }
        }
    }
    unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
}

#[cfg(windows)]
fn tray_copy_tip(data: &mut windows_sys::Win32::UI::Shell::NOTIFYICONDATAW, text: &str) {
    let units: Vec<u16> = text.encode_utf16().take(127).collect();
    data.szTip[..units.len()].copy_from_slice(&units);
}

#[cfg(windows)]
fn tray_thread_main() -> Result<windows_sys::Win32::Foundation::HWND, String> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_SETVERSION,
        NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, RegisterClassW, HWND_MESSAGE, WNDCLASSW,
    };
    let class_name: Vec<u16> = "RustGramTray".encode_utf16().chain([0]).collect();
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let mut window_class: WNDCLASSW = unsafe { std::mem::zeroed() };
    window_class.lpfnWndProc = Some(tray_wndproc);
    window_class.hInstance = instance;
    window_class.lpszClassName = class_name.as_ptr();
    unsafe { RegisterClassW(&window_class) };
    let hwnd: HWND = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err("Could not create the tray window.".into());
    }
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = TRAY_CALLBACK;
    data.hIcon = tray_load_icon();
    tray_copy_tip(&mut data, "RustGram");
    if (unsafe { Shell_NotifyIconW(NIM_ADD, &data) }) == 0 {
        unsafe { DestroyWindow(hwnd) };
        return Err("Could not add the tray icon.".into());
    }
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    Ok(hwnd)
}

#[cfg(windows)]
pub(crate) fn tray_start(ui_weak: Weak<AppWindow>) -> Result<(), String> {
    {
        let mut slot = TRAY_UI
            .lock()
            .map_err(|_| "Tray state lock failed.".to_owned())?;
        *slot = Some(ui_weak);
    }
    {
        let state = TRAY_STATE
            .lock()
            .map_err(|_| "Tray state lock failed.".to_owned())?;
        if state.is_some() {
            return Ok(());
        }
    }
    let (sender, receiver) = std::sync::mpsc::channel::<Result<usize, String>>();
    let thread = std::thread::spawn(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, TranslateMessage, MSG,
        };
        let _ = sender.send(tray_thread_main().map(|hwnd| hwnd as usize));
        let mut message: MSG = unsafe { std::mem::zeroed() };
        loop {
            let result = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
            if result <= 0 {
                break;
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    });
    match receiver.recv() {
        Ok(Ok(hwnd)) => {
            let mut state = TRAY_STATE
                .lock()
                .map_err(|_| "Tray state lock failed.".to_owned())?;
            *state = Some(TrayHandle {
                hwnd,
                thread: Some(thread),
            });
            Ok(())
        }
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => {
            let _ = thread.join();
            Err("The tray thread stopped.".into())
        }
    }
}

#[cfg(windows)]
pub(crate) fn tray_stop() {
    let handle = TRAY_STATE.lock().ok().and_then(|mut slot| slot.take());
    if let Some(mut handle) = handle {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        unsafe {
            PostMessageW(handle.hwnd as *mut std::ffi::c_void, WM_CLOSE, 0, 0);
        }
        if let Some(thread) = handle.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
pub(crate) fn tray_set_tooltip(text: &str) {
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_TIP, NIM_MODIFY, NOTIFYICONDATAW};
    let hwnd = {
        let Ok(state) = TRAY_STATE.lock() else {
            return;
        };
        match state.as_ref() {
            Some(handle) => handle.hwnd,
            None => return,
        }
    };
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd as *mut std::ffi::c_void;
    data.uID = 1;
    data.uFlags = NIF_TIP;
    tray_copy_tip(&mut data, text);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

#[cfg(not(windows))]
fn tray_start(_ui_weak: Weak<AppWindow>) -> Result<(), String> {
    Err("The system tray requires Windows.".into())
}

#[cfg(not(windows))]
pub(crate) fn tray_stop() {}

#[cfg(not(windows))]
pub(crate) fn tray_set_tooltip(_text: &str) {}
