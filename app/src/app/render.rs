//! Display layout, glass backdrop sync, frame loop, timers, and icon loading.

use std::collections::BTreeSet;
use std::time::Instant;

use dock_core::MotionSnapshot;
use dock_core::layout::{DockGeometry, FrameLayout, Metrics, insertion_x_excluding};
use dock_core::models::{DockItem, ItemKind, LaunchType};
use dock_core::theme::ResolvedTheme;
use dock_platform_windows::{
    GlassBackdrop, GlassSpec, MonitorMetrics, metrics_for_window, paths_match, place_dock,
    release_mouse, set_bounds, trim_working_set, visible_window_paths,
};
use dock_render::{DockFrame, DockScene, DragVisual};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    CACHE_TRIM_DELAY_MS, DockApp, ERROR_LIFETIME_MS, IDLE_TRIM_DELAY_MS, TIMER_CACHE_TRIM,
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
        set_bounds(self.hwnd, x, y, width, height, show);
        self.window_origin = (x, y);
        self.apply_dock_layer();
        self.update_native_glass();
        if self.window_visible
            && !self.native_glass
            && !self.glass_failed
            && self.config.appearance.frosted_glass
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

    fn glass_spec(&self) -> GlassSpec {
        let base = self.geometry.dock_base;
        GlassSpec {
            x: self.window_origin.0 + base.x.round() as i32,
            y: self.window_origin.1 + base.y.round() as i32,
            width: base.width.round().max(1.0) as u32,
            height: base.height.round().max(1.0) as u32,
            radius: self.metrics.radius,
            dark: self.theme == ResolvedTheme::Dark,
            opacity: self.config.appearance.opacity,
            dpi_scale: self.monitor.dpi_scale,
        }
    }

    pub(super) fn ensure_native_glass(&mut self) {
        if self.native_glass || self.glass_failed || !self.config.appearance.frosted_glass {
            return;
        }
        if let Some(glass) = &self.glass {
            glass.set_visible(true);
            glass.place_below(self.hwnd);
            self.native_glass = true;
            self.update_native_glass();
            return;
        }
        let spec = self.glass_spec();
        match GlassBackdrop::create(spec) {
            Some(glass) => {
                self.glass = Some(glass);
                self.native_glass = true;
                self.place_glass_below_dock();
                tracing::info!(
                    width = spec.width,
                    height = spec.height,
                    dpi = spec.dpi_scale,
                    "Windows.UI.Composition frosted glass enabled"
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
            glass.place_below(self.hwnd);
        }
    }

    pub(super) fn refresh_glass_state(&mut self) {
        if !self.config.appearance.frosted_glass {
            if let Some(glass) = &self.glass {
                glass.set_visible(false);
            }
            self.native_glass = false;
            self.glass_failed = false;
            return;
        }
        self.glass_failed = false;
        if self.window_visible {
            self.ensure_native_glass();
        }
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

    fn drag_visual(&self, layout: &FrameLayout) -> Option<DragVisual> {
        let drag = self.state.drag.as_ref()?;
        if !drag.active {
            return None;
        }
        let x = insertion_x_excluding(&layout.icons, drag.from, drag.insertion, self.geometry.gap);
        Some(DragVisual {
            index: drag.from,
            cursor: drag.cursor,
            grab_dx: drag.grab_dx,
            insertion_x: x,
            active: true,
        })
    }

    fn prepare_frame(&mut self, snapshot: &MotionSnapshot, layout: &FrameLayout) -> DockFrame {
        let drag = self.drag_visual(layout);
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
        self.renderer.prepare_frame(&scene, None)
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
        if let Some(stats) = &mut self.frame_stats {
            stats.begin_frame();
        }
        let prev_tooltip = self.state.tooltip.index;
        let prev_error = self.error_message.is_some();
        let delta = self.frames.begin_frame(Instant::now());
        let (snapshot, layout) = self.update_motion_layout(delta);
        let tooltip_moving = self.tooltip_spring.step(delta);
        let error_moving = self.error_spring.step(delta);
        let menu_moving = self.menu_spring.step(delta);
        let animating = snapshot.active || tooltip_moving || error_moving || menu_moving;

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
            self.apply_dock_layer();
        }

        let dock_changed = std::mem::take(&mut self.dock_dirty)
            || snapshot.active
            || tooltip_moving
            || error_moving
            || self.state.tooltip.index != prev_tooltip
            || self.error_message.is_some() != prev_error;
        let submission = if dock_changed {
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
        if animating || submission == Submission::Busy {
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
        self.tray_retry_index = 0;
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
        self.request_all_icons_with_mode(false)
    }

    pub(super) fn refresh_all_icons(&mut self) {
        self.icon_generation = self.icon_generation.wrapping_add(1);
        self.icon_service.set_generation(self.icon_generation);
        self.request_all_icons_with_mode(true);
    }

    fn request_all_icons_with_mode(&mut self, force_refresh: bool) -> bool {
        let requests: Vec<(u32, Vec<String>)> = self
            .config
            .items
            .iter()
            .filter_map(|item| {
                let paths = item_icon_paths(item);
                (!paths.is_empty()).then_some((item.id, paths))
            })
            .collect();
        self.dispatch_icon_requests(requests, force_refresh)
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
        self.dispatch_icon_requests(requests, false);
    }

    fn dispatch_icon_requests(
        &mut self,
        requests: Vec<(u32, Vec<String>)>,
        force_refresh: bool,
    ) -> bool {
        let mut loaded = false;
        for (item_id, paths) in requests {
            if !force_refresh
                && let Some(cache) = &self.icon_cache
                && let Some(image) = cache.load(&paths, self.requested_icon_size)
                && let Some(pixmap) = icon_to_pixmap(image)
            {
                self.icons.insert(item_id, pixmap);
                loaded = true;
                continue;
            }
            if force_refresh {
                self.icon_service.refresh(
                    item_id,
                    paths,
                    self.requested_icon_size,
                    self.icon_generation,
                );
            } else {
                self.icon_service.request(
                    item_id,
                    paths,
                    self.requested_icon_size,
                    self.icon_generation,
                );
            }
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
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_TOOLTIP, TOOLTIP_DELAY_MS, None);
            }
            self.tooltip_timer = true;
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
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_ERROR, ERROR_LIFETIME_MS, None);
        }
        self.error_timer = true;
        self.animate();
    }

    /// Runs a lightweight self test: renders one frame and checks the idle
    /// timer invariant. It writes nothing, including the configuration.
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
