//! Liquid glass optics: edge refraction and a normal-driven specular rim.
//!
//! DWM's composition effect graph rejects displacement effects (`[NoComposition]`),
//! so the live backdrop cannot be warped through `HostBackdropBrush`. The dock
//! captures the pixels behind itself instead and refracts them here, in pure Rust,
//! so the tiny-skia and Direct2D backends blit an identical bitmap.

mod profile;
mod refract;
mod sdf;
mod specular;

use dock_core::Rect;
use dock_core::theme::ResolvedTheme;
use tiny_skia::{Pixmap, PixmapRef};

/// Optical parameters for the glass slab. All lengths are DIP and get multiplied
/// by the monitor scale at render time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassOptics {
    /// Width of the curved bezel band, in DIP.
    pub bezel_width: f32,
    /// Height of the curved bezel above the flat interior, in DIP.
    pub bezel_height: f32,
    /// Standoff of the slab above the background, in DIP. Without it the outer
    /// edge has zero height and therefore no lensing.
    pub base_thickness: f32,
    /// Refractive index of the slab (air is 1.0).
    pub ior: f32,
    /// Screen-space angle toward the light, in radians. Default is upper left.
    pub light_angle: f32,
    /// Specular exponent; higher tightens the highlight arc.
    pub shininess: f32,
    /// Blur radius applied to the flat interior, in DIP.
    pub blur_radius: f32,
    /// Saturation multiplier applied to the backdrop.
    pub saturation: f32,
}

impl Default for GlassOptics {
    fn default() -> Self {
        Self {
            bezel_width: 12.0,
            bezel_height: 9.0,
            base_thickness: 5.0,
            ior: 1.5,
            light_angle: -std::f32::consts::PI * 2.0 / 3.0,
            shininess: 6.0,
            blur_radius: 4.0,
            saturation: 1.28,
        }
    }
}

/// Refracts a captured backdrop into a capsule-sized bitmap.
///
/// `dock` is the capsule in **backdrop pixel coordinates**, so the caller must
/// capture a region padded around it. The result is the capsule's ceil'd size and
/// is meant to be blitted at an integer offset.
#[must_use]
pub fn refract_backdrop(
    backdrop: PixmapRef<'_>,
    dock: Rect,
    radius: f32,
    optics: &GlassOptics,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    refract::refract(backdrop, dock, radius, optics, scale, theme, opacity)
}

/// Transparent-only specular overlay for a capsule of `width` x `height`.
///
/// Doubles as the highlight for the `HostBackdropBrush` path and for every
/// degradation route, so those keep the angular rim even without refraction.
#[must_use]
pub fn specular_overlay(
    width: u32,
    height: u32,
    radius: f32,
    optics: &GlassOptics,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    specular::overlay(width, height, radius, optics, scale, theme, opacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::PremultipliedColorU8;

    #[test]
    fn defaults_are_finite_and_physically_sane() {
        let o = GlassOptics::default();
        assert!(o.bezel_width > 0.0 && o.bezel_height > 0.0);
        assert!(
            o.base_thickness > 0.0,
            "standoff is what lenses the outer edge"
        );
        assert!(o.ior > 1.0);
        assert!(o.shininess >= 1.0);
    }

    #[test]
    fn overlay_and_refraction_share_the_same_shading() {
        let width = 160;
        let height = 48;
        let radius = 20.0;
        let optics = GlassOptics::default();
        let overlay = specular_overlay(
            width,
            height,
            radius,
            &optics,
            1.0,
            ResolvedTheme::Dark,
            1.0,
        )
        .expect("overlay");
        // A uniform backdrop makes the refracted slab differ from the overlay only
        // by the backdrop colour, so the highlight's spatial pattern must still match.
        let mut backdrop = Pixmap::new(width + 40, height + 40).expect("backdrop");
        for pixel in backdrop.pixels_mut() {
            *pixel = PremultipliedColorU8::from_rgba(90, 110, 140, 255).expect("color");
        }
        let dock = Rect::new(20.0, 20.0, width as f32, height as f32);
        let refracted = refract_backdrop(
            backdrop.as_ref(),
            dock,
            radius,
            &optics,
            1.0,
            ResolvedTheme::Dark,
            1.0,
        )
        .expect("refracted");
        // The overlay is transparent-only while the refracted slab is opaque, so
        // their alphas mean different things. What must agree is *where* the
        // highlight lands: the brightest overlay pixel has to be the brightest
        // slab pixel, and the dimmest the dimmest.
        let mut peak = (0u32, 0u32);
        let mut trough = (0u32, 0u32);
        let mut best = 0u8;
        let mut worst = u8::MAX;
        let mut opaque = 0u32;
        for y in 0..height {
            for x in 0..width {
                if refracted.pixel(x, y).expect("refracted pixel").alpha() != 255 {
                    continue;
                }
                opaque += 1;
                let alpha = overlay.pixel(x, y).expect("overlay pixel").alpha();
                if alpha > best {
                    best = alpha;
                    peak = (x, y);
                }
                if alpha < worst {
                    worst = alpha;
                    trough = (x, y);
                }
            }
        }
        assert!(
            best > worst,
            "the highlight must vary across the capsule: best={best} worst={worst} opaque={opaque}"
        );
        let brightness = |p: (u32, u32)| {
            let px = refracted.pixel(p.0, p.1).expect("pixel");
            u32::from(px.red()) + u32::from(px.green()) + u32::from(px.blue())
        };
        assert!(
            brightness(peak) > brightness(trough) + 12,
            "overlay peak {peak:?} must beat trough {trough:?}: {} vs {}",
            brightness(peak),
            brightness(trough)
        );
    }
}
