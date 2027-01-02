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
    /// Resting icon edge length in device pixels for CPU downscale caching.
    pub resting_icon_px: Option<u32>,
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
    #[inline]
    pub fn span(self, y: i32) -> Option<(i32, i32)> {
        let y = y as f32;
        if y < self.rect.top() || y >= self.rect.bottom() {
            return None;
        }
        // Icon rectangles cover the same horizontal interval on every row.
        let inset = if self.radius == 0.0 {
            0.0
        } else {
            let r = self
                .radius
                .clamp(0.0, self.rect.width.min(self.rect.height) / 2.0);
            let dy = (self.rect.top() + r - y)
                .max(y - self.rect.bottom() + r)
                .max(0.0);
            r - (r * r - dy * dy).max(0.0).sqrt()
        };
        let left = (self.rect.left() + inset).ceil() as i32;
        let right = (self.rect.right() - inset).ceil() as i32;
        (left < right).then_some((left, right))
    }
}

/// Window bounds of a transformed bitmap. Source regions are drawn at the
/// local origin, so only their dimensions participate in the transform.
#[must_use]
#[inline]
pub fn bitmap_bounds(pixels: &Pixmap, src_rect: Option<Rect>, transform: Transform) -> Rect {
    let (width, height) = match src_rect {
        Some(src) => (src.width, src.height),
        None => (pixels.width() as f32, pixels.height() as f32),
    };
    // Each source axis contributes independently to the extrema of an affine
    // transform, including tilted and mirrored icons.
    let (xx, xy) = (transform.sx * width, transform.ky * width);
    let (yx, yy) = (transform.kx * height, transform.sy * height);
    Rect::from_ltrb(
        xx.min(0.0) + yx.min(0.0) + transform.tx,
        xy.min(0.0) + yy.min(0.0) + transform.ty,
        xx.max(0.0) + yx.max(0.0) + transform.tx,
        xy.max(0.0) + yy.max(0.0) + transform.ty,
    )
}

/// A draw operation with straight-alpha colors and premultiplied bitmap assets.
#[allow(missing_docs)]
pub enum DrawCommand {
    /// A continuous five-stop linear gradient. Width zero fills the path.
    Gradient {
        rect: Rect,
        radius: f32,
        width: f32,
        ramp: crate::surfaces::Ramp,
    },
    Fill {
        rect: Rect,
        radius: f32,
        color: Color,
    },
    Stroke {
        rect: Rect,
        radius: f32,
        width: f32,
        color: Color,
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
        src_rect: Option<Rect>,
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
            resting_icon_px: None,
        }
    }

    pub fn fill_rounded(&mut self, rect: Rect, radius: f32, color: Color) {
        self.commands.push(DrawCommand::Fill {
            rect,
            radius,
            color,
        });
    }

    pub fn stroke_rounded(&mut self, rect: Rect, radius: f32, width: f32, color: Color) {
        self.commands.push(DrawCommand::Stroke {
            rect,
            radius,
            width,
            color,
        });
    }

    pub fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
        self.commands.push(DrawCommand::Line {
            from,
            to,
            width,
            color,
        });
    }

    pub fn filled_circle(&mut self, center: (f32, f32), radius: f32, color: Color) {
        self.commands.push(DrawCommand::Circle {
            center,
            radius,
            stroke: None,
            color,
        });
    }

    pub fn stroke_circle(&mut self, center: (f32, f32), radius: f32, width: f32, color: Color) {
        self.commands.push(DrawCommand::Circle {
            center,
            radius,
            stroke: Some(width),
            color,
        });
    }

    pub fn filled_polygon(&mut self, points: &[(f32, f32)], color: Color) {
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

    pub fn glow(&mut self, rect: Rect, spread: f32, color: Color, strength: f32) {
        self.commands.push(DrawCommand::Glow {
            rect,
            spread,
            color,
            strength,
        });
    }

    pub fn shadow(&mut self, rect: Rect, radius: f32, blur: f32, offset: f32, color: Color) {
        self.commands.push(DrawCommand::Shadow {
            rect,
            radius,
            blur,
            offset,
            color,
        });
    }

    pub fn bitmap(&mut self, pixels: Arc<Pixmap>, transform: Transform, opacity: f32) {
        self.commands.push(DrawCommand::Bitmap {
            pixels,
            src_rect: None,
            transform,
            opacity,
        });
    }

    pub fn bitmap_region(
        &mut self,
        pixels: Arc<Pixmap>,
        src_rect: Rect,
        transform: Transform,
        opacity: f32,
    ) {
        self.commands.push(DrawCommand::Bitmap {
            pixels,
            src_rect: Some(src_rect),
            transform,
            opacity,
        });
    }

    pub fn hit_shape(&mut self, rect: Rect, radius: f32) {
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
                DrawCommand::Fill { rect, .. } => extend(rect),
                DrawCommand::Gradient { rect, width, .. }
                | DrawCommand::Stroke { rect, width, .. } => {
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
                    if let Some((&(x, y), rest)) = used.split_first() {
                        let mut rect = Rect::new(x, y, 0.0, 0.0);
                        for &(x, y) in rest {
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
                    src_rect,
                    transform,
                    ..
                } => extend(bitmap_bounds(pixels, src_rect, transform)),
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
    fn rectangular_spans_use_half_open_pixel_edges() {
        let icon = HitShape {
            rect: Rect::new(-2.25, 1.25, 5.25, 2.75),
            radius: 0.0,
        };
        assert_eq!(icon.span(1), None);
        assert_eq!(icon.span(2), Some((-2, 3)));
        assert_eq!(icon.span(3), Some((-2, 3)));
        assert_eq!(icon.span(4), None);
        let narrow = HitShape {
            rect: Rect::new(1.25, 0.0, 0.75, 1.0),
            radius: 0.0,
        };
        assert_eq!(narrow.span(0), None);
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
    fn bitmap_region_bounds_match_all_transformed_corners() {
        let pixels = Pixmap::new(64, 32).expect("pixmap");
        let region = Rect::new(7.0, 3.0, 19.0, 11.0);
        for transform in [
            Transform::identity(),
            Transform::from_scale(-1.25, 0.75).post_translate(-5.5, 7.0),
            Transform::from_row(1.5, -0.3, 0.2, 0.75, 30.0, 80.0),
            Transform::from_rotate(123.0),
        ] {
            let mut corners = [
                tiny_skia::Point::from_xy(0.0, 0.0),
                tiny_skia::Point::from_xy(region.width, 0.0),
                tiny_skia::Point::from_xy(0.0, region.height),
                tiny_skia::Point::from_xy(region.width, region.height),
            ];
            transform.map_points(&mut corners);
            let expected = tiny_skia::Rect::from_points(&corners).expect("bounds");
            assert_eq!(
                bitmap_bounds(&pixels, Some(region), transform),
                Rect::from_ltrb(
                    expected.left(),
                    expected.top(),
                    expected.right(),
                    expected.bottom()
                )
            );
        }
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
