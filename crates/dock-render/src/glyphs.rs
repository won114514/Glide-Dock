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
    /// Rotating arrow.
    Refresh,
    /// Pencil.
    Edit,
    /// Power symbol.
    Power,
    /// Color palette.
    Appearance,
    /// Stacked layers.
    Layers,
    /// Light bulb.
    Tips,
    /// Check mark.
    Check,
    /// Empty icon slot.
    Blank,
    /// Desktop monitor.
    Desktop,
    /// Window.
    Window,
    /// Maximize arrow.
    Maximize,
    /// Start grid.
    Start,
    /// Search.
    Search,
    /// Task view.
    TaskView,
    /// Vertical separator insertion.
    Separator,
    /// Packaged / Store app grid.
    StoreApp,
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
        MenuGlyph::Refresh => {
            let start = -0.35 * std::f32::consts::PI;
            let end = 1.35 * std::f32::consts::PI;
            round_arc(pixmap, p(8.0, 8.0), 4.9 * scale, start, end, w, glyph_color);
            let tip = p(8.0 + 4.9 * end.cos(), 8.0 + 4.9 * end.sin());
            round_polyline(
                pixmap,
                &[
                    (tip.0 - 2.3 * scale, tip.1 - 0.5 * scale),
                    tip,
                    (tip.0 - 0.4 * scale, tip.1 - 2.4 * scale),
                ],
                w,
                glyph_color,
            );
        }
        MenuGlyph::Edit => {
            let mut builder = PathBuilder::new();
            let pts = [
                p(3.2, 12.8),
                p(3.7, 10.2),
                p(10.8, 3.1),
                p(12.9, 5.2),
                p(5.8, 12.3),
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
        MenuGlyph::Tips => {
            round_arc(
                pixmap,
                p(8.0, 6.8),
                3.8 * scale,
                0.0,
                std::f32::consts::TAU,
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(6.2, 11.2), p(9.8, 11.2)], w, glyph_color);
            round_polyline(pixmap, &[p(6.8, 13.0), p(9.2, 13.0)], w, glyph_color);
            round_polyline(pixmap, &[p(8.0, 1.4), p(8.0, 2.2)], w, glyph_color);
            round_polyline(pixmap, &[p(3.2, 3.2), p(3.8, 3.8)], w, glyph_color);
            round_polyline(pixmap, &[p(12.8, 3.2), p(12.2, 3.8)], w, glyph_color);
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
        MenuGlyph::Desktop => {
            if let Some(path) = rounded_rect_path(
                Rect::new(
                    ox + 2.6 * scale,
                    oy + 3.2 * scale,
                    10.8 * scale,
                    7.6 * scale,
                ),
                1.4 * scale,
            ) {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
            round_polyline(pixmap, &[p(8.0, 10.8), p(8.0, 13.0)], w, glyph_color);
            round_polyline(pixmap, &[p(5.6, 13.0), p(10.4, 13.0)], w, glyph_color);
        }
        MenuGlyph::Window => {
            if let Some(path) = rounded_rect_path(
                Rect::new(
                    ox + 2.8 * scale,
                    oy + 3.6 * scale,
                    10.4 * scale,
                    8.8 * scale,
                ),
                1.4 * scale,
            ) {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
            round_polyline(pixmap, &[p(3.0, 6.6), p(13.0, 6.6)], w, glyph_color);
        }
        MenuGlyph::Maximize => {
            round_polyline(
                pixmap,
                &[p(9.0, 3.0), p(13.0, 3.0), p(13.0, 7.0)],
                w,
                glyph_color,
            );
            round_polyline(
                pixmap,
                &[p(7.0, 13.0), p(3.0, 13.0), p(3.0, 9.0)],
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(3.2, 12.8), p(12.8, 3.2)], w, glyph_color);
        }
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
        MenuGlyph::Search => {
            round_arc(
                pixmap,
                p(7.1, 7.1),
                3.9 * scale,
                0.0,
                std::f32::consts::TAU,
                w,
                glyph_color,
            );
            round_polyline(pixmap, &[p(10.0, 10.0), p(13.1, 13.1)], w, glyph_color);
        }
        MenuGlyph::TaskView => {
            if let Some(path) = rounded_rect_path(
                Rect::new(ox + 2.8 * scale, oy + 5.2 * scale, 7.8 * scale, 7.4 * scale),
                1.2 * scale,
            ) {
                stroke_round_path(pixmap, &path, w, glyph_color);
            }
            round_polyline(
                pixmap,
                &[p(5.8, 3.0), p(12.6, 3.0), p(13.2, 3.6), p(13.2, 10.2)],
                w,
                glyph_color,
            );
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
    }
}
