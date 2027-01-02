use super::*;

impl DockApp {
    // Never redirect actions while a scroll or reorder is pending.
    pub(in crate::app) fn viewport_presented(&self) -> bool {
        self.presented_offset == self.viewport_offset
            && self
                .presented_ids
                .iter()
                .copied()
                .eq(self.visible_items().iter().map(|item| item.id))
    }

    pub(in crate::app) fn cancel_pressed_interactions(&mut self) {
        self.motion.cancel_all_presses(self.now());
        self.animate();
    }

    pub(in crate::app) fn cancel_interaction(&mut self, id: u32) {
        self.motion.cancel_press(self.now(), id);
        self.animate();
    }

    pub(in crate::app) fn hit_icon(&self, point: Point) -> Option<usize> {
        let slot = self.layout.hit_icon(point)?;
        let index = self.presented_offset.checked_add(slot)?;
        let id = *self.presented_ids.get(slot)?;
        (self.presented_offset == self.viewport_offset && self.config.items.get(index)?.id == id)
            .then_some(index)
    }

    pub(super) fn on_mouse_wheel(&mut self, delta: i16) {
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

    pub(in crate::app) fn on_mouse_move(&mut self, lparam: LPARAM) {
        let point = mouse_point(lparam);

        if self.menu.is_some() {
            return;
        }

        // Coalesce high-frequency mouse moves while the frame loop is running so
        // only the latest pointer sample is consumed on the next tick.
        if self.state.cursor.is_some() && self.state.drag.is_none() && self.frames.active() {
            self.pending_mouse_move = Some(point);
            return;
        }
        self.pending_mouse_move = None;
        self.apply_mouse_move(point);
    }

    pub(in crate::app) fn flush_pending_mouse_move(&mut self) -> bool {
        if let Some(point) = self.pending_mouse_move.take() {
            self.apply_mouse_move(point);
            true
        } else {
            false
        }
    }

    pub(in crate::app) fn apply_mouse_move(&mut self, point: Point) {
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

        if self.update_drag(point) {
            return;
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
        let liquid_glint_moved = if self.motion_tuning().enabled
            && self.config.appearance.background_style == BackgroundStyle::LiquidGlass
        {
            let u =
                ((point.x - self.layout.dock.x) / self.layout.dock.width.max(1.0)).clamp(0.0, 1.0);
            let prev_target = self.liquid_glint_x.spring.target;
            let prev_op_target = self.liquid_glint_opacity.spring.target;
            if self.liquid_glint_opacity.value() <= 0.01 {
                self.liquid_glint_x.spring.value = u;
                self.liquid_glint_x.spring.target = u;
                self.liquid_glint_x.spring.velocity = 0.0;
            } else {
                self.liquid_glint_x.set_target(u);
            }
            self.liquid_glint_opacity.set_target(1.0);
            (prev_target - u).abs() > 1e-4 || (prev_op_target - 1.0).abs() > 1e-4
        } else {
            false
        };
        let continuous_preset = self.motion_tuning().enabled
            && self.motion_tuning().hover_enabled
            && matches!(
                self.config.motion.hover_preset,
                HoverPreset::GlideZoom | HoverPreset::Perspective
            );
        if entering || hovered_changed || cleared_kbd {
            self.animate();
        } else if continuous_preset || liquid_glint_moved {
            // Wake without forcing dock_dirty; MotionSnapshot.changed and
            // layout/glint comparisons decide whether this tick submits.
            self.wake_animation();
        }
    }

    pub(super) fn begin_hover(&mut self) {
        self.track_mouse_leave();
        if self._window_tracker.is_none() {
            self.refresh_running();
        }
        self.animate();
    }

    pub(super) fn track_mouse_leave(&mut self) {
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

    pub(in crate::app) fn on_mouse_leave(&mut self) {
        if self.state.drag.is_some() {
            return;
        }
        self.pending_mouse_move = None;
        self.mouse_tracked = false;
        self.menu_pressed = None;
        self.cancel_pressed_interactions();
        self.state.clear_pointer();
        self.motion.set_pointer(self.now(), None, None);
        self.tooltip_spring.set_target(0.0);
        if self.config.appearance.background_style == BackgroundStyle::LiquidGlass {
            self.liquid_glint_opacity.set_target(0.0);
        } else {
            self.liquid_glint_opacity.set_target(0.0);
            self.liquid_glint_opacity.settle();
        }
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
}
