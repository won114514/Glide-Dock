//! Shared separable box blur used by shadows, offline previews and glass optics.

use tiny_skia::{Pixmap, PixmapRef, PremultipliedColorU8};

/// Three-pass box blur approximating a Gaussian of `sigma = sqrt(r * (r + 1))`.
pub(crate) const PASSES: usize = 3;

pub(crate) fn box_blur_horizontal(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    radius: usize,
) {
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

pub(crate) fn box_blur_vertical(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    radius: usize,
) {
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

/// Blurs an opaque image, keeping it opaque.
///
/// The glass backdrop is captured from the screen and is always opaque, so the
/// alpha channel is carried through untouched instead of being blurred.
pub(crate) fn blur_opaque(src: PixmapRef<'_>, radius: usize) -> Option<Pixmap> {
    let width = src.width() as usize;
    let height = src.height() as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let len = width * height;
    let mut planes = [Vec::new(), Vec::new(), Vec::new()];
    for plane in &mut planes {
        plane.resize(len, 0);
    }
    for (index, pixel) in src.pixels().iter().enumerate() {
        planes[0][index] = pixel.red();
        planes[1][index] = pixel.green();
        planes[2][index] = pixel.blue();
    }
    let mut scratch = vec![0u8; len];
    for _ in 0..PASSES {
        for plane in &mut planes {
            box_blur_horizontal(plane, &mut scratch, width, height, radius);
            box_blur_vertical(&scratch, plane, width, height, radius);
        }
    }
    let mut out = Pixmap::new(src.width(), src.height())?;
    for (index, pixel) in out.pixels_mut().iter_mut().enumerate() {
        *pixel = PremultipliedColorU8::from_rgba(
            planes[0][index],
            planes[1][index],
            planes[2][index],
            255,
        )
        .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
    Some(out)
}
