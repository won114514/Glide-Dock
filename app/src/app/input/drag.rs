use super::*;

impl DockApp {
    pub(in crate::app) fn cancel_drag(&mut self, release: bool) {
        let drag = self.state.drag.take();
        if drag.is_none() && self.state.pressed.is_none() {
            return;
        }
        self.state.pressed = None;
        self.click_prev_foreground = None;
        self.drag_insertion_x = None;
        self.motion.clear_drag_preview();
        self.cancel_pressed_interactions();
        if release {
            release_mouse();
        }
    }

    pub(super) fn update_drag(&mut self, point: Point) -> bool {
        if self.state.drag.is_some() && !self.viewport_presented() {
            self.cancel_drag(true);
            return true;
        }
        if let Some(mut drag) = self.state.drag.take() {
            let previous = (drag.active, drag.insertion, drag.removing);
            drag.cursor = point;
            if !self.config.behavior.locked && !drag.active {
                let threshold = DRAG_THRESHOLD_DIP * self.monitor.dpi_scale;
                if drag.origin.distance(point) > threshold {
                    drag.active = true;
                    self.state.hovered = None;
                    // Decay magnification smoothly out once drag-reorder takes over.
                    self.motion.set_pointer(self.now(), None, None);
                    self.cancel_interaction(drag.item_id);
                    self.hide_tooltip(true);
                }
            }
            if drag.active {
                let remove_threshold =
                    self.layout.dock.top() - DRAG_REMOVE_GAP_DIP * self.monitor.dpi_scale;
                drag.removing = point.y < remove_threshold;
                let from_slot = drag
                    .from
                    .saturating_sub(self.viewport_offset)
                    .min(self.layout.icons.len().saturating_sub(1));
                let ins_slot = insertion_index_excluding(&self.layout.icons, from_slot, point.x);
                drag.insertion = self.viewport_offset + ins_slot;
                if previous != (drag.active, drag.insertion, drag.removing) {
                    let start = self.viewport_offset.min(self.config.items.len());
                    let end = start
                        .saturating_add(self.visible_item_count)
                        .min(self.config.items.len());
                    self.drag_insertion_x = self.motion.set_drag_preview(
                        &self.config.items[start..end],
                        &self.geometry,
                        &self.metrics,
                        Some((from_slot, ins_slot, drag.removing)),
                    );
                }
                self.state.drag = Some(drag);
                self.animate();
                return true;
            }
            self.state.drag = Some(drag);
        }

        false
    }
}
