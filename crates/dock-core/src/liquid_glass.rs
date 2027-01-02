//! Rounded geometry shared by the native Dock, highlights, and settings controls.

use crate::Rect;

/// Nominal width of the rounded, refracting edge in device-independent pixels.
pub const BEZEL_WIDTH_DIP: f32 = 18.0;

/// Maximum fraction of the shorter dock edge occupied by one side of the bezel,
/// guaranteeing a clear center even on compact docks.
pub const MAX_BEZEL_FRACTION: f32 = 0.32;

const BEZEL_HEIGHT_DIP: f32 = 8.775;
const LENS_ELEVATION_DIP: f32 = 31.0;
const IOR: f32 = 1.50;
const PROFILE_EXPONENT: f32 = 2.2;

/// Effective bezel width in physical pixels, clamped to keep the center clear
/// on shorter docks.
#[inline]
#[must_use]
pub fn effective_bezel_px(width_px: f32, height_px: f32, scale: f32) -> f32 {
    let nominal = BEZEL_WIDTH_DIP * scale.clamp(0.5, 4.0);
    let max_bezel = width_px.min(height_px).max(0.0) * MAX_BEZEL_FRACTION;
    nominal.min(max_bezel)
}

/// Quintic `C²` smoothstep mapping `0..=1` onto `0..=1` with zero first and
/// second derivatives at both endpoints.
#[inline]
#[must_use]
pub fn smootherstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// Inward displacement in physical pixels at a normalized edge depth (`0.0`
/// outer edge, `1.0` flat center).
///
/// The profile is strictly non-folding: `s(d) = d + displacement(d / bezel)`
/// increases monotonically across the entire bezel so background text never
/// flips back on itself.
#[must_use]
pub fn edge_displacement(depth: f32, scale: f32) -> f32 {
    let t = depth.clamp(0.0, 1.0);
    let u = (1.0 - t).clamp(0.0, 1.0);
    let h = 1.0 - u.powf(PROFILE_EXPONENT);
    let slope = if u > 0.0 {
        (PROFILE_EXPONENT * BEZEL_HEIGHT_DIP / BEZEL_WIDTH_DIP) * u.powf(PROFILE_EXPONENT - 1.0)
    } else {
        0.0
    };
    let theta1 = slope.atan();
    let sin1 = theta1.sin();
    let theta2 = (sin1 / IOR).clamp(0.0, 1.0).asin();
    scale * (LENS_ELEVATION_DIP + BEZEL_HEIGHT_DIP * h) * (theta1 - theta2).tan()
}

/// Inward displacement in physical pixels scaled proportionally when a compact
/// dock clamps `bezel_px` below `BEZEL_WIDTH_DIP * scale`.
#[must_use]
pub fn edge_displacement_for_bezel(depth_norm: f32, bezel_px: f32, scale: f32) -> f32 {
    let nominal = (BEZEL_WIDTH_DIP * scale.clamp(0.5, 4.0)).max(1e-4);
    let ratio = (bezel_px / nominal).clamp(0.0, 1.0);
    edge_displacement(depth_norm, scale) * ratio
}

#[inline]
fn rect_parts(rect: Rect, radius: f32) -> (f32, f32, f32, f32, f32) {
    let r = radius.clamp(0.0, rect.width.min(rect.height) * 0.5);
    (
        rect.x + rect.width * 0.5,
        rect.y + rect.height * 0.5,
        (rect.width * 0.5 - r).max(0.0),
        (rect.height * 0.5 - r).max(0.0),
        r,
    )
}

/// Rounded-rectangle signed distance field (negative inside, positive outside).
#[inline]
#[must_use]
pub fn rounded_rect_sdf(px: f32, py: f32, rect: Rect, radius: f32) -> f32 {
    let (cx, cy, hx, hy, r) = rect_parts(rect, radius);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
}

/// Outward unit gradient of the rounded-rectangle SDF.
#[inline]
#[must_use]
pub fn rounded_rect_gradient(px: f32, py: f32, rect: Rect, radius: f32) -> (f32, f32) {
    let (cx, cy, hx, hy, _) = rect_parts(rect, radius);
    let dx = px - cx;
    let dy = py - cy;
    let qx = dx.abs() - hx;
    let qy = dy.abs() - hy;
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    let (gx, gy) = if ax > 0.0 || ay > 0.0 {
        let len = (ax * ax + ay * ay).sqrt().max(1e-6);
        (dx.signum() * ax / len, dy.signum() * ay / len)
    } else if qx >= qy {
        (dx.signum(), 0.0)
    } else {
        (0.0, dy.signum())
    };
    let len = (gx * gx + gy * gy).sqrt();
    if len > 1e-6 {
        (gx / len, gy / len)
    } else {
        (0.0, -1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezel_profile_is_monotonic_non_folding_and_scales_with_dpi() {
        let outer = edge_displacement(0.0, 1.0);
        assert!((9.8..10.1).contains(&outer), "outer={outer}");
        assert_eq!(edge_displacement(1.0, 1.0), 0.0);
        let mut previous = f32::MAX;
        for step in 0..=160 {
            let t = step as f32 / 160.0;
            let shift = edge_displacement(t, 1.0);
            assert!(
                shift >= 0.0 && shift <= previous + 1e-5,
                "t={t}: {shift} > {previous}"
            );
            assert_eq!(edge_displacement(t, 2.0), 2.0 * shift);
            previous = shift;
        }
        // Adjacent 1-DIP sampling coordinates must advance monotonically with
        // bounded magnification (>= 0.30, avoiding the old 0.062 16x stall).
        for d in 0..(BEZEL_WIDTH_DIP as i32) {
            let s0 = d as f32 + edge_displacement(d as f32 / BEZEL_WIDTH_DIP, 1.0);
            let s1 = (d + 1) as f32 + edge_displacement((d + 1) as f32 / BEZEL_WIDTH_DIP, 1.0);
            let step = s1 - s0;
            assert!(
                (0.30..=1.0).contains(&step),
                "d={d}: s0={s0} s1={s1} step={step}"
            );
        }
    }

    #[test]
    fn effective_bezel_clamps_compact_docks_and_scales_normally() {
        assert_eq!(effective_bezel_px(800.0, 76.0, 1.0), BEZEL_WIDTH_DIP);
        assert_eq!(
            effective_bezel_px(800.0 * 1.25, 76.0 * 1.25, 1.25),
            BEZEL_WIDTH_DIP * 1.25
        );
        assert!((effective_bezel_px(400.0, 30.0, 1.0) - 9.6).abs() < 1e-4);
        assert!((effective_bezel_px(10.0, 10.0, 2.0) - 3.2).abs() < 1e-4);
    }

    #[test]
    fn rounded_rect_sdf_and_gradient_match_edges_corners_and_center() {
        let rect = Rect::new(0.0, 0.0, 200.0, 60.0);
        assert!(rounded_rect_sdf(100.0, 30.0, rect, 20.0) < 0.0);
        assert!(rounded_rect_sdf(1.0, 1.0, rect, 20.0) > 0.0);
        assert!((rounded_rect_sdf(0.0, 30.0, rect, 20.0)).abs() < 1e-3);
        let (gx, gy) = rounded_rect_gradient(100.0, 1.0, rect, 20.0);
        assert!(gy < -0.99 && gx.abs() < 1e-3);
        let (cgx, cgy) = rounded_rect_gradient(6.0, 6.0, rect, 20.0);
        assert!(cgx < -0.6 && cgy < -0.6);
        assert!(((cgx * cgx + cgy * cgy).sqrt() - 1.0).abs() < 1e-4);
    }
}
