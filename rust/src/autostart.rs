//! "Start at login" without touching the registry: create/remove a normal
//! shortcut in the user's Startup folder
//! (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\Data Monitor.lnk`).
//!
//! This keeps the original app's promise — the only things written outside
//! the app folder are `settings.json` and (if the user opts in) this shortcut.

#[cfg(target_os = "windows")]
pub use win_impl::{enabled, set, shortcut_path};

/// True when a Startup shortcut for this app exists.
#[cfg(not(target_os = "windows"))]
pub fn enabled() -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn set(_on: bool) -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn shortcut_path() -> Option<std::path::PathBuf> {
    None
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::path::PathBuf;
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::IShellLinkW;

    /// {00021401-0000-0000-C000-000000000046} — ShellLink coclass.
    const CLSID_SHELL_LINK: windows::core::GUID =
        windows::core::GUID::from_u128(0x0002_1401_0000_0000_c000_0000_0000_0046);

    pub fn shortcut_path() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA")?;
        Some(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Startup")
                // Distinct name on purpose: never collide with (or delete)
                // a shortcut the Electron build or the user created.
                .join("Data Monitor (Rust).lnk"),
        )
    }

    pub fn enabled() -> bool {
        shortcut_path().is_some_and(|p| p.exists())
    }

    /// Enable/disable the Startup shortcut. Returns whether the requested
    /// state is now in place.
    pub fn set(on: bool) -> bool {
        let Some(path) = shortcut_path() else {
            return false;
        };
        if !on {
            let _ = std::fs::remove_file(&path);
            return !path.exists();
        }
        if path.exists() {
            return true;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }

        unsafe {
            // tao already initialized COM on the UI thread; a second init
            // returning RPC_E_CHANGED_MODE is harmless here.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let Ok(link) = CoCreateInstance::<_, IShellLinkW>(
                &CLSID_SHELL_LINK,
                None,
                CLSCTX_INPROC_SERVER,
            ) else {
                return false;
            };
            let exe_h = HSTRING::from(exe.to_string_lossy().to_string());
            if link.SetPath(&exe_h).is_err() {
                return false;
            }
            let desc = HSTRING::from("Data Monitor — taskbar network speed and data usage");
            let _ = link.SetDescription(&desc);
            if let Some(dir) = exe.parent() {
                let dir_h = HSTRING::from(dir.to_string_lossy().to_string());
                let _ = link.SetWorkingDirectory(&dir_h);
            }
            let _ = link.SetIconLocation(&exe_h, 0);

            let Ok(file) = link.cast::<IPersistFile>() else {
                return false;
            };
            let path_h = HSTRING::from(path.to_string_lossy().to_string());
            if file.Save(&path_h, true).is_err() {
                return false;
            }
        }
        path.exists()
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    #[test]
    fn shortcut_path_points_at_startup_folder() {
        let p = super::shortcut_path().expect("APPDATA set");
        assert!(p.to_string_lossy().contains("Startup"));
        assert!(p.to_string_lossy().ends_with("Data Monitor (Rust).lnk"));
    }
}
