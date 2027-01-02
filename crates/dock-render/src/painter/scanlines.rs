//! Rasterize a closed, antialiased silhouette once. A vertical material
//! ramp has exactly one source colour per scanline, regardless of width.
use super::rounded_rect_path;
use dock_core::Rect;
use dock_engine::surfaces::Ramp;
use tiny_skia::{ColorU8, FillRule, Mask, Pixmap, Transform};

// A single-colour oblique reflection only varies its alpha. In the long
// straight sections each rounded alpha value spans many adjacent pixels.
pub(super) fn reflection(
    dst: &mut Pixmap,
    rect: Rect,
    radius: f32,
    half: f32,
    ramp: Ramp,
    path: &tiny_skia::Path,
) -> bool {
    let c = ramp.colors[0];
    let outer = rect.inset(-half);
    let (x0, y0) = (outer.x.floor(), outer.y.floor());
    let (x1, y1) = (outer.right().ceil(), outer.bottom().ceil());
    if x0 < 0. || y0 < 0. || x1 > dst.width() as f32 || y1 > dst.height() as f32 {
        return false;
    }
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let cap = (radius + half + 2.).ceil() as usize;
    if cap >= w / 2 || rect.height < 1. {
        return false;
    }
    let Some(mut mask) = Mask::new(w as u32, h as u32) else {
        return false;
    };
    mask.fill_path(
        path,
        FillRule::EvenOdd,
        true,
        Transform::from_translate(-x0, -y0),
    );
    let table: [[u8; 4]; 256] = std::array::from_fn(|i| {
        let p = ColorU8::from_rgba(c.r, c.g, c.b, i as u8).premultiply();
        [p.red(), p.green(), p.blue(), p.alpha()]
    });
    let stride = dst.width() as usize;
    let left = x0 as usize + y0 as usize * stride;
    let (pixels, _) = dst.data_mut().as_chunks_mut::<4>();
    // Four equal intervals on the normalized diagonal, evaluated at pixel centres.
    let stops = ramp.colors.map(|c| f32::from(c.a));
    let dx = 2. / rect.width;
    for y in 0..h {
        let start = left + y * stride;
        let row = &mut pixels[start..start + w];
        let coverage = &mask.data()[y * w..(y + 1) * w];
        let origin = (x0 + 0.5 - rect.x) * dx + (y0 + y as f32 + 0.5 - rect.y) * 2. / rect.height;
        let alpha = |x: usize| {
            let t = (origin + x as f32 * dx).clamp(0., 4.);
            let i = (t as usize).min(3);
            stops[i] + (stops[i + 1] - stops[i]) * (t - i as f32)
        };
        for x in (0..cap).chain(w - cap..w) {
            if coverage[x] != 0 {
                let a = (alpha(x) * f32::from(coverage[x]) / 255.).round() as u8;
                over(&mut row[x..=x], table[a as usize]);
            }
        }
        let amount = f32::from(coverage[cap]) / 255.;
        if amount == 0. {
            continue;
        }
        let mut x = cap;
        while x < w - cap {
            let t = origin + x as f32 * dx;
            let i = (t as usize).min(3);
            let slope = (stops[i + 1] - stops[i]) * amount;
            let a = alpha(x) * amount;
            let rounded = (a + 0.5) as u8;
            // Stop at either the next gradient stop or the next half-unit
            // alpha threshold, whichever is reached first.
            let mut next = (((i + 1) as f32 - origin) / dx).ceil() as usize;
            if slope != 0. {
                let dist = (f32::from(rounded) + 0.5 * slope.signum() - a) / (slope * dx);
                next = next.min(x.saturating_add(dist.ceil() as usize));
            }
            next = next.clamp(x + 1, w - cap);
            over(&mut row[x..next], table[rounded as usize]);
            x = next;
        }
    }
    true
}

#[inline]
fn over(row: &mut [[u8; 4]], source: [u8; 4]) {
    let inv = 255 - u16::from(source[3]);
    for pixel in row {
        for i in 0..4 {
            let t = u16::from(pixel[i]) * inv + 128;
            pixel[i] = source[i] + ((t + (t >> 8)) >> 8) as u8;
        }
    }
}

pub(super) fn vertical(dst: &mut Pixmap, rect: Rect, radius: f32, ramp: Ramp) -> bool {
    if [rect.x, rect.y, rect.width, rect.height]
        .iter()
        .any(|v| v.fract() != 0. || *v < 0.)
        || rect.right() > dst.width() as f32
        || rect.bottom() > dst.height() as f32
    {
        return false;
    }
    let w = rect.width as usize;
    let h = rect.height as usize;
    let Some(path) = rounded_rect_path(Rect::new(0., 0., rect.width, rect.height), radius) else {
        return false;
    };
    let Some(mut mask) = Mask::new(w as u32, h as u32) else {
        return false;
    };
    mask.fill_path(&path, FillRule::EvenOdd, true, Transform::identity());
    let stride = dst.width() as usize;
    let left = rect.x as usize + rect.y as usize * stride;
    let cap = (radius.ceil() as usize).saturating_add(1).min(w / 2);
    let (pixels, _) = dst.data_mut().as_chunks_mut::<4>();
    for y in 0..h {
        let pos = (y as f32 + 0.5) * 4. / h as f32;
        let i = pos as usize;
        let color = ramp.colors[i].mix(ramp.colors[i + 1], pos - i as f32);
        let p = ColorU8::from_rgba(color.r, color.g, color.b, color.a).premultiply();
        let source = [p.red(), p.green(), p.blue(), p.alpha()];
        let start = left + y * stride;
        let row = &mut pixels[start..start + w];
        let coverage = &mask.data()[y * w..(y + 1) * w];
        let mut x0 = 0;
        let mut x1 = w;
        while x0 < cap && coverage[x0] != 255 {
            x0 += 1;
        }
        while x1 > w - cap && coverage[x1 - 1] != 255 {
            x1 -= 1;
        }
        for x in (0..x0).chain(x1..w) {
            let a = u16::from(coverage[x]);
            if a != 0 {
                let edge = source.map(|v| ((u16::from(v) * a + 127) / 255) as u8);
                over(&mut row[x..=x], edge);
            }
        }
        over(&mut row[x0..x1], source);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::gradient_path;
    use dock_core::{BackgroundStyle, Color, Rect, theme::ResolvedTheme};
    use dock_engine::{
        frame::{DockFrame, DrawCommand},
        surfaces::Surface,
    };
    use tiny_skia::Pixmap;

    #[test]
    fn scanlines_match_full_material_paths_at_fractional_dpi() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for w in [191, 715, 2061] {
                let height = (71.0 * scale).round() as u32;
                let surface = Surface {
                    rect: Rect::new(12., 12., w as f32, height as f32),
                    radius: 24.5 * scale,
                    scale,
                    theme: ResolvedTheme::Dark,
                    opacity: 0.2,
                    accent: Color::rgb(32, 105, 208),
                };
                let mut frame = DockFrame::new(w + 24, height + 24);
                surface.finish(&mut frame, BackgroundStyle::LiquidGlass, true);

                for (index, cmd) in frame.commands.iter().enumerate() {
                    let DrawCommand::Gradient {
                        rect,
                        radius,
                        width,
                        ramp,
                    } = *cmd
                    else {
                        continue;
                    };
                    let mut actual = Pixmap::new(frame.width, frame.height).unwrap();
                    if w != 191 {
                        actual.fill(tiny_skia::Color::from_rgba8(147, 93, 247, 210));
                    }
                    let mut expected = actual.clone();
                    gradient_path::<true>(&mut actual, rect, radius, width, ramp);
                    gradient_path::<false>(&mut expected, rect, radius, width, ramp);
                    if let Some(i) = actual
                        .data()
                        .iter()
                        .zip(expected.data())
                        .position(|(&a, &b)| a.abs_diff(b) > 2)
                    {
                        panic!(
                            "scale={scale} width={w} layer={index} at ({},{}) reference={} actual={}",
                            i / 4 % frame.width as usize,
                            i / 4 / frame.width as usize,
                            expected.data()[i],
                            actual.data()[i]
                        );
                    }
                }
            }
        }
    }
}
