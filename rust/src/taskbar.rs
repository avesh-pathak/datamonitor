//! Taskbar geometry + fullscreen detection + Windows theme.
//! Port of `app/taskbar.js` (koffi/Win32 -> native `windows` crate).

#[derive(Debug, Clone, PartialEq)]
pub struct TaskbarGeometry {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
    pub notify_left: Option<i32>,
    pub start_left: Option<i32>,
}

#[cfg(target_os = "windows")]
pub use win_impl::{effective_dark, get_taskbar_geometry, should_hide_for_fullscreen, system_dark};
#[cfg(not(target_os = "windows"))]
pub fn get_taskbar_geometry() -> Option<TaskbarGeometry> {
    None
}
#[cfg(not(target_os = "windows"))]
pub fn should_hide_for_fullscreen() -> bool {
    false
}
#[cfg(not(target_os = "windows"))]
pub fn system_dark() -> bool {
    true
}
#[cfg(not(target_os = "windows"))]
pub fn effective_dark(_setting: &str) -> bool {
    true
}

#[cfg(target_os = "windows")]
mod win_impl {
    use super::TaskbarGeometry;
    use std::mem;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::System::Registry::*;
    use windows::Win32::UI::Shell::SHQueryUserNotificationState;
    use windows::Win32::UI::WindowsAndMessaging::*;

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn find_window(class: &str) -> HWND {
        let wide = utf16(class);
        unsafe { FindWindowW(PCWSTR(wide.as_ptr()), PCWSTR::null()).unwrap_or_default() }
    }

    fn find_child(parent: HWND, class: &str) -> HWND {
        let wide = utf16(class);
        unsafe {
            FindWindowExW(Some(parent), None, PCWSTR(wide.as_ptr()), PCWSTR::null())
                .unwrap_or_default()
        }
    }

    fn window_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
        if hwnd.is_invalid() {
            return None;
        }
        unsafe {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return None;
            }
            Some((r.left, r.top, r.right, r.bottom))
        }
    }

    pub fn get_taskbar_geometry() -> Option<TaskbarGeometry> {
        let tray = find_window("Shell_TrayWnd");
        if tray.is_invalid() || unsafe { !IsWindow(Some(tray)).as_bool() } {
            return None;
        }
        let (left, top, right, bottom) = window_rect(tray)?;
        let height = bottom - top;
        let width = right - left;
        if height <= 0 || width <= 0 {
            return None;
        }
        let notify_left = window_rect(find_child(tray, "TrayNotifyWnd"))
            .map(|r| r.0)
            .filter(|l| *l > left);
        let start_left = window_rect(find_child(tray, "Start")).map(|r| r.0).filter(|l| *l > left);
        Some(TaskbarGeometry {
            left,
            top,
            right,
            bottom,
            width,
            height,
            notify_left,
            start_left,
        })
    }

    pub fn should_hide_for_fullscreen() -> bool {
        unsafe {
            let Ok(state) = SHQueryUserNotificationState() else {
                return false;
            };
            // QUNS_NOT_PRESENT 1, BUSY 2, RUNNING_D3D_FULL_SCREEN 3, PRESENTATION_MODE 4, QUIET_TIME 6
            matches!(state.0, 1 | 2 | 3 | 4 | 6)
        }
    }

    /// Windows app theme: HKCU\...\Themes\Personalize\AppsUseLightTheme (0 = dark).
    pub fn system_dark() -> bool {
        unsafe {
            let mut hkey = HKEY::default();
            let sub = HSTRING::from(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
            );
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                Some(0),
                KEY_READ,
                &mut hkey,
            )
            .is_err()
            {
                return true;
            }
            let name = HSTRING::from("AppsUseLightTheme");
            let mut value: u32 = 1;
            let mut bytes = mem::size_of_val(&value) as u32;
            let rc = RegQueryValueExW(
                hkey,
                windows::core::PCWSTR(name.as_ptr()),
                None,
                None,
                Some(std::ptr::addr_of_mut!(value) as *mut u8),
                Some(&mut bytes),
            );
            let _ = RegCloseKey(hkey);
            if rc.is_err() {
                return true;
            }
            value == 0
        }
    }

    pub fn effective_dark(setting: &str) -> bool {
        match setting {
            "dark" => true,
            "light" => false,
            _ => system_dark(),
        }
    }
}
