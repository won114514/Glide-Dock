//! Pure-Rust separable 3-pass box blur helpers shared by live Liquid Glass
//! refraction and offline preview synthesis.

use dock_core::Rect;
use tiny_skia::{Pixmap, PremultipliedColorU8};

thread_local! {
    static PLANES: std::cell::RefCell<[Vec<u8>;4]> = const { std::cell::RefCell::new([const {Vec::new()};4]) };
}

pub(crate) fn release_scratch() {
    PLANES.with_borrow_mut(|planes| *planes = Default::default());
}

/// Extracts `rect` (with padding clamped to canvas bounds) and applies a
/// 3-pass separable box blur approximating a Gaussian with
/// `sigma = sqrt(blur_radius * (blur_radius + 1))`.
pub(crate) fn blur_canvas_region(
    canvas: &Pixmap,
    rect: Rect,
    blur_radius: usize,
) -> Option<Pixmap> {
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

    PLANES.with_borrow_mut(|planes| {
        for plane in planes.iter_mut() {
            plane.resize(len, 0);
        }
        let [r_plane, g_plane, b_plane, scratch] = planes;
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

        for _ in 0..3 {
            box_blur_horizontal(r_plane, scratch, sample_w, sample_h, blur_radius);
            box_blur_vertical(scratch, r_plane, sample_w, sample_h, blur_radius);
            box_blur_horizontal(g_plane, scratch, sample_w, sample_h, blur_radius);
            box_blur_vertical(scratch, g_plane, sample_w, sample_h, blur_radius);
            box_blur_horizontal(b_plane, scratch, sample_w, sample_h, blur_radius);
            box_blur_vertical(scratch, b_plane, sample_w, sample_h, blur_radius);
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
    })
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
