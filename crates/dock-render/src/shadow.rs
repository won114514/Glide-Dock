//! Cropped soft shadow rasterization using 3-pass box blur approximation.

use dock_core::Color as ThemeColor;
use dock_core::geometry::Rect;
use tiny_skia::{
    BlendMode, Color, FilterQuality, Pixmap, PixmapPaint, PremultipliedColorU8, Transform,
};

use crate::painter::fill_rounded;

/// Cropped shadow bitmap positioned at `(x, y)` in destination pixel space.
#[derive(Clone, Debug)]
pub struct CroppedShadow {
    /// Horizontal offset in destination pixels.
    pub x: i32,
    /// Vertical offset in destination pixels.
    pub y: i32,
    /// Premultiplied cropped shadow bitmap.
    pub pixmap: Pixmap,
}

/// Draws a soft, blurred shadow of a rounded rectangle.
pub fn shadow(
    pixmap: &mut Pixmap,
    value: Rect,
    radius: f32,
    blur: f32,
    offset_y: f32,
    shadow_color: ThemeColor,
) {
    if let Some(cropped) = shadow_layer_cropped(
        pixmap.width(),
        pixmap.height(),
        value,
        radius,
        blur,
        offset_y,
        shadow_color,
    ) {
        let paint = PixmapPaint {
            opacity: 1.0,
            blend_mode: BlendMode::SourceOver,
            quality: FilterQuality::Nearest,
        };
        pixmap.draw_pixmap(
            cropped.x,
            cropped.y,
            cropped.pixmap.as_ref(),
            &paint,
            Transform::identity(),
            None,
        );
    }
}

/// Renders an unclipped, position- and alpha-independent soft shadow mask for a
/// rounded rectangle of size `(shape_w, shape_h)`. The returned `x`/`y` are
/// negative padding offsets relative to the destination rect's floored top-left
/// corner so callers can translate and apply opacity at blit time.
#[must_use]
pub fn shadow_mask_cropped(
    shape_w: f32,
    shape_h: f32,
    radius: f32,
    blur: f32,
    color_rgb: [u8; 3],
) -> Option<CroppedShadow> {
    if !shape_w.is_finite() || !shape_h.is_finite() || shape_w <= 0.0 || shape_h <= 0.0 {
        return None;
    }
    let blur_radius = ((blur * 0.5).round() as usize).clamp(1, 64);
    let pad = (blur_radius * 3 + 2) as f32;
    let left = (-pad).floor() as i32;
    let top = (-pad).floor() as i32;
    let right = (shape_w + pad).ceil() as i32;
    let bottom = (shape_h + pad).ceil() as i32;
    if right <= left || bottom <= top {
        return None;
    }
    let crop_w = (right - left) as u32;
    let crop_h = (bottom - top) as u32;
    let mut pixmap = Pixmap::new(crop_w, crop_h)?;
    fill_rounded(
        &mut pixmap,
        Rect::new(-(left as f32), -(top as f32), shape_w, shape_h),
        radius,
        Color::from_rgba8(255, 255, 255, 255),
    );
    let mut alpha: Vec<u8> = pixmap.pixels().iter().map(|pixel| pixel.alpha()).collect();
    box_blur(&mut alpha, crop_w as usize, crop_h as usize, blur_radius, 3);
    finish_cropped_shadow(
        PreparedShadowAlpha {
            left,
            top,
            #[cfg(test)]
            crop_w,
            #[cfg(test)]
            crop_h,
            pixmap,
            alpha,
        },
        ThemeColor::rgba(color_rgb[0], color_rgb[1], color_rgb[2], 255),
    )
}

/// Renders a cropped soft shadow layer limited to the blurred bounding box of `value`.
#[must_use]
pub fn shadow_layer_cropped(
    width: u32,
    height: u32,
    value: Rect,
    radius: f32,
    blur: f32,
    offset_y: f32,
    shadow_color: ThemeColor,
) -> Option<CroppedShadow> {
    shadow_layer_cropped_inner(width, height, value, radius, blur, offset_y, shadow_color)
}

/// Renders a complete soft shadow layer for a rounded rectangle.
///
/// The returned pixmap is the size of the destination and already colorized and
/// premultiplied, so it can be cached and blitted directly.
#[cfg(test)]
#[must_use]
pub fn shadow_layer(
    width: u32,
    height: u32,
    value: Rect,
    radius: f32,
    blur: f32,
    offset_y: f32,
    shadow_color: ThemeColor,
) -> Option<Pixmap> {
    shadow_layer_inner(
        width,
        height,
        value,
        radius,
        blur,
        offset_y,
        shadow_color,
        None,
    )
}

/// Like [`shadow_layer`], but leaves the rectangle itself transparent. Used
/// when a DWM glass window already paints the interior.
#[cfg(test)]
#[must_use]
pub fn shadow_layer_outside(
    width: u32,
    height: u32,
    value: Rect,
    radius: f32,
    blur: f32,
    offset_y: f32,
    shadow_color: ThemeColor,
) -> Option<Pixmap> {
    shadow_layer_inner(
        width,
        height,
        value,
        radius,
        blur,
        offset_y,
        shadow_color,
        Some(value),
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn shadow_layer_inner(
    width: u32,
    height: u32,
    value: Rect,
    radius: f32,
    blur: f32,
    offset_y: f32,
    shadow_color: ThemeColor,
    hole: Option<Rect>,
) -> Option<Pixmap> {
    let mut prepared =
        prepare_shadow_alpha(width, height, value, radius, blur, offset_y, shadow_color)?;
    if let Some(hole) = hole {
        clear_shadow_hole(
            &mut prepared.alpha,
            prepared.crop_w,
            prepared.crop_h,
            prepared.left,
            prepared.top,
            hole,
        );
    }
    let cropped = finish_cropped_shadow(prepared, shadow_color)?;
    let mut full = Pixmap::new(width, height)?;
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::Source,
        quality: FilterQuality::Nearest,
    };
    full.draw_pixmap(
        cropped.x,
        cropped.y,
        cropped.pixmap.as_ref(),
        &paint,
        Transform::identity(),
        None,
    );
    Some(full)
}

struct PreparedShadowAlpha {
    left: i32,
    top: i32,
    #[cfg(test)]
    crop_w: u32,
    #[cfg(test)]
    crop_h: u32,
    pixmap: Pixmap,
    alpha: Vec<u8>,
}

fn prepare_shadow_alpha(
    width: u32,
    height: u32,
    value: Rect,
    radius: f32,
    blur: f32,
    offset_y: f32,
    shadow_color: ThemeColor,
) -> Option<PreparedShadowAlpha> {
    if width == 0 || height == 0 || shadow_color.a == 0 {
        return None;
    }
    let shadow_rect = value.translate(0.0, offset_y);
    let blur_radius = ((blur * 0.5).round() as usize).clamp(1, 64);
    let pad = (blur_radius * 3 + 2) as f32;
    let left = (shadow_rect.x - pad).floor().max(0.0) as i32;
    let top = (shadow_rect.y - pad).floor().max(0.0) as i32;
    let right = (shadow_rect.right() + pad).ceil().min(width as f32) as i32;
    let bottom = (shadow_rect.bottom() + pad).ceil().min(height as f32) as i32;
    if right <= left || bottom <= top {
        return None;
    }

    let crop_w = (right - left) as u32;
    let crop_h = (bottom - top) as u32;
    let mut pixmap = Pixmap::new(crop_w, crop_h)?;
    fill_rounded(
        &mut pixmap,
        shadow_rect.translate(-(left as f32), -(top as f32)),
        radius,
        Color::from_rgba8(255, 255, 255, 255),
    );

    let mut alpha: Vec<u8> = pixmap.pixels().iter().map(|pixel| pixel.alpha()).collect();
    box_blur(&mut alpha, crop_w as usize, crop_h as usize, blur_radius, 3);
    Some(PreparedShadowAlpha {
        left,
        top,
        #[cfg(test)]
        crop_w,
        #[cfg(test)]
        crop_h,
        pixmap,
        alpha,
    })
}

#[cfg(test)]
fn clear_shadow_hole(alpha: &mut [u8], crop_w: u32, crop_h: u32, left: i32, top: i32, hole: Rect) {
    let local_hole = hole.translate(-(left as f32), -(top as f32));
    let min_x = (local_hole.x.floor() as i32).clamp(0, crop_w as i32) as u32;
    let min_y = (local_hole.y.floor() as i32).clamp(0, crop_h as i32) as u32;
    let max_x = (local_hole.right().ceil() as i32).clamp(0, crop_w as i32) as u32;
    let max_y = (local_hole.bottom().ceil() as i32).clamp(0, crop_h as i32) as u32;
    for y in min_y..max_y {
        for x in min_x..max_x {
            if local_hole.contains(dock_core::geometry::Point::new(
                x as f32 + 0.5,
                y as f32 + 0.5,
            )) {
                alpha[(y * crop_w + x) as usize] = 0;
            }
        }
    }
}

fn finish_cropped_shadow(
    mut prepared: PreparedShadowAlpha,
    shadow_color: ThemeColor,
) -> Option<CroppedShadow> {
    let alpha_scale = u32::from(shadow_color.a);
    for (pixel, mask_alpha) in prepared.pixmap.pixels_mut().iter_mut().zip(prepared.alpha) {
        let a = (u32::from(mask_alpha) * alpha_scale / 255) as u8;
        if a == 0 {
            *pixel = PremultipliedColorU8::TRANSPARENT;
            continue;
        }
        let red = (u32::from(shadow_color.r) * u32::from(a) / 255) as u8;
        let green = (u32::from(shadow_color.g) * u32::from(a) / 255) as u8;
        let blue = (u32::from(shadow_color.b) * u32::from(a) / 255) as u8;
        *pixel = PremultipliedColorU8::from_rgba(red, green, blue, a)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }

    Some(CroppedShadow {
        x: prepared.left,
        y: prepared.top,
        pixmap: prepared.pixmap,
    })
}

fn shadow_layer_cropped_inner(
    width: u32,
    height: u32,
    value: Rect,
    radius: f32,
    blur: f32,
    offset_y: f32,
    shadow_color: ThemeColor,
) -> Option<CroppedShadow> {
    let prepared =
        prepare_shadow_alpha(width, height, value, radius, blur, offset_y, shadow_color)?;
    finish_cropped_shadow(prepared, shadow_color)
}

fn box_blur(alpha: &mut [u8], width: usize, height: usize, radius: usize, passes: usize) {
    if width == 0 || height == 0 || radius == 0 {
        return;
    }
    let mut scratch = vec![0u8; alpha.len()];
    for _ in 0..passes {
        box_blur_horizontal(alpha, &mut scratch, width, height, radius);
        box_blur_vertical(&scratch, alpha, width, height, radius);
    }
}

fn box_blur_horizontal(src: &[u8], dst: &mut [u8], width: usize, height: usize, radius: usize) {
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
    let diameter = (2 * radius + 1) as u32;
    for x in 0..width {
        let first = u32::from(src[x]);
        let mut sum = first * (radius as u32 + 1);
        for offset in 1..=radius {
            sum += u32::from(src[(offset.min(height - 1)) * width + x]);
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
    fn shadow_produces_semi_transparent_pixels() {
        let mut pixmap = Pixmap::new(200, 100).expect("pixmap");
        shadow(
            &mut pixmap,
            Rect::new(40.0, 30.0, 120.0, 50.0),
            16.0,
            12.0,
            4.0,
            ThemeColor::rgba(0, 0, 0, 150),
        );
        assert!(pixmap.pixels().iter().any(|pixel| pixel.alpha() > 0));
        assert!(
            pixmap
                .pixels()
                .iter()
                .any(|pixel| pixel.alpha() > 0 && pixel.alpha() < 150)
        );
    }

    #[test]
    fn box_blur_preserves_uniform_plane() {
        let mut plane = vec![128u8; 20 * 10];
        box_blur(&mut plane, 20, 10, 3, 2);
        assert!(plane.iter().all(|value| *value == 128));
    }

    fn full_plane_shadow_reference(
        (width, height): (u32, u32),
        value: Rect,
        radius: f32,
        blur: f32,
        offset_y: f32,
        shadow_color: ThemeColor,
        hole: Option<Rect>,
    ) -> Pixmap {
        let mut mask = Pixmap::new(width, height).expect("mask");
        fill_rounded(
            &mut mask,
            value.translate(0.0, offset_y),
            radius,
            Color::from_rgba8(255, 255, 255, 255),
        );
        let mut alpha: Vec<u8> = mask.pixels().iter().map(|p| p.alpha()).collect();
        let blur_radius = ((blur * 0.5).round() as usize).clamp(1, 64);
        box_blur(&mut alpha, width as usize, height as usize, blur_radius, 3);
        if let Some(hole) = hole {
            for y in 0..height {
                for x in 0..width {
                    if hole.contains(dock_core::geometry::Point::new(
                        x as f32 + 0.5,
                        y as f32 + 0.5,
                    )) {
                        alpha[(y * width + x) as usize] = 0;
                    }
                }
            }
        }
        let mut out = Pixmap::new(width, height).expect("out");
        let alpha_scale = u32::from(shadow_color.a);
        for (pixel, mask_alpha) in out.pixels_mut().iter_mut().zip(alpha) {
            let a = (u32::from(mask_alpha) * alpha_scale / 255) as u8;
            if a == 0 {
                *pixel = PremultipliedColorU8::TRANSPARENT;
                continue;
            }
            let r = (u32::from(shadow_color.r) * u32::from(a) / 255) as u8;
            let g = (u32::from(shadow_color.g) * u32::from(a) / 255) as u8;
            let b = (u32::from(shadow_color.b) * u32::from(a) / 255) as u8;
            *pixel = PremultipliedColorU8::from_rgba(r, g, b, a)
                .unwrap_or(PremultipliedColorU8::TRANSPARENT);
        }
        out
    }

    #[test]
    fn cropped_shadow_matches_full_plane_reference() {
        let color = ThemeColor::rgba(12, 24, 48, 160);
        for (rect, hole) in [
            (Rect::new(40.3, 30.7, 52.0, 28.0), None),
            (
                Rect::new(3.0, 4.0, 36.0, 24.0),
                Some(Rect::new(3.0, 4.0, 36.0, 24.0)),
            ),
            (Rect::new(110.0, 95.0, 40.0, 30.0), None),
        ] {
            let expected =
                full_plane_shadow_reference((140, 120), rect, 8.0, 12.0, 4.0, color, hole);
            let actual = if hole.is_some() {
                shadow_layer_outside(140, 120, rect, 8.0, 12.0, 4.0, color).expect("outside")
            } else {
                shadow_layer(140, 120, rect, 8.0, 12.0, 4.0, color).expect("layer")
            };
            assert_eq!(actual.pixels(), expected.pixels());
        }
    }
}
