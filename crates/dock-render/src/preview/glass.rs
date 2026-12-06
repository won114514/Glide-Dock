//! Offscreen Windows.UI.Composition HostBackdrop acrylic glass synthesis.

use dock_core::Rect;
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
    /// Configured dock background opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Device scale factor (e.g., `2.0` for 2x HiDPI previews).
    pub scale: f32,
}

/// Renders a borderless, shadowless HostBackdrop frosted glass dock capsule over
/// `canvas` inside `rect`, matching `crates/dock-platform-windows/src/glass.rs`.
pub fn draw_frosted_backdrop(canvas: &mut Pixmap, rect: Rect, radius: f32, spec: FrostedGlassSpec) {
    let scale = spec.scale.clamp(0.5, 4.0);
    let opacity = spec.opacity.clamp(0.2, 1.0);
    if rect.width <= 1.0 || rect.height <= 1.0 {
        return;
    }

    let blur_radius = (18.0 * scale).round().clamp(4.0, 48.0) as usize;
    let Some(mut glass_patch) = blur_canvas_region(canvas, rect, blur_radius) else {
        return;
    };

    apply_acrylic_tint_and_noise(&mut glass_patch, spec.theme, opacity, rect.x, rect.y);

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

/// Blurs the wallpaper beneath a rendered context menu bubble so its translucent
/// body picks up a subtle frosted-glass backdrop.
pub fn blur_menu_backdrop(canvas: &mut Pixmap, rect: Rect, radius: f32, scale: f32) {
    let scale = scale.clamp(0.5, 4.0);
    let blur_radius = (10.0 * scale).round().clamp(3.0, 28.0) as usize;
    let Some(mut patch) = blur_canvas_region(canvas, rect, blur_radius) else {
        return;
    };
    let local_rect = Rect::new(0.0, 0.0, patch.width() as f32, patch.height() as f32);
    let Some(mut mask) = Mask::new(patch.width(), patch.height()) else {
        return;
    };
    if let Some(path) = painter::rounded_rect_path(local_rect, radius) {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
    apply_mask_premultiplied(&mut patch, &mask);

    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Nearest,
    };
    canvas.draw_pixmap(
        rect.x.floor() as i32,
        rect.y.floor() as i32,
        patch.as_ref(),
        &paint,
        Transform::identity(),
        None,
    );
}

fn blur_canvas_region(canvas: &Pixmap, rect: Rect, blur_radius: usize) -> Option<Pixmap> {
    let x0 = rect.x.floor() as i32;
    let y0 = rect.y.floor() as i32;
    let x1 = rect.right().ceil() as i32;
    let y1 = rect.bottom().ceil() as i32;
    let dst_w = (x1 - x0).max(1) as usize;
    let dst_h = (y1 - y0).max(1) as usize;

    let pad = (blur_radius * 2 + 4) as i32;
    let sample_x0 = x0 - pad;
    let sample_y0 = y0 - pad;
    let sample_w = dst_w + (pad as usize) * 2;
    let sample_h = dst_h + (pad as usize) * 2;
    let len = sample_w * sample_h;

    let cw = canvas.width() as i32;
    let ch = canvas.height() as i32;
    if cw <= 0 || ch <= 0 {
        return None;
    }
    let src_pixels = canvas.pixels();

    let mut r_plane = vec![0u8; len];
    let mut g_plane = vec![0u8; len];
    let mut b_plane = vec![0u8; len];

    for sy in 0..sample_h {
        let cy = (sample_y0 + sy as i32).clamp(0, ch - 1) as usize;
        let src_row = cy * (cw as usize);
        let dst_row = sy * sample_w;
        for sx in 0..sample_w {
            let cx = (sample_x0 + sx as i32).clamp(0, cw - 1) as usize;
            let p = src_pixels[src_row + cx];
            r_plane[dst_row + sx] = p.red();
            g_plane[dst_row + sx] = p.green();
            b_plane[dst_row + sx] = p.blue();
        }
    }

    let mut scratch = vec![0u8; len];
    for _ in 0..3 {
        box_blur_horizontal(&r_plane, &mut scratch, sample_w, sample_h, blur_radius);
        box_blur_vertical(&scratch, &mut r_plane, sample_w, sample_h, blur_radius);
        box_blur_horizontal(&g_plane, &mut scratch, sample_w, sample_h, blur_radius);
        box_blur_vertical(&scratch, &mut g_plane, sample_w, sample_h, blur_radius);
        box_blur_horizontal(&b_plane, &mut scratch, sample_w, sample_h, blur_radius);
        box_blur_vertical(&scratch, &mut b_plane, sample_w, sample_h, blur_radius);
    }

    let mut out = Pixmap::new(dst_w as u32, dst_h as u32)?;
    let out_pixels = out.pixels_mut();
    let pad_u = pad as usize;
    for y in 0..dst_h {
        let src_row = (y + pad_u) * sample_w + pad_u;
        let dst_row = y * dst_w;
        for x in 0..dst_w {
            let idx = src_row + x;
            out_pixels[dst_row + x] =
                PremultipliedColorU8::from_rgba(r_plane[idx], g_plane[idx], b_plane[idx], 255)
                    .unwrap_or(PremultipliedColorU8::TRANSPARENT);
        }
    }
    Some(out)
}

fn apply_acrylic_tint_and_noise(
    patch: &mut Pixmap,
    theme: ResolvedTheme,
    opacity: f32,
    origin_x: f32,
    origin_y: f32,
) {
    let base = theme.glass_tint_base();
    let tint_r = f32::from(base.r);
    let tint_g = f32::from(base.g);
    let tint_b = f32::from(base.b);
    let base_tint_alpha = f32::from(base.a) / 255.0;
    let sat_boost = 1.06_f32;
    let tint_alpha = (base_tint_alpha * opacity).clamp(0.0, 0.92);
    let inv_tint = 1.0 - tint_alpha;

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
            let noise = acrylic_noise(gx, gy);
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

fn box_blur_horizontal(src: &[u8], dst: &mut [u8], width: usize, height: usize, radius: usize) {
    if width == 0 || height == 0 || radius == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let diameter = (2 * radius + 1) as u32;
    for y in 0..height {
        let row = y * width;
        let first = u32::from(src[row]);
        let mut sum = first * (radius as u32 + 1);
        for offset in 1..=radius {
            sum += u32::from(src[row + offset.min(width - 1)]);
        }
        for x in 0..width {
            dst[row + x] = (sum / diameter).min(255) as u8;
            let incoming = src[row + (x + radius + 1).min(width - 1)];
            let outgoing = src[row + x.saturating_sub(radius)];
            sum = sum + u32::from(incoming) - u32::from(outgoing);
        }
    }
}

fn box_blur_vertical(src: &[u8], dst: &mut [u8], width: usize, height: usize, radius: usize) {
    if width == 0 || height == 0 || radius == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let diameter = (2 * radius + 1) as u32;
    for x in 0..width {
        let first = u32::from(src[x]);
        let mut sum = first * (radius as u32 + 1);
        for offset in 1..=radius {
            sum += u32::from(src[offset.min(height - 1) * width + x]);
        }
        for y in 0..height {
            dst[y * width + x] = (sum / diameter).min(255) as u8;
            let incoming = src[(y + radius + 1).min(height - 1) * width + x];
            let outgoing = src[y.saturating_sub(radius) * width + x];
            sum = sum + u32::from(incoming) - u32::from(outgoing);
        }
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
}
