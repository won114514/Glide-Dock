//! Modern aurora-silk desktop wallpaper generation with Bayer dithering.

use dock_core::theme::ResolvedTheme;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Paint, Path, PathBuilder, Pixmap,
    Point, PremultipliedColorU8, RadialGradient, SpreadMode, Transform,
};

use crate::painter;

/// Generates a modern, anti-banded aurora-silk desktop wallpaper.
#[must_use]
pub fn generate_wallpaper(width: u32, height: u32, theme: ResolvedTheme) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }
    let mut pixmap = Pixmap::new(width, height)?;
    let (w, h) = (width as f32, height as f32);

    paint_base_gradient(&mut pixmap, w, h, theme);
    paint_ambient_glows(&mut pixmap, w, h, theme);
    paint_silk_ribbons(&mut pixmap, w, h, theme);
    paint_vignette(&mut pixmap, w, h, theme);
    apply_ordered_dithering(&mut pixmap);

    Some(pixmap)
}

fn paint_base_gradient(pixmap: &mut Pixmap, w: f32, h: f32, theme: ResolvedTheme) {
    let stops = match theme {
        ResolvedTheme::Dark => vec![
            GradientStop::new(0.0, Color::from_rgba8(8, 12, 24, 255)),
            GradientStop::new(0.55, Color::from_rgba8(14, 22, 42, 255)),
            GradientStop::new(1.0, Color::from_rgba8(10, 15, 30, 255)),
        ],
        ResolvedTheme::Light => vec![
            GradientStop::new(0.0, Color::from_rgba8(240, 245, 253, 255)),
            GradientStop::new(0.52, Color::from_rgba8(229, 238, 250, 255)),
            GradientStop::new(1.0, Color::from_rgba8(242, 236, 250, 255)),
        ],
    };
    if let Some(shader) = LinearGradient::new(
        Point::from_xy(0.0, 0.0),
        Point::from_xy(w * 0.25, h),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) && let Some(rect) = painter::rect(dock_core::Rect::new(0.0, 0.0, w, h))
    {
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn paint_ambient_glows(pixmap: &mut Pixmap, w: f32, h: f32, theme: ResolvedTheme) {
    let blooms: &[(f32, f32, f32, Color)] = match theme {
        ResolvedTheme::Dark => &[
            (0.16, 0.26, 0.56, Color::from_rgba8(16, 168, 178, 66)),
            (0.84, 0.22, 0.54, Color::from_rgba8(112, 82, 248, 72)),
            (0.52, 0.80, 0.58, Color::from_rgba8(38, 122, 240, 74)),
            (0.12, 0.84, 0.42, Color::from_rgba8(20, 184, 184, 52)),
            (0.90, 0.78, 0.44, Color::from_rgba8(216, 98, 178, 48)),
        ],
        ResolvedTheme::Light => &[
            (0.16, 0.24, 0.56, Color::from_rgba8(96, 165, 250, 72)),
            (0.84, 0.20, 0.52, Color::from_rgba8(167, 139, 250, 68)),
            (0.52, 0.82, 0.56, Color::from_rgba8(45, 212, 191, 68)),
            (0.12, 0.82, 0.42, Color::from_rgba8(59, 130, 246, 58)),
            (0.90, 0.78, 0.44, Color::from_rgba8(249, 168, 212, 60)),
        ],
    };
    let blend = match theme {
        ResolvedTheme::Dark => BlendMode::Screen,
        ResolvedTheme::Light => BlendMode::SourceOver,
    };
    for &(nx, ny, radius_frac, color) in blooms {
        let center = Point::from_xy(w * nx, h * ny);
        let radius = w.max(h) * radius_frac;
        let mid = with_alpha(color, color.alpha() * 0.40);
        let zero = with_alpha(color, 0.0);
        if let Some(shader) = RadialGradient::new(
            center,
            0.0,
            center,
            radius,
            vec![
                GradientStop::new(0.0, color),
                GradientStop::new(0.5, mid),
                GradientStop::new(1.0, zero),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) && let Some(rect) = painter::rect(dock_core::Rect::new(0.0, 0.0, w, h))
        {
            let paint = Paint {
                shader,
                blend_mode: blend,
                anti_alias: true,
                ..Paint::default()
            };
            pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }
}

struct RibbonSpec {
    top_points: [(f32, f32); 4],
    bottom_points: [(f32, f32); 4],
    grad_start: (f32, f32),
    grad_end: (f32, f32),
    stops: [(f32, [u8; 4]); 4],
    blend: BlendMode,
}

fn paint_silk_ribbons(pixmap: &mut Pixmap, w: f32, h: f32, theme: ResolvedTheme) {
    // Cross-ribbon feathered gradients (0 -> luminous fold crest -> soft fade -> 0)
    // prevent hard vector edges while sweeping vivid color folds behind the Dock.
    let ribbons = match theme {
        ResolvedTheme::Dark => [
            // Broad sweeping aurora veil in the upper-mid canvas.
            RibbonSpec {
                top_points: [(-0.08, 0.14), (0.28, -0.04), (0.68, 0.42), (1.08, 0.12)],
                bottom_points: [(1.08, 0.56), (0.64, 0.80), (0.26, 0.42), (-0.08, 0.62)],
                grad_start: (0.45, 0.06),
                grad_end: (0.52, 0.66),
                stops: [
                    (0.0, [20, 184, 184, 0]),
                    (0.24, [20, 184, 184, 62]),
                    (0.62, [99, 102, 241, 44]),
                    (1.0, [124, 92, 252, 0]),
                ],
                blend: BlendMode::Screen,
            },
            // Luminous teal-cobalt silk fold sweeping diagonally across the Dock band.
            RibbonSpec {
                top_points: [(-0.08, 0.72), (0.26, 0.48), (0.66, 0.88), (1.08, 0.56)],
                bottom_points: [(1.08, 1.04), (0.64, 1.12), (0.28, 0.90), (-0.08, 1.06)],
                grad_start: (0.38, 0.56),
                grad_end: (0.46, 1.04),
                stops: [
                    (0.0, [20, 184, 184, 0]),
                    (0.18, [34, 211, 238, 108]),
                    (0.56, [43, 132, 246, 84]),
                    (1.0, [59, 130, 246, 0]),
                ],
                blend: BlendMode::Screen,
            },
            // Counter-sweeping violet-rose silk fold intersecting behind the right Dock wing.
            RibbonSpec {
                top_points: [(-0.08, 0.96), (0.30, 0.78), (0.68, 0.50), (1.08, 0.66)],
                bottom_points: [(1.08, 1.08), (0.66, 0.96), (0.34, 1.12), (-0.08, 1.16)],
                grad_start: (0.62, 0.56),
                grad_end: (0.68, 1.06),
                stops: [
                    (0.0, [139, 92, 246, 0]),
                    (0.16, [167, 139, 250, 118]),
                    (0.54, [244, 114, 182, 68]),
                    (1.0, [124, 92, 252, 0]),
                ],
                blend: BlendMode::Screen,
            },
            // Delicate cyan highlight thread cresting right behind the Dock glass.
            RibbonSpec {
                top_points: [(-0.06, 0.64), (0.34, 0.86), (0.72, 0.64), (1.06, 0.82)],
                bottom_points: [(1.06, 0.98), (0.70, 0.88), (0.34, 1.06), (-0.06, 0.88)],
                grad_start: (0.36, 0.70),
                grad_end: (0.40, 0.98),
                stops: [
                    (0.0, [56, 189, 248, 0]),
                    (0.18, [103, 232, 249, 76]),
                    (0.52, [59, 130, 246, 46]),
                    (1.0, [30, 64, 175, 0]),
                ],
                blend: BlendMode::Screen,
            },
        ],
        ResolvedTheme::Light => [
            // Soft upper sky watercolor veil.
            RibbonSpec {
                top_points: [(-0.08, 0.14), (0.28, -0.04), (0.68, 0.40), (1.08, 0.12)],
                bottom_points: [(1.08, 0.54), (0.64, 0.78), (0.26, 0.40), (-0.08, 0.60)],
                grad_start: (0.45, 0.06),
                grad_end: (0.52, 0.64),
                stops: [
                    (0.0, [96, 165, 250, 0]),
                    (0.24, [96, 165, 250, 62]),
                    (0.62, [167, 139, 250, 46]),
                    (1.0, [249, 168, 212, 0]),
                ],
                blend: BlendMode::SourceOver,
            },
            // Aqua-to-sky silk wave sweeping behind the light glass bar.
            RibbonSpec {
                top_points: [(-0.08, 0.72), (0.26, 0.48), (0.66, 0.86), (1.08, 0.56)],
                bottom_points: [(1.08, 1.04), (0.64, 1.12), (0.28, 0.90), (-0.08, 1.06)],
                grad_start: (0.38, 0.56),
                grad_end: (0.46, 1.04),
                stops: [
                    (0.0, [45, 212, 191, 0]),
                    (0.18, [20, 184, 166, 118]),
                    (0.56, [59, 130, 246, 86]),
                    (1.0, [99, 102, 241, 0]),
                ],
                blend: BlendMode::SourceOver,
            },
            // Lavender-rose watercolor fold intersecting behind the right wing.
            RibbonSpec {
                top_points: [(-0.08, 0.96), (0.30, 0.76), (0.68, 0.48), (1.08, 0.64)],
                bottom_points: [(1.08, 1.08), (0.66, 0.96), (0.34, 1.12), (-0.08, 1.16)],
                grad_start: (0.62, 0.54),
                grad_end: (0.68, 1.06),
                stops: [
                    (0.0, [167, 139, 250, 0]),
                    (0.16, [139, 92, 246, 108]),
                    (0.54, [244, 114, 182, 74]),
                    (1.0, [249, 168, 212, 0]),
                ],
                blend: BlendMode::SourceOver,
            },
            // Luminous sky-teal sheen across the Dock band.
            RibbonSpec {
                top_points: [(-0.06, 0.64), (0.34, 0.86), (0.72, 0.64), (1.06, 0.82)],
                bottom_points: [(1.06, 0.98), (0.70, 0.88), (0.34, 1.06), (-0.06, 0.88)],
                grad_start: (0.36, 0.70),
                grad_end: (0.40, 0.98),
                stops: [
                    (0.0, [56, 189, 248, 0]),
                    (0.18, [56, 189, 248, 86]),
                    (0.54, [96, 165, 250, 52]),
                    (1.0, [224, 242, 254, 0]),
                ],
                blend: BlendMode::SourceOver,
            },
        ],
    };

    for ribbon in &ribbons {
        let Some(path) = build_ribbon_path(w, h, ribbon) else {
            continue;
        };
        let stops = ribbon
            .stops
            .iter()
            .map(|&(pos, rgba)| {
                GradientStop::new(pos, Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]))
            })
            .collect();
        let Some(shader) = LinearGradient::new(
            Point::from_xy(w * ribbon.grad_start.0, h * ribbon.grad_start.1),
            Point::from_xy(w * ribbon.grad_end.0, h * ribbon.grad_end.1),
            stops,
            SpreadMode::Pad,
            Transform::identity(),
        ) else {
            continue;
        };
        let paint = Paint {
            shader,
            blend_mode: ribbon.blend,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn build_ribbon_path(w: f32, h: f32, ribbon: &RibbonSpec) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let t = ribbon.top_points;
    let b = ribbon.bottom_points;
    builder.move_to(w * t[0].0, h * t[0].1);
    builder.cubic_to(
        w * t[1].0,
        h * t[1].1,
        w * t[2].0,
        h * t[2].1,
        w * t[3].0,
        h * t[3].1,
    );
    builder.line_to(w * b[0].0, h * b[0].1);
    builder.cubic_to(
        w * b[1].0,
        h * b[1].1,
        w * b[2].0,
        h * b[2].1,
        w * b[3].0,
        h * b[3].1,
    );
    builder.close();
    builder.finish()
}

fn paint_vignette(pixmap: &mut Pixmap, w: f32, h: f32, theme: ResolvedTheme) {
    let center = Point::from_xy(w * 0.5, h * 0.5);
    let vignette = match theme {
        ResolvedTheme::Dark => Color::from_rgba8(4, 7, 16, 86),
        ResolvedTheme::Light => Color::from_rgba8(200, 212, 232, 32),
    };
    if let Some(shader) = RadialGradient::new(
        center,
        w.min(h) * 0.42,
        center,
        w.max(h) * 0.78,
        vec![
            GradientStop::new(0.0, with_alpha(vignette, 0.0)),
            GradientStop::new(1.0, vignette),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) && let Some(rect) = painter::rect(dock_core::Rect::new(0.0, 0.0, w, h))
    {
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn apply_ordered_dithering(pixmap: &mut Pixmap) {
    // 4x4 Bayer matrix normalized to [-0.75, +0.75] LSB to eliminate 8-bit gradient banding.
    const BAYER: [[i16; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let pixels = pixmap.pixels_mut();
    for y in 0..height {
        let row = y * width;
        let bayer_row = &BAYER[y & 3];
        for x in 0..width {
            let p = pixels[row + x];
            if p.alpha() != 255 {
                continue;
            }
            let delta = ((bayer_row[x & 3] * 2 - 15) as f32 / 15.0 * 0.75).round() as i16;
            let r = (i16::from(p.red()) + delta).clamp(0, 255) as u8;
            let g = (i16::from(p.green()) + delta).clamp(0, 255) as u8;
            let b = (i16::from(p.blue()) + delta).clamp(0, 255) as u8;
            if let Some(dithered) = PremultipliedColorU8::from_rgba(r, g, b, 255) {
                pixels[row + x] = dithered;
            }
        }
    }
}

fn with_alpha(color: Color, alpha: f32) -> Color {
    Color::from_rgba(color.red(), color.green(), color.blue(), alpha)
        .unwrap_or_else(|| Color::from_rgba8(0, 0, 0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_covers_canvas_with_variation() {
        for theme in [ResolvedTheme::Dark, ResolvedTheme::Light] {
            let pixmap = generate_wallpaper(320, 200, theme).expect("wallpaper");
            assert_eq!(pixmap.width(), 320);
            assert_eq!(pixmap.height(), 200);
            assert!(pixmap.pixels().iter().all(|p| p.alpha() == 255));
            let top_left = pixmap.pixel(4, 4).expect("pixel");
            let dock_band = pixmap.pixel(160, 165).expect("pixel");
            assert_ne!(top_left, dock_band);
        }
    }
}
