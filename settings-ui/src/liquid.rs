//! Local optics for settings controls. Thumb lenses sample their own
//! tracks. Caption lenses can refract the scrolled content of this window.
mod button;
mod optics;
pub(crate) use optics::clear_glass;
mod tab_label;
pub(crate) use tab_label::tab_label;

use crate::theme::Theme;
use gpui::{
    Bounds, Global, IntoElement, Pixels, RenderImage, ScrollHandle, Styled, canvas, point, px, size,
};
use std::{collections::VecDeque, sync::Arc};

// The rail, text and curved selection share these dimensions in DIP.
pub(crate) const TAB_HEIGHT: f32 = 36.;
pub(crate) const TAB_INSET: f32 = 3.;
// Shared by the GPUI rail and the lens sampling that rail. All colours
// below the optics are resolved by the parent, including the neutral card.
pub(crate) fn tab_track(theme: Theme, page: gpui::Hsla) -> gpui::Hsla {
    crate::theme::mix(page, theme.fg, if theme.dark { 0.093 } else { 0.105 })
}

fn button_radius(lift: f32) -> f32 {
    17. + 3. * lift
}

fn tab_size(cell: f32, lift: f32, position: f32) -> (f32, f32) {
    // Broaden during travel and recover the rounded ends on arrival.
    let phase = position.abs().fract();
    let stretch = 4. * phase * (1. - phase);
    (
        cell + (10. + 10. * stretch) * lift,
        TAB_HEIGHT - 2. * TAB_INSET + (11. - 1.5 * stretch) * lift,
    )
}

const WIDTH: f32 = 70.;
const HEIGHT: f32 = 52.;
pub(crate) const SWITCH_WIDTH: f32 = 50.;
pub(crate) const SWITCH_HEIGHT: f32 = 28.;
// The horizontal straight section of the pearl adds half its length to
// each end stop. Both arcs then have the same inset as the top and bottom.
const PEARL_STRAIGHT: f32 = 4.;
const END_SPAN: f32 = SWITCH_HEIGHT + PEARL_STRAIGHT;
pub(crate) const SWITCH_TRAVEL: f32 = SWITCH_WIDTH - END_SPAN;
pub(crate) const SLIDER_LENGTH: f32 = 168.;
pub(crate) const SLIDER_RAIL_HEIGHT: f32 = 4.;
const MAX_FRAMES: usize = 32;
const MAX_BYTES: usize = 2 * 1024 * 1024;
type Rgb = [f32; 3];

/// Geometry for both the hit test and the optical surface. Only the
/// silhouette grows on press, never the track's layout or centre line.
pub(crate) fn slider_size(lift: f32) -> (f32, f32) {
    let lift = lift.clamp(0., 1.);
    (26. + 12. * lift, 18. + 8. * lift)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Control {
    Switch,
    Slider,
    Button {
        icon: &'static str,
        icon_size: f32,
        ink: gpui::Hsla,
    },
    Tabs {
        cell: f32,
        count: usize,
        page: gpui::Hsla,
    },
}

#[derive(Clone, Copy, PartialEq)]
struct Lens {
    page: Rgb,
    track: Rgb,
    accent: Rgb,
    dark: bool,
    control: Control,
    position: f32,
    inflation: f32,
    scale: f32,
    width_px: u32,
    height_px: u32,
}

impl Lens {
    fn new(theme: Theme, control: Control, position: f32, inflation: f32, scale: f32) -> Self {
        let rgb = |c: gpui::Hsla| {
            let c = c.to_rgb();
            [c.r, c.g, c.b]
        };
        let scale = scale.clamp(0.75, 4.);
        let inflation = (inflation.clamp(0., 1.) * 48.).round() / 48.;
        let position = match control {
            Control::Button { .. } => 0.,
            Control::Tabs { count, .. } => position.clamp(0., (count - 1) as f32),
            Control::Switch => (position.clamp(0., 1.) * 96.).round() / 96.,
            Control::Slider => {
                // Samples in the interior cannot reach either end.
                let x = position.clamp(0., 1.) * SLIDER_LENGTH;
                if x.min(SLIDER_LENGTH - x) >= 28. {
                    0.5
                } else {
                    (x * 4.).round() / (4. * SLIDER_LENGTH)
                }
            }
        };
        let (page, track, accent) = match control {
            // This sprite contains only the edge and SVG. It can be reused
            // on any background without baking its colour into the cache.
            Control::Button { .. } => ([0.; 3], [0.; 3], [0.; 3]),
            Control::Tabs { page, .. } => (rgb(page), rgb(tab_track(theme, page)), [0.; 3]),
            _ => (
                rgb(crate::glass_style::group_fill(theme.dark)),
                rgb(theme.track),
                rgb(theme.accent),
            ),
        };
        let width = if matches!(control, Control::Button { .. }) {
            HEIGHT
        } else {
            WIDTH
        };
        Self {
            page,
            track,
            accent,
            dark: theme.dark,
            control,
            position,
            inflation,
            scale,
            width_px: (width * scale).round() as u32,
            height_px: (HEIGHT * scale).round() as u32,
        }
    }
}

#[derive(Default)]
struct Cache {
    images: VecDeque<(Lens, Arc<RenderImage>)>,
    bytes: usize,
}
impl Global for Cache {}

impl Cache {
    fn get(
        &mut self,
        lens: Lens,
        mask: Option<&gpui::RenderImage>,
        mut retire: impl FnMut(Arc<RenderImage>),
    ) -> Arc<RenderImage> {
        if let Some(index) = self.images.iter().position(|(k, _)| *k == lens)
            && let Some(entry) = self.images.remove(index)
        {
            let image = entry.1.clone();
            self.images.push_front(entry);
            return image;
        }

        let mut pixels = lens.rasterize();
        if let Some(mask) = mask {
            button::refract_icon(&mut pixels, mask, lens);
        }
        self.bytes += pixels.len();
        while self.images.len() >= MAX_FRAMES || self.bytes > MAX_BYTES {
            let Some((_, image)) = self.images.pop_back() else {
                break;
            };
            self.bytes -= image.as_bytes(0).map_or(0, |bytes| bytes.len());
            retire(image);
        }
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]));
        self.images.push_front((lens, image.clone()));
        image
    }
}

// Match GPUI's half-toward-zero device edge rounding. Using a percentage
// top plus a separately rounded negative margin shifts the thumb at 125%.
// Equal whole-pixel padding on both sides guarantees identical centrelines,
// including when the rail and the nominal texture have opposite parity.
fn thumb_bounds(rail: Bounds<Pixels>, control: Control, pos: f32, scale: f32) -> Bounds<Pixels> {
    let edge = |p: Pixels| {
        let n = f32::from(p) * scale;
        (n.abs() - 0.5).ceil().copysign(n)
    };
    let (top, bottom) = (edge(rail.top()), edge(rail.bottom()));
    let (left, right) = (edge(rail.left()), edge(rail.right()));
    let s = scale.clamp(0.75, 4.);
    let (span, x, texture_w) = match control {
        // Keep both axes on the same device-pixel grid. A rectangular
        // hit area can have an odd width and even height on a scaled display.
        Control::Button { .. } => (bottom - top, (left + right) * 0.5, HEIGHT),
        Control::Tabs { cell, count, .. } => {
            let stride = (right - left - 2. * TAB_INSET * s) / count as f32;
            (
                stride.round(),
                left + TAB_INSET * s + (pos + 0.5) * stride,
                cell + 36.,
            )
        }
        Control::Switch => {
            let span = bottom - top + (PEARL_STRAIGHT * s).round();
            (span, left + span * 0.5 + pos * (right - left - span), WIDTH)
        }
        Control::Slider => (0., left + pos * (right - left), WIDTH),
    };
    let pad = ((HEIGHT * s - (bottom - top)) * 0.5).round();
    // Match the parity of the two end stops as well. An odd-width sprite
    // is required when a centre falls on a half pixel.
    let width = span + 2. * ((texture_w * s - span) * 0.5).round();
    Bounds::new(
        point(
            px((x - width * 0.5).round() / scale),
            px((top - pad) / scale),
        ),
        size(px(width / scale), px((bottom - top + pad * 2.) / scale)),
    )
}

pub(crate) fn thumb(
    theme: Theme,
    control: Control,
    position: f32,
    inflation: f32,
) -> impl IntoElement {
    thumb_over(theme, control, position, inflation, None)
}

pub(crate) fn thumb_over(
    theme: Theme,
    control: Control,
    position: f32,
    inflation: f32,
    scroll: Option<ScrollHandle>,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |rail, _, window, cx| {
            let scale = window.scale_factor();
            let bounds = thumb_bounds(rail, control, position, scale);
            let mut lens = Lens::new(theme, control, position, inflation, scale);
            lens.width_px = (f32::from(bounds.size.width) * scale).round() as u32;
            lens.height_px = (f32::from(bounds.size.height) * scale).round() as u32;
            // A flat title bar has no detail to refract. Once content
            // reaches it, sample the live strip before compositing the
            // transparent rim and the SVG. Drags only affect paint bounds.
            #[cfg(target_os = "windows")]
            if let Some(scroll) = &scroll
                && scroll.offset().y < px(0.)
            {
                let radius = px(button_radius(lens.inflation));
                let diameter = radius * 2.;
                let source = Bounds::new(
                    bounds.center() - point(radius, radius),
                    size(diameter, diameter),
                );
                window.paint_glass_backdrop(source, px(0.), radius, px(2.2 + 2. * lens.inflation));
            }
            #[cfg(not(target_os = "windows"))]
            let _ = &scroll;
            let mask = match control {
                Control::Button { icon, .. } => button::source(icon, cx),
                _ => None,
            };
            let mut retired = Vec::new();
            let image = cx
                .default_global::<Cache>()
                .get(lens, mask.as_deref(), |im| retired.push(im));
            for old in retired {
                // Retire across all atlases, including the window being painted.
                cx.drop_image(old, Some(window));
            }
            let _ = window.paint_image(bounds, bounds, Default::default(), image, 0, false);
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Control::{Slider, Switch};
    use dock_core::theme::AccentColor;

    #[test]
    fn rail_and_lens_share_the_device_pixel_axis_at_every_position() {
        for scale in [1., 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3., 4.] {
            for (control, width, height) in [
                (Switch, 50., 28.),
                (Slider, SLIDER_LENGTH, SLIDER_RAIL_HEIGHT),
                (
                    Control::Button {
                        icon: "back",
                        icon_size: 20.,
                        ink: gpui::black(),
                    },
                    46.,
                    48.,
                ),
                (
                    Control::Tabs {
                        cell: 86.,
                        count: 2,
                        page: gpui::white(),
                    },
                    178.,
                    36.,
                ),
            ] {
                for top in [0., 20.25, 118.5, 263.1, 321.75] {
                    let rail = Bounds::new(point(px(5.), px(top)), size(px(width), px(height)));
                    let device = |v: Pixels| (f32::from(v) * scale - 0.5).ceil();
                    for pos in [0., 0.08, 0.4, 0.58, 0.8, 1.] {
                        let thumb = thumb_bounds(rail, control, pos, scale);
                        if matches!(control, Control::Button { .. }) {
                            assert_eq!(thumb.size.width, thumb.size.height);
                            let dx = device(thumb.left()) + device(thumb.right())
                                - device(rail.left())
                                - device(rail.right());
                            assert!(dx.abs() <= 1.);
                        }
                        assert_eq!(
                            device(thumb.top()) + device(thumb.bottom()),
                            device(rail.top()) + device(rail.bottom()),
                            "scale={scale} pos={pos} top={top}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn switch_end_stops_have_even_padding_on_fractional_displays() {
        for scale in [1., 1.1, 1.25, 1.5, 1.75, 2., 2.25, 3., 4.] {
            for origin in [0., 4.5, 15.75, 115.2] {
                let rail = Bounds::new(
                    point(px(origin), px(21.)),
                    size(px(SWITCH_WIDTH), px(SWITCH_HEIGHT)),
                );
                let device = |v: Pixels| (f32::from(v) * scale - 0.5).ceil();
                let h = device(rail.bottom()) - device(rail.top());
                for pos in [0., 1.] {
                    let bounds = thumb_bounds(rail, Switch, pos, scale);
                    let center = (device(bounds.left()) + device(bounds.right())) * 0.5;
                    let to_end = if pos == 0. {
                        center - device(rail.left())
                    } else {
                        device(rail.right()) - center
                    };
                    let side = to_end - 13. * scale;
                    let top = h * 0.5 - 11. * scale;
                    assert!(
                        (side - top).abs() <= 0.251,
                        "scale={scale} pos={pos} gap={side}/{top}"
                    );
                    assert!((side - 3. * scale).abs() <= 0.751);
                }
            }
        }
    }

    #[test]
    fn hold_and_middle_of_drag_reuse_atlas_entries() {
        let theme = Theme::new(false, AccentColor::Blue);
        let mut cache = Cache::default();
        let mut get = |control, pos| {
            cache.get(Lens::new(theme, control, pos, 1., 1.25), None, |_| {
                panic!("unexpected eviction")
            })
        };
        let a = get(Slider, 0.35);
        for pos in [0.35, 0.45, 0.5, 0.65] {
            assert!(Arc::ptr_eq(&a, &get(Slider, pos)));
        }
        assert!(!Arc::ptr_eq(&a, &get(Slider, 0.03)));
        assert!(!Arc::ptr_eq(&a, &get(Slider, 1.)));
        let b = get(Switch, 1.);
        assert!(Arc::ptr_eq(&b, &get(Switch, 1.)));
        assert!(!Arc::ptr_eq(&b, &get(Switch, 0.)));
    }

    #[test]
    fn evicted_images_are_returned_for_atlas_cleanup() {
        let theme = Theme::new(true, AccentColor::Blue);
        let mut cache = Cache::default();
        let mut retired = Vec::new();
        for i in 0..40 {
            let scale = if i < 34 { 1. } else { 4. };
            let lens = Lens::new(theme, Switch, i as f32 / 40., 1., scale);
            cache.get(lens, None, |image| retired.push(image.id));
            assert!(cache.images.len() <= MAX_FRAMES);
            assert!(cache.bytes <= MAX_BYTES);
        }
        assert_eq!(retired.len() + cache.images.len(), 40);
        assert!(cache.images.iter().all(|(_, im)| !retired.contains(&im.id)));
    }

    #[test]
    fn straight_alpha_lenses_expand_without_clipping_or_shifting() {
        for dark in [false, true] {
            for control in [Slider, Switch] {
                let theme = Theme::new(dark, AccentColor::Blue);
                for scale in [1., 1.25, 1.5, 2.] {
                    let render =
                        |inflation| Lens::new(theme, control, 0.5, inflation, scale).rasterize();
                    let rest = render(0.);
                    let glass = render(1.);
                    let (w, h) = glass.dimensions();
                    assert_eq!(rest.dimensions(), (w, h));
                    let body = rest.get_pixel(w / 2, h / 2);
                    if control == Switch {
                        // The resting pearl is opaque white. The lifted lens reveals the rail.
                        assert_eq!(body[3], 255);
                        assert!(body.0[..3].iter().all(|&v| v >= 245));
                        assert!(
                            glass.get_pixel(w / 2, h / 2).0[..3]
                                .iter()
                                .any(|&v| v < 235)
                        );
                    } else {
                        assert!(body.0[..3].iter().any(|&v| v < 235));
                    }
                    let column = (w / 2) + (16. * scale) as u32;
                    assert!(rest.get_pixel(column, h / 2)[3] < 128);
                    assert_eq!(glass.get_pixel(column, h / 2)[3], 255);
                    // D3D11 multiplies RGB by alpha when it blends the image.
                    // A half-covered highlight must still carry an RGB
                    // channel brighter than its coverage, even in dark mode.
                    assert!(rest.pixels().any(|p| {
                        (100..=170).contains(&p[3]) && p.0[..3].iter().any(|&v| v > p[3])
                    }));
                    for frame in [&rest, &glass] {
                        for (x, y, p) in frame.enumerate_pixels() {
                            if x == 0 || x == w - 1 || y == 0 || y == h - 1 {
                                assert_eq!(p[3], 0);
                            }
                        }
                    }
                }
            }
        }
    }
}
