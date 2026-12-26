//! Small Win32 helpers used by the API layer. All functions are safe wrappers around
//! narrowly-scoped `unsafe` calls; failures are returned as `false`/`None` instead of panicking.

#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

/// A NUL-terminated UTF-16 buffer for Win32 wide-string APIs.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

fn shell_execute(verb: &str, target: &OsStr, params: Option<&OsStr>) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    pub const CREATE_NO_WINDOW: u32 = 0x08000000;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let verb_w = wide(verb);
    let target_w = wide(target);
    let params_w = params.map(wide);
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            target_w.as_ptr(),
            params_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    result as usize > 32
}

/// Open a URL or a file/folder with the user's default handler.
pub fn open_target(target: &str) -> bool {
    shell_execute("open", OsStr::new(target), None)
}

/// Open File Explorer at a folder.
pub fn open_folder(folder: &Path) -> bool {
    shell_execute("explore", folder.as_os_str(), None)
}

/// Open File Explorer with a file selected.
pub fn reveal_in_explorer(path: &Path) -> bool {
    let mut arg = OsString::from("/select,");
    arg.push(path.as_os_str());
    shell_execute("open", OsStr::new("explorer.exe"), Some(&arg))
}

/// Check whether the process token is elevated.
pub fn is_admin() -> bool {
    use windows_sys::Win32::UI::Shell::IsUserAnAdmin;
    unsafe { IsUserAnAdmin() != 0 }
}

/// Re-launch this executable with the `runas` verb. Returns true only when Windows accepted.
pub fn relaunch_elevated(extra_args: &[String]) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let params = extra_args
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let verb = wide("runas");
    let exe_w = wide(exe.as_os_str());
    let params_w = if params.is_empty() {
        None
    } else {
        Some(wide(&params))
    };
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            exe_w.as_ptr(),
            params_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    result as usize > 32
}

fn quote_arg(a: &str) -> String {
    if a.contains([' ', '\t', '"']) {
        format!("\"{}\"", a.replace('"', "\\\""))
    } else {
        a.to_string()
    }
}

/// Native yes/no question (used when quitting while jobs run).
pub fn confirm(title: &str, text: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO,
    };
    let title_w = wide(title);
    let text_w = wide(text);
    let r = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text_w.as_ptr(),
            title_w.as_ptr(),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    r == IDYES
}

/// Power / battery state from `GetSystemPowerStatus`.
#[derive(Debug, Clone, Default)]
pub struct PowerStatus {
    pub on_ac: bool,
    pub has_battery: bool,
    pub percent: Option<u8>,
    pub charging: Option<bool>,
    pub secs_left: Option<u32>,
}

pub fn power_status() -> PowerStatus {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetSystemPowerStatus(&mut s) } != 0;
    if !ok {
        return PowerStatus::default();
    }
    let has_battery = s.BatteryFlag & 128 == 0 && s.BatteryFlag != 255;
    let on_ac = s.ACLineStatus == 1;
    let percent = if s.BatteryLifePercent <= 100 {
        Some(s.BatteryLifePercent)
    } else {
        None
    };
    // BatteryFlag 8 = charging, 128 = no system battery
    let charging = if has_battery {
        Some(s.BatteryFlag & 8 != 0 || (on_ac && s.BatteryLifePercent == 100))
    } else {
        None
    };
    let secs_left = if s.BatteryLifeTime != u32::MAX && s.BatteryLifeTime > 0 {
        Some(s.BatteryLifeTime)
    } else {
        None
    };
    PowerStatus {
        on_ac,
        has_battery,
        percent,
        charging,
        secs_left,
    }
}

const HTLEFT: usize = 10;
const HTRIGHT: usize = 11;
const HTTOP: usize = 12;
const HTTOPLEFT: usize = 13;
const HTTOPRIGHT: usize = 14;
const HTBOTTOM: usize = 15;
const HTBOTTOMLEFT: usize = 16;
const HTBOTTOMRIGHT: usize = 17;
const HTCAPTION: usize = 2;

fn non_client_click(hwnd: isize, hit: usize) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_NCLBUTTONDOWN};
    let hwnd = hwnd as *mut core::ffi::c_void;
    unsafe {
        ReleaseCapture();
        PostMessageW(hwnd, WM_NCLBUTTONDOWN, hit, 0);
    }
}

/// Begin a native window move from the custom title bar.
pub fn drag_window(hwnd: isize) {
    non_client_click(hwnd, HTCAPTION);
}

/// Begin a native resize from one of the eight invisible edge handles.
pub fn resize_window(hwnd: isize, edge: &str) -> bool {
    let hit = match edge {
        "n" => HTTOP,
        "s" => HTBOTTOM,
        "w" => HTLEFT,
        "e" => HTRIGHT,
        "nw" => HTTOPLEFT,
        "ne" => HTTOPRIGHT,
        "sw" => HTBOTTOMLEFT,
        "se" => HTBOTTOMRIGHT,
        _ => return false,
    };
    non_client_click(hwnd, hit);
    true
}

/// Move a window with `SetWindowPos` (used for the widget window).
pub fn set_window_pos(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
    unsafe {
        SetWindowPos(
            hwnd as *mut core::ffi::c_void,
            std::ptr::null_mut(),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

/// Ask DWM to match the native title-bar frame to the page's light/dark mode.
pub fn set_dark_frame(hwnd: isize, dark: bool) -> bool {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let value: i32 = i32::from(dark);
    unsafe {
        let h = hwnd as windows_sys::Win32::Foundation::HWND;
        let hr = DwmSetWindowAttribute(
            h,
            20,
            (&value as *const i32).cast(),
            std::mem::size_of_val(&value) as u32,
        );
        if hr >= 0 {
            true
        } else {
            DwmSetWindowAttribute(
                h,
                19,
                (&value as *const i32).cast(),
                std::mem::size_of_val(&value) as u32,
            ) >= 0
        }
    }
}

/// Ask DWM for the native acrylic backdrop behind transparent WebView pixels (Windows 11+).
pub fn set_acrylic_backdrop(hwnd: isize) -> bool {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    };
    let backdrop = DWMSBT_TRANSIENTWINDOW;
    unsafe {
        DwmSetWindowAttribute(
            hwnd as windows_sys::Win32::Foundation::HWND,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&backdrop as *const i32).cast(),
            std::mem::size_of_val(&backdrop) as u32,
        ) >= 0
    }
}

/// Re-run native non-client layout after WebView2 reports that its client area is stale.
pub fn refresh_client(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    };
    unsafe {
        SetWindowPos(
            hwnd as _,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        ) != 0
    }
}

/// Set the Explorer taskbar progress overlay through ITaskbarList3.
pub fn taskbar_progress(hwnd: isize, state: &str, fraction: f64) -> bool {
    let state = state.to_string();
    std::thread::spawn(move || taskbar_progress_com(hwnd, &state, fraction))
        .join()
        .unwrap_or(false)
}

fn taskbar_progress_com(hwnd: isize, state: &str, fraction: f64) -> bool {
    use std::ffi::c_void;
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    const CLSID_TASKBAR: GUID = GUID {
        data1: 0x56FDF344,
        data2: 0xFD6D,
        data3: 0x11D0,
        data4: [0x95, 0x8A, 0x00, 0x60, 0x97, 0xC9, 0xA0, 0x90],
    };
    const IID_TASKBAR3: GUID = GUID {
        data1: 0xEA1AFB91,
        data2: 0x9E28,
        data3: 0x4B86,
        data4: [0x90, 0xE9, 0x9E, 0x9F, 0x8A, 0x5E, 0xEF, 0xFA],
    };
    let flag = match state {
        "normal" => 2i32,
        "indeterminate" => 1,
        "error" => 4,
        "paused" => 8,
        _ => 0,
    };
    unsafe {
        if CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return false;
        }
        let mut object: *mut c_void = std::ptr::null_mut();
        let created = CoCreateInstance(
            &CLSID_TASKBAR,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_TASKBAR3,
            &mut object,
        );
        if created < 0 || object.is_null() {
            CoUninitialize();
            return false;
        }
        let vtable = *(object as *mut *const *const c_void);
        type Init = unsafe extern "system" fn(*mut c_void) -> i32;
        type SetState = unsafe extern "system" fn(
            *mut c_void,
            windows_sys::Win32::Foundation::HWND,
            i32,
        ) -> i32;
        type SetValue = unsafe extern "system" fn(
            *mut c_void,
            windows_sys::Win32::Foundation::HWND,
            u64,
            u64,
        ) -> i32;
        let init: Init = std::mem::transmute(*vtable.add(3));
        let set_value: SetValue = std::mem::transmute(*vtable.add(9));
        let set_state: SetState = std::mem::transmute(*vtable.add(10));
        let h = hwnd as windows_sys::Win32::Foundation::HWND;
        let mut ok = init(object) >= 0;
        if ok && flag == 2 {
            let total = 10_000u64;
            ok = set_value(
                object,
                h,
                (fraction.clamp(0.0, 1.0) * total as f64).round() as u64,
                total,
            ) >= 0;
        }
        if ok {
            ok = set_state(object, h, flag) >= 0;
        }
        let release: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*vtable.add(2));
        release(object);
        CoUninitialize();
        ok
    }
}

/// Show/hide a window without changing its z-order.
pub fn show_window(hwnd: isize, show: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE, SW_SHOW};
    unsafe {
        ShowWindow(
            hwnd as *mut core::ffi::c_void,
            if show { SW_SHOW } else { SW_HIDE },
        );
    }
}

pub fn set_foreground_window(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    unsafe {
        ShowWindow(hwnd as *mut core::ffi::c_void, SW_RESTORE);
        SetForegroundWindow(hwnd as *mut core::ffi::c_void);
    }
}

/// Bring up Windows' touch keyboard (TabTip, or osk as a fallback).
pub fn show_touch_keyboard() -> bool {
    let tabtip = r"C:\Program Files\Common Files\microsoft shared\ink\TabTip.exe";
    if Path::new(tabtip).exists() && open_target(tabtip) {
        return true;
    }
    open_target("osk.exe")
}

/// First NUL-terminated UTF-16 units as a String (for fixed Win32 char buffers).
pub fn from_wide_until(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end])
        .to_string_lossy()
        .into_owned()
}

/// Convert a wide NUL-terminated string pointer to String.
pub unsafe fn from_wide_ptr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    OsString::from_wide(std::slice::from_raw_parts(ptr, len))
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_is_nul_terminated() {
        let w = wide("WatchTower");
        assert_eq!(w.last(), Some(&0));
        assert_eq!(w.len(), 11);
    }

    #[test]
    fn power_status_is_sane() {
        let p = power_status();
        if let Some(pct) = p.percent {
            assert!(pct <= 100);
        }
    }

    #[test]
    fn unknown_resize_edge_is_rejected() {
        assert!(!resize_window(0, "diagonal"));
    }
}
