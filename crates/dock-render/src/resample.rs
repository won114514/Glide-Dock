//! Direct bilinear sampling of animated, axis-aligned icons. Keep the subpixel
//! transform and composite into the destination without an intermediate image.
use tiny_skia::{Pixmap, Transform};

// Interpolate all four premultiplied channels together in independent 16-bit
// lanes. The largest intermediate, 255 * 256 + 128, fits each lane.
const MASK: u64 = 0x00ff_00ff_00ff_00ff;
const ROUND: u64 = 0x0080_0080_0080_0080;
#[inline]
fn unpack(bytes: [u8; 4]) -> u64 {
    let rgba = u64::from(u32::from_le_bytes(bytes));
    (rgba | (rgba << 24)) & MASK
}
#[inline]
fn pack(lanes: u64) -> [u8; 4] {
    ((lanes | (lanes >> 24)) as u32).to_le_bytes()
}
#[inline]
fn lerp(a: u64, b: u64, w: u64) -> u64 {
    ((a * (256 - w) + b * w + ROUND) >> 8) & MASK
}
#[inline]
fn over(dst: &mut [u8; 4], src: u64) {
    let inv = 255 - (src >> 48);
    if inv == 255 {
        return;
    }
    let d = unpack(*dst) * inv + ROUND;
    let contribution = ((d + ((d >> 8) & MASK)) >> 8) & MASK;
    *dst = pack(src + contribution);
}

#[derive(Clone, Copy, Default)]
struct Sample {
    a: usize,
    b: usize,
    w: u64,
}
impl Sample {
    fn new(index: usize, offset: f32, scale: f32, size: usize) -> Self {
        let x = ((index as f32 + 0.5 - offset) / scale - 0.5).clamp(0., (size - 1) as f32);
        let a = x as usize;
        Self {
            a,
            b: (a + 1).min(size - 1),
            w: ((x - a as f32) * 256.).round() as u64,
        }
    }
    #[inline]
    fn read(self, row: &[[u8; 4]]) -> u64 {
        lerp(unpack(row[self.a]), unpack(row[self.b]), self.w)
    }
}

pub(super) fn icon(dst: &mut Pixmap, src: &Pixmap, t: Transform) -> bool {
    let sw = src.width() as usize;
    let sh = src.height() as usize;
    let dw = dst.width() as usize;
    let dh = dst.height() as usize;
    let x0 = t.tx.round() as usize;
    let x1 = (((t.tx + sw as f32 * t.sx).round()) as usize).min(dw);
    let y0 = t.ty.round() as usize;
    let y1 = (((t.ty + sh as f32 * t.sy).round()) as usize).min(dh);
    if x1 <= x0 || y1 <= y0 {
        return true;
    }
    let mut samples = [Sample::default(); 512];
    let Some(horizontal) = samples.get_mut(..x1 - x0) else {
        return false;
    };
    for (i, s) in horizontal.iter_mut().enumerate() {
        *s = Sample::new(i + x0, t.tx, t.sx, sw);
    }
    let (pixels, _) = src.data().as_chunks::<4>();
    let (out, _) = dst.data_mut().as_chunks_mut::<4>();
    for y in y0..y1 {
        let sy = Sample::new(y, t.ty, t.sy, sh);
        let row0 = &pixels[sy.a * sw..(sy.a + 1) * sw];
        let row1 = &pixels[sy.b * sw..(sy.b + 1) * sw];
        let row = &mut out[y * dw + x0..y * dw + x1];
        for (pixel, x) in row.iter_mut().zip(horizontal.iter()) {
            over(pixel, lerp(x.read(row0), x.read(row1), sy.w));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{Color, ColorU8};
    #[test]
    fn packed_source_over_matches_scalar_at_every_opacity() {
        for a in 0..=255u8 {
            let p = ColorU8::from_rgba(81, 217, 200, a).premultiply();
            let lanes = unpack([p.red(), p.green(), p.blue(), a]);
            assert_eq!(pack(lanes), [p.red(), p.green(), p.blue(), a]);
            for b in 0..=255u8 {
                let mut d = ColorU8::from_rgba(234, 22, 148, b).premultiply();
                let mut bytes = [d.red(), d.green(), d.blue(), b];
                crate::blend_premul_pixel(p, &mut d, 255);
                over(&mut bytes, lanes);
                assert_eq!(bytes, [d.red(), d.green(), d.blue(), d.alpha()]);
            }
        }
    }
    #[test]
    fn fractional_scaling_and_clipping_follow_bilinear_reference() {
        let mut src = Pixmap::new(23, 18).unwrap();
        for (i, p) in src.pixels_mut().iter_mut().enumerate() {
            *p = ColorU8::from_rgba(
                (i * 41) as u8,
                (i * 167) as u8,
                (i * 19) as u8,
                (i * 73) as u8,
            )
            .premultiply();
        }
        for (scale, tx, ty) in [
            (1.65, -2.2, 4.15),
            (0.89, 2.45, -4.2),
            (2.35, 8.1, 5.15),
            (1., -40., -38.),
        ] {
            let t = Transform::from_scale(scale, scale).post_translate(tx, ty);
            let mut out = Pixmap::new(40, 34).unwrap();
            out.fill(Color::from_rgba8(35, 87, 162, 117));
            let mut reference = out.clone();
            assert!(icon(&mut out, &src, t));
            reference.draw_pixmap(
                0,
                0,
                src.as_ref(),
                &tiny_skia::PixmapPaint {
                    quality: tiny_skia::FilterQuality::Bilinear,
                    ..Default::default()
                },
                t,
                None,
            );
            let mut max_difference = 0;
            for y in 0..out.height() {
                for x in 0..out.width() {
                    let p = out.pixel(x, y).unwrap();
                    assert!(p.red().max(p.green()).max(p.blue()) <= p.alpha());
                    let offset = 4 * (y * out.width() + x) as usize;
                    // tiny-skia antialiases the quad edge separately. Compare
                    // texture filtering away from that one-pixel boundary.
                    let (u, v) = (x as f32 - tx, y as f32 - ty);
                    if u < 1. || v < 1. || u > scale * 23. - 2. || v > scale * 18. - 2. {
                        continue;
                    }
                    for i in offset..offset + 4 {
                        max_difference =
                            max_difference.max(out.data()[i].abs_diff(reference.data()[i]));
                    }
                }
            }
            assert!(
                max_difference <= 4,
                "scale={scale} difference={max_difference}"
            );
        }
    }
}
