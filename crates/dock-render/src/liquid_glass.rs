//! Pure-CPU signed-distance-field optics for the Liquid Glass material.
//!
//! Renders the shared foreground Fresnel specular rim, restrained prismatic
//! edge dispersion, inner lens sheen, micro-contrast hairline, and interactive
//! cursor glint as premultiplied `Pixmap` layers so CPU (`tiny-skia`), GPU
//! (`Direct2D`), and offline previews stay pixel-identical with zero `unsafe`.

use crate::cache::LiquidOverlayKey;
use dock_core::Rect;
use dock_core::theme::ResolvedTheme;
use std::sync::Arc;
use tiny_skia::{ColorU8, Pixmap};

const BEZEL_WIDTH_DIP: f32 = 13.0;
const BEZEL_HEIGHT_DIP: f32 = 9.0;
const SHININESS: f32 = 6.0;
const PRIMARY_LIGHT_ANGLE: f32 = -116.0_f32 * std::f32::consts::PI / 180.0;
const BOUNCE_LIGHT_ANGLE: f32 = 64.0_f32 * std::f32::consts::PI / 180.0;
const GLINT_HALF_SPAN_DIP: f32 = 130.0;

#[inline]
fn rect_parts(rect: Rect, radius: f32) -> (f32, f32, f32, f32, f32) {
    let r = radius.clamp(0.0, rect.width.min(rect.height) * 0.5);
    (
        rect.x + rect.width * 0.5,
        rect.y + rect.height * 0.5,
        (rect.width * 0.5 - r).max(0.0),
        (rect.height * 0.5 - r).max(0.0),
        r,
    )
}

/// Rounded-rectangle signed distance field (negative inside, positive outside).
#[inline]
pub(crate) fn sdf(px: f32, py: f32, rect: Rect, radius: f32) -> f32 {
    let (cx, cy, hx, hy, r) = rect_parts(rect, radius);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
}

/// Outward unit gradient of the rounded-rectangle SDF.
#[inline]
pub(crate) fn gradient(px: f32, py: f32, rect: Rect, radius: f32) -> (f32, f32) {
    let (cx, cy, hx, hy, _) = rect_parts(rect, radius);
    let dx = px - cx;
    let dy = py - cy;
    let qx = dx.abs() - hx;
    let qy = dy.abs() - hy;
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    let (gx, gy) = if ax > 0.0 || ay > 0.0 {
        let len = (ax * ax + ay * ay).sqrt().max(1e-6);
        (dx.signum() * ax / len, dy.signum() * ay / len)
    } else if qx >= qy {
        (dx.signum(), 0.0)
    } else {
        (0.0, dy.signum())
    };
    let len = (gx * gx + gy * gy).sqrt();
    if len > 1e-6 {
        (gx / len, gy / len)
    } else {
        (0.0, -1.0)
    }
}

/// Anti-aliased pixel coverage derived from signed distance.
#[inline]
pub(crate) fn coverage(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// Convex squircle bezel height in `0..=1` (`x = 0` outer edge, `x = 1` interior).
#[inline]
pub(crate) fn bezel_height(x: f32) -> f32 {
    let u = (1.0 - x).clamp(0.0, 1.0);
    (1.0 - u.powi(4)).max(0.0).powf(0.25)
}

/// Singularity-free unnormalized surface normal `(outward_tilt, up)` across
/// the convex squircle bezel.
#[inline]
pub(crate) fn normal_raw(x: f32, bezel: f32, thickness: f32) -> (f32, f32) {
    let u = (1.0 - x).clamp(0.0, 1.0);
    let h_cubed = (1.0 - u.powi(4)).max(0.0).powf(0.75);
    (thickness * u * u * u, bezel * h_cubed)
}

/// Inward lateral Snell displacement in pixels for a ray entering at `x`.
pub(crate) fn snell_displacement(x: f32, bezel: f32, thickness: f32, base: f32, ior: f32) -> f32 {
    let (outward, up) = normal_raw(x, bezel, thickness);
    let len = (outward * outward + up * up).sqrt();
    if len <= 1e-6 {
        return 0.0;
    }
    let sin1 = (outward / len).clamp(0.0, 1.0);
    let theta1 = sin1.asin();
    let theta2 = (sin1 / ior.max(1.0001)).clamp(0.0, 1.0).asin();
    (base + thickness * bezel_height(x)) * (theta1 - theta2).tan()
}

/// Precomputed symmetric 1D Snell displacement table across the bevel width.
pub(crate) struct DisplacementLut {
    entries: Vec<f32>,
}

impl DisplacementLut {
    pub(crate) fn new(resolution: usize, bezel: f32, thickness: f32, base: f32, ior: f32) -> Self {
        let n = resolution.max(2);
        let entries = (0..n)
            .map(|index| {
                let x = index as f32 / (n - 1) as f32;
                snell_displacement(x, bezel, thickness, base, ior)
            })
            .collect();
        Self { entries }
    }

    pub(crate) fn at(&self, x: f32) -> f32 {
        let last = (self.entries.len() - 1) as f32;
        let position = (x.clamp(0.0, 1.0) * last).min(last);
        let low = position.floor() as usize;
        let high = (low + 1).min(self.entries.len() - 1);
        let fraction = position - low as f32;
        self.entries[low] * (1.0 - fraction) + self.entries[high] * fraction
    }
}

#[inline]
fn alpha_u8(alpha: f32) -> u8 {
    alpha.round().clamp(0.0, 255.0) as u8
}

#[inline]
fn channel_u8(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

#[inline]
fn mix3(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

#[inline]
fn composite_over(
    dst_rgb: (f32, f32, f32),
    dst_a: f32,
    src_rgb: (f32, f32, f32),
    src_a: f32,
) -> ((f32, f32, f32), f32) {
    let sa = src_a.clamp(0.0, 1.0);
    if sa <= 1e-4 {
        return (dst_rgb, dst_a);
    }
    let da = dst_a.clamp(0.0, 1.0);
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-4 {
        return ((0.0, 0.0, 0.0), 0.0);
    }
    let inv = 1.0 / out_a;
    let r = (src_rgb.0 * sa + dst_rgb.0 * da * (1.0 - sa)) * inv;
    let g = (src_rgb.1 * sa + dst_rgb.1 * da * (1.0 - sa)) * inv;
    let b = (src_rgb.2 * sa + dst_rgb.2 * da * (1.0 - sa)) * inv;
    ((r, g, b), out_a)
}

/// Renders the static Liquid Glass optical overlay (Fresnel specular rim,
/// restrained prismatic dispersion, inner lens sheen, and contrast hairline).
///
/// Every pixel outside the rounded capsule (`coverage == 0.0`) remains strictly
/// transparent so nothing spills beyond the DWM `HostBackdropBrush` clip.
pub(crate) fn render_static_overlay(
    width: u32,
    height: u32,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    let opacity = opacity.clamp(0.0, 1.0);
    if width == 0 || height == 0 {
        return None;
    }
    let rim_vis = 0.72 + 0.28 * opacity;
    let sheen_vis = 0.55 + 0.45 * opacity;
    let scale = scale.clamp(0.5, 4.0);
    let dock = Rect::new(0.0, 0.0, width as f32, height as f32);
    let bezel = (BEZEL_WIDTH_DIP * scale).max(1.0);
    let thickness = (BEZEL_HEIGHT_DIP * scale).max(0.0);
    let (l1x, l1y) = (PRIMARY_LIGHT_ANGLE.cos(), PRIMARY_LIGHT_ANGLE.sin());
    let (l2x, l2y) = (BOUNCE_LIGHT_ANGLE.cos(), BOUNCE_LIGHT_ANGLE.sin());
    let inv_h = 1.0 / (height as f32).max(1.0);
    let hairline_px = scale.clamp(0.85, 2.0);
    let fringe_band = (3.5 * scale).max(1.5);

    let (
        primary_peak,
        bounce_peak,
        hairline_light,
        hairline_shadow,
        shadow_rgb,
        top_sheen_peak,
        bot_sheen_peak,
        inner_rim_shadow,
        fringe_weight,
    ) = match theme {
        ResolvedTheme::Dark => (
            0.78_f32,
            0.34_f32,
            0.22_f32,
            0.16_f32,
            (10.0, 14.0, 28.0),
            0.18_f32,
            0.075_f32,
            0.24_f32,
            0.26_f32,
        ),
        ResolvedTheme::Light => (
            0.93_f32,
            0.52_f32,
            0.26_f32,
            0.13_f32,
            (15.0, 23.0, 42.0),
            0.34_f32,
            0.16_f32,
            0.18_f32,
            0.20_f32,
        ),
    };

    let cool_tint = (208.0, 240.0, 255.0);
    let warm_tint = (246.0, 224.0, 255.0);
    let white = (255.0, 255.0, 255.0);

    let mut out = Pixmap::new(width, height)?;
    let pixels = out.pixels_mut();

    for oy in 0..height {
        let py = oy as f32 + 0.5;
        let v = py * inv_h;
        // Sculpted inner lens gloss concentrated at the top arc with a gentle bottom bounce.
        let top_t = ((0.26 - v) / 0.26).clamp(0.0, 1.0);
        let top_sheen = top_t * top_t * top_sheen_peak;
        let bot_t = ((v - 0.82) / 0.18).clamp(0.0, 1.0);
        let bot_sheen = bot_t * bot_t * bot_sheen_peak;
        let sheen_a = (top_sheen + bot_sheen) * sheen_vis;
        let sheen_rgb = if bot_sheen > top_sheen {
            (225.0, 238.0, 255.0)
        } else {
            white
        };

        let row = (oy * width) as usize;
        for ox in 0..width {
            let px = ox as f32 + 0.5;
            let distance = sdf(px, py, dock, radius);
            let aa = coverage(distance);
            if aa <= 0.0 {
                continue;
            }

            let mut rgb = (0.0, 0.0, 0.0);
            let mut a = 0.0_f32;

            // Layer 1: Inner top/bottom lens sheen.
            if sheen_a > 0.002 {
                (rgb, a) = composite_over(rgb, a, sheen_rgb, sheen_a * aa);
            }

            let inside = -distance;
            if inside <= bezel {
                let x = (inside / bezel).clamp(0.0, 1.0);
                let (outward, up) = normal_raw(x, bezel, thickness);
                let len = (outward * outward + up * up).sqrt().max(1e-6);
                let (gx, gy) = gradient(px, py, dock, radius);
                let nx = outward * gx / len;
                let ny = outward * gy / len;
                let nz = up / len;

                let fresnel = (1.0 - nz).clamp(0.0, 1.0).powi(3);
                let facing1 = nx * l1x + ny * l1y;
                let ndoth1 = ((facing1 + nz) * std::f32::consts::FRAC_1_SQRT_2).max(0.0);
                let grazing1 = fresnel * (0.24 + 0.76 * facing1.max(0.0).powf(1.4));
                let spec1 = (ndoth1.powf(SHININESS) * (0.30 + 0.70 * fresnel) * 0.72
                    + grazing1 * 0.54)
                    .min(1.0)
                    * primary_peak;

                let facing2 = nx * l2x + ny * l2y;
                let ndoth2 = ((facing2 + nz) * std::f32::consts::FRAC_1_SQRT_2).max(0.0);
                let grazing2 = fresnel * facing2.max(0.0).powf(1.6) * 0.48;
                let spec2 = (ndoth2.powf(SHININESS * 0.8) * (0.28 + 0.72 * fresnel) * 0.65
                    + grazing2 * 0.46)
                    .min(1.0)
                    * bounce_peak;

                let rim_dark = (-facing1).max(0.0) * fresnel * inner_rim_shadow;
                if rim_dark > 0.002 {
                    (rgb, a) = composite_over(rgb, a, shadow_rgb, rim_dark * rim_vis * aa);
                }

                // Restrained prismatic dispersion localized along the outer high-curvature rim.
                let fringe_t = (1.0 - (inside / fringe_band).clamp(0.0, 1.0)).max(0.0);
                let corner_curve = (gx.abs() * gy.abs() * 2.0).clamp(0.0, 1.0);
                let disp = fringe_t * (0.35 + 0.65 * corner_curve) * fresnel * fringe_weight;

                let hi_total = (spec1 + spec2).clamp(0.0, 1.0);
                if hi_total > 0.002 {
                    let prismatic = if facing1 >= 0.0 {
                        mix3(white, cool_tint, disp)
                    } else {
                        mix3(white, warm_tint, disp)
                    };
                    (rgb, a) = composite_over(rgb, a, prismatic, hi_total * rim_vis * aa);
                }

                // Subtle boundary hairline to keep the glass silhouette legible over
                // both pale and dark windows.
                let edge_t = (1.0 - (inside / hairline_px).clamp(0.0, 1.0)).max(0.0);
                if edge_t > 0.002 {
                    let edge_lit = facing1 > -0.15;
                    let (h_rgb, h_strength) = if edge_lit {
                        (white, hairline_light)
                    } else {
                        (shadow_rgb, hairline_shadow)
                    };
                    (rgb, a) = composite_over(rgb, a, h_rgb, edge_t * h_strength * rim_vis * aa);
                }
            }

            if a > 0.002 {
                pixels[row + ox as usize] = ColorU8::from_rgba(
                    channel_u8(rgb.0),
                    channel_u8(rgb.1),
                    channel_u8(rgb.2),
                    alpha_u8(a * 255.0),
                )
                .premultiply();
            }
        }
    }

    Some(out)
}

// The rounded ends mirror each other. All columns in the straight section
// share one mask column and all center positions share a single GPU texture.
pub(crate) struct GlintCache {
    pub key: LiquidOverlayKey,
    span: i32,
    columns: usize,
    mask: Vec<([u8; 3], f32)>,
    gaussian: Vec<f32>,
    center: Option<Arc<Pixmap>>,
    edge: Option<(i32, Arc<Pixmap>)>,
}

impl GlintCache {
    pub fn new(key: LiquidOverlayKey) -> Self {
        let radius = f32::from_bits(key.radius_bits);
        let scale = f32::from_bits(key.scale_bits).clamp(0.5, 4.0);
        let half = (GLINT_HALF_SPAN_DIP * scale).min(key.width as f32);
        let span = half.ceil() as i32;
        let sigma = (half * 0.42).max(16.0);
        let gaussian = (-span..span)
            .map(|dx| {
                let x = dx as f32 + 0.5;
                (-x * x / (2.0 * sigma * sigma)).exp()
            })
            .collect();
        let columns = (key.height.div_ceil(2) + 1).min(key.width.div_ceil(2)) as usize;
        let dock = Rect::new(0.0, 0.0, key.width as f32, key.height as f32);
        let rim_band = (14.0 * scale).max(2.0);
        let edge_band = (2.8 * scale).max(1.2);
        let (rim_peak, bloom_peak, cool) = if key.dark {
            (0.52, 0.14, (226.0, 242.0, 255.0))
        } else {
            (0.68, 0.22, (255.0, 255.0, 255.0))
        };
        let effective = 0.72 + 0.28 * f32::from(key.opacity_u8) / 255.0;
        let mut mask = Vec::with_capacity(columns * key.height as usize);
        for y in 0..key.height {
            for x in 0..columns {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let d = sdf(px, py, dock, radius);
                let (_, gy) = gradient(px, py, dock, radius);
                let edge = (1.0 + d / edge_band).clamp(0.0, 1.0);
                let inner = (1.0 + d / rim_band).clamp(0.0, 1.0);
                let a = edge * edge * rim_peak * (0.35 + 0.65 * gy.abs())
                    + inner * inner * bloom_peak * (0.45 + 0.55 * (-gy).max(0.0));
                let rgb = mix3((255.0, 255.0, 255.0), cool, 0.35 * (1.0 - edge));
                mask.push((
                    [channel_u8(rgb.0), channel_u8(rgb.1), channel_u8(rgb.2)],
                    a * effective * coverage(d) * 255.0,
                ));
            }
        }
        Self {
            key,
            columns,
            mask,
            span,
            gaussian,
            center: None,
            edge: None,
        }
    }

    pub fn strip(&mut self, x: i32) -> Option<(f32, Arc<Pixmap>)> {
        let w = self.key.width as i32;
        let left = (x - self.span).max(0);
        let right = (x + self.span).min(w);
        if right <= left {
            return None;
        }
        let central = left >= self.columns as i32 && w - right >= self.columns as i32;
        if let Some(p) = if central {
            self.center.as_ref()
        } else {
            self.edge
                .as_ref()
                .filter(|(old, _)| *old == x)
                .map(|(_, p)| p)
        } {
            return Some((left as f32, Arc::clone(p)));
        }
        let mut pixmap = Pixmap::new((right - left) as u32, self.key.height)?;
        let width = (right - left) as usize;
        let weights = &self.gaussian[(left - x + self.span) as usize..];
        for (row, mask) in pixmap
            .pixels_mut()
            .chunks_exact_mut(width)
            .zip(self.mask.chunks_exact(self.columns))
        {
            for (i, pixel) in row.iter_mut().enumerate() {
                let px = left + i as i32;
                let ([r, g, b], a) = mask[(px.min(w - 1 - px) as usize).min(self.columns - 1)];
                let alpha = a * weights[i];
                if alpha > 1.02 {
                    *pixel = ColorU8::from_rgba(r, g, b, alpha_u8(alpha)).premultiply();
                }
            }
        }
        let pixels = Arc::new(pixmap);
        if central {
            self.center = Some(pixels.clone());
        } else {
            self.edge = Some((x, pixels.clone()));
        }
        Some((left as f32, pixels))
    }
}

/// Synthesizes a refracted Liquid Glass capsule using true SDF Snell refraction,
/// subtle RGB chromatic dispersion, vibrancy lift, low-radius blur, and theme tint.
pub(crate) fn refract_backdrop(
    canvas: &Pixmap,
    rect: Rect,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    let scale = scale.clamp(0.5, 4.0);
    let opacity = opacity.clamp(0.0, 1.0);
    if rect.width <= 1.0 || rect.height <= 1.0 {
        return None;
    }

    let x0 = rect.x.floor() as i32;
    let y0 = rect.y.floor() as i32;
    let x1 = rect.right().ceil() as i32;
    let y1 = rect.bottom().ceil() as i32;
    let dst_w = (x1 - x0).max(1) as u32;
    let dst_h = (y1 - y0).max(1) as u32;

    let blur_radius = (dock_core::models::BackgroundStyle::LiquidGlass.blur_radius_dip() * scale)
        .round()
        .clamp(1.0, 16.0) as usize;
    let blurred = crate::blur::blur_canvas_region(canvas, rect, blur_radius)?;

    let cw = canvas.width() as i32;
    let ch = canvas.height() as i32;
    if cw <= 0 || ch <= 0 {
        return None;
    }
    let sharp_pixels = canvas.pixels();
    let blur_pixels = blurred.pixels();

    let bezel = (BEZEL_WIDTH_DIP * scale).max(1.0);
    let thickness = (BEZEL_HEIGHT_DIP * scale).max(0.0);
    let standoff = 5.0 * scale;
    let lut = DisplacementLut::new(256, bezel, thickness, standoff, 1.48);

    let tint = theme.background_tint_base(dock_core::models::BackgroundStyle::LiquidGlass);
    let tint_alpha = (f32::from(tint.a) / 255.0 * opacity).clamp(0.0, 0.92);
    let inv_tint = 1.0 - tint_alpha;
    let sat = dock_core::models::BackgroundStyle::LiquidGlass.saturation();
    let (v_scale, v_offset) = match theme {
        ResolvedTheme::Dark => (1.04_f32, 0.015_f32 * 255.0),
        ResolvedTheme::Light => (1.03_f32, 0.018_f32 * 255.0),
    };

    let sample_bilinear = |buf: &[tiny_skia::PremultipliedColorU8],
                           bw: usize,
                           bh: usize,
                           fx: f32,
                           fy: f32|
     -> (f32, f32, f32) {
        let sx = fx.clamp(0.0, (bw - 1) as f32);
        let sy = fy.clamp(0.0, (bh - 1) as f32);
        let ix0 = sx.floor() as usize;
        let iy0 = sy.floor() as usize;
        let ix1 = (ix0 + 1).min(bw - 1);
        let iy1 = (iy0 + 1).min(bh - 1);
        let tx = sx - ix0 as f32;
        let ty = sy - iy0 as f32;
        let p00 = buf[iy0 * bw + ix0];
        let p10 = buf[iy0 * bw + ix1];
        let p01 = buf[iy1 * bw + ix0];
        let p11 = buf[iy1 * bw + ix1];
        let lerp_c = |c00: u8, c10: u8, c01: u8, c11: u8| -> f32 {
            let top = f32::from(c00) + (f32::from(c10) - f32::from(c00)) * tx;
            let bot = f32::from(c01) + (f32::from(c11) - f32::from(c01)) * tx;
            top + (bot - top) * ty
        };
        (
            lerp_c(p00.red(), p10.red(), p01.red(), p11.red()),
            lerp_c(p00.green(), p10.green(), p01.green(), p11.green()),
            lerp_c(p00.blue(), p10.blue(), p01.blue(), p11.blue()),
        )
    };

    let local_rect = Rect::new(0.0, 0.0, dst_w as f32, dst_h as f32);
    let mut out = Pixmap::new(dst_w, dst_h)?;
    let out_pixels = out.pixels_mut();
    let bw = blurred.width() as usize;
    let bh = blurred.height() as usize;
    let cwu = cw as usize;
    let chu = ch as usize;

    for oy in 0..dst_h {
        let py = oy as f32 + 0.5;
        let row = (oy * dst_w) as usize;
        for ox in 0..dst_w {
            let px = ox as f32 + 0.5;
            let distance = sdf(px, py, local_rect, radius);
            let aa = coverage(distance);
            if aa <= 0.0 {
                continue;
            }
            let inside = -distance;
            let (r, g, b) = if inside <= bezel {
                let x = (inside / bezel).clamp(0.0, 1.0);
                let disp = lut.at(x);
                let (gx, gy) = gradient(px, py, local_rect, radius);
                // Sample sharp background displaced inward with subtle chromatic dispersion.
                let base_x = x0 as f32 + px;
                let base_y = y0 as f32 + py;
                let r_s = sample_bilinear(
                    sharp_pixels,
                    cwu,
                    chu,
                    base_x - gx * disp * 1.12,
                    base_y - gy * disp * 1.12,
                )
                .0;
                let g_s = sample_bilinear(
                    sharp_pixels,
                    cwu,
                    chu,
                    base_x - gx * disp,
                    base_y - gy * disp,
                )
                .1;
                let b_s = sample_bilinear(
                    sharp_pixels,
                    cwu,
                    chu,
                    base_x - gx * disp * 0.88,
                    base_y - gy * disp * 0.88,
                )
                .2;
                let bl = sample_bilinear(
                    blur_pixels,
                    bw,
                    bh,
                    px - gx * disp * 0.45,
                    py - gy * disp * 0.45,
                );
                // Blend sharp refracted edge toward the lightly blurred interior.
                let sharp_mix = (1.0 - x).clamp(0.0, 1.0) * 0.78;
                (
                    bl.0 * (1.0 - sharp_mix) + r_s * sharp_mix,
                    bl.1 * (1.0 - sharp_mix) + g_s * sharp_mix,
                    bl.2 * (1.0 - sharp_mix) + b_s * sharp_mix,
                )
            } else {
                let p = blur_pixels[(oy as usize) * bw + ox as usize];
                (
                    f32::from(p.red()),
                    f32::from(p.green()),
                    f32::from(p.blue()),
                )
            };

            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let sr = ((luma + (r - luma) * sat) * v_scale + v_offset).clamp(0.0, 255.0);
            let sg = ((luma + (g - luma) * sat) * v_scale + v_offset).clamp(0.0, 255.0);
            let sb = ((luma + (b - luma) * sat) * v_scale + v_offset).clamp(0.0, 255.0);

            let tr = sr * inv_tint + f32::from(tint.r) * tint_alpha;
            let tg = sg * inv_tint + f32::from(tint.g) * tint_alpha;
            let tb = sb * inv_tint + f32::from(tint.b) * tint_alpha;

            out_pixels[row + ox as usize] = ColorU8::from_rgba(
                channel_u8(tr),
                channel_u8(tg),
                channel_u8(tb),
                alpha_u8(aa * 255.0),
            )
            .premultiply();
        }
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdf_and_gradient_behave_accurately() {
        let rect = Rect::new(0.0, 0.0, 200.0, 60.0);
        assert!(sdf(100.0, 30.0, rect, 20.0) < 0.0);
        assert!(sdf(1.0, 1.0, rect, 20.0) > 0.0);
        assert!((sdf(0.0, 30.0, rect, 20.0)).abs() < 1e-3);

        let (gx, gy) = gradient(100.0, 1.0, rect, 20.0);
        assert!(gy < -0.99 && gx.abs() < 1e-3);
        let (gx, gy) = gradient(100.0, 30.0, rect, 30.0);
        assert!(gx.is_finite() && gy.is_finite());
    }

    #[test]
    fn snell_lut_is_finite_and_flat_inside() {
        let lut = DisplacementLut::new(256, 13.0, 9.0, 5.0, 1.48);
        assert!(lut.at(0.0) > 1.0);
        assert!(lut.at(0.25) > 0.0);
        assert_eq!(lut.at(1.0), 0.0);
        assert!(bezel_height(0.5) > 0.5);
    }

    #[test]
    fn static_overlay_clips_strictly_to_rounded_capsule() {
        let overlay =
            render_static_overlay(220, 68, 22.0, 1.0, ResolvedTheme::Dark, 0.85).expect("overlay");
        // Far outside corner arcs (`r = 22`): alpha must be strictly zero.
        for (x, y) in [(0, 0), (1, 1), (219, 0), (0, 67), (219, 67)] {
            assert_eq!(
                overlay.pixel(x, y).expect("corner").alpha(),
                0,
                "expected transparent corner pixel ({x}, {y})"
            );
        }
        // Upper lit edge must carry a bright specular rim.
        let top_rim = overlay.pixel(110, 1).expect("top rim");
        assert!(
            top_rim.alpha() > 40,
            "expected bright top rim, got {top_rim:?}"
        );
        // Interior center remains clear.
        let center = overlay.pixel(110, 34).expect("center");
        assert_eq!(center.alpha(), 0);
        // Lit top-left bezel must be brighter than unlit bottom-right bezel.
        let lit = overlay.pixel(8, 8).expect("lit").alpha();
        let unlit = overlay.pixel(211, 59).expect("unlit").alpha();
        assert!(
            lit > unlit,
            "expected lit bevel {lit} > unlit bevel {unlit}"
        );
        // Zero tint opacity still preserves a visible specular glass rim.
        let zero_op =
            render_static_overlay(220, 68, 22.0, 1.0, ResolvedTheme::Light, 0.0).expect("rim");
        assert!(
            zero_op.pixel(110, 1).expect("top rim at 0%").alpha() > 40,
            "expected visible top rim even at 0% tint opacity"
        );
    }

    #[test]
    fn refract_backdrop_shifts_seam_inside_bevel() {
        let mut canvas = Pixmap::new(240, 120).expect("canvas");
        for y in 0..120 {
            for x in 0..240 {
                let c = if x < 120 {
                    ColorU8::from_rgba(15, 200, 240, 255).premultiply()
                } else {
                    ColorU8::from_rgba(20, 24, 52, 255).premultiply()
                };
                canvas.pixels_mut()[y * 240 + x] = c;
            }
        }
        let patch = refract_backdrop(
            &canvas,
            Rect::new(40.0, 20.0, 160.0, 80.0),
            24.0,
            1.0,
            ResolvedTheme::Dark,
            0.0,
        )
        .expect("refracted");
        // Far corner outside capsule stays transparent.
        assert_eq!(patch.pixel(1, 1).expect("corner").alpha(), 0);
        // Inside left bevel vs right bevel reflects distinct backdrop halves.
        let left = patch.pixel(20, 40).expect("left").blue();
        let right = patch.pixel(140, 40).expect("right").blue();
        assert!(left > right + 40, "left={left} right={right}");
        // Outer top-left bevel samples inward with Snell displacement + dispersion.
        let top_seam = patch.pixel(80, 2).expect("top seam");
        assert!(top_seam.alpha() == 255);
    }

    #[test]
    #[ignore = "manual Release timing"]
    fn perf_glint_reuse() {
        use std::{hint::black_box, time::Instant};
        for dpi in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let key = LiquidOverlayKey {
                width: (900.0 * dpi) as u32,
                height: (68.0 * dpi) as u32,
                radius_bits: (22.0 * dpi).to_bits(),
                scale_bits: dpi.to_bits(),
                dark: true,
                opacity_u8: 230,
            };
            for reuse in [false, true] {
                let mut cache = GlintCache::new(key);
                let start = Instant::now();
                for i in 0..500 {
                    if !reuse {
                        cache.center = None;
                    }
                    black_box(cache.strip(((200 + i) as f32 * dpi) as i32).unwrap());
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
        let mut cache = GlintCache::new(LiquidOverlayKey {
            width: 640,
            height: 68,
            radius_bits: 22f32.to_bits(),
            scale_bits: 1f32.to_bits(),
            dark: true,
            opacity_u8: 230,
        });
        let (x, a) = cache.strip(200).unwrap();
        let (y, b) = cache.strip(320).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(y - x, 120.0);
        let (_, c) = cache.strip(2).unwrap();
        assert_eq!(c.pixel(0, 0).unwrap().alpha(), 0);
        assert!(!Arc::ptr_eq(&a, &c));
        assert!(Arc::ptr_eq(&a, &cache.strip(350).unwrap().1));
    }

    #[test]
    fn cursor_glint_is_cropped_and_clipped_to_capsule() {
        let (ox, strip) = GlintCache::new(LiquidOverlayKey {
            width: 400,
            height: 68,
            radius_bits: 22f32.to_bits(),
            scale_bits: 1f32.to_bits(),
            dark: false,
            opacity_u8: 230,
        })
        .strip(200)
        .expect("glint");
        assert!(strip.width() < 400);
        assert!(ox > 0.0);
        let peak = strip.pixel(strip.width() / 2, 1).expect("peak");
        assert!(peak.alpha() > 30, "expected lit glint peak, got {peak:?}");
        // Far from glint x, intensity fades significantly.
        let edge = strip.pixel(1, 1).expect("edge");
        assert!(edge.alpha() < peak.alpha());
    }
}
