use super::{
    Control, END_SPAN, Lens, PEARL_STRAIGHT, Rgb, SLIDER_LENGTH, SLIDER_RAIL_HEIGHT, SWITCH_HEIGHT,
    SWITCH_TRAVEL, SWITCH_WIDTH, TAB_HEIGHT, TAB_INSET, button_radius, slider_size, tab_size,
};
use dock_core::{
    Rect,
    liquid_glass::{
        edge_displacement_for_bezel, effective_bezel_px, rounded_rect_gradient, rounded_rect_sdf,
        smootherstep,
    },
};

#[inline]
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

#[inline]
fn bell(x: f32) -> f32 {
    (-0.5 * x * x).exp()
}

// The silhouette already covers a fraction of the outer pixel.
// Integrate the physical width of the lip only once.
fn rim_coverage(dp: f32, scale: f32) -> f32 {
    let rim_width = (0.46 * scale).clamp(0.68, 1.08);
    let inside = (0.5 + dp - rim_width).clamp(0., 1.);
    1. - inside / (0.5 + dp).clamp(0.001, 1.)
}

/// Optical edge for glass over live UI. There is no base paint. GPUI
/// composites reflection + transmission * destination at each pixel.
/// Only the shoulder, thin lip and contact shadow affect transmission.
pub(crate) fn clear_glass(
    depth: f32,
    vertical: f32,
    scale: f32,
    lift: f32,
    dark: bool,
) -> [f32; 4] {
    let shoulder = 3.5 + 0.9 * lift;
    if depth >= shoulder || depth < -3. {
        return [0.; 4];
    }
    let dp = depth * scale;
    let cover = (0.5 + dp).clamp(0., 1.);
    let rim = rim_coverage(dp, scale);
    let curve = (1. - depth / shoulder).clamp(0., 1.);
    // A single glint on the surface. Avoid a grey inner wall between
    // the highlight and the live page, especially on a white title bar.
    let contact = if dark { 0.075 } else { 0.031 };
    let outside = (1. - cover) * contact * bell(depth.min(0.) / (0.91 + 0.24 * lift));
    let gloss = if dark {
        0.26 + 0.1 * lift
    } else {
        0.79 + 0.1 * lift
    };
    let lip = cover * rim * gloss;
    let bounce = if dark { 0.055 } else { 0.26 };
    let shoulder_light = cover * (1. - rim) * curve * curve * bounce;
    let alpha = lip + shoulder_light + outside;
    let normal = vertical.clamp(-1., 1.);
    // Let the upper and lower arcs collect a narrow reflection. Keep
    // equal transmission around the entire circumference to stay round.
    let glint = if dark {
        0.36 + 0.59 * normal * normal
    } else {
        0.995 + 0.005 * normal * normal
    };
    let reflected = lip * glint + shoulder_light * (0.995 - 0.005 * normal);
    if alpha <= 0. {
        return [0.; 4];
    }
    // Straight alpha for D3D11. Equal channels conserve the hue
    // underneath without adding an accent tint to transparent areas.
    let light = reflected / alpha;
    [light, light, light, alpha]
}

struct Optics {
    lens: Lens,
    shape: Rect,
    radius: f32,
    track: Rect,
    active: Rect,
    tint: Rgb,
    bezel: f32,
    displacement: [f32; 33],
}

impl Optics {
    fn new(lens: Lens) -> Self {
        let t = lens.inflation;
        let (width, height, track) = match lens.control {
            Control::Button { .. } => {
                let diameter = 2. * button_radius(t);
                (diameter, diameter, Rect::new(0., 0., 0., 0.))
            }
            Control::Switch => {
                const INSET: f32 = 3.;
                let pearl = SWITCH_HEIGHT - 2. * INSET;
                let stretch = 4. * lens.position * (1. - lens.position);
                (
                    pearl + PEARL_STRAIGHT + (18. + 3. * stretch) * t,
                    pearl + (12. - 1.25 * stretch) * t,
                    Rect::new(
                        -END_SPAN * 0.5 - SWITCH_TRAVEL * lens.position,
                        -SWITCH_HEIGHT * 0.5,
                        SWITCH_WIDTH,
                        SWITCH_HEIGHT,
                    ),
                )
            }
            Control::Slider => {
                let (width, height) = slider_size(t);
                let track = Rect::new(
                    -SLIDER_LENGTH * lens.position,
                    -SLIDER_RAIL_HEIGHT * 0.5,
                    SLIDER_LENGTH,
                    SLIDER_RAIL_HEIGHT,
                );
                (width, height, track)
            }
            Control::Tabs { cell, count, .. } => {
                let (width, height) = tab_size(cell, t, lens.position);
                let track = Rect::new(
                    -TAB_INSET - cell * (0.5 + lens.position),
                    -TAB_HEIGHT * 0.5,
                    cell * count as f32 + 2. * TAB_INSET,
                    TAB_HEIGHT,
                );
                (width, height, track)
            }
        };
        let bezel = effective_bezel_px(width, height, 1.);
        Self {
            lens,
            shape: Rect::new(-width * 0.5, -height * 0.5, width, height),
            radius: height * 0.5,
            track,
            active: Rect::new(track.x, track.y, -track.x, track.height),
            tint: if lens.control == Control::Switch {
                mix(lens.track, lens.accent, lens.position)
            } else {
                lens.track
            },
            bezel,
            displacement: if lens.control != Control::Slider {
                [0.; 33]
            } else {
                std::array::from_fn(|i| edge_displacement_for_bezel(i as f32 / 32., bezel, 1.))
            },
        }
    }

    // Magnify the rail through the crown. Bend the rays outwards only in
    // the last few DIP so the coloured end wraps around the shoulder.
    fn switch_sample(&self, x: f32, y: f32, nx: f32, ny: f32, depth: f32) -> Rgb {
        const SHOULDER: f32 = 5.;
        const MAX_BEND: f32 = 10.;
        let lift = self.lens.inflation;
        let edge = (1. - depth / SHOULDER).clamp(0., 1.);
        let bending = MAX_BEND * (0.54 + 0.46 * lift);
        let bend = bending * edge * edge * edge;
        let lateral = (x / self.shape.x).powi(2);
        let sx = x * 0.69 + nx * bend;
        let sy = y * (0.97 - 0.46 * lateral) + ny * bend;
        let d = rounded_rect_sdf(sx, sy, self.track, self.track.height * 0.5);
        // Project one screen pixel onto the rail using the slope of the
        // shoulder. A small spectral split follows the bent boundary only.
        let footprint = (0.9 + (3. * bending / SHOULDER) * edge * edge) / self.lens.scale;
        let outside = 0.5 + d / footprint;
        let transmitted = mix(self.tint, self.lens.page, 0.78);
        let split = 0.33 * edge * ny;
        // At rest the pearl reflects white light with a trace of rail colour.
        // Lifting it still uncovers the full refracted track.
        let frost = 1. - smootherstep(1.6 * lift);
        let normal = y / self.radius;
        let rail = mix(self.tint, [1.; 3], 0.97 * frost);
        let rail = mix(rail, [1.; 3], 0.10 - 0.085 * normal);
        std::array::from_fn(|i| {
            let amount = (outside + (i as f32 - 1.) * split).clamp(0., 1.);
            rail[i] + (transmitted[i] - rail[i]) * amount
        })
    }

    fn slider_sample(&self, x: f32, y: f32, nx: f32, ny: f32, depth: f32) -> Rgb {
        let u = (depth / self.bezel).clamp(0., 1.) * 32.;
        let i = (u as usize).min(31);
        let shift = self.displacement[i]
            + (self.displacement[i + 1] - self.displacement[i]) * (u - i as f32);
        let lift = self.lens.inflation;
        let lateral = (x / self.shape.x).powi(2);
        let radial = lateral + (y / self.radius).powi(2);
        // Magnify at the crown and flare the rail near both curved
        // end caps. The curvature changes continuously under pressure.
        let sx = x * (0.85 - 0.1 * lift + 0.08 * radial) + nx * shift * 0.68;
        let sy = y * (0.86 - 0.27 * lift - (0.10 + 0.32 * lift) * lateral + 0.04 * radial)
            + ny * shift * 0.14;
        let focus = smootherstep(lift);
        // The focus broadens near either cap. Measure this in DIP so
        // the magnified colour does not become a hard bar at high DPI.
        let footprint = 1.6 + 0.65 * lateral;
        let coverage = |rect: Rect| {
            let d = rounded_rect_sdf(sx, sy, rect, rect.height * 0.5);
            smootherstep(0.5 - d / footprint)
        };
        let track = mix(self.lens.page, self.tint, coverage(self.track));
        let sample = if self.active.width <= 0. {
            track
        } else {
            mix(track, self.lens.accent, coverage(self.active))
        };
        // At rest the surface catches light and only a hint of the rail
        // passes through. Reveal the magnified track as the grip lifts.
        let sky = if self.lens.dark { 0.81 } else { 0.72 };
        let reflection = mix(self.lens.page, [1.; 3], sky - 0.10 * y / self.radius);
        let accent =
            smootherstep(self.active.width / self.radius) * (0.5 - 0.38 * x / (-self.shape.x));
        let rest = mix(reflection, mix(self.tint, self.lens.accent, accent), 0.15);
        mix(rest, sample, 0.82 * focus)
    }

    // A segmented selection moves over a single neutral rail. Its lip
    // bends the rail ends and exposes the page above and below on lift.
    fn tab_sample(&self, x: f32, y: f32, nx: f32, ny: f32, depth: f32) -> Rgb {
        let t = self.lens.inflation;
        let u = (1. - depth / 6.).clamp(0., 1.);
        let bend = u * u * u * (5. + 5. * t);
        let sx = x * (1. - 0.08 * t) + nx * bend;
        let sy = y * (1. + t * (0.035 - 0.29 * (x / self.shape.x).powi(2))) + ny * bend;
        let d = rounded_rect_sdf(sx, sy, self.track, self.track.height * 0.5);
        let outside = (0.5 + d * self.lens.scale / (1. + 4.5 * u * u)).clamp(0., 1.);
        let reflection = if self.lens.dark { 0.135 } else { 0.57 };
        let sky = reflection * (1. - t * 0.83) * (1. - 0.25 * y / self.radius);
        let body = mix(self.tint, [1.; 3], sky);
        // The page seen through the shoulder forms a narrow, bent wedge
        // where the rail ends. Keep its colour separate from the white glint.
        let spread = 0.79 * outside * (1. - outside) * (ny - nx);
        std::array::from_fn(|i| {
            let amount = (outside + (i as f32 - 1.) * spread).clamp(0., 1.);
            body[i] + (self.lens.page[i] - body[i]) * amount
        })
    }

    fn lens_edge(&self, sample: Rgb, x: f32, nx: f32, ny: f32, depth: f32) -> Rgb {
        let rim = rim_coverage(depth * self.lens.scale, self.lens.scale);
        if rim <= 0. {
            return sample;
        }
        // Tilt the normal along the flats so the highlight flows through
        // the tangent at both ends instead of forming parallel white bars.
        let along = -x / self.shape.x;
        let light = 0.53 * nx + 0.84 * ny + 0.235 * along;
        let spec = light.abs().min(1.).powi(3);
        // Specular reflection adds light to the sampled colour. No
        // separate grey perimeter, even where it crosses the rail.
        let sheen = if self.lens.dark {
            0.10 + 0.58 * spec
        } else {
            0.18 + 0.76 * spec
        };
        mix(
            sample,
            [1.; 3],
            rim * sheen * (0.76 + 0.24 * self.lens.inflation),
        )
    }

    fn shade(&self, x: f32, y: f32, depth: f32) -> Rgb {
        let (nx, ny) = rounded_rect_gradient(x, y, self.shape, self.radius);
        let sample = match self.lens.control {
            Control::Button { .. } => unreachable!("round buttons have no rail"),
            Control::Switch => self.switch_sample(x, y, nx, ny, depth),
            Control::Slider => self.slider_sample(x, y, nx, ny, depth),
            Control::Tabs { .. } => self.tab_sample(x, y, nx, ny, depth),
        };
        // Form a shallow, directionally lit shoulder inside the rim.
        // Falloff is smooth at the crown, so the bevel does not read as
        // a second hard stroke parallel to the boundary.
        let shoulder = (1. - depth / (self.bezel * 0.44)).clamp(0., 1.);
        let sun = (-0.46 * nx - 0.89 * ny).clamp(-1., 1.);
        let glow = shoulder * shoulder * (0.09 + 0.08 * sun);
        let sample = mix(sample, [1.; 3], glow);
        self.lens_edge(sample, x, nx, ny, depth)
    }

    fn pixel(&self, x: f32, y: f32) -> [f32; 4] {
        if matches!(self.lens.control, Control::Button { .. }) {
            let depth = self.radius - x.hypot(y);
            return clear_glass(
                depth,
                y / self.radius,
                self.lens.scale,
                self.lens.inflation,
                self.lens.dark,
            );
        }
        let d = rounded_rect_sdf(x, y, self.shape, self.radius);
        let coverage = (0.5 - d * self.lens.scale).clamp(0., 1.);
        let shadow = if coverage < 1. {
            let elevation = self.lens.inflation;
            let distance = rounded_rect_sdf(x, y - 1.1, self.shape, self.radius).max(0.);
            let gain = if self.lens.control == Control::Switch {
                if self.lens.dark { 0.30 } else { 0.20 }
            } else if self.lens.dark {
                0.16
            } else {
                0.079
            };
            gain * bell(distance / (1.36 + 0.38 * elevation))
        } else {
            0.
        };
        let rgb = if coverage > 0. {
            self.shade(x, y, -d)
        } else {
            [0.; 3]
        };
        let outer = shadow * (1. - coverage);
        // GPUI's D3D11 sprite pass applies SRC_ALPHA. Supply straight
        // BGRA so a partly covered edge is not darkened a second time.
        let alpha = coverage + outer;
        if alpha <= 0. {
            return [0.; 4];
        }
        let [r, g, b] = rgb.map(|v| v * (coverage / alpha));
        [b, g, r, alpha]
    }
}

impl Lens {
    pub(super) fn rasterize(self) -> image::RgbaImage {
        let w = self.width_px;
        let h = self.height_px;
        let optics = Optics::new(self);
        image::RgbaImage::from_fn(w, h, |i, j| {
            let x = (i as f32 + 0.5 - w as f32 * 0.5) / self.scale;
            let y = (j as f32 + 0.5 - h as f32 * 0.5) / self.scale;
            let pixel = optics.pixel(x, y);
            image::Rgba(pixel.map(|c| (c * 255.).round() as u8))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use dock_core::theme::AccentColor;

    #[test]
    fn caption_and_search_edges_have_no_dark_inner_band() {
        for scale in [1., 1.25, 1.5, 2., 3., 4.] {
            for lift in [0., 0.72, 1.] {
                for y in [-1., 0., 1.] {
                    for step in -16..=48 {
                        let depth = step as f32 / 8.;
                        let [light, _, _, alpha] = clear_glass(depth, y, scale, lift, false);
                        // Compare the displayed colour on an unscrolled
                        // neutral background, including partial coverage.
                        for background in [0.90, 0.94, 1.] {
                            let change = alpha * (light - background);
                            assert!(change >= -0.032, "visible dark ring at {depth} DIP");
                            if depth >= 0.5 / scale {
                                assert!(change >= -0.009, "grey inner shoulder at {depth} DIP");
                            }
                        }
                        if depth >= 4.5 {
                            assert_eq!(alpha, 0.);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn held_slider_bends_the_track_toward_both_curved_ends() {
        let lens = Lens::new(
            Theme::new(false, AccentColor::Teal),
            Control::Slider,
            0.5,
            1.,
            1.25,
        );
        let optics = Optics::new(lens);
        for y in [-5., 5.] {
            for side in [-1., 1.] {
                let x = (optics.shape.width * 0.5 - 2.5) * side;
                let strip = optics.pixel(x, y);
                let crown = optics.pixel(5. * side, y);
                // Five DIP is beyond the magnified centreline, but the
                // curved shoulder still shows the slider's darker rail.
                assert!(crown[2] - strip[2] > 0.12, "side={side} y={y}");
            }
        }
    }

    #[test]
    fn idle_controls_show_their_rail_and_keep_the_lens_free_of_fixed_tints() {
        for dark in [false, true] {
            let theme = Theme::new(dark, AccentColor::Teal);
            let blue = Theme::new(dark, AccentColor::Blue);
            let rest = |theme, control, x| Optics::new(Lens::new(theme, control, x, 0., 1.25));
            let off = rest(theme, Control::Switch, 0.);
            let on = rest(theme, Control::Switch, 1.);
            let other = rest(blue, Control::Switch, 1.);
            for pearl in [&off, &on, &other] {
                let [b, g, r, a] = pearl.pixel(0., 0.);
                assert!(a == 1. && r.min(g).min(b) >= 0.96);
            }
            assert_ne!(off.pixel(0., 0.), on.pixel(0., 0.));
            assert_ne!(on.pixel(0., 0.), other.pixel(0., 0.));
            assert_eq!(
                off.pixel(0., 0.),
                rest(blue, Control::Switch, 0.).pixel(0., 0.)
            );
            let slider = rest(theme, Control::Slider, 0.5);
            assert_ne!(slider.pixel(-6., 0.), slider.pixel(6., 0.));
            assert_ne!(slider.pixel(-6., 0.), slider.pixel(-6., 5.));
            let tab = Control::Tabs {
                cell: 86.,
                count: 2,
                page: theme.canvas,
            };
            for lift in [0., 0.5, 1.] {
                let sprite = |theme| Lens::new(theme, tab, 0., lift, 1.25).rasterize();
                assert_eq!(sprite(theme), sprite(blue));
            }
        }
    }

    #[test]
    fn title_lenses_enlarge_without_touching_or_picking_up_accent_colour() {
        use crate::theme::CAPTION_BUTTON_WIDTH;
        for dark in [false, true] {
            let control = Control::Button {
                icon: "close",
                icon_size: 17.,
                ink: gpui::black(),
            };
            let lens = |accent, lift| Lens::new(Theme::new(dark, accent), control, 0., lift, 1.25);
            let mut last = 0.;
            for lift in [0., 0.72, 1.] {
                let current = lens(AccentColor::Blue, lift);
                let optics = Optics::new(current);
                assert!(optics.radius > last);
                assert!(2. * optics.radius < CAPTION_BUTTON_WIDTH);
                assert_eq!(optics.pixel(0., 0.), [0.; 4]);
                assert_eq!(optics.pixel(9., 0.), [0.; 4]);
                assert_eq!(
                    current.rasterize(),
                    lens(AccentColor::Teal, lift).rasterize()
                );
                last = optics.radius;
            }
        }
    }

    #[test]
    fn title_buttons_have_symmetric_edges_in_every_state() {
        for dark in [false, true] {
            let control = Control::Button {
                icon: "back",
                icon_size: 20.,
                ink: gpui::black(),
            };
            for scale in [1., 1.25, 1.5, 1.75, 2., 3., 4.] {
                for lift in [0., 0.35, 0.72, 1.] {
                    let lens = Lens::new(
                        Theme::new(dark, AccentColor::Blue),
                        control,
                        0.,
                        lift,
                        scale,
                    );
                    let optics = Optics::new(lens);
                    // Check the silhouette, the rim and the inner reflection.
                    // The upper skylight may differ from the lower half, but
                    // there must never be a bright diagonal and a dark one.
                    for inset in [-0.25, 0., 0.5, 1., 2., 3.] {
                        let r = optics.radius - inset / scale;
                        let v = r * std::f32::consts::FRAC_1_SQRT_2;
                        let a = optics.pixel(v, v);
                        let b = optics.pixel(-v, v);
                        let c = optics.pixel(v, -v);
                        let d = optics.pixel(-v, -v);
                        assert_eq!(a, b);
                        assert_eq!(c, d);
                        assert!((a[3] - optics.pixel(r, 0.)[3]).abs() < 0.0001);
                        // Compare displayed light, not unassociated RGB.
                        for bg in [0., 1.] {
                            let composite = |p: [f32; 4]| bg + (p[1] - bg) * p[3];
                            assert!((composite(a) - composite(c)).abs() < 0.06);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn tab_rim_is_one_continuous_band_on_the_outside_of_the_lens() {
        for scale in [1., 1.25, 1.5, 2., 3.] {
            for dark in [false, true] {
                let control = Control::Tabs {
                    cell: 86.,
                    count: 2,
                    page: gpui::black(),
                };
                let lens = Lens::new(Theme::new(dark, AccentColor::Teal), control, 0.5, 1., scale);
                let optics = Optics::new(lens);
                let sample = [0.35; 3];
                let edge = |dp: f32| optics.lens_edge(sample, -20., 0., -1., dp / scale)[0];
                assert!(edge(0.) >= edge(1.));
                assert!(edge(0.) > edge(2.));
                assert!(edge(1.) >= edge(2.));
                assert_eq!(edge(2.5), sample[0]);
                // At half travel, the stretched selection still clears
                // the rail vertically and both text centres symmetrically.
                assert!(optics.radius > TAB_HEIGHT * 0.5);
                assert!(optics.shape.width > tab_size(86., 1., 0.).0);
                assert_eq!(optics.track.x * -2., optics.track.width);
            }
        }
    }

    #[test]
    fn held_switch_bends_both_rail_ends_without_a_white_side_band() {
        for (pos, side) in [(0., -1.), (1., 1.)] {
            let lens = Lens::new(
                Theme::new(false, AccentColor::Teal),
                Control::Switch,
                pos,
                1.,
                2.,
            );
            let optics = Optics::new(lens);
            // Three DIP beyond the natural end of the rail, the glass
            // should still show its colour. Further out it turns into
            // the page. This transition used to occupy most of the rim.
            let end = side * END_SPAN * 0.5;
            let center = optics.pixel(0., 0.);
            let wrapped = optics.pixel(end + side * 3., 0.);
            let lip = optics.pixel(end + side * 5.75, 0.);
            assert!((wrapped[2] - center[2]).abs() < 0.04);
            assert!(
                lip[2] > wrapped[2] + 0.07,
                "pos={pos} lip={lip:?} wrapped={wrapped:?}"
            );
            assert_eq!(wrapped[3], 1.);
        }
    }
}
