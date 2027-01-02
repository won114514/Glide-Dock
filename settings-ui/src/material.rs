//! Glass is painted behind the content, in window coordinates. A change
//! in optical thickness must never change a hit target or the text baseline.
use crate::theme::{CARD_RADIUS, MODAL_RADIUS, ROW_RADIUS, Theme, mix};
use gpui::{prelude::*, *};
use std::{cell::Cell, rc::Rc};

pub fn canvas_color(dark: bool) -> Hsla {
    rgb(if dark { 0x17181b } else { 0xeff0f3 }).into()
}

pub fn rail_color(dark: bool) -> Hsla {
    let base = canvas_color(dark);
    base.blend(black().opacity(if dark { 0.19 } else { 0.037 }))
}

fn frost(dark: bool) -> Hsla {
    white().opacity(if dark { 0.059 } else { 0.64 })
}

/// For controls with a procedural track, use the same composition as
/// the host surface, rather than assuming the page underneath is white.
pub fn card_center(dark: bool) -> Hsla {
    canvas_color(dark)
        .blend(contact_color(dark, 0.20))
        .blend(frost(dark))
}

pub fn selection_wash(t: Theme) -> Hsla {
    // Keep the accent in the foreground glyph and label.
    white().opacity(if t.dark { 0.108 } else { 0.51 })
}

/// The navigation highlight slides under the rows. A single thin inner
/// reflection keeps its edges clean even when clipped by the scroll view.
pub fn paint_navigation(w: &mut Window, bounds: Bounds<Pixels>, t: Theme, radius: f32) {
    let b = Bounds::from_corners(
        w.pixel_snap_point(bounds.origin),
        w.pixel_snap_point(bounds.bottom_right()),
    );
    let r = px(radius);
    let unit = px(1. / w.scale_factor());
    w.paint_quad(fill(b, selection_wash(t)).corner_radii(r));
    w.paint_quad(
        fill(
            b,
            gradient(
                white().opacity(if t.dark { 0.045 } else { 0.34 }),
                transparent_white(),
            ),
        )
        .corner_radii(r),
    );
    w.paint_inset_shadows(b, r.into(), &bevel(t.dark, unit, 0.45));
}

fn gradient(a: Hsla, b: Hsla) -> Background {
    linear_gradient(167., linear_color_stop(a, 0.), linear_color_stop(b, 1.))
}

fn contact_color(dark: bool, opacity: f32) -> Hsla {
    black().opacity(opacity * if dark { 0.24 } else { 0.095 })
}

fn contact(t: Theme, elevation: f32, opacity: f32) -> BoxShadow {
    BoxShadow::new(px(0.), px(elevation * 0.52), contact_color(t.dark, opacity))
        .blur_radius(px(elevation * 1.65))
        .spread_radius(px(-elevation * 0.32))
}

/// Lighting stays on the inside of the silhouette. Opposing offsets
/// leave a sharp crest and a quieter, darker return along the bottom.
fn bevel(dark: bool, unit: Pixels, strength: f32) -> [BoxShadow; 2] {
    [
        BoxShadow::new(
            unit * 0.36,
            unit,
            white().opacity(strength * if dark { 0.20 } else { 0.86 }),
        )
        .inset(),
        BoxShadow::new(
            -unit * 0.35,
            -unit,
            black().opacity(strength * if dark { 0.28 } else { 0.093 }),
        )
        .inset(),
    ]
}

pub fn card(el: Div, theme: Theme, scale: f32) -> Div {
    let dark = theme.dark;
    let veil = frost(dark);
    let tilt = if dark { 0.010 } else { 0.12 };
    let [top, bottom] = bevel(dark, px(1. / scale), 0.69);
    el.rounded(px(CARD_RADIUS))
        .border_1()
        .border_color(theme.fg.opacity(if dark { 0.035 } else { 0.048 }))
        .bg(gradient(
            white().opacity(veil.a + tilt),
            white().opacity(veil.a - tilt),
        ))
        .shadow(vec![contact(theme, 3., 0.20), top, bottom])
}

pub fn located(el: Div, t: Theme, scale: f32) -> Div {
    let [top, bottom] = bevel(t.dark, px(1. / scale), 0.68);
    el.rounded(px(ROW_RADIUS))
        .bg(gradient(t.accent.opacity(0.103), t.accent.opacity(0.037)))
        .shadow(vec![top, bottom])
}

#[derive(Clone, Copy)]
pub struct Lens {
    pub hover: f32,
    pub press: f32,
    pub selected: f32,
}

impl Lens {
    pub fn rest(selected: f32) -> Self {
        Self {
            hover: 0.,
            press: 0.,
            selected,
        }
    }

    fn bounds(self, b: Bounds<Pixels>) -> Bounds<Pixels> {
        let grow = self.hover * 0.9 + self.press * 1.85;
        b.dilate(px(grow))
    }

    /// Use the local surface as the lens interior. On press the rim
    /// lifts with the lens without reflowing the surrounding flex row.
    pub fn paint(self, w: &mut Window, bounds: Bounds<Pixels>, t: Theme, radius: f32, weight: f32) {
        if weight <= 0. || bounds.is_empty() {
            return;
        }
        let b = self.bounds(bounds);
        let b = Bounds::from_corners(
            w.pixel_snap_point(b.origin),
            w.pixel_snap_point(b.bottom_right()),
        );
        let r = px(radius).min(b.size.height * 0.5).min(b.size.width * 0.5);
        let light = (self.hover * 0.5 + self.press * 0.65 + self.selected * 0.45).min(1.);
        let unit = px(1. / w.scale_factor());
        w.paint_drop_shadows(b, r.into(), &[contact(t, 1.75 + light * 2., weight * 0.42)]);
        #[cfg(target_os = "windows")]
        if self.press > 0. || self.hover > 0. {
            w.paint_glass_backdrop(
                b,
                px(0.),
                r,
                px((2. * self.hover + self.press * 5.5).min(5.5)),
            );
        }
        let wash = if self.selected > 0. {
            selection_wash(t)
        } else {
            white().opacity(if t.dark { 0.068 } else { 0.17 })
        };
        w.paint_quad(fill(b, wash.opacity(weight)).corner_radii(r));
        let gloss = if t.dark { 0.051 } else { 0.42 };
        w.paint_quad(
            fill(
                b,
                gradient(
                    white().opacity(gloss * weight * (1. + light)),
                    white().opacity(gloss * weight * 0.12),
                ),
            )
            .corner_radii(r),
        );
        // The curved top reflection and the shadow underneath already
        // separate the control from the card. Leave the sides unobstructed.
        let [crest, _] = bevel(t.dark, unit, weight * (0.56 + light * 0.24));
        w.paint_inset_shadows(b, r.into(), &[crest]);
    }

    pub fn layer(self, t: Theme, radius: f32, weight: f32) -> impl IntoElement + use<> {
        canvas(
            |_, _, _| (),
            move |b, _, w, _| {
                self.paint(w, b, t, radius, weight);
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

#[derive(Clone, Copy)]
pub enum Overlay {
    Menu,
    Dialog,
    Toast,
}

// A departing overlay releases its actions and input shield immediately.
// Retain only its outline, never a captured frame, menu entries or a command.
type PaneGeometry = (Overlay, Bounds<Pixels>);

#[derive(Default, Clone)]
pub struct LastPane(Rc<Cell<Option<PaneGeometry>>>);

impl LastPane {
    pub fn fade(&self, phase: f32, t: Theme) -> Option<Div> {
        if phase <= 0. {
            self.0.set(None);
            return None;
        }
        let (style, bounds) = self.0.get()?;
        Some(
            div().absolute().inset_0().opacity(phase * 0.6).child(
                canvas(
                    |_, _, _| (),
                    move |_, _, w, _| {
                        style.paint(w, bounds, t, phase);
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            ),
        )
    }
}

impl Overlay {
    pub fn apply<E: Styled + ParentElement>(
        self,
        el: E,
        t: Theme,
        last: &LastPane,
        phase: f32,
    ) -> E {
        let last = last.clone();
        el.bg(transparent_black())
            .border_color(transparent_black())
            .shadow(Vec::new())
            .child(
                canvas(
                    |_, _, _| (),
                    move |b, _, w, _| {
                        let b = b.dilate(px(1.));
                        last.0.set(Some((self, b)));
                        self.paint(w, b, t, phase);
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
    }

    pub(crate) fn paint(self, w: &mut Window, b: Bounds<Pixels>, t: Theme, phase: f32) {
        let (radius, blur, strength, opacity) = match self {
            Self::Menu => (CARD_RADIUS, 9., 8., 0.36),
            Self::Dialog => (MODAL_RADIUS, 10., 11., 0.62),
            Self::Toast => (CARD_RADIUS, 7., 7., 0.48),
        };
        // Keep the copied region stable during the transition. Animate
        // corner curvature, relief and highlights inside the fixed bounds.
        let b = Bounds::from_corners(
            w.pixel_snap_point(b.origin),
            w.pixel_snap_point(b.bottom_right()),
        );
        let r = px(radius + (1. - phase) * 6.)
            .min(b.size.height * 0.5)
            .min(b.size.width * 0.5);
        w.paint_drop_shadows(
            b,
            r.into(),
            &[contact(t, 6. + 5. * phase, 0.64), contact(t, 2., 0.46)],
        );
        #[cfg(target_os = "windows")]
        w.paint_glass_backdrop(b, px(blur), r, px(strength));
        let veil = mix(t.surface, white(), if t.dark { 0.023 } else { 0.9 });
        let unit = px(1. / w.scale_factor());
        w.paint_quad(
            fill(
                b,
                gradient(veil.opacity(opacity + 0.12), veil.opacity(opacity)),
            )
            .corner_radii(r)
            .border_widths(unit)
            .border_color(t.fg.opacity(0.10)),
        );
        w.paint_inset_shadows(b, r.into(), &bevel(t.dark, unit, 0.60 + phase * 0.4));
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Lens, Theme, canvas_color, card_center, point, px, selection_wash, size};

    #[test]
    fn inflation_keeps_center_and_order() {
        let b = Bounds::new(point(px(16.), px(10.)), size(px(93.), px(34.)));
        let mut previous = b;
        for p in [0., 0.25, 0.5, 0.75, 1.] {
            let grown = Lens {
                hover: p,
                press: p,
                selected: 0.,
            }
            .bounds(b);
            assert!((grown.center().x - b.center().x).abs() < px(0.001));
            assert!((grown.center().y - b.center().y).abs() < px(0.001));
            assert!(grown.size.width >= previous.size.width);
            previous = grown;
        }
    }

    #[test]
    fn surface_and_navigation_remain_neutral_across_accents() {
        for dark in [false, true] {
            let base = canvas_color(dark);
            let card = card_center(dark);
            assert!(card.to_rgb().r > base.to_rgb().r && card.to_rgb().r < 1.);
            for (accent, _) in crate::theme::ACCENTS {
                let tint = selection_wash(Theme::new(dark, accent)).to_rgb();
                assert_eq!(tint.r, tint.g);
                assert_eq!(tint.g, tint.b);
                assert!(tint.a > 0. && tint.a < 1.);
            }
        }
    }
}
