//! Display layout, glass backdrop sync, frame loop, timers, and icon loading.

use std::collections::BTreeSet;
use std::time::Instant;

use dock_core::MotionSnapshot;
use dock_core::layout::{DockGeometry, FrameLayout, Metrics, drag_preview_slot_centers};
use dock_core::models::{DockItem, ItemKind, LaunchType};
use dock_core::theme::ResolvedTheme;
use dock_platform_windows::{
    DisplayAffinity, DockZPlacement, GlassBackdrop, GlassSpec, MonitorMetrics, ScreenCapture,
    cursor_position, foreground_window, is_remote_path, metrics_for_window, move_dock_and_glass,
    paths_match, place_dock, release_mouse, restore_foreground_window, set_bounds,
    set_window_visible, trim_working_set, virtual_screen_bounds, visible_window_paths,
};
use dock_render::{DockFrame, DockScene, DragVisual, RefractiveBackdrop};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    CACHE_TRIM_DELAY_MS, DockApp, EDGE_POLL_MS, EDGE_WAKE_GRACE_SECS, ERROR_LIFETIME_MS,
    IDLE_TRIM_DELAY_MS, TIMER_AUTO_HIDE, TIMER_CACHE_TRIM, TIMER_DISPLAY_SYNC, TIMER_EDGE_POLL,
    TIMER_ERROR, TIMER_IDLE_TRIM, TIMER_MENU, TIMER_RUNNING, TIMER_SAVE, TIMER_TOOLTIP,
    TIMER_TRAY_RETRY, TOOLTIP_DELAY_MS, icon_to_pixmap, palette_for, resolve_theme,
};
use crate::presenter::Submission;
use crate::render_loop::TIMER_FRAME;

impl DockApp {
    pub(crate) fn on_display_changed(&mut self) {
        let monitor = metrics_for_window(self.hwnd);
        if monitor.work == self.monitor.work && monitor.dpi_scale == self.monitor.dpi_scale {
            self.monitor = monitor;
            self.frames.set_refresh_rate(monitor.refresh_hz);
            return;
        }

        // Input state stores client pixels relative to the old geometry.
        if self.state.drag.take().is_some() {
            release_mouse();
        }
        self.on_mouse_leave();
        if self.tray_menu.as_ref().is_some_and(|menu| menu.visible) {
            self.close_tray_menu();
        }
        self.tray_menu = None;
        self.relayout_for_monitor(monitor, self.window_visible);
    }

    pub(super) fn relayout_window(&mut self, show: bool) {
        self.relayout_for_monitor(metrics_for_window(self.hwnd), show);
    }

    fn relayout_for_monitor(&mut self, monitor: MonitorMetrics, show: bool) {
        self.monitor = monitor;
        self.frames.set_refresh_rate(monitor.refresh_hz);
        let mut metrics = Metrics::new(
            &self.config.appearance,
            &self.config.behavior,
            &self.config.motion,
            self.monitor.dpi_scale,
        );
        let available_width = (monitor.work.width() as f32 - 2.0 * metrics.shadow).max(1.0);
        if metrics.window_width(self.config.items.len()) > available_width {
            metrics.fit_to_width(available_width, self.config.items.len());
            tracing::warn!(
                icons = self.config.items.len(),
                available_width,
                "dock does not fit the work area; icons were shrunk for display"
            );
        }
        self.metrics = metrics;
        self.geometry = DockGeometry::with_items(&self.config.items, &self.metrics);
        let width = self.geometry.window.width.ceil().max(1.0) as u32;
        let height = self.geometry.window.height.ceil().max(1.0) as u32;
        let margin = self.config.appearance.edge_margin * self.monitor.dpi_scale;
        let offset = self.config.monitor.offset * self.monitor.dpi_scale;
        let (x, y) = place_dock(monitor.work, width, height, margin, offset);
        tracing::info!(
            dpi = self.monitor.dpi_scale,
            refresh_hz = monitor.refresh_hz,
            width,
            height,
            x,
            y,
            work_left = monitor.work.left,
            work_top = monitor.work.top,
            work_right = monitor.work.right,
            work_bottom = monitor.work.bottom,
            "dock window laid out"
        );
        self.window_origin = (x, y);
        let slide_y = if self.dock_hidden {
            0
        } else {
            self.current_slide_offset_px()
        };
        set_bounds(
            self.hwnd,
            x,
            y + slide_y,
            width,
            height,
            show && !self.dock_hidden,
        );
        self.apply_dock_layer();
        self.update_native_glass();
        if self.window_visible
            && !self.native_glass
            && !self.glass_failed
            && self
                .config
                .appearance
                .background_style
                .uses_native_backdrop()
        {
            self.ensure_native_glass();
        }
        self.icons.set_capacity(self.config.items.len().max(16));
        let needed_icon_size = Self::desired_icon_size(&self.metrics);
        if needed_icon_size > self.requested_icon_size {
            self.requested_icon_size = needed_icon_size;
            self.icon_generation = self.icon_generation.wrapping_add(1);
            self.icon_service.set_generation(self.icon_generation);
            if self.request_all_icons() {
                self.dock_dirty = true;
            }
        }
        self.close_menu_immediately();
    }

    fn current_slide_offset_px(&self) -> i32 {
        let reveal = self.reveal_spring.value().clamp(0.0, 1.0);
        if reveal >= 0.999 && !self.dock_hidden {
            return 0;
        }
        let full_hide_dy = (self.monitor.work.bottom - self.window_origin.1).max(0);
        ((1.0 - reveal) * full_hide_dy as f32).round() as i32
    }

    pub(super) fn current_clip_bottom(&self) -> Option<f32> {
        let reveal = self.reveal_spring.value().clamp(0.0, 1.0);
        if reveal >= 0.999 && !self.dock_hidden {
            return None;
        }
        let slide_y = self.current_slide_offset_px();
        let client_clip = (self.monitor.work.bottom - (self.window_origin.1 + slide_y)) as f32;
        if client_clip >= self.geometry.window.height {
            None
        } else {
            Some(client_clip.max(0.0))
        }
    }

    pub(super) fn apply_window_slide_position(&mut self) {
        let slide_y = self.current_slide_offset_px();
        let spec = self.glass_spec();
        let glass_bounds = if self.native_glass {
            self.glass
                .as_ref()
                .map(|glass| (glass.hwnd(), spec.x, spec.y, spec.width, spec.height))
        } else {
            None
        };
        move_dock_and_glass(
            self.hwnd,
            (self.window_origin.0, self.window_origin.1 + slide_y),
            glass_bounds,
        );
        if self.native_glass
            && let Some(glass) = &mut self.glass
        {
            glass.update_visuals_only(spec);
        }
    }

    pub(super) fn glass_spec(&self) -> GlassSpec {
        let base = self.geometry.dock_base;
        let slide_y = self.current_slide_offset_px();
        let x = self.window_origin.0 + base.x.round() as i32;
        let y = self.window_origin.1 + slide_y + base.y.round() as i32;
        let height = base.height.round().max(1.0) as u32;
        let clip_bottom_px = if self.reveal_spring.value() >= 0.999 && !self.dock_hidden {
            None
        } else {
            let visible_h = self.monitor.work.bottom - y;
            if visible_h >= height as i32 {
                None
            } else {
                Some(visible_h.max(0) as u32)
            }
        };
        GlassSpec {
            x,
            y,
            width: base.width.round().max(1.0) as u32,
            height,
            radius: self.metrics.radius,
            style: self.config.appearance.background_style,
            dark: self.theme == ResolvedTheme::Dark,
            opacity: self.config.appearance.opacity,
            dpi_scale: self.monitor.dpi_scale,
            clip_bottom_px,
        }
    }

    pub(super) fn ensure_native_glass(&mut self) {
        if self.native_glass
            || self.glass_failed
            || !self
                .config
                .appearance
                .background_style
                .uses_native_backdrop()
            || (self
                .config
                .appearance
                .background_style
                .uses_refractive_backdrop()
                && !self.refractive_failed)
        {
            return;
        }
        if self.glass.is_some() {
            self.native_glass = true;
            self.update_native_glass();
            if self.window_visible {
                self.apply_dock_stack(true, true);
            }
            return;
        }
        let spec = self.glass_spec();
        match GlassBackdrop::create_hidden(spec) {
            Some(glass) => {
                self.glass = Some(glass);
                self.native_glass = true;
                if self.window_visible {
                    self.apply_dock_stack(true, true);
                }
                tracing::info!(
                    style = self.config.appearance.background_style.id(),
                    width = spec.width,
                    height = spec.height,
                    dpi = spec.dpi_scale,
                    "Windows.UI.Composition glass backdrop enabled"
                );
            }
            None => {
                self.glass_failed = true;
            }
        }
    }

    pub(super) fn update_native_glass(&mut self) {
        if !self.native_glass {
            return;
        }
        let spec = self.glass_spec();
        if let Some(glass) = &mut self.glass {
            glass.update(spec);
        }
    }

    pub(super) fn refresh_glass_state(&mut self) {
        let style = self.config.appearance.background_style;
        let refractive = style.uses_refractive_backdrop() && !self.refractive_failed;
        self.sync_display_affinity();
        if !style.uses_native_backdrop() || refractive {
            if let Some(glass) = &self.glass {
                glass.set_visible(false);
            }
            self.native_glass = false;
            self.glass_failed = false;
            if !refractive {
                self.renderer.set_backdrop(None);
            }
            return;
        }
        // Native path, including LiquidGlass after refraction became unavailable.
        self.glass_failed = false;
        self.renderer.set_backdrop(None);
        if self.window_visible {
            self.ensure_native_glass();
        }
    }

    /// Whether the dock is currently refracting a self-captured backdrop.
    pub(super) fn refractive_active(&self) -> bool {
        self.config
            .appearance
            .background_style
            .uses_refractive_backdrop()
            && !self.refractive_failed
            && self.window_visible
            && !self.dock_hidden
    }

    /// Excludes the dock from capture so it never grabs its own output.
    ///
    /// The OS refuses below Windows 10 2004; that latches the material back to the
    /// composition path for the rest of the run rather than retrying every frame.
    fn sync_display_affinity(&mut self) {
        let want = self
            .config
            .appearance
            .background_style
            .uses_refractive_backdrop()
            && !self.refractive_failed;
        if want {
            if self.affinity.is_none() {
                if !DisplayAffinity::exclude(self.hwnd) {
                    self.refractive_failed = true;
                    self.renderer.set_backdrop(None);
                    return;
                }
                self.affinity = Some(DisplayAffinity::new(self.hwnd, true));
                if self.native_glass {
                    if let Some(glass) = &self.glass {
                        glass.set_visible(false);
                    }
                    self.native_glass = false;
                }
            }
        } else if let Some(mut affinity) = self.affinity.take() {
            affinity.restore();
        }
    }

    fn fail_refraction(&mut self, reason: &str) {
        tracing::warn!(
            reason,
            "refractive glass unavailable; using HostBackdropBrush"
        );
        self.refractive_failed = true;
        self.capture = None;
        self.renderer.set_backdrop(None);
        if let Some(mut affinity) = self.affinity.take() {
            affinity.restore();
        }
        self.refresh_glass_state();
    }

    /// Grabs the pixels behind the dock and hands them to the renderer.
    ///
    /// The region is the whole dock window plus blur padding, clamped to the virtual
    /// screen. It does not follow the magnified capsule: that rect animates every
    /// frame, and re-grabbing a moving region would defeat the backdrop memo.
    fn capture_backdrop(&mut self, layout: &FrameLayout) {
        // Must precede the grab regardless of init order, or the dock captures
        // itself and feeds its own output back in.
        self.sync_display_affinity();
        if !self.refractive_active() {
            self.renderer.set_backdrop(None);
            return;
        }
        let pad = (4.0 * self.metrics.scale).round() as i32 * 2 + 4;
        let slide_y = self.current_slide_offset_px();
        let window = self.geometry.window;
        let raw_x = self.window_origin.0 - pad;
        let raw_y = self.window_origin.1 + slide_y - pad;
        let raw_w = window.width.ceil() as i32 + pad * 2;
        let raw_h = window.height.ceil() as i32 + pad * 2;
        let (vx, vy, vw, vh) = virtual_screen_bounds();
        let x0 = raw_x.max(vx);
        let y0 = raw_y.max(vy);
        let width = ((raw_x + raw_w).min(vx + vw) - x0).max(1) as u32;
        let height = ((raw_y + raw_h).min(vy + vh) - y0).max(1) as u32;

        if self.capture.is_none() {
            match ScreenCapture::new() {
                Ok(capture) => self.capture = Some(capture),
                Err(error) => {
                    self.fail_refraction(&format!("capture init: {error}"));
                    return;
                }
            }
        }
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        let grabbed = match capture.grab(x0, y0, width, height) {
            Ok(grabbed) => grabbed,
            Err(error) => {
                self.fail_refraction(&format!("screen grab: {error}"));
                return;
            }
        };
        let Some(size) = tiny_skia::IntSize::from_wh(width, height) else {
            self.fail_refraction("capture size out of range");
            return;
        };
        let Some(pixmap) = tiny_skia::Pixmap::from_vec(grabbed.rgba.to_vec(), size) else {
            self.fail_refraction("capture buffer allocation");
            return;
        };
        let dock = dock_core::Rect::new(
            self.window_origin.0 as f32 + layout.dock.x - x0 as f32,
            (self.window_origin.1 + slide_y) as f32 + layout.dock.y - y0 as f32,
            layout.dock.width,
            layout.dock.height,
        );
        self.renderer.set_backdrop(Some(RefractiveBackdrop {
            pixels: std::sync::Arc::new(pixmap),
            dock,
        }));
    }

    fn update_motion_layout(&mut self, dt: f32) -> (MotionSnapshot, FrameLayout) {
        let now = self.now();
        let snapshot = self.motion.update(
            now,
            dt,
            &self.config.items,
            &self.geometry,
            &self.metrics,
            &self.state.running,
        );
        let mut layout =
            FrameLayout::compute(&self.geometry, &self.metrics, &snapshot.layout_scales);
        layout.dock = self.geometry.dock_base;
        (snapshot, layout)
    }

    fn drag_visual(&self) -> Option<DragVisual> {
        let drag = self.state.drag.as_ref()?;
        if !drag.active {
            return None;
        }
        let (_, insertion_x) = drag_preview_slot_centers(
            &self.config.items,
            &self.geometry,
            &self.metrics,
            drag.from,
            drag.insertion,
            drag.removing,
        );
        Some(DragVisual {
            index: drag.from,
            cursor: drag.cursor,
            grab_dx: drag.grab_dx,
            insertion_x,
            active: true,
            removing: drag.removing,
        })
    }

    fn prepare_frame(&mut self, snapshot: &MotionSnapshot, layout: &FrameLayout) -> DockFrame {
        self.capture_backdrop(layout);
        let drag = self.drag_visual();
        let scene = DockScene {
            config: &self.config,
            metrics: &self.metrics,
            geometry: &self.geometry,
            layout,
            animations: &snapshot.icons,
            state: &self.state,
            palette: self.palette,
            icons: &self.icons,
            native_glass: self.native_glass,
            tooltip_progress: self.tooltip_spring.value(),
            hover_progress: snapshot.hover_progress,
            error: self.error_message.as_deref(),
            error_progress: self.error_spring.value(),
            drag,
        };
        let mut frame = self.renderer.prepare_frame(&scene);
        frame.clip_bottom = self.current_clip_bottom();
        frame
    }

    fn present(&mut self, snapshot: &MotionSnapshot, layout: FrameLayout) -> Submission {
        let frame = self.prepare_frame(snapshot, &layout);
        let result = self.presenter.present(
            &mut self.renderer,
            &frame,
            self.config.appearance.gpu_acceleration,
        );
        if result == Submission::Presented {
            self.layout = layout;
            self.hit_shapes = frame.hit_shapes;
        }
        self.present_menu();
        result
    }

    pub fn frame_wait_handle(&self) -> Option<HANDLE> {
        self.frames.wait_handle()
    }

    pub fn use_frame_timer_fallback(&mut self) {
        self.frames.use_fallback();
    }

    pub fn on_frame(&mut self) {
        // Mirror the wndproc panic guard: a render/animation panic must not unwind
        // through the message loop and kill the process (the guard would restart
        // it until the budget is exhausted). Halt animation instead; input can
        // still resume frames.
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.on_frame_inner()));
        if let Err(payload) = outcome {
            let message = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            tracing::error!(%message, "panic in frame loop; halting animation");
            self.stop_frames();
        }
    }

    fn on_frame_inner(&mut self) {
        if let Some(stats) = &mut self.frame_stats {
            stats.begin_frame();
        }
        let prev_tooltip = self.state.tooltip.index;
        let prev_error = self.error_message.is_some();
        let prev_reveal = self.reveal_spring.value();
        let delta = self.frames.begin_frame(Instant::now());
        let (snapshot, layout) = self.update_motion_layout(delta);
        let tooltip_moving = self.tooltip_spring.step(delta);
        let error_moving = self.error_spring.step(delta);
        let menu_moving = self.menu_spring.step(delta);
        let reveal_moving = self.reveal_spring.step(delta);
        let reveal_changed =
            reveal_moving || (prev_reveal - self.reveal_spring.value()).abs() > f32::EPSILON;
        if reveal_changed && self.window_visible {
            self.apply_window_slide_position();
        }
        if !self.dock_hidden
            && self.reveal_spring.spring.target <= 0.0
            && self.reveal_spring.value() <= 0.02
        {
            self.reveal_spring.settle();
            self.finish_hide();
        }
        let animating = snapshot.active
            || tooltip_moving
            || error_moving
            || menu_moving
            || (reveal_moving && !self.dock_hidden);

        if self.tooltip_spring.value() <= 0.01 && self.state.hovered.is_none() {
            self.state.tooltip.index = None;
        }
        if self.error_spring.value() <= 0.01 && self.error_spring.spring.target <= 0.0 {
            self.error_message = None;
        }
        let menu_finished =
            self.menu.as_ref().is_some_and(|menu| menu.closing) && self.menu_spring.value() <= 0.01;
        if menu_finished {
            self.park_menu_window();
            if self.summoned
                && !self.state.keyboard_focused
                && self.state.cursor.is_none()
                && !(self.config.behavior.edge_reveal
                    && cursor_position().is_some_and(|c| self.cursor_in_edge_hold_zone(c)))
            {
                self.summoned = false;
            }
            self.sync_auto_hide_state();
            self.apply_dock_layer();
            self.sync_edge_poll_timer();
        }

        let dock_changed = std::mem::take(&mut self.dock_dirty)
            || snapshot.active
            || tooltip_moving
            || error_moving
            || reveal_changed
            || self.state.tooltip.index != prev_tooltip
            || self.error_message.is_some() != prev_error
            || self.refractive_active();
        let submission = if !self.window_visible {
            self.dock_dirty = false;
            Submission::Presented
        } else if dock_changed {
            self.present(&snapshot, layout)
        } else {
            self.present_menu();
            Submission::Presented
        };
        if submission == Submission::Busy {
            self.dock_dirty = true;
        }
        if let Some(stats) = &mut self.frame_stats {
            stats.record(submission);
        }
        if animating || submission == Submission::Busy || self.refractive_active() {
            self.frames.continue_frames();
        } else {
            self.stop_frames();
        }
    }

    fn stop_frames(&mut self) {
        self.frames.stop();
        if !self.cache_trim_timer {
            let created =
                unsafe { SetTimer(Some(self.hwnd), TIMER_CACHE_TRIM, CACHE_TRIM_DELAY_MS, None) };
            self.cache_trim_timer = created != 0;
        }
        if !self.idle_trim_timer {
            let created =
                unsafe { SetTimer(Some(self.hwnd), TIMER_IDLE_TRIM, IDLE_TRIM_DELAY_MS, None) };
            self.idle_trim_timer = created != 0;
        }
        if let Some(stats) = &mut self.frame_stats {
            stats.finish(self.presenter.gpu_active());
        }
    }

    fn cancel_idle_trim(&mut self) {
        if self.cache_trim_timer {
            self.kill_timer(TIMER_CACHE_TRIM);
            self.cache_trim_timer = false;
        }
        if self.idle_trim_timer {
            self.kill_timer(TIMER_IDLE_TRIM);
            self.idle_trim_timer = false;
        }
    }

    pub(super) fn animate(&mut self) {
        self.dock_dirty = true;
        self.cancel_idle_trim();
        self.frames.start();
    }

    /// Triggers a single static dock repaint for background state updates
    /// without resetting an already-armed idle trim countdown.
    fn animate_background(&mut self) {
        self.dock_dirty = true;
        self.frames.start();
    }

    pub(super) fn animate_menu(&mut self) {
        self.cancel_idle_trim();
        self.frames.start();
    }

    pub(super) fn kill_timer(&self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
    }

    pub(super) fn kill_all_timers(&mut self) {
        self.frames.stop();
        if let Some(stats) = &mut self.frame_stats {
            stats.finish(self.presenter.gpu_active());
        }
        for id in [
            TIMER_TOOLTIP,
            TIMER_SAVE,
            TIMER_ERROR,
            TIMER_MENU,
            TIMER_RUNNING,
            TIMER_TRAY_RETRY,
            TIMER_CACHE_TRIM,
            TIMER_IDLE_TRIM,
            TIMER_AUTO_HIDE,
            TIMER_EDGE_POLL,
            TIMER_DISPLAY_SYNC,
        ] {
            self.kill_timer(id);
        }
        self.tooltip_timer = false;
        self.save_timer = false;
        self.error_timer = false;
        self.running_timer = false;
        self.tray_retry_timer = false;
        self.cache_trim_timer = false;
        self.idle_trim_timer = false;
        self.auto_hide_timer = false;
        self.edge_poll_timer = false;
        self.display_sync_timer = false;
        self.edge_dwell_since = None;
        self.tray_retry_index = 0;
    }

    pub(super) fn begin_show_animation(&mut self) {
        self.kill_auto_hide_timer();
        self.hide_cursor_pos = None;
        if !self.persist {
            return;
        }
        let was_hidden = self.dock_hidden || !self.window_visible;
        self.dock_hidden = false;
        self.reveal_spring.set_target(1.0);
        if !self.system_animations {
            self.reveal_spring.settle();
        }
        if was_hidden && !self.window_visible {
            self.window_visible = true;
            if self
                .config
                .appearance
                .background_style
                .uses_native_backdrop()
                && !self.glass_failed
            {
                if self.glass.is_none() {
                    let spec = self.glass_spec();
                    if let Some(glass) = GlassBackdrop::create_hidden(spec) {
                        self.glass = Some(glass);
                        self.native_glass = true;
                    } else {
                        self.glass_failed = true;
                    }
                } else {
                    self.native_glass = true;
                }
            }
            self.apply_window_slide_position();
            self.dock_dirty = true;
            self.on_frame();
            self.apply_dock_stack(true, true);
        } else {
            self.apply_window_slide_position();
            self.apply_dock_layer();
        }
        self.animate();
    }

    pub(super) fn begin_hide_animation(&mut self) {
        self.kill_auto_hide_timer();
        if !self.persist || self.dock_hidden {
            return;
        }
        self.close_menu_immediately();
        let now = Instant::now();
        self.hide_cursor_pos = cursor_position();
        self.last_hide_at = Some(now);
        self.reveal_spring.set_target(0.0);
        if !self.system_animations {
            self.reveal_spring.settle();
            self.finish_hide();
            return;
        }
        self.apply_dock_layer();
        self.animate();
    }

    pub(super) fn finish_hide(&mut self) {
        if self.dock_hidden && !self.window_visible {
            return;
        }
        self.dock_hidden = true;
        self.window_visible = false;
        self.hide_cursor_pos = None;
        self.last_hide_at = Some(Instant::now());
        self.kill_auto_hide_timer();
        self.kill_timer(TIMER_TOOLTIP);
        self.tooltip_timer = false;
        self.state.tooltip.index = None;
        self.tooltip_spring.set_target(0.0);
        self.tooltip_spring.settle();
        self.state.cursor = None;
        self.state.hovered = None;
        self.state.pressed = None;
        self.state.keyboard_focused = false;
        self.state.keyboard_selected = None;
        if let Some(glass) = &self.glass {
            glass.set_visible(false);
        }
        self.native_glass = false;
        set_window_visible(self.hwnd, false);
        self.dock_dirty = false;
        self.layer_placement = DockZPlacement::Desktop;
        self.click_prev_foreground = None;
        if !self.summoned_interacted
            && let Some(prev) = self.prev_foreground.take()
            && foreground_window() == Some(self.hwnd)
        {
            restore_foreground_window(prev);
        } else {
            self.prev_foreground = None;
        }
        self.summoned_interacted = false;
        self.sync_edge_poll_timer();
        self.stop_frames();
    }

    pub(super) fn schedule_auto_hide_timer(&mut self) {
        if !self.persist || self.dock_hidden || self.auto_hide_timer {
            return;
        }
        let delay_ms = self.config.behavior.auto_hide_delay_ms.clamp(50, 5000);
        let created = unsafe { SetTimer(Some(self.hwnd), TIMER_AUTO_HIDE, delay_ms, None) };
        self.auto_hide_timer = created != 0;
    }

    pub(super) fn kill_auto_hide_timer(&mut self) {
        if self.auto_hide_timer {
            self.kill_timer(TIMER_AUTO_HIDE);
            self.auto_hide_timer = false;
        }
    }

    pub(super) fn sync_edge_poll_timer(&mut self) {
        let want = self.needs_edge_poll();
        if want && !self.edge_poll_timer {
            let created = unsafe { SetTimer(Some(self.hwnd), TIMER_EDGE_POLL, EDGE_POLL_MS, None) };
            self.edge_poll_timer = created != 0;
        } else if !want && self.edge_poll_timer {
            self.kill_timer(TIMER_EDGE_POLL);
            self.edge_poll_timer = false;
            self.edge_dwell_since = None;
        }
    }

    pub(super) fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_FRAME => {
                if self.frames.fallback_active() {
                    self.on_frame();
                }
            }
            TIMER_TOOLTIP => {
                self.kill_timer(TIMER_TOOLTIP);
                self.tooltip_timer = false;
                if !self.state.menu_open
                    && self.config.behavior.show_tooltips
                    && let Some(index) = self.state.hovered
                {
                    self.state.tooltip.index = Some(index);
                    self.tooltip_spring.set_target(1.0);
                    self.animate();
                }
            }
            TIMER_SAVE => {
                self.kill_timer(TIMER_SAVE);
                self.save_timer = false;
                self.save_now();
            }
            TIMER_ERROR => {
                self.kill_timer(TIMER_ERROR);
                self.error_timer = false;
                self.error_spring.set_target(0.0);
                self.animate();
            }
            TIMER_MENU => self.on_menu_timer(),
            TIMER_RUNNING => {
                self.kill_timer(TIMER_RUNNING);
                self.running_timer = false;
                self.refresh_running();
                self.refresh_display_mode_state(false);
            }
            TIMER_DISPLAY_SYNC => {
                self.kill_timer(TIMER_DISPLAY_SYNC);
                self.display_sync_timer = false;
                self.refresh_display_mode_state(false);
            }
            TIMER_TRAY_RETRY => self.on_tray_retry(),
            TIMER_CACHE_TRIM => {
                self.kill_timer(TIMER_CACHE_TRIM);
                self.cache_trim_timer = false;
                if !self.frames.active() && !self.state.menu_open {
                    self.renderer.trim_auxiliary_caches();
                    self.presenter.trim();
                }
            }
            TIMER_IDLE_TRIM => {
                self.kill_timer(TIMER_IDLE_TRIM);
                self.idle_trim_timer = false;
                if self.cache_trim_timer {
                    self.kill_timer(TIMER_CACHE_TRIM);
                    self.cache_trim_timer = false;
                }
                if !self.frames.active() && !self.state.menu_open {
                    self.renderer.trim_caches();
                    self.presenter.trim();
                    trim_working_set();
                }
            }
            TIMER_AUTO_HIDE => {
                self.kill_timer(TIMER_AUTO_HIDE);
                self.auto_hide_timer = false;
                if self.should_auto_hide() {
                    if !self.dock_hidden
                        && !self.manual_hidden
                        && self.config.behavior.edge_reveal
                        && !(self.fullscreen_active && self.config.behavior.yield_to_fullscreen)
                        && cursor_position().is_some_and(|c| self.cursor_in_edge_hold_zone(c))
                    {
                        self.summoned = true;
                        self.edge_wake_grace_until = Some(
                            Instant::now()
                                + std::time::Duration::from_secs_f32(EDGE_WAKE_GRACE_SECS),
                        );
                        self.sync_edge_poll_timer();
                    } else {
                        self.begin_hide_animation();
                    }
                }
            }
            TIMER_EDGE_POLL => self.check_edge_reveal(),
            _ => {}
        }
    }

    pub(super) fn on_icons_ready(&mut self) {
        let results = self.icon_service.drain();
        let mut changed = false;
        for result in results {
            if result.generation != self.icon_generation {
                continue;
            }
            if !self
                .config
                .items
                .iter()
                .any(|item| item.id == result.item_id)
            {
                continue;
            }
            if let Some(image) = result.image {
                if let Some(pixmap) = icon_to_pixmap(image) {
                    self.icons.insert(result.item_id, pixmap);
                    changed = true;
                }
            } else if let Some(error) = result.error {
                tracing::debug!(item = result.item_id, %error, "icon unavailable");
            }
        }
        if changed {
            self.animate();
        }
    }

    pub(super) fn desired_icon_size(metrics: &Metrics) -> u32 {
        let raw = (metrics.icon * metrics.max_factor).ceil() as u32;
        if raw <= 96 {
            96
        } else if raw <= 128 {
            128
        } else {
            256
        }
    }

    pub(super) fn request_all_icons(&mut self) -> bool {
        let requests: Vec<(u32, Vec<String>)> = self
            .config
            .items
            .iter()
            .filter_map(|item| {
                let paths = item_icon_paths(item);
                (!paths.is_empty()).then_some((item.id, paths))
            })
            .collect();
        self.dispatch_icon_requests(requests)
    }

    pub(super) fn request_icons_by_ids(&mut self, ids: &[u32]) {
        let requests: Vec<(u32, Vec<String>)> = ids
            .iter()
            .filter_map(|id| {
                let item = self.config.items.iter().find(|item| item.id == *id)?;
                let paths = item_icon_paths(item);
                (!paths.is_empty()).then_some((item.id, paths))
            })
            .collect();
        self.dispatch_icon_requests(requests);
    }

    fn dispatch_icon_requests(&mut self, requests: Vec<(u32, Vec<String>)>) -> bool {
        let mut loaded = false;
        for (item_id, paths) in requests {
            // cache.load stats every candidate path; a disconnected network
            // path can stall the message loop for seconds. Remote items go
            // straight to the worker, which re-checks the cache off-thread.
            let remote = paths.iter().any(|path| is_remote_path(path));
            if !remote
                && let Some(cache) = &self.icon_cache
                && let Some(image) = cache.load(&paths, self.requested_icon_size)
                && let Some(pixmap) = icon_to_pixmap(image)
            {
                self.icons.insert(item_id, pixmap);
                loaded = true;
                continue;
            }
            self.icon_service.request(
                item_id,
                paths,
                self.requested_icon_size,
                self.icon_generation,
            );
        }
        loaded
    }

    pub(super) fn refresh_running(&mut self) {
        let paths = visible_window_paths();
        let mut running = BTreeSet::new();
        for item in &self.config.items {
            if item.kind != ItemKind::Application {
                continue;
            }
            let target = item.target_path.trim();
            if !target.is_empty() && paths.iter().any(|path| paths_match(target, path)) {
                running.insert(item.id);
            }
        }

        for item in &self.config.items {
            if running.contains(&item.id) {
                self.motion.window_detected(item.id);
            } else {
                self.motion.window_closed(item.id);
            }
        }
        if running != self.state.running {
            self.state.running = running;
            // A running-dot change is a static state change; no frame timer is
            // needed. Launch/waiting animations keep their own timer alive.
            self.animate_background();
        }
    }

    pub(super) fn on_theme_changed(&mut self) {
        let theme = resolve_theme(self.config.appearance.theme);
        if theme != self.theme {
            self.theme = theme;
            self.palette = palette_for(&self.config, theme);
            self.update_native_glass();
            self.animate();
        }
    }

    pub(super) fn reset_tooltip(&mut self) {
        self.kill_timer(TIMER_TOOLTIP);
        self.tooltip_timer = false;
        self.state.tooltip.index = None;
        self.tooltip_spring.set_target(0.0);
        if self.state.hovered.is_some()
            && self.config.behavior.show_tooltips
            && !self.state.menu_open
        {
            let created =
                unsafe { SetTimer(Some(self.hwnd), TIMER_TOOLTIP, TOOLTIP_DELAY_MS, None) };
            self.tooltip_timer = created != 0;
        }
    }

    pub(super) fn hide_tooltip(&mut self, clear: bool) {
        self.kill_timer(TIMER_TOOLTIP);
        self.tooltip_timer = false;
        if clear {
            self.state.tooltip.index = None;
        }
        self.tooltip_spring.set_target(0.0);
        self.animate();
    }

    pub(super) fn set_error(&mut self, message: String) {
        tracing::warn!("{message}");
        self.error_message = Some(message);
        self.error_spring.spring.value = 0.0;
        self.error_spring.set_target(1.0);
        self.kill_timer(TIMER_ERROR);
        let created = unsafe { SetTimer(Some(self.hwnd), TIMER_ERROR, ERROR_LIFETIME_MS, None) };
        self.error_timer = created != 0;
        if created == 0 {
            tracing::warn!("error dismissal timer unavailable; bubble clears on next interaction");
        }
        self.animate();
    }

    /// Runs a lightweight self test: renders one frame and checks the idle
    /// timer invariant. It writes nothing, including the configuration.
    #[cfg(any(debug_assertions, feature = "preview"))]
    pub fn selftest(&mut self) -> bool {
        let (snapshot, layout) = self.update_motion_layout(0.0);
        let frame = self.prepare_frame(&snapshot, &layout);
        let Some(pixmap) = self.renderer.render_frame(&frame) else {
            tracing::error!("selftest: renderer produced no pixmap");
            return false;
        };
        let timers_idle = !self.frames.active()
            && !self.tooltip_timer
            && !self.save_timer
            && !self.error_timer
            && !self.running_timer
            && !self.tray_retry_timer
            && !self.auto_hide_timer
            && !self.edge_poll_timer
            && !self.display_sync_timer
            && !self.state.menu_open;
        let gpu_requested = self.config.appearance.gpu_acceleration;
        let mut submitted = self
            .presenter
            .present(&mut self.renderer, &frame, gpu_requested);
        if submitted == Submission::Busy {
            submitted = self
                .presenter
                .present(&mut self.renderer, &frame, gpu_requested);
        }
        // The injected present fault only fires once a frame was already submitted, so
        // without a second submission the fault hook is unreachable from this gate.
        #[cfg(debug_assertions)]
        if submitted == Submission::Presented
            && std::env::var_os("GLIDE_DOCK_GPU_TEST_FAULT").is_some()
        {
            submitted = self
                .presenter
                .present(&mut self.renderer, &frame, gpu_requested);
        }
        let ok = timers_idle
            && submitted == Submission::Presented
            && !snapshot.active
            && pixmap.width() > 0
            && pixmap.height() > 0
            && pixmap.pixels().iter().any(|pixel| pixel.alpha() > 0)
            && layout.icons.len() == self.config.items.len();
        tracing::info!(
            items = self.config.items.len(),
            width = pixmap.width(),
            height = pixmap.height(),
            dpi = self.monitor.dpi_scale,
            gpu = self.presenter.gpu_active(),
            ?submitted,
            frame_timer = self.frames.active(),
            tooltip_timer = self.tooltip_timer,
            save_timer = self.save_timer,
            error_timer = self.error_timer,
            running_timer = self.running_timer,
            tray_retry_timer = self.tray_retry_timer,
            menu_open = self.state.menu_open,
            "selftest finished"
        );
        ok
    }
}

fn item_icon_paths(item: &DockItem) -> Vec<String> {
    if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
        return Vec::new();
    }
    let mut paths = Vec::new();
    if item.launch_type == LaunchType::PackagedApp {
        let aumid = item.target_path.trim();
        if !aumid.is_empty() {
            paths.push(format!("shell:AppsFolder\\{aumid}"));
        }
    } else {
        if let Some(shortcut) = &item.shortcut_path
            && !shortcut.trim().is_empty()
        {
            paths.push(shortcut.clone());
        }
        if !item.target_path.trim().is_empty() {
            paths.push(item.target_path.clone());
        }
    }
    paths
}
