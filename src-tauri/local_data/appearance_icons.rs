use native_host::Manager;

const TRAY_ID: &str = "rustgram-appearance";

struct IconPack {
    name: &'static str,
    rgba: &'static [u8; 64 * 64 * 4],
    #[cfg(windows)]
    ico: &'static [u8],
}

fn icon_pack(pack: &str) -> Result<IconPack, String> {
    let (name, rgba, ico): (_, &[u8; 64 * 64 * 4], &[u8]) = match pack {
        "classic" => ("classic", include_bytes!("../icons/packs/classic.rgba"), include_bytes!("../icons/packs/classic.ico")),
        "emerald" => ("emerald", include_bytes!("../icons/packs/emerald.rgba"), include_bytes!("../icons/packs/emerald.ico")),
        "amber" => ("amber", include_bytes!("../icons/packs/amber.rgba"), include_bytes!("../icons/packs/amber.ico")),
        _ => return Err("Unknown icon pack.".into()),
    };
    #[cfg(not(windows))]
    let _ = ico;
    Ok(IconPack { name, rgba, #[cfg(windows)] ico })
}

/// Applies only RustGram's own window, taskbar, and tray surfaces. It never
/// enumerates or edits shortcuts; Start menu updates require an explicit command.
pub fn apply(app: &native_host::AppHandle, pack: &str) -> Result<(), String> {
    use native_host::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let artwork = icon_pack(pack)?;
    let window = app.get_webview_window("main")
        .ok_or_else(|| "The main window is unavailable.".to_owned())?;
    window.set_icon(native_host::image::Image::new(artwork.rgba, 64, 64))
        .map_err(|_| "Could not apply the window/taskbar icon.".to_owned())?;
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        tray.set_icon(Some(native_host::image::Image::new(artwork.rgba, 64, 64)))
            .map_err(|_| "Could not apply the tray icon.".to_owned())?;
    } else {
        TrayIconBuilder::with_id(TRAY_ID)
            .icon(native_host::image::Image::new(artwork.rgba, 64, 64))
            .tooltip("RustGram")
            .on_tray_icon_event(|tray, event| {
                if matches!(event,
                    TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                    | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. }
                ) {
                    if let Some(window) = tray.app_handle().get_webview_window("main") {
                        if let Err(error) = window.show()
                            .and_then(|_| window.unminimize())
                            .and_then(|_| window.set_focus())
                        {
                            eprintln!("[appearance] restore window: {error}");
                        }
                    }
                }
            })
            .build(app)
            .map_err(|_| "Could not create the tray icon.".to_owned())?;
    }
    Ok(())
}

/// Creates or updates RustGram's owned Start menu shortcut. This is deliberately
/// separate from `apply` so changing a display setting never silently mutates the
/// user's Start menu. Installer and user-pinned shortcuts are never modified.
pub fn install_shortcut(app: &native_host::AppHandle, pack: &str) -> Result<(), String> {
    let artwork = icon_pack(pack)?;
    #[cfg(windows)]
    {
        let data = app.path().app_local_data_dir()
            .map_err(|_| "Could not locate the app icon folder.".to_owned())?;
        // A dedicated STA owns every COM object. Nothing crosses apartments, and
        // CoUninitialize runs only after the ShellLink/IPersistFile objects drop.
        std::thread::spawn(move || windows_shortcut::install(&data, &artwork))
            .join()
            .map_err(|_| "Could not finish shortcut icon integration.".to_owned())??;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (app, artwork.name);
        Err("Start menu shortcuts require Windows.".into())
    }
}

#[cfg(windows)]
mod windows_shortcut {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHChangeNotify,
        SHGetKnownFolderPath, ShellLink, SHCNE_UPDATEITEM, SHCNF_PATHW, SLGP_RAWPATH,
    };

    const OWNER: &str = "RustGram application shortcut (com.rustgram.desktop)";
    struct Apartment;
    impl Apartment {
        fn new() -> Result<Self, String> {
            // This is a fresh worker thread; a failed initialization must not be
            // paired with CoUninitialize (including RPC_E_CHANGED_MODE).
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
                .map_err(|_| "Could not initialize Windows shortcut integration.".to_owned())?;
            Ok(Self)
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) { unsafe { CoUninitialize() }; }
    }

    fn wide(path: &Path) -> Result<Vec<u16>, String> {
        let mut value: Vec<u16> = path.as_os_str().encode_wide().collect();
        if value.contains(&0) {
            return Err("The shortcut path contains an invalid character.".into());
        }
        value.push(0);
        Ok(value)
    }

    fn programs_folder() -> Result<PathBuf, String> {
        unsafe {
            let path = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)
                .map_err(|_| "Could not locate the Windows Start menu.".to_owned())?;
            // SHGetKnownFolderPath owns this UTF-16 allocation. Copy it losslessly
            // before freeing it, including when the user profile is not ASCII.
            let result = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
            CoTaskMemFree(Some(path.0.cast()));
            Ok(result)
        }
    }

    pub(super) fn install(data: &Path, artwork: &super::IconPack) -> Result<(), String> {
        let _apartment = Apartment::new()?;
        let folder = data.join("appearance-icons");
        std::fs::create_dir_all(&folder)
            .map_err(|_| "Could not create the app icon folder.".to_owned())?;
        let icon = folder.join(format!("{}-v1.ico", artwork.name));
        if !icon.exists() {
            use std::io::Write;
            let mut temporary = tempfile::NamedTempFile::new_in(&folder)
                .map_err(|_| "Could not create the shortcut icon file.".to_owned())?;
            temporary.write_all(artwork.ico).and_then(|_| temporary.as_file().sync_all())
                .map_err(|_| "Could not write the shortcut icon file.".to_owned())?;
            temporary.persist_noclobber(&icon)
                .map_err(|_| "Could not save the shortcut icon file.".to_owned())?;
        } else if std::fs::read(&icon).map_err(|_| "Could not read the shortcut icon file.".to_owned())? != artwork.ico {
            return Err("The app icon file has changed; the shortcut was not modified.".into());
        }
        let directory = programs_folder()?.join("RustGram");
        std::fs::create_dir_all(&directory)
            .map_err(|_| "Could not create the RustGram Start menu folder.".to_owned())?;
        let executable = std::env::current_exe()
            .map_err(|_| "Could not locate the RustGram executable.".to_owned())?;
        update(&directory.join("RustGram.lnk"), &icon, &executable)
    }

    fn text(buffer: &[u16]) -> String {
        String::from_utf16_lossy(&buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())])
    }

    fn owned(link: &IShellLinkW, executable: &Path) -> Result<bool, String> {
        let mut description = [0u16; 256];
        let mut target = vec![0u16; 32768];
        unsafe {
            link.GetDescription(&mut description)
                .map_err(|_| "Could not inspect the existing shortcut.".to_owned())?;
            link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
                .map_err(|_| "Could not inspect the shortcut target.".to_owned())?;
        }
        let target = &target[..target.iter().position(|&c| c == 0).unwrap_or(target.len())];
        Ok(text(&description) == OWNER && PathBuf::from(std::ffi::OsString::from_wide(target)) == executable)
    }

    fn update(destination: &Path, icon: &Path, executable: &Path) -> Result<(), String> {
        let path = wide(destination)?;
        let icon_path = wide(icon)?;
        let exe_path = wide(executable)?;
        let owner: Vec<u16> = OWNER.encode_utf16().chain(Some(0)).collect();
        let working = wide(executable.parent().ok_or_else(|| "The executable folder is unavailable.".to_owned())?)?;
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Could not create a Windows shortcut.".to_owned())?;
        let file: IPersistFile = link.cast()
            .map_err(|_| "Could not access Windows shortcut persistence.".to_owned())?;
        let existed = destination.exists();
        if existed {
            // An exact app marker AND the current executable are both required.
            // Merely being named RustGram never makes a user's shortcut ours.
            unsafe { file.Load(PCWSTR(path.as_ptr()), STGM_READ) }
                .map_err(|_| "An existing Start menu file was left unchanged.".to_owned())?;
            if !owned(&link, executable)? {
                return Err("An existing shortcut is not owned by this RustGram installation; it was left unchanged.".into());
            }
        }
        unsafe {
            link.SetPath(PCWSTR(exe_path.as_ptr()))
                .and_then(|_| link.SetWorkingDirectory(PCWSTR(working.as_ptr())))
                .and_then(|_| link.SetDescription(PCWSTR(owner.as_ptr())))
                .and_then(|_| link.SetIconLocation(PCWSTR(icon_path.as_ptr()), 0))
                .map_err(|_| "Could not configure the RustGram shortcut.".to_owned())?;
        }
        let temporary = tempfile::Builder::new().suffix(".lnk")
            .tempfile_in(destination.parent().ok_or_else(|| "The shortcut folder is unavailable.".to_owned())?)
            .map_err(|_| "Could not create a temporary shortcut.".to_owned())?
            .into_temp_path();
        let temporary_path = wide(&temporary)?;
        unsafe { file.Save(PCWSTR(temporary_path.as_ptr()), true) }
            .map_err(|_| "Could not save the RustGram shortcut.".to_owned())?;
        // Release ShellLink's file state before atomically moving the file.
        drop(file);
        drop(link);
        if existed {
            temporary.persist(destination)
                .map_err(|_| "Could not replace the RustGram-owned shortcut.".to_owned())?;
        } else {
            temporary.persist_noclobber(destination)
                .map_err(|_| "The shortcut destination changed; it was left unchanged.".to_owned())?;
        }
        unsafe { SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW, Some(path.as_ptr().cast()), None) };
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn owned_shortcut_icon_updates_but_unrelated_shortcuts_remain_untouched() {
            std::thread::spawn(|| {
                let _apartment = Apartment::new().unwrap();
                let folder = tempfile::tempdir().unwrap();
                let destination = folder.path().join("RustGram.lnk");
                let executable = std::env::current_exe().unwrap();
                let classic = folder.path().join("classic.ico");
                let emerald = folder.path().join("emerald.ico");
                std::fs::write(&classic, super::super::icon_pack("classic").unwrap().ico).unwrap();
                std::fs::write(&emerald, super::super::icon_pack("emerald").unwrap().ico).unwrap();
                update(&destination, &classic, &executable).unwrap();
                update(&destination, &emerald, &executable).unwrap();
                let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
                let file: IPersistFile = link.cast().unwrap();
                let path = wide(&destination).unwrap();
                unsafe { file.Load(PCWSTR(path.as_ptr()), STGM_READ) }.unwrap();
                assert!(owned(&link, &executable).unwrap());
                let mut selected = vec![0u16; 32768];
                let mut index = -1;
                unsafe { link.GetIconLocation(&mut selected, &mut index) }.unwrap();
                assert_eq!(PathBuf::from(text(&selected)), emerald);
                assert_eq!(index, 0);
                let description: Vec<u16> = "User-owned shortcut".encode_utf16().chain(Some(0)).collect();
                unsafe {
                    link.SetDescription(PCWSTR(description.as_ptr())).unwrap();
                    file.Save(PCWSTR(path.as_ptr()), true).unwrap();
                }
                drop(file);
                drop(link);
                let before = std::fs::read(&destination).unwrap();
                assert!(update(&destination, &classic, &executable).is_err());
                assert_eq!(std::fs::read(&destination).unwrap(), before);
                std::fs::write(&destination, b"not a shell link").unwrap();
                assert!(update(&destination, &classic, &executable).is_err());
                assert_eq!(std::fs::read(&destination).unwrap(), b"not a shell link");
            }).join().unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn all_pack_ico_assets_load_at_taskbar_and_shortcut_sizes() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DestroyIcon, LoadImageW, IMAGE_ICON, LR_LOADFROMFILE,
        };
        let directory = tempfile::Builder::new().prefix("RustGram-العربية-").tempdir().unwrap();
        for pack in ["classic", "emerald", "amber"] {
            let path = directory.path().join(format!("{pack}.ico"));
            std::fs::write(&path, icon_pack(pack).unwrap().ico).unwrap();
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            for size in [16, 24, 32, 48, 64, 128, 256] {
                let handle = unsafe {
                    LoadImageW(std::ptr::null_mut(), wide.as_ptr(), IMAGE_ICON, size, size, LR_LOADFROMFILE)
                };
                assert!(!handle.is_null(), "{pack} icon failed to load at {size}px");
                assert_ne!(unsafe { DestroyIcon(handle) }, 0);
            }
        }
    }

    #[test]
    fn packs_have_transparent_edges_and_legible_plane_artwork() {
        for pack in ["classic", "emerald", "amber"] {
            let icon = icon_pack(pack).unwrap();
            let pixel = |x: usize, y: usize| &icon.rgba[(y * 64 + x) * 4..(y * 64 + x + 1) * 4];
            assert_eq!(pixel(0, 0)[3], 0);
            assert_eq!(pixel(40, 35), &[255, 255, 255, 255]);
            assert_eq!(pixel(32, 8)[3], 255);
            assert_ne!(&pixel(32, 8)[..3], &[255, 255, 255]);
        }
        for invalid in ["", "Classic", "../classic", "blue"] {
            assert!(icon_pack(invalid).is_err());
        }
    }
}
