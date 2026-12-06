//! Layered popup window creation and small coordinate helpers.

use dock_core::models::HotkeyBinding;
use windows::Win32::Foundation::{
    ERROR_HOTKEY_ALREADY_REGISTERED, HINSTANCE, HWND, LPARAM, POINT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{HBRUSH, ScreenToClient};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_RWIN, VK_SHIFT, VkKeyScanW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, EnumWindows, FindWindowExW,
    FindWindowW, GW_HWNDPREV, GWL_EXSTYLE, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HICON, HWND_MESSAGE, HWND_NOTOPMOST,
    HWND_TOPMOST, IDC_ARROW, IsIconic, IsWindow, LoadCursorW, RegisterClassW, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageTimeoutW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA, WNDCLASSW, WNDPROC, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR};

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

/// Shows the window without stealing focus and places it above the desktop.
pub fn show_no_activate(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    place_above_desktop(hwnd);
}

/// Shows or hides a window without modifying activation or Z order.
pub fn set_window_visible(hwnd: HWND, visible: bool) {
    if !is_window(hwnd) {
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

/// Raises the window above normal applications without activating it.
pub fn set_topmost(hwnd: HWND) {
    raise_topmost(hwnd, false);
}

/// Raises the window to the front of the `HWND_TOPMOST` band without activating it.
///
/// When `force_z` is `true`, `SetWindowPos(HWND_TOPMOST)` is issued even when
/// `WS_EX_TOPMOST` is already set so the Dock reclaims front-most order above
/// other topmost windows or after `Win+D`.
pub fn raise_topmost(hwnd: HWND, force_z: bool) {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let topmost = WS_EX_TOPMOST.0 as isize;
    let missing = style & topmost == 0;
    if missing {
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | topmost);
        }
    }
    if missing || force_z {
        unsafe {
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

/// Places the window immediately above the desktop view host (`Progman` or `WorkerW`),
/// below normal applications.
pub fn place_above_desktop(hwnd: HWND) {
    clear_topmost(hwnd);

    if let Some(desktop) = find_desktop_host() {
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

fn find_desktop_host() -> Option<HWND> {
    let progman_class = wide("Progman");
    let def_view_class = wide("SHELLDLL_DefView");
    if let Ok(progman) =
        unsafe { FindWindowW(PCWSTR::from_raw(progman_class.as_ptr()), PCWSTR::null()) }
    {
        let child = unsafe {
            FindWindowExW(
                Some(progman),
                None,
                PCWSTR::from_raw(def_view_class.as_ptr()),
                PCWSTR::null(),
            )
        };
        if child.is_ok() {
            return Some(progman);
        }
    }

    struct DesktopSearch {
        def_view: Vec<u16>,
        found: Option<HWND>,
    }
    unsafe extern "system" fn enum_desktop_worker(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut DesktopSearch) };
        let child = unsafe {
            FindWindowExW(
                Some(hwnd),
                None,
                PCWSTR::from_raw(search.def_view.as_ptr()),
                PCWSTR::null(),
            )
        };
        if child.is_ok() {
            search.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut search = DesktopSearch {
        def_view: def_view_class,
        found: None,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_desktop_worker),
            LPARAM((&raw mut search) as isize),
        );
    }
    if search.found.is_some() {
        return search.found;
    }
    unsafe { FindWindowW(PCWSTR::from_raw(progman_class.as_ptr()), PCWSTR::null()) }.ok()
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

/// Converts screen coordinates to client coordinates.
#[must_use]
pub fn screen_to_client(hwnd: HWND, point: POINT) -> POINT {
    let mut converted = point;
    unsafe {
        let _ = ScreenToClient(hwnd, &mut converted);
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

/// Returns the current foreground window, if any.
#[must_use]
pub fn foreground_window() -> Option<HWND> {
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.0.is_null()).then_some(hwnd)
}

/// Returns the Win32 class name of `hwnd`, or an empty string if unavailable.
#[must_use]
pub fn window_class_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut buffer = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..len as usize])
}

/// Returns `true` when `hwnd` belongs to the Windows desktop or taskbar shell.
#[must_use]
pub fn is_desktop_or_taskbar_window(hwnd: HWND) -> bool {
    matches!(
        window_class_name(hwnd).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

/// Grants foreground keyboard focus to `hwnd` (intended for `WM_HOTKEY` summon).
pub fn focus_dock_window(hwnd: HWND) {
    if !is_window(hwnd) {
        return;
    }
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() {
            let _ = BringWindowToTop(hwnd);
            return;
        }
        let fg = GetForegroundWindow();
        let fg_thread = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let self_thread = GetCurrentThreadId();
        let attached = fg_thread != 0
            && fg_thread != self_thread
            && AttachThreadInput(self_thread, fg_thread, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        if attached {
            let _ = AttachThreadInput(self_thread, fg_thread, false);
        }
    }
}

/// Restores foreground focus to `hwnd` if it is still a live non-minimized window.
pub fn restore_foreground_window(hwnd: HWND) {
    if !is_window(hwnd) || unsafe { IsIconic(hwnd) }.as_bool() {
        return;
    }
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
}

/// RAII handle for a registered Win32 global hotkey (`RegisterHotKey`).
#[derive(Debug)]
pub struct HotkeyRegistration {
    hwnd: HWND,
    id: i32,
}

impl HotkeyRegistration {
    /// Registers `binding` on `hwnd` with `MOD_NOREPEAT` so holding the chord
    /// does not emit repeated toggle messages.
    pub fn register(hwnd: HWND, id: i32, binding: &HotkeyBinding) -> Result<Self> {
        if !binding.is_valid() {
            return Err(PlatformError::Window("无效的快捷键组合".to_string()));
        }
        let mut mods = MOD_NOREPEAT;
        if binding.modifiers.alt {
            mods |= MOD_ALT;
        }
        if binding.modifiers.ctrl {
            mods |= MOD_CONTROL;
        }
        if binding.modifiers.shift {
            mods |= MOD_SHIFT;
        }
        if binding.modifiers.win {
            mods |= MOD_WIN;
        }
        let result =
            unsafe { RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(mods.0), binding.key) };
        if let Err(error) = result {
            let last = unsafe { windows::Win32::Foundation::GetLastError() };
            if last == ERROR_HOTKEY_ALREADY_REGISTERED || error.code().0 as u32 == 0x8007_0581 {
                return Err(PlatformError::Window("快捷键已被其他程序占用".to_string()));
            }
            return Err(PlatformError::win32(&error));
        }
        Ok(Self { hwnd, id })
    }
}

impl Drop for HotkeyRegistration {
    fn drop(&mut self) {
        if is_window(self.hwnd) {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), self.id);
            }
        }
    }
}

/// Maps a plain, control-modified, or shifted ASCII character to its Windows
/// virtual-key code when supported by [`HotkeyBinding`].
#[must_use]
pub fn parse_ascii_hotkey_vk(ch: char) -> Option<u32> {
    let code = ch as u32;
    let vk = match ch {
        '\x01'..='\x1A' => 0x40 + code,
        ' ' => 0x20,
        '0'..='9' => code,
        'a'..='z' => ch.to_ascii_uppercase() as u32,
        'A'..='Z' => code,
        ';' | ':' => 0xBA,
        '=' | '+' => 0xBB,
        ',' | '<' => 0xBC,
        '-' | '_' => 0xBD,
        '.' | '>' => 0xBE,
        '/' | '?' => 0xBF,
        '`' | '~' => 0xC0,
        '[' | '{' => 0xDB,
        '\\' | '|' => 0xDC,
        ']' | '}' => 0xDD,
        '\'' | '"' => 0xDE,
        '!' => b'1' as u32,
        '@' => b'2' as u32,
        '#' => b'3' as u32,
        '$' => b'4' as u32,
        '%' => b'5' as u32,
        '^' => b'6' as u32,
        '&' => b'7' as u32,
        '*' => b'8' as u32,
        '(' => b'9' as u32,
        ')' => b'0' as u32,
        _ => return None,
    };
    HotkeyBinding::is_valid_key(vk).then_some(vk)
}

/// Resolves a hotkey key and active modifier state using character mapping,
/// `VkKeyScanW`, and live `GetAsyncKeyState` fallback when Windows swallows the
/// translated character (e.g. `Ctrl + Alt + D`).
#[must_use]
pub fn probe_active_hotkey_from_state(
    fallback_char: Option<char>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
) -> Option<(u32, bool, bool, bool, bool)> {
    let key_down = |vk: u16| -> bool {
        let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
        (state as u16 & 0x8000) != 0
    };
    let ctrl = ctrl || key_down(VK_CONTROL.0);
    let alt = alt || key_down(VK_MENU.0);
    let shift = shift || key_down(VK_SHIFT.0);
    let win = win || key_down(VK_LWIN.0) || key_down(VK_RWIN.0);

    let mut vk = fallback_char.and_then(parse_ascii_hotkey_vk);
    if vk.is_none()
        && let Some(ch) = fallback_char
        && let Ok(code) = u16::try_from(u32::from(ch))
    {
        let scanned = unsafe { VkKeyScanW(code) };
        if scanned != -1 {
            let candidate = u32::from((scanned as u16) & 0xFF);
            if HotkeyBinding::is_valid_key(candidate) {
                vk = Some(candidate);
            }
        }
    }
    if vk.is_none() {
        for candidate in 0x20u32..=0xDF {
            if HotkeyBinding::is_valid_key(candidate) && key_down(candidate as u16) {
                vk = Some(candidate);
                break;
            }
        }
    }
    vk.map(|code| (code, ctrl, alt, shift, win))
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

#[cfg(test)]
mod tests {
    use super::parse_ascii_hotkey_vk;

    #[test]
    fn ascii_hotkey_mapping_covers_ctrl_chars_letters_and_shifted_digits() {
        assert_eq!(parse_ascii_hotkey_vk('\x04'), Some(0x44)); // Ctrl+D
        assert_eq!(parse_ascii_hotkey_vk('d'), Some(0x44));
        assert_eq!(parse_ascii_hotkey_vk('!'), Some(0x31)); // Shift+1
        assert_eq!(parse_ascii_hotkey_vk(' '), Some(0x20));
        assert_eq!(parse_ascii_hotkey_vk('`'), Some(0xC0));
        assert_eq!(parse_ascii_hotkey_vk('~'), Some(0xC0));
        assert_eq!(parse_ascii_hotkey_vk('\x1B'), None); // Escape is not bindable
    }
}
