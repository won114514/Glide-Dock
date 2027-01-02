//! Refract the shaped glyphs inside the moving capsule. The two pieces of
//! a crossing label have disjoint masks, so no ghost copy shows through.
use super::tab_size;
use crate::{fonts::text_runs, theme::Theme};
use gpui::{prelude::*, *};

pub(crate) fn tab_label(
    theme: Theme,
    name: &'static str,
    cell: f32,
    offset: f32,
    lift: f32,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let center = bounds.center();
            let distance = cell * offset;
            let (width, height) = tab_size(cell, lift, offset);
            let radius = height * 0.5;
            let half = width * 0.5;
            let line = |color, scale| {
                let mut run = window.text_style().to_run(name.len());
                run.color = color;
                let runs = text_runs(name, run, cx);
                window
                    .text_system()
                    .shape_line(name.into(), px(13. * scale), &runs, None)
            };
            let draw = |line: &ShapedLine, dx: f32, window: &mut Window, cx: &mut App| {
                let origin = point(center.x - line.width() * 0.5 + px(dx), center.y - px(8.));
                let _ = line.paint(origin, px(16.), TextAlign::Left, None, window, cx);
            };

            // Only the label at a moving edge needs masks. Intact labels
            // take a single text draw, including when holding indefinitely.
            let zoom = 1. + 0.09 * lift;
            let dx = distance * (zoom - 1.) * 0.8;
            let reach = cell * 0.5 - 6.;
            if distance.abs() > half + reach {
                return draw(&line(theme.fg, 1.), 0., window, cx);
            }
            let inner = line(theme.accent, zoom);
            if distance.abs() * zoom + f32::from(inner.width()) * 0.5 < half - 3. {
                return draw(&inner, dx, window, cx);
            }
            let outer = line(theme.fg, 1.);
            let scale = window.scale_factor();
            let snap = |v: Pixels| px((f32::from(v) * scale).round() / scale);
            let side = distance.signum();
            let top_px = (f32::from(bounds.top()) * scale).round() as i32;
            let end_px = (f32::from(bounds.bottom()) * scale).round() as i32;
            // Follow the rounded end cap, not a rectangular scissor.
            // Sampling narrow horizontal bands lets the outer strokes
            // curve without changing the baseline or rasterizing a bitmap.
            for row in top_px..end_px {
                let top = px(row as f32 / scale);
                let bottom = px((row + 1) as f32 / scale);
                let y = f32::from((top + bottom) * 0.5 - center.y);
                let sag = radius - (radius * radius - y * y).max(0.).sqrt();
                let edge = snap(center.x + px(side * (half - sag) - distance))
                    .clamp(bounds.left(), bounds.right());
                let mut band = |left: Pixels, right: Pixels, text: &ShapedLine, inside: bool| {
                    if left >= right {
                        return;
                    }
                    let mask = Bounds::new(point(left, top), size(right - left, bottom - top));
                    let color = if inside { theme.accent } else { theme.fg };
                    let x = center.x - text.width() * 0.5;
                    let baseline = center.y + (text.ascent - text.descent) * 0.5;
                    window.with_content_mask(Some(ContentMask { bounds: mask }), |w| {
                        for run in &text.runs {
                            for glyph in run.glyphs.iter() {
                                let origin = point(x, baseline) + glyph.position;
                                // Bend only the glyphs close to the curved wall.
                                // Drawing the shaped glyph directly keeps a one-pixel
                                // mask from culling tall or descending strokes.
                                let shift = if inside {
                                    let center_x =
                                        f32::from(origin.x + text.font_size * 0.5 - center.x)
                                            + distance;
                                    let edge_weight =
                                        ((center_x.abs() - half + 23.) / 19.).clamp(0., 1.);
                                    dx - side * sag * lift * edge_weight * 1.5
                                } else {
                                    0.
                                };
                                let origin = origin + point(px(shift), px(0.));
                                if origin.x + text.font_size * 1.4 >= left
                                    && origin.x - text.font_size * 0.4 <= right
                                {
                                    let _ = w.paint_glyph(
                                        origin,
                                        run.font_id,
                                        glyph.id,
                                        text.font_size,
                                        color,
                                    );
                                }
                            }
                        }
                    });
                };
                if side > 0. {
                    band(bounds.left(), edge, &inner, true);
                    band(edge, bounds.right(), &outer, false);
                } else {
                    band(bounds.left(), edge, &outer, false);
                    band(edge, bounds.right(), &inner, true);
                }
            }
        },
    )
    .size_full()
}
