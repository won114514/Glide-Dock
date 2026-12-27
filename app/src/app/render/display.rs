use super::*;

impl DockApp {
    pub(crate) fn on_display_changed(&mut self) {
        self.monitor_changed = true;
        self.on_display_state_event();
    }

    pub(in crate::app) fn update_monitor(&mut self) {
        let monitor = metrics_for_window(self.hwnd);
        if monitor.work == self.monitor.work && monitor.dpi_scale == self.monitor.dpi_scale {
            self.monitor = monitor;
            self.frames.set_refresh_rate(monitor.refresh_hz);
            return;
        }

        // Input state stores client pixels relative to the old geometry.
        self.cancel_drag(true);
        self.on_mouse_leave();
        if self.tray_menu.as_ref().is_some_and(|menu| menu.visible) {
            self.close_tray_menu();
        }
        self.tray_menu = None;
        self.relayout_for_monitor(monitor, self.window_visible);
        self.animate_background();
    }

    pub(in crate::app) fn relayout_window(&mut self, show: bool) {
        self.relayout_for_monitor(metrics_for_window(self.hwnd), show);
    }

    // The corner-radius slider uses the same shrink factor as a full layout,
    // including the minimum icon size on crowded monitors.
    pub(in crate::app) fn fitted_metrics(&self, monitor: MonitorMetrics) -> (Metrics, usize) {
        Self::fit_for_config(&self.config, monitor)
    }

    pub(in crate::app) fn fit_for_config(
        config: &DockConfig,
        monitor: MonitorMetrics,
    ) -> (Metrics, usize) {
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

    pub(in crate::app) fn relayout_for_monitor(&mut self, monitor: MonitorMetrics, show: bool) {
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
        self.snapshot.layout_scales.clear();
        self.snapshot.layout_scales.resize(visible_slice.len(), 1.0);
        self.layout = FrameLayout::compute_reusing_with_mode(
            &self.geometry,
            &self.metrics,
            &self.snapshot.layout_scales,
            dock_core::LayoutMode::Stretch,
            std::mem::take(&mut self.layout_buffer),
        );
        self.presented_dock_bounds = None;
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

    pub(in crate::app) fn apply_window_layout(&mut self, show: bool) {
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
        let slide_y = if self.window_visible {
            self.presented_slide
        } else if self.dock_hidden {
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
        self.sync_liquid_wallpaper(false);
        self.update_native_glass();
        if self.window_visible
            && !self.native_glass
            && !self.glass_failed
            && self.wants_native_glass()
        {
            self.ensure_native_glass();
        } else if self.config.appearance.background_style == BackgroundStyle::LiquidGlass
            && self.native_glass
            && self.active_liquid_backdrop().is_some()
        {
            self.refresh_glass_state();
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

    pub(super) fn current_slide_offset_px(&self) -> i32 {
        let reveal = self.reveal_spring.value().clamp(0.0, 1.0);
        if reveal >= 0.999 && !self.dock_hidden {
            return 0;
        }
        let full_hide_dy = (self.monitor.work.bottom - self.window_origin.1).max(0);
        ((1.0 - reveal) * full_hide_dy as f32).round() as i32
    }

    pub(in crate::app) fn current_clip_bottom(&self) -> Option<f32> {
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

    pub(in crate::app) fn apply_window_slide_position(&mut self) -> bool {
        self.apply_window_slide_position_for(self.layout.dock)
    }

    pub(in crate::app) fn apply_window_slide_position_for(
        &mut self,
        dock: dock_core::Rect,
    ) -> bool {
        let slide_y = self.current_slide_offset_px();
        let spec = self.glass_spec_for(dock);
        let keeping_glass =
            self.renderer.liquid_pending() && self.active_liquid_backdrop().is_some();
        let glass_bounds = if self.native_glass && (!self.retire_glass || keeping_glass) {
            self.glass
                .as_ref()
                .map(|glass| (glass.hwnd(), spec.x, spec.y, spec.width, spec.height))
        } else {
            None
        };
        if !move_dock_and_glass(
            self.hwnd,
            (self.window_origin.0, self.window_origin.1 + slide_y),
            glass_bounds,
        ) {
            return false;
        }
        if glass_bounds.is_some()
            && let Some(glass) = &mut self.glass
            && !glass.update_visuals_only(spec)
        {
            self.invalidate_native_glass();
            return false;
        }
        true
    }
}
