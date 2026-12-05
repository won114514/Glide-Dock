//! Layered popup window creation and small coordinate helpers.

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, HBRUSH, ScreenToClient};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, FindWindowW, GW_HWNDPREV, GWL_EXSTYLE, GetCursorPos,
    GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HICON, HWND_MESSAGE, HWND_NOTOPMOST,
    HWND_TOPMOST, IDC_ARROW, IsWindow, LoadCursorW, RegisterClassW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageTimeoutW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA, WNDCLASSW, WNDPROC, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::error::{PlatformError, Result};

/// Registers a window class. Returns the module instance to use when creating
/// windows of that class.
pub fn register_class(name: &str, wndproc: WNDPROC) -> Result<HINSTANCE> {
    let module = unsafe { GetModuleHandleW(None) }.map_err(|error| PlatformError::win32(&error))?;
    let instance = HINSTANCE(module.0);
    let class_name = wide(name);
    let cursor =
        unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(|error| PlatformError::win32(&error))?;
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: wndproc,
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: HICON::default(),
        hCursor: cursor,
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
    };
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        // A second registration of the same class is harmless.
        let last = unsafe { windows::Win32::Foundation::GetLastError() };
        if last.0 != 1410 {
            return Err(PlatformError::Window(format!(
                "RegisterClassW failed for {name} (error {})",
                last.0
            )));
        }
    }
    Ok(instance)
}

/// Creates a popup window with per-pixel alpha. The window starts hidden.
pub fn create_layered_popup(
    instance: HINSTANCE,
    class_name: &str,
    title: &str,
    width: u32,
    height: u32,
) -> Result<HWND> {
    let class = wide(class_name);
    let title = wide(title);
    let ex_style: WINDOW_EX_STYLE = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let style: WINDOW_STYLE = WS_POPUP;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR::from_raw(class.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            style,
            0,
            0,
            width.max(1) as i32,
            height.max(1) as i32,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|error| PlatformError::win32(&error))?;

    Ok(hwnd)
}

/// Moves and resizes a layered window without changing its Z order or activation.
pub fn set_bounds(hwnd: HWND, x: i32, y: i32, width: u32, height: u32, show: bool) {
    let mut flags = SWP_NOACTIVATE | SWP_NOZORDER;
    if show {
        flags |= SWP_SHOWWINDOW;
    }
    if let Err(error) = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width.max(1) as i32,
            height.max(1) as i32,
            flags,
        )
    } {
        tracing::warn!(%error, "SetWindowPos failed");
    }
}

/// Shows the window without stealing focus.
pub fn show_no_activate(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    place_above_desktop(hwnd);
}

/// Raises the window above normal applications without activating it.
pub fn set_topmost(hwnd: HWND) {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let topmost = WS_EX_TOPMOST.0 as isize;
    if style & topmost == 0 {
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | topmost);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

/// Places the window immediately above the desktop, below normal applications.
pub fn place_above_desktop(hwnd: HWND) {
    clear_topmost(hwnd);

    let class = wide("Progman");
    if let Ok(desktop) = unsafe { FindWindowW(PCWSTR::from_raw(class.as_ptr()), PCWSTR::null()) } {
        let mut current = unsafe { GetWindow(desktop, GW_HWNDPREV) }.ok();
        for _ in 0..256 {
            let Some(candidate) = current else {
                break;
            };
            if candidate != hwnd && !is_topmost(candidate) {
                match unsafe {
                    SetWindowPos(
                        hwnd,
                        Some(candidate),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                } {
                    Ok(()) => return,
                    Err(error) => {
                        tracing::debug!(%error, "z-order candidate rejected");
                    }
                }
            }
            current = unsafe { GetWindow(candidate, GW_HWNDPREV) }.ok();
        }
    }

    tracing::debug!("no permitted desktop z-order anchor; keeping normal window order");
}

fn clear_topmost(hwnd: HWND) {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let topmost = WS_EX_TOPMOST.0 as isize;
    if style & topmost != 0 {
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !topmost);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

fn is_topmost(hwnd: HWND) -> bool {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    style & WS_EX_TOPMOST.0 as isize != 0
}

/// Hides the window.
pub fn hide(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Converts screen coordinates to client coordinates.
#[must_use]
pub fn screen_to_client(hwnd: HWND, point: POINT) -> POINT {
    let mut converted = point;
    unsafe {
        let _ = ScreenToClient(hwnd, &mut converted);
    }
    converted
}

/// Converts client coordinates to screen coordinates.
#[must_use]
pub fn client_to_screen(hwnd: HWND, point: POINT) -> POINT {
    let mut converted = point;
    unsafe {
        let _ = ClientToScreen(hwnd, &mut converted);
    }
    converted
}

/// Reads the current cursor position in screen coordinates.
#[must_use]
pub fn cursor_position() -> Option<POINT> {
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_ok() {
        Some(point)
    } else {
        None
    }
}

/// Captures the mouse so drags can continue outside the dock window.
pub fn capture_mouse(hwnd: HWND) {
    unsafe {
        SetCapture(hwnd);
    }
}

/// Releases a previous capture.
pub fn release_mouse() {
    unsafe {
        let _ = ReleaseCapture();
    }
}

/// Converts a Rust string to a NUL terminated UTF-16 buffer.
#[must_use]
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Returns the last Win32 error code.
#[must_use]
pub fn last_error() -> u32 {
    unsafe { windows::Win32::Foundation::GetLastError().0 }
}

/// Creates a hidden message-only window (`HWND_MESSAGE`) for cross-process IPC.
pub fn create_message_window(instance: HINSTANCE, class_name: &str, title: &str) -> Result<HWND> {
    let class = wide(class_name);
    let title = wide(title);
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|error| PlatformError::win32(&error))
}

/// Returns `true` when `hwnd` still refers to an existing Win32 window.
#[must_use]
pub fn is_window(hwnd: HWND) -> bool {
    !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// Sends an application-tagged byte slice to `hwnd` via `WM_COPYDATA`.
pub fn send_copydata(hwnd: HWND, tag: usize, payload: &[u8]) -> Result<()> {
    send_copydata_from(HWND::default(), hwnd, tag, payload)
}

/// Returns the id of the process that owns `hwnd`.
#[must_use]
pub fn window_process_id(hwnd: HWND) -> Option<u32> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    (pid != 0).then_some(pid)
}

/// Sends a tagged byte slice via `WM_COPYDATA`, passing `sender` as `wParam`
/// as the message contract requires.
///
/// The sender handle is a sanity check for the receiver, not authentication:
/// any process in the session may call this API.
pub fn send_copydata_from(sender: HWND, hwnd: HWND, tag: usize, payload: &[u8]) -> Result<()> {
    let cb_data = u32::try_from(payload.len())
        .map_err(|_| PlatformError::Window("WM_COPYDATA payload too large".to_string()))?;
    let data = COPYDATASTRUCT {
        dwData: tag,
        cbData: cb_data,
        lpData: payload.as_ptr() as *mut std::ffi::c_void,
    };
    let mut result = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(sender.0 as usize),
            LPARAM((&raw const data) as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            1_500,
            Some(&mut result),
        )
    };
    if ok.0 == 0 {
        Err(PlatformError::Window(
            "WM_COPYDATA timed out or was rejected".to_string(),
        ))
    } else {
        Ok(())
    }
}

/// Validates and copies the payload from an incoming `WM_COPYDATA` `LPARAM`.
///
/// # Safety
///
/// The caller must invoke this only while handling a live `WM_COPYDATA` message
/// whose `lparam` points to a valid `COPYDATASTRUCT` owned by the sender.
#[must_use]
pub unsafe fn copydata_payload(
    lparam: LPARAM,
    expected_tag: usize,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let ptr = lparam.0 as *const COPYDATASTRUCT;
    if ptr.is_null() {
        return None;
    }
    let data = unsafe { &*ptr };
    if data.dwData != expected_tag || data.lpData.is_null() {
        return None;
    }
    let len = data.cbData as usize;
    if len == 0 || len > max_bytes {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(data.lpData.cast::<u8>(), len) };
    Some(slice.to_vec())
}

const DWMWA_BORDER_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(34);
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

/// Applies Windows 11 DWM corner rounding, immersive dark mode, and optional
/// border suppression to a top-level window. Unsupported attributes on older
/// Windows versions are safely ignored.
pub fn apply_dwm_window_chrome(hwnd: HWND, rounded: bool, dark: bool, suppress_dwm_border: bool) {
    if hwnd.0.is_null() {
        return;
    }
    let corner = if rounded {
        DWMWCP_ROUND
    } else {
        DWMWCP_DONOTROUND
    };
    let dark_flag: i32 = i32::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&dark_flag).cast(),
            std::mem::size_of_val(&dark_flag) as u32,
        );
        if suppress_dwm_border {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                std::ptr::from_ref(&DWMWA_COLOR_NONE).cast(),
                std::mem::size_of_val(&DWMWA_COLOR_NONE) as u32,
            );
        }
    }
}
