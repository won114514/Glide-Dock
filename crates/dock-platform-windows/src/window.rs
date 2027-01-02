//! Layered popup window creation and small coordinate helpers.

use dock_core::models::HotkeyBinding;
use windows::Win32::Foundation::{
    ERROR_HOTKEY_ALREADY_REGISTERED, HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWINDOWATTRIBUTE, DwmIsCompositionEnabled,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, CreateRoundRectRgn, DeleteObject, HBRUSH, HGDIOBJ, ScreenToClient, SetWindowRgn,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
    VirtualQuery,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey, VK_CONTROL, VK_ESCAPE, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, BringWindowToTop, CreateWindowExW, DeferWindowPos, EndDeferWindowPos,
    EnumWindows, FindWindowExW, FindWindowW, GUI_INMOVESIZE, GUITHREADINFO, GW_HWNDNEXT,
    GW_HWNDPREV, GWL_EXSTYLE, GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HICON, HWND_MESSAGE,
    HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    LoadCursorW, RegisterClassW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SendMessageTimeoutW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA, WNDCLASS_STYLES, WNDCLASSW, WNDPROC, WS_EX_LAYERED,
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
        style: WNDCLASS_STYLES(0),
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

    let disable_transitions = BOOL::from(true);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            std::ptr::from_ref(&disable_transitions).cast(),
            std::mem::size_of_val(&disable_transitions) as u32,
        );
    }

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

/// Shows or hides a window without modifying activation or Z order.
pub fn set_window_visible(hwnd: HWND, visible: bool) {
    if !is_window(hwnd) {
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

/// Raises the window to the front of the `HWND_TOPMOST` band without activating it.
///
/// When `force_z` is `true`, `SetWindowPos(HWND_TOPMOST)` is issued even when
/// `WS_EX_TOPMOST` is already set so the Dock reclaims front-most order above
/// other topmost windows or after `Win+D`.
pub fn raise_topmost(hwnd: HWND, force_z: bool) {
    if !is_topmost(hwnd) || force_z {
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

/// Z-order band placement for the dock window stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockZPlacement {
    /// Directly above the desktop host (`Progman` / `WorkerW`), below normal windows.
    Desktop,
    /// Normal non-topmost window band; pulses `HWND_TOPMOST` -> `HWND_NOTOPMOST` when
    /// `force_z` is true to rise above other normal foreground windows, otherwise
    /// preserves natural Z-order relative to other normal windows.
    Normal,
    /// Above all normal windows (`HWND_TOPMOST`).
    Topmost,
}

/// Diagnostic snapshot describing the current Z-order and visibility state of
/// the Dock window and its optional native glass backdrop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackSnapshot {
    /// Whether the Dock window has `WS_EX_TOPMOST`.
    pub dock_topmost: bool,
    /// Whether the glass window has `WS_EX_TOPMOST`, when present.
    pub glass_topmost: Option<bool>,
    /// Whether the Dock window is currently visible.
    pub dock_visible: bool,
    /// Whether the glass window is currently visible, when present.
    pub glass_visible: Option<bool>,
    /// Whether `GetWindow(dock, GW_HWNDNEXT)` equals the glass window.
    pub dock_next_is_glass: Option<bool>,
    /// Whether `glass` currently sits above `dock` in Z-order or band.
    pub glass_above_dock: Option<bool>,
    /// Class name of the window immediately above `dock`.
    pub dock_prev_class: String,
    /// Class name of the window immediately below `dock`.
    pub dock_next_class: String,
}

/// Returns `true` when `glass` is in a higher topmost band than `dock` or
/// appears ahead of `dock` within the Z-order chain.
#[must_use]
pub fn is_glass_above_dock(dock: HWND, glass: HWND) -> bool {
    if dock == glass || !is_window(dock) || !is_window(glass) {
        return false;
    }
    let dock_top = is_topmost(dock);
    let glass_top = is_topmost(glass);
    if glass_top && !dock_top {
        return true;
    }
    if !glass_top && dock_top {
        return false;
    }
    let mut current = unsafe { GetWindow(dock, GW_HWNDPREV) }.ok();
    for _ in 0..64 {
        let Some(hwnd) = current else {
            break;
        };
        if hwnd == glass {
            return true;
        }
        current = unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok();
    }
    false
}

/// Captures a diagnostic snapshot of the Dock/Glass Z-order relationship.
#[must_use]
pub fn inspect_dock_stack(dock: HWND, glass: Option<HWND>) -> StackSnapshot {
    let valid_glass = glass.filter(|&g| g != dock && is_window(g));
    let prev = unsafe { GetWindow(dock, GW_HWNDPREV) }.ok();
    let next = unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok();
    StackSnapshot {
        dock_topmost: is_topmost(dock),
        glass_topmost: valid_glass.map(is_topmost),
        dock_visible: is_window(dock) && unsafe { IsWindowVisible(dock) }.as_bool(),
        glass_visible: valid_glass.map(|g| unsafe { IsWindowVisible(g) }.as_bool()),
        dock_next_is_glass: valid_glass.map(|g| next == Some(g)),
        glass_above_dock: valid_glass.map(|g| is_glass_above_dock(dock, g)),
        dock_prev_class: prev.map(window_class_name).unwrap_or_default(),
        dock_next_class: next.map(window_class_name).unwrap_or_default(),
    }
}

/// Outcome of placing the Dock/Glass/Menu window stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackPlacementResult {
    /// Window band, visibility, and Dock-above-Glass ordering were verified.
    Verified,
    /// The Dock failed to become visible. The caller should retry the reveal.
    DockShowFailed,
    /// Glass could not be kept strictly behind the Dock; it was hidden so the
    /// caller can degrade cleanly to the painted fallback backdrop.
    GlassOrderFailed,
}

struct GlassZSuppressGuard;

impl GlassZSuppressGuard {
    fn enter() -> Self {
        crate::glass::set_z_drift_suppressed(true);
        Self
    }
}

impl Drop for GlassZSuppressGuard {
    fn drop(&mut self) {
        crate::glass::set_z_drift_suppressed(false);
    }
}

/// Returns `true` when `glass` is in the same topmost band as `dock`, matches
/// `dock` visibility (never visible while `dock` is hidden), and sits
/// immediately behind `dock`.
#[must_use]
pub fn is_glass_immediately_below(dock: HWND, glass: HWND) -> bool {
    if dock == glass || !is_window(dock) || !is_window(glass) {
        return false;
    }
    if is_topmost(dock) != is_topmost(glass) {
        return false;
    }
    let dock_visible = unsafe { IsWindowVisible(dock) }.as_bool();
    let glass_visible = unsafe { IsWindowVisible(glass) }.as_bool();
    if dock_visible != glass_visible {
        return false;
    }
    unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok() == Some(glass)
}

fn is_window_below_skipping_invisible(upper: HWND, lower: HWND) -> bool {
    if upper == lower || !is_window(upper) || !is_window(lower) {
        return false;
    }
    let mut current = unsafe { GetWindow(upper, GW_HWNDNEXT) }.ok();
    for _ in 0..64 {
        let Some(hwnd) = current else {
            break;
        };
        if hwnd == lower {
            return true;
        }
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return false;
        }
        current = unsafe { GetWindow(hwnd, GW_HWNDNEXT) }.ok();
    }
    false
}

/// Atomically hides the Dock and its optional glass backdrop. Falls back to
/// hiding `glass` first so the backdrop never lingers visible alone.
pub fn hide_dock_and_glass(dock: HWND, glass: Option<HWND>) {
    let _guard = GlassZSuppressGuard::enter();
    let valid_glass = glass.filter(|&g| g != dock && is_window(g));
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_HIDEWINDOW;
    if let Some(glass) = valid_glass {
        if let Ok(batch) = unsafe { BeginDeferWindowPos(2) }
            && let Ok(batch) = unsafe { DeferWindowPos(batch, glass, None, 0, 0, 0, 0, flags) }
            && let Ok(batch) = unsafe { DeferWindowPos(batch, dock, None, 0, 0, 0, 0, flags) }
            && unsafe { EndDeferWindowPos(batch) }.is_ok()
        {
            return;
        }
        unsafe {
            let _ = ShowWindow(glass, SW_HIDE);
        }
    }
    if unsafe { SetWindowPos(dock, None, 0, 0, 0, 0, flags) }.is_ok() {
        return;
    }
    if is_window(dock) {
        unsafe {
            let _ = ShowWindow(dock, SW_HIDE);
        }
    }
}

/// Atomically updates Z-order (and optional initial visibility) for the dock
/// window, optional frosted-glass backdrop, and optional open context menu.
///
/// Always keeps `glass` immediately beneath `dock` in the same Z band, never
/// placing `glass` above `dock`, and returns [`StackPlacementResult::GlassOrderFailed`]
/// (with `glass` hidden) if ordering or visibility cannot be verified.
/// If a requested reveal leaves the Dock hidden, returns
/// [`StackPlacementResult::DockShowFailed`] and hides any glass.
pub fn place_dock_stack(
    dock: HWND,
    glass: Option<HWND>,
    menu: Option<HWND>,
    placement: DockZPlacement,
    force_z: bool,
    show: bool,
    excluded: &[HWND],
) -> StackPlacementResult {
    if glass.is_some_and(|g| g == dock || !is_window(g)) {
        let result = place_dock_stack(dock, None, menu, placement, force_z, show, excluded);
        return if result == StackPlacementResult::DockShowFailed {
            result
        } else {
            StackPlacementResult::GlassOrderFailed
        };
    }
    let _guard = GlassZSuppressGuard::enter();
    let menu = menu.filter(|&m| m != dock && Some(m) != glass && is_window(m));
    let matches = !show && stack_matches(dock, glass, menu, placement);
    if matches && !force_z {
        return StackPlacementResult::Verified;
    }

    let z_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;

    if placement == DockZPlacement::Topmost {
        let needs_promote = !is_topmost(dock)
            || glass.is_some_and(|g| !is_topmost(g))
            || menu.is_some_and(|m| !is_topmost(m));
        if needs_promote {
            promote_stack_to_topmost(dock, glass, menu, z_flags);
        }

        // The shell's taskbar and tray flyouts own the same topmost band. Sitting
        // above them would swallow clicks that land in the dock's transparent
        // slack, so the stack is re-asserted below them whenever it is re-placed.
        let anchors = if force_z || show || needs_promote {
            topmost_shell_surfaces()
        } else {
            Vec::new()
        };
        let top_win = menu.unwrap_or(dock);
        if matches && !any_anchor_below(top_win, &anchors) {
            return StackPlacementResult::Verified;
        }
        let mut anchored = false;
        for anchor in anchors {
            if anchor == top_win || anchor == dock || Some(anchor) == glass {
                continue;
            }
            let mut batch: Vec<(HWND, HWND)> = Vec::with_capacity(3);
            batch.push((top_win, anchor));
            if let Some(_m) = menu {
                batch.push((dock, top_win));
            }
            if let Some(g) = glass {
                batch.push((g, dock));
            }
            let placed = apply_z_batch(&batch, z_flags)
                && is_topmost(top_win)
                && is_window_below_skipping_invisible(anchor, top_win);
            if placed {
                anchored = true;
                break;
            }
        }
        if !anchored && !is_topmost(dock) {
            promote_stack_to_topmost(dock, glass, menu, z_flags);
        } else if !anchored
            && let Some(g) = glass
            && unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok() != Some(g)
        {
            // Keep the Dock below shell surfaces rather than fighting them with
            // another HWND_TOPMOST promotion when anchors reject cross-band pinning.
            let _ = set_z_with_flags(g, dock, z_flags);
        }
        return finish_stack_visibility(dock, glass, menu, placement, show);
    }

    if placement == DockZPlacement::Normal {
        let demoted = is_topmost(dock) || glass.is_some_and(is_topmost);
        if force_z || demoted {
            // In Win32, `SetWindowPos(..., HWND_TOP, ..., SWP_NOACTIVATE)` on an
            // unactivated background window can be blocked from jumping above another
            // process's foreground window. Pulsing `HWND_TOPMOST` -> `HWND_NOTOPMOST`
            // in atomic batches places the stack at the top of the normal band
            // without leaving `WS_EX_TOPMOST` set or inverting `glass` over `dock`.
            promote_stack_to_topmost(dock, glass, None, z_flags);
            demote_stack_from_topmost(dock, glass, z_flags);
        }
        if let Some(m) = menu {
            let _ = set_z_with_flags(m, HWND_TOPMOST, z_flags);
        }
        return finish_stack_visibility(dock, glass, menu, placement, show);
    }

    // Transitioning out of HWND_TOPMOST requires HWND_NOTOPMOST before placing
    // behind a non-topmost anchor so Win32 clears WS_EX_TOPMOST cleanly.
    if is_topmost(dock) || glass.is_some_and(is_topmost) {
        demote_stack_from_topmost(dock, glass, z_flags);
    }

    let mut placed = false;
    for candidate in find_desktop_candidates(excluded) {
        let already_anchored = !show
            && unsafe { GetWindow(candidate, GW_HWNDNEXT) }.ok() == Some(dock)
            && glass.is_none_or(|g| unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok() == Some(g));
        if already_anchored {
            if let Some(m) = menu {
                let _ = set_z_with_flags(m, HWND_TOPMOST, z_flags);
            }
            placed = true;
            break;
        }
        let mut batch: Vec<(HWND, HWND)> = Vec::with_capacity(2);
        batch.push((dock, candidate));
        if let Some(g) = glass {
            batch.push((g, dock));
        }
        if apply_z_batch(&batch, z_flags) {
            if let Some(m) = menu {
                let _ = set_z_with_flags(m, HWND_TOPMOST, z_flags);
            }
            placed = true;
            break;
        }
    }

    if !placed {
        let mut batch: Vec<(HWND, HWND)> = Vec::with_capacity(2);
        batch.push((dock, HWND_NOTOPMOST));
        if let Some(g) = glass {
            batch.push((g, dock));
        }
        if !apply_z_batch(&batch, z_flags) {
            let _ = set_z_with_flags(dock, HWND_NOTOPMOST, z_flags);
            if let Some(g) = glass {
                let _ = set_z_with_flags(g, dock, z_flags);
            }
        }
        if let Some(m) = menu {
            let _ = set_z_with_flags(m, HWND_TOPMOST, z_flags);
        }
    }

    finish_stack_visibility(dock, glass, menu, placement, show)
}

/// Single-window slides need only one move. Only the compatibility
/// backdrop needs a paired Win32 commit.
pub fn move_dock_and_glass(
    dock: HWND,
    dock_pos: (i32, i32),
    glass: Option<(HWND, i32, i32, u32, u32)>,
) -> bool {
    let (x, y) = dock_pos;
    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
    let move_dock = || unsafe { SetWindowPos(dock, None, x, y, 0, 0, flags | SWP_NOSIZE).is_ok() };
    let Some((popup, gx, gy, width, height)) = glass.filter(|(g, ..)| *g != dock && is_window(*g))
    else {
        return move_dock();
    };
    let (w, h) = (width.max(1) as i32, height.max(1) as i32);
    if let Ok(batch) = unsafe { BeginDeferWindowPos(2) }
        && let Ok(batch) =
            unsafe { DeferWindowPos(batch, dock, None, x, y, 0, 0, flags | SWP_NOSIZE) }
        && let Ok(batch) = unsafe { DeferWindowPos(batch, popup, None, gx, gy, w, h, flags) }
        && unsafe { EndDeferWindowPos(batch) }.is_ok()
    {
        return true;
    }
    // A failed DeferWindowPos already releases the batch.
    let dock_ok = move_dock();
    unsafe { SetWindowPos(popup, None, gx, gy, w, h, flags) }.is_ok() && dock_ok
}

/// Returns `true` when `hwnd` currently has `WS_EX_TOPMOST` set.
#[must_use]
pub fn is_window_topmost(hwnd: HWND) -> bool {
    is_topmost(hwnd)
}

/// Controls whether clicking `hwnd` can activate it (by toggling `WS_EX_NOACTIVATE`).
pub fn set_window_activatable(hwnd: HWND, activatable: bool) {
    if !is_window(hwnd) {
        return;
    }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let no_activate = WS_EX_NOACTIVATE.0 as isize;
    let next = if activatable {
        style & !no_activate
    } else {
        style | no_activate
    };
    if next != style {
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

fn stack_matches(
    dock: HWND,
    glass: Option<HWND>,
    menu: Option<HWND>,
    placement: DockZPlacement,
) -> bool {
    let topmost = placement == DockZPlacement::Topmost;
    if is_topmost(dock) != topmost {
        return false;
    }
    if let Some(g) = glass {
        if is_topmost(g) != topmost {
            return false;
        }
        let dock_visible = unsafe { IsWindowVisible(dock) }.as_bool();
        let glass_visible = unsafe { IsWindowVisible(g) }.as_bool();
        if dock_visible != glass_visible {
            return false;
        }
        if unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok() != Some(g) {
            return false;
        }
    }
    if let Some(m) = menu
        && (!is_topmost(m) || (topmost && unsafe { GetWindow(m, GW_HWNDNEXT) }.ok() != Some(dock)))
    {
        return false;
    }
    true
}

fn apply_z_batch(
    entries: &[(HWND, HWND)],
    flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS,
) -> bool {
    if let &[(hwnd, after)] = entries {
        return set_z_with_flags(hwnd, after, flags);
    }
    let Ok(mut hdwp) = (unsafe { BeginDeferWindowPos(entries.len() as i32) }) else {
        return false;
    };
    for &(hwnd, insert_after) in entries {
        match unsafe { DeferWindowPos(hdwp, hwnd, Some(insert_after), 0, 0, 0, 0, flags) } {
            Ok(updated) => hdwp = updated,
            Err(_) => {
                // A failed DeferWindowPos already releases `hdwp`.
                return false;
            }
        }
    }
    unsafe { EndDeferWindowPos(hdwp) }.is_ok()
}

fn promote_stack_to_topmost(
    dock: HWND,
    glass: Option<HWND>,
    menu: Option<HWND>,
    z_flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS,
) {
    // Always place `dock` into HWND_TOPMOST before attaching `glass` directly
    // below `dock` so `glass` is never promoted above `dock` in fallback paths.
    let mut batch: Vec<(HWND, HWND)> = Vec::with_capacity(3);
    if let Some(m) = menu {
        batch.push((m, HWND_TOPMOST));
        batch.push((dock, m));
    } else {
        batch.push((dock, HWND_TOPMOST));
    }
    if let Some(g) = glass {
        batch.push((g, dock));
    }
    if !apply_z_batch(&batch, z_flags) {
        for &(hwnd, insert_after) in &batch {
            let _ = set_z_with_flags(hwnd, insert_after, z_flags);
        }
    }
    // On a newly created hidden window, Win32 can ignore an initial relative
    // placement before the window has entered the topmost band; pulse via
    // `HWND_NOTOPMOST` -> `HWND_TOPMOST` on `dock` first, then `glass` behind it.
    let missing_topmost = !is_topmost(dock)
        || glass.is_some_and(|g| !is_topmost(g))
        || menu.is_some_and(|m| !is_topmost(m));
    if missing_topmost {
        if let Some(g) = glass
            && !is_topmost(g)
        {
            let _ = set_z_with_flags(g, HWND_NOTOPMOST, z_flags);
        }
        if !is_topmost(dock) {
            let _ = set_z_with_flags(dock, HWND_NOTOPMOST, z_flags);
            let _ = set_z_with_flags(dock, HWND_TOPMOST, z_flags);
        }
        if let Some(m) = menu {
            if !is_topmost(m) {
                let _ = set_z_with_flags(m, HWND_NOTOPMOST, z_flags);
            }
            let _ = set_z_with_flags(m, HWND_TOPMOST, z_flags);
            let _ = set_z_with_flags(dock, m, z_flags);
        }
        if let Some(g) = glass {
            if !is_topmost(g) {
                let _ = set_z_with_flags(g, HWND_TOPMOST, z_flags);
            }
            let _ = set_z_with_flags(g, dock, z_flags);
        }
    }
}

fn demote_stack_from_topmost(
    dock: HWND,
    glass: Option<HWND>,
    z_flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS,
) {
    let mut batch: Vec<(HWND, HWND)> = Vec::with_capacity(2);
    batch.push((dock, HWND_NOTOPMOST));
    if let Some(g) = glass {
        batch.push((g, dock));
    }
    if !apply_z_batch(&batch, z_flags) {
        let _ = set_z_with_flags(dock, HWND_NOTOPMOST, z_flags);
        if let Some(g) = glass {
            let _ = set_z_with_flags(g, HWND_NOTOPMOST, z_flags);
            let _ = set_z_with_flags(g, dock, z_flags);
        }
    }
    // Another window can enter the topmost band during the batch. Verify
    // both HWNDs before treating their relative order as a successful demotion.
    let dock_still_topmost = is_topmost(dock);
    if dock_still_topmost {
        let _ = set_z_with_flags(dock, HWND_NOTOPMOST, z_flags);
    }
    if let Some(g) = glass
        && (dock_still_topmost || is_topmost(g))
    {
        let _ = set_z_with_flags(g, HWND_NOTOPMOST, z_flags);
        let _ = set_z_with_flags(g, dock, z_flags);
    }
}

fn enforce_glass_below_dock(dock: HWND, glass: HWND, placement: DockZPlacement) -> bool {
    if is_topmost(glass) == is_topmost(dock)
        && !is_glass_above_dock(dock, glass)
        && unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok() == Some(glass)
    {
        return true;
    }
    let z_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    if is_topmost(glass) != is_topmost(dock) {
        if is_topmost(dock) {
            let _ = set_z_with_flags(glass, dock, z_flags);
            if !is_topmost(glass) {
                promote_stack_to_topmost(dock, Some(glass), None, z_flags);
            }
        } else {
            let _ = set_z_with_flags(glass, HWND_NOTOPMOST, z_flags);
            let _ = set_z_with_flags(glass, dock, z_flags);
        }
    }
    if unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok() != Some(glass) {
        let _ = set_z_with_flags(glass, dock, z_flags);
    }
    let next = unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok();
    let above = is_glass_above_dock(dock, glass);
    let ok = is_topmost(glass) == is_topmost(dock) && !above && next == Some(glass);
    if !ok {
        let snapshot = inspect_dock_stack(dock, Some(glass));
        tracing::warn!(
            ?placement,
            ?snapshot,
            "could not enforce glass immediately below dock"
        );
    }
    ok
}

fn finish_stack_visibility(
    dock: HWND,
    glass: Option<HWND>,
    menu: Option<HWND>,
    placement: DockZPlacement,
    show: bool,
) -> StackPlacementResult {
    let ordered = glass.is_none_or(|g| enforce_glass_below_dock(dock, g, placement));
    if !ordered && let Some(g) = glass {
        set_window_visible(g, false);
    }
    if show {
        let mut batch = Vec::with_capacity(3);
        batch.push(dock);
        batch.extend(glass.filter(|_| ordered));
        batch.extend(menu);
        if !show_batch_no_z(&batch) {
            if let Some(g) = glass {
                set_window_visible(g, false);
            }
            return StackPlacementResult::DockShowFailed;
        }
    }
    if let Some(g) = glass {
        let dock_visible = unsafe { IsWindowVisible(dock) }.as_bool();
        // During EndDeferWindowPos the backdrop can get WM_WINDOWPOSCHANGING
        // before the Dock's visibility is committed. Its safety guard correctly
        // vetoes that show. Reconcile once now that the Dock is observable.
        if ordered && dock_visible != unsafe { IsWindowVisible(g) }.as_bool() {
            if dock_visible {
                let _ = set_z_with_flags(
                    g,
                    dock,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            } else {
                set_window_visible(g, false);
            }
        }
        if !ordered
            || is_topmost(dock) != (placement == DockZPlacement::Topmost)
            || !is_glass_immediately_below(dock, g)
        {
            set_window_visible(g, false);
            return StackPlacementResult::GlassOrderFailed;
        }
    }
    StackPlacementResult::Verified
}

// A successful Win32 call can still leave a window hidden when its
// WM_WINDOWPOSCHANGING handler modifies the flags.
fn show_batch_no_z(windows_list: &[HWND]) -> bool {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW;
    if let Ok(mut hdwp) = unsafe { BeginDeferWindowPos(windows_list.len() as i32) } {
        let mut ok = true;
        for &hwnd in windows_list {
            match unsafe { DeferWindowPos(hdwp, hwnd, None, 0, 0, 0, 0, flags) } {
                Ok(updated) => hdwp = updated,
                Err(_) => {
                    // A failed DeferWindowPos already releases `hdwp`.
                    ok = false;
                    break;
                }
            }
        }
        if ok && unsafe { EndDeferWindowPos(hdwp) }.is_ok() {
            return unsafe { IsWindowVisible(windows_list[0]) }.as_bool();
        }
    }
    for (index, &hwnd) in windows_list.iter().enumerate() {
        unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
            if index == 0 && !IsWindowVisible(hwnd).as_bool() {
                return false;
            }
        }
    }
    true
}

fn set_z_with_flags(
    hwnd: HWND,
    insert_after: HWND,
    flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS,
) -> bool {
    unsafe { SetWindowPos(hwnd, Some(insert_after), 0, 0, 0, 0, flags) }.is_ok()
}

fn find_desktop_candidates(excluded: &[HWND]) -> Vec<HWND> {
    let mut candidates = Vec::new();
    let Some(desktop) = find_desktop_host() else {
        return candidates;
    };
    let mut current = unsafe { GetWindow(desktop, GW_HWNDPREV) }.ok();
    for _ in 0..256 {
        let Some(candidate) = current else {
            break;
        };
        if !excluded.contains(&candidate) && !is_topmost(candidate) {
            candidates.push(candidate);
        }
        current = unsafe { GetWindow(candidate, GW_HWNDPREV) }.ok();
    }
    candidates
}

pub(crate) fn find_desktop_shell_view_host() -> Option<HWND> {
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
    search.found
}

fn find_desktop_host() -> Option<HWND> {
    if let Some(host) = find_desktop_shell_view_host() {
        return Some(host);
    }
    let progman_class = wide("Progman");
    unsafe { FindWindowW(PCWSTR::from_raw(progman_class.as_ptr()), PCWSTR::null()) }.ok()
}

fn is_topmost(hwnd: HWND) -> bool {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    style & WS_EX_TOPMOST.0 as isize != 0
}

/// Window classes of the shell surfaces that must stay above the dock: the
/// taskbars and the notification-area flyouts they own.
const SHELL_SURFACE_CLASSES: [&str; 6] = [
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflow",
    "TopLevelWindowForOverflowXamlIsland",
    "XamlExplorerHostIslandWindow",
];

pub(crate) fn is_shell_surface(hwnd: HWND) -> bool {
    let mut buffer = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) }.max(0) as usize;
    if len == 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buffer[..len.min(buffer.len())]);
    SHELL_SURFACE_CLASSES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(&class))
}

struct ShellSurfaceScan {
    surfaces: Vec<HWND>,
    band_ended: bool,
}

unsafe extern "system" fn scan_shell_surfaces(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let scan = unsafe { &mut *(lparam.0 as *mut ShellSurfaceScan) };
    if scan.band_ended {
        return BOOL(1);
    }
    if !is_topmost(hwnd) {
        scan.band_ended = true;
        return BOOL(1);
    }
    if unsafe { IsWindowVisible(hwnd) }.as_bool() && is_shell_surface(hwnd) {
        scan.surfaces.push(hwnd);
    }
    BOOL(1)
}

/// Returns visible shell surfaces in the topmost band ordered from lowest to
/// highest, so callers try the lowest surface first and skip any higher-band
/// island window that rejects cross-band anchoring.
///
/// The dock must never cover these windows: they belong to another process, so
/// neither its per-pixel layered mask nor `HTTRANSPARENT` can forward a click
/// into them, and the click is simply lost.
fn topmost_shell_surfaces() -> Vec<HWND> {
    let mut scan = ShellSurfaceScan {
        surfaces: Vec::new(),
        band_ended: false,
    };
    unsafe {
        let _ = EnumWindows(
            Some(scan_shell_surfaces),
            LPARAM(std::ptr::from_mut(&mut scan) as isize),
        );
    }
    scan.surfaces.reverse();
    scan.surfaces
}

fn any_anchor_below(top_win: HWND, anchors: &[HWND]) -> bool {
    if anchors.is_empty() {
        return false;
    }
    let mut current = unsafe { GetWindow(top_win, GW_HWNDNEXT) }.ok();
    for _ in 0..64 {
        let Some(hwnd) = current else {
            break;
        };
        if !is_topmost(hwnd) {
            break;
        }
        if anchors.contains(&hwnd) {
            return true;
        }
        current = unsafe { GetWindow(hwnd, GW_HWNDNEXT) }.ok();
    }
    false
}

#[cfg(test)]
fn needs_topmost_reanchor(below_top_win: &[HWND], anchors: &[HWND]) -> bool {
    anchors.iter().any(|anchor| below_top_win.contains(anchor))
}

/// Restricts `hwnd` to `rect` (client pixels) so the system skips it entirely
/// outside that box.
///
/// A layered window's transparent pixels already pass input through, but the
/// dock cannot rely on that when it sits above another process's window.
/// Returns `false` when the region could not be applied; the caller must then
/// keep whatever region is currently in effect.
pub fn set_window_input_region(hwnd: HWND, rect: RECT) -> bool {
    if !is_window(hwnd) {
        return false;
    }
    let region = unsafe { CreateRectRgn(rect.left, rect.top, rect.right, rect.bottom) };
    if region.is_invalid() {
        return false;
    }
    let applied = unsafe { SetWindowRgn(hwnd, Some(region), false) } != 0;
    if !applied {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(region.0));
        }
    }
    applied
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

/// Returns `true` when `hwnd` exists and is currently visible.
#[must_use]
pub fn is_window_visible(hwnd: HWND) -> bool {
    is_window(hwnd) && unsafe { IsWindowVisible(hwnd) }.as_bool()
}

/// Returns `true` when `hwnd` exists and is currently minimized (iconic).
#[must_use]
pub fn is_window_iconic(hwnd: HWND) -> bool {
    is_window(hwnd) && unsafe { IsIconic(hwnd) }.as_bool()
}

/// Queries whether the thread owning `hwnd` is in a Win32 move/size loop.
/// Returns `Some(false)` for destroyed handles and `None` when the thread
/// cannot be queried (e.g. an elevated window under UIPI).
#[must_use]
pub fn is_window_in_move_size(hwnd: HWND) -> Option<bool> {
    if !is_window(hwnd) {
        return Some(false);
    }
    let tid = unsafe { GetWindowThreadProcessId(hwnd, None) };
    if tid == 0 {
        return None;
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(tid, &raw mut info) }
        .ok()
        .map(|()| info.flags.contains(GUI_INMOVESIZE))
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

/// Base page protection bits that permit reads.
///
/// `Protect` also carries the modifier bits above `0xFF` (`PAGE_GUARD`, `PAGE_NOCACHE`,
/// `PAGE_WRITECOMBINE`), so only the low byte describes accessibility.
const READABLE_PAGE_PROTECT: u32 = PAGE_READONLY.0
    | PAGE_READWRITE.0
    | PAGE_WRITECOPY.0
    | PAGE_EXECUTE_READ.0
    | PAGE_EXECUTE_READWRITE.0
    | PAGE_EXECUTE_WRITECOPY.0;

/// Whether `[ptr, ptr + len)` lies inside one committed region that may be read.
///
/// `VirtualQuery` only describes the region containing `ptr`, so a buffer running past its
/// end is rejected even when its first byte is mapped.
fn readable_region(ptr: *const std::ffi::c_void, len: usize) -> bool {
    if ptr.is_null() || len == 0 {
        return false;
    }
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let written = unsafe {
        VirtualQuery(
            Some(ptr),
            &mut info,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if written < std::mem::size_of::<MEMORY_BASIC_INFORMATION>() {
        return false;
    }
    if info.State != MEM_COMMIT || info.Protect.0 & PAGE_GUARD.0 != 0 {
        return false;
    }
    let base = info.Protect.0 & 0xFF;
    if base == 0 || base & !READABLE_PAGE_PROTECT != 0 {
        return false;
    }
    let offset = (ptr as usize).saturating_sub(info.BaseAddress as usize);
    offset.saturating_add(len) <= info.RegionSize
}

/// Validates and copies the payload from an incoming `WM_COPYDATA` `LPARAM`.
///
/// The kernel marshals the sender's buffer into this process, so a well-formed message
/// always points at readable committed memory. Both dereferences are still gated on
/// `VirtualQuery`: the session token is the authentication boundary, and this keeps an
/// in-process misuse or a malformed structure from turning into an access violation.
///
/// # Safety
///
/// The caller must invoke this only while handling a live `WM_COPYDATA` message whose
/// `lparam` was supplied by Windows rather than fabricated.
#[must_use]
pub unsafe fn copydata_payload(
    lparam: LPARAM,
    expected_tag: usize,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let ptr = lparam.0 as *const COPYDATASTRUCT;
    if !readable_region(
        ptr.cast::<std::ffi::c_void>(),
        std::mem::size_of::<COPYDATASTRUCT>(),
    ) {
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
    if !readable_region(data.lpData, len) {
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

/// Snapshot of physical modifier keys, Escape, and bindable non-modifier keys
/// read directly from Win32 `GetAsyncKeyState` during shortcut recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HotkeyKeyboardSample {
    /// Whether either Ctrl key is currently held.
    pub ctrl: bool,
    /// Whether either Alt key is currently held.
    pub alt: bool,
    /// Whether either Shift key is currently held.
    pub shift: bool,
    /// Whether either Windows key is currently held.
    pub win: bool,
    /// Whether the Escape key is currently held.
    pub escape: bool,
    /// Lowest active bindable non-modifier virtual-key code, if any.
    pub key: Option<u32>,
}

/// Samples the current Win32 keyboard state for shortcut recording without
/// installing a global low-level hook.
#[must_use]
pub fn sample_hotkey_keyboard() -> HotkeyKeyboardSample {
    let key_down = |vk: u16| -> bool {
        let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
        (state as u16 & 0x8000) != 0
    };
    let ctrl = key_down(VK_CONTROL.0);
    let alt = key_down(VK_MENU.0);
    let shift = key_down(VK_SHIFT.0);
    let win = key_down(VK_LWIN.0) || key_down(VK_RWIN.0);
    let escape = key_down(VK_ESCAPE.0);

    let mut key = None;
    for candidate in 0x20u32..=0xDF {
        if HotkeyBinding::is_valid_key(candidate) && key_down(candidate as u16) {
            key = Some(candidate);
            break;
        }
    }

    HotkeyKeyboardSample {
        ctrl,
        alt,
        shift,
        win,
        escape,
        key,
    }
}

const DWMWA_BORDER_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(34);
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

/// Returns whether native Windows 11 DWM rounded corners are available (build
/// 22000+ with DWM composition enabled).
pub fn dwm_rounded_corners_available() -> bool {
    crate::system::windows_build() >= 22000
        && unsafe { DwmIsCompositionEnabled() }.is_ok_and(|enabled| enabled.as_bool())
}

/// Returns whether a window is currently maximized.
pub fn is_window_maximized(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe { IsZoomed(hwnd) }.as_bool()
}

/// Returns a window's outer dimensions `(width, height)` in physical pixels from
/// `GetWindowRect`, or `None` for null/invalid/empty rects.
pub fn window_outer_size(hwnd: HWND) -> Option<(i32, i32)> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}

/// Returns a window's DPI, falling back to `96` when the handle is null or
/// `GetDpiForWindow` returns `0`.
pub fn window_dpi(hwnd: HWND) -> u32 {
    if hwnd.0.is_null() {
        return 96;
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 96 } else { dpi }
}

/// Applies Windows 11 DWM corner rounding, immersive dark mode, and optional
/// border suppression to a top-level window. Returns whether setting
/// `DWMWA_WINDOW_CORNER_PREFERENCE` succeeded (`false` for null HWNDs or older
/// Windows versions where the attribute is unsupported).
pub fn apply_dwm_window_chrome(
    hwnd: HWND,
    rounded: bool,
    dark: bool,
    suppress_dwm_border: bool,
) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let corner = if rounded {
        DWMWCP_ROUND
    } else {
        DWMWCP_DONOTROUND
    };
    let dark_flag: i32 = i32::from(dark);
    unsafe {
        let corner_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        )
        .is_ok();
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
        corner_ok
    }
}

/// Sets the Windows 11 DWM border color (`COLORREF` as `0x00BBGGRR`).
/// Safely ignored on Windows versions that do not support `DWMWA_BORDER_COLOR`.
pub fn set_dwm_border_color(hwnd: HWND, colorref: u32) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            std::ptr::from_ref(&colorref).cast(),
            std::mem::size_of_val(&colorref) as u32,
        );
    }
}

/// Clips a top-level window to a rounded rectangle region (for Windows 10 where
/// DWM native rounding is unavailable).
pub fn set_rounded_window_region(hwnd: HWND, width: i32, height: i32, radius_px: i32) {
    if hwnd.0.is_null() || width <= 0 || height <= 0 {
        return;
    }
    let diameter = radius_px.saturating_mul(2).max(2);
    unsafe {
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
        if !region.is_invalid() && SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(region.0));
        }
    }
}

/// Removes any custom GDI window region, restoring the full rectangular window.
pub fn clear_window_region(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = SetWindowRgn(hwnd, None, true);
    }
}

// Real Z-order tests share the desktop's global window list, even when the
// HWNDs were created on distinct Rust test threads.
#[cfg(test)]
pub(crate) fn desktop_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());
    DESKTOP.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, DestroyWindow};

    use super::*;

    unsafe extern "system" fn test_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    #[test]
    fn reveal_detects_suppressed_dock_or_glass_visibility() {
        let _desktop = crate::window::desktop_test_guard();
        unsafe extern "system" fn suppress_show(
            hwnd: HWND,
            msg: u32,
            w: WPARAM,
            l: LPARAM,
        ) -> LRESULT {
            use windows::Win32::UI::WindowsAndMessaging::{WINDOWPOS, WM_WINDOWPOSCHANGING};
            if msg == WM_WINDOWPOSCHANGING {
                let pos = unsafe { &mut *(l.0 as *mut WINDOWPOS) };
                pos.flags.0 &= !SWP_SHOWWINDOW.0;
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        let normal = "GlideDock.RevealTest";
        let blocked = "GlideDock.RevealBlocked";
        let instance = register_class(normal, Some(test_wndproc)).unwrap();
        register_class(blocked, Some(suppress_show)).unwrap();
        for (dock_class, glass_class, expected) in [
            (blocked, normal, StackPlacementResult::DockShowFailed),
            (normal, blocked, StackPlacementResult::GlassOrderFailed),
        ] {
            let dock = create_layered_popup(instance, dock_class, "Dock", 2, 2).unwrap();
            let glass = create_layered_popup(instance, glass_class, "Glass", 2, 2).unwrap();
            let result = place_dock_stack(
                dock,
                Some(glass),
                None,
                DockZPlacement::Topmost,
                true,
                true,
                &[dock, glass],
            );
            let state = inspect_dock_stack(dock, Some(glass));
            unsafe {
                DestroyWindow(glass).unwrap();
                DestroyWindow(dock).unwrap();
            }
            assert_eq!(result, expected);
            assert_eq!(state.glass_visible, Some(false));
            assert_eq!(state.dock_visible, dock_class == normal);
        }
    }

    #[test]
    fn place_dock_stack_keeps_glass_below_dock_across_layer_transitions() {
        let _desktop = crate::window::desktop_test_guard();
        let class_name = format!("GlideDock.ZOrderTest.{}", std::process::id());
        let instance = register_class(&class_name, Some(test_wndproc)).expect("register class");
        let dock = create_layered_popup(instance, &class_name, "DockTest", 40, 20).expect("dock");
        let glass =
            create_layered_popup(instance, &class_name, "GlassTest", 40, 20).expect("glass");
        let excluded = [dock, glass];

        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Desktop,
            true,
            false,
            &excluded,
        );
        assert!(!is_window_topmost(dock));
        assert!(!is_window_topmost(glass));
        assert_eq!(unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok(), Some(glass));

        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Topmost,
            true,
            false,
            &excluded,
        );
        assert!(is_window_topmost(dock));
        assert!(is_window_topmost(glass));
        assert_eq!(unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok(), Some(glass));

        // Repeated force_z in topmost must keep glass behind dock.
        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Topmost,
            true,
            false,
            &excluded,
        );
        assert_eq!(unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok(), Some(glass));

        // Transitioning back to non-topmost must clear WS_EX_TOPMOST and preserve order.
        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Desktop,
            true,
            false,
            &excluded,
        );
        assert!(!is_window_topmost(dock));
        assert!(!is_window_topmost(glass));
        assert_eq!(unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok(), Some(glass));

        fn is_above(upper: HWND, lower: HWND) -> bool {
            let mut cur = unsafe { GetWindow(upper, GW_HWNDNEXT) }.ok();
            for _ in 0..512 {
                let Some(hwnd) = cur else {
                    return false;
                };
                if hwnd == lower {
                    return true;
                }
                cur = unsafe { GetWindow(hwnd, GW_HWNDNEXT) }.ok();
            }
            false
        }

        // Normal band raises above sibling normal windows on force_z without WS_EX_TOPMOST,
        // and preserves natural Z-order when a sibling moves in front while force_z is false.
        let sibling =
            create_layered_popup(instance, &class_name, "SiblingTest", 40, 20).expect("sibling");
        let excluded = [dock, glass, sibling];
        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Normal,
            true,
            false,
            &excluded,
        );
        assert!(!is_window_topmost(dock));
        assert!(!is_window_topmost(glass));
        assert_eq!(unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok(), Some(glass));

        unsafe {
            let _ = SetWindowPos(
                sibling,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                sibling,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        assert!(is_above(sibling, dock));
        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Normal,
            false,
            false,
            &excluded,
        );
        assert!(!is_window_topmost(dock));
        assert!(is_above(sibling, dock));
        assert_eq!(unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok(), Some(glass));

        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Normal,
            true,
            false,
            &excluded,
        );
        assert!(!is_window_topmost(dock));
        assert!(is_above(dock, sibling));
        assert_eq!(unsafe { GetWindow(dock, GW_HWNDNEXT) }.ok(), Some(glass));

        unsafe {
            let _ = DestroyWindow(sibling);
            let _ = DestroyWindow(glass);
            let _ = DestroyWindow(dock);
        }
    }

    #[test]
    fn place_dock_stack_promotes_non_topmost_pair_below_topmost_anchor() {
        let _desktop = crate::window::desktop_test_guard();
        let class_name = format!("GlideDock.TopmostAnchorTest.{}", std::process::id());
        let instance = register_class(&class_name, Some(test_wndproc)).expect("register class");
        let anchor =
            create_layered_popup(instance, &class_name, "AnchorTest", 40, 20).expect("anchor");
        let dock = create_layered_popup(instance, &class_name, "DockTest", 40, 20).expect("dock");
        let glass =
            create_layered_popup(instance, &class_name, "GlassTest", 40, 20).expect("glass");
        let z_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;

        unsafe {
            let _ = SetWindowPos(anchor, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_flags);
            let _ = SetWindowPos(anchor, Some(HWND_TOPMOST), 0, 0, 0, 0, z_flags);
            // Simulate glass created after dock and sitting above it before Topmost promotion.
            let _ = SetWindowPos(glass, Some(dock), 0, 0, 0, 0, z_flags);
            let _ = SetWindowPos(dock, Some(glass), 0, 0, 0, 0, z_flags);
        }
        assert!(is_window_topmost(anchor));
        assert!(!is_window_topmost(dock));
        assert!(!is_window_topmost(glass));

        let excluded = [dock, glass, anchor];
        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Topmost,
            true,
            false,
            &excluded,
        );

        assert!(is_window_topmost(dock));
        assert!(is_window_topmost(glass));
        assert!(is_glass_immediately_below(dock, glass));

        unsafe {
            let _ = DestroyWindow(glass);
            let _ = DestroyWindow(dock);
            let _ = DestroyWindow(anchor);
        }
    }

    #[test]
    fn place_dock_stack_heals_inverted_and_cross_band_glass() {
        let _desktop = crate::window::desktop_test_guard();
        let class_name = format!("GlideDock.HealTest.{}", std::process::id());
        let instance = register_class(&class_name, Some(test_wndproc)).expect("register class");
        let dock = create_layered_popup(instance, &class_name, "DockTest", 40, 20).expect("dock");
        let glass =
            create_layered_popup(instance, &class_name, "GlassTest", 40, 20).expect("glass");
        let excluded = [dock, glass];
        let z_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;

        for placement in [
            DockZPlacement::Desktop,
            DockZPlacement::Normal,
            DockZPlacement::Topmost,
        ] {
            // 1. Invert within the same band (`glass` directly above `dock`).
            unsafe {
                let _ = SetWindowPos(dock, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_flags);
                let _ = SetWindowPos(glass, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_flags);
                let _ = SetWindowPos(dock, Some(glass), 0, 0, 0, 0, z_flags);
            }
            place_dock_stack(dock, Some(glass), None, placement, false, false, &excluded);
            assert!(
                is_glass_immediately_below(dock, glass),
                "same-band inversion must heal for {placement:?}"
            );

            // 2. Cross-band split (`glass` topmost while `dock` is non-topmost).
            unsafe {
                let _ = SetWindowPos(dock, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_flags);
                let _ = SetWindowPos(glass, Some(HWND_TOPMOST), 0, 0, 0, 0, z_flags);
            }
            place_dock_stack(dock, Some(glass), None, placement, false, false, &excluded);
            assert!(
                is_glass_immediately_below(dock, glass),
                "cross-band split must heal for {placement:?}"
            );
        }

        unsafe {
            let _ = DestroyWindow(glass);
            let _ = DestroyWindow(dock);
        }
    }

    #[test]
    fn place_dock_stack_reshows_hidden_glass_when_dock_is_visible() {
        let _desktop = crate::window::desktop_test_guard();
        let class_name = format!("GlideDock.ReshowGlassTest.{}", std::process::id());
        let instance = register_class(&class_name, Some(test_wndproc)).expect("register class");
        let dock = create_layered_popup(instance, &class_name, "DockTest", 40, 20).expect("dock");
        let glass =
            create_layered_popup(instance, &class_name, "GlassTest", 40, 20).expect("glass");
        let excluded = [dock, glass];

        set_bounds(dock, -32000, -32000, 40, 20, true);
        set_window_visible(glass, false);
        assert!(unsafe { IsWindowVisible(dock) }.as_bool());
        assert!(!unsafe { IsWindowVisible(glass) }.as_bool());

        place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Desktop,
            false,
            false,
            &excluded,
        );

        assert!(unsafe { IsWindowVisible(glass) }.as_bool());
        assert!(is_glass_immediately_below(dock, glass));

        unsafe {
            let _ = DestroyWindow(glass);
            let _ = DestroyWindow(dock);
        }
    }

    #[test]
    fn copydata_payload_requires_readable_memory() {
        const TAG: usize = 0x4C44_4F43;
        // Beyond the last user-mode address, so VirtualQuery cannot describe it.
        const OUTSIDE_USER_SPACE: usize = 0x0000_7FFF_FFFF_F000;

        let mut buffer = [7u8, 8, 9, 10];
        let payload = std::ptr::from_mut(&mut buffer).cast::<std::ffi::c_void>();
        assert!(
            readable_region(payload, buffer.len()),
            "a live stack buffer is committed and readable"
        );

        let valid = COPYDATASTRUCT {
            dwData: TAG,
            cbData: buffer.len() as u32,
            lpData: payload,
        };
        let frame = |struct_ptr: &COPYDATASTRUCT| LPARAM(std::ptr::from_ref(struct_ptr) as isize);
        assert_eq!(
            unsafe { copydata_payload(frame(&valid), TAG, 64) },
            Some(buffer.to_vec())
        );

        assert!(unsafe { copydata_payload(LPARAM(0), TAG, 64) }.is_none());
        assert!(
            unsafe { copydata_payload(LPARAM(OUTSIDE_USER_SPACE as isize), TAG, 64) }.is_none(),
            "an lparam outside the address space must not be dereferenced"
        );
        let dangling = COPYDATASTRUCT {
            lpData: OUTSIDE_USER_SPACE as *mut std::ffi::c_void,
            ..valid
        };
        assert!(
            unsafe { copydata_payload(frame(&dangling), TAG, 64) }.is_none(),
            "unmapped lpData must not be copied"
        );

        let rejects = [
            (
                "foreign tag",
                COPYDATASTRUCT {
                    dwData: TAG + 1,
                    ..valid
                },
            ),
            ("empty payload", COPYDATASTRUCT { cbData: 0, ..valid }),
            (
                "oversized",
                COPYDATASTRUCT {
                    cbData: 65,
                    ..valid
                },
            ),
            (
                "null lpData",
                COPYDATASTRUCT {
                    lpData: std::ptr::null_mut(),
                    ..valid
                },
            ),
        ];
        for (case, struct_) in rejects {
            assert!(
                unsafe { copydata_payload(frame(&struct_), TAG, 64) }.is_none(),
                "frame with {case} must be rejected"
            );
        }
    }

    #[test]
    fn topmost_reanchor_only_fires_when_a_shell_surface_sits_below_dock() {
        let taskbar = HWND(10 as _);
        let flyout = HWND(11 as _);
        let glass = HWND(20 as _);
        let other_topmost = HWND(30 as _);

        // Already below both taskbar and flyout (only glass/other windows below dock): no move needed.
        assert!(!needs_topmost_reanchor(
            &[glass, other_topmost],
            &[taskbar, flyout]
        ));
        assert!(!needs_topmost_reanchor(&[], &[taskbar]));
        assert!(!needs_topmost_reanchor(&[glass], &[]));

        // Taskbar or flyout slipped underneath dock: must re-anchor below shell surfaces.
        assert!(needs_topmost_reanchor(
            &[glass, taskbar],
            &[taskbar, flyout]
        ));
        assert!(needs_topmost_reanchor(&[glass, flyout], &[taskbar, flyout]));
    }

    #[test]
    fn hide_dock_and_glass_and_above_check_work_together() {
        let _desktop = crate::window::desktop_test_guard();
        let class_name = format!("GlideDock.HideAndAboveTest.{}", std::process::id());
        let instance = register_class(&class_name, Some(test_wndproc)).expect("register class");
        let dock = create_layered_popup(instance, &class_name, "DockTest", 40, 20).expect("dock");
        let glass =
            create_layered_popup(instance, &class_name, "GlassTest", 40, 20).expect("glass");
        let excluded = [dock, glass];
        let z_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;

        unsafe {
            let _ = SetWindowPos(dock, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_flags);
            let _ = SetWindowPos(glass, Some(HWND_TOPMOST), 0, 0, 0, 0, z_flags);
        }
        assert!(is_glass_above_dock(dock, glass));

        let placed = place_dock_stack(
            dock,
            Some(glass),
            None,
            DockZPlacement::Topmost,
            true,
            true,
            &excluded,
        );
        assert_eq!(placed, StackPlacementResult::Verified);
        assert!(!is_glass_above_dock(dock, glass));
        assert!(is_glass_immediately_below(dock, glass));

        hide_dock_and_glass(dock, Some(glass));
        assert!(!unsafe { IsWindowVisible(dock) }.as_bool());
        assert!(!unsafe { IsWindowVisible(glass) }.as_bool());

        unsafe {
            let _ = DestroyWindow(glass);
            let _ = DestroyWindow(dock);
        }
    }

    #[test]
    fn window_state_helpers_report_visibility_and_idle_move_size() {
        let _desktop = crate::window::desktop_test_guard();
        assert_eq!(is_window_in_move_size(HWND::default()), Some(false));
        assert!(!is_window_visible(HWND::default()));
        assert!(!is_window_iconic(HWND::default()));

        let class_name = format!("GlideDock.WindowStateTest.{}", std::process::id());
        let instance = register_class(&class_name, Some(test_wndproc)).expect("register class");
        let hwnd =
            create_layered_popup(instance, &class_name, "StateTest", 40, 20).expect("window");

        assert!(!is_window_visible(hwnd));
        assert!(!is_window_iconic(hwnd));
        assert_eq!(is_window_in_move_size(hwnd), Some(false));

        set_bounds(hwnd, -32000, -32000, 40, 20, true);
        assert!(is_window_visible(hwnd));
        assert_eq!(is_window_in_move_size(hwnd), Some(false));

        set_window_visible(hwnd, false);
        assert!(!is_window_visible(hwnd));

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn rounded_window_region_and_chrome_helpers_work_on_real_hwnd() {
        use windows::Win32::Graphics::Gdi::{GDI_REGION_TYPE, GetWindowRgn};

        let _desktop = crate::window::desktop_test_guard();
        assert!(!is_window_maximized(HWND::default()));
        assert_eq!(window_outer_size(HWND::default()), None);
        assert_eq!(window_dpi(HWND::default()), 96);
        assert!(!apply_dwm_window_chrome(
            HWND::default(),
            true,
            false,
            false
        ));

        let class_name = format!("GlideDock.RoundedRegionTest.{}", std::process::id());
        let instance = register_class(&class_name, Some(test_wndproc)).expect("register class");
        let hwnd =
            create_layered_popup(instance, &class_name, "RoundTest", 120, 80).expect("window");

        assert_eq!(window_outer_size(hwnd), Some((120, 80)));
        assert!(!is_window_maximized(hwnd));
        assert!(window_dpi(hwnd) >= 96);

        let probe = unsafe { CreateRectRgn(0, 0, 1, 1) };
        assert!(!probe.is_invalid());
        set_rounded_window_region(hwnd, 120, 80, 8);
        let rgn_kind = unsafe { GetWindowRgn(hwnd, probe) };
        assert_ne!(rgn_kind, GDI_REGION_TYPE(0));

        clear_window_region(hwnd);
        let cleared_kind = unsafe { GetWindowRgn(hwnd, probe) };
        assert_eq!(cleared_kind, GDI_REGION_TYPE(0));

        unsafe {
            let _ = DeleteObject(HGDIOBJ(probe.0));
        }
        assert_eq!(
            apply_dwm_window_chrome(hwnd, true, false, false),
            dwm_rounded_corners_available()
        );

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
