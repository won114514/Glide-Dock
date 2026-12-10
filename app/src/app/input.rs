//! Win32 message dispatch, hit-testing, hover/press/drag, and drop handling.

use std::ffi::c_void;
use std::time::Instant;

use dock_core::events::DockCommand;
use dock_core::geometry::Point;
use dock_core::layout::{insertion_index, insertion_index_excluding};
use dock_core::models::{AutoHideMode, DockLayer, ItemKind};
use dock_core::settings_ipc::{COPYDATA_UI_MAGIC, MAX_COPYDATA_BYTES};
use dock_core::state::{DragSession, MenuTarget};
use dock_platform_windows::{
    DropPayload, GlassBackdrop, WM_APP_DISPLAY_STATE, WM_APP_FOREGROUND_CHANGED,
    WM_APP_LAUNCH_RESULT, WM_APP_STORE_APPS, WM_APP_WINDOW_EVENT, WM_ICON_READY, WM_PATHS_RESOLVED,
    animations_enabled, capture_mouse, copydata_payload, cursor_position, focus_dock_window,
    foreground_window, has_window_overlapping_rect, is_desktop_or_taskbar_window, is_dock_occluded,
    parse_drop, place_dock_stack, release_mouse, restore_foreground_window, screen_to_client,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_APPS, VK_END, VK_ESCAPE, VK_F10, VK_HOME,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCLIENT, HTTRANSPARENT, MA_NOACTIVATE, PostQuitMessage, SetTimer, WA_INACTIVE,
    WM_ACTIVATE, WM_CAPTURECHANGED, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_DROPFILES, WM_ERASEBKGND,
    WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NCHITTEST, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER,
};

use super::frame_stats::FrameStats;
use super::menu::MenuView;
use super::{
    DISPLAY_SYNC_DEBOUNCE_MS, DRAG_REMOVE_GAP_DIP, DRAG_THRESHOLD_DIP, DockApp, EDGE_DWELL_SECS,
    EDGE_WAKE_GRACE_SECS, HOTKEY_TOGGLE_ID, TIMER_DISPLAY_SYNC, TIMER_TOOLTIP, WM_APP_CLOUD_EVENT,
    WM_APP_ENSURE_TRAY, WM_APP_FONT_MANAGE, WM_APP_OPEN_SETTINGS, WM_APP_SETTINGS_COMMAND,
    WM_MOUSELEAVE, key_down, mouse_point, screen_point,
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
                    self.cancel_pressed_interactions();
                    self.state.pressed = None;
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
                if state == WA_INACTIVE && self.state.keyboard_focused && !self.state.menu_open {
                    self.dismiss_keyboard_summon(false);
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
            WM_TIMER => {
                self.on_timer(wparam.0);
                LRESULT(0)
            }
            WM_NCHITTEST => LRESULT(self.hit_test(lparam) as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_SETTINGCHANGE => {
                self.system_animations = animations_enabled();
                self.apply_motion_config();
                self.on_theme_changed();
                self.settings.sync_system_theme();
                self.animate();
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
            WM_APP_CLOUD_EVENT => {
                self.on_cloud_updated();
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
                self.on_window_event();
                LRESULT(0)
            }
            WM_APP_FOREGROUND_CHANGED => {
                self.on_foreground_changed(HWND(lparam.0 as *mut c_void));
                LRESULT(0)
            }
            WM_APP_DISPLAY_STATE => {
                self.on_display_state_event();
                LRESULT(0)
            }
            WM_APP_LAUNCH_RESULT => {
                self.on_launch_results();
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

    pub(super) fn desired_topmost(&self) -> bool {
        compute_desired_topmost(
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
            self.reveal_spring.value(),
        )
    }

    pub(super) fn apply_dock_layer_with_force(&mut self, force_z: bool) {
        self.apply_dock_stack(force_z, false);
    }

    pub(super) fn apply_dock_stack(&mut self, force_z: bool, show: bool) {
        if !self.window_visible {
            return;
        }
        let topmost = self.desired_topmost();
        let glass = self
            .glass
            .as_ref()
            .filter(|_| self.native_glass)
            .map(GlassBackdrop::hwnd);
        let menu = self.menu.as_ref().map(MenuView::hwnd);
        let excluded = self.own_hwnds();
        place_dock_stack(self.hwnd, glass, menu, topmost, force_z, show, &excluded);
        self.layer_topmost = topmost;
    }

    pub(super) fn refresh_display_mode_state(&mut self, force_shell_z: bool) {
        let prev_topmost = self.layer_topmost;
        self.refresh_fullscreen_state();
        if self.state.keyboard_focused
            && !self.state.menu_open
            && foreground_window().is_some_and(|fg| !self.own_hwnds().contains(&fg))
        {
            self.state.keyboard_focused = false;
            self.state.keyboard_selected = None;
            if self.state.cursor.is_none() {
                self.summoned = false;
                self.state.hovered = None;
                self.motion.set_pointer(self.now(), None, None);
                self.hide_tooltip(true);
            }
        }
        let next_topmost = self.desired_topmost();
        self.apply_dock_layer_with_force(
            force_shell_z || next_topmost != prev_topmost || next_topmost,
        );
        self.sync_auto_hide_state();
        self.sync_edge_poll_timer();
    }

    pub(super) fn on_display_state_event(&mut self) {
        if self.display_sync_timer {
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
            self.refresh_display_mode_state(false);
        } else {
            self.display_sync_timer = true;
        }
    }

    pub(super) fn on_foreground_changed(&mut self, foreground: HWND) {
        let own = self.own_hwnds();
        if !foreground.0.is_null() && own.contains(&foreground) {
            return;
        }
        let shell_active = !foreground.0.is_null() && is_desktop_or_taskbar_window(foreground);
        self.refresh_display_mode_state(shell_active);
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
        if self.state.keyboard_focused || (self.summoned && self.window_visible) {
            self.dismiss_keyboard_summon(true);
            return;
        }

        let already_visible_unobstructed = self.window_visible
            && !self.dock_hidden
            && (self.layer_topmost
                || !is_dock_occluded(self.dock_rest_screen_rect(), self.hwnd, &self.own_hwnds()));
        if already_visible_unobstructed {
            self.manual_hidden = true;
            self.begin_hide_animation();
            self.sync_edge_poll_timer();
            return;
        }

        self.manual_hidden = false;
        let fg = foreground_window().filter(|hwnd| !self.own_hwnds().contains(hwnd));
        self.prev_foreground = fg;
        self.summoned = true;
        self.state.keyboard_focused = true;
        self.state.keyboard_selected = None;
        self.begin_show_animation();
        self.apply_dock_layer_with_force(true);
        focus_dock_window(self.hwnd);
        self.animate();
    }

    pub(super) fn dismiss_keyboard_summon(&mut self, restore_focus: bool) {
        let prev = self.prev_foreground.take();
        self.summoned = false;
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
        self.apply_dock_layer_with_force(false);
        self.sync_auto_hide_state();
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
        if let Some(rect) = self.layout.icons.get(index).copied() {
            self.state.hovered = Some(index);
            self.motion
                .set_pointer(self.now(), Some(rect.center()), Some(index));
            if self.config.behavior.show_tooltips && !self.state.menu_open {
                self.state.tooltip.index = Some(index);
                self.tooltip_spring.set_target(1.0);
            }
            self.animate();
        }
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
                && let Some(item) = self.config.items.get(idx)
            {
                let id = item.id;
                self.dispatch(DockCommand::Activate { id });
                self.dismiss_keyboard_summon(false);
            }
        } else if vk == u32::from(VK_APPS.0) || (vk == u32::from(VK_F10.0) && key_down(VK_SHIFT)) {
            if let Some(idx) = self.state.keyboard_selected
                && let (Some(item), Some(rect)) =
                    (self.config.items.get(idx), self.layout.icons.get(idx))
            {
                self.dispatch(DockCommand::OpenMenu {
                    target: MenuTarget::Item(item.id),
                    at: rect.center(),
                });
            }
        } else if (0x31..=0x39).contains(&vk) {
            let ordinal = (vk - 0x31) as usize;
            if let Some(item) = self
                .config
                .items
                .iter()
                .filter(|item| item.kind != ItemKind::Separator)
                .nth(ordinal)
            {
                let id = item.id;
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
        let in_zone = self.cursor_in_edge_trigger_zone(cursor);
        if self.summoned && !self.state.keyboard_focused {
            let grace_active = self
                .edge_wake_grace_until
                .is_some_and(|until| Instant::now() < until);
            if !grace_active
                && !in_zone
                && self.state.cursor.is_none()
                && !self.state.menu_open
                && self.state.drag.is_none()
            {
                self.summoned = false;
                self.apply_dock_layer_with_force(false);
                self.sync_auto_hide_state();
                self.sync_edge_poll_timer();
            }
            return;
        }

        if !self.config.behavior.edge_reveal
            || self.fullscreen_active && self.config.behavior.yield_to_fullscreen
        {
            self.edge_dwell_since = None;
            return;
        }
        if !in_zone {
            self.edge_dwell_since = None;
            return;
        }
        let now = Instant::now();
        let needs_wake = self.dock_hidden
            || (!self.layer_topmost
                && is_dock_occluded(self.dock_rest_screen_rect(), self.hwnd, &self.own_hwnds()));
        if !needs_wake {
            self.edge_dwell_since = None;
            return;
        }
        let since = *self.edge_dwell_since.get_or_insert(now);
        if now.duration_since(since).as_secs_f32() >= EDGE_DWELL_SECS {
            self.edge_dwell_since = None;
            self.manual_hidden = false;
            self.summoned = true;
            self.edge_wake_grace_until =
                Some(now + std::time::Duration::from_secs_f32(EDGE_WAKE_GRACE_SECS));
            self.begin_show_animation();
            self.apply_dock_layer_with_force(true);
            self.sync_edge_poll_timer();
        }
    }

    fn cursor_in_edge_trigger_zone(&self, cursor: windows::Win32::Foundation::POINT) -> bool {
        let screen = self.monitor.screen;
        let work = self.monitor.work;
        let scale = self.monitor.dpi_scale.clamp(0.5, 4.0);
        let rest = self.dock_rest_screen_rect();
        let pad_x = (24.0 * scale).round() as i32;
        let corner_guard = (48.0 * scale).round() as i32;
        let min_x = (rest.left - pad_x).max(screen.left + corner_guard);
        let max_x = (rest.right + pad_x).min(screen.right - corner_guard);
        if cursor.x < min_x || cursor.x > max_x {
            return false;
        }
        let has_bottom_taskbar = work.bottom < screen.bottom;
        let band = (5.0 * scale).round() as i32;
        if has_bottom_taskbar {
            (cursor.y >= work.bottom - band && cursor.y <= work.bottom + 2)
                || cursor.y >= screen.bottom - 3 && cursor.y <= screen.bottom
        } else {
            cursor.y >= screen.bottom - band && cursor.y <= screen.bottom
        }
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
        if !self.persist {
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
        if !self.config.behavior.edge_reveal {
            return false;
        }
        self.dock_hidden
            || (self.config.appearance.layer != DockLayer::Topmost
                && !self.layer_topmost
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
        self.layout.hit_icon(point)
    }

    fn on_mouse_move(&mut self, lparam: LPARAM) {
        let point = mouse_point(lparam);

        if self.menu.is_some() {
            return;
        }

        let entering = self.state.cursor.is_none();
        self.state.cursor = Some(point);
        self.edge_wake_grace_until = None;
        if entering {
            self.begin_hover();
            self.sync_auto_hide_state();
        }

        if let Some(mut drag) = self.state.drag.take() {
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
                drag.insertion = insertion_index_excluding(&self.layout.icons, drag.from, point.x);
                self.motion.set_drag(
                    &self.config.items,
                    &self.geometry,
                    &self.metrics,
                    Some((drag.from, drag.insertion, drag.removing)),
                );
                self.state.drag = Some(drag);
                self.animate();
                return;
            }
            self.state.drag = Some(drag);
        }

        let hovered = self.hit_icon(point);
        if self.state.keyboard_selected.is_some() {
            self.state.keyboard_selected = None;
        }
        if hovered != self.state.hovered {
            self.state.hovered = hovered;
            self.reset_tooltip();
            self.animate();
        }
        self.motion.set_pointer(self.now(), Some(point), hovered);
        self.apply_dock_layer();
        self.animate();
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
            self.summoned = false;
        }
        self.apply_dock_layer();
        self.sync_auto_hide_state();
        self.sync_edge_poll_timer();
        self.animate();
    }

    pub(super) fn on_left_down(&mut self, point: Point) {
        if self.menu.is_some() {
            self.close_menu();
            return;
        }

        let Some(index) = self.hit_icon(point) else {
            self.state.pressed = None;
            self.cancel_pressed_interactions();
            return;
        };
        let Some(item) = self.config.items.get(index) else {
            return;
        };
        if item.kind == ItemKind::Separator {
            return;
        }
        let Some(icon) = self.layout.icons.get(index).copied() else {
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
            self.motion
                .set_drag(&self.config.items, &self.geometry, &self.metrics, None);
            let remove_threshold =
                self.layout.dock.top() - DRAG_REMOVE_GAP_DIP * self.monitor.dpi_scale;
            if point.y < remove_threshold {
                self.dispatch(DockCommand::RemoveItem { id: drag.item_id });
                self.state.hovered = None;
                self.animate();
                return;
            }
            let to = insertion_index_excluding(&self.layout.icons, drag.from, point.x);
            if to != drag.from {
                let scale = self.monitor.dpi_scale;
                let base_width = self
                    .layout
                    .icons
                    .get(drag.from)
                    .map_or(self.metrics.icon, |rect| rect.width.max(1.0));
                let floating_size = base_width * 1.06;
                let floating_x = point.x - drag.grab_dx * (floating_size / base_width);
                let _ = scale;
                self.move_item_with_motion(drag.from, to, Some(floating_x + floating_size / 2.0));
            }
            self.state.hovered = None;
            self.state.tooltip.index = None;
            self.animate();
        } else if self.layout.hit_icon(point) == Some(drag.from) {
            self.motion.pointer_up(self.now(), drag.item_id);
            self.dispatch(DockCommand::Activate { id: drag.item_id });
            if self.state.keyboard_focused {
                self.dismiss_keyboard_summon(false);
            }
        } else {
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
        let at = payload
            .client_point
            .map(|point| insertion_index(&self.layout.icons, point.x));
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

#[allow(clippy::too_many_arguments)]
fn compute_desired_topmost(
    layer: DockLayer,
    auto_hide: bool,
    auto_hide_mode: AutoHideMode,
    yield_to_fullscreen: bool,
    fullscreen_active: bool,
    summoned: bool,
    menu_active: bool,
    cursor_inside: bool,
    dragging: bool,
    keyboard_focused: bool,
    auto_hide_timer: bool,
    reveal_value: f32,
) -> bool {
    if summoned || menu_active {
        return true;
    }
    if fullscreen_active && yield_to_fullscreen {
        return false;
    }
    if auto_hide {
        match auto_hide_mode {
            AutoHideMode::Always => return true,
            AutoHideMode::Smart => {
                if cursor_inside
                    || dragging
                    || keyboard_focused
                    || auto_hide_timer
                    || reveal_value < 0.999
                {
                    return true;
                }
            }
        }
    }
    match layer {
        DockLayer::Desktop => false,
        DockLayer::Dynamic => cursor_inside || dragging || keyboard_focused,
        DockLayer::Topmost => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desired_topmost_respects_fullscreen_yield_menus_and_auto_hide_modes() {
        // Resting states by layer
        assert!(!compute_desired_topmost(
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
            1.0
        ));
        assert!(compute_desired_topmost(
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
            1.0
        ));
        // Fullscreen yield overrides Topmost & Always auto-hide
        assert!(!compute_desired_topmost(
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
            1.0
        ));
        // Open menu keeps dock topmost even on Desktop layer
        assert!(compute_desired_topmost(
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
            1.0
        ));
        // Always auto-hide stays topmost while delay/slide runs
        assert!(compute_desired_topmost(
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
            0.5
        ));
        // Smart auto-hide rests on Desktop layer when idle/unhidden, stays topmost during slide
        assert!(!compute_desired_topmost(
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
            1.0
        ));
        assert!(compute_desired_topmost(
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
            0.8
        ));
    }
}
