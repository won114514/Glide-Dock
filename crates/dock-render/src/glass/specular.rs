//! Normal-driven specular rim, inner shadow and silhouette hairline.

use dock_core::Rect;
use dock_core::theme::{Color as ThemeColor, ResolvedTheme};
use tiny_skia::{ColorU8, Pixmap};

use super::GlassOptics;
use super::profile;
use super::sdf;

/// Everything the per-pixel shading needs besides the sample position.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Shading {
    pub(crate) dock: Rect,
    pub(crate) radius: f32,
    pub(crate) optics: GlassOptics,
    pub(crate) scale: f32,
    pub(crate) theme: ResolvedTheme,
    pub(crate) opacity: f32,
}

/// Straight-alpha glass shading at a point, or `None` where the glass adds nothing.
///
/// The highlight is angular: it follows the angle between the bezel normal and a
/// fixed light, so it forms a bright arc on the lit side rather than the uniform
/// top-to-bottom wash a vertical gradient produces.
pub(crate) fn shade(px: f32, py: f32, ctx: &Shading) -> Option<ThemeColor> {
    let distance = sdf::sdf(px, py, ctx.dock, ctx.radius);
    let aa = sdf::coverage(distance);
    if aa <= 0.0 {
        return None;
    }
    let optics = &ctx.optics;
    let bezel = (optics.bezel_width * ctx.scale).max(1.0);
    let thickness = (optics.bezel_height * ctx.scale).max(0.0);
    let inside = -distance;
    let x = (inside / bezel).clamp(0.0, 1.0);
    let (outward, up) = profile::normal_raw(x, bezel, thickness);
    let len = (outward * outward + up * up).sqrt().max(1e-6);
    let (gx, gy) = sdf::gradient(px, py, ctx.dock, ctx.radius);
    let nx = outward * gx / len;
    let ny = outward * gy / len;
    let nz = up / len;

    let (lx, ly) = (optics.light_angle.cos(), optics.light_angle.sin());
    // Half vector between the light and the viewer at (0, 0, 1).
    let ndoth = (nx * lx + ny * ly + nz) * std::f32::consts::FRAC_1_SQRT_2;
    let spec = ndoth.max(0.0).powf(optics.shininess.max(1.0));
    let fresnel = (1.0 - nz).clamp(0.0, 1.0).powi(3);
    let facing = nx * lx + ny * ly;

    let (hi_strength, sh_strength, hair_strength) = match ctx.theme {
        ResolvedTheme::Dark => (205.0, 74.0, 44.0),
        ResolvedTheme::Light => (238.0, 52.0, 62.0),
    };
    let highlight = spec * (0.30 + 0.70 * fresnel) * hi_strength;
    let hairline = (1.0 - (inside / ctx.scale.max(0.5)).clamp(0.0, 1.0)).max(0.0) * hair_strength;
    let shadow = (-facing).max(0.0) * fresnel * sh_strength;

    let light_alpha = highlight.max(hairline) * ctx.opacity * aa;
    let shadow_alpha = shadow * ctx.opacity * aa;
    if light_alpha >= shadow_alpha {
        (light_alpha > 0.5).then(|| ThemeColor::rgba(255, 255, 255, alpha_u8(light_alpha)))
    } else {
        (shadow_alpha > 0.5).then(|| {
            let (r, g, b) = match ctx.theme {
                ResolvedTheme::Dark => (10, 14, 28),
                ResolvedTheme::Light => (15, 23, 42),
            };
            ThemeColor::rgba(r, g, b, alpha_u8(shadow_alpha))
        })
    }
}

fn alpha_u8(alpha: f32) -> u8 {
    alpha.round().clamp(0.0, 255.0) as u8
}

/// Transparent-only overlay, sized `width` x `height` with the capsule at the origin.
///
/// Used both on top of a refracted backdrop and, on its own, over the
/// `HostBackdropBrush` path when refraction is unavailable.
pub(crate) fn overlay(
    width: u32,
    height: u32,
    radius: f32,
    optics: &GlassOptics,
    scale: f32,
    theme: ResolvedTheme,
    opacity: f32,
) -> Option<Pixmap> {
    if width == 0 || height == 0 || opacity <= 0.001 {
        return None;
    }
    let ctx = Shading {
        dock: Rect::new(0.0, 0.0, width as f32, height as f32),
        radius,
        optics: *optics,
        scale,
        theme,
        opacity,
    };
    let mut out = Pixmap::new(width, height)?;
    for oy in 0..height {
        for ox in 0..width {
            let Some(color) = shade(ox as f32 + 0.5, oy as f32 + 0.5, &ctx) else {
                continue;
            };
            // `PremultipliedColorU8::from_rgba` rejects rgb > alpha instead of
            // premultiplying, so a white highlight at low alpha must be scaled first.
            out.pixels_mut()[(oy * width + ox) as usize] =
                ColorU8::from_rgba(color.r, color.g, color.b, color.a).premultiply();
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(px: f32, py: f32, dock: Rect) -> u8 {
        let ctx = Shading {
            dock,
            radius: 20.0,
            optics: GlassOptics::default(),
            scale: 1.0,
            theme: ResolvedTheme::Dark,
            opacity: 1.0,
        };
        shade(px, py, &ctx).map_or(0, |c| c.a)
    }

    #[test]
    fn highlight_is_brighter_on_the_lit_side() {
        let dock = Rect::new(0.0, 0.0, 240.0, 64.0);
        // Light comes from the upper left, so the top-left bezel is lit and the
        // bottom-right bezel is not.
        let lit = alpha_at(8.0, 8.0, dock);
        let unlit = alpha_at(232.0, 56.0, dock);
        assert!(lit > unlit + 20, "lit {lit} should beat unlit {unlit}");
    }

    #[test]
    fn highlight_is_not_a_vertical_wash() {
        let dock = Rect::new(0.0, 0.0, 240.0, 64.0);
        // Same height, opposite horizontal sides: a vertical gradient cannot
        // tell these apart, an angular highlight must.
        let left = alpha_at(6.0, 32.0, dock);
        let right = alpha_at(234.0, 32.0, dock);
        assert_ne!(left, right, "left {left} right {right}");
    }

    #[test]
    fn flat_interior_adds_almost_no_highlight() {
        let dock = Rect::new(0.0, 0.0, 240.0, 64.0);
        assert!(alpha_at(120.0, 32.0, dock) < 12);
    }

    #[test]
    fn overlay_is_premultiplied_and_transparent_outside() {
        let pixmap = overlay(
            120,
            48,
            20.0,
            &GlassOptics::default(),
            1.0,
            ResolvedTheme::Dark,
            1.0,
        )
        .expect("overlay");
        for pixel in pixmap.pixels() {
            assert!(pixel.red() <= pixel.alpha());
            assert!(pixel.green() <= pixel.alpha());
            assert!(pixel.blue() <= pixel.alpha());
        }
        assert_eq!(pixmap.pixel(0, 0).expect("corner").alpha(), 0);
        assert!(
            pixmap.pixels().iter().any(|p| p.alpha() > 0),
            "the rim must actually paint something"
        );
    }

    #[test]
    fn zero_opacity_produces_no_overlay() {
        assert!(
            overlay(
                120,
                48,
                20.0,
                &GlassOptics::default(),
                1.0,
                ResolvedTheme::Dark,
                0.0
            )
            .is_none()
        );
    }
}
