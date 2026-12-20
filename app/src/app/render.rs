//! Display layout, glass backdrop sync, frame loop, timers, and icon loading.

use std::time::Instant;

use dock_core::MotionSnapshot;
use dock_core::layout::{DockGeometry, FrameLayout, Metrics};
use dock_core::models::{DockConfig, DockItem, ItemKind, LaunchType};
use dock_core::theme::ResolvedTheme;
use dock_platform_windows::{
    DockZPlacement, GlassBackdrop, GlassSpec, MonitorMetrics, StackPlacementResult,
    cursor_position, foreground_window, hide_dock_and_glass, inspect_dock_stack,
    memory_load_percent, metrics_for_window, move_dock_and_glass, place_dock, release_mouse,
    restore_foreground_window, set_bounds, set_window_input_region, trim_working_set,
};
use dock_render::icons::IconMap;
use dock_render::{DockFrame, DockScene, DragVisual};
use windows::Win32::Foundation::{HANDLE, RECT};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    CACHE_TRIM_DELAY_MS, DockApp, EDGE_POLL_MS, EDGE_WAKE_GRACE_SECS, ERROR_LIFETIME_MS,
    IDLE_TRIM_DELAY_MS, LONG_HIDDEN_TRIM_DELAY_MS, TIMER_AUTO_HIDE, TIMER_CACHE_TRIM,
    TIMER_DISPLAY_SYNC, TIMER_EDGE_POLL, TIMER_ERROR, TIMER_GLASS_RETRY, TIMER_GPU_RETRY,
    TIMER_IDLE_TRIM, TIMER_LAUNCH_WAIT, TIMER_LONG_HIDDEN_TRIM, TIMER_MENU, TIMER_RECYCLE_POLL,
    TIMER_RUNNING, TIMER_SAVE, TIMER_STARTUP, TIMER_TOOLTIP, TIMER_TRAY_RETRY, TOOLTIP_DELAY_MS,
    icon_to_pixmap, palette_for, resolve_theme,
};

pub(super) const GLASS_RETRY_DELAYS_MS: [u32; 5] = [1_000, 2_000, 4_000, 8_000, 15_000];

pub(super) fn glass_retry_delay(index: usize) -> Option<u32> {
    GLASS_RETRY_DELAYS_MS.get(index).copied()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GpuBusyAction {
    RetryNextFrame,
    CheckDeviceAndBackoffMs(u32),
    BackoffMs(u32),
    FallbackCpu,
}

pub(super) fn gpu_busy_action(streak: u8) -> GpuBusyAction {
    match streak {
        0..=3 => GpuBusyAction::RetryNextFrame,
        4 => GpuBusyAction::CheckDeviceAndBackoffMs(16),
        5 => GpuBusyAction::BackoffMs(33),
        6 => GpuBusyAction::BackoffMs(66),
        7 => GpuBusyAction::BackoffMs(120),
        _ => GpuBusyAction::FallbackCpu,
    }
}
use super::frame_stats::FrameOutcome;
use crate::presenter::{IdleTrimMode, Submission};
use crate::render_loop::TIMER_FRAME;

impl DockApp {
    pub(crate) fn on_display_changed(&mut self) {
        self.monitor_changed = true;
        self.on_display_state_event();
    }

    pub(super) fn update_monitor(&mut self) {
        let monitor = metrics_for_window(self.hwnd);
        if monitor.work == self.monitor.work && monitor.dpi_scale == self.monitor.dpi_scale {
            self.monitor = monitor;
            self.frames.set_refresh_rate(monitor.refresh_hz);
            return;
        }

        // Input state stores client pixels relative to the old geometry.
        if self.state.drag.take().is_some() {
            self.drag_insertion_x = None;
            release_mouse();
        }
        self.on_mouse_leave();
        if self.tray_menu.as_ref().is_some_and(|menu| menu.visible) {
            self.close_tray_menu();
        }
        self.tray_menu = None;
        self.relayout_for_monitor(monitor, self.window_visible);
        self.animate_background();
    }

    pub(super) fn relayout_window(&mut self, show: bool) {
        self.relayout_for_monitor(metrics_for_window(self.hwnd), show);
    }

    // The corner-radius slider uses the same shrink factor as a full layout,
    // including the minimum icon size on crowded monitors.
    pub(super) fn fitted_metrics(&self, monitor: MonitorMetrics) -> (Metrics, usize) {
        Self::fit_for_config(&self.config, monitor)
    }

    pub(super) fn fit_for_config(config: &DockConfig, monitor: MonitorMetrics) -> (Metrics, usize) {
        let mut metrics = Metrics::new(
            &config.appearance,
            &config.behavior,
            &config.motion,
            monitor.dpi_scale,
        );
        let available_width = (monitor.work.width() as f32 - 2.0 * metrics.shadow).max(1.0);
        let max_visible = metrics.max_visible_items(available_width);
        let cap = available_width.min(metrics.max_allocatable_width());
        metrics.fit_to_width(cap, config.items.len().min(max_visible));
        (metrics, max_visible)
    }

    pub(super) fn relayout_for_monitor(&mut self, monitor: MonitorMetrics, show: bool) {
        self.monitor = monitor;
        self.frames.set_refresh_rate(monitor.refresh_hz);
        let (metrics, max_visible) = self.fitted_metrics(monitor);
        let total_items = self.config.items.len();
        if total_items > max_visible {
            self.visible_item_count = max_visible;
            self.viewport_offset = self
                .viewport_offset
                .min(total_items.saturating_sub(max_visible));
            if let Some(index) = self.state.keyboard_selected.filter(|&i| i < total_items) {
                self.viewport_offset = self
                    .viewport_offset
                    .clamp((index + 1).saturating_sub(max_visible), index);
            }
            tracing::debug!(
                total_items,
                visible = max_visible,
                offset = self.viewport_offset,
                "dock item count exceeds single-frame capacity; enabling viewport scrolling"
            );
        } else {
            self.visible_item_count = total_items;
            self.viewport_offset = 0;
        }
        self.metrics = metrics;
        let start = self.viewport_offset;
        let end = start
            .saturating_add(self.visible_item_count)
            .min(total_items);
        let visible_slice = &self.config.items[start..end];
        self.geometry = DockGeometry::with_items(visible_slice, &self.metrics);
        if let Some(drag) = self.state.drag.as_ref().filter(|drag| drag.active)
            && let Some(from_slot) = drag
                .from
                .checked_sub(start)
                .filter(|&s| s < visible_slice.len())
        {
            let ins_slot = drag
                .insertion
                .saturating_sub(start)
                .min(visible_slice.len().saturating_sub(1));
            self.drag_insertion_x = self.motion.set_drag_preview(
                visible_slice,
                &self.geometry,
                &self.metrics,
                Some((from_slot, ins_slot, drag.removing)),
            );
        }
        self.apply_window_layout(show);
    }

    pub(super) fn apply_window_layout(&mut self, show: bool) {
        let monitor = self.monitor;
        let width = self.geometry.window.width.ceil().max(1.0) as u32;
        let height = self.geometry.window.height.ceil().max(1.0) as u32;
        let margin = self.config.appearance.edge_margin * self.monitor.dpi_scale;
        let offset = self.config.monitor.offset * self.monitor.dpi_scale;
        let (x, y) = place_dock(monitor.work, width, height, margin, offset);
        tracing::debug!(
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
        if self.window_visible && self.native_glass {
            self.apply_dock_layer();
        }
        self.icons.set_capacity(self.config.items.len().max(16));
        let needed_icon_size = Self::desired_icon_size(&self.metrics);
        if needed_icon_size > self.requested_icon_size {
            self.requested_icon_size = needed_icon_size;
            self.advance_icon_generation();
        }
        self.request_viewport_icons();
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

    // Build offscreen. An existing backdrop stays attached until the new
    // frame (native glass or painted fallback) and its input region are ready.
    pub(super) fn ensure_native_glass(&mut self) {
        if !self.native_glass
            && !self.glass_failed
            && !self.glass_retry_timer
            && self
                .config
                .appearance
                .background_style
                .uses_native_backdrop()
        {
            self.rebuild_glass(false);
        }
    }

    /// Immediately hides and discards a misbehaving glass backdrop, repainting
    /// the translucent fallback and scheduling a bounded recovery attempt.
    pub(super) fn degrade_glass_to_fallback(&mut self, reason: &'static str) {
        let snapshot = inspect_dock_stack(self.hwnd, self.glass.as_ref().map(GlassBackdrop::hwnd));
        tracing::warn!(
            reason,
            ?snapshot,
            retry = self.glass_retry_index,
            "degrading native glass to painted fallback backdrop"
        );
        if let Some(glass) = self.glass.take() {
            glass.set_visible(false);
        }
        self.native_glass = false;
        self.glass_z_sync_queued = false;
        self.glass_z_repair_streak = 0;
        if self.window_visible {
            if !self.stage_frame() {
                self.animate_background();
            }
            self.apply_dock_stack(false, false);
        }
        self.schedule_glass_retry();
    }

    pub(super) fn rebuild_glass(&mut self, invalidate: bool) {
        let spec = self.glass_spec();
        let old = if invalidate || self.glass.as_ref().is_some_and(|g| !g.is_valid()) {
            self.glass.take()
        } else {
            None
        };
        if self.glass.is_none() {
            self.glass = GlassBackdrop::create_hidden_for_dock(self.hwnd, spec)
                .filter(GlassBackdrop::is_valid);
        }
        self.native_glass = self.glass.is_some();
        if self.native_glass {
            self.update_native_glass();
            if let Some(glass) = &self.glass {
                glass.flush();
            }
        }
        let mut stack_ok = true;
        if self.window_visible && (self.native_glass || old.is_some()) {
            if self.stage_frame() {
                let placed = self.apply_dock_stack_excluding(
                    true,
                    self.native_glass,
                    old.as_ref().map(GlassBackdrop::hwnd),
                );
                if placed == StackPlacementResult::DockShowFailed {
                    self.defer_reveal();
                    return;
                }
                if self.native_glass && placed == StackPlacementResult::GlassOrderFailed {
                    stack_ok = false;
                }
            } else {
                // Keep the previous valid backdrop attached when the new frame
                // cannot be staged; otherwise fall back to painted translucency.
                self.glass = old;
                self.native_glass = self.glass.as_ref().is_some_and(GlassBackdrop::is_valid);
                if !self.native_glass {
                    self.schedule_glass_retry();
                } else {
                    self.animate_background();
                }
                tracing::warn!(
                    invalidate,
                    native = self.native_glass,
                    retry = self.glass_retry_index,
                    "glass backdrop staging failed"
                );
                return;
            }
        }
        if self.native_glass && stack_ok {
            self.reset_glass_retry();
        } else if !stack_ok {
            self.degrade_glass_to_fallback("rebuild_z_order_failed");
        } else {
            self.schedule_glass_retry();
        }
        tracing::info!(
            invalidate,
            native = self.native_glass,
            stack_ok,
            retry = self.glass_retry_index,
            "glass backdrop prepared"
        );
    }

    pub(super) fn schedule_glass_retry(&mut self) {
        if self.shutdown_done
            || !self.persist
            || self.glass_retry_timer
            || self.native_glass
            || !self
                .config
                .appearance
                .background_style
                .uses_native_backdrop()
        {
            return;
        }
        let Some(delay) = glass_retry_delay(self.glass_retry_index) else {
            self.glass_failed = true;
            tracing::warn!(
                "glass backdrop retries exhausted; waiting for Explorer/DWM event or style change"
            );
            return;
        };
        let created = unsafe { SetTimer(Some(self.hwnd), TIMER_GLASS_RETRY, delay, None) };
        if created == 0 {
            self.glass_failed = true;
            tracing::warn!(delay, "could not schedule glass backdrop retry");
            return;
        }
        self.glass_retry_timer = true;
    }

    pub(super) fn reset_glass_retry(&mut self) {
        if self.glass_retry_timer {
            self.kill_timer(TIMER_GLASS_RETRY);
        }
        self.glass_retry_timer = false;
        self.glass_retry_index = 0;
    }

    pub(super) fn on_glass_retry(&mut self) {
        self.kill_timer(TIMER_GLASS_RETRY);
        self.glass_retry_timer = false;
        if self.shutdown_done
            || !self.window_visible
            || self.native_glass
            || !self
                .config
                .appearance
                .background_style
                .uses_native_backdrop()
        {
            self.reset_glass_retry();
            return;
        }
        self.glass_retry_index += 1;
        self.ensure_native_glass();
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
        self.reset_glass_retry();
        if !self
            .config
            .appearance
            .background_style
            .uses_native_backdrop()
        {
            self.native_glass = false;
            self.glass_failed = false;
            // Paint the replacement translucent backdrop before hiding and
            // dropping the native glass HWND so the transition has no blank frame.
            if self.window_visible {
                let _ = self.stage_frame();
            }
            if let Some(glass) = self.glass.take() {
                glass.set_visible(false);
            }
            return;
        }
        self.glass_failed = false;
        if self.window_visible {
            self.ensure_native_glass();
        }
    }

    fn update_motion_layout(&mut self, dt: f32) -> (MotionSnapshot, FrameLayout) {
        let now = self.now();
        let start = self.viewport_offset.min(self.config.items.len());
        let end = start
            .saturating_add(self.visible_item_count)
            .min(self.config.items.len());
        let snapshot = self.motion.update_reusing(
            now,
            dt,
            &self.config.items[start..end],
            &self.geometry,
            &self.metrics,
            &self.state.running,
            std::mem::take(&mut self.snapshot),
        );
        let layout = FrameLayout::compute_reusing(
            &self.geometry,
            &self.metrics,
            &snapshot.layout_scales,
            std::mem::take(&mut self.layout_buffer),
        );
        (snapshot, layout)
    }

    fn drag_visual(&self) -> Option<DragVisual> {
        let drag = self.state.drag.as_ref()?;
        if !drag.active {
            return None;
        }
        Some(DragVisual {
            index: drag.from,
            cursor: drag.cursor,
            grab_dx: drag.grab_dx,
            insertion_x: self.drag_insertion_x,
            active: true,
            removing: drag.removing,
        })
    }

    fn prepare_frame(&mut self, snapshot: &MotionSnapshot, layout: &FrameLayout) -> DockFrame {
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
            item_offset: self.viewport_offset.min(self.config.items.len()),
            error: self.error_message.as_deref(),
            error_progress: self.error_spring.value(),
            drag,
        };
        let mut frame = self.renderer.prepare_frame(&scene);
        frame.clip_bottom = self.current_clip_bottom();
        frame
    }

    /// This path is used only for a new HWND or a change of material.
    /// Do not expose a blank or unclickable window on a partial submission.
    pub(super) fn stage_frame(&mut self) -> bool {
        let start = Instant::now();
        let (snapshot, layout) = self.update_motion_layout(0.0);
        let result = self.present(&snapshot, layout, true);
        self.snapshot = snapshot;
        let ready = result == Submission::Presented;
        if ready
            && self.native_glass
            && let Some(glass) = &self.glass
        {
            glass.flush();
        }
        if !self.window_visible && (self.startup.diagnosing() || !self.startup.displayed || !ready)
        {
            tracing::info!(
                ?result,
                gpu = self.presenter.gpu_active(),
                glass = self.native_glass,
                elapsed_ms = start.elapsed().as_millis(),
                "first frame before reveal"
            );
        }
        if ready {
            self.sync_launch_wait_timer(self.snapshot.next_deadline_s, self.snapshot.active);
            if self.snapshot.active {
                self.frames.start();
            }
        }
        ready
    }

    fn present(
        &mut self,
        snapshot: &MotionSnapshot,
        layout: FrameLayout,
        staging: bool,
    ) -> Submission {
        let gpu = self.config.appearance.gpu_acceleration;
        if !staging && !self.presenter.try_prepare_gpu_slot(gpu) {
            self.layout_buffer = layout.icons;
            self.present_menu();
            return Submission::Busy;
        }
        let mut frame = self.prepare_frame(snapshot, &layout);
        let mut result = if staging {
            self.presenter.present_before_show(
                &mut self.renderer,
                &frame,
                &self.hit_shapes,
                gpu,
                self.monitor.refresh_hz,
            )
        } else {
            self.presenter
                .present(&mut self.renderer, &frame, &self.hit_shapes, gpu)
        };
        if result == Submission::Presented {
            if self.apply_input_region(&frame) {
                std::mem::swap(&mut self.hit_shapes, &mut frame.hit_shapes);
            } else {
                self.presenter.invalidate_input_mask();
                result = Submission::Failed;
            }
        }
        self.layout_buffer = if result == Submission::Presented {
            std::mem::replace(&mut self.layout, layout).icons
        } else {
            layout.icons
        };
        self.renderer.recycle_frame(frame);
        self.present_menu();
        result
    }

    /// Clips the window to what the frame actually paints.
    ///
    /// The layered window reserves hundreds of pixels of slack around the
    /// capsule for magnified icons and tooltips. A click landing in that slack
    /// reaches the dock window instead of the window underneath, and neither
    /// the layered mask nor `HTTRANSPARENT` forwards it to another process.
    fn apply_input_region(&mut self, frame: &DockFrame) -> bool {
        let Some(bounds) = self.presenter.presented_bounds(frame) else {
            return self.set_input_region(RECT::default());
        };
        let clip_bottom = frame
            .clip_bottom
            .unwrap_or(frame.height as f32)
            .floor()
            .max(0.0);
        let rect = RECT {
            left: bounds.left().floor().max(0.0) as i32,
            top: bounds.top().floor().max(0.0) as i32,
            right: bounds.right().ceil().min(frame.width as f32) as i32,
            bottom: bounds
                .bottom()
                .ceil()
                .min(clip_bottom)
                .min(frame.height as f32) as i32,
        };
        // A fully clipped reveal starts with an empty region. Inverting
        // top/bottom here would give the invisible window a clickable strip.
        self.set_input_region(if rect.top >= rect.bottom || rect.left >= rect.right {
            RECT::default()
        } else {
            rect
        })
    }

    fn set_input_region(&mut self, rect: RECT) -> bool {
        let next = [rect.left, rect.top, rect.right, rect.bottom];
        if self.input_region == Some(next) {
            return true;
        }
        if set_window_input_region(self.hwnd, rect) {
            self.input_region = Some(next);
            return true;
        }
        false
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
        if !self.window_visible {
            self.stop_hidden_frame();
            return;
        }
        let prev_tooltip = self.state.tooltip.index;
        let prev_error = self.error_message.is_some();
        let prev_reveal = self.reveal_spring.value();
        let delta = self.frames.begin_frame(Instant::now());
        let tooltip_out = self.tooltip_spring.step_outcome(delta);
        let error_out = self.error_spring.step_outcome(delta);
        let menu_out = self.menu_spring.step_outcome(delta);
        let reveal_out = self.reveal_spring.step_outcome(delta);
        let menu_only_frame = !self.dock_dirty
            && !self.dock_motion_active
            && !tooltip_out.changed
            && !tooltip_out.active
            && !error_out.changed
            && !error_out.active
            && !reveal_out.changed
            && !reveal_out.active
            && (menu_out.changed || menu_out.active || self.menu.is_some());
        if menu_only_frame {
            self.finish_menu_if_closed();
            self.present_menu();
            if let Some(stats) = &mut self.frame_stats {
                stats.record(FrameOutcome::MenuOnly);
            }
            if menu_out.active {
                self.frames.continue_frames();
            } else {
                self.stop_frames();
            }
            return;
        }
        let (snapshot, layout) = self.update_motion_layout(delta);
        self.dock_motion_active = snapshot.active;
        self.sync_launch_wait_timer(snapshot.next_deadline_s, snapshot.active);
        let reveal_changed =
            reveal_out.changed || (prev_reveal - self.reveal_spring.value()).abs() > f32::EPSILON;
        if reveal_changed && self.window_visible {
            self.apply_window_slide_position();
        }
        let clipped_away = self
            .current_clip_bottom()
            .is_some_and(|bottom| bottom <= self.geometry.dock_base.top());
        if !self.dock_hidden
            && self.reveal_spring.spring.target <= 0.0
            && (self.reveal_spring.value() <= 0.02 || clipped_away)
        {
            self.reveal_spring.settle();
            self.layout_buffer = layout.icons;
            self.snapshot = snapshot;
            self.finish_hide();
            return;
        }
        let animating = snapshot.active
            || tooltip_out.active
            || error_out.active
            || menu_out.active
            || (reveal_out.active && !self.dock_hidden);

        if self.tooltip_spring.value() <= 0.01 && self.state.hovered.is_none() {
            self.state.tooltip.index = None;
        }
        if self.error_spring.value() <= 0.01 && self.error_spring.spring.target <= 0.0 {
            self.error_message = None;
        }
        self.finish_menu_if_closed();

        let dock_changed = std::mem::take(&mut self.dock_dirty)
            || snapshot.changed
            || snapshot.active
            || tooltip_out.changed
            || error_out.changed
            || reveal_out.changed
            || self.state.tooltip.index != prev_tooltip
            || self.error_message.is_some() != prev_error;
        let outcome = if dock_changed {
            FrameOutcome::Dock(self.present(&snapshot, layout, false))
        } else {
            self.layout_buffer = layout.icons;
            self.present_menu();
            FrameOutcome::MenuOnly
        };
        self.snapshot = snapshot;
        if let Some(stats) = &mut self.frame_stats {
            stats.record(outcome);
        }
        match outcome {
            FrameOutcome::Dock(Submission::Busy) => {
                self.dock_dirty = true;
                self.gpu_busy_streak = self.gpu_busy_streak.saturating_add(1);
                match gpu_busy_action(self.gpu_busy_streak) {
                    GpuBusyAction::RetryNextFrame => {
                        self.frames.continue_frames();
                    }
                    GpuBusyAction::CheckDeviceAndBackoffMs(ms) => {
                        if self.presenter.recover_on_paint() {
                            self.clear_gpu_busy_backoff();
                            self.frames.continue_frames();
                        } else {
                            self.schedule_gpu_retry(ms);
                        }
                    }
                    GpuBusyAction::BackoffMs(ms) => {
                        self.schedule_gpu_retry(ms);
                    }
                    GpuBusyAction::FallbackCpu => {
                        self.presenter
                            .force_cpu_fallback("GPU remained busy across consecutive retries");
                        self.clear_gpu_busy_backoff();
                        self.frames.continue_frames();
                    }
                }
            }
            FrameOutcome::Dock(Submission::Presented | Submission::Failed) => {
                self.clear_gpu_busy_backoff();
                if animating {
                    self.frames.continue_frames();
                } else {
                    self.stop_frames();
                }
            }
            _ => {
                if animating {
                    self.frames.continue_frames();
                } else {
                    self.stop_frames();
                }
            }
        }
    }

    fn finish_menu_if_closed(&mut self) {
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
    }

    fn sync_launch_wait_timer(&mut self, deadline_s: Option<f32>, continuous_active: bool) {
        if continuous_active {
            if self.launch_wait_timer {
                self.kill_timer(TIMER_LAUNCH_WAIT);
                self.launch_wait_timer = false;
            }
            return;
        }
        if let Some(secs) = deadline_s {
            let ms = (secs * 1000.0).ceil().clamp(16.0, 15_000.0) as u32;
            let created = unsafe { SetTimer(Some(self.hwnd), TIMER_LAUNCH_WAIT, ms, None) };
            self.launch_wait_timer = created != 0;
        } else if self.launch_wait_timer {
            self.kill_timer(TIMER_LAUNCH_WAIT);
            self.launch_wait_timer = false;
        }
    }

    fn schedule_gpu_retry(&mut self, delay_ms: u32) {
        self.frames.stop();
        let created = unsafe { SetTimer(Some(self.hwnd), TIMER_GPU_RETRY, delay_ms.max(1), None) };
        self.gpu_retry_timer = created != 0;
        if created == 0 {
            self.presenter
                .force_cpu_fallback("GPU retry timer unavailable");
            self.clear_gpu_busy_backoff();
            self.frames.continue_frames();
        }
    }

    fn clear_gpu_busy_backoff(&mut self) {
        self.gpu_busy_streak = 0;
        if self.gpu_retry_timer {
            self.kill_timer(TIMER_GPU_RETRY);
            self.gpu_retry_timer = false;
        }
    }

    fn stop_hidden_frame(&mut self) {
        if let Some(stats) = &mut self.frame_stats {
            stats.record(FrameOutcome::Hidden);
        }
        self.stop_frames();
    }

    pub(super) fn stop_frames(&mut self) {
        self.frames.stop();
        self.arm_idle_trim_timers();
        if let Some(stats) = &mut self.frame_stats {
            stats.finish(self.presenter.gpu_active());
        }
    }

    pub(super) fn arm_idle_trim_timers(&mut self) {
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
        if (self.dock_hidden || !self.window_visible) && !self.long_hidden_trim_timer {
            let created = unsafe {
                SetTimer(
                    Some(self.hwnd),
                    TIMER_LONG_HIDDEN_TRIM,
                    LONG_HIDDEN_TRIM_DELAY_MS,
                    None,
                )
            };
            self.long_hidden_trim_timer = created != 0;
        }
    }

    fn trim_working_set_if_allowed(&mut self) {
        let pressure = memory_load_percent().is_some_and(|pct| pct >= 80);
        if !(self.dock_hidden || !self.window_visible || pressure) {
            return;
        }
        if self
            .last_working_set_trim
            .is_some_and(|last| last.elapsed() < std::time::Duration::from_secs(60))
        {
            return;
        }
        trim_working_set();
        self.last_working_set_trim = Some(Instant::now());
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
        if self.long_hidden_trim_timer {
            self.kill_timer(TIMER_LONG_HIDDEN_TRIM);
            self.long_hidden_trim_timer = false;
        }
    }

    pub(super) fn animate(&mut self) {
        self.dock_dirty = true;
        if !self.window_visible {
            return;
        }
        self.cancel_idle_trim();
        self.frames.start();
    }

    /// Triggers a single static dock repaint for background state updates
    /// without resetting an already-armed idle trim countdown.
    pub(super) fn animate_background(&mut self) {
        self.dock_dirty = true;
        if self.window_visible
            && !self.dock_hidden
            && !(self.fullscreen_active && self.config.behavior.yield_to_fullscreen)
        {
            self.frames.start();
        }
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
            TIMER_GLASS_RETRY,
            TIMER_STARTUP,
            TIMER_RECYCLE_POLL,
            TIMER_LAUNCH_WAIT,
            TIMER_GPU_RETRY,
            TIMER_LONG_HIDDEN_TRIM,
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
        self.long_hidden_trim_timer = false;
        self.auto_hide_timer = false;
        self.edge_poll_timer = false;
        self.display_sync_timer = false;
        self.glass_retry_timer = false;
        self.recycle_poll_timer = false;
        self.launch_wait_timer = false;
        self.gpu_retry_timer = false;
        self.gpu_busy_streak = 0;
        self.dock_motion_active = false;
        self.edge_dwell_since = None;
        self.tray_retry_index = 0;
        self.glass_retry_index = 0;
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
            if !self.reveal_window() {
                return;
            }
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
        self.reveal_spring.set_target(0.0);
        self.reveal_spring.settle();
        self.dock_hidden = true;
        self.window_visible = false;
        self.mouse_tracked = false;
        if self.state.drag.take().is_some() || self.state.pressed.is_some() {
            release_mouse();
        }
        self.motion.clear_interactions();
        if self.startup.allow_diag_log() {
            tracing::info!(hidden = true, "Dock visibility changed");
        }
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
        self.reset_glass_retry();
        self.clear_gpu_busy_backoff();
        self.dock_motion_active = false;
        self.native_glass = false;
        hide_dock_and_glass(self.hwnd, self.glass.as_ref().map(GlassBackdrop::hwnd));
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
        self.stop_hidden_frame();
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
            TIMER_SAVE => self.save_async(),
            TIMER_ERROR => {
                self.kill_timer(TIMER_ERROR);
                self.error_timer = false;
                self.error_spring.set_target(0.0);
                if self.window_visible {
                    self.animate();
                } else {
                    self.error_spring.settle();
                    self.error_message = None;
                }
            }
            TIMER_MENU => self.on_menu_timer(),
            TIMER_RUNNING => {
                self.kill_timer(TIMER_RUNNING);
                self.running_timer = false;
                self.refresh_running();
                self.flush_display_events();
            }
            TIMER_DISPLAY_SYNC => self.flush_display_events(),
            TIMER_RECYCLE_POLL => {
                self.poll_recycle_bin();
            }
            TIMER_STARTUP => self.on_startup_tick(),
            TIMER_TRAY_RETRY => self.on_tray_retry(),
            TIMER_GLASS_RETRY => self.on_glass_retry(),
            TIMER_LAUNCH_WAIT => {
                self.kill_timer(TIMER_LAUNCH_WAIT);
                self.launch_wait_timer = false;
                self.animate_background();
            }
            TIMER_GPU_RETRY => {
                self.kill_timer(TIMER_GPU_RETRY);
                self.gpu_retry_timer = false;
                self.dock_dirty = true;
                if self.window_visible {
                    self.frames.start();
                }
            }
            TIMER_CACHE_TRIM => {
                self.kill_timer(TIMER_CACHE_TRIM);
                self.cache_trim_timer = false;
                if !self.frames.active() && !self.state.menu_open {
                    self.downgrade_icons();
                    if let Some(pool) = &mut self.menu_pool {
                        pool.release_bitmap();
                    }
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
                    self.layout_buffer = Vec::new();
                    self.snapshot = Default::default();
                    self.menu_pool = None;
                    if self.tray_menu.as_ref().is_some_and(|menu| !menu.visible) {
                        self.tray_menu = None;
                    }
                    if !self.settings.has_live_child() {
                        self.working_set_buf = Vec::new();
                    }
                    self.renderer.trim_caches();
                    self.presenter.trim_idle(if self.window_visible {
                        IdleTrimMode::Visible
                    } else {
                        IdleTrimMode::HiddenWarm
                    });
                    self.trim_working_set_if_allowed();
                }
            }
            TIMER_LONG_HIDDEN_TRIM => {
                self.kill_timer(TIMER_LONG_HIDDEN_TRIM);
                self.long_hidden_trim_timer = false;
                if (self.dock_hidden || !self.window_visible)
                    && !self.frames.active()
                    && !self.state.menu_open
                {
                    self.icons_suspended = true;
                    self.advance_icon_generation();
                    self.icons.clear();
                    if !self.settings.has_live_child() && !self.uses_custom_dock_fonts() {
                        self.font_catalog = Vec::new();
                        self.font_catalog_loaded = false;
                    }
                    self.renderer.trim_caches();
                    self.presenter.trim_idle(IdleTrimMode::LongHidden);
                    self.trim_working_set_if_allowed();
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

    pub(crate) fn on_icons_ready(&mut self) {
        let Some(service) = self.icon_service.get() else {
            return;
        };
        let results = service.drain();
        if results.is_empty() {
            return;
        }
        let by_id = (results.len() > 4).then(|| {
            self.config
                .items
                .iter()
                .map(|item| (item.id, item))
                .collect::<std::collections::HashMap<_, _>>()
        });
        let mut changed = false;
        for result in results {
            if result.generation != self.icon_generation {
                continue;
            }
            let item = match &by_id {
                Some(items) => items.get(&result.item_id).copied(),
                None => self
                    .config
                    .items
                    .iter()
                    .find(|item| item.id == result.item_id),
            };
            let Some(item) = item else { continue };
            if let Some(image) = result.image {
                if let Some(pixmap) = icon_to_pixmap(image) {
                    let source_key = item_icon_source_key(item);
                    self.icons.insert_requested(
                        result.item_id,
                        source_key.as_deref(),
                        self.requested_icon_size,
                        pixmap,
                    );
                    changed = true;
                }
            } else if let Some(error) = result.error {
                tracing::debug!(item = result.item_id, %error, "icon unavailable");
            }
        }
        if let Some(slot) = self.next_icon_slot.take() {
            self.fill_icon_requests(Some(slot));
        }
        if changed {
            self.presenter.prune_dead_textures();
            self.animate_background();
        }
    }

    /// Retain the current viewport and its scroll margin when idle. Keep the
    /// old pixels until a smaller asynchronous replacement succeeds.
    fn downgrade_icons(&mut self) {
        if self.items_overflow() && !self.icons.is_empty() {
            let keep = viewport_items(
                &self.config.items,
                self.viewport_offset,
                self.visible_item_count,
            )
            .map(|item| item.id)
            .collect();
            self.icons.trim_to_ids(&keep);
            self.presenter.prune_dead_textures();
        }
        let size = Self::desired_icon_size(&self.metrics);
        if size >= self.requested_icon_size {
            return;
        }
        self.requested_icon_size = size;
        self.advance_icon_generation();
        self.request_viewport_icons();
    }

    pub(super) fn desired_icon_size(metrics: &Metrics) -> u32 {
        let raw = (metrics.icon * metrics.max_factor).ceil() as u32;
        if raw <= 64 {
            64
        } else if raw <= 96 {
            96
        } else if raw <= 128 {
            128
        } else if raw <= 160 {
            160
        } else if raw <= 192 {
            192
        } else {
            256
        }
    }

    pub(super) fn advance_icon_generation(&mut self) {
        self.icon_generation = self.icon_generation.wrapping_add(1);
        self.next_icon_slot = None;
        if let Some(service) = self.icon_service.get() {
            service.set_generation(self.icon_generation);
        }
    }

    pub(super) fn request_viewport_icons(&mut self) {
        self.fill_icon_requests(None);
    }

    fn fill_icon_requests(&mut self, resume: Option<usize>) {
        if self.icons_suspended {
            return;
        }
        let mut requests = missing_icons(
            &self.config.items,
            self.viewport_offset,
            self.visible_item_count,
            &self.icons,
            self.requested_icon_size,
            resume.unwrap_or(0),
        )
        .peekable();
        // Avoid starting a worker for a Dock with only built-in widgets.
        // An existing worker still needs to drop obsolete prefetch requests.
        let service = if requests.peek().is_some() {
            Some(self.icon_service())
        } else {
            self.icon_service.get()
        };
        if let Some(service) = service {
            service.fill_viewport(
                &mut requests.by_ref().map(|(_, id, paths)| (id, paths)),
                self.requested_icon_size,
                resume.is_none(),
            );
        }
        // Huge displays can fit more items than the bounded request queue.
        self.next_icon_slot = requests.next().map(|(slot, _, _)| slot);
    }

    /// Re-extract stateful Shell icons even when the disk cache is warm.
    pub(super) fn refresh_icon(&self, id: u32) {
        if self.icons_suspended {
            return;
        }
        if let Some(item) = self.config.items.iter().find(|item| item.id == id) {
            let paths = item_icon_paths(item);
            if !paths.is_empty() {
                self.icon_service().request_fresh(
                    id,
                    paths,
                    self.requested_icon_size,
                    self.icon_generation,
                );
            }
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
            && !self.glass_retry_timer
            && !self.auto_hide_timer
            && !self.edge_poll_timer
            && !self.display_sync_timer
            && !self.launch_wait_timer
            && !self.gpu_retry_timer
            && !self.long_hidden_trim_timer
            && !self.state.menu_open;
        let gpu_requested = self.config.appearance.gpu_acceleration;
        let mut submitted = self.presenter.present_before_show(
            &mut self.renderer,
            &frame,
            &self.hit_shapes,
            gpu_requested,
            self.monitor.refresh_hz,
        );
        let region_ready = submitted == Submission::Presented && self.apply_input_region(&frame);
        // The injected present fault only fires once a frame was already submitted, so
        // without a second submission the fault hook is unreachable from this gate.
        #[cfg(debug_assertions)]
        if submitted == Submission::Presented
            && std::env::var("GLIDE_DOCK_GPU_TEST_FAULT").is_ok_and(|fault| fault == "present")
        {
            submitted =
                self.presenter
                    .present(&mut self.renderer, &frame, &self.hit_shapes, gpu_requested);
        }
        let ok = timers_idle
            && region_ready
            && submitted == Submission::Presented
            && !snapshot.active
            && pixmap.width() > 0
            && pixmap.height() > 0
            && pixmap.pixels().iter().any(|pixel| pixel.alpha() > 0)
            && layout.icons.len() == self.visible_item_count;
        let resources = super::diagnostics::process_resource_metrics();
        tracing::info!(
            items = self.config.items.len(),
            width = pixmap.width(),
            height = pixmap.height(),
            dpi = self.monitor.dpi_scale,
            gpu = self.presenter.gpu_active(),
            ?submitted,
            private_ws_kib = resources.private_ws_kib,
            private_commit_kib = resources.private_commit_kib,
            working_set_kib = resources.working_set_kib,
            gdi_handles = resources.gdi_handles,
            user_handles = resources.user_handles,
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

// Prioritize the pixels needed for the current frame, then prefetch nearby
// items. Each index appears exactly once, including at either scroll limit.
fn viewport_items(
    items: &[DockItem],
    offset: usize,
    visible: usize,
) -> impl Iterator<Item = &DockItem> {
    const MARGIN: usize = 8;
    let start = offset.min(items.len());
    let end = start.saturating_add(visible).min(items.len());
    items[start..end]
        .iter()
        .chain(items[start.saturating_sub(MARGIN)..start].iter().rev())
        .chain(items[end..end.saturating_add(MARGIN).min(items.len())].iter())
}

fn missing_icons<'a>(
    items: &'a [DockItem],
    offset: usize,
    visible: usize,
    icons: &'a IconMap,
    size: u32,
    start_slot: usize,
) -> impl Iterator<Item = (usize, u32, Vec<String>)> + 'a {
    viewport_items(items, offset, visible)
        .enumerate()
        .skip(start_slot)
        .filter_map(move |(slot, item)| {
            if icons.has_size(item.id, size) {
                return None;
            }
            let paths = item_icon_paths(item);
            (!paths.is_empty()).then_some((slot, item.id, paths))
        })
}

fn item_icon_source_key(item: &DockItem) -> Option<String> {
    if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
        return None;
    }
    if item.launch_type == LaunchType::PackagedApp {
        let aumid = item.target_path.trim();
        (!aumid.is_empty()).then(|| format!("shell:AppsFolder\\{aumid}"))
    } else if let Some(location) = &item.icon_location
        && !location.trim().is_empty()
    {
        Some(location.clone())
    } else {
        let target = item.target_path.trim();
        (!target.is_empty()).then(|| target.to_string())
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
        if let Some(location) = &item.icon_location
            && !location.trim().is_empty()
        {
            paths.push(location.clone());
        }
        if !item.target_path.trim().is_empty() {
            paths.push(item.target_path.clone());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::{DockApp, GpuBusyAction, IconMap, gpu_busy_action, missing_icons};
    use dock_core::layout::Metrics;
    use dock_core::models::{Appearance, Behavior, DockItem, MotionConfig};
    use tiny_skia::Pixmap;

    #[test]
    fn viewport_prioritizes_visible_items_and_only_loads_new_icons_after_scrolling() {
        let items: Vec<_> = (1..=100)
            .map(|id| DockItem::application(id, "App", format!("app{id}.exe")))
            .collect();
        let mut icons = IconMap::new();
        icons.set_capacity(items.len());
        let ids = |icons: &IconMap, offset, size| {
            missing_icons(&items, offset, 40, icons, size, 0)
                .map(|(_, id, _)| id)
                .collect::<Vec<_>>()
        };
        let initial = ids(&icons, 20, 96);
        assert_eq!(initial.len(), 56);
        assert_eq!(&initial[..40], &(21..=60).collect::<Vec<_>>());
        for id in initial {
            // Shell may have returned a smaller real bitmap.
            icons.insert_requested(id, None, 96, Pixmap::new(16, 16).unwrap());
        }
        assert!(ids(&icons, 20, 96).is_empty());
        assert_eq!(ids(&icons, 23, 96), [69, 70, 71]);
        assert_eq!(ids(&icons, 23, 128).len(), 56);
        assert_eq!(ids(&icons, 0, 128).len(), 48);
        assert_eq!(ids(&icons, 60, 128).len(), 48);
    }

    #[test]
    fn idle_trim_after_scrolling_keeps_the_viewport_and_its_prefetch_margin() {
        crate::app::with_test_dock(200, |app| {
            // Simulate having visited every item with distinct, unshared icons.
            const BYTES_PER_ICON: usize = 64 * 64 * 4;
            for item in &app.config.items {
                app.icons.insert(item.id, Pixmap::new(64, 64).unwrap());
            }
            assert_eq!(app.icons.byte_size(), 200 * BYTES_PER_ICON);
            app.viewport_offset = 20;
            app.visible_item_count = 40;
            app.on_timer(super::TIMER_CACHE_TRIM);
            assert_eq!(app.icons.byte_size(), 56 * BYTES_PER_ICON);
            for item in &app.config.items {
                assert_eq!(
                    app.icons.has_size(item.id, 64),
                    (13..=68).contains(&item.id)
                );
            }
            app.on_timer(super::TIMER_LONG_HIDDEN_TRIM);
            assert_eq!(app.icons.byte_size(), 0);
        });
    }

    #[test]
    fn long_hidden_trim_cancels_work_until_reveal() {
        crate::app::with_test_dock(1, |app| {
            assert!(app.icon_service.get().is_none());
            app.icons.insert(1, Pixmap::new(32, 32).unwrap());
            let generation = app.icon_generation;
            app.on_timer(super::TIMER_LONG_HIDDEN_TRIM);
            assert!(app.icons.is_empty() && app.icons_suspended);
            assert_ne!(generation, app.icon_generation);
            app.config.items[0] = DockItem::application(1, "App", "test.exe");
            app.request_viewport_icons();
            assert!(app.icon_service.get().is_none());
            assert!(app.reveal_window());
            assert!(!app.icons_suspended && app.icon_service.get().is_some());
        });
    }

    #[test]
    fn gpu_busy_backoff_progresses_and_caps_with_cpu_fallback() {
        assert_eq!(gpu_busy_action(1), GpuBusyAction::RetryNextFrame);
        assert_eq!(gpu_busy_action(3), GpuBusyAction::RetryNextFrame);
        assert_eq!(
            gpu_busy_action(4),
            GpuBusyAction::CheckDeviceAndBackoffMs(16)
        );
        assert_eq!(gpu_busy_action(5), GpuBusyAction::BackoffMs(33));
        assert_eq!(gpu_busy_action(6), GpuBusyAction::BackoffMs(66));
        assert_eq!(gpu_busy_action(7), GpuBusyAction::BackoffMs(120));
        assert_eq!(gpu_busy_action(8), GpuBusyAction::FallbackCpu);
        assert_eq!(gpu_busy_action(50), GpuBusyAction::FallbackCpu);
    }

    #[test]
    fn desired_icon_size_uses_fine_grained_buckets() {
        for (icon_size, dpi, expected) in [
            (40.0, 1.0, 64),
            (48.0, 1.25, 96),
            (48.0, 2.0, 160),
            (64.0, 2.0, 192),
            (96.0, 2.0, 256),
        ] {
            let appearance = Appearance {
                icon_size,
                ..Appearance::default()
            };
            let metrics = Metrics::new(
                &appearance,
                &Behavior::default(),
                &MotionConfig::default(),
                dpi,
            );
            assert_eq!(
                DockApp::desired_icon_size(&metrics),
                expected,
                "icon={icon_size} dpi={dpi}"
            );
        }
    }
}
