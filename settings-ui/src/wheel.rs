//! Line-based mouse wheels share the window's frame clock. Pixel gestures
//! stay with GPUI, which already handles axis locking and device momentum.
use super::Panel;
use gpui::{Context, Pixels, ScrollDelta, ScrollEvent, ScrollHandle, px};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScrollArea {
    Content,
    Rail,
    Menu,
}

impl ScrollArea {
    pub fn handle(self, panel: &Panel) -> &ScrollHandle {
        match self {
            Self::Content => &panel.scroll,
            Self::Rail => &panel.rail_scroll,
            Self::Menu => &panel.list_scroll,
        }
    }
}

// A finite Hermite curve carries the displayed velocity through consecutive
// notches and reaches zero velocity exactly at the destination. Both tangents
// are in DIP per curve duration, independent of the display refresh rate.
const DURATION: Duration = Duration::from_millis(140);

pub(super) struct Glide {
    area: ScrollArea,
    from: Pixels,
    target: Pixels,
    shown: Pixels,
    tangent: Pixels,
    velocity: Pixels,
    elapsed: Duration,
}

impl Glide {
    fn advance(&mut self, dt: Duration) {
        self.elapsed += dt;
        if self.elapsed >= DURATION {
            self.shown = self.target;
            self.velocity = px(0.);
            return;
        }
        let t = self.elapsed.as_secs_f32() / DURATION.as_secs_f32();
        let s = 1. - t;
        let distance = self.target - self.from;
        self.shown = self.from + distance * (t * t * (3. - 2. * t)) + self.tangent * (t * s * s);
        self.velocity = distance * (6. * t * s) + self.tangent * (s * (1. - 3. * t));
    }
}

impl Panel {
    pub fn stop_wheel(&mut self) {
        self.wheel = None;
    }

    fn wheel_blocked(&self, area: ScrollArea) -> bool {
        self.dragging_control()
            || self.scroll_grab.is_some()
            || self.confirm.is_some()
            || (area == ScrollArea::Menu) != self.menu.is_some()
    }

    pub fn on_wheel(
        &mut self,
        area: ScrollArea,
        event: &ScrollEvent,
        line: Pixels,
        cx: &mut Context<Self>,
    ) {
        if self.wheel_blocked(area) {
            self.stop_wheel();
            cx.stop_propagation();
            return;
        }
        let ScrollDelta::Lines(lines) = event.delta else {
            self.stop_wheel();
            return;
        };
        if lines.y == 0. || !lines.y.is_finite() {
            return;
        }
        // Do not let the built-in overflow handler also apply the whole step.
        cx.stop_propagation();
        let scroll = area.handle(self);
        let y = scroll.offset().y;
        let limit = -scroll.max_offset().y;
        let height = scroll.bounds().size.height;
        let delta = (line * lines.y).clamp(-height, height);
        // A direction change discards untravelled distance immediately.
        let previous = self
            .wheel
            .as_ref()
            .filter(|g| g.area == area && g.shown == y && (g.target > y) == (delta > px(0.)));
        let base = previous.map_or(y, |g| g.target);
        let target = (base + delta).clamp(limit, px(0.));
        if target == y {
            self.stop_wheel();
            return;
        }
        if target == base {
            return; // Repeated notches at a boundary must not restart the glide.
        }
        if !self.session.read(cx).animating() {
            scroll.set_offset(gpui::point(scroll.offset().x, target));
            self.stop_wheel();
        } else {
            let distance = target - y;
            let tangent = previous
                .filter(|g| !g.elapsed.is_zero())
                .map_or(distance * 1.25, |g| g.velocity);
            // Keeping the initial slope in [0, 3] times the signed distance
            // guarantees that even a very fast fling cannot overshoot.
            let bound = distance * 3.;
            let tangent = tangent.clamp(bound.min(px(0.)), bound.max(px(0.)));
            self.wheel = Some(Glide {
                area,
                from: y,
                target,
                shown: y,
                tangent,
                velocity: tangent,
                elapsed: Duration::ZERO,
            });
        }
        cx.notify();
    }

    pub(super) fn advance_wheel(&mut self, animating: bool) {
        let Some(mut glide) = self.wheel.take() else {
            return;
        };
        let scroll = glide.area.handle(self);
        let mut offset = scroll.offset();
        // A search, programmatic jump or resized viewport takes precedence.
        if self.wheel_blocked(glide.area) || offset.y != glide.shown {
            return;
        }
        glide.advance(if animating {
            self.motion.frame_delta()
        } else {
            DURATION
        });
        offset.y = glide.shown.clamp(-scroll.max_offset().y, px(0.));
        scroll.set_offset(offset);
        if offset.y == glide.shown && glide.shown != glide.target {
            self.wheel = Some(glide);
        }
    }
}
