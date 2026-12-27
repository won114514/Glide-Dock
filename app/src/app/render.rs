//! Display layout, glass backdrop sync, frame loop, timers, and icon loading.

use std::sync::Arc;
use std::time::Instant;

use dock_core::MotionSnapshot;
use dock_core::layout::{DockGeometry, FrameLayout, Metrics};
use dock_core::models::{BackgroundStyle, DockConfig, DockItem, ItemKind, LaunchType};
use dock_core::theme::ResolvedTheme;
use dock_platform_windows::{
    DockZPlacement, GlassBackdrop, GlassSpec, MonitorMetrics, StackPlacementResult,
    WallpaperRequest, WallpaperResult, cursor_position, foreground_window, hide_dock_and_glass,
    inspect_dock_stack, memory_load_percent, metrics_for_window, move_dock_and_glass, place_dock,
    restore_foreground_window, set_bounds, set_window_input_region, trim_working_set,
};
use dock_render::icons::IconMap;
use dock_render::{DockFrame, DockScene, DragVisual};
use windows::Win32::Foundation::{HANDLE, RECT};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    CACHE_TRIM_DELAY_MS, CachedLiquidWallpaper, DockApp, EDGE_POLL_MS, EDGE_WAKE_GRACE_SECS,
    ERROR_LIFETIME_MS, IDLE_TRIM_DELAY_MS, LONG_HIDDEN_TRIM_DELAY_MS, TIMER_AUTO_HIDE,
    TIMER_CACHE_TRIM, TIMER_DISPLAY_SYNC, TIMER_EDGE_POLL, TIMER_ERROR, TIMER_GLASS_RETRY,
    TIMER_GPU_RETRY, TIMER_IDLE_TRIM, TIMER_LAUNCH_WAIT, TIMER_LENS_SYNC, TIMER_LONG_HIDDEN_TRIM,
    TIMER_MENU, TIMER_RECYCLE_POLL, TIMER_RUNNING, TIMER_SAVE, TIMER_SNAP_WATCH, TIMER_STARTUP,
    TIMER_TOOLTIP, TIMER_TRAY_RETRY, TOOLTIP_DELAY_MS, icon_to_pixmap, palette_for, resolve_theme,
};

pub(super) const GLASS_RETRY_DELAYS_MS: [u32; 5] = [1_000, 2_000, 4_000, 8_000, 15_000];

fn failure_retry_ms(streak: u8) -> Option<u32> {
    [16, 33, 66, 120]
        .get(usize::from(streak.checked_sub(1)?))
        .copied()
}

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

mod display;
mod glass;
mod icons;
mod idle;
mod submission;
mod visibility;
pub(super) use icons::resolve_item_icon_override;
impl DockApp {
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

    fn request_frames(&mut self) {
        if !self.gpu_retry_timer {
            self.frames.start();
        }
    }

    fn on_frame_inner(&mut self) {
        if self.gpu_retry_timer {
            self.frames.stop();
            return;
        }
        if let Some(stats) = &mut self.frame_stats {
            stats.begin_frame(self.monitor.refresh_hz);
        }
        if !self.window_visible {
            self.stop_hidden_frame();
            return;
        }
        let flushed_mouse = self.flush_pending_mouse_move();
        let prev_tooltip = self.state.tooltip.index;
        let prev_error = self.error_message.is_some();
        let instant = Instant::now();
        let now = instant.duration_since(self.animation_epoch).as_secs_f64();
        let delta = self.frames.begin_frame(instant);
        let enabled = self.motion_tuning().enabled;
        let step = |spring: &mut dock_core::ScalarSpring| {
            if enabled {
                return spring.step_outcome(delta);
            }
            let old = spring.value();
            spring.settle();
            dock_core::animation::StepOutcome {
                changed: old != spring.value(),
                active: false,
            }
        };
        let tooltip_out = step(&mut self.tooltip_spring);
        let error_out = step(&mut self.error_spring);
        let menu_out = step(&mut self.menu_spring);
        let reveal_out = step(&mut self.reveal_spring);
        let (glint_x_out, glint_op_out) =
            if enabled && self.config.appearance.background_style == BackgroundStyle::LiquidGlass {
                (
                    self.liquid_glint_x.step_outcome(delta),
                    self.liquid_glint_opacity.step_outcome(delta),
                )
            } else {
                self.reset_glint();
                let idle = dock_core::animation::StepOutcome {
                    changed: false,
                    active: false,
                };
                (idle, idle)
            };
        let menu_only_frame = !self.dock_dirty
            && !flushed_mouse
            && !self.dock_motion_active
            && !tooltip_out.changed
            && !tooltip_out.active
            && !error_out.changed
            && !error_out.active
            && !reveal_out.changed
            && !reveal_out.active
            && !glint_x_out.changed
            && !glint_x_out.active
            && !glint_op_out.changed
            && !glint_op_out.active
            && (menu_out.changed || menu_out.active || self.menu.is_some());
        if menu_only_frame {
            self.finish_menu_if_closed();
            self.present_menu();
            if let Some(stats) = &mut self.frame_stats {
                stats.record(FrameOutcome::MenuOnly);
            }
            if menu_out.active || self.menu_failures > 0 || self.dock_dirty {
                self.frames.continue_frames();
            } else {
                self.stop_frames();
            }
            return;
        }
        let (snapshot, layout) = self.update_motion_layout(now, delta);
        self.dock_motion_active = snapshot.active;
        self.sync_launch_wait_timer(snapshot.next_deadline_s, snapshot.active);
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
            || (reveal_out.active && !self.dock_hidden)
            || glint_x_out.active
            || glint_op_out.active;

        if self.tooltip_spring.value() <= 0.01 && self.state.hovered.is_none() {
            self.state.tooltip.index = None;
        }
        if self.error_spring.value() <= 0.01 && self.error_spring.spring.target <= 0.0 {
            self.error_message = None;
        }
        self.finish_menu_if_closed();

        let layout_changed = layout.dock != self.layout.dock || layout.icons != self.layout.icons;
        let dock_changed = std::mem::take(&mut self.dock_dirty)
            || snapshot.changed
            || layout_changed
            || tooltip_out.changed
            || error_out.changed
            || reveal_out.changed
            || self.glint_sample(&layout) != self.presented_glint
            || self.state.tooltip.index != prev_tooltip
            || self.error_message.is_some() != prev_error;
        let outcome = if dock_changed {
            FrameOutcome::Dock(self.present(&snapshot, layout, false))
        } else {
            self.layout_buffer = layout.icons;
            if menu_out.changed || menu_out.active || self.menu.is_some() {
                self.present_menu();
                FrameOutcome::MenuOnly
            } else {
                FrameOutcome::Skipped
            }
        };
        self.snapshot = snapshot;
        if let Some(stats) = &mut self.frame_stats {
            stats.record_textures(self.presenter.take_texture_stats());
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
            FrameOutcome::Dock(Submission::Failed) => {
                self.dock_dirty = true;
                self.failed_frames = self.failed_frames.saturating_add(1);
                if self.failed_frames == 2 && self.presenter.gpu_active() {
                    self.presenter
                        .force_cpu_fallback("consecutive presentation failures");
                }
                if let Some(ms) = failure_retry_ms(self.failed_frames) {
                    self.schedule_gpu_retry(ms);
                } else {
                    self.stop_frames();
                }
            }
            FrameOutcome::Dock(Submission::Presented) => {
                self.failed_frames = 0;
                self.clear_gpu_busy_backoff();
                if animating || self.dock_dirty || self.menu_failures > 0 {
                    self.frames.continue_frames();
                } else {
                    self.stop_frames();
                }
            }
            _ => {
                if animating || self.dock_dirty || self.menu_failures > 0 {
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
            self.request_frames();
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

    pub(super) fn animate(&mut self) {
        self.dock_dirty = true;
        if !self.window_visible {
            return;
        }
        self.cancel_idle_trim();
        self.request_frames();
    }

    /// Triggers a single static dock repaint for background state updates
    /// without resetting an already-armed idle trim countdown.
    pub(super) fn animate_background(&mut self) {
        self.dock_dirty = true;
        if self.window_visible
            && !self.dock_hidden
            && !(self.fullscreen_active && self.config.behavior.yield_to_fullscreen)
        {
            self.request_frames();
        }
    }

    pub(super) fn wake_animation(&mut self) {
        self.cancel_idle_trim();
        self.request_frames();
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
            TIMER_LENS_SYNC,
            TIMER_SNAP_WATCH,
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
        self.lens_sync_timer = false;
        self.last_lens_sync = None;
        self.snap = Default::default();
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
            TIMER_SNAP_WATCH => self.on_snap_watch(),
            TIMER_LENS_SYNC => {
                self.clear_lens_sync_timer();
                self.sync_live_lens();
            }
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
            TIMER_GPU_RETRY if self.gpu_retry_timer => {
                self.kill_timer(TIMER_GPU_RETRY);
                self.gpu_retry_timer = false;
                self.dock_dirty = true;
                if self.window_visible {
                    self.request_frames();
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
                    if self.window_visible && !memory_load_percent().is_some_and(|p| p >= 80) {
                        self.renderer.trim_visible_idle();
                    } else {
                        self.renderer.trim_caches();
                    }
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
                    self.liquid_wallpaper = None;
                    self.wallpaper_request = None;
                    if !self.settings.has_live_child() && !self.uses_custom_dock_fonts() {
                        self.font_catalog = Vec::new();
                        self.font_catalog_loaded = false;
                    }
                    if !self.settings.has_live_child()
                        && self.config.appearance.icon_pack.is_empty()
                    {
                        self.icon_packs = Vec::new();
                        self.icon_packs_loaded = false;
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
        let (snapshot, layout) = self.update_motion_layout(self.now(), 0.0);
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
            && !self.lens_sync_timer
            && self.snap.moving.is_none()
            && !self.launch_wait_timer
            && !self.gpu_retry_timer
            && !self.long_hidden_trim_timer
            && !self.state.menu_open;
        let gpu_requested = self.config.appearance.gpu_acceleration;
        let submitted = self.presenter.present_before_show(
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
        let submitted = if submitted == Submission::Presented
            && std::env::var("GLIDE_DOCK_GPU_TEST_FAULT").is_ok_and(|fault| fault == "present")
        {
            self.presenter
                .present(&mut self.renderer, &frame, &self.hit_shapes, gpu_requested)
        } else {
            submitted
        };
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

#[cfg(test)]
use icons::missing_icons;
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
            missing_icons(
                &items,
                offset,
                40,
                icons,
                size,
                0,
                std::path::Path::new(""),
                None,
                None,
            )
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
    fn final_frame_retries_after_mask_failure_without_input_waking_the_timer() {
        crate::app::with_test_dock(4, |app| {
            app.config.appearance.gpu_acceleration = false;
            app.config.motion.enabled = false;
            app.apply_motion_config();
            assert!(app.stage_frame());
            app.window_visible = true;
            app.fail_input_region = true;
            app.animate();
            app.on_frame_inner();
            assert!(app.dock_dirty && app.gpu_retry_timer);
            assert!(!app.viewport_presented());
            app.animate();
            assert!(!app.frames.active());
            app.fail_input_region = false;
            app.on_timer(super::TIMER_GPU_RETRY);
            app.on_frame_inner();
            assert_eq!(app.failed_frames, 0);
            assert!(app.viewport_presented());
            assert!(!app.dock_dirty && !app.gpu_retry_timer && !app.frames.active());
        });
    }

    #[test]
    fn disabled_motion_settles_auxiliary_channels_without_continuous_wakes() {
        crate::app::with_test_dock(4, |app| {
            app.config.appearance.gpu_acceleration = false;
            app.config.motion.enabled = false;
            app.apply_motion_config();
            app.window_visible = true;
            app.liquid_glint_opacity.set_target(1.0);
            app.tooltip_spring.set_target(1.0);
            app.menu_spring.set_target(1.0);
            app.error_spring.set_target(1.0);
            app.animate();
            app.on_frame_inner();
            assert_eq!(app.liquid_glint_opacity.value(), 0.0);
            assert_eq!(app.tooltip_spring.value(), 1.0);
            assert_eq!(app.menu_spring.value(), 1.0);
            assert_eq!(app.error_spring.value(), 1.0);
            assert!(!app.frames.active());
        });
    }

    #[test]
    fn failed_frames_have_a_bounded_retry_budget() {
        assert_eq!(
            (1..=5).map(super::failure_retry_ms).collect::<Vec<_>>(),
            [Some(16), Some(33), Some(66), Some(120), None]
        );
        assert_eq!(super::failure_retry_ms(u8::MAX), None);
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
        let motion = MotionConfig {
            max_scale: 1.35,
            ..MotionConfig::default()
        };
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
            let metrics = Metrics::new(&appearance, &Behavior::default(), &motion, dpi);
            assert_eq!(
                DockApp::desired_icon_size(&metrics),
                expected,
                "icon={icon_size} dpi={dpi}"
            );
        }
        // Verify default 1.65x magnification selects the larger icon bucket cleanly.
        let default_appearance = Appearance::default();
        let default_metrics_100 = Metrics::new(
            &default_appearance,
            &Behavior::default(),
            &MotionConfig::default(),
            1.0,
        );
        let default_metrics_125 = Metrics::new(
            &default_appearance,
            &Behavior::default(),
            &MotionConfig::default(),
            1.25,
        );
        assert_eq!(DockApp::desired_icon_size(&default_metrics_100), 96);
        assert_eq!(DockApp::desired_icon_size(&default_metrics_125), 128);
    }

    #[test]
    fn mouse_coalescing_frame_skip_and_failed_submission_preserve_layout() {
        use dock_core::geometry::Point;
        use windows::Win32::Foundation::LPARAM;
        let pack = |x: f32, y: f32| {
            let lx = (x.round() as i16 as u16) as u32;
            let ly = (y.round() as i16 as u16) as u32;
            LPARAM((lx | (ly << 16)) as isize)
        };
        crate::app::with_test_dock(5, |app| {
            app.config.appearance.gpu_acceleration = false;
            app.config.motion.enabled = true;
            app.config.motion.hover_preset = dock_core::HoverPreset::GlideZoom;
            app.apply_motion_config();
            assert!(app.stage_frame());
            app.window_visible = true;
            let rest_layout = app.layout.clone();
            let rest_bounds = app.presented_dock_bounds;

            // Entering starts the frame loop; subsequent moves coalesce to the latest point.
            let c2 = app.geometry.slot_centers_slice()[2];
            let cy = app.geometry.content_base.center().y;
            app.on_mouse_move(pack(c2, cy));
            assert!(app.frames.active());
            let c3 = app.geometry.slot_centers_slice()[3];
            app.on_mouse_move(pack(c3, cy));
            app.on_mouse_move(pack(c2, cy));
            assert_eq!(
                app.pending_mouse_move,
                Some(Point::new(c2.round(), cy.round()))
            );

            // Vertical-only move on the same icon does not force dock_dirty.
            let _ = app.flush_pending_mouse_move();
            app.dock_dirty = false;
            app.on_mouse_move(pack(c2, cy - 2.0));
            let _ = app.flush_pending_mouse_move();
            assert!(!app.dock_dirty);

            // Failed submission (input mask failure) leaves committed layout and bounds untouched.
            app.fail_input_region = true;
            let (snapshot, layout) = app.update_motion_layout(app.now() + 0.05, 0.03);
            assert!(layout.dock.width > rest_layout.dock.width);
            let res = app.present(&snapshot, layout, false);
            assert_eq!(res, crate::presenter::Submission::Failed);
            assert_eq!(app.layout.dock, rest_layout.dock);
            assert_eq!(app.presented_dock_bounds, rest_bounds);

            // Once recovered, presenting commits the stretched bounds and settling stops frames.
            app.fail_input_region = false;
            let (snapshot, layout) = app.update_motion_layout(app.now() + 0.25, 0.05);
            assert_eq!(
                app.present(&snapshot, layout, false),
                crate::presenter::Submission::Presented
            );
            assert!(app.layout.dock.width > rest_layout.dock.width);
            assert!(app.presented_dock_bounds.is_some());

            // Advance until Glide Zoom settles completely; stationary tick skips and stops frames.
            for step in 1..=20 {
                let (snap, lay) =
                    app.update_motion_layout(app.now() + 0.3 + step as f64 * 0.04, 0.04);
                let _ = app.present(&snap, lay, false);
                app.snapshot = snap;
            }
            app.dock_dirty = false;
            app.dock_motion_active = false;
            app.tooltip_spring.settle();
            app.error_spring.settle();
            app.menu_spring.settle();
            app.reveal_spring.settle();
            app.reset_glint();
            app.on_frame_inner();
            assert!(!app.frames.active());
        });
    }
}
