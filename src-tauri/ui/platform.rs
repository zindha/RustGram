//! Thin wrappers over the OS: system theme, idle time, and script font
//! fallbacks. Each Windows call has a no-op fallback for other platforms so the
//! rest of the UI stays platform-neutral.

#[cfg(windows)]
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

// Whether Windows is currently using dark app mode, for theme = "system".
// Reads AppsUseLightTheme (the "default app mode" setting); falls back to the
// DWM accent colorization luminance if the key is unavailable, and to light.
#[cfg(windows)]
pub(crate) fn system_prefers_dark() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = to_wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: pointers reference valid, correctly sized locals.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut _,
            &mut size,
        )
    };
    if status == 0 {
        // AppsUseLightTheme: 0 = dark, 1 = light.
        return data == 0;
    }
    system_prefers_dark_dwm()
}

#[cfg(windows)]
fn system_prefers_dark_dwm() -> bool {
    use windows_sys::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut color: u32 = 0;
    let mut opaque: windows_sys::core::BOOL = 0;
    // SAFETY: out-parameters are valid for the duration of the call.
    let ok = unsafe { DwmGetColorizationColor(&mut color, &mut opaque) } == 0;
    if !ok {
        return false;
    }
    let r = ((color >> 16) & 0xFF) as f32;
    let g = ((color >> 8) & 0xFF) as f32;
    let b = (color & 0xFF) as f32;
    // Rec. 601 luma; the threshold matches Windows' perceived-dark boundary.
    (0.299 * r + 0.587 * g + 0.114 * b) < 128.0
}

#[cfg(not(windows))]
pub(crate) fn system_prefers_dark() -> bool {
    false
}

// Seconds since the last keyboard/mouse input anywhere on the system, via
// GetLastInputInfo. Used to enforce the app-lock auto-lock delay.
#[cfg(windows)]
pub(crate) fn windows_idle_seconds() -> u64 {
    #[repr(C)]
    struct LastInputInfo {
        cb_size: u32,
        dw_time: u32,
    }
    extern "system" {
        fn GetLastInputInfo(info: *mut LastInputInfo) -> i32;
        fn GetTickCount64() -> u64;
    }
    let mut info = LastInputInfo {
        cb_size: std::mem::size_of::<LastInputInfo>() as u32,
        dw_time: 0,
    };
    // SAFETY: `info` is a valid, correctly sized LASTINPUTINFO for the call.
    let ok = unsafe { GetLastInputInfo(&mut info) };
    if ok == 0 {
        return 0;
    }
    // SAFETY: GetTickCount64 takes no arguments and has no preconditions.
    let now = unsafe { GetTickCount64() };
    now.saturating_sub(u64::from(info.dw_time)) / 1000
}

#[cfg(not(windows))]
pub(crate) fn windows_idle_seconds() -> u64 {
    0
}

// Register OS fonts that cover non-Latin scripts as script fallbacks so Tamil,
// Hindi, Telugu, and Bengali text renders even when the chosen UI/chat font
// (e.g. Segoe UI) has no Indic glyphs. Slint's generic fallback chain resolves
// to the system UI font, which does not cover these scripts.
pub(crate) fn register_script_fallbacks() {
    use slint::fontique_012::fontique;
    let mut collection = slint::fontique_012::shared_collection();
    // Windows ships Nirmala UI (Nirmala.ttc) covering all Indic scripts.
    const INDIC_FAMILIES: &[&str] = &["Nirmala UI", "Nirmala UI Semilight"];
    // ISO 15924 tags: Tamil, Devanagari, Telugu, Bengali, Gujarati, Kannada,
    // Malayalam, Gurmukhi, Oriya, Sinhala, plus the generic Indic-block runs.
    const SCRIPTS: &[[u8; 4]] = &[
        *b"Taml", *b"Deva", *b"Telu", *b"Beng", *b"Gujr", *b"Knda", *b"Mlym", *b"Guru", *b"Orya",
        *b"Sinh",
    ];
    let families: Vec<_> = INDIC_FAMILIES
        .iter()
        .filter_map(|name| collection.family_id(name))
        .collect();
    if families.is_empty() {
        return;
    }
    for script in SCRIPTS {
        collection.append_fallbacks(
            fontique::FallbackKey::new(fontique::Script::from_bytes(*script), None),
            families.iter().copied(),
        );
    }
}

// Config and data directories for RustGram, under the per-user AppData
// folders on Windows.

pub(crate) fn app_dirs() -> (std::path::PathBuf, std::path::PathBuf) {
    let config_base = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let data_base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    (
        config_base.join("com.rustgram.desktop"),
        data_base.join("com.rustgram.desktop"),
    )
}
