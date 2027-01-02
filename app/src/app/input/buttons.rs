use super::*;

impl DockApp {
    pub(in crate::app) fn on_left_down(&mut self, point: Point) {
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

    pub(in crate::app) fn on_left_up(&mut self, point: Point) {
        if self.state.drag.is_some() && !self.viewport_presented() {
            self.cancel_drag(true);
            return;
        }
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

    pub(super) fn right_target(&self, point: Point) -> Option<MenuTarget> {
        if !self.viewport_presented() {
            return None;
        }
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

    pub(super) fn on_right_down(&mut self, point: Point) {
        tracing::debug!(x = point.x, y = point.y, target = ?self.right_target(point), "right down");
        let target = self.right_target(point);
        if self
            .menu
            .as_ref()
            .is_some_and(|menu| target.is_none() || target == Some(menu.target))
        {
            self.close_menu();
            self.menu_right_down = true;
            return;
        }
        if let Some(target) = target {
            self.summoned_interacted = true;
            self.prev_foreground = None;
            if self.config.appearance.layer == DockLayer::Dynamic {
                self.apply_dock_layer_with_force(true);
            }
            self.menu_right_down = true;
            self.dispatch(DockCommand::OpenMenu { target, at: point });
        }
    }

    pub(super) fn on_right_up(&mut self, point: Point) {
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

    pub(super) fn on_drop(&mut self, payload: DropPayload) {
        if payload.paths.is_empty() || !self.viewport_presented() {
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
}
