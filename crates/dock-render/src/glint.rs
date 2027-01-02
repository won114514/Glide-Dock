//! The only raster used by the Dock's glass overlay is a short, movable
//! reflection. Its alpha depends on pointer position and shape alone.

use crate::frame::DockFrame;
use dock_core::Rect;
use dock_core::liquid_glass::rounded_rect_sdf;
use dock_engine::surfaces::Surface;
use std::sync::{Arc, LazyLock};
use tiny_skia::{ColorU8, Pixmap, PremultipliedColorU8, Transform};

const GLINT_HALF_SPAN_DIP: f32 = 91.0;

static GLINT_COLORS: LazyLock<[PremultipliedColorU8; 256]> = LazyLock::new(|| {
    std::array::from_fn(|a| ColorU8::from_rgba(248, 252, 255, a as u8).premultiply())
});

#[derive(Clone, Copy, PartialEq)]
struct GlintKey {
    height: u32,
    radius: f32,
    scale: f32,
    opacity_u8: u8,
}

pub(crate) fn draw(
    frame: &mut DockFrame,
    cache: &mut Option<GlintCache>,
    surface: Surface,
    position: f32,
    strength: f32,
) {
    if strength <= 0.005 || !position.is_finite() || !strength.is_finite() {
        return;
    }
    let dock = surface.rect;
    let key = GlintKey {
        height: dock.height as u32,
        radius: surface.radius.min(dock.width * 0.5),
        scale: surface.scale,
        opacity_u8: (surface.opacity * 255.).round() as u8,
    };
    if cache.as_ref().is_some_and(|current| current.key != key) {
        *cache = None;
    }
    let cache = cache.get_or_insert_with(|| GlintCache::new(key));
    let x = ((position - dock.x) * 0.5).round() * 2.;
    if let Some((offset, pixels)) = cache.strip(x as i32, dock.width as u32) {
        frame.bitmap(
            pixels,
            Transform::from_translate(dock.x + offset, dock.y),
            strength.min(1.),
        );
    }
}

#[inline]
fn smooth(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn gaussian(x: f32) -> f32 {
    (-0.5 * x * x).exp()
}

// The rounded ends mirror each other. All columns in the straight section
// share one mask column and all center positions share a single GPU texture.
pub(crate) struct GlintCache {
    key: GlintKey,
    span: i32,
    columns: usize,
    mask: Vec<f32>,
    gaussian: Vec<f32>,
    center: Option<Arc<Pixmap>>,
    edge: Option<(i32, u32, Arc<Pixmap>)>,
}

impl GlintCache {
    fn new(key: GlintKey) -> Self {
        let radius = key.radius;
        let scale = key.scale.clamp(0.5, 4.0);
        let half = GLINT_HALF_SPAN_DIP * scale;
        let span = half.ceil() as i32;
        let sigma = (half * 0.42).max(16.0);
        let weights = (-span..span)
            .map(|dx| {
                let x = dx as f32 + 0.5;
                gaussian(x / sigma) * smooth((half - x.abs()) / (0.22 * half))
            })
            .collect();
        let columns = (key.height.div_ceil(2) + 1) as usize;
        let dummy_w = key.height.saturating_mul(2).max(128) as f32;
        let dock = Rect::new(0.0, 0.0, dummy_w, key.height as f32);
        let strength = 0.72 + 0.28 * f32::from(key.opacity_u8) / 255.0;
        let mut mask = Vec::with_capacity(columns * key.height as usize);
        for y in 0..key.height {
            for x in 0..columns {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let d = rounded_rect_sdf(px, py, dock, radius);
                let depth = (-d / scale).max(0.0);
                // A soft white reflection tracks the pointer. The permanent
                // surface highlights come from the shared material overlay.
                let facing = if py < dock.height * 0.5 { 1.0 } else { 0.6 };
                let light = 0.13 * gaussian(depth / 1.6) + 0.075 * gaussian(depth / 4.3);
                mask.push(light * facing * strength * (0.5 - d).clamp(0., 1.) * 255.0);
            }
        }
        Self {
            key,
            columns,
            mask,
            span,
            gaussian: weights,
            center: None,
            edge: None,
        }
    }

    fn strip(&mut self, x: i32, dock_w: u32) -> Option<(f32, Arc<Pixmap>)> {
        let w = dock_w as i32;
        let left = x.saturating_sub(self.span).max(0);
        let right = x.saturating_add(self.span).min(w);
        if right <= left {
            return None;
        }
        let central = left >= self.columns as i32
            && w - right >= self.columns as i32
            && (right - left) == 2 * self.span;
        if let Some(p) = if central {
            self.center.as_ref()
        } else {
            self.edge
                .as_ref()
                .filter(|(old_x, old_w, _)| *old_x == x && *old_w == dock_w)
                .map(|(_, _, p)| p)
        } {
            return Some((left as f32, Arc::clone(p)));
        }
        let mut pixmap = Pixmap::new((right - left) as u32, self.key.height)?;
        let width = (right - left) as usize;
        let weights = &self.gaussian[(left - x + self.span) as usize..];
        // Only the end caps vary horizontally. The straight section can skip
        // entire spans when even the peak Gaussian weight rounds to zero.
        let cap = (self.columns as i32 - 1).min(w / 2);
        let start = (cap.clamp(left, right) - left) as usize;
        let end = ((w - cap).clamp(left, right) - left) as usize;
        let colors = &*GLINT_COLORS;
        let paint = |pixel: &mut PremultipliedColorU8, alpha: f32| {
            if alpha >= 0.5 {
                *pixel = colors[usize::from(alpha.round() as u8)];
            }
        };
        for (row, mask) in pixmap
            .pixels_mut()
            .chunks_exact_mut(width)
            .zip(self.mask.chunks_exact(self.columns))
        {
            for i in (0..start).chain(end..width) {
                let px = left + i as i32;
                paint(&mut row[i], mask[px.min(w - 1 - px) as usize] * weights[i]);
            }
            let lip = mask[cap as usize];
            if lip >= 0.5 {
                for (pixel, &weight) in row[start..end].iter_mut().zip(&weights[start..end]) {
                    paint(pixel, lip * weight);
                }
            }
        }
        let pixels = Arc::new(pixmap);
        if central {
            self.center = Some(pixels.clone());
        } else {
            self.edge = Some((x, dock_w, pixels.clone()));
        }
        Some((left as f32, pixels))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glint_spans_match_per_pixel_mask_at_caps_and_center() {
        for scale in [1.0, 1.25, 2.0] {
            let mut cache = GlintCache::new(GlintKey {
                height: (68.0 * scale) as u32,
                radius: 22.0 * scale,
                scale,
                opacity_u8: 230,
            });
            for width in [63, 64, 461] {
                for x in [
                    -cache.span + 1,
                    0,
                    27,
                    width / 2,
                    width - 1,
                    width + cache.span - 1,
                ] {
                    let (left, strip) = cache.strip(x, width as u32).unwrap();
                    for (i, pixel) in strip.pixels().iter().enumerate() {
                        let px = left as i32 + (i % strip.width() as usize) as i32;
                        let py = i / strip.width() as usize;
                        let column = (px.min(width - 1 - px) as usize).min(cache.columns - 1);
                        let lip = cache.mask[py * cache.columns + column];
                        let weight = cache.gaussian[(px - x + cache.span) as usize];
                        let alpha = (lip * weight).round() as u8;
                        let expected = ColorU8::from_rgba(248, 252, 255, alpha).premultiply();
                        assert_eq!(
                            *pixel, expected,
                            "scale={scale}, width={width}, x={x}, i={i}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "manual Release timing"]
    fn perf_glint_reuse() {
        use std::{hint::black_box, time::Instant};
        for dpi in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let w = (900.0 * dpi) as u32;
            let key = GlintKey {
                height: (68.0 * dpi) as u32,
                radius: 22.0 * dpi,
                scale: dpi,
                opacity_u8: 230,
            };
            for reuse in [false, true] {
                let mut cache = GlintCache::new(key);
                let start = Instant::now();
                for i in 0..500 {
                    if !reuse {
                        cache.center = None;
                    }
                    black_box(cache.strip(((200 + i) as f32 * dpi) as i32, w).unwrap());
                }
                println!(
                    "glint scale={dpi} reuse={reuse} total_us={}",
                    start.elapsed().as_micros()
                );
            }
        }
    }

    #[test]
    fn glint_reuses_center_and_clips_ends() {
        let mut cache = GlintCache::new(GlintKey {
            height: 68,
            radius: 22f32,
            scale: 1f32,
            opacity_u8: 230,
        });
        let (x, a) = cache.strip(200, 640).unwrap();
        let (y, b) = cache.strip(320, 640).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(y - x, 120.0);
        let (_, c) = cache.strip(2, 640).unwrap();
        assert_eq!(c.pixel(0, 0).unwrap().alpha(), 0);
        assert!(!Arc::ptr_eq(&a, &c));
        assert!(Arc::ptr_eq(&a, &cache.strip(350, 720).unwrap().1));
    }

    #[test]
    fn cursor_glint_is_cropped_and_clipped_to_capsule() {
        let (ox, strip) = GlintCache::new(GlintKey {
            height: 68,
            radius: 22f32,
            scale: 1f32,
            opacity_u8: 230,
        })
        .strip(200, 400)
        .expect("glint");
        assert!(strip.width() < 400);
        assert!(ox > 0.0);
        let peak = strip.pixel(strip.width() / 2, 1).expect("peak");
        assert!(peak.alpha() > 30, "expected lit glint peak, got {peak:?}");
        let mid = strip.width() / 2;
        assert!(strip.pixel(mid, 0).unwrap().alpha() <= 55);
        // Reflection fades inward without a dark trough or second ridge.
        for y in 1..15 {
            let p = strip.pixel(mid, y).unwrap();
            assert!(p.alpha() <= strip.pixel(mid, y - 1).unwrap().alpha());
            assert!(p.red().abs_diff(p.alpha()) <= 2);
        }
        assert_eq!(strip.pixel(mid, 25).unwrap().alpha(), 0);
        // Far from glint x, intensity fades significantly.
        let edge = strip.pixel(1, 1).expect("edge");
        assert!(edge.alpha() < peak.alpha());
    }
}
