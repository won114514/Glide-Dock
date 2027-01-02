//! Shared controls. Each component binds mouse, keyboard and accessibility to one action.
use crate::{
    assets::glyph,
    fonts::UiText,
    glass_controls::{CAPTION_HEIGHT, SEARCH_HEIGHT, SUBPAGE_HEIGHT, SliderDrag},
    material::{self, Overlay},
    panel::{Action, Kind, Menu, Panel, ScrollArea},
    session::Session,
    settings::{Edit, Page, Slider},
    theme::*,
};
use dock_ui::motion::{ControlId, Track};
use gpui::{prelude::*, *};
use std::{cell::Cell, rc::Rc};

pub use crate::theme::ButtonStyle as Style;
const VALUE_WIDTH: f32 = 64.;
const FIELD_WIDTH: f32 = crate::liquid::SLIDER_LENGTH + space::LG + VALUE_WIDTH;
const KEY_WIDTH: f32 = 136.;
const COMPACT_KEY_WIDTH: f32 = 88.;
const MENU_INSET: f32 = space::TIGHT;

pub fn row() -> Div {
    div().flex().flex_row().items_center()
}
pub fn col() -> Div {
    div().flex().flex_col().min_w_0()
}
pub fn actions() -> Div {
    row().gap(px(space::SM)).flex_wrap()
}
pub fn label(text: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .text_size(px(size))
        .line_height(px((size * 1.5).ceil()))
        .text_color(color)
        .child(UiText(text.into()))
}
pub struct Ui<'a, 'b> {
    pub p: &'a Panel,
    pub w: &'a Window,
    pub cx: &'a Context<'b, Panel>,
    pub state: &'a Session,
    pub d: &'a dock_core::settings_ipc::UiBootstrap,
    pub t: Theme,
    pub width: f32,
    pub narrow: bool,
    pub slim: bool,
    pub query: &'a str,
    seq: Cell<usize>,
    pub(super) last_control: Cell<ControlId>,
    hover_phase: Cell<f32>,
}
impl<'a, 'b> Ui<'a, 'b> {
    pub fn new(p: &'a Panel, w: &'a Window, cx: &'a Context<'b, Panel>) -> Self {
        let state = p.session.read(cx);
        let size = w.viewport_size();
        let width = f32::from(size.width);
        let narrow = width < 770.;
        Self {
            p,
            w,
            cx,
            state,
            d: &state.d,
            t: state.theme(),
            width,
            narrow,
            slim: width
                - if p.kind == Kind::Settings {
                    if narrow { COMPACT_RAIL } else { RAIL }
                } else {
                    0.
                }
                < 610.,
            query: &p.input.read(cx).text,
            seq: Cell::new(0),
            last_control: Cell::new((p.page.title(), 0)),
            hover_phase: Cell::new(0.),
        }
    }
    pub fn id(&self) -> ControlId {
        let n = self.seq.get() + 1;
        self.seq.set(n);
        (self.p.page.title(), n)
    }
    pub fn text(&self, s: impl Into<SharedString>) -> Div {
        label(s, BODY, self.t.fg)
    }
    pub fn note(&self, s: impl Into<SharedString>) -> Div {
        label(s, DETAIL, self.t.muted)
    }
    pub fn content_pad(&self) -> f32 {
        if self.slim { space::LG } else { space::XXL }
    }
    // Match the centered, width-limited scroll content, including on maximized windows.
    pub fn auxiliary_inset(&self) -> f32 {
        self.content_pad().max((self.width - CONTENT) * 0.5)
    }
    pub fn card_pad(&self) -> f32 {
        if self.slim { space::MD } else { space::LG }
    }
    pub fn title(&self, s: impl Into<SharedString>) -> Div {
        label(s, TITLE, self.t.fg)
            .font_weight(FontWeight::SEMIBOLD)
            .flex_shrink_0()
            .mb(px(space::SM))
    }
    pub fn page_title(&self, s: &'static str) -> Div {
        self.title(s).line_height(px(space::XXL)).mb_0()
    }
    pub fn heading(&self, s: &'static str) -> Div {
        self.destination(
            s,
            label(s, SECTION, self.t.muted)
                .font_weight(FontWeight::SEMIBOLD)
                .ml(px(self.card_pad() + 1.))
                .mb(px(space::AFTER_SECTION))
                .flex_shrink_0(),
        )
    }
    pub fn group(&self, s: &'static str) -> Div {
        self.heading(s).mt(px(space::BETWEEN_GROUPS))
    }
    pub fn section(&self) -> Div {
        col().w_full().flex_shrink_0()
    }
    pub fn spacer(&self) -> Div {
        div().flex_1()
    }
    pub fn status(&self, s: &str, error: bool) -> Div {
        let c = if error { self.t.danger } else { self.t.accent };
        row()
            .gap(px(space::SM))
            .min_w_0()
            .px(px(space::MD))
            .py(px(space::SM))
            .child(glyph(if error { "warning" } else { "tick" }, 16., c))
            .child(
                label(
                    s.to_owned(),
                    CONTROL_TEXT,
                    if error { c } else { self.t.fg },
                )
                .min_w_0(),
            )
    }
    pub fn last_hover(&self) -> f32 {
        self.hover_phase.get()
    }

    fn nav_selected(&self, page: Page) -> bool {
        page == self.p.page.parent() && self.query.trim().is_empty()
    }

    pub fn interactive(
        &self,
        name: impl Into<SharedString>,
        a: impl Into<Action>,
        base: Hsla,
        hot: Hsla,
        enabled: bool,
    ) -> Stateful<Div> {
        let a = a.into();
        // Content is built before the rail and can gain or lose controls
        // every frame. Keep persistent links independent of that sequence.
        let i = match &a {
            Action::Page(page) => ("navigation", *page as usize),
            Action::Search => ("search", 0),
            Action::Clear => ("search", 1),
            Action::Locate(page, title) => (*title, *page as usize),
            _ => self.id(),
        };
        self.last_control.set(i);
        let t = self.t;
        // A selected row has no hover fill. Reset its track as well, or
        // leaving it with a quick click can reveal the previous hover again.
        let fade = if matches!(&a, Action::Page(page) if self.nav_selected(*page)) {
            0.
        } else {
            self.p
                .motion
                .flag(Track::Hover(i), enabled && self.p.hover == Some(i), HOVER)
        };
        self.hover_phase.set(fade);
        let click = a.clone();
        let mut el = div()
            .id(i)
            .role(Role::Button)
            .aria_label(name)
            .bg(mix(base, hot, fade))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(gpui::transparent_black())
            .flex_shrink_0();
        if !enabled {
            return el.opacity(0.48);
        }
        let focusable = self.p.confirm.is_none() && self.p.menu.is_none()
            || matches!(&a, Action::Accept | Action::Back);
        if focusable {
            el = el
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| s.border_color(t.accent))
                .on_key_down(self.cx.listener(move |p, e: &KeyDownEvent, w, cx| {
                    if matches!(e.keystroke.key.as_str(), "space" | "enter")
                        && p.menu.is_none()
                        && !e.is_held
                    {
                        cx.stop_propagation();
                        p.act(a.clone(), w, cx)
                    }
                }));
        }
        el.cursor_pointer()
            .active(move |s| s.bg(mix(hot, t.fg, 0.07)))
            .on_hover(self.cx.listener(move |p, v: &bool, _, cx| {
                if *v != (p.hover == Some(i)) {
                    p.hover = v.then_some(i);
                    cx.notify();
                }
            }))
            .on_click(self.cx.listener(move |p, _, w, cx| {
                cx.stop_propagation();
                // The click consumes the mouse-up before the root can release
                // the pressure. Escape must dismiss the newly opened menu.
                p.button_down = None;
                p.act(click.clone(), w, cx)
            }))
    }
    pub fn btn(
        &self,
        name: impl Into<SharedString>,
        style: Style,
        a: impl Into<Action>,
        enabled: bool,
    ) -> Stateful<Div> {
        let tokens = self.t.button(style);
        let name = name.into();
        let button = self.interactive(
            name.clone(),
            a,
            transparent_black(),
            transparent_black(),
            enabled,
        );
        self.glass_button(button, style, enabled, false)
            .h(px(CONTROL))
            .px(px(space::MD))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(CONTROL_TEXT))
            .when(style == Style::Primary, |el| {
                el.font_weight(FontWeight::SEMIBOLD)
            })
            .text_color(tokens.text)
            .child(UiText(name))
    }
    pub fn button(&self, s: impl Into<SharedString>, a: impl Into<Action>) -> Stateful<Div> {
        self.btn(s, Style::Plain, a, true)
    }
    pub fn primary(&self, s: impl Into<SharedString>, a: impl Into<Action>) -> Stateful<Div> {
        self.btn(s, Style::Primary, a, true)
    }
    pub fn field(
        &self,
        title: &'static str,
        hint: impl Into<SharedString>,
        control: impl IntoElement,
    ) -> Div {
        let hint = hint.into();
        let result = row()
            .justify_between()
            .gap(px(if self.slim { space::SM } else { space::INSET }))
            .flex_shrink_0()
            .min_h(px(ROW))
            .py(px(if self.slim { space::MD } else { space::ROW_PAD }))
            .when(self.slim, |r| r.flex_col().items_start())
            .child(
                col()
                    .gap(px(space::XS))
                    .child(self.text(title).font_weight(FontWeight::NORMAL))
                    .when(!hint.is_empty(), |c| c.child(self.note(hint))),
            )
            .child(control);
        self.destination(title, result)
    }
    pub fn destination(&self, title: &'static str, mut result: Div) -> Div {
        if self.p.target != Some(title) {
            return result;
        }
        // This feedback expires automatically. Preserve the measured width
        // and the first child's position when it appears or disappears.
        result = material::located(result, self.t, self.w.scale_factor());
        if self.p.target_pending {
            let weak = self.cx.weak_entity();
            result = result.on_children_prepainted(move |bounds, _, cx| {
                if let Some(b) = bounds.first().copied() {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |p, cx| {
                            if p.target_pending && p.target == Some(title) {
                                p.target_pending = false;
                                p.stop_wheel();
                                let s = &p.scroll;
                                let desired = s.offset().y + s.bounds().top() - b.top() + px(40.);
                                s.set_offset(point(
                                    px(0.),
                                    desired.min(px(0.)).max(-s.max_offset().y),
                                ));
                                cx.notify()
                            }
                        });
                    })
                }
            });
        }
        result
    }
    pub fn selection(&self, name: &'static str, on: bool) -> f32 {
        self.p.motion.flag(Track::Selection(name), on, SELECT)
    }
    pub fn toggle(
        &self,
        name: &'static str,
        on: bool,
        edit: impl Into<Action>,
        enabled: bool,
    ) -> Stateful<Div> {
        self.glass_switch(name, on, edit.into(), enabled)
    }
    pub fn switch(&self, title: &'static str, hint: &str, checked: bool, edit: Edit) -> Div {
        self.field(
            title,
            hint.to_owned(),
            self.toggle(title, checked, edit, true),
        )
    }
    pub fn select(
        &self,
        name: &'static str,
        options: Vec<(String, Action)>,
        index: usize,
        enabled: bool,
    ) -> Stateful<Div> {
        let current = options
            .get(index)
            .map_or("请选择", |x| x.0.as_str())
            .to_owned();
        let anchor = self
            .p
            .menu
            .as_ref()
            .filter(|m| m.name == name)
            .map(|m| m.anchor.clone())
            .unwrap_or_default();
        let pos = anchor.clone();
        let menu = Menu {
            name,
            options,
            anchor,
            selected: index,
            cursor: index,
        };
        let t = self.t;
        let open = self.p.menu.as_ref().is_some_and(|m| m.name == name);
        let trigger = self.interactive(
            format!("{name}，{current}"),
            Action::Menu(Box::new(menu)),
            t.surface,
            t.hover,
            enabled,
        );
        self.glass_button(trigger, Style::Plain, enabled, open)
            .debug_selector(move || name.to_owned())
            .role(Role::ComboBox)
            .aria_expanded(open)
            .aria_value(current.clone())
            .h(px(CONTROL))
            .w(px(FIELD_WIDTH))
            .max_w_full()
            .child(
                div()
                    .size_full()
                    .on_children_prepainted(move |children, window, _| {
                        // Track the complete trigger, including its border, independent of text metrics.
                        if let Some(inner) = children.first() {
                            let bounds = inner.dilate(px(1.));
                            #[cfg(test)]
                            crate::tests::record_trigger(name, bounds);
                            if pos.replace(bounds) != bounds && open {
                                // Layout can move after a resize or a font update.
                                window.on_next_frame(|w, _| w.refresh());
                            }
                        }
                    })
                    .child(
                        row()
                            .size_full()
                            .justify_between()
                            .px(px(space::MD))
                            .gap(px(space::SM))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(CONTROL_TEXT))
                                    .child(UiText(current.into())),
                            )
                            .child(glyph(if open { "up" } else { "down" }, 15., t.muted)),
                    ),
            )
    }
    pub fn choice<T: PartialEq + Copy>(
        &self,
        name: &'static str,
        hint: &str,
        values: &[(T, &str)],
        value: T,
        to_edit: fn(T) -> Edit,
        enabled: bool,
    ) -> Div {
        let index = values.iter().position(|x| x.0 == value).unwrap_or_default();
        let options = values
            .iter()
            .map(|(v, label)| (label.to_string(), Action::Edit(to_edit(*v))))
            .collect();
        self.field(
            name,
            hint.to_owned(),
            self.select(name, options, index, enabled),
        )
    }
    pub fn slider(&self, name: &'static str, slider: Slider, enabled: bool) -> Div {
        let t = self.t;
        let value = slider.value(&self.d.values);
        let (min, max, step, unit) = slider.range();
        let target = ((value - min) / (max - min)).clamp(0., 1.);
        let drag = self.p.drag.as_ref().filter(|drag| drag.slider == slider);
        let pos = self.p.motion.value(
            Track::ControlPosition(name),
            drag.map_or(target, |drag| drag.position),
            if drag.is_some() || !enabled {
                std::time::Duration::ZERO
            } else {
                SELECT
            },
        );
        // As soon as the mouse is released the lifted lens can settle
        // together with the tiny correction to the nearest tick.
        let travelling = (pos - target).abs() > 0.51 * step / (max - min);
        let inflate = self.lift(name, enabled && (self.p.press == Some(name) || travelling));
        // Include the complete grip at either endpoint. Reclaim the extra
        // hit padding from the gap so the rail and value column stay put.
        let padding = crate::liquid::slider_size(0.).0 * 0.5 + 1.;
        let hit_width = crate::liquid::SLIDER_LENGTH + 2. * padding;
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let save = bounds.clone();
        let value_label = if !enabled && slider == Slider::Opacity {
            "无背景".into()
        } else if step < 1. {
            format!("{} {unit}", (value * 100.).round() / 100.)
        } else {
            format!("{value:.0} {unit}")
        };
        let mut track = div()
            .on_children_prepainted(move |b, _, _| {
                if let Some(r) = b.first() {
                    #[cfg(test)]
                    crate::tests::record_trigger(name, *r);
                    save.set(*r)
                }
            })
            .id(self.id())
            .debug_selector(move || name.to_owned())
            .role(Role::Slider)
            .aria_label(name)
            .aria_numeric_value(value.into())
            .aria_min_numeric_value(min.into())
            .aria_max_numeric_value(max.into())
            .aria_numeric_value_step(step.into())
            .rounded(px(RADIUS))
            .border_1()
            .border_color(gpui::transparent_black())
            .w(px(hit_width))
            .ml(px(-padding))
            .h(px(30.))
            .px(px(padding - 1.))
            .flex()
            .items_center()
            .child(self.glass_slider_rail(pos, inflate));
        if enabled {
            track = track
                .focusable()
                .tab_stop(self.p.confirm.is_none() && self.p.menu.is_none())
                .cursor_pointer()
                .focus_visible(move |s| s.border_color(t.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    self.cx.listener(move |p, e: &MouseDownEvent, _, cx| {
                        p.stop_wheel();
                        p.end_drag();
                        p.press = Some(name);
                        p.drag = Some(SliderDrag::new(
                            slider,
                            bounds.get(),
                            e.position.x,
                            pos,
                            inflate,
                        ));
                        p.seek(e.position.x, cx);
                        // A press exactly on the current value changes no setting.
                        cx.notify();
                    }),
                )
                .on_key_down(self.cx.listener(move |p, e: &KeyDownEvent, w, cx| {
                    let x = match e.keystroke.key.as_str() {
                        "left" | "down" => value - step,
                        "right" | "up" => value + step,
                        "home" => min,
                        "end" => max,
                        _ => return,
                    };
                    cx.stop_propagation();
                    p.act(Edit::Number(slider, x).into(), w, cx)
                }));
            for (a, dx) in [
                (AccessibleAction::Increment, step),
                (AccessibleAction::Decrement, -step),
            ] {
                let entity = self.p.session.downgrade();
                track = track.on_a11y_action(a, move |_, _, cx| {
                    let _ = entity.update(cx, |s, cx| s.edit(Edit::Number(slider, value + dx), cx));
                });
            }
        }
        self.field(
            name,
            "",
            row()
                .w(px(FIELD_WIDTH))
                .flex_shrink_0()
                .justify_between()
                .opacity(if enabled { 1. } else { 0.48 })
                .child(track)
                .child(
                    label(value_label, CONTROL_TEXT, t.fg)
                        .w(px(VALUE_WIDTH))
                        .flex_shrink_0()
                        .text_right(),
                ),
        )
    }
    pub fn meter(&self, percent: i32) -> Div {
        let n = percent.clamp(0, 100);
        let fill = self
            .p
            .motion
            .value(Track::Progress, n as f32 / 100., SELECT);
        row()
            .gap(px(space::MD))
            .child(
                div()
                    .flex_1()
                    .h(px(7.))
                    .rounded_full()
                    .bg(self.t.fg.opacity(0.12))
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(1.), black().opacity(0.12)).inset(),
                    ])
                    .child(
                        div()
                            .h_full()
                            .w(relative(fill))
                            .bg(linear_gradient(
                                180.,
                                linear_color_stop(mix(self.t.accent, white(), 0.17), 0.),
                                linear_color_stop(self.t.accent, 1.),
                            ))
                            .rounded_full(),
                    ),
            )
            .child(self.note(format!("{n}%")))
    }
    pub fn line(&self, name: &'static str, value: impl Into<SharedString>) -> Div {
        self.destination(
            name,
            row()
                .gap(px(space::MD))
                .py(px(space::ROW_PAD))
                .flex_shrink_0()
                .child(
                    self.note(name)
                        .w(px(if self.slim {
                            COMPACT_KEY_WIDTH
                        } else {
                            KEY_WIDTH
                        }))
                        .flex_shrink_0(),
                )
                .child(
                    label(value, CONTROL_TEXT, self.t.fg)
                        .flex_1()
                        .min_w_0()
                        .text_left(),
                ),
        )
    }
    fn scrolling_column(&self, area: ScrollArea) -> Stateful<Div> {
        let (id, line) = match area {
            ScrollArea::Content => ("content-scroll", px(BODY_LINE)),
            ScrollArea::Rail => ("rail-links", px(BODY_LINE)),
            ScrollArea::Menu => ("menu-options", px(CONTROL_LINE)),
        };
        col()
            .id(id)
            .flex_1()
            .min_h_0()
            .line_height(line)
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(area.handle(self.p))
            .capture_scroll(
                self.cx
                    .listener(move |p, e, _, cx| p.on_wheel(area, e, line, cx)),
            )
            .capture_any_mouse_down(self.cx.listener(|p, _, _, _| p.stop_wheel()))
    }

    fn nav(&self) -> Div {
        let t = self.t;
        let compact = self.narrow && !self.p.nav_search;
        let radius = ROW_RADIUS;
        let mut nav = col()
            .w(px(if compact { COMPACT_RAIL } else { RAIL }))
            .h_full()
            .bg(self.rail_tint())
            .flex_shrink_0()
            .px(px(if compact { space::SM } else { RAIL_PAD }))
            .pb(px(space::LG))
            .gap(px(space::XS));
        nav = if compact {
            nav.child(self.compact_search())
        } else {
            nav.child(self.search())
        };
        const HEIGHT: f32 = 38.;
        const GAP: f32 = space::XS;
        const SEPARATOR_MARGIN: f32 = space::SM;
        let mut links = col().relative().flex_shrink_0().gap(px(GAP));
        let mut top = 0.;
        let mut stops = [0.; Page::NAV.len()];
        let mut target = 0.;
        let highlight = self.query.trim().is_empty();
        for (index, page) in Page::NAV.into_iter().enumerate() {
            let selected = self.nav_selected(page);
            let fraction = self
                .p
                .motion
                .flag(Track::Selection(page.title()), selected, EXPAND);
            let bg = transparent_black();
            if page == Page::Diagnostics {
                let hairline = 1. / self.w.scale_factor();
                top += hairline + 2. * SEPARATOR_MARGIN + GAP;
                links = links.child(
                    div()
                        .h(px(hairline))
                        .bg(self.hairline())
                        .mx(px(if compact { space::XS } else { RAIL_PAD }))
                        .my(px(SEPARATOR_MARGIN))
                        .flex_shrink_0(),
                )
            }
            stops[index] = top;
            if selected {
                target = top;
            }
            top += HEIGHT + GAP;
            links = links.child(
                self.interactive(
                    page.title(),
                    Action::Page(page),
                    bg,
                    t.fg.opacity(0.05),
                    true,
                )
                .debug_selector(move || page.title().to_owned())
                .relative()
                .flex()
                .h(px(HEIGHT))
                .items_center()
                .rounded(px(radius))
                .active(move |s| s.bg(if selected { bg } else { t.fg.opacity(0.055) }))
                .gap(px(space::SM))
                .when(compact, |el| el.justify_center())
                .when(!compact, |el| el.px(px(RAIL_PAD - 1.)))
                .aria_selected(selected)
                .child(self.nav_icon(page, fraction))
                .when(!compact, |l| {
                    let ink = mix(t.fg, t.accent, fraction * 0.78);
                    l.child(label(page.title(), BODY, ink))
                })
                .when(
                    page == Page::About && self.d.announcements_view.unread_count > 0,
                    |l| {
                        l.child(
                            div()
                                .size(px(5.))
                                .rounded_full()
                                .bg(t.accent)
                                .when(compact, |badge| badge.absolute().top(px(5.)).right(px(5.))),
                        )
                    },
                ),
            );
        }
        // Animate a single offset in the scrolling column. Text and icon
        // colour fades must never pull the highlight toward a previous page.
        let links = if highlight {
            let y = self.p.motion.value(Track::Navigation, target, EXPAND);
            // Keep travel speed independent of the larger gap at the divider.
            // Map the offset to actual prepainted rows so fractional DPI
            // rounding and sidebar scroll cannot move the lens off its row.
            let next = stops.partition_point(|&s| s < y).clamp(1, stops.len() - 1);
            let between = (y - stops[next - 1]) / (stops[next] - stops[next - 1]);
            let measured = Rc::new(Cell::new(None));
            let paint = measured.clone();
            let links = links.on_children_prepainted(move |rows, _, _| {
                let mut items = rows.iter().filter(|r| r.size.height > px(2.));
                #[cfg(test)]
                for (page, bounds) in Page::NAV.into_iter().zip(items.clone()) {
                    crate::tests::record_trigger(page.title(), *bounds);
                }
                if let Some(mut bounds) = items.nth(next - 1).copied()
                    && let Some(end) = items.next()
                {
                    bounds.origin.y += (end.top() - bounds.top()) * between;
                    bounds.size.height += (end.size.height - bounds.size.height) * between;
                    measured.set(Some(bounds));
                }
            });
            col()
                .relative()
                .flex_shrink_0()
                .child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            if let Some(bounds) = paint.take() {
                                material::paint_navigation(window, bounds, t, radius);
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .child(links)
        } else {
            links
        };
        nav.child(
            self.scrolling_column(ScrollArea::Rail)
                .mt(px(space::SM))
                .child(links),
        )
        .when(!compact, |n| {
            n.child(self.note(format!("v{}", self.d.app_version)))
        })
    }
    fn popup(&self, menu: &Menu) -> Stateful<Div> {
        let t = self.t;
        let bounds = menu_bounds(
            menu.anchor.get(),
            self.w.viewport_size(),
            menu.options.len(),
        );
        // Only the list scrolls. The backdrop is a sibling so it stays
        // aligned with the viewport and does not shift scroll_to_item().
        let list =
            self.scrolling_column(ScrollArea::Menu)
                .children(menu.options.iter().enumerate().map(|(i, (label, action))| {
                    let selected = i == menu.selected;
                    let cursor = i == menu.cursor;
                    let row = self.interactive(
                        label.clone(),
                        action.clone(),
                        transparent_black(),
                        transparent_black(),
                        true,
                    );
                    self.glass_row(row, cursor)
                        .role(Role::ListBoxOption)
                        .aria_selected(selected)
                        .when(cursor, |d| d.aria_active_descendant())
                        .flex()
                        .items_center()
                        .h(px(CONTROL))
                        .px(px(space::ROW_PAD))
                        .gap(px(space::SM))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .child(UiText(label.clone().into())),
                        )
                        .when(selected, |el| el.child(glyph("tick", 16., t.accent)))
                }));
        let menu = col()
            .id("menu")
            .role(Role::ListBox)
            .aria_label(menu.name)
            .absolute()
            .top(bounds.top())
            .left(bounds.left())
            .w(bounds.size.width)
            .h(bounds.size.height)
            .text_size(px(CONTROL_TEXT))
            .line_height(px(CONTROL_LINE))
            .border_1();
        Overlay::Menu
            .apply(
                menu,
                t,
                &self.p.popup_pane,
                self.p.motion.enter(Track::Popup, POPUP),
            )
            .p(px(MENU_INSET - 1.))
            .opacity(self.p.motion.overlay_opacity(Track::Popup))
            .occlude()
            .child(list)
    }
    fn dialog(&self, title: &'static str, body: &'static str) -> Stateful<Div> {
        let t = self.t;
        let dialog = col()
            .id("confirmation")
            .role(Role::Dialog)
            .aria_label(title)
            .occlude()
            .w(px((self.width - 36.).min(396.)))
            .p(px(space::XL))
            .gap(px(space::MD))
            .border_1();
        Overlay::Dialog
            .apply(
                dialog,
                t,
                &self.p.popup_pane,
                self.p.motion.enter(Track::Popup, POPUP),
            )
            .opacity(self.p.motion.overlay_opacity(Track::Popup))
            .child(label(title, DIALOG_TITLE, t.fg).font_weight(FontWeight::SEMIBOLD))
            .child(self.note(body))
            .child(
                actions()
                    .justify_end()
                    .mt(px(space::SM))
                    .child(self.button("取消", Action::Back))
                    .child(self.btn("确认", Style::Danger, Action::Accept, true)),
            )
    }
    fn scrollbar(&self) -> Stateful<Div> {
        let scroll = self.p.scroll.clone();
        let grabbed = self.p.scroll_grab.is_some();
        let phase = self.p.motion.flag(
            Track::Button("content-scrollbar"),
            grabbed || self.p.scrollbar_hover,
            SELECT,
        );
        let track = self.t.muted.opacity(0.28 + 0.39 * phase);
        div()
            .id("scrollbar")
            .on_hover(self.cx.listener(|p, entered: &bool, _, cx| {
                p.scrollbar_hover = *entered;
                cx.notify();
            }))
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(12.))
            .on_mouse_down(
                MouseButton::Left,
                self.cx
                    .listener(|p, e: &MouseDownEvent, _, cx| p.scroll_to(e.position.y, cx)),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        if let Some((top, height, _)) = crate::panel::scroll_thumb(&scroll) {
                            let radius = px(2. + phase * 1.5);
                            let thumb = Bounds::new(
                                point(bounds.center().x - radius, top),
                                size(radius * 2., height),
                            );
                            window.paint_quad(fill(thumb, track).corner_radii(radius));
                        }
                    },
                )
                .size_full(),
            )
    }
    pub fn render(&self) -> Stateful<Div> {
        let p = self.p;
        let t = self.t;
        let settings = p.kind == Kind::Settings;
        let mut root = col()
            .id("root")
            .role(Role::Application)
            .aria_label(p.kind.title())
            .track_focus(&p.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(self.settings_canvas())
            .text_color(t.fg)
            .font_family("Segoe UI")
            .text_size(px(BODY))
            .line_height(px(BODY_LINE))
            .capture_key_down(self.cx.listener(Panel::capture_navigation_key))
            .on_key_down(self.cx.listener(Panel::keys))
            .on_mouse_move(self.cx.listener(|p, e: &MouseMoveEvent, w, cx| {
                if p.dragging_control() || p.scroll_grab.is_some() {
                    if !e.dragging() {
                        p.end_drag();
                        w.refresh()
                    } else if let Some(gesture) = &mut p.tab_drag {
                        if gesture.update(e.position.x) {
                            cx.notify();
                        }
                    } else if let Some(gesture) = &mut p.switch_drag {
                        if gesture.update(e.position.x) {
                            cx.notify();
                        }
                    } else if p.scroll_grab.is_some() {
                        p.scroll_to(e.position.y, cx);
                    } else {
                        p.seek(e.position.x, cx)
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                self.cx.listener(|p, e: &MouseUpEvent, w, cx| {
                    p.release_controls(e.position, w, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                self.cx.listener(|p, e: &MouseUpEvent, w, cx| {
                    p.release_controls(e.position, w, cx);
                }),
            );
        let short_notice = p.kind.short_notice(self.state);
        let pad = self.content_pad();
        let subpage = settings && p.page != p.page.parent() && self.query.trim().is_empty();
        let search_bar = settings && self.narrow && p.nav_search;
        let rail_width = if search_bar {
            0.
        } else if self.narrow {
            COMPACT_RAIL
        } else {
            RAIL
        };
        let top = CAPTION_HEIGHT
            + if search_bar {
                SEARCH_HEIGHT + space::SM
            } else {
                0.
            };
        let header = top + if subpage { SUBPAGE_HEIGHT } else { 0. };
        let page_opacity = p.motion.page_opacity();
        let content = if settings {
            self.settings()
        } else {
            self.auxiliary()
        };
        let scroll = self
            .scrolling_column(ScrollArea::Content)
            .h_full()
            // Paint scrolled content behind the shared glass title bar.
            // Freeze wheel and touchpad momentum during control drags.
            .paint_overflow_top(px(header))
            .when(p.dragging_control(), |area| area.overflow_y_hidden())
            .items_center()
            .px(px(pad))
            .child(
                col()
                    .w_full()
                    .max_w(px(if short_notice { 456. } else { CONTENT }))
                    .flex_shrink_0()
                    .opacity(page_opacity)
                    .pt(px(if subpage {
                        0.
                    } else if settings {
                        space::XXS
                    } else {
                        space::XS
                    }))
                    .pb(px(if short_notice { space::MD } else { space::XXL }))
                    .when(short_notice, |body| {
                        body.min_h(self.w.viewport_size().height - px(header))
                            .justify_center()
                    })
                    .child(content),
            );
        // Reserve the same layout height as the overlaid controls. Only
        // rendering extends above the viewport, not scrolling or hit tests.
        root = root.child(div().h(px(top)).flex_shrink_0());
        root = root.child(
            row()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .when(settings && !search_bar, |r| r.child(self.nav()))
                .child(
                    row()
                        .relative()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .when(subpage, |v| v.pt(px(SUBPAGE_HEIGHT)))
                        .child(scroll)
                        .child(self.scrollbar()),
                ),
        );
        let overlay = col()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .child(self.glass_caption().block_mouse_except_scroll())
            .when(search_bar, |bar| {
                bar.child(
                    row()
                        .px(px(pad))
                        .pb(px(space::SM))
                        .block_mouse_except_scroll()
                        .child(div().flex_1().min_w_0().child(self.search())),
                )
            })
            .when(subpage, |bar| {
                bar.child(
                    col()
                        .ml(px(rail_width))
                        .px(px(pad))
                        .items_center()
                        .block_mouse_except_scroll()
                        .opacity(page_opacity)
                        .child(self.subpage_header()),
                )
            });
        root = root.child(self.header_backdrop()).child(overlay);
        if p.kind == Kind::Fonts && !p.selected.is_empty() {
            root = root.child(self.batch())
        }
        for (name, active, pane) in [
            ("toast-pane", self.state.toast.is_some(), &p.toast_pane),
            (
                "popup-pane",
                p.menu.is_some() || p.confirm.is_some(),
                &p.popup_pane,
            ),
        ] {
            let phase = p.motion.flag(Track::Button(name), active, POPUP);
            if !active && let Some(fade) = pane.fade(phase, t) {
                root = root.child(fade);
            }
        }
        if let Some((text, error)) = &self.state.toast {
            let toast = div()
                .absolute()
                .opacity(self.p.motion.overlay_opacity(Track::Toast))
                .bottom(px(20.))
                .right(px(24.))
                .max_w(px(self.width - 48.))
                .border_1();
            root = root.child(
                Overlay::Toast
                    .apply(toast, t, &p.toast_pane, p.motion.enter(Track::Toast, POPUP))
                    .child(self.status(text, *error)),
            );
        }
        if let Some(menu) = &p.menu {
            root = root
                .child(
                    div()
                        .id("shield")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            self.cx.listener(|p, _, w, cx| {
                                cx.stop_propagation();
                                p.act(Action::Back, w, cx)
                            }),
                        ),
                )
                .child(self.popup(menu));
        }
        if let Some((title, detail, _)) = &p.confirm {
            root = root.child(
                row()
                    .id("dimmer")
                    .absolute()
                    .inset_0()
                    .justify_center()
                    .occlude()
                    .bg(t.scrim.opacity(self.p.motion.enter(Track::Popup, POPUP)))
                    .child(self.dialog(title, detail)),
            )
        }
        root
    }
}

// Open toward the larger free area when the entire list will not fit below.
// Even on its first animation frame, the list stays outside the trigger.
pub(crate) fn menu_bounds(
    anchor: Bounds<Pixels>,
    viewport: Size<Pixels>,
    count: usize,
) -> Bounds<Pixels> {
    let edge = px(space::SM);
    let gap = px(space::TIGHT);
    let width = anchor.size.width.min(viewport.width - edge * 2.);
    let x = anchor.left().clamp(edge, viewport.width - edge - width);
    let desired = px((count as f32 * CONTROL + 2. * MENU_INSET).min(286.));
    let below = viewport.height - edge - anchor.bottom() - gap;
    let above = anchor.top() - gap - edge;
    let (y, h) = if desired <= below || below >= above {
        (anchor.bottom() + gap, desired.min(below))
    } else {
        let h = desired.min(above);
        (anchor.top() - gap - h, h)
    };
    Bounds::new(point(x, y), size(width, h))
}
