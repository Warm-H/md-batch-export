//! Win32 系统集成：圆角窗口、单实例互斥体、原生弹窗、CLI 控制台附着与资源管理器打开。
use crate::typora::process::CREATE_NO_WINDOW;
use std::os::windows::process::CommandExt;

#[repr(C)]
struct WRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: isize, attr: u32, pv: *const u8, cb: u32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> isize;
    fn DeleteObject(o: isize) -> i32;
}

extern "system" {
    fn SetWindowRgn(hwnd: isize, hrgn: isize, redraw: i32) -> i32;
    fn GetWindowRect(hwnd: isize, r: *mut WRect) -> i32;
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Win11 原生圆角；返回 true 表示系统支持
pub fn dwm_round(hwnd: isize) -> bool {
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: i32 = 2;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &DWMWCP_ROUND as *const i32 as *const u8,
            4,
        ) == 0
    }
}

/// Win10 退路：裁剪圆角窗口区域
pub fn region_round(hwnd: isize, maximized: bool) {
    unsafe {
        if maximized {
            SetWindowRgn(hwnd, 0, 1);
            return;
        }
        let mut r = WRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut r) == 0 {
            return;
        }
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w <= 4 || h <= 4 {
            return;
        }
        let d = 26;
        let hrgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
        if hrgn != 0 && SetWindowRgn(hwnd, hrgn, 1) == 0 {
            DeleteObject(hrgn);
        }
    }
}

pub fn hwnd_of(frame: &eframe::Frame) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

pub fn say_box(text: &str, caption: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND,
    };
    let t = wide(text);
    let c = wide(caption);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
        );
    }
}

/// 单实例保护（命名互斥体）
pub fn single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name = wide("Local\\TyporaBatchExportRS_SingleInstance");
    let h = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    if h.is_null() {
        return true;
    }
    unsafe { GetLastError() != ERROR_ALREADY_EXISTS }
}

/// 在 `#![windows_subsystem = "windows"]` 下运行 CLI 时附着父终端。
/// 若标准输出已被重定向到管道或文件，则保留原句柄不覆盖。
pub fn attach_parent_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub fn open_path(p: &str) {
    if p.trim().is_empty() {
        return;
    }
    let _ = std::process::Command::new("explorer")
        .arg(p)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}
