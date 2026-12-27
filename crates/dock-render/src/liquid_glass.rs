//! Shared Liquid Glass optics for wallpaper refraction, the DWM foreground
//! and offline previews. All expensive layers are cached by physical size.
//! Only a short strip of reflected light moves with the pointer.

use crate::cache::LiquidOverlayKey;
use dock_core::liquid_glass::{
    edge_displacement_for_bezel, edge_weight, effective_bezel_px, lens_clarity,
    rounded_rect_gradient, rounded_rect_sdf,
};
use dock_core::theme::ResolvedTheme;
use dock_core::{BackgroundStyle, Rect};
use std::sync::Arc;
use tiny_skia::{ColorU8, Pixmap};

const GLINT_HALF_SPAN_DIP: f32 = 91.0;
// Stay within the existing hover margin. On a layered CPU window even
// translucent shadow pixels outside that region can intercept clicks.
const SHADOW_PAD_DIP: f32 = 6.0;

/// Rounded-rectangle signed distance field (negative inside, positive outside).
#[inline]
pub(crate) fn sdf(px: f32, py: f32, rect: Rect, radius: f32) -> f32 {
    rounded_rect_sdf(px, py, rect, radius)
}

/// Outward unit gradient of the rounded-rectangle SDF.
#[inline]
pub(crate) fn gradient(px: f32, py: f32, rect: Rect, radius: f32) -> (f32, f32) {
    rounded_rect_gradient(px, py, rect, radius)
}

/// Anti-aliased pixel coverage derived from signed distance.
#[inline]
pub(crate) fn coverage(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// Precomputed symmetric 1D Snell displacement table across the bevel width.
pub(crate) struct DisplacementLut {
    entries: Vec<f32>,
}

impl DisplacementLut {
    pub(crate) fn new(resolution: usize, bezel_px: f32, scale: f32) -> Self {
        let n = resolution.max(2);
        let entries = (0..n)
            .map(|index| {
                let x = index as f32 / (n - 1) as f32;
                edge_displacement_for_bezel(x, bezel_px, scale)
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
fn byte(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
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

/// One cached texture holds both the exterior shadow and the rim.
pub(crate) fn overlay_pad(scale: f32) -> u32 {
    (SHADOW_PAD_DIP * scale.clamp(0.5, 4.0)).ceil() as u32
}

/// Approximate the falloff of a blurred silhouette with a smooth step across
/// four standard deviations. Only the exterior gets shadow, even over DWM.
fn exterior_shadow(px: f32, py: f32, rect: Rect, radius: f32, scale: f32) -> f32 {
    let broad = sdf(px, py - 1.0 * scale, rect, radius) / scale;
    let contact = sdf(px, py - 0.55 * scale, rect, radius) / scale;
    let a = 0.18 * smooth(0.5 - broad / 9.0);
    let b = 0.18 * smooth(0.5 - contact / 4.4);
    a + b * (1.0 - a)
}

/// White grazing reflections and a shallow inner shadow. The top-left key
/// light and the lower-right reflection taper along the straight edges too.
fn reflection(gx: f32, gy: f32, u: f32, depth: f32, bezel_dip: f32, ambient: f32) -> (f32, f32) {
    let front = (-gx * 0.70 - gy * 0.715).max(0.0).powi(3) * (1.68 - 1.34 * smooth(u));
    let back = (gx * 0.77 + gy * 0.638).max(0.0).powi(3) * (0.33 + 1.77 * smooth(u));
    let angle = (front + back).min(1.0);
    let bend = (2.0 * gx * gy).max(0.0);
    let peak = (0.30 + 0.78 * angle + 0.16 * bend).min(0.98);
    let rim = peak * gaussian((depth - 0.52) / 0.48);
    let soft = (0.012 + 0.11 * angle + 0.08 * bend) * gaussian((depth - 1.15) / 1.35);
    let taper = edge_weight((depth / bezel_dip).clamp(0.0, 1.0));
    let bounce = (0.040 + 0.078 * angle + 0.048 * bend)
        * gaussian((depth / bezel_dip - 0.26) / 0.26)
        * taper;
    let shadow =
        (0.090 + 0.052 * ambient) * (1.0 - angle * 0.70) * gaussian((depth - 2.1) / 1.55) * taper;
    let white = rim + (soft + bounce) * (1.0 - rim);
    (white, shadow * (1.0 - white))
}

/// Width-independent 3-slice static Liquid Glass overlay (left cap, stretchable
/// middle rim/shadow strip, right cap) shared across every animated dock width.
#[derive(Clone)]
pub(crate) struct LiquidOverlaySlices {
    pub left: Arc<Pixmap>,
    pub middle: Arc<Pixmap>,
    pub right: Arc<Pixmap>,
    pub cap_w: u32,
    pub pad: u32,
}

const OVERLAY_MIDDLE_WIDTH: u32 = 128;

fn copy_sub_pixmap(src: &Pixmap, x0: u32, w: u32) -> Option<Pixmap> {
    let h = src.height();
    let mut dst = Pixmap::new(w, h)?;
    let sw = src.width() as usize;
    let dw = w as usize;
    let x0 = x0 as usize;
    let sp = src.pixels();
    let dp = dst.pixels_mut();
    for y in 0..h as usize {
        dp[y * dw..(y + 1) * dw].copy_from_slice(&sp[y * sw + x0..y * sw + x0 + dw]);
    }
    Some(dst)
}

pub(crate) fn render_static_overlay_slices(
    height: u32,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<LiquidOverlaySlices> {
    if height == 0 {
        return None;
    }
    let scale = scale.clamp(0.5, 4.0);
    let pad = overlay_pad(scale);
    let probe_w = height.saturating_mul(2).max(128) as f32;
    let bezel_px = effective_bezel_px(probe_w, height as f32, scale);
    let cap_w = radius.ceil().max(bezel_px.ceil()).max(1.0) as u32 + 2;
    let canon_w = cap_w.saturating_mul(2).saturating_add(OVERLAY_MIDDLE_WIDTH);
    let full = render_static_overlay(canon_w, height, radius, scale, theme, opacity)?;
    let left = Arc::new(copy_sub_pixmap(&full, 0, cap_w + pad)?);
    let middle = Arc::new(copy_sub_pixmap(&full, cap_w + pad, OVERLAY_MIDDLE_WIDTH)?);
    let right = Arc::new(copy_sub_pixmap(
        &full,
        cap_w + pad + OVERLAY_MIDDLE_WIDTH,
        cap_w + pad,
    )?);
    Some(LiquidOverlaySlices {
        left,
        middle,
        right,
        cap_w,
        pad,
    })
}

pub(crate) fn render_static_overlay(
    width: u32,
    height: u32,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }
    let scale = scale.clamp(0.5, 4.0);
    let pad = overlay_pad(scale);
    let mut out = Pixmap::new(width.checked_add(2 * pad)?, height.checked_add(2 * pad)?)?;
    let dock = Rect::new(pad as f32, pad as f32, width as f32, height as f32);
    let bezel_px = effective_bezel_px(dock.width, dock.height, scale);
    let bezel_dip = (bezel_px / scale).max(1.0);
    let ambient = if theme == ResolvedTheme::Dark {
        0.25
    } else {
        0.75
    };
    let strength = 0.72 + 0.28 * opacity.clamp(0.0, 1.0);
    let stride = out.width() as usize;
    for (y, row) in out.pixels_mut().chunks_exact_mut(stride).enumerate() {
        let py = y as f32 + 0.5;
        for (x, pixel) in row.iter_mut().enumerate() {
            let px = x as f32 + 0.5;
            let d = sdf(px, py, dock, radius);
            if d < -bezel_px || d > SHADOW_PAD_DIP * scale {
                continue;
            }
            let aa = coverage(d);
            let outside = if aa < 1.0 {
                exterior_shadow(px, py, dock, radius, scale) * (1.0 - aa)
            } else {
                0.0
            };
            let (light, shade) = if aa > 0.0 {
                let (gx, gy) = gradient(px, py, dock, radius);
                let u = (px - dock.x) / dock.width;
                reflection(gx, gy, u, (-d / scale).max(0.0), bezel_dip, ambient)
            } else {
                (0.0, 0.0)
            };
            // Mix the covered rim and uncovered shadow in premultiplied space.
            let alpha = aa * (light + shade) + outside;
            if alpha > 0.0 {
                let channel = |value| byte((255.0 * aa * light + value * outside) / alpha);
                *pixel = ColorU8::from_rgba(
                    channel(4.0),
                    channel(9.0),
                    channel(19.0),
                    byte(255.0 * strength * alpha),
                )
                .premultiply();
            }
        }
    }
    Some(out)
}

// The caustic bends inward under the pointer, with a dark trough
// between it and the narrow reflection on the outer lip.
#[derive(Clone, Copy)]
struct Lip {
    depth: f32,
    gain: f32,
    highlight: f32,
}

impl Lip {
    fn illuminate(self, weight: f32) -> Option<ColorU8> {
        if self.gain == 0.0 {
            return None;
        }
        let center = 1.25 + 4.65 * weight * weight;
        let distance = self.depth - center;
        let ridge = 0.37 * gaussian(distance / 0.75) + 0.105 * gaussian((distance - 0.95) / 2.4);
        let white = (self.highlight + ridge).min(1.0);
        let shade = (1.0 - white) * 0.15 * gaussian((distance + 2.3) / 1.3);
        let alpha = (white + shade) * self.gain * weight;
        if alpha < 1.0 {
            return None;
        }
        let mix = white / (white + shade);
        Some(ColorU8::from_rgba(
            byte(7.0 + 241.0 * mix),
            byte(19.0 + 234.0 * mix),
            byte(31.0 + 224.0 * mix),
            byte(alpha),
        ))
    }
}

// The rounded ends mirror each other. All columns in the straight section
// share one mask column and all center positions share a single GPU texture.
pub(crate) struct GlintCache {
    pub key: LiquidOverlayKey,
    span: i32,
    columns: usize,
    mask: Vec<Lip>,
    gaussian: Vec<f32>,
    center: Option<Arc<Pixmap>>,
    edge: Option<(i32, u32, Arc<Pixmap>)>,
}

impl GlintCache {
    pub fn new(key: LiquidOverlayKey) -> Self {
        let radius = f32::from_bits(key.radius_bits);
        let scale = f32::from_bits(key.scale_bits).clamp(0.5, 4.0);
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
                let d = sdf(px, py, dock, radius);
                let depth = (-d / scale).max(0.0);
                let facing = if py < dock.height * 0.5 { 1.0 } else { 0.79 };
                let gain = facing * strength * coverage(d) * 255.0;
                mask.push(Lip {
                    depth,
                    gain: if depth < 12.0 { gain } else { 0.0 },
                    highlight: 0.79 * gaussian((depth - 0.46) / 0.7)
                        + 0.17 * gaussian(depth / 1.65),
                });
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

    pub fn strip(&mut self, x: i32, dock_w: u32) -> Option<(f32, Arc<Pixmap>)> {
        let w = dock_w as i32;
        let left = (x - self.span).max(0);
        let right = (x + self.span).min(w);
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
        for (row, mask) in pixmap
            .pixels_mut()
            .chunks_exact_mut(width)
            .zip(self.mask.chunks_exact(self.columns))
        {
            for (i, pixel) in row.iter_mut().enumerate() {
                let px = left + i as i32;
                let lip = mask[(px.min(w - 1 - px) as usize).min(self.columns - 1)];
                if let Some(color) = lip.illuminate(weights[i]) {
                    *pixel = color.premultiply();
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

fn rgb(pixel: tiny_skia::PremultipliedColorU8) -> [f32; 3] {
    [
        f32::from(pixel.red()),
        f32::from(pixel.green()),
        f32::from(pixel.blue()),
    ]
}

#[inline]
fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// Coordinates are pixel indices, so a zero displacement reproduces the
/// original pixel exactly, including at the transition to the flat center.
fn sample(image: &Pixmap, x: f32, y: f32) -> [f32; 3] {
    let width = image.width() as usize;
    let height = image.height() as usize;
    let x = x.clamp(0.0, (width - 1) as f32);
    let y = y.clamp(0.0, (height - 1) as f32);
    let x0 = x as usize;
    let y0 = y as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let at = |ix, iy| rgb(image.pixels()[iy * width + ix]);
    let row = |iy| mix(at(x0, iy), at(x1, iy), x - x0 as f32);
    mix(row(y0), row(y1), y - y0 as f32)
}

/// Pre-blurred and vertically pre-refracted wallpaper band covering the full
/// animated stretch range. Per frame, the straight middle is sliced directly
/// and only the two small rounded caps are evaluated from `core` / `edge`.
pub(crate) struct LiquidRefractedBand {
    pub straight: Arc<Pixmap>,
    core: Pixmap,
    edge: Option<Pixmap>,
    pub cap_w: u32,
    pub band_w: u32,
    pub band_h: u32,
    bezel: f32,
    lut: DisplacementLut,
    radius: f32,
    theme: ResolvedTheme,
    opacity: f32,
    tint_rgb: [f32; 3],
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn shade_refracted_pixel(
    body: [f32; 3],
    lens: [f32; 3],
    weight: f32,
    sky: f32,
    theme: ResolvedTheme,
    opacity: f32,
    tint_rgb: [f32; 3],
    alpha: f32,
) -> tiny_skia::PremultipliedColorU8 {
    let style = BackgroundStyle::LiquidGlass;
    let luma = 0.2126 * body[0] + 0.7152 * body[1] + 0.0722 * body[2];
    let ambient = luma / 255.0;
    let strength = match theme {
        ResolvedTheme::Dark => 0.12 + 0.48 * smooth((ambient - 0.12) / 0.80),
        ResolvedTheme::Light => 0.21 + 0.34 * smooth((0.78 - ambient) / 0.76),
    };
    let tint_alpha = strength * opacity * 0.48 * (1.0 - 0.67 * weight);
    let veil = 0.048 * (1.0 - 0.62 * weight) * (1.0 - 0.40 * ambient) * (0.65 + 0.35 * opacity);
    let base = mix([luma; 3], body, style.saturation());
    let refracted = mix(base, lens, 0.88 * weight);
    let surface = mix(refracted, tint_rgb, tint_alpha);
    let [r, g, b] = mix(surface, [255.0; 3], veil + sky).map(byte);
    ColorU8::from_rgba(r, g, b, byte(alpha * 255.0)).premultiply()
}

pub(crate) fn build_refracted_band(
    canvas: &Pixmap,
    band_rect: Rect,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<LiquidRefractedBand> {
    if band_rect.width <= 1.0 || band_rect.height <= 1.0 {
        return None;
    }
    let scale = scale.clamp(0.5, 4.0);
    let opacity = opacity.clamp(0.0, 1.0);
    let style = BackgroundStyle::LiquidGlass;
    let blur_radius = (style.blur_radius_dip() * scale).round().max(1.0) as usize;
    let edge_radius = (0.7 * scale).round().max(1.0) as usize;
    let core = crate::blur::blur_canvas_region(canvas, band_rect, blur_radius)?;
    let edge = if edge_radius != blur_radius {
        Some(crate::blur::blur_canvas_region(
            canvas,
            band_rect,
            edge_radius,
        )?)
    } else {
        None
    };
    let band_w = core.width();
    let band_h = core.height();
    let bezel = effective_bezel_px(band_w as f32, band_h as f32, scale);
    let lut = DisplacementLut::new(256, bezel, scale);
    let cap_w = radius.ceil().max(bezel.ceil()).max(1.0) as u32 + 1;
    let tint = theme.background_tint_base(style);
    let tint_rgb = [f32::from(tint.r), f32::from(tint.g), f32::from(tint.b)];
    let edge_ref = edge.as_ref().unwrap_or(&core);
    let mut straight = Pixmap::new(band_w, band_h)?;
    let w = band_w as usize;
    let h_f = band_h as f32;
    for (y, row) in straight.pixels_mut().chunks_exact_mut(w).enumerate() {
        let py = y as f32 + 0.5;
        let sky = 0.012 * (1.0 - py / h_f);
        let dist = py.min(h_f - py);
        let gy = if py < h_f * 0.5 { -1.0 } else { 1.0 };
        let (dy, weight) = if dist < bezel {
            let t = (dist / bezel).max(0.0);
            (gy * lut.at(t), lens_clarity(t))
        } else {
            (0.0, 0.0)
        };
        let core_row = &core.pixels()[y * w..(y + 1) * w];
        for (x, pixel) in row.iter_mut().enumerate() {
            let (body, lens) = if weight > 0.0 {
                (
                    sample(&core, x as f32, y as f32 - dy),
                    sample(edge_ref, x as f32, y as f32 - dy),
                )
            } else {
                let c = rgb(core_row[x]);
                (c, c)
            };
            *pixel = shade_refracted_pixel(body, lens, weight, sky, theme, opacity, tint_rgb, 1.0);
        }
    }
    Some(LiquidRefractedBand {
        straight: Arc::new(straight),
        core,
        edge,
        cap_w,
        band_w,
        band_h,
        bezel,
        lut,
        radius,
        theme,
        opacity,
        tint_rgb,
    })
}

impl LiquidRefractedBand {
    pub(crate) fn render_caps(&self, rel_x: u32, dock_w: u32) -> Option<(Pixmap, Pixmap)> {
        let cap_w = self.cap_w;
        if dock_w <= cap_w.saturating_mul(2) {
            return None;
        }
        let left = self.render_slice(rel_x, dock_w, 0, cap_w)?;
        let right = self.render_slice(rel_x, dock_w, dock_w - cap_w, cap_w)?;
        Some((left, right))
    }

    pub(crate) fn render_full(&self, rel_x: u32, dock_w: u32) -> Option<Pixmap> {
        self.render_slice(rel_x, dock_w, 0, dock_w)
    }

    fn render_slice(&self, rel_x: u32, dock_w: u32, local_x0: u32, slice_w: u32) -> Option<Pixmap> {
        if slice_w == 0 || self.band_h == 0 {
            return None;
        }
        let mut out = Pixmap::new(slice_w, self.band_h)?;
        let dock = Rect::new(0.0, 0.0, dock_w as f32, self.band_h as f32);
        let edge_ref = self.edge.as_ref().unwrap_or(&self.core);
        let core_w = self.core.width() as usize;
        let max_bx = self.band_w.saturating_sub(1);
        let w = slice_w as usize;
        for (y, row) in out.pixels_mut().chunks_exact_mut(w).enumerate() {
            let py = y as f32 + 0.5;
            let sky = 0.012 * (1.0 - py / dock.height);
            for (ix, pixel) in row.iter_mut().enumerate() {
                let lx = local_x0 + ix as u32;
                let px = lx as f32 + 0.5;
                let d = sdf(px, py, dock, self.radius);
                let aa = coverage(d);
                if aa <= 0.0 {
                    continue;
                }
                let bx = rel_x.saturating_add(lx).min(max_bx);
                let (body, lens, weight) = if -d < self.bezel {
                    let t = (-d / self.bezel).max(0.0);
                    let shift = self.lut.at(t);
                    let (gx, gy) = gradient(px, py, dock, self.radius);
                    let dx = gx * shift;
                    let dy = gy * shift;
                    (
                        sample(&self.core, bx as f32 - dx, y as f32 - dy),
                        sample(edge_ref, bx as f32 - dx, y as f32 - dy),
                        lens_clarity(t),
                    )
                } else {
                    let c = rgb(self.core.pixels()[y * core_w + bx as usize]);
                    (c, c, 0.0)
                };
                *pixel = shade_refracted_pixel(
                    body,
                    lens,
                    weight,
                    sky,
                    self.theme,
                    self.opacity,
                    self.tint_rgb,
                    aa,
                );
            }
        }
        Some(out)
    }
}

/// Bend the composited Snap target with the wallpaper lens. Only the displaced
/// rim is painted, so the center continues to show live native glass.
pub fn refract_snap_rim(
    canvas: &Pixmap,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    let rect = Rect::new(0.0, 0.0, canvas.width() as f32, canvas.height() as f32);
    refract::<true>(canvas, rect, radius, scale, theme, opacity)
}

/// The core and the clearer lip both sample the same padded wallpaper strip.
/// Only the lip needs displaced samples. No per-channel colour separation.
#[cfg(any(test, debug_assertions, feature = "preview"))]
pub(crate) fn refract_backdrop(
    canvas: &Pixmap,
    rect: Rect,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    refract::<false>(canvas, rect, radius, scale, theme, opacity)
}

fn refract<const RIM_ONLY: bool>(
    canvas: &Pixmap,
    rect: Rect,
    radius: f32,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    if rect.width <= 1.0 || rect.height <= 1.0 {
        return None;
    }
    let scale = scale.clamp(0.5, 4.0);
    let opacity = opacity.clamp(0.0, 1.0);
    let style = BackgroundStyle::LiquidGlass;
    let blur_radius = (style.blur_radius_dip() * scale).round().max(1.0) as usize;
    let edge_radius = (0.7 * scale).round().max(1.0) as usize;
    let core = crate::blur::blur_canvas_region(canvas, rect, blur_radius)?;
    let edge = if edge_radius != blur_radius {
        Some(crate::blur::blur_canvas_region(canvas, rect, edge_radius)?)
    } else {
        None
    };
    let edge = edge.as_ref().unwrap_or(&core);
    let mut out = Pixmap::new(core.width(), core.height())?;
    let dock = Rect::new(0.0, 0.0, core.width() as f32, core.height() as f32);
    let bezel = effective_bezel_px(dock.width, dock.height, scale);
    let lut = DisplacementLut::new(256, bezel, scale);
    let tint = theme.background_tint_base(style);
    let tint_rgb = [f32::from(tint.r), f32::from(tint.g), f32::from(tint.b)];
    let width = core.width() as usize;
    for (y, row) in out.pixels_mut().chunks_exact_mut(width).enumerate() {
        let py = y as f32 + 0.5;
        let sky = 0.012 * (1.0 - py / dock.height);
        for (x, pixel) in row.iter_mut().enumerate() {
            let px = x as f32 + 0.5;
            let d = sdf(px, py, dock, radius);
            let aa = coverage(d);
            if aa <= 0.0 || (RIM_ONLY && -d >= bezel) {
                continue;
            }
            let (body, lens, weight) = if -d < bezel {
                let t = (-d / bezel).max(0.0);
                let shift = lut.at(t);
                let (gx, gy) = gradient(px, py, dock, radius);
                let dx = gx * shift;
                let dy = gy * shift;
                (
                    sample(&core, x as f32 - dx, y as f32 - dy),
                    sample(edge, x as f32 - dx, y as f32 - dy),
                    lens_clarity(t),
                )
            } else {
                let color = rgb(core.pixels()[y * width + x]);
                (color, color, 0.0)
            };
            let luma = 0.2126 * body[0] + 0.7152 * body[1] + 0.0722 * body[2];
            let ambient = luma / 255.0;
            // Compress the extremes behind icons without tinting the lip as heavily.
            let strength = match theme {
                ResolvedTheme::Dark => 0.12 + 0.48 * smooth((ambient - 0.12) / 0.80),
                ResolvedTheme::Light => 0.21 + 0.34 * smooth((0.78 - ambient) / 0.76),
            };
            let tint_alpha = strength * opacity * 0.48 * (1.0 - 0.67 * weight);
            let veil =
                0.048 * (1.0 - 0.62 * weight) * (1.0 - 0.40 * ambient) * (0.65 + 0.35 * opacity);
            let base = mix([luma; 3], body, style.saturation());
            let refracted = mix(base, lens, 0.88 * weight);
            let surface = mix(refracted, tint_rgb, tint_alpha);
            let [r, g, b] = mix(surface, [255.0; 3], veil + sky).map(byte);
            let alpha = if RIM_ONLY { aa * weight } else { aa };
            *pixel = ColorU8::from_rgba(r, g, b, byte(alpha * 255.0)).premultiply();
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::liquid_glass::BEZEL_WIDTH_DIP;

    #[test]
    fn snap_rim_matches_wallpaper_displacement_and_fades_into_live_center() {
        let mut image = Pixmap::new(240, 80).unwrap();
        for (i, p) in image.pixels_mut().iter_mut().enumerate() {
            *p = ColorU8::from_rgba((i / 240 * 3) as u8, 80, 30, 255).premultiply();
        }
        let theme = ResolvedTheme::Dark;
        let rim = refract_snap_rim(&image, 36.0, 1.0, theme, 0.6).unwrap();
        let full = refract_backdrop(
            &image,
            Rect::new(0.0, 0.0, 240.0, 80.0),
            36.0,
            1.0,
            theme,
            0.6,
        )
        .unwrap();
        assert_eq!(rim.pixel(120, 1), full.pixel(120, 1));
        assert_eq!(rim.pixel(0, 0).unwrap().alpha(), 0);
        let a = |y| rim.pixel(120, y).unwrap().alpha();
        assert_eq!((a(1), a(20), a(40)), (255, 0, 0));
        assert!((1..20).all(|y| a(y) >= a(y + 1) && a(y) - a(y + 1) < 25));
    }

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
        let lut = DisplacementLut::new(256, BEZEL_WIDTH_DIP, 1.0);
        assert!((9.8..10.1).contains(&lut.at(0.0)), "lut(0)={}", lut.at(0.0));
        assert!(lut.at(0.25) > 0.0);
        assert_eq!(lut.at(1.0), 0.0);
    }

    #[test]
    fn rim_and_exterior_shadow_leave_the_center_clear() {
        let pad = overlay_pad(1.0);
        for theme in [ResolvedTheme::Dark, ResolvedTheme::Light] {
            for opacity in [0.0, 0.85] {
                let overlay =
                    render_static_overlay(220, 68, 22.0, 1.0, theme, opacity).expect("overlay");
                assert_eq!(overlay.width(), 220 + 2 * pad);
                assert_eq!(overlay.height(), 68 + 2 * pad);
                let pixel = |x, y| overlay.pixel(x, y).unwrap();
                let alpha = |x, y| pixel(pad + x, pad + y).alpha();
                // Opposing reflections, a transparent core, and no hard inner outline.
                assert!(alpha(110, 0) > 40);
                assert!(alpha(30, 0) > alpha(190, 0));
                assert!(alpha(190, 67) > alpha(30, 67));
                // Inner dark trough shadow stays softened relative to outer rim.
                assert!(alpha(190, 2) < alpha(110, 0));
                for y in 16..52 {
                    assert_eq!(alpha(110, y), 0);
                }
                let above = pixel(pad + 110, pad - 3);
                let below = pixel(pad + 110, pad + 70);
                assert!(below.alpha() > above.alpha() && below.alpha() < 60);
                assert!(below.red() < 5 && below.blue() < 6);
                for x in 0..overlay.width() {
                    assert_eq!(pixel(x, 0).alpha(), 0);
                    assert_eq!(pixel(x, overlay.height() - 1).alpha(), 0);
                }
            }
        }
        let (_, inner_shade) = reflection(0.0, -1.0, 0.5, 1.75, BEZEL_WIDTH_DIP, 0.25);
        assert!(
            inner_shade < 0.125,
            "inner shadow should remain softened: {inner_shade}"
        );
    }

    #[test]
    fn uniform_wallpaper_has_no_bezel_step_at_fractional_dpi() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let w = (160.0_f32 * scale) as u32;
            let h = (76.0_f32 * scale) as u32;
            let rect = Rect::new(0.0, 0.0, w as f32, h as f32);
            let mut wall = Pixmap::new(w, h).unwrap();
            wall.fill(tiny_skia::Color::from_rgba8(32, 32, 32, 255));
            let pad = overlay_pad(scale);
            let patch =
                refract_backdrop(&wall, rect, 36.0 * scale, scale, ResolvedTheme::Dark, 0.78)
                    .unwrap();
            let overlay =
                render_static_overlay(w, h, 36.0 * scale, scale, ResolvedTheme::Dark, 0.78)
                    .unwrap();
            let bezel_ceil = (BEZEL_WIDTH_DIP * scale).ceil() as u32;
            for y in bezel_ceil..h / 2 {
                assert_eq!(overlay.pixel(pad + w / 2, pad + y).unwrap().alpha(), 0);
            }
            for y in (5.0 * scale).ceil() as u32..h / 2 {
                let a = patch.pixel(w / 2, y).unwrap().green();
                let b = patch.pixel(w / 2, y + 1).unwrap().green();
                assert!(a.abs_diff(b) <= 1, "scale={scale}, y={y}: {a} vs {b}");
            }
        }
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
        // A white band at y = 29..47 (9..27 px below dock top y = 20) must bend
        // smoothly up toward the outer rim without flipping backward.
        for (i, pixel) in canvas.pixels_mut().iter_mut().enumerate() {
            let v = if (29..47).contains(&(i / 240)) {
                255
            } else {
                0
            };
            *pixel = ColorU8::from_rgba(v, v, v, 255).premultiply();
        }
        let band = refract_backdrop(
            &canvas,
            Rect::new(40.0, 20.0, 160.0, 80.0),
            24.0,
            1.0,
            ResolvedTheme::Dark,
            0.0,
        )
        .unwrap();
        let red = |y| band.pixel(80, y).unwrap().red();
        assert!(red(1) > 100, "rim should pull bright band up: {}", red(1));
        assert!(red(16) > 200 && red(34) < 40);
        // Once rising into the bright band from top edge, brightness stays monotonic (no folding).
        let mut saw_peak = false;
        let mut prev = red(0);
        for y in 1..=18 {
            let cur = red(y);
            if !saw_peak {
                assert!(
                    cur + 2 >= prev,
                    "unexpected backward dip before peak at y={y}: {prev} -> {cur}"
                );
                if cur > 210 {
                    saw_peak = true;
                }
            }
            prev = cur;
        }
    }

    #[test]
    #[ignore = "manual Release timing"]
    fn perf_glint_reuse() {
        use std::{hint::black_box, time::Instant};
        for dpi in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let w = (900.0 * dpi) as u32;
            let key = LiquidOverlayKey {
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
        let mut cache = GlintCache::new(LiquidOverlayKey {
            height: 68,
            radius_bits: 22f32.to_bits(),
            scale_bits: 1f32.to_bits(),
            dark: true,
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
        let (ox, strip) = GlintCache::new(LiquidOverlayKey {
            height: 68,
            radius_bits: 22f32.to_bits(),
            scale_bits: 1f32.to_bits(),
            dark: false,
            opacity_u8: 230,
        })
        .strip(200, 400)
        .expect("glint");
        assert!(strip.width() < 400);
        assert!(ox > 0.0);
        let peak = strip.pixel(strip.width() / 2, 1).expect("peak");
        assert!(peak.alpha() > 30, "expected lit glint peak, got {peak:?}");
        let mid = strip.width() / 2;
        let ridge = strip.pixel(mid, 5).unwrap();
        let trough = strip.pixel(mid, 3).unwrap();
        assert!(ridge.red() > 60 && ridge.red() > trough.red() * 2);
        assert!(strip.pixel(mid - 42, 5).unwrap().red() < ridge.red() / 2);
        assert_eq!(strip.pixel(mid, 25).unwrap().alpha(), 0);
        // Far from glint x, intensity fades significantly.
        let edge = strip.pixel(1, 1).expect("edge");
        assert!(edge.alpha() < peak.alpha());
    }

    #[test]
    fn liquid_glass_band_and_caps_match_full_refraction() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let pad = (28.0 * scale).ceil() as u32;
            let rest_w = (472.0 * scale).round() as u32;
            let stretch_w = (550.0 * scale).round() as u32;
            let h = (76.0 * scale).round() as u32;
            let radius = 20.0 * scale;
            let wp_w = stretch_w + pad * 2;
            let wp_h = h + pad * 2;
            let mut wp = Pixmap::new(wp_w, wp_h).expect("wallpaper");
            for y in 0..wp_h {
                for x in 0..wp_w {
                    let r = ((x * 255) / wp_w.max(1)) as u8;
                    let g = ((y * 255) / wp_h.max(1)) as u8;
                    let b = ((x ^ y) as u8).wrapping_mul(3);
                    wp.pixels_mut()[(y * wp_w + x) as usize] =
                        ColorU8::from_rgba(r, g, b, 255).premultiply();
                }
            }
            let band_rect = Rect::new(pad as f32, pad as f32, stretch_w as f32, h as f32);
            for theme in [ResolvedTheme::Dark, ResolvedTheme::Light] {
                let band =
                    build_refracted_band(&wp, band_rect, radius, scale, theme, 0.78).expect("band");
                for dock_w in [rest_w, stretch_w] {
                    let rel_x = (stretch_w - dock_w) / 2;
                    let dock_rect = Rect::new(
                        pad as f32 + rel_x as f32,
                        pad as f32,
                        dock_w as f32,
                        h as f32,
                    );
                    let expected = refract_backdrop(&wp, dock_rect, radius, scale, theme, 0.78)
                        .expect("expected");
                    let (left, right) = band.render_caps(rel_x, dock_w).expect("caps");
                    let cap_w = band.cap_w;
                    let mut max_diff = 0u8;
                    for y in 0..h {
                        for x in 0..dock_w {
                            let actual = if x < cap_w {
                                left.pixel(x, y).unwrap()
                            } else if x >= dock_w - cap_w {
                                right.pixel(x - (dock_w - cap_w), y).unwrap()
                            } else {
                                band.straight.pixel(rel_x + x, y).unwrap()
                            };
                            let target = expected.pixel(x, y).unwrap();
                            max_diff = max_diff
                                .max(actual.red().abs_diff(target.red()))
                                .max(actual.green().abs_diff(target.green()))
                                .max(actual.blue().abs_diff(target.blue()))
                                .max(actual.alpha().abs_diff(target.alpha()));
                        }
                    }
                    assert!(
                        max_diff <= 1,
                        "scale={scale} theme={theme:?} dock_w={dock_w} max_diff={max_diff}"
                    );
                }
            }
        }
    }
}
