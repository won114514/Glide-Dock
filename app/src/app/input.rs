//! Win32 message dispatch, hit-testing, hover/press/drag, and drop handling.

use std::ffi::c_void;

use dock_core::events::DockCommand;
use dock_core::geometry::Point;
use dock_core::layout::{insertion_index, insertion_index_excluding};
use dock_core::models::{DockLayer, ItemKind};
use dock_core::settings_ipc::{COPYDATA_UI_MAGIC, MAX_COPYDATA_BYTES};
use dock_core::state::{DragSession, MenuTarget};
use dock_platform_windows::{
    DropPayload, WM_APP_LAUNCH_RESULT, WM_APP_STORE_APPS, WM_APP_WINDOW_EVENT, WM_ICON_READY,
    WM_PATHS_RESOLVED, animations_enabled, capture_mouse, copydata_payload, parse_drop,
    place_above_desktop, release_mouse, screen_to_client, set_topmost,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::HDROP;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCLIENT, HTTRANSPARENT, MA_NOACTIVATE, PostQuitMessage, WM_CAPTURECHANGED,
    WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_DROPFILES, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_TIMER,
};

use super::frame_stats::FrameStats;
use super::{
    DRAG_REMOVE_GAP_DIP, DRAG_THRESHOLD_DIP, DockApp, TIMER_TOOLTIP, WM_APP_ENSURE_TRAY,
    WM_APP_FONT_MANAGE, WM_APP_OPEN_SETTINGS, WM_APP_SETTINGS_COMMAND, WM_MOUSELEAVE, mouse_point,
    screen_point,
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
                let payload = parse_drop(HDROP(wparam.0 as *mut c_void));
                self.on_drop(payload);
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
        if !self.window_visible {
            return;
        }
        let topmost = match self.config.appearance.layer {
            DockLayer::Desktop => false,
            DockLayer::Dynamic => {
                self.state.cursor.is_some() || self.menu.is_some() || self.state.drag.is_some()
            }
            DockLayer::Topmost => true,
        };
        if topmost != self.layer_topmost {
            if topmost {
                set_topmost(self.hwnd);
            } else {
                place_above_desktop(self.hwnd);
            }
            self.layer_topmost = topmost;
            self.place_glass_below_dock();
        }
    }

    pub(super) fn place_glass_below_dock(&self) {
        if let Some(glass) = &self.glass {
            if self.layer_topmost {
                set_topmost(glass.hwnd());
            } else {
                place_above_desktop(glass.hwnd());
            }
            glass.place_below(self.hwnd);
        }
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
        if entering {
            self.begin_hover();
        }

        if let Some(mut drag) = self.state.drag.take() {
            drag.cursor = point;
            if !drag.active {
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
                drag.insertion = insertion_index_excluding(&self.layout.icons, drag.from, point.x);
                self.state.drag = Some(drag);
                self.animate();
                return;
            }
            self.state.drag = Some(drag);
        }

        let hovered = self.hit_icon(point);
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
        self.apply_dock_layer();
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
                self.dispatch(DockCommand::MoveItem {
                    from: drag.from,
                    to,
                });
            }
            self.state.hovered = None;
            self.state.tooltip.index = None;
            self.animate();
        } else if self.layout.hit_icon(point) == Some(drag.from) {
            self.motion.pointer_up(self.now(), drag.item_id);
            self.dispatch(DockCommand::Activate { id: drag.item_id });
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
        let at = payload
            .client_point
            .map(|point| insertion_index(&self.layout.icons, point.x));
        self.dispatch(DockCommand::AddPaths {
            paths: payload.paths,
            at,
        });
    }

    fn hit_test(&self, lparam: LPARAM) -> i32 {
        let screen = screen_point(lparam);
        let client = screen_to_client(self.hwnd, screen);
        let point = Point::new(client.x as f32, client.y as f32);
        if self.hit_shapes.iter().any(|shape| shape.contains(point)) {
            return HTCLIENT as i32;
        }
        HTTRANSPARENT
    }
}
