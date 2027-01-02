//! Resolution independent surface paints for both rasterizers.
//! Every highlight runs along one closed contour, even as the Dock stretches.
use crate::frame::{DockFrame, DrawCommand};
use dock_core::{BackgroundStyle, Color, Rect, theme::ResolvedTheme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Vertical,
    Across,
    /// Top left to bottom right, weighted in normalized surface coordinates.
    Oblique,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ramp {
    pub colors: [Color; 5],
    pub direction: Direction,
}

impl Ramp {
    pub fn axis(self, rect: Rect) -> [(f32, f32); 2] {
        let (w, h) = (rect.width.max(1.), rect.height.max(1.));
        let (x, y) = match self.direction {
            Direction::Vertical => (0., h),
            Direction::Across => (w, 0.),
            // Projection t = (x / width + y / height) / 2. Unlike a direct
            // diagonal the short edge still contributes on a 30:1 capsule.
            Direction::Oblique => {
                let k = 2. * w * h / (w * w + h * h);
                (k * h, k * w)
            }
        };
        [(rect.x, rect.y), (rect.x + x, rect.y + y)]
    }
}

#[derive(Clone, Copy)]
pub struct Surface {
    pub rect: Rect,
    pub radius: f32,
    pub scale: f32,
    pub theme: ResolvedTheme,
    pub opacity: f32,
    pub accent: Color,
}

impl Surface {
    fn gradient(self, frame: &mut DockFrame, inset: f32, thickness: f32, ramp: Ramp) {
        let padding = inset * self.scale;
        let rect = self.rect.inset(padding);
        if rect.width <= 0. || rect.height <= 0. {
            return;
        }
        frame.commands.push(DrawCommand::Gradient {
            rect,
            radius: (self.radius - padding).clamp(0., rect.width.min(rect.height) * 0.5),
            width: thickness * self.scale,
            ramp,
        });
    }

    /// Paint the surface tint. Liquid Glass needs this only when composition is unavailable.
    pub fn paint(self, frame: &mut DockFrame, style: BackgroundStyle) {
        use BackgroundStyle::*;
        let dark = self.theme == ResolvedTheme::Dark;
        let a = self.opacity.clamp(0., 1.);
        if style == LiquidGlass {
            // An unavailable blur source must not turn into a clear window.
            // Keep enough pigment to separate icons from any sharp text behind.
            let base = if dark {
                Color::rgb(49, 46, 57)
            } else {
                Color::rgb(220, 217, 226)
            };
            let opacity = (193. + 49. * a).round() as u8;
            let colors = [0.09, 0.06, 0.04, 0.06, 0.09]
                .map(|t| base.mix(self.accent, t).with_alpha(opacity));
            self.gradient(
                frame,
                0.,
                0.,
                Ramp {
                    direction: Direction::Oblique,
                    colors,
                },
            );
            return;
        }
        if a == 0. {
            frame.interactive_dock_backdrop = Some((self.rect, self.radius));
            return;
        }
        let base = self.theme.background_tint_base(style);
        let white = Color::rgb(255, 255, 255);
        let ink = Color::rgb(9, 13, 26);
        let (direction, colors) = match style {
            LiquidLite => (
                Direction::Vertical,
                [
                    base.mix(white, 0.38),
                    base.mix(self.accent, 0.07),
                    base,
                    base.mix(ink, 0.04),
                    base.mix(white, 0.19),
                ],
            ),
            Aurora => {
                let hues = if dark {
                    [
                        Color::rgb(22, 97, 118),
                        Color::rgb(35, 65, 106),
                        Color::rgb(60, 49, 114),
                        Color::rgb(100, 55, 113),
                        Color::rgb(40, 56, 101),
                    ]
                } else {
                    [
                        Color::rgb(159, 233, 233),
                        Color::rgb(191, 221, 255),
                        Color::rgb(209, 196, 254),
                        Color::rgb(250, 201, 235),
                        Color::rgb(181, 212, 249),
                    ]
                };
                (Direction::Across, hues.map(|c| c.mix(self.accent, 0.10)))
            }
            ModernGlass => (
                Direction::Vertical,
                [
                    base.mix(white, 0.085),
                    base.mix(white, 0.04),
                    base,
                    base.mix(ink, 0.012),
                    base.mix(ink, 0.04),
                ],
            ),
            _ => return,
        };
        let opacity = (base.a as f32 * a).round() as u8;
        self.gradient(
            frame,
            0.,
            0.,
            Ramp {
                direction,
                colors: colors.map(|c| c.with_alpha(opacity)),
            },
        );
    }

    // Keep the middle entirely free of overlay paint. A low-alpha vertical
    // wash quantizes to visible horizontal bands across a long 8-bit surface.
    fn diffuse_lens(self, frame: &mut DockFrame, curved: bool) {
        let gain = 0.92 + 0.08 * self.opacity.clamp(0., 1.);
        let rim = |direction, light: Color, alpha: [u8; 5]| Ramp {
            direction,
            colors: alpha.map(|a| light.with_alpha(a).scale_alpha(gain)),
        };
        let light = Color::rgb(255, 255, 255);
        if curved {
            // Darken the grazing angles at the two ends. The upper and
            // lower lip catch a wider, softer reflection than the sides.
            self.gradient(
                frame,
                1.1,
                2.2,
                rim(
                    Direction::Vertical,
                    Color::rgb(0, 0, 0),
                    [12, 31, 41, 28, 19],
                ),
            );
            self.gradient(
                frame,
                1.07,
                2.14,
                rim(Direction::Oblique, light, [56, 32, 2, 23, 50]),
            );
        }
        self.gradient(
            frame,
            0.5,
            1.,
            rim(Direction::Vertical, light, [105, 28, 6, 26, 85]),
        );
    }

    /// A feathered contact edge, inset bounce and directional specular line.
    /// All widths are DIP units and remain inside the existing input margin.
    pub fn finish(self, frame: &mut DockFrame, style: BackgroundStyle, curved: bool) {
        use BackgroundStyle::*;
        if style == LiquidGlass {
            self.diffuse_lens(frame, curved);
            return;
        }
        let amount = match style {
            Frosted => 0.27 * self.opacity,
            Crystal => 0.44 * self.opacity,
            LiquidLite => 0.88 * self.opacity,
            ModernGlass => 0.40 * self.opacity,
            Aurora => 0.75 * self.opacity,
            _ => return,
        };
        if amount <= 0. {
            return;
        }
        let shadow = Color::rgb(3, 10, 26);
        let light = Color::rgb(247, 253, 255);
        let ramp = |direction: Direction, c: Color, stops: [u8; 5]| Ramp {
            colors: stops.map(|alpha| c.with_alpha(alpha).scale_alpha(amount)),
            direction,
        };
        if matches!(style, Frosted | Crystal) {
            // Keep the system blur visible through the entire interior.
            self.gradient(
                frame,
                0.48,
                0.96,
                ramp(Direction::Oblique, light, [238, 94, 21, 62, 144]),
            );
            return;
        }
        self.gradient(
            frame,
            -0.9,
            1.8,
            ramp(Direction::Vertical, shadow, [5, 11, 16, 24, 33]),
        );
        if style != ModernGlass {
            self.gradient(
                frame,
                2.35,
                2.8,
                ramp(Direction::Oblique, light, [58, 13, 1, 12, 46]),
            );
        }
        self.gradient(
            frame,
            0.54,
            1.08,
            ramp(Direction::Oblique, light, [245, 135, 37, 121, 231]),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liquid_recovery_keeps_the_body_opaque_and_all_highlights_inside() {
        for theme in [ResolvedTheme::Light, ResolvedTheme::Dark] {
            for w in [76., 520., 1217.] {
                let mut frame = DockFrame::new(w as u32 + 16, 104);
                let surface = Surface {
                    rect: Rect::new(8., 8., w, 88.),
                    radius: 38.,
                    scale: 1.25,
                    theme,
                    opacity: 0.2,
                    accent: Color::rgb(66, 110, 174),
                };
                surface.paint(&mut frame, BackgroundStyle::LiquidGlass);
                surface.finish(&mut frame, BackgroundStyle::LiquidGlass, true);
                assert_eq!(frame.commands.len(), 4);
                for (i, cmd) in frame.commands.iter().enumerate() {
                    let DrawCommand::Gradient {
                        rect, width, ramp, ..
                    } = cmd
                    else {
                        panic!("each layer must cover one continuous path");
                    };
                    if i == 0 {
                        assert!(ramp.colors.iter().all(|c| c.a >= 200));
                    } else {
                        assert!(*width > 0., "a full-width veil would band the interior");
                        assert!(rect.y + width / 2. <= surface.rect.y + 2.2 * surface.scale);
                    }
                    assert!(rect.x - width / 2. >= surface.rect.x - 0.001);
                    assert!(rect.right() + width / 2. <= surface.rect.right() + 0.001);
                    assert!(rect.y - width / 2. >= surface.rect.y - 0.001);
                    assert!(rect.bottom() + width / 2. <= surface.rect.bottom() + 0.001);
                }
            }
        }
    }

    #[test]
    fn opposing_reflections_stay_symmetric_during_stretch() {
        for w in [44.0, 125., 1037., 3800.] {
            let r = Rect::new(4., 2., w, 48.);
            let [a, b] = Ramp {
                direction: Direction::Oblique,
                colors: [Color::TRANSPARENT; 5],
            }
            .axis(r);
            let (x, y) = (b.0 - a.0, b.1 - a.1);
            let t = |u: f32, v: f32| (x * u * w + y * v * r.height) / (x * x + y * y);
            assert!((t(1., 1.) - 1.).abs() < 0.0001);
            assert!((t(1., 0.) - t(0., 1.)).abs() < 0.0001);
        }
    }
}
