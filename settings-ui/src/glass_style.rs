//! Static surfaces stay neutral. The glass rim and moving highlight belong
//! to controls, while the accent colour conveys selection and focus.
use crate::{
    assets::glyph,
    components::{Style, Ui, row},
    glass_controls::TabDrag,
    liquid::{self, Control},
    material::{self, Lens},
    panel::{Action, Kind},
    settings::Page,
    theme::{PILL_RADIUS, ROW_RADIUS, mix, space},
};
use dock_ui::motion::Track;
use gpui::{prelude::*, *};
use std::{cell::Cell, rc::Rc, time::Duration};

pub(crate) fn group_fill(dark: bool) -> Hsla {
    material::card_center(dark)
}

impl Ui<'_, '_> {
    pub fn settings_canvas(&self) -> Hsla {
        material::canvas_color(self.t.dark)
    }

    pub fn rail_tint(&self) -> Hsla {
        material::rail_color(self.t.dark)
    }

    pub fn hairline(&self) -> Hsla {
        self.t.fg.opacity(if self.t.dark { 0.09 } else { 0.075 })
    }

    /// Draw only between visible rows. The first child is the paint layer
    /// and has no size in the flex layout. Conditional rows need no special
    /// trailing separator logic.
    pub fn glass_group(&self) -> Div {
        let separators = std::rc::Rc::new(std::cell::Cell::new(Vec::new()));
        let measured = separators.clone();
        let tint = self.hairline();
        self.glass_surface()
            .relative()
            .on_children_prepainted(move |rows, _, _| {
                measured.set(
                    rows.iter()
                        .skip(1)
                        .filter(|r| r.size.height > px(1.))
                        .skip(1)
                        .copied()
                        .collect(),
                );
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, w, _| {
                        let thickness = px(1. / w.scale_factor());
                        for row in separators.take() {
                            let line = Bounds::new(row.origin, size(row.size.width, thickness));
                            w.paint_quad(fill(line, tint));
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
    }

    pub fn glass_surface(&self) -> Div {
        let t = self.t;
        material::card(self.section(), t, self.w.scale_factor())
            .px(px(self.card_pad()))
            .py(px(space::XXS))
    }

    pub fn glass_button(
        &self,
        el: Stateful<Div>,
        style: Style,
        enabled: bool,
        open: bool,
    ) -> Stateful<Div> {
        let id = self.last_control.get();
        let hot = self.last_hover();
        let held = self.p.motion.flag(
            Track::Held(id),
            enabled && self.p.button_down == Some(id),
            crate::theme::SELECT,
        );
        let colors = self.t.button(style);
        let surface = mix(mix(colors.surface, colors.hover, hot), colors.pressed, held);
        let lens = Lens {
            hover: hot,
            press: held,
            selected: if open || style == Style::Selected {
                1.
            } else {
                0.
            },
        };
        // Retain the moving rim without washing out the solid accent.
        let weight = match style {
            Style::Quiet => hot.max(held),
            Style::Primary => 0.08,
            _ => 0.58,
        };
        el.relative()
            .rounded_full()
            .bg(surface)
            .border_color(if open {
                self.t.accent.opacity(0.75)
            } else {
                colors.border.unwrap_or_else(transparent_black)
            })
            .when(style == Style::Primary, |el| {
                let ink = self.t.fg;
                el.focus_visible(move |s| s.border_color(ink))
            })
            .when(enabled, |el| {
                el.active(move |s| s.bg(colors.pressed)).on_mouse_down(
                    MouseButton::Left,
                    self.cx.listener(move |p, _, _, cx| {
                        p.end_drag();
                        p.button_down = Some(id);
                        cx.notify();
                    }),
                )
            })
            .child(lens.layer(self.t, PILL_RADIUS, weight))
    }

    pub fn glass_row(&self, el: Stateful<Div>, selected: bool) -> Stateful<Div> {
        let hot = self.last_hover();
        let weight = if selected { 1. } else { hot * 0.78 };
        el.relative()
            .rounded(px(ROW_RADIUS))
            .bg(transparent_black())
            .active(|s| s.bg(transparent_black()))
            .child(Lens::rest(weight).layer(self.t, ROW_RADIUS, weight))
    }

    pub fn glass_link(&self, link: Stateful<Div>) -> Stateful<Div> {
        self.glass_button(link, Style::Quiet, true, false)
    }

    pub fn nav_icon(&self, page: Page, selection: f32) -> Svg {
        let ink = mix(self.t.muted, self.t.fg, 0.35);
        glyph(page.glyph(), 19., mix(ink, self.t.accent, selection))
    }

    pub fn tabs(&self, names: &[&'static str], filter: bool) -> Div {
        let t = self.t;
        let Some(&key) = names.first() else {
            return row();
        };
        let selected = if filter { self.p.filter } else { self.p.tab };
        let pressed = names.iter().position(|&name| self.p.press == Some(name));
        let drag = self
            .p
            .tab_drag
            .as_ref()
            .and_then(|drag| drag.preview(filter));
        let target = pressed.unwrap_or(selected).min(names.len() - 1) as f32;
        let pos = self.p.motion.value(
            Track::ControlPosition(key),
            drag.unwrap_or(target),
            if drag.is_some() {
                Duration::ZERO
            } else {
                Duration::from_millis(200)
            },
        );
        let lift = self.lift(key, pressed.is_some() || pos != target);
        let inside_card = self.p.kind == Kind::Settings && filter;
        let width = if inside_card {
            56.
        } else if filter {
            64.
        } else {
            86.
        };
        let page = if inside_card {
            group_fill(t.dark)
        } else {
            self.settings_canvas()
        };
        let lens = liquid::thumb(
            t,
            Control::Tabs {
                cell: width,
                count: names.len(),
                page,
            },
            pos,
            lift,
        );
        let count = names.len();
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let track = row()
            .relative()
            .flex_shrink_0()
            .h(px(liquid::TAB_HEIGHT))
            .px(px(liquid::TAB_INSET))
            .rounded_full()
            .bg(liquid::tab_track(t, page))
            .child(lens)
            .children(names.iter().enumerate().map(|(i, &name)| {
                let measured = bounds.clone();
                div()
                    .id(self.id())
                    .role(Role::Button)
                    .aria_label(name)
                    .focusable()
                    .tab_stop(self.p.confirm.is_none() && self.p.menu.is_none())
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(move |s| s.border_color(t.accent))
                    .cursor_pointer()
                    .debug_selector(move || name.to_owned())
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .w(px(width))
                    .h(px(30.))
                    .on_mouse_down(
                        MouseButton::Left,
                        self.cx.listener(move |p, e: &MouseDownEvent, _, cx| {
                            p.end_drag();
                            p.press = Some(name);
                            p.tab_drag =
                                Some(TabDrag::new(measured.get(), e.position.x, i, count, filter));
                            cx.notify();
                        }),
                    )
                    // Pointer releases belong to the entire rail, even when a
                    // drag returns to the cell it started in or Escape cancels it.
                    .on_click(self.cx.listener(move |p, e: &ClickEvent, w, cx| {
                        if matches!(e, ClickEvent::Keyboard(_)) {
                            cx.stop_propagation();
                            p.act(
                                if filter {
                                    Action::Filter(i)
                                } else {
                                    Action::Tab(i)
                                },
                                w,
                                cx,
                            );
                        }
                    }))
                    .aria_selected(i == selected)
                    .child(liquid::tab_label(t, name, width, i as f32 - pos, lift))
            }));
        row()
            .on_children_prepainted(move |children, _, _| {
                if let Some(rail) = children.first() {
                    bounds.set(*rail);
                }
            })
            .child(track)
    }
}
