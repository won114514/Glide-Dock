//! Magnification parameters.

/// Enter time constant from the Apple-style specification, in seconds.
pub const CLASSIC_ENTER_TAU_S: f32 = 0.030;
/// Exit time constant from the Apple-style specification, in seconds.
pub const CLASSIC_EXIT_TAU_S: f32 = 0.045;
/// Shared lateral focus smoothing time constant, in seconds.
pub const CLASSIC_FOCUS_TAU_S: f32 = 0.012;

/// Runtime settings for one frame of the magnification field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MagnificationSettings {
    /// Master switch.
    pub enabled: bool,
    /// Peak scale at the anchor centre.
    pub max_scale: f32,
    /// Influence radius in DIP.
    pub radius: f32,
    /// Time constant while growing, in seconds.
    pub enter_tau: f32,
    /// Time constant while shrinking, in seconds.
    pub exit_tau: f32,
    /// Time constant for following pointer motion laterally, in seconds.
    pub focus_tau: f32,
}

impl MagnificationSettings {
    /// Classic Apple-style settings at default response speed (`1.0`).
    #[must_use]
    pub fn classic(max_scale: f32, radius: f32) -> Self {
        Self::classic_scaled(max_scale, radius, 1.0)
    }

    /// Classic Apple-style settings scaled by `time_scale` (`hover_ms / 180 ms`).
    #[must_use]
    pub fn classic_scaled(max_scale: f32, radius: f32, time_scale: f32) -> Self {
        let scale = if time_scale.is_finite() && time_scale > 0.0 {
            time_scale
        } else {
            1.0
        };
        Self {
            enabled: true,
            max_scale,
            radius,
            enter_tau: CLASSIC_ENTER_TAU_S * scale,
            exit_tau: CLASSIC_EXIT_TAU_S * scale,
            focus_tau: CLASSIC_FOCUS_TAU_S * scale,
        }
    }

    /// Neutral settings: every icon returns to 1.0 immediately.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            max_scale: 1.0,
            radius: 0.0,
            enter_tau: CLASSIC_ENTER_TAU_S,
            exit_tau: CLASSIC_EXIT_TAU_S,
            focus_tau: CLASSIC_FOCUS_TAU_S,
        }
    }
}

impl Default for MagnificationSettings {
    fn default() -> Self {
        Self::classic(1.65, 165.0)
    }
}
