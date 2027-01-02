//! Low level painting primitives: rounded rectangles, gradients, glow, polygons,
//! and scaled/tilted pixmaps, alongside re-exported shadow and glyph helpers.

mod scanlines;

use dock_core::Color as ThemeColor;
use dock_core::geometry::Rect;
use dock_engine::surfaces::{Direction, Ramp};
#[cfg(test)]
use tiny_skia::{BlendMode, FilterQuality, PixmapPaint, PixmapRef};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LinearGradient, Paint, Path, PathBuilder, Pixmap,
    Point, RadialGradient, Shader, SpreadMode, Stroke, Transform,
};

pub use crate::glyphs::{MenuGlyph, menu_glyph};
pub use crate::shadow::{CroppedShadow, shadow, shadow_layer_cropped};
#[cfg(test)]
pub use crate::shadow::{shadow_layer, shadow_layer_outside};

/// Converts a theme color to a tiny-skia color.
#[must_use]
pub fn color(value: ThemeColor) -> Color {
    Color::from_rgba8(value.r, value.g, value.b, value.a)
}

/// Converts a domain rectangle to a tiny-skia rectangle.
#[must_use]
pub fn rect(value: Rect) -> Option<tiny_skia::Rect> {
    if value.width <= 0.0 || value.height <= 0.0 || !value.x.is_finite() || !value.y.is_finite() {
        return None;
    }
    tiny_skia::Rect::from_xywh(value.x, value.y, value.width, value.height)
}

/// Builds a rounded rectangle path.
#[must_use]
pub fn rounded_rect_path(value: Rect, radius: f32) -> Option<Path> {
    let rect = rect(value)?;
    let max_radius = rect.width().min(rect.height()) / 2.0;
    let radius = radius.max(0.0).min(max_radius);
    if radius <= 0.5 {
        let mut builder = PathBuilder::new();
        builder.push_rect(rect);
        return builder.finish();
    }
    let (left, top, right, bottom) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let kappa = 0.552_284_8 * radius;
    let mut builder = PathBuilder::new();
    builder.move_to(left + radius, top);
    builder.line_to(right - radius, top);
    builder.cubic_to(
        right - radius + kappa,
        top,
        right,
        top + radius - kappa,
        right,
        top + radius,
    );
    builder.line_to(right, bottom - radius);
    builder.cubic_to(
        right,
        bottom - radius + kappa,
        right - radius + kappa,
        bottom,
        right - radius,
        bottom,
    );
    builder.line_to(left + radius, bottom);
    builder.cubic_to(
        left + radius - kappa,
        bottom,
        left,
        bottom - radius + kappa,
        left,
        bottom - radius,
    );
    builder.line_to(left, top + radius);
    builder.cubic_to(
        left,
        top + radius - kappa,
        left + radius - kappa,
        top,
        left + radius,
        top,
    );
    builder.close();
    builder.finish()
}

/// Fills a rounded rectangle with a solid color.
pub fn fill_rounded(pixmap: &mut Pixmap, value: Rect, radius: f32, fill: Color) {
    let Some(path) = rounded_rect_path(value, radius) else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(fill),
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

/// Draw a continuous material contour using the same stops as Direct2D.
pub fn gradient(pixmap: &mut Pixmap, rect: Rect, radius: f32, width: f32, ramp: Ramp) {
    gradient_path::<true>(pixmap, rect, radius, width, ramp);
}

fn gradient_path<const FAST: bool>(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    width: f32,
    ramp: Ramp,
) {
    // The alpha-only scanline shader pays off on broad Dock surfaces.
    // Keep multicolour gradients and small controls on the general path.
    let c = ramp.colors[0];
    let use_scanlines = FAST
        && rect.width >= 128.
        && rect.height >= 24.
        && ramp
            .colors
            .iter()
            .all(|s| (s.r, s.g, s.b) == (c.r, c.g, c.b));
    if use_scanlines
        && width == 0.
        && ramp.direction == Direction::Vertical
        && scanlines::vertical(pixmap, rect, radius, ramp)
    {
        return;
    }
    // An even-odd ring avoids tessellating a stroked path on every frame.
    let half = width * 0.5;
    let path = if width > 0. && radius > half {
        let Some(outer) = rounded_rect_path(rect.inset(-half), radius + half) else {
            return;
        };
        if let Some(inner) = rounded_rect_path(rect.inset(half), radius - half) {
            let mut path = PathBuilder::new();
            path.push_path(&outer);
            path.push_path(&inner);
            path.finish()
        } else {
            Some(outer)
        }
    } else {
        rounded_rect_path(rect, radius)
    };
    let Some(path) = path else { return };
    if use_scanlines
        && width > 0.
        && radius > half
        && ramp.direction == Direction::Oblique
        && scanlines::reflection(pixmap, rect, radius, half, ramp, &path)
    {
        return;
    }
    let [start, end] = ramp.axis(rect);
    let stops = ramp
        .colors
        .iter()
        .enumerate()
        .map(|(i, c)| GradientStop::new(i as f32 * 0.25, color(*c)))
        .collect();
    let shader = LinearGradient::new(
        Point::from_xy(start.0, start.1),
        Point::from_xy(end.0, end.1),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap_or(Shader::SolidColor(color(ramp.colors[0])));
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    if width > 0. && radius <= half {
        pixmap.stroke_path(
            &path,
            &paint,
            &Stroke {
                width,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    } else {
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
    }
}

/// Fills a rounded rectangle with a vertical two stop gradient.
pub fn fill_rounded_vertical(
    pixmap: &mut Pixmap,
    value: Rect,
    radius: f32,
    top: Color,
    bottom: Color,
) {
    let Some(path) = rounded_rect_path(value, radius) else {
        return;
    };
    let shader = LinearGradient::new(
        Point::from_xy(0.0, value.y),
        Point::from_xy(0.0, value.y + value.height.max(1.0)),
        vec![GradientStop::new(0.0, top), GradientStop::new(1.0, bottom)],
        SpreadMode::Pad,
        Transform::identity(),
    );
    let paint = Paint {
        shader: shader.unwrap_or(Shader::SolidColor(top)),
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

/// Strokes a rounded rectangle outline.
pub fn stroke_rounded(
    pixmap: &mut Pixmap,
    value: Rect,
    radius: f32,
    width: f32,
    stroke_color: Color,
) {
    let Some(path) = rounded_rect_path(value, radius) else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(stroke_color),
        anti_alias: true,
        ..Paint::default()
    };
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Draws a straight line with round caps.
pub fn line(
    pixmap: &mut Pixmap,
    from: (f32, f32),
    to: (f32, f32),
    width: f32,
    stroke_color: Color,
) {
    let mut builder = PathBuilder::new();
    builder.move_to(from.0, from.1);
    builder.line_to(to.0, to.1);
    let Some(path) = builder.finish() else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(stroke_color),
        anti_alias: true,
        ..Paint::default()
    };
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Fills a circle.
pub fn filled_circle(pixmap: &mut Pixmap, center: (f32, f32), radius: f32, fill: Color) {
    if radius <= 0.0 {
        return;
    }
    let mut builder = PathBuilder::new();
    builder.push_circle(center.0, center.1, radius);
    let Some(path) = builder.finish() else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(fill),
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

/// Strokes a circle, used for launch and click ripples.
pub fn stroke_circle(
    pixmap: &mut Pixmap,
    center: (f32, f32),
    radius: f32,
    width: f32,
    stroke_color: Color,
) {
    if radius <= 0.0 || width <= 0.0 {
        return;
    }
    let mut builder = PathBuilder::new();
    builder.push_circle(center.0, center.1, radius);
    let Some(path) = builder.finish() else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(stroke_color),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.stroke_path(
        &path,
        &paint,
        &Stroke {
            width,
            ..Stroke::default()
        },
        Transform::identity(),
        None,
    );
}

/// Draws a soft blue-violet halo behind an icon.
///
/// A radial gradient is cheap enough to evaluate once per icon per frame and
/// avoids allocating a blurred mask.
pub fn glow(pixmap: &mut Pixmap, icon: Rect, radius: f32, glow_color: ThemeColor, strength: f32) {
    let strength = strength.clamp(0.0, 1.0);
    if strength <= 0.001 || radius <= 0.0 {
        return;
    }
    let center = Point::from_xy(icon.center().x, icon.center().y);
    let outer = (icon.width.max(icon.height) * 0.5 + radius).max(1.0);
    let alpha = f32::from(glow_color.a) / 255.0;
    let shader = RadialGradient::new(
        center,
        outer * 0.30,
        center,
        outer,
        vec![
            GradientStop::new(
                0.0,
                Color::from_rgba8(glow_color.r, glow_color.g, glow_color.b, 0),
            ),
            GradientStop::new(
                0.55,
                Color::from_rgba8(
                    glow_color.r,
                    glow_color.g,
                    glow_color.b,
                    (alpha * 0.55 * strength * 255.0).round() as u8,
                ),
            ),
            GradientStop::new(
                1.0,
                Color::from_rgba8(glow_color.r, glow_color.g, glow_color.b, 0),
            ),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    );
    let Some(shader) = shader else {
        return;
    };
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    let expanded = icon.inset(-radius);
    if let Some(rect) = rect(expanded) {
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

/// Fills a polygon from points.
pub fn filled_polygon(pixmap: &mut Pixmap, points: &[(f32, f32)], fill: Color) {
    if points.len() < 3 {
        return;
    }
    let mut builder = PathBuilder::new();
    builder.move_to(points[0].0, points[0].1);
    for point in &points[1..] {
        builder.line_to(point.0, point.1);
    }
    builder.close();
    let Some(path) = builder.finish() else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(fill),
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

/// Draws a source pixmap into `destination`, scaling to fit.
#[cfg(test)]
pub fn draw_scaled(pixmap: &mut Pixmap, source: PixmapRef, destination: Rect, opacity: f32) {
    if destination.width <= 0.0 || destination.height <= 0.0 || opacity <= 0.001 {
        return;
    }
    let scale_x = destination.width / source.width() as f32;
    let scale_y = destination.height / source.height() as f32;
    let transform =
        Transform::from_scale(scale_x, scale_y).post_translate(destination.x, destination.y);
    let paint = PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0),
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    pixmap.draw_pixmap(0, 0, source, &paint, transform, None);
}

/// Draws a source pixmap with a small faux-3D tilt around its centre.
///
/// tiny-skia is a 2D rasterizer, so the tilt is an affine approximation:
/// yaw/pitch compress the axis and add a small shear. At the Dock's ±5° range
/// this reads as perspective without per-pixel homography.
#[cfg(test)]
pub fn draw_scaled_tilted(
    pixmap: &mut Pixmap,
    source: PixmapRef,
    destination: Rect,
    opacity: f32,
    tilt_x_deg: f32,
    tilt_y_deg: f32,
) {
    if destination.width <= 0.0 || destination.height <= 0.0 || opacity <= 0.001 {
        return;
    }
    let transform = bitmap_transform(
        source.width(),
        source.height(),
        destination,
        tilt_x_deg,
        tilt_y_deg,
    );
    let paint = PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0),
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    pixmap.draw_pixmap(0, 0, source, &paint, transform, None);
}

/// Maps source pixel coordinates to the destination, including perspective tilt.
#[must_use]
pub fn bitmap_transform(
    source_width: u32,
    source_height: u32,
    destination: Rect,
    tilt_x_deg: f32,
    tilt_y_deg: f32,
) -> Transform {
    let source_width = source_width as f32;
    let source_height = source_height as f32;
    if tilt_x_deg.abs() < 0.01 && tilt_y_deg.abs() < 0.01 {
        return Transform::from_scale(
            destination.width / source_width,
            destination.height / source_height,
        )
        .post_translate(destination.x, destination.y);
    }
    let yaw = tilt_y_deg.to_radians();
    let pitch = tilt_x_deg.to_radians();
    let cos_yaw = (1.0 - 0.25 * yaw.sin().abs()).clamp(0.90, 1.0);
    let cos_pitch = (1.0 - 0.25 * pitch.sin().abs()).clamp(0.90, 1.0);
    let a = destination.width / source_width * cos_yaw;
    let d = destination.height / source_height * cos_pitch;
    let b = destination.width / source_width * yaw.sin() * 0.30;
    let c = -destination.height / source_height * pitch.sin() * 0.30;
    let center = destination.center();
    let tx = center.x - a * source_width / 2.0 - b * source_height / 2.0;
    let ty = center.y - c * source_width / 2.0 - d * source_height / 2.0;
    Transform::from_row(a, c, b, d, tx, ty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::Color as ThemeColor;

    #[test]
    fn rounded_path_is_inside_bounds() {
        let path = rounded_rect_path(Rect::new(0.0, 0.0, 100.0, 50.0), 12.0).expect("path");
        let bounds = path.bounds();
        assert!(bounds.left() >= -0.01);
        assert!(bounds.right() <= 100.01);
        assert!(bounds.bottom() <= 50.01);
    }

    #[test]
    fn scaled_pixmap_lands_on_destination() {
        let mut destination = Pixmap::new(100, 100).expect("pixmap");
        let mut source = Pixmap::new(10, 10).expect("source");
        source.fill(Color::from_rgba8(255, 0, 0, 255));
        draw_scaled(
            &mut destination,
            source.as_ref(),
            Rect::new(20.0, 30.0, 40.0, 40.0),
            1.0,
        );
        assert_eq!(destination.pixel(25, 35).map(|p| p.alpha()), Some(255));
        assert_eq!(destination.pixel(5, 5).map(|p| p.alpha()), Some(0));
    }

    #[test]
    fn tilted_pixmap_stays_near_its_destination() {
        let mut destination = Pixmap::new(120, 120).expect("pixmap");
        let mut source = Pixmap::new(20, 20).expect("source");
        source.fill(Color::from_rgba8(80, 200, 255, 255));
        draw_scaled_tilted(
            &mut destination,
            source.as_ref(),
            Rect::new(40.0, 40.0, 40.0, 40.0),
            1.0,
            5.0,
            -5.0,
        );
        assert!(destination.pixel(60, 60).expect("center").alpha() > 0);
        let lit = destination
            .pixels()
            .iter()
            .filter(|pixel| pixel.alpha() > 0)
            .count();
        assert!(lit > 400);
        assert!(draw_scaled_tilted_check_bounds(&destination));
    }

    fn draw_scaled_tilted_check_bounds(pixmap: &Pixmap) -> bool {
        let mut min_x = u32::MAX;
        let mut max_x = 0;
        let mut min_y = u32::MAX;
        let mut max_y = 0;
        for y in 0..pixmap.height() {
            for x in 0..pixmap.width() {
                if pixmap.pixel(x, y).is_some_and(|pixel| pixel.alpha() > 0) {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        min_x >= 30 && max_x <= 90 && min_y >= 30 && max_y <= 90
    }

    #[test]
    fn glow_and_ring_paint_pixels() {
        let mut pixmap = Pixmap::new(120, 120).expect("pixmap");
        glow(
            &mut pixmap,
            Rect::new(40.0, 40.0, 40.0, 40.0),
            12.0,
            ThemeColor::rgb(120, 100, 255),
            1.0,
        );
        stroke_circle(
            &mut pixmap,
            (60.0, 60.0),
            30.0,
            2.0,
            Color::from_rgba8(255, 255, 255, 200),
        );
        assert!(pixmap.pixels().iter().any(|pixel| pixel.alpha() > 0));
        assert!(pixmap.pixel(60, 30).is_some_and(|pixel| pixel.alpha() > 0));
        assert!(pixmap.pixel(60, 60).is_some_and(|pixel| pixel.alpha() == 0));
    }
}
