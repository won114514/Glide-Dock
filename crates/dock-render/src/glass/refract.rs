//! Software refraction of a captured backdrop, shared by the CPU and GPU paths.

use dock_core::Rect;
use dock_core::models::BackgroundStyle;
use dock_core::theme::ResolvedTheme;
use tiny_skia::{ColorU8, Pixmap, PixmapRef};

use super::GlassOptics;
use super::profile::{self, Lut};
use super::sdf;
use super::specular;
use crate::blur;

fn sample(img: PixmapRef<'_>, x: f32, y: f32) -> [f32; 3] {
    let xi = (x.floor() as i32).clamp(0, img.width() as i32 - 1) as usize;
    let yi = (y.floor() as i32).clamp(0, img.height() as i32 - 1) as usize;
    let index = (yi * img.width() as usize + xi) * 4;
    let data = img.data();
    [
        f32::from(data[index]),
        f32::from(data[index + 1]),
        f32::from(data[index + 2]),
    ]
}

fn bilinear(img: PixmapRef<'_>, x: f32, y: f32) -> [f32; 3] {
    let x0 = x.floor();
    let y0 = y.floor();
    let fx = x - x0;
    let fy = y - y0;
    let a = sample(img, x0, y0);
    let b = sample(img, x0 + 1.0, y0);
    let c = sample(img, x0, y0 + 1.0);
    let d = sample(img, x0 + 1.0, y0 + 1.0);
    let mut out = [0.0; 3];
    for channel in 0..3 {
        let top = a[channel] * (1.0 - fx) + b[channel] * fx;
        let bottom = c[channel] * (1.0 - fx) + d[channel] * fx;
        out[channel] = top * (1.0 - fy) + bottom * fy;
    }
    out
}

/// Refracts, frosts, tints and highlights the captured backdrop.
///
/// `dock` is the capsule in **backdrop pixel coordinates**; the returned pixmap is
/// exactly the capsule's ceil'd size so it can be blitted at an integer offset.
pub(crate) fn refract(
    backdrop: PixmapRef<'_>,
    dock: Rect,
    radius: f32,
    optics: &GlassOptics,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    let width = dock.width.ceil().max(1.0) as u32;
    let height = dock.height.ceil().max(1.0) as u32;
    let bezel = (optics.bezel_width * scale).max(1.0);
    let thickness = (optics.bezel_height * scale).max(0.0);
    let base = (optics.base_thickness * scale).max(0.0);
    let blur_radius = (optics.blur_radius * scale).round().max(0.0) as usize;

    // One shared blur for the whole region; the bezel then mixes back toward the
    // sharp refracted image instead of running a variable kernel per pixel.
    let blurred = blur::blur_opaque(backdrop, blur_radius)?;
    let blurred_ref = blurred.as_ref();
    let lut = Lut::new(256, bezel, thickness, base, optics.ior);
    let tint = theme.background_tint(BackgroundStyle::LiquidGlass, opacity);
    let tint_alpha = f32::from(tint.a) / 255.0;
    let saturation = optics.saturation;

    let mut out = Pixmap::new(width, height)?;
    let shading = specular::Shading {
        dock,
        radius,
        optics: *optics,
        scale,
        theme,
        opacity,
    };
    for oy in 0..height {
        for ox in 0..width {
            let px = dock.x + ox as f32 + 0.5;
            let py = dock.y + oy as f32 + 0.5;
            let distance = sdf::sdf(px, py, dock, radius);
            let aa = sdf::coverage(distance);
            if aa <= 0.0 {
                continue;
            }
            let inside = -distance;
            let mut color = if inside >= bezel {
                sample(blurred_ref, px, py)
            } else {
                let x = (inside / bezel).clamp(0.0, 1.0);
                let shift = lut.at(x);
                let (gx, gy) = sdf::gradient(px, py, dock, radius);
                // Convex profiles bend inward, so the sample stays inside the slab.
                let refracted = bilinear(backdrop, px - gx * shift, py - gy * shift);
                let frosted = sample(blurred_ref, px, py);
                let mix = profile::smoothstep(x);
                let mut blended = [0.0; 3];
                for channel in 0..3 {
                    blended[channel] = refracted[channel] * (1.0 - mix) + frosted[channel] * mix;
                }
                blended
            };

            let luma = 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
            for channel in &mut color {
                *channel = (luma + (*channel - luma) * saturation).clamp(0.0, 255.0);
            }
            let tint_rgb = [f32::from(tint.r), f32::from(tint.g), f32::from(tint.b)];
            for channel in 0..3 {
                color[channel] =
                    color[channel] * (1.0 - tint_alpha) + tint_rgb[channel] * tint_alpha;
            }

            if let Some(shade) = specular::shade(px, py, &shading) {
                let over = f32::from(shade.a) / 255.0;
                let shade_rgb = [f32::from(shade.r), f32::from(shade.g), f32::from(shade.b)];
                for channel in 0..3 {
                    color[channel] = color[channel] * (1.0 - over) + shade_rgb[channel] * over;
                }
            }

            let alpha = (aa * 255.0).round().clamp(0.0, 255.0) as u8;
            out.pixels_mut()[(oy * width + ox) as usize] = ColorU8::from_rgba(
                color[0].round().clamp(0.0, 255.0) as u8,
                color[1].round().clamp(0.0, 255.0) as u8,
                color[2].round().clamp(0.0, 255.0) as u8,
                alpha,
            )
            .premultiply();
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::PremultipliedColorU8;

    /// High-frequency checkerboard: displacement is only visible on detail.
    fn checkerboard(width: u32, height: u32) -> Pixmap {
        let mut pixmap = Pixmap::new(width, height).expect("pixmap");
        for y in 0..height {
            for x in 0..width {
                let on = ((x / 3) + (y / 3)) % 2 == 0;
                let value = if on { 235 } else { 20 };
                pixmap.pixels_mut()[(y * width + x) as usize] =
                    PremultipliedColorU8::from_rgba(value, value, value, 255).expect("color");
            }
        }
        pixmap
    }

    fn run(backdrop: &Pixmap, dock: Rect, optics: &GlassOptics) -> Pixmap {
        refract(
            backdrop.as_ref(),
            dock,
            20.0,
            optics,
            1.0,
            ResolvedTheme::Dark,
            0.78,
        )
        .expect("refracted")
    }

    #[test]
    fn flat_interior_matches_the_shared_blur() {
        let backdrop = checkerboard(240, 100);
        let dock = Rect::new(20.0, 20.0, 200.0, 60.0);
        let optics = GlassOptics::default();
        let out = run(&backdrop, dock, &optics);
        let blurred = blur::blur_opaque(backdrop.as_ref(), (optics.blur_radius).round() as usize)
            .expect("blurred");
        // Deep interior: no displacement, no specular, only blur + saturation + tint.
        // Compare against the same pipeline applied to the blurred sample.
        let px = dock.x + 100.0;
        let py = dock.y + 30.0;
        let src = sample(blurred.as_ref(), px, py);
        let got = out.pixel(100, 30).expect("interior");
        let luma = 0.2126 * src[0] + 0.7152 * src[1] + 0.0722 * src[2];
        let expected = (luma + (src[0] - luma) * optics.saturation).clamp(0.0, 255.0);
        assert!(
            (f32::from(got.red()) - expected).abs() < 42.0,
            "interior {} vs blurred-derived {expected}",
            got.red()
        );
        assert_eq!(got.alpha(), 255);
    }

    #[test]
    fn bezel_bends_the_backdrop() {
        let backdrop = checkerboard(240, 100);
        let dock = Rect::new(20.0, 20.0, 200.0, 60.0);
        let optics = GlassOptics::default();
        let refracted = run(&backdrop, dock, &optics);
        // Same optics with no standoff and no bezel height cannot displace.
        let flat_optics = GlassOptics {
            bezel_height: 0.0,
            base_thickness: 0.0,
            ..optics
        };
        let flat = run(&backdrop, dock, &flat_optics);
        let mut differences = 0;
        for y in 0..refracted.height() {
            for x in 0..refracted.width() {
                let a = refracted.pixel(x, y).expect("a");
                let b = flat.pixel(x, y).expect("b");
                if a.red() != b.red() {
                    differences += 1;
                }
            }
        }
        assert!(
            differences > 200,
            "bezel must bend detail, got {differences}"
        );
    }

    #[test]
    fn outside_the_capsule_stays_transparent_and_premultiplied() {
        let backdrop = checkerboard(240, 100);
        let dock = Rect::new(20.0, 20.0, 200.0, 60.0);
        let out = run(&backdrop, dock, &GlassOptics::default());
        assert_eq!(out.pixel(0, 0).expect("corner").alpha(), 0);
        for pixel in out.pixels() {
            assert!(pixel.red() <= pixel.alpha());
            assert!(pixel.green() <= pixel.alpha());
            assert!(pixel.blue() <= pixel.alpha());
        }
    }

    #[test]
    fn zero_bezel_height_still_produces_a_valid_slab() {
        let backdrop = checkerboard(120, 60);
        let dock = Rect::new(10.0, 10.0, 100.0, 40.0);
        let optics = GlassOptics {
            bezel_height: 0.0,
            base_thickness: 0.0,
            ..GlassOptics::default()
        };
        let out = run(&backdrop, dock, &optics);
        assert_eq!(out.pixel(50, 20).expect("center").alpha(), 255);
    }
}
