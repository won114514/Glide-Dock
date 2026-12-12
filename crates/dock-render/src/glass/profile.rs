//! Convex squircle bezel profile, its singularity-free normal, and Snell displacement.

/// Glass height at normalized distance `x` from the edge (`0` outer, `1` flat interior).
///
/// Apple's squircle rather than a circular arc: the flat-to-curve transition is
/// softer, so stretching the profile into a long capsule leaves no hard interior edge.
pub(crate) fn height(x: f32) -> f32 {
    let u = (1.0 - x).clamp(0.0, 1.0);
    (1.0 - u.powi(4)).max(0.0).powf(0.25)
}

/// Unnormalized surface normal `(outward_tilt, up)` for a bezel `bezel` px wide
/// and `thickness` px tall.
///
/// The analytic derivative is `(1-x)^3 / h(x)^3`, which divides by zero at the
/// outer edge where `h(0) == 0`. Multiplying through by `h(x)^3` clears the
/// denominator: at `x = 0` this is `(thickness, 0)` (pure grazing) and at `x = 1`
/// it is `(0, bezel)` (straight up), with no epsilon fudge anywhere in between.
///
/// The outward component is **positive**: a convex slab is higher in the middle,
/// so its right-hand edge faces up and to the right. Negating it would carve a bowl.
pub(crate) fn normal_raw(x: f32, bezel: f32, thickness: f32) -> (f32, f32) {
    let u = (1.0 - x).clamp(0.0, 1.0);
    let h_cubed = (1.0 - u.powi(4)).max(0.0).powf(0.75);
    (thickness * u * u * u, bezel * h_cubed)
}

/// Inward lateral displacement in pixels for a ray hitting the bezel at `x`.
///
/// `base` is the slab's standoff above the background. With `base == 0` the outer
/// edge has zero height and therefore zero displacement, which loses the edge
/// compression that reads as glass; a positive standoff restores it.
pub(crate) fn displacement(x: f32, bezel: f32, thickness: f32, base: f32, ior: f32) -> f32 {
    let (outward, up) = normal_raw(x, bezel, thickness);
    let len = (outward * outward + up * up).sqrt();
    if len <= 1e-6 {
        return 0.0;
    }
    // The 2D gradient is unit length, so `outward / len` is already sin(theta1).
    let sin1 = (outward / len).clamp(0.0, 1.0);
    let theta1 = sin1.asin();
    let theta2 = (sin1 / ior.max(1.0001)).clamp(0.0, 1.0).asin();
    (base + thickness * height(x)) * (theta1 - theta2).tan()
}

/// Displacement sampled by normalized distance from the edge.
///
/// The magnitude is symmetric around the bezel, so one 1D table serves every
/// edge and corner instead of re-deriving Snell per pixel.
pub(crate) struct Lut {
    entries: Vec<f32>,
}

impl Lut {
    pub(crate) fn new(resolution: usize, bezel: f32, thickness: f32, base: f32, ior: f32) -> Self {
        let n = resolution.max(2);
        let entries = (0..n)
            .map(|index| {
                let x = index as f32 / (n - 1) as f32;
                displacement(x, bezel, thickness, base, ior)
            })
            .collect();
        Self { entries }
    }

    pub(crate) fn at(&self, x: f32) -> f32 {
        let last = (self.entries.len() - 1) as f32;
        let position = (x.clamp(0.0, 1.0) * last).min(last);
        let low = position.floor() as usize;
        let high = (low + 1).min(self.entries.len() - 1);
        let fraction = position - low as f32;
        self.entries[low] * (1.0 - fraction) + self.entries[high] * fraction
    }
}

pub(crate) fn smoothstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_spans_zero_to_one() {
        assert_eq!(height(0.0), 0.0);
        assert!((height(1.0) - 1.0).abs() < 1e-6);
        assert!(height(0.5) > 0.5, "convex profile rises fast then flattens");
    }

    #[test]
    fn normal_has_no_singularity_at_either_end() {
        for x in [0.0, 1e-6, 0.25, 0.5, 0.999, 1.0] {
            let (outward, up) = normal_raw(x, 12.0, 9.0);
            assert!(outward.is_finite() && up.is_finite(), "x={x}");
            assert!(
                outward >= 0.0 && up >= 0.0,
                "convex normal must face outward/up"
            );
        }
        let (outward, up) = normal_raw(0.0, 12.0, 9.0);
        assert!(
            outward > 0.0 && up.abs() < 1e-6,
            "outer edge is pure grazing"
        );
        let (outward, up) = normal_raw(1.0, 12.0, 9.0);
        assert!(outward.abs() < 1e-6 && up > 0.0, "interior is straight up");
    }

    #[test]
    fn displacement_is_inward_and_finite_everywhere() {
        for index in 0..=256 {
            let x = index as f32 / 256.0;
            let d = displacement(x, 12.0, 9.0, 5.0, 1.5);
            assert!(d.is_finite() && d >= 0.0, "x={x} d={d}");
        }
    }

    #[test]
    fn standoff_gives_the_outer_edge_a_lens() {
        let without = displacement(0.0, 12.0, 9.0, 0.0, 1.5);
        let with = displacement(0.0, 12.0, 9.0, 5.0, 1.5);
        assert_eq!(without, 0.0);
        assert!(with > 1.0, "standoff must bend the outer edge, got {with}");
    }

    #[test]
    fn lut_interpolates_and_peaks_inside_the_bezel() {
        let lut = Lut::new(256, 12.0, 9.0, 5.0, 1.5);
        assert!(lut.at(0.0) > 0.0);
        assert!(lut.at(0.25) > 0.0);
        assert_eq!(lut.at(1.0), 0.0, "flat interior does not displace");
        let mid = lut.at(0.5);
        assert!(mid.is_finite() && mid >= 0.0);
    }

    #[test]
    fn smoothstep_is_monotonic_and_flat_at_the_ends() {
        assert_eq!(smoothstep(-1.0), 0.0);
        assert_eq!(smoothstep(0.0), 0.0);
        assert_eq!(smoothstep(1.0), 1.0);
        assert_eq!(smoothstep(2.0), 1.0);
        assert!(smoothstep(0.25) < smoothstep(0.75));
    }
}
