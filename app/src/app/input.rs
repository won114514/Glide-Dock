//! Win32 message dispatch, hit-testing, hover/press/drag, and drop handling.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use dock_core::events::DockCommand;
use dock_core::geometry::Point;
use dock_core::layout::{insertion_index, insertion_index_excluding};
use dock_core::models::{AutoHideMode, DockLayer, HoverPreset, ItemKind, is_recycle_bin_target};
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
    TIMER_TOOLTIP, WM_APP_ENSURE_TRAY, WM_APP_FONT_MANAGE, WM_APP_OPEN_SETTINGS,
    WM_APP_SETTINGS_COMMAND, WM_MOUSELEAVE, key_down, mouse_point, screen_point,
};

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
                let delta = ((wparam.0 >> 16) as u16) as i16;
                self.on_mouse_wheel(delta);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                self.on_mouse_leave();
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "left button down");
                self.on_left_down(point);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "left button up");
                self.on_left_up(point);
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "right button down");
                self.on_right_down(point);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let point = mouse_point(lparam);
                tracing::debug!(x = point.x, y = point.y, "right button up");
                self.on_right_up(point);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // Releasing capture on a normal mouse-up is synchronous. The
                // drag has already been taken and the click should complete.
                if self.state.drag.take().is_some() || self.state.pressed.is_some() {
                    self.drag_insertion_x = None;
                    self.cancel_pressed_interactions();
                    self.state.pressed = None;
                    self.click_prev_foreground = None;
                }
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
            WM_KEYDOWN => {
                self.on_key_down(wparam.0 as u32);
                LRESULT(0)
            }
            WM_ACTIVATE => {
                let state = (wparam.0 & 0xFFFF) as u32;
                if state == WA_INACTIVE {
                    self.click_prev_foreground = None;
                    let activated = HWND(lparam.0 as *mut c_void);
                    let external = activated.0.is_null() || !self.own_hwnds().contains(&activated);
                    if self.state.keyboard_focused && !self.state.menu_open {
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
            WM_APP_FONT_MANAGE => {
                self.on_font_manage_updated();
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
                                .is_some_and(|g| !is_glass_immediately_below(self.hwnd, g.hwnd()))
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

    pub(super) fn apply_dock_layer(&mut self) {
        self.apply_dock_layer_with_force(false);
    }

    pub(super) fn desired_placement(&self) -> DockZPlacement {
        let reveal_active =
            self.reveal_spring.value() < 0.999 || self.reveal_spring.spring.target < 0.999;
        compute_desired_placement(
            self.config.appearance.layer,
            self.config.behavior.auto_hide,
            self.config.behavior.auto_hide_mode,
            self.config.behavior.yield_to_fullscreen,
            self.fullscreen_active,
            self.summoned,
            self.state.menu_open || self.menu.is_some(),
            self.state.cursor.is_some(),
            self.state.drag.is_some(),
            self.state.keyboard_focused,
            self.auto_hide_timer,
            reveal_active,
            self.manual_hidden,
            self.layer_placement != DockZPlacement::Desktop,
        )
    }

    pub(super) fn apply_dock_layer_with_force(&mut self, force_z: bool) {
        if self.apply_dock_stack(force_z, false) == StackPlacementResult::GlassOrderFailed {
            self.degrade_glass_to_fallback("layer_change_failed");
        }
    }

    pub(super) fn apply_dock_stack(&mut self, force_z: bool, show: bool) -> StackPlacementResult {
        self.apply_dock_stack_excluding(force_z, show, None)
    }

    pub(super) fn apply_dock_stack_excluding(
        &mut self,
        force_z: bool,
        show: bool,
        extra_excluded: Option<HWND>,
    ) -> StackPlacementResult {
        if !show && !self.window_visible {
            return StackPlacementResult::Verified;
        }
        let placement = self.desired_placement();
        let glass = self
            .glass
            .as_ref()
            .filter(|_| self.native_glass)
            .map(GlassBackdrop::hwnd);
        let menu = self.menu.as_ref().map(MenuView::hwnd);
        let mut excluded = self.own_hwnds();
        if let Some(hwnd) = extra_excluded {
            excluded.push(hwnd);
        }
        let result = place_dock_stack(self.hwnd, glass, menu, placement, force_z, show, &excluded);
        self.layer_placement = placement;
        result
    }

    fn queue_glass_z_sync(&mut self) {
        if !self.glass_z_sync_queued {
            self.glass_z_sync_queued = true;
            let _ = unsafe {
                PostMessageW(Some(self.hwnd), WM_APP_GLASS_Z_DRIFT, WPARAM(0), LPARAM(0))
            };
        }
    }

    fn repair_glass_z_order(&mut self) {
        if !self.window_visible || !self.native_glass {
            return;
        }
        let Some(glass_hwnd) = self.glass.as_ref().map(GlassBackdrop::hwnd) else {
            return;
        };
        if is_glass_immediately_below(self.hwnd, glass_hwnd) {
            self.glass_z_repair_streak = 0;
            return;
        }
        let now = Instant::now();
        if self
            .last_glass_z_repair
            .is_some_and(|last| now.duration_since(last) < GLASS_Z_REPAIR_WINDOW)
        {
            self.glass_z_repair_streak = self.glass_z_repair_streak.saturating_add(1);
        } else {
            self.glass_z_repair_streak = 1;
        }
        self.last_glass_z_repair = Some(now);
        if self.glass_z_repair_streak > GLASS_Z_REPAIR_BURST_LIMIT {
            self.degrade_glass_to_fallback("z_order_repair_burst_limit");
            return;
        }
        if self.glass_z_repair_streak == 1 {
            tracing::info!(
                above = is_glass_above_dock(self.hwnd, glass_hwnd),
                "repairing glass Z-order"
            );
        }
        let placed = self.apply_dock_stack(false, false);
        if placed == StackPlacementResult::GlassOrderFailed
            || is_glass_above_dock(self.hwnd, glass_hwnd)
        {
            self.degrade_glass_to_fallback("z_order_repair_failed");
        }
    }

    pub(crate) fn on_setting_changed(&mut self) {
        self.system_animations = animations_enabled();
        self.apply_motion_config();
        self.on_theme_changed();
        self.settings.sync_system_theme();
        self.animate();
    }

    pub(crate) fn on_dwm_changed(&mut self) {
        if self.window_visible && self.presenter.recover_on_paint() {
            self.shell_changed = true;
            self.animate();
        }
        // Avoid tearing down a healthy composition tree on benign DWM notifications.
        let healthy = self
            .glass
            .as_ref()
            .is_none_or(GlassBackdrop::is_composition_healthy);
        if !healthy {
            self.shell_changed = true;
        }
        self.shell_z_pending = true;
        self.begin_post_shell_monitor();
        self.on_display_state_event();
    }

    pub(crate) fn on_taskbar_created(&mut self) {
        self.restore_tray_after_taskbar();
        self.begin_post_shell_monitor();
    }

    pub(crate) fn on_power_resumed(&mut self) {
        tracing::info!("system resumed from sleep; validating GPU, glass, and Z-order");
        self.shell_changed = true;
        self.monitor_changed = true;
        self.shell_z_pending = true;
        self.begin_post_shell_monitor();
        self.flush_display_events();
    }

    pub(crate) fn on_deferred_paint_recovery(&mut self) {
        if self.window_visible && self.presenter.recover_on_paint() {
            self.animate();
        }
    }

    pub(crate) fn on_deferred_z_drift(&mut self) {
        clear_glass_z_drift_pending();
        self.glass_z_sync_queued = false;
        self.repair_glass_z_order();
    }

    pub(super) fn on_shell_changed(&mut self) {
        self.shell_changed = true;
        self.shell_z_pending = true;
        self.on_display_state_event();
    }

    pub(super) fn flush_display_events(&mut self) {
        if self.display_sync_timer {
            self.kill_timer(TIMER_DISPLAY_SYNC);
            self.display_sync_timer = false;
        }
        let shell = std::mem::take(&mut self.shell_changed);
        let monitor = std::mem::take(&mut self.monitor_changed);
        let force = std::mem::take(&mut self.shell_z_pending);
        if (monitor || shell) && self.window_visible && self.presenter.recover_on_paint() {
            self.animate();
        }
        if monitor || shell {
            self.device_profile.take();
            self.update_monitor();
            self.check_glass_health(shell);
        }
        self.refresh_display_mode_state(force);
    }

    pub(super) fn check_glass_health(&mut self, invalidate: bool) {
        if !self
            .config
            .appearance
            .background_style
            .uses_native_backdrop()
        {
            return;
        }
        let failed = self.glass.as_ref().is_some_and(|glass| !glass.is_valid());
        if !invalidate && !failed {
            return;
        }
        self.glass_failed = false;
        self.reset_glass_retry();
        if self.window_visible {
            self.rebuild_glass(true);
        } else {
            self.glass = None;
            self.native_glass = false;
        }
    }

    pub(super) fn refresh_display_mode_state(&mut self, force_shell_z: bool) {
        let prev_placement = self.layer_placement;
        self.refresh_fullscreen_state();
        if !self.state.menu_open
            && self.state.drag.is_none()
            && foreground_window().is_some_and(|fg| !self.own_hwnds().contains(&fg))
        {
            if self.state.keyboard_focused {
                self.state.keyboard_focused = false;
                self.state.keyboard_selected = None;
                if self.state.cursor.is_none() {
                    self.summoned = false;
                    self.summoned_interacted = false;
                    self.edge_wake_grace_until = None;
                    self.prev_foreground = None;
                    self.state.hovered = None;
                    self.motion.set_pointer(self.now(), None, None);
                    self.hide_tooltip(true);
                }
            } else if self.summoned && self.state.cursor.is_none() {
                self.summoned = false;
                self.summoned_interacted = false;
                self.edge_wake_grace_until = None;
                self.prev_foreground = None;
            }
        }
        self.sync_auto_hide_state();
        let next_placement = self.desired_placement();
        // Only force an anchor scan on shell changes, band changes or a
        // throttled topmost check. Ordinary calls still repair a split pair.
        let now = Instant::now();
        let cooldown_ready = self
            .last_stack_check
            .is_none_or(|last| now.duration_since(last) >= GLASS_Z_REPAIR_WINDOW);
        let force_z = next_placement != prev_placement
            || (force_shell_z && next_placement != DockZPlacement::Normal && cooldown_ready)
            || (next_placement == DockZPlacement::Topmost && cooldown_ready);
        if force_z {
            self.last_stack_check = Some(now);
        }
        let stack = self.apply_dock_stack(force_z, false);
        if stack == StackPlacementResult::GlassOrderFailed && self.native_glass {
            self.degrade_glass_to_fallback("display_mode_z_order_failed");
        }
        self.sync_edge_poll_timer();
    }

    pub(super) fn on_display_state_event(&mut self) {
        if self.display_sync_timer || self.running_timer {
            return;
        }
        let timer = unsafe {
            SetTimer(
                Some(self.hwnd),
                TIMER_DISPLAY_SYNC,
                DISPLAY_SYNC_DEBOUNCE_MS,
                None,
            )
        };
        if timer == 0 {
            self.flush_display_events();
        } else {
            self.display_sync_timer = true;
        }
    }

    pub(super) fn on_foreground_changed(&mut self, foreground: HWND) {
        let own = self.own_hwnds();
        if !foreground.0.is_null() && own.contains(&foreground) {
            return;
        }
        self.shell_z_pending |= !foreground.0.is_null() && is_desktop_or_taskbar_window(foreground);
        self.on_display_state_event();
    }

    fn on_hotkey(&mut self, id: i32) {
        if id == HOTKEY_TOGGLE_ID {
            self.toggle_summon_by_hotkey();
        }
    }

    fn toggle_summon_by_hotkey(&mut self) {
        if !self.persist {
            return;
        }
        if self.state.keyboard_focused {
            self.dismiss_keyboard_summon(true);
            return;
        }

        let already_visible_unobstructed = self.window_visible
            && !self.dock_hidden
            && (self.layer_placement == DockZPlacement::Topmost
                || !is_dock_occluded(self.dock_rest_screen_rect(), self.hwnd, &self.own_hwnds()));
        if already_visible_unobstructed {
            self.summoned = false;
            self.summoned_interacted = false;
            self.edge_wake_grace_until = None;
            self.manual_hidden = true;
            self.begin_hide_animation();
            self.sync_edge_poll_timer();
            return;
        }

        self.manual_hidden = false;
        let fg = foreground_window().filter(|hwnd| !self.own_hwnds().contains(hwnd));
        self.prev_foreground = fg;
        self.click_prev_foreground = None;
        self.summoned = true;
        self.summoned_interacted = false;
        self.state.keyboard_focused = true;
        self.state.keyboard_selected = None;
        self.begin_show_animation();
        if !self.window_visible {
            return;
        }
        self.apply_dock_layer_with_force(true);
        focus_dock_window(self.hwnd);
        self.apply_dock_layer_with_force(true);
        self.animate();
    }

    pub(super) fn dismiss_keyboard_summon(&mut self, restore_focus: bool) {
        let prev = self.prev_foreground.take();
        self.click_prev_foreground = None;
        self.summoned = false;
        self.summoned_interacted = false;
        self.edge_wake_grace_until = None;
        self.state.keyboard_focused = false;
        self.state.keyboard_selected = None;
        if self.state.cursor.is_none() {
            self.state.hovered = None;
            self.motion.set_pointer(self.now(), None, None);
            self.hide_tooltip(true);
        }
        if restore_focus && let Some(hwnd) = prev {
            restore_foreground_window(hwnd);
        }
        self.sync_auto_hide_state();
        self.apply_dock_layer_with_force(false);
        self.sync_edge_poll_timer();
        self.animate();
    }

    fn first_launchable_index(&self) -> Option<usize> {
        self.config
            .items
            .iter()
            .position(|item| item.kind != ItemKind::Separator)
    }

    fn move_keyboard_selection(&mut self, delta: isize) {
        let indices: Vec<usize> = self
            .config
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| (item.kind != ItemKind::Separator).then_some(i))
            .collect();
        if indices.is_empty() {
            self.state.keyboard_selected = None;
            return;
        }
        let next = match self
            .state
            .keyboard_selected
            .and_then(|cur| indices.iter().position(|&idx| idx == cur))
        {
            Some(pos) => {
                let len = indices.len() as isize;
                indices[((pos as isize + delta).rem_euclid(len)) as usize]
            }
            None => {
                if delta >= 0 {
                    indices[0]
                } else {
                    indices[indices.len() - 1]
                }
            }
        };
        self.state.keyboard_selected = Some(next);
        self.sync_keyboard_hover_feedback();
    }

    fn sync_keyboard_hover_feedback(&mut self) {
        let Some(index) = self.state.keyboard_selected else {
            return;
        };
        if index >= self.config.items.len() || self.visible_item_count == 0 {
            self.state.keyboard_selected = None;
            return;
        }
        let scrolled =
            index < self.viewport_offset || index >= self.viewport_offset + self.visible_item_count;
        if scrolled {
            // Recompute slot centers before moving the pointer. The last
            // submitted frame may refer to different items or separators.
            self.relayout_for_monitor(self.monitor, self.window_visible);
        }
        let slot = index - self.viewport_offset;
        let Some(&x) = self.geometry.slot_centers_slice().get(slot) else {
            return;
        };
        let center = if !scrolled && let Some(rect) = self.layout.icons.get(slot) {
            rect.center()
        } else {
            Point::new(x, self.geometry.content_base.center().y)
        };
        self.state.hovered = Some(index);
        self.motion
            .set_pointer(self.now(), Some(center), Some(slot));
        if self.config.behavior.show_tooltips && !self.state.menu_open {
            self.state.tooltip.index = Some(index);
            self.tooltip_spring.set_target(1.0);
        }
        self.animate();
    }

    fn visible_shortcut_id(&self, ordinal: usize) -> Option<u32> {
        self.visible_items()
            .iter()
            .filter(|item| item.kind != ItemKind::Separator)
            .nth(ordinal)
            .map(|item| item.id)
    }

    fn on_key_down(&mut self, vk: u32) {
        if !self.state.keyboard_focused {
            return;
        }
        if vk == u32::from(VK_ESCAPE.0) {
            if self.menu.is_some() {
                self.close_menu();
            } else {
                self.dismiss_keyboard_summon(true);
            }
            return;
        }
        if self.menu.is_some() {
            return;
        }
        if vk == u32::from(VK_LEFT.0) {
            self.move_keyboard_selection(-1);
        } else if vk == u32::from(VK_RIGHT.0) {
            self.move_keyboard_selection(1);
        } else if vk == u32::from(VK_HOME.0) {
            self.state.keyboard_selected = self.first_launchable_index();
            self.sync_keyboard_hover_feedback();
        } else if vk == u32::from(VK_END.0) {
            self.state.keyboard_selected = self
                .config
                .items
                .iter()
                .rposition(|item| item.kind != ItemKind::Separator);
            self.sync_keyboard_hover_feedback();
        } else if vk == u32::from(VK_RETURN.0) || vk == u32::from(VK_SPACE.0) {
            if let Some(idx) = self.state.keyboard_selected
                && self.to_visible_slot(idx).is_some()
                && let Some(item) = self.config.items.get(idx)
            {
                let id = item.id;
                self.dispatch(DockCommand::Activate { id });
                self.dismiss_keyboard_summon(false);
            }
        } else if vk == u32::from(VK_APPS.0) || (vk == u32::from(VK_F10.0) && key_down(VK_SHIFT)) {
            if let Some(idx) = self.state.keyboard_selected
                && let Some(slot) = self.to_visible_slot(idx)
                && let (Some(item), Some(rect)) =
                    (self.config.items.get(idx), self.layout.icons.get(slot))
            {
                self.dispatch(DockCommand::OpenMenu {
                    target: MenuTarget::Item(item.id),
                    at: rect.center(),
                });
            }
        } else if (0x31..=0x39).contains(&vk) {
            let ordinal = (vk - 0x31) as usize;
            if let Some(id) = self.visible_shortcut_id(ordinal) {
                self.dispatch(DockCommand::Activate { id });
                self.dismiss_keyboard_summon(false);
            }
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

    pub(super) fn cancel_pressed_interactions(&mut self) {
        self.motion.cancel_all_presses(self.now());
        self.animate();
    }

    pub(super) fn cancel_interaction(&mut self, id: u32) {
        self.motion.cancel_press(self.now(), id);
        self.animate();
    }

    pub(super) fn hit_icon(&self, point: Point) -> Option<usize> {
        self.layout
            .hit_icon(point)
            .map(|slot| self.viewport_offset + slot)
    }

    fn on_mouse_wheel(&mut self, delta: i16) {
        if !self.items_overflow() || self.state.drag.is_some() || self.menu.is_some() {
            return;
        }
        let max_offset = self
            .config
            .items
            .len()
            .saturating_sub(self.visible_item_count);
        let step = 3usize;
        let next = if delta > 0 {
            self.viewport_offset.saturating_sub(step)
        } else if delta < 0 {
            (self.viewport_offset + step).min(max_offset)
        } else {
            return;
        };
        if next == self.viewport_offset {
            return;
        }
        self.viewport_offset = next;
        self.state.keyboard_selected = None;
        self.state.hovered = None;
        self.state.tooltip.index = None;
        self.motion.set_pointer(self.now(), self.state.cursor, None);
        self.relayout_for_monitor(self.monitor, self.window_visible);
        self.animate();
    }

    fn on_mouse_move(&mut self, lparam: LPARAM) {
        let point = mouse_point(lparam);

        if self.menu.is_some() {
            return;
        }

        // Ignore synthetic WM_MOUSEMOVE generated when the hiding dock slides
        // past a stationary or slightly jittering cursor in the bottom margin.
        let jitter_px = (6.0 * self.monitor.dpi_scale.clamp(0.5, 4.0)).round() as i32;
        if self.state.drag.is_none()
            && self.reveal_spring.spring.target <= 0.0
            && let Some(hide_pos) = self.hide_cursor_pos
            && let Some(screen_pos) = cursor_position()
            && (screen_pos.x - hide_pos.x).abs() <= jitter_px
            && (screen_pos.y - hide_pos.y).abs() <= jitter_px
        {
            return;
        }
        self.hide_cursor_pos = None;

        let entering = self.state.cursor.is_none();
        self.state.cursor = Some(point);
        let revealing =
            self.reveal_spring.spring.target >= 0.999 && self.reveal_spring.value() < 0.999;
        let in_edge_zone =
            cursor_position().is_some_and(|cursor| self.cursor_in_edge_hold_zone(cursor));
        if !revealing && !in_edge_zone {
            self.edge_wake_grace_until = None;
        }
        if entering {
            self.begin_hover();
            self.sync_auto_hide_state();
            self.apply_dock_layer();
        }

        if let Some(mut drag) = self.state.drag.take() {
            let previous = (drag.active, drag.insertion, drag.removing);
            drag.cursor = point;
            if !self.config.behavior.locked && !drag.active {
                let threshold = DRAG_THRESHOLD_DIP * self.monitor.dpi_scale;
                if drag.origin.distance(point) > threshold {
                    drag.active = true;
                    self.state.hovered = None;
                    self.motion.set_pointer(self.now(), Some(point), None);
                    self.cancel_interaction(drag.item_id);
                    self.hide_tooltip(true);
                }
            }
            if drag.active {
                let remove_threshold =
                    self.layout.dock.top() - DRAG_REMOVE_GAP_DIP * self.monitor.dpi_scale;
                drag.removing = point.y < remove_threshold;
                let from_slot = drag
                    .from
                    .saturating_sub(self.viewport_offset)
                    .min(self.layout.icons.len().saturating_sub(1));
                let ins_slot = insertion_index_excluding(&self.layout.icons, from_slot, point.x);
                drag.insertion = self.viewport_offset + ins_slot;
                if previous != (drag.active, drag.insertion, drag.removing) {
                    let start = self.viewport_offset.min(self.config.items.len());
                    let end = start
                        .saturating_add(self.visible_item_count)
                        .min(self.config.items.len());
                    self.drag_insertion_x = self.motion.set_drag_preview(
                        &self.config.items[start..end],
                        &self.geometry,
                        &self.metrics,
                        Some((from_slot, ins_slot, drag.removing)),
                    );
                }
                self.state.drag = Some(drag);
                self.animate();
                return;
            }
            self.state.drag = Some(drag);
        }

        let prev_hovered = self.state.hovered;
        let hovered = self.hit_icon(point);
        let cleared_kbd = self.state.keyboard_selected.take().is_some();
        let hovered_changed = hovered != prev_hovered;
        if hovered_changed {
            self.state.hovered = hovered;
            self.reset_tooltip();
        }
        let local_hovered = hovered.and_then(|index| self.to_visible_slot(index));
        self.motion
            .set_pointer(self.now(), Some(point), local_hovered);
        let continuous_preset = self.config.behavior.magnification
            && matches!(
                self.config.motion.hover_preset,
                HoverPreset::GlideZoom | HoverPreset::Perspective
            );
        if entering || hovered_changed || cleared_kbd || continuous_preset {
            self.animate();
        }
    }

    fn begin_hover(&mut self) {
        self.track_mouse_leave();
        if self._window_tracker.is_none() {
            self.refresh_running();
        }
        self.animate();
    }

    fn track_mouse_leave(&mut self) {
        if self.mouse_tracked
            || self
                .frame_stats
                .as_ref()
                .is_some_and(FrameStats::uses_posted_pointer)
        {
            return;
        }
        let mut event = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd,
            dwHoverTime: 0,
        };
        let result = unsafe { TrackMouseEvent(&mut event) };
        if result.is_ok() {
            self.mouse_tracked = true;
        }
    }

    pub(super) fn on_mouse_leave(&mut self) {
        if self.state.drag.is_some() {
            return;
        }
        self.mouse_tracked = false;
        self.menu_pressed = None;
        self.cancel_pressed_interactions();
        self.state.clear_pointer();
        self.motion.set_pointer(self.now(), None, None);
        self.tooltip_spring.set_target(0.0);
        self.kill_timer(TIMER_TOOLTIP);
        self.tooltip_timer = false;
        if !self.state.keyboard_focused && !self.state.menu_open && self.menu.is_none() {
            let in_edge_zone = self.config.behavior.edge_reveal
                && cursor_position().is_some_and(|cursor| self.cursor_in_edge_hold_zone(cursor));
            let revealing =
                self.reveal_spring.spring.target >= 0.999 && self.reveal_spring.value() < 0.999;
            if in_edge_zone
                && !self.dock_hidden
                && !self.manual_hidden
                && !(self.fullscreen_active && self.config.behavior.yield_to_fullscreen)
            {
                self.summoned = true;
                self.edge_wake_grace_until =
                    Some(Instant::now() + std::time::Duration::from_secs_f32(EDGE_WAKE_GRACE_SECS));
            } else if !revealing && !in_edge_zone {
                self.summoned = false;
            }
        }
        self.sync_auto_hide_state();
        if !self.summoned && !self.state.keyboard_focused {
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
        }
        self.apply_dock_layer();
        self.sync_edge_poll_timer();
        self.animate();
    }

    pub(super) fn on_left_down(&mut self, point: Point) {
        if self.menu.is_some() {
            self.close_menu();
            return;
        }
        self.summoned_interacted = true;
        if self.config.appearance.layer == DockLayer::Dynamic {
            self.apply_dock_layer_with_force(true);
        }

        let Some(index) = self.hit_icon(point) else {
            self.state.pressed = None;
            self.click_prev_foreground = None;
            self.prev_foreground = None;
            self.cancel_pressed_interactions();
            return;
        };
        let Some(item) = self.config.items.get(index) else {
            return;
        };
        if item.kind == ItemKind::Separator {
            return;
        }
        let Some(slot) = self.to_visible_slot(index) else {
            return;
        };
        let Some(icon) = self.layout.icons.get(slot).copied() else {
            return;
        };
        let item_id = item.id;
        let now = self.now();
        self.state.pressed = Some(item_id);
        self.motion.pointer_down(now, item_id);
        self.animate();
        self.state.drag = Some(DragSession {
            item_id,
            from: index,
            grab_dx: point.x - icon.left(),
            origin: point,
            cursor: point,
            insertion: index,
            active: false,
            removing: false,
        });
        capture_mouse(self.hwnd);
        self.hide_tooltip(true);
    }

    pub(super) fn on_left_up(&mut self, point: Point) {
        let Some(drag) = self.state.drag.take() else {
            release_mouse();
            return;
        };
        self.state.pressed = None;
        release_mouse();

        if drag.active {
            self.drag_insertion_x = None;
            self.click_prev_foreground = None;
            self.prev_foreground = None;
            let start = self.viewport_offset.min(self.config.items.len());
            let end = start
                .saturating_add(self.visible_item_count)
                .min(self.config.items.len());
            self.motion.set_drag(
                &self.config.items[start..end],
                &self.geometry,
                &self.metrics,
                None,
            );
            let remove_threshold =
                self.layout.dock.top() - DRAG_REMOVE_GAP_DIP * self.monitor.dpi_scale;
            if point.y < remove_threshold {
                self.dispatch(DockCommand::RemoveItem { id: drag.item_id });
                self.state.hovered = None;
                self.animate();
                return;
            }
            let from_slot = drag
                .from
                .saturating_sub(self.viewport_offset)
                .min(self.layout.icons.len().saturating_sub(1));
            let to = self.viewport_offset
                + insertion_index_excluding(&self.layout.icons, from_slot, point.x);
            if to != drag.from {
                let base_width = self
                    .layout
                    .icons
                    .get(from_slot)
                    .map_or(self.metrics.icon, |rect| rect.width.max(1.0));
                let floating_size = base_width * 1.06;
                let floating_x = point.x - drag.grab_dx * (floating_size / base_width);
                self.move_item_with_motion(drag.from, to, Some(floating_x + floating_size / 2.0));
            }
            self.state.hovered = None;
            self.state.tooltip.index = None;
            self.animate();
        } else if self.hit_icon(point) == Some(drag.from) {
            self.motion.pointer_up(self.now(), drag.item_id);
            self.dispatch(DockCommand::Activate { id: drag.item_id });
            self.click_prev_foreground = None;
            self.prev_foreground = None;
            if self.state.keyboard_focused {
                self.dismiss_keyboard_summon(false);
            }
        } else {
            self.click_prev_foreground = None;
            self.prev_foreground = None;
            self.cancel_interaction(drag.item_id);
        }
    }

    fn right_target(&self, point: Point) -> Option<MenuTarget> {
        if let Some(index) = self.hit_icon(point) {
            return self
                .config
                .items
                .get(index)
                .map(|item| MenuTarget::Item(item.id));
        }
        if self
            .hit_shapes
            .first()
            .is_some_and(|shape| shape.contains(point))
        {
            Some(MenuTarget::Background)
        } else {
            None
        }
    }

    fn on_right_down(&mut self, point: Point) {
        tracing::debug!(x = point.x, y = point.y, target = ?self.right_target(point), "right down");
        if self.menu.is_some() {
            self.close_menu();
            self.menu_right_down = true;
            return;
        }
        if let Some(target) = self.right_target(point) {
            self.summoned_interacted = true;
            self.prev_foreground = None;
            if self.config.appearance.layer == DockLayer::Dynamic {
                self.apply_dock_layer_with_force(true);
            }
            self.menu_right_down = true;
            self.dispatch(DockCommand::OpenMenu { target, at: point });
        }
    }

    fn on_right_up(&mut self, point: Point) {
        if self.menu_right_down {
            self.menu_right_down = false;
            return;
        }
        if self.menu.is_some() {
            self.close_menu();
            return;
        }
        if let Some(target) = self.right_target(point) {
            self.dispatch(DockCommand::OpenMenu { target, at: point });
        }
    }

    fn on_drop(&mut self, payload: DropPayload) {
        if payload.paths.is_empty() {
            return;
        }
        if self.config.behavior.locked {
            self.set_error("Dock 已锁定，请在设置中解锁后再拖入".to_string());
            return;
        }
        // Dropping onto the pinned Recycle Bin deletes (recycles) the files
        // instead of pinning them.
        if let Some(point) = payload.client_point
            && let Some(index) = self.hit_icon(point)
            && let Some(item) = self.config.items.get(index)
            && is_recycle_bin_target(&item.target_path)
        {
            self.recycle_dropped_paths(payload.paths);
            return;
        }
        let at = payload
            .client_point
            .map(|point| self.viewport_offset + insertion_index(&self.layout.icons, point.x));
        self.dispatch(DockCommand::AddPaths {
            paths: payload.paths,
            at,
        });
    }

    fn hit_test(&self, lparam: LPARAM) -> i32 {
        if self.dock_hidden || !self.window_visible {
            return HTTRANSPARENT;
        }
        let screen = screen_point(lparam);
        let client = screen_to_client(self.hwnd, screen);
        let point = Point::new(client.x as f32, client.y as f32);
        if self
            .current_clip_bottom()
            .is_some_and(|clip| point.y >= clip)
        {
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
    fn keyboard_selection_scrolls_with_the_viewport_and_wraps() {
        crate::app::with_test_dock(1200, |app| {
            app.state.keyboard_focused = true;
            assert!(app.items_overflow());
            for (key, index) in [(VK_END, 1199), (VK_RIGHT, 0), (VK_LEFT, 1199), (VK_HOME, 0)] {
                app.on_key_down(u32::from(key.0));
                assert_eq!(app.state.keyboard_selected, Some(index));
                assert!(app.to_visible_slot(index).is_some());
                assert_eq!(app.state.hovered, Some(index));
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
