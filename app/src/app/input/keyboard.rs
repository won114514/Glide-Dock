use super::*;

impl DockApp {
    pub(super) fn on_hotkey(&mut self, id: i32) {
        if id == HOTKEY_TOGGLE_ID {
            self.toggle_summon_by_hotkey();
        }
    }

    pub(super) fn toggle_summon_by_hotkey(&mut self) {
        if !self.persist {
            return;
        }
        if self.state.keyboard_focused {
            self.dismiss_keyboard_summon(true);
            return;
        }

        let already_visible_unobstructed = self.window_visible
            && !self.dock_hidden
            && (self.layer_placement == DockZPlacement::Topmost
                || !is_dock_occluded(self.dock_rest_screen_rect(), self.hwnd, &self.own_hwnds()));
        if already_visible_unobstructed {
            self.summoned = false;
            self.summoned_interacted = false;
            self.edge_wake_grace_until = None;
            self.manual_hidden = true;
            self.begin_hide_animation();
            self.sync_edge_poll_timer();
            return;
        }

        self.manual_hidden = false;
        let fg = foreground_window().filter(|hwnd| !self.own_hwnds().contains(hwnd));
        self.prev_foreground = fg;
        self.click_prev_foreground = None;
        self.summoned = true;
        self.summoned_interacted = false;
        self.state.keyboard_focused = true;
        self.state.keyboard_selected = None;
        self.begin_show_animation();
        if !self.window_visible {
            return;
        }
        self.apply_dock_layer_with_force(true);
        focus_dock_window(self.hwnd);
        self.apply_dock_layer_with_force(true);
        self.animate();
    }

    pub(in crate::app) fn dismiss_keyboard_summon(&mut self, restore_focus: bool) {
        let prev = self.prev_foreground.take();
        self.click_prev_foreground = None;
        self.summoned = false;
        self.summoned_interacted = false;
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
        self.sync_auto_hide_state();
        self.apply_dock_layer_with_force(false);
        self.sync_edge_poll_timer();
        self.animate();
    }

    pub(super) fn first_launchable_index(&self) -> Option<usize> {
        self.config
            .items
            .iter()
            .position(|item| item.kind != ItemKind::Separator)
    }

    pub(super) fn move_keyboard_selection(&mut self, delta: isize) {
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

    pub(in crate::app) fn sync_keyboard_hover_feedback(&mut self) {
        let Some(index) = self.state.keyboard_selected else {
            return;
        };
        if index >= self.config.items.len() || self.visible_item_count == 0 {
            self.state.keyboard_selected = None;
            return;
        }
        let scrolled =
            index < self.viewport_offset || index >= self.viewport_offset + self.visible_item_count;
        if scrolled {
            // Recompute slot centers before moving the pointer. The last
            // submitted frame may refer to different items or separators.
            self.relayout_for_monitor(self.monitor, self.window_visible);
        }
        let slot = index - self.viewport_offset;
        let Some(&x) = self.geometry.slot_centers_slice().get(slot) else {
            return;
        };
        let center = if !scrolled
            && self.viewport_presented()
            && let Some(rect) = self.layout.icons.get(slot)
        {
            rect.center()
        } else {
            Point::new(x, self.geometry.content_base.center().y)
        };
        self.state.hovered = Some(index);
        self.motion
            .set_pointer(self.now(), Some(center), Some(slot));
        if self.config.behavior.show_tooltips && !self.state.menu_open {
            self.state.tooltip.index = Some(index);
            self.tooltip_spring.set_target(1.0);
        }
        self.animate();
    }

    pub(super) fn visible_shortcut_id(&self, ordinal: usize) -> Option<u32> {
        if !self.viewport_presented() {
            return None;
        }
        self.visible_items()
            .iter()
            .filter(|item| item.kind != ItemKind::Separator)
            .nth(ordinal)
            .map(|item| item.id)
    }

    pub(super) fn on_key_down(&mut self, vk: u32) {
        if vk == u32::from(VK_ESCAPE.0) && self.state.drag.is_some() {
            self.cancel_drag(true);
            return;
        }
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
            if self.viewport_presented()
                && let Some(idx) = self.state.keyboard_selected
                && self.to_visible_slot(idx).is_some()
                && let Some(item) = self.config.items.get(idx)
            {
                let id = item.id;
                self.dispatch(DockCommand::Activate { id });
                self.dismiss_keyboard_summon(false);
            }
        } else if vk == u32::from(VK_APPS.0) || (vk == u32::from(VK_F10.0) && key_down(VK_SHIFT)) {
            if self.viewport_presented()
                && let Some(idx) = self.state.keyboard_selected
                && let Some(slot) = self.to_visible_slot(idx)
                && let (Some(item), Some(rect)) =
                    (self.config.items.get(idx), self.layout.icons.get(slot))
            {
                self.dispatch(DockCommand::OpenMenu {
                    target: MenuTarget::Item(item.id),
                    at: rect.center(),
                });
            }
        } else if (0x31..=0x39).contains(&vk) {
            let ordinal = (vk - 0x31) as usize;
            if let Some(id) = self.visible_shortcut_id(ordinal) {
                self.dispatch(DockCommand::Activate { id });
                self.dismiss_keyboard_summon(false);
            }
        }
    }
}
