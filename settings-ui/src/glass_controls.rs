//! Shared window controls. Geometry for input stays fixed while the optical
//! thumb expands over the rail. One finite timeline drives touch and travel.
use crate::{
    assets::glyph,
    capsule::Shape,
    components::{Ui, label, row},
    liquid::{Control, SWITCH_HEIGHT, SWITCH_TRAVEL, SWITCH_WIDTH, TAB_INSET},
    panel::{Action, Kind, Panel},
    settings::Slider,
    theme::*,
};
use dock_ui::motion::Track;
use gpui::{prelude::*, *};
use std::{cell::Cell, rc::Rc, time::Duration};

pub const CAPTION_HEIGHT: f32 = 48.;
pub const SUBPAGE_HEIGHT: f32 = 46.;
pub const SEARCH_HEIGHT: f32 = 42.;
const DISMISS_GAP: f32 = 3.;
const SWITCH_PAD: f32 = (CONTROL - SWITCH_HEIGHT) / 2.;
pub const DISMISS: &str = "关闭搜索";
const GLIDE: Duration = Duration::from_millis(228);
const LIFT: Duration = Duration::from_millis(105);
const SETTLE: Duration = Duration::from_millis(156);

#[derive(Clone, Copy, PartialEq)]
enum HeaderAction {
    Back,
    PickerBack,
    Minimize,
    Close,
}

/// Track the glass continuously, independently of the setting's step size.
/// The grab offset stays fixed while the lens expands under the pointer.
pub struct SliderDrag {
    pub slider: Slider,
    pub position: f32,
    origin: Pixels,
    travel: Pixels,
}

impl SliderDrag {
    pub fn new(
        slider: Slider,
        rail: Bounds<Pixels>,
        down: Pixels,
        position: f32,
        lift: f32,
    ) -> Self {
        let travel = rail.size.width.max(px(1.));
        let offset = down - (rail.left() + travel * position);
        // Pressing the track seeks to the pointer. Pressing the thumb
        // preserves its current centre, including during a keyboard glide.
        let grab = if offset.abs() <= px(crate::liquid::slider_size(lift).0 * 0.5) {
            offset
        } else {
            px(0.)
        };
        Self {
            slider,
            position,
            origin: rail.left() + grab,
            travel,
        }
    }

    pub fn update(&mut self, x: Pixels) -> Option<f32> {
        let position = ((x - self.origin) / self.travel).clamp(0., 1.);
        if (position - self.position).abs() < 1e-6 {
            return None;
        }
        self.position = position;
        let (lo, hi, _, _) = self.slider.range();
        Some(self.slider.snap(lo + (hi - lo) * position))
    }
}

/// Never dispatch a setting update for each switch pointer sample. Preview
/// the gesture locally, then send a single edit if release changes the side.
pub struct SwitchDrag {
    bounds: Bounds<Pixels>,
    down: Pixels,
    from: f32,
    position: f32,
    moved: bool,
    on: bool,
    edit: Action,
}
impl SwitchDrag {
    pub fn update(&mut self, x: Pixels) -> bool {
        let dx = f32::from(x - self.down);
        if !self.moved && dx.abs() < 3. {
            return false;
        }
        self.moved = true;
        let old = self.position;
        self.position = (self.from + dx / SWITCH_TRAVEL).clamp(0., 1.);
        old != self.position
    }

    fn commit(&mut self, point: Point<Pixels>) -> bool {
        self.update(point.x);
        if self.moved {
            (self.bounds.center().y - point.y).abs() <= px(32.) && (self.position >= 0.5) != self.on
        } else {
            self.bounds.contains(&point)
        }
    }
}

/// Keep the grab point fixed on the lens. Positions are in cells, so the
/// same gesture works for both wide license tabs and narrow inbox filters.
pub struct TabDrag {
    rail: Bounds<Pixels>,
    down: Pixels,
    start: usize,
    count: usize,
    filter: bool,
    pub position: f32,
    moved: bool,
}

impl TabDrag {
    pub fn new(
        rail: Bounds<Pixels>,
        down: Pixels,
        start: usize,
        count: usize,
        filter: bool,
    ) -> Self {
        Self {
            rail,
            down,
            start,
            count,
            filter,
            position: start as f32,
            moved: false,
        }
    }

    pub fn preview(&self, filter: bool) -> Option<f32> {
        (self.filter == filter && self.moved).then_some(self.position)
    }

    pub fn update(&mut self, x: Pixels) -> bool {
        let dx = f32::from(x - self.down);
        if !self.moved && dx.abs() < 3. {
            return false;
        }
        let stride = (f32::from(self.rail.size.width) - 2. * TAB_INSET) / self.count as f32;
        let previous = self.position;
        self.position =
            (self.start as f32 + dx / stride.max(1.)).clamp(0., (self.count - 1) as f32);
        let changed = !self.moved || previous != self.position;
        self.moved = true;
        changed
    }

    fn commit(mut self, point: Point<Pixels>, panel: &Panel) -> Option<Action> {
        if !self.rail.contains(&point) {
            return None;
        }
        // The last pointer sample may arrive with mouse-up.
        self.update(point.x);
        let index = self.position.round() as usize;
        if self.filter {
            (index != panel.filter).then_some(Action::Filter(index))
        } else {
            (index != panel.tab).then_some(Action::Tab(index))
        }
    }
}

impl Panel {
    pub fn dragging_control(&self) -> bool {
        self.drag.is_some() || self.switch_drag.is_some() || self.tab_drag.is_some()
    }

    pub fn release_controls(
        &mut self,
        point: Point<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.press.is_none()
            && self.scroll_grab.is_none()
            && self.drag.is_none()
            && self.button_down.is_none()
        {
            return;
        }
        let gesture = self.switch_drag.take();
        let tab = self.tab_drag.take();
        // Mouse-up may be the first event with the final pointer position.
        if self.drag.is_some() {
            self.seek(point.x, cx);
        }
        self.end_drag();
        if let Some(action) = tab.and_then(|drag| drag.commit(point, self)) {
            self.act(action, w, cx);
        } else if let Some(mut gesture) = gesture
            && gesture.commit(point)
        {
            self.act(gesture.edit, w, cx);
        }
        cx.notify();
    }
}

impl Ui<'_, '_> {
    pub fn control_pressure(
        &self,
        name: &'static str,
        enabled: bool,
        pos: f32,
        target: f32,
    ) -> f32 {
        // Hold at full size even after the timeline has gone to sleep. A
        // short click or keyboard change supplies its own lift during travel.
        self.lift(
            name,
            enabled && (self.p.press == Some(name) || pos != target),
        )
    }

    pub fn lift(&self, name: &'static str, lifted: bool) -> f32 {
        self.p.motion.flag(
            Track::Press(name),
            lifted,
            if lifted { LIFT } else { SETTLE },
        )
    }

    pub fn glass_slider_rail(&self, pos: f32, pressure: f32) -> Div {
        div()
            .relative()
            .w(px(crate::liquid::SLIDER_LENGTH))
            .flex_shrink_0()
            .h(px(crate::liquid::SLIDER_RAIL_HEIGHT))
            .rounded_full()
            .bg(self.t.track)
            .child(
                div()
                    .h_full()
                    .w(relative(pos))
                    .bg(self.t.accent)
                    .rounded_full(),
            )
            .child(crate::liquid::thumb(self.t, Control::Slider, pos, pressure))
    }

    pub fn glass_switch(
        &self,
        name: &'static str,
        on: bool,
        edit: Action,
        enabled: bool,
    ) -> Stateful<Div> {
        let t = self.t;
        let goal = if on { 1. } else { 0. };
        let preview = self
            .p
            .switch_drag
            .as_ref()
            .filter(|_| self.p.press == Some(name));
        let pos = self.p.motion.value(
            Track::ControlPosition(name),
            preview.map_or(goal, |g| g.position),
            if preview.is_some() || !enabled {
                Duration::ZERO
            } else {
                GLIDE
            },
        );
        let pressure = self.control_pressure(name, enabled, pos, goal);
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let saved = bounds.clone();
        let rim = t.fg.opacity((1. - pos) * if t.dark { 0.30 } else { 0.22 });
        let rail = div()
            .relative()
            .w(px(SWITCH_WIDTH))
            .h(px(SWITCH_HEIGHT))
            .rounded_full()
            .bg(mix(t.track, t.accent, pos))
            // An inset hairline must not shrink the lens or the measured track.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_full()
                    .border(px(1. / self.w.scale_factor()))
                    .border_color(rim),
            )
            .child(crate::liquid::thumb(t, Control::Switch, pos, pressure));
        let control = div()
            .on_children_prepainted(move |children, _, _| {
                if let Some(area) = children.first() {
                    #[cfg(test)]
                    crate::tests::record_trigger(name, *area);
                    saved.set(area.inset(px(-SWITCH_PAD)));
                }
            })
            .id(self.id())
            .debug_selector(move || name.to_owned())
            .role(Role::Switch)
            .aria_label(name)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .rounded_full()
            .border_1()
            .border_color(transparent_black())
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            // Extend only the transparent hit padding past the field edge.
            .w(px(SWITCH_WIDTH + 2. * SWITCH_PAD))
            .h(px(CONTROL))
            .when(!self.slim, |el| el.mr(px(-SWITCH_PAD)))
            .when(self.slim, |el| el.ml(px(-SWITCH_PAD)))
            .child(rail);
        if !enabled {
            return control.opacity(0.48);
        }
        let keyboard = edit.clone();
        control
            .focusable()
            .tab_stop(self.p.confirm.is_none() && self.p.menu.is_none())
            .focus_visible(move |s| s.border_color(t.accent))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                self.cx.listener(move |p, e: &MouseDownEvent, _, cx| {
                    p.end_drag();
                    p.press = Some(name);
                    p.switch_drag = Some(SwitchDrag {
                        bounds: bounds.get(),
                        down: e.position.x,
                        from: pos,
                        position: pos,
                        on,
                        moved: false,
                        edit: edit.clone(),
                    });
                    cx.notify();
                }),
            )
            // GPUI synthesizes keyboard clicks for Enter / Space. Pointer
            // releases are handled by the root even when outside the rail.
            .on_click(self.cx.listener(move |p, e: &ClickEvent, w, cx| {
                if matches!(e, ClickEvent::Keyboard(_)) {
                    cx.stop_propagation();
                    p.act(keyboard.clone(), w, cx);
                }
            }))
    }

    fn header_control(&self, action: HeaderAction) -> Stateful<Div> {
        let t = self.t;
        let (name, id, icon, icon_size) = match action {
            HeaderAction::Back => ("返回", "settings-back", "back", 20.),
            HeaderAction::PickerBack => ("返回", "picker-back", "back", 20.),
            HeaderAction::Minimize => ("最小化", "min", "min", 17.),
            HeaderAction::Close => ("关闭", "close", "close", 17.),
        };
        let back = matches!(action, HeaderAction::Back | HeaderAction::PickerBack);
        let hovered = self.p.caption_hover == Some(name);
        let pressed = self.p.press == Some(name);
        // Hold the full lift until release, then retarget smoothly to hover
        // or rest. The hit region never participates in the animation.
        let target = if pressed {
            1.
        } else if hovered {
            0.72
        } else {
            0.
        };
        let lift = self.p.motion.value(
            Track::Press(name),
            target,
            if target > 0. { LIFT } else { SETTLE },
        );
        let button = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .role(Role::Button)
            .aria_label(name)
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .w(px(if back { 40. } else { CAPTION_BUTTON_WIDTH }))
            .h(px(if back { 40. } else { CAPTION_HEIGHT }))
            .rounded_full()
            .border_1()
            .border_color(transparent_black())
            .on_hover(self.cx.listener(move |p, inside: &bool, _, cx| {
                if *inside || p.caption_hover == Some(name) {
                    p.caption_hover = inside.then_some(name);
                    cx.notify();
                }
            }))
            .child(crate::liquid::thumb_over(
                t,
                Control::Button {
                    icon,
                    icon_size,
                    ink: t.fg,
                },
                0.,
                lift,
                Some(self.p.scroll.clone()),
            ));
        // Client buttons receive pointer capture. Releasing outside cancels
        // the action; the neighbouring title area still handles Win32 dragging.
        button
            .focusable()
            .tab_stop(self.p.confirm.is_none() && self.p.menu.is_none())
            .focus_visible(move |s| s.border_color(t.accent))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                self.cx.listener(move |p, _, _, cx| {
                    p.end_drag();
                    p.press = Some(name);
                    cx.notify();
                }),
            )
            .on_click(self.cx.listener(move |p, _, w, cx| {
                p.end_drag();
                cx.stop_propagation();
                match action {
                    HeaderAction::Back => p.act(Action::Page(p.page.parent()), w, cx),
                    HeaderAction::PickerBack => p.act(Action::LeavePicker, w, cx),
                    HeaderAction::Minimize => w.minimize_window(),
                    HeaderAction::Close => p.act(Action::Close, w, cx),
                }
            }))
    }

    /// Paint after the scrolling column, before any buttons, labels or
    /// search field. The real viewport already accounts for compact mode,
    /// the sidebar and any pinned child heading.
    pub fn header_backdrop(&self) -> impl IntoElement + use<> {
        let scroll = self.p.scroll.clone();
        let canvas_color = self.settings_canvas();
        let edge = self.t.fg;
        let dark = self.t.dark;
        canvas(
            |_, _, _| (),
            move |area, _, window, _| {
                let offset = -f32::from(scroll.offset().y);
                let view = scroll.bounds();
                if offset <= 0. || view.top() <= area.top() || view.size.width <= px(0.) {
                    return;
                }
                let start = point(view.left(), area.top());
                let band = Bounds::from_corners(start, view.top_right());
                let column = Bounds::from_corners(start, view.bottom_right());
                let phase = (offset / 18.).min(1.);
                let amount = phase * phase * (3. - 2. * phase);
                // Keep the filter footprint stable while the first row
                // slides in. Never sample text from the adjacent sidebar.
                #[cfg(target_os = "windows")]
                window.with_content_mask(Some(ContentMask { bounds: column }), |window| {
                    window.paint_backdrop_blur(band, px(10.));
                });
                let transmission = if dark { 0.68 } else { 0.76 };
                window.paint_quad(fill(band, canvas_color.opacity(1. - amount * transmission)));
                let hair = px(1. / window.scale_factor());
                let line = Bounds::new(
                    point(band.left(), band.bottom() - hair),
                    size(band.size.width, hair),
                );
                window.paint_quad(fill(line, edge.opacity(0.085 * amount)));
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    pub fn picker_back(&self) -> Stateful<Div> {
        self.header_control(HeaderAction::PickerBack)
    }

    pub fn subpage_header(&self) -> Div {
        row()
            .w_full()
            .max_w(px(CONTENT))
            .h(px(SUBPAGE_HEIGHT))
            .gap(px(space::ROW_PAD))
            .child(self.header_control(HeaderAction::Back))
            .child(self.page_title(self.p.page.title()))
    }

    pub fn glass_caption(&self) -> Div {
        let settings = self.p.kind == Kind::Settings;
        let compact = settings && self.narrow;
        let title = if settings {
            "设置"
        } else {
            self.p.kind.title()
        };
        row()
            .relative()
            .h(px(CAPTION_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .child(
                row()
                    .flex_shrink_0()
                    .h_full()
                    .when(settings, |el| {
                        el.w(px(if compact { COMPACT_RAIL } else { RAIL }))
                    })
                    .when(settings && (!compact || !self.p.nav_search), |e| {
                        e.bg(self.rail_tint())
                    })
                    .when(compact, |el| el.justify_center())
                    .when(!compact, |el| {
                        el.pl(px(if settings {
                            RAIL_PAD
                        } else {
                            self.auxiliary_inset()
                        }))
                    })
                    .window_control_area(WindowControlArea::Drag)
                    .child(label(title, SUBTITLE, self.t.fg).font_weight(FontWeight::SEMIBOLD)),
            )
            .child(
                div()
                    .h_full()
                    .flex_1()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(self.header_control(HeaderAction::Minimize))
            .child(self.header_control(HeaderAction::Close))
    }

    pub fn compact_search(&self) -> Div {
        let button = self.interactive(
            "搜索设置",
            Action::Search,
            transparent_black(),
            transparent_black(),
            true,
        );
        let lift = self.last_hover();
        row().w_full().justify_center().child(
            button
                .active(|s| s.bg(transparent_black()))
                .relative()
                .flex()
                .justify_center()
                .items_center()
                .size(px(38.))
                .rounded_full()
                .child(self.p.capsules.surface(Shape::Compact, self.t, lift, None))
                .child(glyph("search", 18. + 1.6 * lift, self.t.fg)),
        )
    }

    pub fn search(&self) -> Stateful<Div> {
        let t = self.t;
        let focused = self.p.input.read(self.cx).focus.is_focused(self.w);
        let open = focused || !self.query.is_empty() || self.p.nav_search;
        let phase = self.p.motion.flag(Track::SearchExpansion, open, EXPAND);
        let pressure = self.control_pressure(DISMISS, open, 0., 0.);
        let scroll = (self.narrow && self.p.kind == Kind::Settings).then(|| self.p.scroll.clone());
        let field = row()
            .id("search-field")
            .debug_selector(|| "settings-search-field".into())
            .relative()
            .h_full()
            .flex_1()
            .min_w_0()
            .pl(px(RAIL_PAD))
            .pr(px(space::SM))
            .gap(px(space::SM))
            .cursor_text()
            .text_color(t.fg)
            .child(
                self.p
                    .capsules
                    .surface(Shape::Search, t, phase, scroll.clone()),
            )
            .child(glyph("search", 17., if focused { t.fg } else { t.muted }))
            .child(self.p.input.clone())
            .when(!open && phase < 0.05, |el| {
                el.child(label("Ctrl K", SHORTCUT_HINT, t.muted).flex_shrink_0())
            })
            .on_mouse_down(
                MouseButton::Left,
                self.cx.listener(|p, _: &MouseDownEvent, w, cx| {
                    p.nav_search = true;
                    w.focus(&p.input.read(cx).focus.clone(), cx);
                    cx.notify();
                }),
            );
        row()
            .id("searchbox")
            .debug_selector(|| "settings-search".into())
            .relative()
            .w_full()
            .h(px(SEARCH_HEIGHT))
            .flex_shrink_0()
            .gap(px(DISMISS_GAP * phase))
            .child(field)
            .when(phase > 0., |el| {
                // Only the reveal changes layout. During a long press the hit
                // target, gap, text and caret stay put as the circle grows.
                let button = self.interactive(
                    DISMISS,
                    Action::Clear,
                    transparent_black(),
                    transparent_black(),
                    open,
                );
                let hover = self.last_hover() * 0.62;
                let lift = hover + (1. - hover) * pressure;
                el.child(
                    button
                        .debug_selector(|| "close-search".into())
                        .active(|s| s.bg(transparent_black()))
                        .relative()
                        .rounded_full()
                        .flex()
                        .justify_center()
                        .items_center()
                        .size(px(40. * phase))
                        .opacity(phase)
                        .when(open, |button| {
                            button.on_mouse_down(
                                MouseButton::Left,
                                self.cx.listener(|p, _: &MouseDownEvent, _, cx| {
                                    p.end_drag();
                                    p.press = Some(DISMISS);
                                    cx.notify();
                                }),
                            )
                        })
                        .child(self.p.capsules.surface(Shape::Dismiss, t, lift, scroll))
                        .child(glyph("close", (16. + 2. * lift) * phase, t.fg)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, SwitchDrag};
    use gpui::{Bounds, point, px, size};
    #[test]
    fn switch_taps_drags_and_cancellation() {
        let mut g = SwitchDrag {
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(56.), px(34.))),
            down: px(14.),
            from: 0.,
            position: 0.,
            moved: false,
            on: false,
            edit: Action::Clear,
        };
        assert!(g.commit(point(px(14.), px(12.))));
        assert!(g.update(px(35.)));
        assert!(g.commit(point(px(35.), px(12.))));
        assert!(!g.commit(point(px(35.), px(70.))));
        g.update(px(17.));
        assert!(!g.commit(point(px(14.), px(12.))));
    }
}
