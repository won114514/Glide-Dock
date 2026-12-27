//! Vector line-art glyph set used by context and tray menus.

use dock_core::geometry::Rect;
use tiny_skia::{
    Color, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Shader, Stroke, Transform,
};

use crate::painter::{filled_circle, rounded_rect_path};

/// Glyph variants used by [`menu_glyph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuGlyph {
    /// Launch.
    Open,
    /// Folder.
    Folder,
    /// Trash.
    Trash,
    /// Sliders.
    Settings,
    /// Power symbol.
    Power,
    /// Color palette.
    Appearance,
    /// Background material style.
    Backdrop,
    /// Stacked layers.
    Layers,
    /// Check mark.
    Check,
    /// Empty icon slot.
    Blank,
    /// Start grid.
    Start,
    /// Vertical separator insertion.
    Separator,
    /// Packaged / Store app grid.
    StoreApp,
    /// Padlock / lock layout indicator.
    Lock,
    /// UAC elevation shield.
    Shield,
    /// New window / multi-window launch.
    NewWindow,
    /// Custom picture / icon picker.
    Image,
    /// Reset back to default icon.
    Reset,
}

fn round_stroke(width: f32) -> Stroke {
    Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

fn stroke_round_path(pixmap: &mut Pixmap, path: &Path, width: f32, stroke_color: Color) {
    let paint = Paint {
        shader: Shader::SolidColor(stroke_color),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.stroke_path(
        path,
        &paint,
        &round_stroke(width),
        Transform::identity(),
        None,
    );
}

fn round_polyline(pixmap: &mut Pixmap, points: &[(f32, f32)], width: f32, stroke_color: Color) {
    if points.len() < 2 {
        return;
    }
    let mut builder = PathBuilder::new();
    builder.move_to(points[0].0, points[0].1);
    for point in &points[1..] {
        builder.line_to(point.0, point.1);
    }
    if let Some(path) = builder.finish() {
        stroke_round_path(pixmap, &path, width, stroke_color);
    }
}

fn round_arc(
    pixmap: &mut Pixmap,
    center: (f32, f32),
    radius: f32,
    start_rad: f32,
    end_rad: f32,
    width: f32,
    stroke_color: Color,
) {
    let steps = 28;
    let mut builder = PathBuilder::new();
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let angle = start_rad + (end_rad - start_rad) * t;
        let x = center.0 + radius * angle.cos();
        let y = center.1 + radius * angle.sin();
        if step == 0 {
            builder.move_to(x, y);
        } else {
            builder.line_to(x, y);
        }
    }
    if let Some(path) = builder.finish() {
        stroke_round_path(pixmap, &path, width, stroke_color);
    }
}

/// Draws a small line-art glyph used by the context menu.
pub fn menu_glyph(pixmap: &mut Pixmap, kind: MenuGlyph, box_rect: Rect, glyph_color: Color) {
    let scale = box_rect.width.max(1.0) / 16.0;
    let ox = box_rect.x;
    let oy = box_rect.y;
    let p = |x: f32, y: f32| (ox + x * scale, oy + y * scale);
    let w = 1.38 * scale;

    match kind {
        MenuGlyph::Open => {
            round_polyline(
                pixmap,
                &[
                    p(7.2, 3.2),
                    p(4.0, 3.2),
                    p(3.2, 4.0),
                    p(3.2, 12.0),
                    p(4.0, 12.8),
                    p(12.0, 12.8),
                    p(12.8, 12.0),
                    p(12.8, 8.8),
                ],
                w,
                glyph_color,
            );
            round_polyline(
                pixmap,
                &[p(9.6, 3.0), p(13.0, 3.0), p(13.0, 6.4)],
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(8.2, 7.8), p(12.8, 3.2)], w, glyph_color);
        }
        MenuGlyph::Folder => {
            let mut builder = PathBuilder::new();
            let pts = [
                p(2.4, 4.8),
                p(2.9, 4.2),
                p(6.4, 4.2),
                p(7.9, 5.8),
                p(13.1, 5.8),
                p(13.6, 6.4),
                p(13.6, 12.0),
                p(13.0, 12.6),
                p(3.0, 12.6),
                p(2.4, 12.0),
            ];
            builder.move_to(pts[0].0, pts[0].1);
            for pt in &pts[1..] {
                builder.line_to(pt.0, pt.1);
            }
            builder.close();
            if let Some(path) = builder.finish() {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
        }
        MenuGlyph::Trash => {
            round_polyline(pixmap, &[p(3.0, 4.6), p(13.0, 4.6)], w, glyph_color);
            round_polyline(
                pixmap,
                &[p(6.2, 4.4), p(6.2, 3.0), p(9.8, 3.0), p(9.8, 4.4)],
                w,
                glyph_color,
            );
            round_polyline(
                pixmap,
                &[
                    p(4.4, 6.0),
                    p(5.0, 12.6),
                    p(5.6, 13.2),
                    p(10.4, 13.2),
                    p(11.0, 12.6),
                    p(11.6, 6.0),
                ],
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(6.9, 7.4), p(7.1, 11.2)], w * 0.9, glyph_color);
            round_polyline(pixmap, &[p(9.1, 7.4), p(8.9, 11.2)], w * 0.9, glyph_color);
        }
        MenuGlyph::Settings => {
            for (y, knob) in [(4.2, 10.2), (8.0, 5.8), (11.8, 9.4)] {
                round_polyline(pixmap, &[p(2.8, y), p(13.2, y)], w, glyph_color);
                filled_circle(pixmap, p(knob, y), 1.65 * scale, glyph_color);
            }
        }
        MenuGlyph::Power => {
            round_arc(
                pixmap,
                p(8.0, 8.6),
                4.6 * scale,
                -0.30 * std::f32::consts::PI,
                1.30 * std::f32::consts::PI,
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(8.0, 2.8), p(8.0, 7.8)], w, glyph_color);
        }
        MenuGlyph::Appearance => {
            round_arc(
                pixmap,
                p(8.0, 8.0),
                5.1 * scale,
                0.0,
                std::f32::consts::TAU,
                w,
                glyph_color,
            );
            filled_circle(pixmap, p(5.9, 6.6), 1.0 * scale, glyph_color);
            filled_circle(pixmap, p(9.7, 5.9), 1.0 * scale, glyph_color);
            filled_circle(pixmap, p(10.1, 9.4), 1.0 * scale, glyph_color);
        }
        MenuGlyph::Backdrop => {
            if let Some(path) = rounded_rect_path(
                Rect::new(
                    ox + 2.4 * scale,
                    oy + 4.0 * scale,
                    11.2 * scale,
                    8.0 * scale,
                ),
                2.2 * scale,
            ) {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
            round_polyline(pixmap, &[p(5.4, 9.8), p(7.8, 6.2)], w * 0.9, glyph_color);
            round_polyline(pixmap, &[p(8.4, 9.8), p(10.2, 7.1)], w * 0.9, glyph_color);
        }
        MenuGlyph::Layers => {
            round_polyline(
                pixmap,
                &[
                    p(8.0, 2.8),
                    p(13.2, 5.8),
                    p(8.0, 8.8),
                    p(2.8, 5.8),
                    p(8.0, 2.8),
                ],
                w,
                glyph_color,
            );
            round_polyline(
                pixmap,
                &[p(2.8, 9.2), p(8.0, 12.2), p(13.2, 9.2)],
                w,
                glyph_color,
            );
        }
        MenuGlyph::Check => {
            round_polyline(
                pixmap,
                &[p(3.4, 8.3), p(6.5, 11.4), p(12.6, 4.6)],
                w * 1.08,
                glyph_color,
            );
        }
        MenuGlyph::Blank => {}
        MenuGlyph::Start => {
            for (x, y) in [(3.0, 3.0), (8.8, 3.0), (3.0, 8.8), (8.8, 8.8)] {
                if let Some(path) = rounded_rect_path(
                    Rect::new(ox + x * scale, oy + y * scale, 4.2 * scale, 4.2 * scale),
                    0.9 * scale,
                ) {
                    stroke_round_path(pixmap, &path, w * 0.9, glyph_color);
                }
            }
        }
        MenuGlyph::Separator => {
            round_polyline(pixmap, &[p(8.0, 2.6), p(8.0, 13.4)], w * 1.15, glyph_color);
            for (x, y) in [(2.6, 5.2), (10.8, 5.2)] {
                if let Some(path) = rounded_rect_path(
                    Rect::new(ox + x * scale, oy + y * scale, 2.6 * scale, 5.6 * scale),
                    0.8 * scale,
                ) {
                    stroke_round_path(pixmap, &path, w * 0.85, glyph_color);
                }
            }
        }
        MenuGlyph::StoreApp => {
            for (x, y) in [(3.0, 3.0), (8.8, 3.0), (3.0, 8.8)] {
                if let Some(path) = rounded_rect_path(
                    Rect::new(ox + x * scale, oy + y * scale, 4.2 * scale, 4.2 * scale),
                    1.0 * scale,
                ) {
                    stroke_round_path(pixmap, &path, w * 0.9, glyph_color);
                }
            }
            round_polyline(pixmap, &[p(11.0, 8.8), p(11.0, 13.2)], w, glyph_color);
            round_polyline(pixmap, &[p(8.8, 11.0), p(13.2, 11.0)], w, glyph_color);
        }
        MenuGlyph::Lock => {
            round_arc(
                pixmap,
                p(8.0, 6.2),
                2.6 * scale,
                std::f32::consts::PI,
                std::f32::consts::TAU,
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(5.4, 6.2), p(5.4, 7.4)], w, glyph_color);
            round_polyline(pixmap, &[p(10.6, 6.2), p(10.6, 7.4)], w, glyph_color);
            if let Some(path) = rounded_rect_path(
                Rect::new(ox + 3.8 * scale, oy + 7.2 * scale, 8.4 * scale, 6.0 * scale),
                1.4 * scale,
            ) {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
            filled_circle(pixmap, p(8.0, 10.2), 1.0 * scale, glyph_color);
        }
        MenuGlyph::Shield => {
            round_polyline(
                pixmap,
                &[
                    p(8.0, 2.4),
                    p(12.8, 4.4),
                    p(12.8, 8.2),
                    p(8.0, 13.6),
                    p(3.2, 8.2),
                    p(3.2, 4.4),
                    p(8.0, 2.4),
                ],
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(8.0, 5.4), p(8.0, 9.4)], w * 0.9, glyph_color);
            round_polyline(
                pixmap,
                &[p(6.4, 7.0), p(8.0, 5.4), p(9.6, 7.0)],
                w * 0.9,
                glyph_color,
            );
        }
        MenuGlyph::NewWindow => {
            if let Some(path) = rounded_rect_path(
                Rect::new(ox + 2.8 * scale, oy + 5.2 * scale, 7.8 * scale, 7.8 * scale),
                1.3 * scale,
            ) {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
            round_polyline(
                pixmap,
                &[p(5.6, 3.0), p(12.4, 3.0), p(13.0, 3.6), p(13.0, 10.2)],
                w,
                glyph_color,
            );
        }
        MenuGlyph::Image => {
            if let Some(path) = rounded_rect_path(
                Rect::new(
                    ox + 2.4 * scale,
                    oy + 3.2 * scale,
                    11.2 * scale,
                    9.6 * scale,
                ),
                1.6 * scale,
            ) {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
            filled_circle(pixmap, p(5.7, 6.2), 1.05 * scale, glyph_color);
            round_polyline(
                pixmap,
                &[
                    p(3.2, 11.4),
                    p(6.4, 8.4),
                    p(8.6, 10.4),
                    p(10.6, 8.2),
                    p(12.9, 10.6),
                ],
                w * 0.9,
                glyph_color,
            );
        }
        MenuGlyph::Reset => {
            round_arc(
                pixmap,
                p(8.2, 8.2),
                4.4 * scale,
                -0.82 * std::f32::consts::PI,
                0.78 * std::f32::consts::PI,
                w,
                glyph_color,
            );
            round_polyline(
                pixmap,
                &[p(3.2, 3.8), p(4.5, 6.8), p(7.4, 5.6)],
                w,
                glyph_color,
            );
        }
    }
}
