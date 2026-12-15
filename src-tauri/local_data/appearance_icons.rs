//! Window/taskbar icon packs, applied at runtime through Win32.
//!
//! Slint 1.19 has no supported API for setting a window icon, so we set it the
//! way any Win32 app does: find our own top-level window and send `WM_SETICON`.
//! The icon files are embedded and materialized to the app data dir once, then
//! loaded with `LoadImageW` (which needs a file path, not bytes).

use std::path::PathBuf;

struct IconPack {
    name: &'static str,
    /// Multi-size `.ico` bytes.
    ico: &'static [u8],
}

fn icon_pack(pack: &str) -> Result<IconPack, String> {
    let (name, ico) = match pack {
        "classic" => ("classic", include_bytes!("../icons/packs/classic.ico")),
        "emerald" => ("emerald", include_bytes!("../icons/packs/emerald.ico")),
        "amber" => ("amber", include_bytes!("../icons/packs/amber.ico")),
        _ => return Err("Unknown icon pack.".into()),
    };
    Ok(IconPack {
        name,
        ico: ico.as_slice(),
    })
}

/// Materializes the pack's `.ico` into `dir`, returning its path. Reuses the file
/// when it already matches, so repeated applies do not rewrite.
fn ensure_icon_file(dir: &std::path::Path, pack: &IconPack) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|_| "Could not create the app icon folder.".to_owned())?;
    let path = dir.join(format!("{}-v1.ico", pack.name));
    let matches = std::fs::read(&path)
        .map(|existing| existing == pack.ico)
        .unwrap_or(false);
    if !matches {
        use std::io::Write;
        let mut temporary = tempfile::NamedTempFile::new_in(dir)
            .map_err(|_| "Could not create the shortcut icon file.".to_owned())?;
        temporary
            .write_all(pack.ico)
            .and_then(|_| temporary.as_file().sync_all())
            .map_err(|_| "Could not write the icon file.".to_owned())?;
        // Replace any prior (possibly stale) file atomically.
        let _ = std::fs::remove_file(&path);
        temporary
            .persist(&path)
            .map_err(|_| "Could not save the icon file.".to_owned())?;
    }
    Ok(path)
}

#[cfg(windows)]
pub fn apply(dir: &std::path::Path, pack: &str) -> Result<(), String> {
    let artwork = icon_pack(pack)?;
    let icon_path = ensure_icon_file(dir, &artwork)?;
    win32::set_process_window_icons(&icon_path)
}

#[cfg(not(windows))]
pub fn apply(_dir: &std::path::Path, _pack: &str) -> Result<(), String> {
    Err("Icon packs require Windows.".into())
}

#[cfg(windows)]
mod win32 {
    use std::path::Path;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, EnumWindows, GetSystemMetrics, GetWindowThreadProcessId, LoadImageW,
        SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE, SM_CXICON,
        SM_CXSMICON, WM_SETICON,
    };

    fn wide(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Loads an icon from the `.ico` file at the given system-metric size.
    fn load_icon(path: &Path, size: i32) -> Option<*mut core::ffi::c_void> {
        let path = wide(path);
        // SAFETY: the wide path is NUL-terminated and lives for the call.
        let handle = unsafe {
            LoadImageW(
                std::ptr::null_mut(),
                path.as_ptr(),
                IMAGE_ICON,
                size,
                size,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            )
        };
        (!handle.is_null()).then_some(handle)
    }

    fn apply(hwnd: HWND, path: &Path) -> Result<(), String> {
        let big_size = unsafe { GetSystemMetrics(SM_CXICON) };
        let small_size = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let big =
            load_icon(path, big_size).ok_or_else(|| "Could not load the icon file.".to_owned())?;
        let small = load_icon(path, small_size).ok_or_else(|| {
            unsafe { DestroyIcon(big) };
            "Could not load the small icon file.".to_owned()
        })?;
        // The window keeps references to both icons; it owns their lifetime.
        unsafe {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, big as LPARAM);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, small as LPARAM);
        }
        Ok(())
    }

    struct EnumContext {
        process: u32,
        path: std::path::PathBuf,
        found: bool,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: lparam is the &mut EnumContext we passed to EnumWindows.
        let context = unsafe { &mut *(lparam as *mut EnumContext) };
        let mut process = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut process) };
        if process == context.process {
            if apply(hwnd, &context.path).is_ok() {
                context.found = true;
            }
        }
        1 // keep enumerating: several top-level windows may belong to the process
    }

    pub fn set_process_window_icons(path: &Path) -> Result<(), String> {
        let mut context = EnumContext {
            process: std::process::id(),
            path: path.to_path_buf(),
            found: false,
        };
        // SAFETY: the callback and context outlive the synchronous enumeration.
        unsafe {
            EnumWindows(Some(enum_cb), &mut context as *mut EnumContext as LPARAM);
        }
        if context.found {
            Ok(())
        } else {
            Err("RustGram's window is not available to apply the icon.".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_resolve_and_write_valid_ico_files() {
        let dir = tempfile::tempdir().unwrap();
        for pack in ["classic", "emerald", "amber"] {
            let artwork = icon_pack(pack).unwrap();
            assert!(artwork.ico.len() > 1000);
            // ICO: reserved 0, type 1, count >= 1.
            assert_eq!(&artwork.ico[0..4], &[0, 0, 1, 0]);
            let path = ensure_icon_file(dir.path(), &artwork).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(bytes, artwork.ico);
            // Second call is a no-op and still valid.
            let again = ensure_icon_file(dir.path(), &artwork).unwrap();
            assert_eq!(again, path);
        }
        for invalid in ["", "Classic", "../classic", "blue"] {
            assert!(icon_pack(invalid).is_err());
        }
    }
}
