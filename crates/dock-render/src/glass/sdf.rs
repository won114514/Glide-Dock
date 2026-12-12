//! Rounded-rectangle signed distance field and its outward unit gradient.

use dock_core::Rect;

fn parts(rect: Rect, radius: f32) -> (f32, f32, f32, f32, f32) {
    let r = radius.clamp(0.0, rect.width.min(rect.height) * 0.5);
    (
        rect.x + rect.width * 0.5,
        rect.y + rect.height * 0.5,
        (rect.width * 0.5 - r).max(0.0),
        (rect.height * 0.5 - r).max(0.0),
        r,
    )
}

/// Negative inside the shape, positive outside, zero on the boundary.
pub(crate) fn sdf(px: f32, py: f32, rect: Rect, radius: f32) -> f32 {
    let (cx, cy, hx, hy, r) = parts(rect, radius);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
}

/// Unit vector pointing away from the shape interior.
pub(crate) fn gradient(px: f32, py: f32, rect: Rect, radius: f32) -> (f32, f32) {
    let (cx, cy, hx, hy, _) = parts(rect, radius);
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
    // The exact centreline of a capsule is equidistant from both long edges;
    // the gradient is undefined there but never sampled inside the bezel.
    if len > 1e-6 {
        (gx / len, gy / len)
    } else {
        (0.0, -1.0)
    }
}

/// Anti-aliasing coverage of the shape at a pixel centre.
pub(crate) fn coverage(sdf: f32) -> f32 {
    (0.5 - sdf).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect::new(10.0, 20.0, 200.0, 60.0)
    }

    #[test]
    fn sign_matches_inside_and_outside() {
        let r = rect();
        assert!(sdf(110.0, 50.0, r, 20.0) < 0.0);
        assert!(sdf(5.0, 50.0, r, 20.0) > 0.0);
        assert!(sdf(10.0, 50.0, r, 20.0).abs() < 1e-3);
    }

    #[test]
    fn distance_to_straight_edge_is_exact() {
        let r = rect();
        // Left edge at x = 10, so a point 7px inside is 7px from the boundary.
        assert!((sdf(17.0, 50.0, r, 20.0) + 7.0).abs() < 1e-3);
    }

    #[test]
    fn gradient_points_outward_on_every_side() {
        let r = rect();
        let (gx, gy) = gradient(11.0, 50.0, r, 20.0);
        assert!(gx < -0.99 && gy.abs() < 1e-3, "left edge {gx} {gy}");
        let (gx, gy) = gradient(209.0, 50.0, r, 20.0);
        assert!(gx > 0.99 && gy.abs() < 1e-3, "right edge {gx} {gy}");
        let (gx, gy) = gradient(110.0, 21.0, r, 20.0);
        assert!(gy < -0.99 && gx.abs() < 1e-3, "top edge {gx} {gy}");
        let (gx, gy) = gradient(110.0, 79.0, r, 20.0);
        assert!(gy > 0.99 && gx.abs() < 1e-3, "bottom edge {gx} {gy}");
    }

    #[test]
    fn gradient_is_unit_length_in_the_corner_arc() {
        let r = rect();
        // Inside the top-left corner arc region.
        let (gx, gy) = gradient(14.0, 24.0, r, 20.0);
        let len = (gx * gx + gy * gy).sqrt();
        assert!((len - 1.0).abs() < 1e-3);
        assert!(gx < 0.0 && gy < 0.0);
    }

    #[test]
    fn capsule_centreline_degrades_without_nan() {
        let r = Rect::new(0.0, 0.0, 200.0, 60.0);
        let (gx, gy) = gradient(100.0, 30.0, r, 30.0);
        assert!(gx.is_finite() && gy.is_finite());
    }

    #[test]
    fn coverage_spans_one_pixel() {
        assert_eq!(coverage(-3.0), 1.0);
        assert_eq!(coverage(0.0), 0.5);
        assert_eq!(coverage(0.5), 0.0);
        assert_eq!(coverage(4.0), 0.0);
    }
}
