//! Offscreen Windows.UI.Composition HostBackdrop acrylic glass synthesis.

use dock_core::Rect;
use dock_core::models::BackgroundStyle;
use dock_core::theme::ResolvedTheme;
use tiny_skia::{
    BlendMode, FillRule, FilterQuality, Mask, Pixmap, PixmapPaint, PremultipliedColorU8, Transform,
};

use crate::painter;

/// Parameters controlling the offscreen HostBackdrop acrylic synthesis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrostedGlassSpec {
    /// Active light/dark theme.
    pub theme: ResolvedTheme,
    /// Native backdrop material style (`Frosted` or `Crystal`).
    pub style: BackgroundStyle,
    /// Configured dock background opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Device scale factor (e.g., `2.0` for 2x HiDPI previews).
    pub scale: f32,
}

/// Renders a borderless, shadowless HostBackdrop frosted glass dock capsule over
/// `canvas` inside `rect`, matching `crates/dock-platform-windows/src/glass.rs`.
pub fn draw_frosted_backdrop(canvas: &mut Pixmap, rect: Rect, radius: f32, spec: FrostedGlassSpec) {
    let scale = spec.scale.clamp(0.5, 4.0);
    let opacity = spec.opacity.clamp(0.0, 1.0);
    if rect.width <= 1.0 || rect.height <= 1.0 {
        return;
    }

    let effective_style = if spec.style.uses_native_backdrop() {
        spec.style
    } else {
        BackgroundStyle::Frosted
    };
    if effective_style == BackgroundStyle::LiquidGlass {
        let Some(glass_patch) =
            crate::liquid_glass::refract_backdrop(canvas, rect, radius, scale, spec.theme, opacity)
        else {
            return;
        };
        let x0 = rect.x.floor() as i32;
        let y0 = rect.y.floor() as i32;
        let paint = PixmapPaint {
            opacity: 1.0,
            blend_mode: BlendMode::SourceOver,
            quality: FilterQuality::Nearest,
        };
        canvas.draw_pixmap(
            x0,
            y0,
            glass_patch.as_ref(),
            &paint,
            Transform::identity(),
            None,
        );
        return;
    }
    let (min_r, max_r) = match effective_style {
        BackgroundStyle::Crystal => (2.0, 24.0),
        _ => (4.0, 48.0),
    };
    let blur_radius = (effective_style.blur_radius_dip() * scale)
        .round()
        .clamp(min_r, max_r) as usize;
    let Some(mut glass_patch) = crate::blur::blur_canvas_region(canvas, rect, blur_radius) else {
        return;
    };

    apply_acrylic_tint_and_noise(
        &mut glass_patch,
        spec.theme,
        effective_style,
        opacity,
        rect.x,
        rect.y,
    );

    let local_rect = Rect::new(
        0.0,
        0.0,
        glass_patch.width() as f32,
        glass_patch.height() as f32,
    );
    let mut mask = match Mask::new(glass_patch.width(), glass_patch.height()) {
        Some(mask) => mask,
        None => return,
    };
    if let Some(path) = painter::rounded_rect_path(local_rect, radius) {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
    apply_mask_premultiplied(&mut glass_patch, &mask);

    let x0 = rect.x.floor() as i32;
    let y0 = rect.y.floor() as i32;
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Nearest,
    };
    canvas.draw_pixmap(
        x0,
        y0,
        glass_patch.as_ref(),
        &paint,
        Transform::identity(),
        None,
    );
}

fn apply_acrylic_tint_and_noise(
    patch: &mut Pixmap,
    theme: ResolvedTheme,
    style: BackgroundStyle,
    opacity: f32,
    origin_x: f32,
    origin_y: f32,
) {
    let base = theme.background_tint_base(style);
    let tint_r = f32::from(base.r);
    let tint_g = f32::from(base.g);
    let tint_b = f32::from(base.b);
    let base_tint_alpha = f32::from(base.a) / 255.0;
    let sat_boost = style.saturation();
    let tint_alpha = (base_tint_alpha * opacity).clamp(0.0, 0.92);
    let inv_tint = 1.0 - tint_alpha;
    let noise_weight = match style {
        BackgroundStyle::Crystal => 0.45,
        _ => 1.0,
    };

    let width = patch.width() as usize;
    let height = patch.height() as usize;
    let ox = origin_x.round() as i32;
    let oy = origin_y.round() as i32;
    let pixels = patch.pixels_mut();

    for y in 0..height {
        let row = y * width;
        let gy = oy + y as i32;
        for x in 0..width {
            let p = pixels[row + x];
            let mut r = f32::from(p.red());
            let mut g = f32::from(p.green());
            let mut b = f32::from(p.blue());

            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            r = (luma + (r - luma) * sat_boost).clamp(0.0, 255.0);
            g = (luma + (g - luma) * sat_boost).clamp(0.0, 255.0);
            b = (luma + (b - luma) * sat_boost).clamp(0.0, 255.0);

            let gx = ox + x as i32;
            let noise = acrylic_noise(gx, gy) * noise_weight;
            let out_r = (r * inv_tint + tint_r * tint_alpha + noise)
                .round()
                .clamp(0.0, 255.0) as u8;
            let out_g = (g * inv_tint + tint_g * tint_alpha + noise)
                .round()
                .clamp(0.0, 255.0) as u8;
            let out_b = (b * inv_tint + tint_b * tint_alpha + noise)
                .round()
                .clamp(0.0, 255.0) as u8;

            if let Some(tinted) = PremultipliedColorU8::from_rgba(out_r, out_g, out_b, 255) {
                pixels[row + x] = tinted;
            }
        }
    }
}

fn acrylic_noise(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(374_761_393) ^ (y as u32).wrapping_mul(668_265_263);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    let unit = (h & 0xFF) as f32 / 255.0;
    (unit - 0.5) * 4.5
}

fn apply_mask_premultiplied(pixmap: &mut Pixmap, mask: &Mask) {
    let mask_data = mask.data();
    for (pixel, &alpha) in pixmap.pixels_mut().iter_mut().zip(mask_data.iter()) {
        if alpha == 0 {
            *pixel = PremultipliedColorU8::TRANSPARENT;
            continue;
        }
        if alpha == 255 {
            continue;
        }
        let a = u16::from(alpha);
        let r = ((u16::from(pixel.red()) * a + 127) / 255).min(a) as u8;
        let g = ((u16::from(pixel.green()) * a + 127) / 255).min(a) as u8;
        let b = ((u16::from(pixel.blue()) * a + 127) / 255).min(a) as u8;
        *pixel = PremultipliedColorU8::from_rgba(r, g, b, alpha)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frosted_backdrop_blurs_high_contrast_seam() {
        let mut canvas = Pixmap::new(240, 120).expect("canvas");
        for y in 0..120 {
            for x in 0..240 {
                let color = if x < 120 {
                    PremultipliedColorU8::from_rgba(16, 180, 220, 255).expect("c")
                } else {
                    PremultipliedColorU8::from_rgba(20, 24, 48, 255).expect("c")
                };
                canvas.pixels_mut()[y * 240 + x] = color;
            }
        }
        draw_frosted_backdrop(
            &mut canvas,
            Rect::new(40.0, 20.0, 160.0, 80.0),
            24.0,
            FrostedGlassSpec {
                theme: ResolvedTheme::Dark,
                style: BackgroundStyle::Frosted,
                opacity: 0.78,
                scale: 1.0,
            },
        );
        let left_inside = canvas.pixel(80, 60).expect("left");
        let seam_inside = canvas.pixel(120, 60).expect("seam");
        let right_inside = canvas.pixel(160, 60).expect("right");
        assert!(left_inside.blue() > right_inside.blue());
        assert!(
            seam_inside.blue() < left_inside.blue() && seam_inside.blue() > right_inside.blue()
        );
        // Outside the rounded corner (`r = 24`), background remains crisp and borderless/shadowless.
        let corner = canvas.pixel(41, 21).expect("corner");
        assert!(corner.green() > 170);
        let far = canvas.pixel(5, 5).expect("far");
        assert_eq!(far.green(), 180);
    }

    #[test]
    fn liquid_glass_backdrop_refracts_high_contrast_seam() {
        let mut canvas = Pixmap::new(240, 120).expect("canvas");
        for y in 0..120 {
            for x in 0..240 {
                let color = if x < 120 {
                    PremultipliedColorU8::from_rgba(16, 190, 235, 255).expect("c")
                } else {
                    PremultipliedColorU8::from_rgba(24, 28, 56, 255).expect("c")
                };
                canvas.pixels_mut()[y * 240 + x] = color;
            }
        }
        draw_frosted_backdrop(
            &mut canvas,
            Rect::new(40.0, 20.0, 160.0, 80.0),
            24.0,
            FrostedGlassSpec {
                theme: ResolvedTheme::Dark,
                style: BackgroundStyle::LiquidGlass,
                opacity: 0.78,
                scale: 1.0,
            },
        );
        let left_inside = canvas.pixel(80, 60).expect("left");
        let seam_inside = canvas.pixel(120, 60).expect("seam");
        let right_inside = canvas.pixel(160, 60).expect("right");
        assert!(left_inside.blue() > right_inside.blue());
        assert!(
            seam_inside.blue() < left_inside.blue() && seam_inside.blue() > right_inside.blue()
        );
        let corner = canvas.pixel(41, 21).expect("corner");
        assert_eq!(corner.green(), 190);
    }
}
