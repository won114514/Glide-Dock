use super::*;

impl DockApp {
    pub(in crate::app) fn begin_show_animation(&mut self) {
        self.kill_auto_hide_timer();
        self.hide_cursor_pos = None;
        if !self.persist {
            return;
        }
        let was_hidden = self.dock_hidden || !self.window_visible;
        self.dock_hidden = false;
        self.reveal_spring.set_target(1.0);
        if !self.motion_tuning().enabled {
            self.reveal_spring.settle();
        }
        if was_hidden && !self.window_visible {
            if !self.reveal_window() {
                return;
            }
        } else {
            self.apply_dock_layer();
        }
        self.animate();
    }

    pub(in crate::app) fn begin_hide_animation(&mut self) {
        self.kill_auto_hide_timer();
        if !self.persist || self.dock_hidden {
            return;
        }
        self.close_menu_immediately();
        let now = Instant::now();
        self.hide_cursor_pos = cursor_position();
        self.last_hide_at = Some(now);
        self.reveal_spring.set_target(0.0);
        if !self.motion_tuning().enabled {
            self.reveal_spring.settle();
            self.finish_hide();
            return;
        }
        self.apply_dock_layer();
        self.animate();
    }

    pub(in crate::app) fn finish_hide(&mut self) {
        if self.dock_hidden && !self.window_visible {
            return;
        }
        self.reveal_spring.set_target(0.0);
        self.reveal_spring.settle();
        self.dock_hidden = true;
        self.window_visible = false;
        self.mouse_tracked = false;
        self.cancel_drag(true);
        self.reset_glint();
        self.pending_mouse_move = None;
        self.presented_dock_bounds = None;
        self.snapshot.layout_scales.clear();
        self.snapshot
            .layout_scales
            .resize(self.geometry.item_count, 1.0);
        self.layout = FrameLayout::compute_reusing_with_mode(
            &self.geometry,
            &self.metrics,
            &self.snapshot.layout_scales,
            dock_core::LayoutMode::Stretch,
            std::mem::take(&mut self.layout_buffer),
        );
        self.presented_ids.clear();
        self.pending_glass = None;
        self.retire_glass = false;
        self.failed_frames = 0;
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
        self.clear_lens_sync_timer();
        if let Some(glass) = &mut self.glass {
            glass.clear_live_lens();
        }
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

    pub(in crate::app) fn schedule_auto_hide_timer(&mut self) {
        if !self.persist || self.dock_hidden || self.auto_hide_timer {
            return;
        }
        let delay_ms = self.config.behavior.auto_hide_delay_ms.clamp(50, 5000);
        let created = unsafe { SetTimer(Some(self.hwnd), TIMER_AUTO_HIDE, delay_ms, None) };
        self.auto_hide_timer = created != 0;
    }

    pub(in crate::app) fn kill_auto_hide_timer(&mut self) {
        if self.auto_hide_timer {
            self.kill_timer(TIMER_AUTO_HIDE);
            self.auto_hide_timer = false;
        }
    }

    pub(in crate::app) fn sync_edge_poll_timer(&mut self) {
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
}
