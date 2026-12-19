//! Damped spring animation.
//!
//! Every animated scalar (icon scale, tooltip opacity, menu highlight) is a
//! spring. Springs integrate with a fixed 1/240 s substep and are considered
//! settled once they are visually indistinguishable from their target; at that
//! point the application stops all timers.

/// Default integration substep (seconds).
const SUBSTEP: f32 = 1.0 / 240.0;
/// Longest frame delta we integrate in one go. Bigger deltas (sleep, drag) are
/// clamped so the dock never jumps.
pub const MAX_FRAME_DT: f32 = 0.034;
/// Position tolerance for "settled".
const POSITION_EPSILON: f32 = 0.001;
/// Velocity tolerance for "settled".
const VELOCITY_EPSILON: f32 = 0.01;

/// Outcome of advancing a spring by one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepOutcome {
    /// `true` when the spring value moved during this step (including snapping to target).
    pub changed: bool,
    /// `true` while the spring still needs subsequent animation frames.
    pub active: bool,
}

/// A one dimensional damped spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    /// Current value.
    pub value: f32,
    /// Spring target.
    pub target: f32,
    /// Current velocity.
    pub velocity: f32,
}

impl Spring {
    /// Creates a spring at rest on `value`.
    #[must_use]
    pub const fn new(value: f32) -> Self {
        Self {
            value,
            target: value,
            velocity: 0.0,
        }
    }

    /// Sets a new target. No-op when the target is unchanged.
    pub fn set_target(&mut self, target: f32) {
        if (self.target - target).abs() > f32::EPSILON {
            self.target = target;
        }
    }

    /// Snaps to the target and stops.
    pub fn settle(&mut self) {
        self.value = self.target;
        self.velocity = 0.0;
    }

    /// Returns `true` when the spring is visually at rest.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < POSITION_EPSILON
            && self.velocity.abs() < VELOCITY_EPSILON
    }

    /// Advances the spring by `dt` seconds.
    ///
    /// `stiffness` is the spring constant `k`, `damping` the damping ratio
    /// `zeta`. Returns `true` while the spring still needs frames.
    pub fn step(&mut self, dt: f32, stiffness: f32, damping: f32) -> bool {
        self.step_outcome(dt, stiffness, damping).active
    }

    /// Advances the spring by `dt` seconds and reports both whether the value
    /// changed (including the final settle snap) and whether more frames are needed.
    pub fn step_outcome(&mut self, dt: f32, stiffness: f32, damping: f32) -> StepOutcome {
        if self.value == self.target && self.velocity == 0.0 {
            return StepOutcome {
                changed: false,
                active: false,
            };
        }
        let prev = self.value;
        let dt = dt.clamp(0.0, MAX_FRAME_DT);
        let stiffness = stiffness.max(1.0);
        let damping = damping.clamp(0.05, 2.0);
        let omega = stiffness.sqrt();
        let drag = 2.0 * damping * omega;

        let mut remaining = dt;
        while remaining > 0.0 {
            let h = remaining.min(SUBSTEP);
            let acceleration = -stiffness * (self.value - self.target) - drag * self.velocity;
            self.velocity += acceleration * h;
            self.value += self.velocity * h;
            remaining -= h;
        }

        if !self.value.is_finite() || !self.velocity.is_finite() || self.is_settled() {
            self.settle();
        }
        let active = !self.is_settled();
        StepOutcome {
            changed: self.value != prev,
            active,
        }
    }
}

/// A single named spring used for fades and other scalar effects.
#[derive(Debug, Clone, Copy)]
pub struct ScalarSpring {
    /// Underlying spring.
    pub spring: Spring,
    /// Stiffness used when stepping.
    pub stiffness: f32,
    /// Damping ratio used when stepping.
    pub damping: f32,
}

impl ScalarSpring {
    /// Creates a spring at rest on `value`.
    #[must_use]
    pub fn new(value: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            spring: Spring::new(value),
            stiffness,
            damping,
        }
    }

    /// Current value.
    #[must_use]
    pub fn value(&self) -> f32 {
        self.spring.value
    }

    /// Sets the target.
    pub fn set_target(&mut self, target: f32) {
        self.spring.set_target(target);
    }

    /// Advances the spring.
    pub fn step(&mut self, dt: f32) -> bool {
        self.spring.step(dt, self.stiffness, self.damping)
    }

    /// Advances the spring and reports whether the value changed and whether it remains active.
    pub fn step_outcome(&mut self, dt: f32) -> StepOutcome {
        self.spring.step_outcome(dt, self.stiffness, self.damping)
    }

    /// Returns `true` when at rest.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.spring.is_settled()
    }

    /// Snaps to target.
    pub fn settle(&mut self) {
        self.spring.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_overshoots_slightly() {
        let mut spring = Spring::new(1.0);
        spring.set_target(1.35);
        let mut peak = 1.0f32;
        let mut frames = 0;
        for _ in 0..400 {
            spring.step(1.0 / 60.0, 560.0, 0.72);
            peak = peak.max(spring.value);
            frames += 1;
            if spring.is_settled() {
                break;
            }
        }
        assert!(frames < 90, "settled after {frames} frames");
        assert!((spring.value - 1.35).abs() < 0.01);
        assert!(peak > 1.35, "expected a little overshoot, peak={peak}");
        assert!(peak < 1.5, "overshoot too large, peak={peak}");
    }

    #[test]
    fn spring_handles_large_dt_without_nan() {
        let mut spring = Spring::new(0.0);
        spring.set_target(1.0);
        spring.step(1.0, 560.0, 0.72);
        assert!(spring.value.is_finite());
        assert!(spring.velocity.is_finite());
    }

    #[test]
    fn scalar_spring_settles() {
        let mut spring = ScalarSpring::new(0.0, 460.0, 0.82);
        spring.set_target(1.0);
        for _ in 0..120 {
            if !spring.step(1.0 / 60.0) {
                break;
            }
        }
        assert!(spring.is_settled());
        assert!((spring.value() - 1.0).abs() < 0.01);
    }

    #[test]
    fn step_outcome_fast_path_and_settle_frame() {
        let mut spring = Spring::new(1.0);
        let idle = spring.step_outcome(1.0 / 60.0, 560.0, 0.72);
        assert_eq!(
            idle,
            StepOutcome {
                changed: false,
                active: false
            }
        );

        spring.set_target(1.0005);
        let settle = spring.step_outcome(1.0 / 60.0, 560.0, 0.72);
        assert!(settle.changed);
        assert!(!settle.active);
        assert_eq!(spring.value, spring.target);
        assert_eq!(spring.velocity, 0.0);

        let after = spring.step_outcome(1.0 / 60.0, 560.0, 0.72);
        assert_eq!(
            after,
            StepOutcome {
                changed: false,
                active: false
            }
        );
    }
}
