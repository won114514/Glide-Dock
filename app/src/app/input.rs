//! Win32 message dispatch, hit-testing, hover/press/drag, and drop handling.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use dock_core::events::DockCommand;
use dock_core::geometry::Point;
use dock_core::layout::{insertion_index, insertion_index_excluding};
use dock_core::models::{
    AutoHideMode, BackgroundStyle, DockLayer, HoverPreset, ItemKind, is_recycle_bin_target,
};
use dock_core::settings_ipc::{COPYDATA_UI_MAGIC, MAX_COPYDATA_BYTES};
use dock_core::state::{DragSession, MenuTarget};
use dock_platform_windows::{
    DockZPlacement, DropPayload, GlassBackdrop, StackPlacementResult, WM_APP_DISPLAY_STATE,
    WM_APP_FOREGROUND_CHANGED, WM_APP_GLASS_Z_DRIFT, WM_APP_LAUNCH_RESULT, WM_APP_RECYCLE_RESULT,
    WM_APP_STORE_APPS, WM_APP_SYSTEM_ITEMS, WM_APP_WINDOW_EVENT, WM_ICON_READY, WM_PATHS_RESOLVED,
    WorkArea, animations_enabled, capture_mouse, clear_display_event_pending,
    clear_glass_z_drift_pending, clear_window_event_pending, copydata_payload, cursor_position,
    focus_dock_window, foreground_window, has_window_overlapping_rect,
    is_desktop_or_taskbar_window, is_dock_occluded, is_glass_above_dock,
    is_glass_immediately_below, parse_drop, place_dock_stack, release_mouse,
    restore_foreground_window, screen_to_client, take_pending_foreground_hwnd,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_APPS, VK_END, VK_ESCAPE, VK_F10, VK_HOME,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCLIENT, HTTRANSPARENT, MA_ACTIVATE, MA_NOACTIVATE, PostMessageW,
    PostQuitMessage, SWP_NOZORDER, SWP_SHOWWINDOW, SetTimer, WA_INACTIVE, WINDOWPOS, WM_ACTIVATE,
    WM_CAPTURECHANGED, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_DROPFILES, WM_ENDSESSION,
    WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_QUERYENDSESSION, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WM_WINDOWPOSCHANGED,
};

const WM_DWMCOMPOSITIONCHANGED: u32 = 0x031E;
const GLASS_Z_REPAIR_BURST_LIMIT: u8 = 8;
const GLASS_Z_REPAIR_WINDOW: Duration = Duration::from_millis(500);

use super::frame_stats::FrameStats;
use super::menu::MenuView;
use super::{
    DISPLAY_SYNC_DEBOUNCE_MS, DRAG_REMOVE_GAP_DIP, DRAG_THRESHOLD_DIP, DockApp, EDGE_DWELL_SECS,
    EDGE_REWAKE_COOLDOWN_SECS, EDGE_WAKE_GRACE_SECS, HOTKEY_TOGGLE_ID, TIMER_DISPLAY_SYNC,
    TIMER_TOOLTIP, WM_APP_ANNOUNCEMENTS, WM_APP_DIAGNOSTICS, WM_APP_ENSURE_TRAY,
    WM_APP_FONT_MANAGE, WM_APP_ICON_MANAGE, WM_APP_ICON_PICKED, WM_APP_OPEN_SETTINGS,
    WM_APP_SETTINGS_COMMAND, WM_MOUSELEAVE, key_down, mouse_point, screen_point,
};

mod buttons;
mod drag;
mod keyboard;
mod layer;
mod menu_navigation;
mod mouse;
pub(super) use menu_navigation::{MenuKey, MenuPicker, PopupFocus};
impl DockApp {
    /// Handles one window message. Unknown messages go to `DefWindowProc` by
    /// the window procedure wrapper.
    pub fn handle_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if self.menu.as_ref().is_some_and(|menu| menu.hwnd() == hwnd) {
            return self.handle_menu_window_message(hwnd, msg, wparam, lparam);
        }
        if self
            .menu_pool
            .as_ref()
            .is_some_and(|pool| pool.hwnd() == hwnd)
        {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if self
            .tray_menu
            .as_ref()
            .is_some_and(|menu| menu.hwnd == hwnd)
        {
            return self.handle_tray_menu_message(hwnd, msg, wparam, lparam);
        }
        if let Some(event) = self
            .tray
            .as_ref()
            .and_then(|tray| tray.handle_message(msg, lparam))
        {
            self.on_tray_event(event);
            return LRESULT(0);
        }
        match msg {
            WM_MOUSEMOVE => {
                self.on_mouse_move(lparam);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                self.flush_pending_mouse_move();
                let delta = ((wparam.0 >> 16) as u16) as i16;
                if self.menu.is_some() {
                    self.on_menu_wheel(delta);
                } else {
                    self.on_mouse_wheel(delta);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                self.on_mouse_leave();
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                self.flush_pending_mouse_move();
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "left button down");
                self.on_left_down(point);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                self.flush_pending_mouse_move();
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "left button up");
                self.on_left_up(point);
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                self.flush_pending_mouse_move();
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "right button down");
                self.on_right_down(point);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                self.flush_pending_mouse_move();
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "right button up");
                self.on_right_up(point);
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE => {
                self.cancel_drag(true);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // Releasing capture on a normal mouse-up is synchronous. The
                // drag has already been taken and the click should complete.
                self.cancel_drag(false);
                LRESULT(0)
            }
            WM_DROPFILES => {
                let payload = parse_drop(windows::Win32::UI::Shell::HDROP(wparam.0 as *mut c_void));
                self.on_drop(payload);
                LRESULT(0)
            }
            WM_HOTKEY => {
                self.on_hotkey(wparam.0 as i32);
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CHAR if self.menu.is_some() => {
                self.on_menu_char(wparam);
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if (self.menu.is_some() || self.tray_menu.is_some())
                    && !MenuKey::accept_keydown(wparam, lparam)
                {
                    return LRESULT(0);
                }
                if self.menu.is_some() {
                    self.on_menu_key(wparam.0 as u16);
                } else if self.tray_menu.is_some() {
                    self.on_tray_menu_key(wparam.0 as u16);
                } else {
                    self.on_key_down(wparam.0 as u32);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                let state = (wparam.0 & 0xFFFF) as u32;
                if state == WA_INACTIVE {
                    self.click_prev_foreground = None;
                    let activated = HWND(lparam.0 as *mut c_void);
                    let external = activated.0.is_null() || !self.own_hwnds().contains(&activated);
                    if external && self.state.keyboard_focused {
                        if self.state.menu_open {
                            self.close_menu();
                        }
                        self.dismiss_keyboard_summon(false);
                    } else if external && self.state.drag.is_none() {
                        if self.state.menu_open {
                            self.close_menu();
                        }
                        self.prev_foreground = None;
                        if self.summoned {
                            self.summoned = false;
                            self.summoned_interacted = false;
                            self.edge_wake_grace_until = None;
                            self.sync_auto_hide_state();
                            self.apply_dock_layer();
                            self.sync_edge_poll_timer();
                        }
                    }
                }
                LRESULT(0)
            }
            WM_ICON_READY => {
                self.on_icons_ready();
                LRESULT(0)
            }
            WM_PATHS_RESOLVED => {
                self.on_paths_resolved();
                LRESULT(0)
            }
            WM_APP_STORE_APPS => {
                self.on_store_apps();
                LRESULT(0)
            }
            WM_APP_SYSTEM_ITEMS => {
                self.on_system_items();
                LRESULT(0)
            }
            WM_APP_RECYCLE_RESULT => {
                self.on_recycle_result();
                LRESULT(0)
            }
            WM_TIMER => {
                self.on_timer(wparam.0);
                LRESULT(0)
            }
            WM_NCHITTEST => LRESULT(self.hit_test(lparam) as isize),
            WM_MOUSEACTIVATE => {
                if self.config.appearance.layer == DockLayer::Dynamic {
                    self.click_prev_foreground =
                        foreground_window().filter(|hwnd| !self.own_hwnds().contains(hwnd));
                    LRESULT(MA_ACTIVATE as isize)
                } else {
                    self.click_prev_foreground = None;
                    LRESULT(MA_NOACTIVATE as isize)
                }
            }
            WM_SETTINGCHANGE => {
                self.on_setting_changed();
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut paint);
                    let _ = EndPaint(hwnd, &paint);
                }
                if self.presenter.recover_on_paint() {
                    self.animate();
                }
                LRESULT(0)
            }
            WM_COPYDATA => {
                if !self.settings.accepts_sender(HWND(wparam.0 as *mut c_void)) {
                    tracing::warn!("ignoring WM_COPYDATA from an unexpected process");
                    return LRESULT(0);
                }
                if let Some(bytes) =
                    unsafe { copydata_payload(lparam, COPYDATA_UI_MAGIC, MAX_COPYDATA_BYTES) }
                {
                    self.on_settings_copydata(&bytes);
                    return LRESULT(1);
                }
                LRESULT(0)
            }
            WM_APP_SETTINGS_COMMAND => {
                self.on_update_worker_ready();
                LRESULT(0)
            }
            WM_APP_ANNOUNCEMENTS => {
                self.on_announcements_ready();
                LRESULT(0)
            }
            WM_APP_FONT_MANAGE => {
                self.on_font_manage_updated();
                LRESULT(0)
            }
            WM_APP_ICON_MANAGE => {
                self.on_icon_manage_updated();
                LRESULT(0)
            }
            WM_APP_ICON_PICKED => {
                self.on_icon_picked();
                LRESULT(0)
            }
            WM_APP_DIAGNOSTICS => {
                self.on_diagnostics_ready();
                LRESULT(0)
            }
            WM_APP_OPEN_SETTINGS => {
                self.show_settings();
                LRESULT(1)
            }
            WM_APP_ENSURE_TRAY => {
                if self.tray.is_some() {
                    self.ensure_tray_installed();
                    LRESULT(1)
                } else {
                    LRESULT(0)
                }
            }
            WM_APP_WINDOW_EVENT => {
                clear_window_event_pending();
                self.on_window_event();
                LRESULT(0)
            }
            WM_APP_FOREGROUND_CHANGED => {
                let foreground = take_pending_foreground_hwnd(HWND(lparam.0 as *mut c_void));
                self.on_foreground_changed(foreground);
                LRESULT(0)
            }
            WM_APP_DISPLAY_STATE => {
                clear_display_event_pending();
                self.on_display_state_event();
                LRESULT(0)
            }
            WM_APP_LAUNCH_RESULT => {
                self.on_launch_results();
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGED => {
                if hwnd == self.hwnd && self.window_visible && self.native_glass {
                    let wp = lparam.0 as *const WINDOWPOS;
                    if !wp.is_null() {
                        let flags = unsafe { (*wp).flags };
                        if ((flags.0 & SWP_NOZORDER.0) == 0 || (flags.0 & SWP_SHOWWINDOW.0) != 0)
                            && self
                                .glass
                                .as_ref()
                                .and_then(GlassBackdrop::popup_hwnd)
                                .is_some_and(|popup| !is_glass_immediately_below(self.hwnd, popup))
                        {
                            self.queue_glass_z_sync();
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_APP_GLASS_Z_DRIFT => {
                clear_glass_z_drift_pending();
                self.glass_z_sync_queued = false;
                self.repair_glass_z_order();
                LRESULT(0)
            }
            WM_DWMCOMPOSITIONCHANGED => {
                self.on_dwm_changed();
                LRESULT(0)
            }
            WM_QUERYENDSESSION => {
                // Flush debounced edits before Windows ends the session; a forced
                // logoff may not deliver a later WM_CLOSE.
                self.save_now();
                LRESULT(1)
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    self.save_now();
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                self.quit();
                LRESULT(0)
            }
            WM_DESTROY => {
                self.kill_all_timers();
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub(super) fn check_edge_reveal(&mut self) {
        let Some(cursor) = cursor_position() else {
            self.edge_dwell_since = None;
            return;
        };
        let in_entry_zone = self.cursor_in_edge_trigger_zone(cursor);
        let in_hold_zone = self.cursor_in_edge_hold_zone(cursor);
        if self.summoned && !self.state.keyboard_focused {
            let now = Instant::now();
            if in_hold_zone || self.state.cursor.is_some() {
                self.edge_wake_grace_until =
                    Some(now + std::time::Duration::from_secs_f32(EDGE_WAKE_GRACE_SECS));
            }
            let grace_active = self.edge_wake_grace_until.is_some_and(|until| now < until);
            if !grace_active
                && !in_hold_zone
                && self.state.cursor.is_none()
                && !self.state.menu_open
                && self.state.drag.is_none()
            {
                self.summoned = false;
                self.sync_auto_hide_state();
                if !self.summoned_interacted
                    && !self.should_auto_hide()
                    && let Some(prev) = self.prev_foreground.take()
                    && foreground_window() == Some(self.hwnd)
                {
                    restore_foreground_window(prev);
                } else if self.summoned_interacted {
                    self.prev_foreground = None;
                }
                self.summoned_interacted = false;
                self.apply_dock_layer_with_force(false);
                self.sync_edge_poll_timer();
            }
            return;
        }

        if !self.config.behavior.edge_reveal
            || (self.fullscreen_active && self.config.behavior.yield_to_fullscreen)
        {
            self.edge_dwell_since = None;
            return;
        }
        if !in_hold_zone {
            self.edge_dwell_since = None;
            self.last_hide_at = None;
            return;
        }
        if self.edge_dwell_since.is_none() && !in_entry_zone {
            return;
        }
        let now = Instant::now();
        if self.edge_dwell_since.is_none()
            && self
                .last_hide_at
                .is_some_and(|at| now.duration_since(at).as_secs_f32() < EDGE_REWAKE_COOLDOWN_SECS)
        {
            return;
        }
        let needs_wake = self.dock_hidden
            || self.auto_hide_timer
            || self.reveal_spring.spring.target <= 0.0
            || (self.layer_placement != DockZPlacement::Topmost
                && is_dock_occluded(self.dock_rest_screen_rect(), self.hwnd, &self.own_hwnds()));
        if !needs_wake {
            self.edge_dwell_since = None;
            return;
        }
        let since = *self.edge_dwell_since.get_or_insert(now);
        if now.duration_since(since).as_secs_f32() >= EDGE_DWELL_SECS {
            self.edge_dwell_since = None;
            self.manual_hidden = false;
            self.prev_foreground =
                foreground_window().filter(|hwnd| !self.own_hwnds().contains(hwnd));
            self.summoned_interacted = false;
            self.summoned = true;
            self.edge_wake_grace_until =
                Some(now + std::time::Duration::from_secs_f32(EDGE_WAKE_GRACE_SECS));
            self.begin_show_animation();
            if !self.window_visible {
                return;
            }
            self.apply_dock_layer_with_force(true);
            if self.config.appearance.layer == DockLayer::Dynamic {
                focus_dock_window(self.hwnd);
                self.apply_dock_layer_with_force(true);
            }
            self.sync_edge_poll_timer();
        }
    }

    pub(super) fn cursor_in_edge_trigger_zone(&self, cursor: POINT) -> bool {
        edge_zone_contains(
            self.monitor.screen,
            self.monitor.work,
            self.dock_rest_screen_rect(),
            self.monitor.dpi_scale,
            cursor,
            false,
        )
    }

    pub(super) fn cursor_in_edge_hold_zone(&self, cursor: POINT) -> bool {
        edge_zone_contains(
            self.monitor.screen,
            self.monitor.work,
            self.dock_rest_screen_rect(),
            self.monitor.dpi_scale,
            cursor,
            true,
        )
    }

    pub(super) fn should_auto_hide(&self) -> bool {
        if self.manual_hidden {
            return true;
        }
        if !self.config.behavior.auto_hide {
            return false;
        }
        if self.summoned
            || self.state.cursor.is_some()
            || self.state.menu_open
            || self.state.drag.is_some()
            || self.state.keyboard_focused
        {
            return false;
        }
        match self.config.behavior.auto_hide_mode {
            AutoHideMode::Always => true,
            AutoHideMode::Smart => {
                has_window_overlapping_rect(self.dock_rest_screen_rect(), &self.own_hwnds())
            }
        }
    }

    pub(super) fn sync_auto_hide_state(&mut self) {
        if !self.persist || self.startup.waiting() {
            return;
        }
        if self.should_auto_hide() {
            if self.manual_hidden {
                self.begin_hide_animation();
            } else if !self.dock_hidden && self.reveal_spring.spring.target > 0.5 {
                self.schedule_auto_hide_timer();
            }
        } else {
            self.kill_auto_hide_timer();
            if self.dock_hidden || self.reveal_spring.spring.target < 0.99 {
                self.begin_show_animation();
            }
        }
    }

    pub(super) fn needs_edge_poll(&self) -> bool {
        if !self.persist || self.shutdown_done {
            return false;
        }
        if self.summoned && !self.state.keyboard_focused {
            return true;
        }
        if !self.config.behavior.edge_reveal
            || (self.fullscreen_active && self.config.behavior.yield_to_fullscreen)
        {
            return false;
        }
        self.dock_hidden
            || self.auto_hide_timer
            || self.reveal_spring.spring.target <= 0.0
            || (self.config.appearance.layer != DockLayer::Topmost
                && self.layer_placement != DockZPlacement::Topmost
                && is_dock_occluded(self.dock_rest_screen_rect(), self.hwnd, &self.own_hwnds()))
    }

    fn hit_test(&self, lparam: LPARAM) -> i32 {
        if self.dock_hidden || !self.window_visible {
            return HTTRANSPARENT;
        }
        let screen = screen_point(lparam);
        let client = screen_to_client(self.hwnd, screen);
        let point = Point::new(client.x as f32, client.y as f32);
        if self.presented_clip.is_some_and(|clip| point.y >= clip) {
            return HTTRANSPARENT;
        }
        if self.hit_shapes.iter().any(|shape| shape.contains(point)) {
            return HTCLIENT as i32;
        }
        HTTRANSPARENT
    }
}

fn edge_zone_contains(
    screen: WorkArea,
    work: WorkArea,
    rest: WorkArea,
    dpi_scale: f32,
    cursor: POINT,
    hold: bool,
) -> bool {
    let scale = dpi_scale.clamp(0.5, 4.0);
    let pad_x = (if hold { 36.0 } else { 24.0 } * scale).round() as i32;
    let corner_guard = (if hold { 36.0 } else { 48.0 } * scale).round() as i32;
    let min_x = (rest.left - pad_x).max(screen.left + corner_guard);
    let max_x = (rest.right + pad_x).min(screen.right - corner_guard);
    if cursor.x < min_x || cursor.x > max_x {
        return false;
    }
    let has_bottom_taskbar = work.bottom < screen.bottom;
    let band = (if hold { 13.0 } else { 5.0 } * scale).round() as i32;
    if has_bottom_taskbar {
        let bottom_slack = if hold { 6 } else { 2 };
        let screen_band = if hold { 8 } else { 3 };
        (cursor.y >= work.bottom - band && cursor.y <= work.bottom + bottom_slack)
            || (cursor.y >= screen.bottom - screen_band && cursor.y <= screen.bottom)
    } else {
        cursor.y >= screen.bottom - band && cursor.y <= screen.bottom
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_desired_placement(
    layer: DockLayer,
    auto_hide: bool,
    _auto_hide_mode: AutoHideMode,
    yield_to_fullscreen: bool,
    fullscreen_active: bool,
    summoned: bool,
    menu_active: bool,
    cursor_inside: bool,
    dragging: bool,
    keyboard_focused: bool,
    auto_hide_timer: bool,
    reveal_active: bool,
    manual_hidden: bool,
    was_raised: bool,
) -> DockZPlacement {
    let hiding_from_raised =
        (auto_hide || manual_hidden) && was_raised && (auto_hide_timer || reveal_active);
    if layer == DockLayer::Dynamic {
        if !summoned
            && !menu_active
            && !hiding_from_raised
            && fullscreen_active
            && yield_to_fullscreen
        {
            return DockZPlacement::Desktop;
        }
        return DockZPlacement::Normal;
    }
    if summoned || menu_active || hiding_from_raised {
        return DockZPlacement::Topmost;
    }
    if fullscreen_active && yield_to_fullscreen {
        return DockZPlacement::Desktop;
    }
    if auto_hide && (cursor_inside || dragging || keyboard_focused) {
        return DockZPlacement::Topmost;
    }
    match layer {
        DockLayer::Desktop => DockZPlacement::Desktop,
        DockLayer::Dynamic => DockZPlacement::Normal,
        DockLayer::Topmost => DockZPlacement::Topmost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_events_use_the_existing_debounce_without_waking_the_renderer() {
        crate::app::with_test_dock(1, |app| {
            app.persist = true;
            app.config.appearance.background_style = BackgroundStyle::LiquidGlass;
            for visible in [false, true] {
                app.window_visible = visible;
                app.native_glass = visible;
                for _ in 0..8 {
                    app.handle_message(app.hwnd, WM_APP_DISPLAY_STATE, WPARAM(0), LPARAM(0));
                }
                assert!(app.display_sync_timer);
                assert!(!app.frames.active());
                assert_eq!(app.native_glass, visible);
            }
        });
    }

    #[test]
    fn desired_placement_respects_layers_fullscreen_yield_menus_and_auto_hide_modes() {
        // Resting states by layer
        assert_eq!(
            compute_desired_placement(
                DockLayer::Desktop,
                false,
                AutoHideMode::Always,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            DockZPlacement::Desktop
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Dynamic,
                false,
                AutoHideMode::Always,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            DockZPlacement::Normal
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Dynamic,
                false,
                AutoHideMode::Always,
                true,
                false,
                true,
                true,
                true,
                true,
                true,
                false,
                false,
                false,
                false
            ),
            DockZPlacement::Normal
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Topmost,
                false,
                AutoHideMode::Always,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            DockZPlacement::Topmost
        );
        // Fullscreen yield overrides Topmost, Dynamic, & Always auto-hide when not hiding
        assert_eq!(
            compute_desired_placement(
                DockLayer::Topmost,
                true,
                AutoHideMode::Always,
                true,
                true,
                false,
                false,
                true,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            DockZPlacement::Desktop
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Dynamic,
                false,
                AutoHideMode::Always,
                true,
                true,
                false,
                false,
                true,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            DockZPlacement::Desktop
        );
        // Fullscreen yield preserves hide animation while a raised dock is hiding
        assert_eq!(
            compute_desired_placement(
                DockLayer::Topmost,
                true,
                AutoHideMode::Smart,
                true,
                true,
                false,
                false,
                false,
                false,
                false,
                true,
                true,
                false,
                true
            ),
            DockZPlacement::Topmost
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Dynamic,
                true,
                AutoHideMode::Smart,
                true,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                true,
                false,
                true
            ),
            DockZPlacement::Normal
        );
        // Open menu keeps dock topmost on Desktop layer
        assert_eq!(
            compute_desired_placement(
                DockLayer::Desktop,
                false,
                AutoHideMode::Always,
                true,
                false,
                false,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            DockZPlacement::Topmost
        );
        // Occluded Desktop auto-hide (was_raised=false) must NOT jump to Topmost just to hide
        assert_eq!(
            compute_desired_placement(
                DockLayer::Desktop,
                true,
                AutoHideMode::Smart,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                true,
                true,
                false,
                false
            ),
            DockZPlacement::Desktop
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Desktop,
                true,
                AutoHideMode::Always,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                true,
                true,
                false,
                false
            ),
            DockZPlacement::Desktop
        );
        // Raised/summoned Desktop auto-hide (was_raised=true) stays topmost during delay/slide-out
        assert_eq!(
            compute_desired_placement(
                DockLayer::Desktop,
                true,
                AutoHideMode::Always,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                true,
                true,
                false,
                true
            ),
            DockZPlacement::Topmost
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Desktop,
                true,
                AutoHideMode::Smart,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            DockZPlacement::Desktop
        );
        assert_eq!(
            compute_desired_placement(
                DockLayer::Desktop,
                true,
                AutoHideMode::Smart,
                true,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                true,
                false,
                true
            ),
            DockZPlacement::Topmost
        );
    }

    #[test]
    fn pending_scroll_and_reorder_cannot_redirect_input() {
        crate::app::with_test_dock(200, |app| {
            app.config.appearance.render_mode = dock_core::models::RenderMode::Cpu;
            assert!(app.stage_frame());
            let point = app.layout.icons[0].center();
            assert_eq!(app.hit_icon(point), Some(0));
            app.on_mouse_wheel(-120);
            assert!(!app.viewport_presented());
            assert!(app.hit_icon(point).is_none());
            assert!(app.right_target(point).is_none());
            assert!(app.visible_shortcut_id(0).is_none());
            assert!(app.stage_frame());
            let point = app.layout.icons[0].center();
            assert_eq!(app.hit_icon(point), Some(3));
            app.config.items.swap(3, 4);
            assert!(app.hit_icon(point).is_none());
            assert!(!app.viewport_presented());
        });
    }

    #[test]
    fn right_click_switches_to_another_item_and_toggles_the_same_one() {
        crate::app::with_test_dock(5, |app| {
            app.config.appearance.render_mode = dock_core::models::RenderMode::Cpu;
            assert!(app.stage_frame());
            let first = app.layout.icons[0].center();
            let last = app.layout.icons[4].center();
            app.on_right_down(first);
            app.on_right_up(first);
            let popup = app.menu.as_ref().unwrap().hwnd();
            app.on_right_down(last);
            app.on_right_up(last);
            let menu = app.menu.as_ref().unwrap();
            assert_eq!(menu.hwnd(), popup);
            assert_eq!(menu.target, MenuTarget::Item(app.config.items[4].id));
            assert!(!menu.closing);
            app.on_right_down(last);
            app.on_right_up(last);
            assert!(app.menu.as_ref().unwrap().closing);
            app.close_menu_immediately();
        });
    }

    #[test]
    fn keyboard_selection_scrolls_with_the_viewport_and_wraps() {
        crate::app::with_test_dock(1200, |app| {
            app.config.appearance.render_mode = dock_core::models::RenderMode::Cpu;
            app.state.keyboard_focused = true;
            assert!(app.items_overflow());
            for (key, index) in [(VK_END, 1199), (VK_RIGHT, 0), (VK_LEFT, 1199), (VK_HOME, 0)] {
                app.on_key_down(u32::from(key.0));
                assert_eq!(app.state.keyboard_selected, Some(index));
                assert!(app.to_visible_slot(index).is_some());
                assert_eq!(app.state.hovered, Some(index));
                assert!(app.stage_frame());
                assert_eq!(
                    app.visible_shortcut_id(0),
                    Some(app.config.items[app.viewport_offset].id)
                );
            }
            app.on_mouse_wheel(-120);
            assert!(app.state.keyboard_selected.is_none());
        });
    }

    #[test]
    fn edge_zone_hysteresis_holds_small_cursor_jitter() {
        let screen = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let work = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let rest = WorkArea {
            left: 600,
            top: 950,
            right: 1320,
            bottom: 1020,
        };

        // Entry requires tight 5px band above work.bottom
        assert!(edge_zone_contains(
            screen,
            work,
            rest,
            1.0,
            POINT { x: 960, y: 1030 },
            false
        ));
        assert!(!edge_zone_contains(
            screen,
            work,
            rest,
            1.0,
            POINT { x: 960, y: 1024 },
            false
        ));
        // Hold zone absorbs minor vertical/horizontal jitter once dwelling/summoned
        assert!(edge_zone_contains(
            screen,
            work,
            rest,
            1.0,
            POINT { x: 960, y: 1024 },
            true
        ));
        assert!(edge_zone_contains(
            screen,
            work,
            rest,
            1.0,
            POINT { x: 570, y: 1030 },
            true
        ));
        // Farther away still exits hold zone cleanly
        assert!(!edge_zone_contains(
            screen,
            work,
            rest,
            1.0,
            POINT { x: 960, y: 1010 },
            true
        ));
    }
}
