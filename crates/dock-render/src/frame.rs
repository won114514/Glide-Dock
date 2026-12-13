//! Device-pixel draw commands shared by the live backends and offline previews.

use std::sync::Arc;

use dock_core::{Color, Point, Rect};
use tiny_skia::{Pixmap, Transform};

/// Ordered draw commands for a transparent Dock window.
pub struct DockFrame {
    /// Target width, in pixels.
    pub width: u32,
    /// Target height, in pixels.
    pub height: u32,
    /// Back-to-front draw order.
    pub commands: Vec<DrawCommand>,
    /// Interactive geometry, independent of effects and composited opacity.
    pub hit_shapes: Vec<HitShape>,
    /// Optional rounded dock background filled with alpha=1 on CPU layered
    /// surfaces so `UpdateLayeredWindow` keeps the capsule interactive when no
    /// visible backdrop fill is painted (native glass, pure transparent, or 0% opacity).
    pub interactive_dock_backdrop: Option<(Rect, f32)>,
    /// Optional bottom cutoff in window pixels used while sliding into auto-hide.
    pub clip_bottom: Option<f32>,
}

/// One rounded rectangle in the input mask.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitShape {
    /// Bounds in window pixels.
    pub rect: Rect,
    /// Corner radius in pixels (zero for icon rectangles).
    pub radius: f32,
}

impl HitShape {
    /// Tests an integer Win32 client coordinate against the mask.
    #[must_use]
    pub fn contains(self, point: Point) -> bool {
        self.span(point.y as i32)
            .is_some_and(|(left, right)| point.x >= left as f32 && point.x < right as f32)
    }

    /// Pixel interval within the shape at integer window coordinate `y`.
    #[must_use]
    pub fn span(self, y: i32) -> Option<(i32, i32)> {
        let y = y as f32;
        let r = self
            .radius
            .clamp(0.0, self.rect.width.min(self.rect.height) / 2.0);
        if y < self.rect.top() || y >= self.rect.bottom() {
            return None;
        }
        let dy = (self.rect.top() + r - y)
            .max(y - self.rect.bottom() + r)
            .max(0.0);
        let inset = r - (r * r - dy * dy).max(0.0).sqrt();
        let left = (self.rect.left() + inset).ceil() as i32;
        let right = (self.rect.right() - inset).ceil() as i32;
        (left < right).then_some((left, right))
    }
}

/// One color stop along a normalized `0.0..=1.0` vertical linear gradient.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// Position along the vertical axis (`0.0` = top edge, `1.0` = bottom edge).
    pub position: f32,
    /// Straight RGBA color at this stop.
    pub color: Color,
}

impl GradientStop {
    /// Creates a gradient stop at normalized offset `position` (`0.0..=1.0`).
    #[must_use]
    pub const fn new(position: f32, color: Color) -> Self {
        Self { position, color }
    }
}

/// A draw operation with straight-alpha colors and premultiplied bitmap assets.
#[allow(missing_docs)]
pub enum DrawCommand {
    Fill {
        rect: Rect,
        radius: f32,
        color: Color,
    },
    FillVerticalGradient {
        rect: Rect,
        radius: f32,
        stops: [GradientStop; 4],
    },
    Stroke {
        rect: Rect,
        radius: f32,
        width: f32,
        color: Color,
    },
    StrokeVerticalGradient {
        rect: Rect,
        radius: f32,
        width: f32,
        stops: [GradientStop; 4],
    },
    Line {
        from: (f32, f32),
        to: (f32, f32),
        width: f32,
        color: Color,
    },
    Circle {
        center: (f32, f32),
        radius: f32,
        stroke: Option<f32>,
        color: Color,
    },
    Polygon {
        points: [(f32, f32); 4],
        len: u8,
        color: Color,
    },
    Glow {
        rect: Rect,
        spread: f32,
        color: Color,
        strength: f32,
    },
    Shadow {
        rect: Rect,
        radius: f32,
        blur: f32,
        offset: f32,
        color: Color,
    },
    Bitmap {
        pixels: Arc<Pixmap>,
        transform: Transform,
        opacity: f32,
    },
}

impl DockFrame {
    /// Creates an empty frame with the given physical pixel dimensions.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            commands: Vec::new(),
            hit_shapes: Vec::new(),
            interactive_dock_backdrop: None,
            clip_bottom: None,
        }
    }

    pub(crate) fn fill_rounded(&mut self, rect: Rect, radius: f32, color: Color) {
        self.commands.push(DrawCommand::Fill {
            rect,
            radius,
            color,
        });
    }

    pub(crate) fn stroke_rounded(&mut self, rect: Rect, radius: f32, width: f32, color: Color) {
        self.commands.push(DrawCommand::Stroke {
            rect,
            radius,
            width,
            color,
        });
    }

    pub(crate) fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
        self.commands.push(DrawCommand::Line {
            from,
            to,
            width,
            color,
        });
    }

    pub(crate) fn filled_circle(&mut self, center: (f32, f32), radius: f32, color: Color) {
        self.commands.push(DrawCommand::Circle {
            center,
            radius,
            stroke: None,
            color,
        });
    }

    pub(crate) fn stroke_circle(
        &mut self,
        center: (f32, f32),
        radius: f32,
        width: f32,
        color: Color,
    ) {
        self.commands.push(DrawCommand::Circle {
            center,
            radius,
            stroke: Some(width),
            color,
        });
    }

    pub(crate) fn filled_polygon(&mut self, points: &[(f32, f32)], color: Color) {
        if points.len() < 3 || points.len() > 4 {
            debug_assert!(
                points.len() <= 4,
                "DrawCommand::Polygon supports up to 4 vertices"
            );
            return;
        }
        let mut storage = [(0.0, 0.0); 4];
        storage[..points.len()].copy_from_slice(points);
        self.commands.push(DrawCommand::Polygon {
            points: storage,
            len: points.len() as u8,
            color,
        });
    }

    pub(crate) fn glow(&mut self, rect: Rect, spread: f32, color: Color, strength: f32) {
        self.commands.push(DrawCommand::Glow {
            rect,
            spread,
            color,
            strength,
        });
    }

    pub(crate) fn shadow(&mut self, rect: Rect, radius: f32, blur: f32, offset: f32, color: Color) {
        self.commands.push(DrawCommand::Shadow {
            rect,
            radius,
            blur,
            offset,
            color,
        });
    }

    pub(crate) fn bitmap(&mut self, pixels: Arc<Pixmap>, transform: Transform, opacity: f32) {
        self.commands.push(DrawCommand::Bitmap {
            pixels,
            transform,
            opacity,
        });
    }

    pub(crate) fn hit_shape(&mut self, rect: Rect, radius: f32) {
        self.hit_shapes.push(HitShape { rect, radius });
    }

    /// Bounding box of every pixel this frame paints or keeps interactive, in
    /// window pixels. `None` when the frame draws nothing.
    ///
    /// The layered window is far larger than the dock so magnified icons and
    /// tooltips have room; this is the box the window may actually claim.
    #[must_use]
    pub fn painted_bounds(&self) -> Option<Rect> {
        let mut bounds: Option<Rect> = None;
        let mut extend = |rect: Rect| {
            bounds = Some(match bounds {
                Some(current) => Rect::from_ltrb(
                    current.left().min(rect.left()),
                    current.top().min(rect.top()),
                    current.right().max(rect.right()),
                    current.bottom().max(rect.bottom()),
                ),
                None => rect,
            });
        };

        for command in &self.commands {
            match *command {
                DrawCommand::Fill { rect, .. } | DrawCommand::FillVerticalGradient { rect, .. } => {
                    extend(rect);
                }
                DrawCommand::Stroke { rect, width, .. }
                | DrawCommand::StrokeVerticalGradient { rect, width, .. } => {
                    // D2D strokes straddle the path, so half the width lands outside.
                    extend(rect.inset(-width / 2.0));
                }
                DrawCommand::Line {
                    from, to, width, ..
                } => extend(
                    Rect::from_ltrb(
                        from.0.min(to.0),
                        from.1.min(to.1),
                        from.0.max(to.0),
                        from.1.max(to.1),
                    )
                    .inset(-width / 2.0),
                ),
                DrawCommand::Circle {
                    center,
                    radius,
                    stroke,
                    ..
                } => {
                    let outer = radius + stroke.unwrap_or(0.0) / 2.0;
                    extend(Rect::from_center(
                        Point::new(center.0, center.1),
                        outer * 2.0,
                        outer * 2.0,
                    ));
                }
                DrawCommand::Polygon { points, len, .. } => {
                    let used = &points[..usize::from(len).min(points.len())];
                    if let Some(&(x, y)) = used.first() {
                        let mut rect = Rect::new(x, y, 0.0, 0.0);
                        for &(x, y) in used {
                            rect = Rect::from_ltrb(
                                rect.left().min(x),
                                rect.top().min(y),
                                rect.right().max(x),
                                rect.bottom().max(y),
                            );
                        }
                        extend(rect);
                    }
                }
                DrawCommand::Glow { rect, spread, .. } => extend(rect.inset(-spread)),
                DrawCommand::Shadow {
                    rect, blur, offset, ..
                } => {
                    // The GPU blur pads by three standard deviations at
                    // sigma = blur / 2; the CPU box-blur approximation pads by
                    // three box radii plus two pixels, which is the wider one.
                    let box_radius = (blur * 0.5).round().clamp(1.0, 64.0);
                    let pad = (box_radius * 3.0 + 2.0).max((blur.max(1.0) * 1.5).ceil() + 1.0);
                    extend(rect.translate(0.0, offset).inset(-pad));
                }
                DrawCommand::Bitmap {
                    ref pixels,
                    transform,
                    ..
                } => {
                    let (width, height) = (pixels.width() as f32, pixels.height() as f32);
                    let mut corners = [
                        tiny_skia::Point::from_xy(0.0, 0.0),
                        tiny_skia::Point::from_xy(width, 0.0),
                        tiny_skia::Point::from_xy(0.0, height),
                        tiny_skia::Point::from_xy(width, height),
                    ];
                    transform.map_points(&mut corners);
                    if let Some(first) = corners.first() {
                        let mut rect = Rect::new(first.x, first.y, 0.0, 0.0);
                        for corner in &corners[1..] {
                            rect = Rect::from_ltrb(
                                rect.left().min(corner.x),
                                rect.top().min(corner.y),
                                rect.right().max(corner.x),
                                rect.bottom().max(corner.y),
                            );
                        }
                        extend(rect);
                    }
                }
            }
        }

        // Interactive geometry counts even when nothing paints it: with the
        // native glass backdrop the dock frame draws no capsule at all.
        for shape in &self.hit_shapes {
            extend(shape.rect);
        }
        if let Some((rect, _)) = self.interactive_dock_backdrop {
            extend(rect);
        }
        bounds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Pixmap;

    fn assert_bounds(frame: &DockFrame, left: f32, top: f32, right: f32, bottom: f32) {
        let bounds = frame.painted_bounds().expect("bounds");
        assert_eq!(
            (
                bounds.left().round(),
                bounds.top().round(),
                bounds.right().round(),
                bounds.bottom().round()
            ),
            (left, top, right, bottom)
        );
    }

    #[test]
    fn empty_frame_has_no_bounds() {
        assert!(DockFrame::new(400, 200).painted_bounds().is_none());
    }

    #[test]
    fn shadow_blur_and_offset_grow_the_bounds() {
        let mut frame = DockFrame::new(400, 200);
        frame.shadow(
            Rect::new(100.0, 100.0, 50.0, 20.0),
            8.0,
            12.0,
            6.0,
            Color::rgb(0, 0, 0),
        );
        // Box radius 6, so the CPU pad of 3 * 6 + 2 = 20 wins.
        assert_bounds(&frame, 80.0, 86.0, 170.0, 146.0);
    }

    #[test]
    fn stroke_grows_by_half_its_width() {
        let mut frame = DockFrame::new(400, 200);
        frame.stroke_rounded(
            Rect::new(10.0, 10.0, 100.0, 40.0),
            6.0,
            4.0,
            Color::rgb(0, 0, 0),
        );
        assert_bounds(&frame, 8.0, 8.0, 112.0, 52.0);
    }

    #[test]
    fn bitmap_bounds_follow_the_transform() {
        let mut frame = DockFrame::new(400, 200);
        let pixels = Arc::new(Pixmap::new(16, 16).expect("pixmap"));
        frame.bitmap(
            pixels,
            Transform::from_scale(2.0, 2.0).post_translate(30.0, 40.0),
            1.0,
        );
        assert_bounds(&frame, 30.0, 40.0, 62.0, 72.0);
    }

    #[test]
    fn hit_shapes_count_without_painted_pixels() {
        let mut frame = DockFrame::new(400, 200);
        frame.hit_shape(Rect::new(20.0, 30.0, 200.0, 60.0), 12.0);
        assert_bounds(&frame, 20.0, 30.0, 220.0, 90.0);
    }

    #[test]
    fn painted_pixels_outside_hit_shapes_still_count() {
        let mut frame = DockFrame::new(400, 200);
        frame.hit_shape(Rect::new(100.0, 100.0, 80.0, 40.0), 10.0);
        frame.glow(
            Rect::new(40.0, 40.0, 20.0, 20.0),
            6.0,
            Color::rgb(0, 0, 0),
            1.0,
        );
        assert_bounds(&frame, 34.0, 34.0, 180.0, 140.0);
    }
}
