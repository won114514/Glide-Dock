//! Preview-only blur of synthetic backgrounds. Runtime glass is composed by Windows.

use dock_core::Rect;
use tiny_skia::{Pixmap, PremultipliedColorU8};

/// Extracts `rect` with reflected padding at the image bounds and applies a
/// 3-pass separable box blur approximating a Gaussian with
/// `sigma = sqrt(blur_radius * (blur_radius + 1))`.
pub(super) fn blur_canvas_region(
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

    // Each pass needs one radius of context on both sides.
    let pad = (blur_radius * 3) as i32;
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

    let mut planes: [Vec<u8>; 4] = std::array::from_fn(|_| vec![0; len]);
    let [r_plane, g_plane, b_plane, scratch] = &mut planes;
    for sy in 0..sample_h {
        let cy = reflect(sample_y0 + sy as i32, ch);
        let src_row = cy * (cw as usize);
        let dst_row = sy * sample_w;
        for sx in 0..sample_w {
            let cx = reflect(sample_x0 + sx as i32, cw);
            let p = src_pixels[src_row + cx];
            r_plane[dst_row + sx] = p.red();
            g_plane[dst_row + sx] = p.green();
            b_plane[dst_row + sx] = p.blue();
        }
    }

    for plane in [&mut *r_plane, &mut *g_plane, &mut *b_plane] {
        let (mut w, mut h) = (sample_w, sample_h);
        for _ in 0..3 {
            blur_and_transpose(plane, scratch, w, h, blur_radius);
            w -= 2 * blur_radius;
            blur_and_transpose(scratch, plane, h, w, blur_radius);
            h -= 2 * blur_radius;
        }
    }

    let mut out = Pixmap::new(dst_w as u32, dst_h as u32)?;
    for (idx, pixel) in out.pixels_mut().iter_mut().enumerate() {
        *pixel = PremultipliedColorU8::from_rgba(r_plane[idx], g_plane[idx], b_plane[idx], 255)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
    Some(out)
}

// Reflect the sample at the bounds to avoid stretching a one-pixel divider.
#[inline]
fn reflect(pos: i32, length: i32) -> usize {
    if (0..length).contains(&pos) {
        return pos as usize;
    }
    if length <= 1 {
        return 0;
    }
    let period = 2 * (length - 1);
    let offset = pos.rem_euclid(period);
    offset.min(period - offset) as usize
}

// Compute only fully supported samples, packing the output without margins.
// Transpose while writing so both sliding windows read contiguous rows.
fn blur_and_transpose(src: &[u8], dst: &mut [u8], width: usize, height: usize, radius: usize) {
    let diameter = 2 * radius + 1;
    for (y, row) in src[..width * height].chunks_exact(width).enumerate() {
        // Round to nearest instead of darkening each of six 8-bit passes.
        let mut sum = radius as u32 + row[..diameter].iter().map(|&v| u32::from(v)).sum::<u32>();
        dst[y] = (sum / diameter as u32) as u8;
        for (x, (&outgoing, &incoming)) in row.iter().zip(&row[diameter..]).enumerate() {
            sum = sum + u32::from(incoming) - u32::from(outgoing);
            dst[(x + 1) * height + y] = (sum / diameter as u32) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thin_frame_is_not_extended_across_the_blur() {
        let mut canvas = Pixmap::new(80, 50).unwrap();
        canvas.fill(tiny_skia::Color::WHITE);
        canvas.pixels_mut()[..80].fill(PremultipliedColorU8::from_rgba(0, 0, 0, 255).unwrap());
        let blurred = blur_canvas_region(&canvas, Rect::new(0., 0., 80., 50.), 20).unwrap();
        assert!(blurred.pixel(40, 0).unwrap().red() >= 248);
        assert!(blurred.pixel(40, 49).unwrap().red() >= 253);
    }

    #[test]
    fn reflected_kernel_supports_one_pixel_images() {
        let mut canvas = Pixmap::new(1, 1).unwrap();
        canvas.fill(tiny_skia::Color::from_rgba8(37, 29, 201, 255));
        for radius in [0, 1, 20] {
            let blurred = blur_canvas_region(&canvas, Rect::new(0., 0., 1., 1.), radius).unwrap();
            assert_eq!(blurred.pixel(0, 0), canvas.pixel(0, 0));
        }
    }
}
