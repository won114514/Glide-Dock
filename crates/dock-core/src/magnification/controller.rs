//! Whole-dock continuous magnification controller.

use crate::layout::{DockGeometry, Metrics};
#[cfg(test)]
use crate::magnification::anchors::MagnificationAnchors;
use crate::magnification::influence::weight;
use crate::magnification::settings::MagnificationSettings;

const PROGRESS_SETTLE_EPS: f32 = 1e-4;
const FOCUS_SETTLE_EPS: f32 = 0.01;

#[derive(Debug, Clone, Default, PartialEq)]
struct CoordinateMapKey {
    item_count: usize,
    content_left_bits: u32,
    content_right_bits: u32,
    icon_bits: u32,
    max_stretch_bits: u32,
    max_scale_bits: u32,
    radius_bits: u32,
    geometry_checksum: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct CoordinateMapCache {
    key: Option<CoordinateMapKey>,
    visual_knots: Vec<f32>,
    anchor_knots: Vec<f32>,
    extras: Vec<f32>,
}

impl CoordinateMapCache {
    fn ensure_built(
        &mut self,
        geometry: &DockGeometry,
        metrics: &Metrics,
        settings: &MagnificationSettings,
    ) {
        let anchors = geometry.slot_centers_slice();
        if anchors.is_empty() {
            self.key = None;
            self.visual_knots.clear();
            self.anchor_knots.clear();
            return;
        }
        let max_stretch = geometry.max_stretch_width(metrics);
        let mut checksum = 0x9e37_79b9_7f4a_7c15_u64;
        for (&a, &w) in anchors.iter().zip(&geometry.slot_widths) {
            checksum = checksum.rotate_left(7) ^ u64::from(a.to_bits());
            checksum = checksum.rotate_left(7) ^ u64::from(w.to_bits());
        }
        let key = CoordinateMapKey {
            item_count: anchors.len(),
            content_left_bits: geometry.content_base.left().to_bits(),
            content_right_bits: geometry.content_base.right().to_bits(),
            icon_bits: geometry.icon.to_bits(),
            max_stretch_bits: max_stretch.to_bits(),
            max_scale_bits: settings.max_scale.to_bits(),
            radius_bits: settings.radius.to_bits(),
            geometry_checksum: checksum,
        };
        if self.key.as_ref() == Some(&key) {
            return;
        }
        let n = anchors.len();
        self.visual_knots.clear();
        self.anchor_knots.clear();
        self.visual_knots.reserve(n + 2);
        self.anchor_knots.reserve(n + 2);
        self.extras.resize(n, 0.0);

        let extra_at = |probe: f32, extras: &mut [f32]| -> f32 {
            let mut sum = 0.0f32;
            for (i, &anchor) in anchors.iter().enumerate() {
                let base = geometry.slot_widths[i];
                let e = if base < geometry.icon {
                    0.0
                } else {
                    base * (settings.max_scale - 1.0)
                        * weight((probe - anchor).abs(), settings.radius)
                };
                extras[i] = e;
                sum += e;
            }
            sum
        };

        let left_raw = extra_at(anchors[0], &mut self.extras);
        let left_applied = left_raw.min(max_stretch);
        let content_left = geometry.content_base.left();
        let content_right = geometry.content_base.right();
        self.visual_knots.push(content_left - left_applied * 0.5);
        self.anchor_knots.push(content_left);

        for (i, &anchor) in anchors.iter().enumerate() {
            let raw_total = extra_at(anchor, &mut self.extras);
            let frac = if raw_total > 0.0 {
                (max_stretch / raw_total).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let before: f32 = self.extras[..i].iter().sum();
            let after: f32 = self.extras[i + 1..].iter().sum();
            let visual = anchor + (before - after) * frac * 0.5;
            self.visual_knots.push(visual);
            self.anchor_knots.push(anchor);
        }

        let right_raw = extra_at(anchors[n - 1], &mut self.extras);
        let right_applied = right_raw.min(max_stretch);
        self.visual_knots.push(content_right + right_applied * 0.5);
        self.anchor_knots.push(content_right);

        for i in 1..self.visual_knots.len() {
            if self.visual_knots[i] <= self.visual_knots[i - 1] {
                self.visual_knots[i] = self.visual_knots[i - 1] + 1e-3;
            }
        }
        self.key = Some(key);
    }

    fn map_cursor(&self, cursor_x: f32) -> f32 {
        let len = self.visual_knots.len();
        if len == 0 {
            return cursor_x;
        }
        let first_v = self.visual_knots[0];
        if cursor_x <= first_v {
            return self.anchor_knots[0] + (cursor_x - first_v);
        }
        let last = len - 1;
        let last_v = self.visual_knots[last];
        if cursor_x >= last_v {
            return self.anchor_knots[last] + (cursor_x - last_v);
        }
        let idx = self.visual_knots.partition_point(|&v| v < cursor_x);
        let v0 = self.visual_knots[idx - 1];
        let v1 = self.visual_knots[idx];
        let a0 = self.anchor_knots[idx - 1];
        let a1 = self.anchor_knots[idx];
        let t = ((cursor_x - v0) / (v1 - v0).max(1e-3)).clamp(0.0, 1.0);
        a0 + t * (a1 - a0)
    }
}

/// Owns the shared focus, overall progress, and current scale of every icon.
///
/// There is exactly one controller and one pointer sample per frame. Icons do
/// not have independent hover animations, timers, or mouse listeners.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MagnificationController {
    current: Vec<f32>,
    focus_x: Option<f32>,
    progress: f32,
    active: bool,
    last_changed: bool,
    coord_map: CoordinateMapCache,
}

impl MagnificationController {
    /// Creates a neutral controller.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets every icon to 1.0 immediately.
    pub fn reset(&mut self) {
        self.last_changed = self.current.iter().any(|&scale| scale != 1.0);
        self.current.fill(1.0);
        self.focus_x = None;
        self.progress = 0.0;
        self.active = false;
    }

    /// Ensures the state has one scale per anchor.
    fn sync(&mut self, count: usize) {
        if self.current.len() < count {
            self.current.resize(count, 1.0);
        } else if self.current.len() > count {
            self.current.truncate(count);
        }
    }

    /// Advances the field by `dt` seconds and returns the current scales.
    ///
    /// `cursor_x` is `None` when the pointer is outside the dock interaction
    /// band; overall progress then decays toward 0 with the exit time constant
    /// instead of snapping.
    #[cfg(test)]
    pub fn update(
        &mut self,
        dt: f32,
        cursor_x: Option<f32>,
        anchors: &MagnificationAnchors,
        settings: &MagnificationSettings,
    ) -> &[f32] {
        self.update_slice(dt, cursor_x, anchors.as_slice(), settings)
    }

    /// Advances the field using static dock geometry with edge compensation so
    /// the cursor naturally tracks outward-shifted first and last icons.
    pub fn update_for_geometry(
        &mut self,
        dt: f32,
        cursor_x: Option<f32>,
        geometry: &DockGeometry,
        metrics: &Metrics,
        settings: &MagnificationSettings,
    ) -> &[f32] {
        self.update_inner(
            dt,
            cursor_x,
            geometry.slot_centers_slice(),
            Some((geometry, metrics)),
            settings,
        )
    }

    /// Advances the field by `dt` seconds against a slice of fixed centres.
    pub fn update_slice(
        &mut self,
        dt: f32,
        cursor_x: Option<f32>,
        anchors: &[f32],
        settings: &MagnificationSettings,
    ) -> &[f32] {
        self.update_inner(dt, cursor_x, anchors, None, settings)
    }

    fn update_inner(
        &mut self,
        dt: f32,
        cursor_x: Option<f32>,
        anchors: &[f32],
        stretch_ctx: Option<(&DockGeometry, &Metrics)>,
        settings: &MagnificationSettings,
    ) -> &[f32] {
        self.sync(anchors.len());
        if !settings.enabled
            || settings.max_scale <= 1.0
            || settings.radius <= 0.0
            || anchors.is_empty()
        {
            self.reset();
            return &self.current;
        }
        let cursor_x = cursor_x.filter(|x| x.is_finite());
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.05)
        } else {
            0.0
        };
        let alpha_for = |tau: f32| {
            if dt > 0.0 && tau.is_finite() && tau > 0.0 {
                (1.0 - (-dt / tau).exp()).clamp(0.0, 1.0)
            } else {
                0.0
            }
        };

        let mapped_x = cursor_x.map(|x| {
            if let Some((geometry, metrics)) = stretch_ctx {
                self.coord_map.ensure_built(geometry, metrics, settings);
                self.coord_map.map_cursor(x)
            } else {
                x
            }
        });

        let mut active = false;
        if let Some(target_focus) = mapped_x {
            let enter_alpha = alpha_for(settings.enter_tau);
            let focus_alpha = alpha_for(settings.focus_tau);
            let entering_from_rest = self.progress <= PROGRESS_SETTLE_EPS || self.focus_x.is_none();
            if entering_from_rest {
                self.focus_x = Some(target_focus);
            } else if let Some(prev_focus) = self.focus_x {
                let next_focus = prev_focus + focus_alpha * (target_focus - prev_focus);
                if (target_focus - next_focus).abs() <= FOCUS_SETTLE_EPS {
                    self.focus_x = Some(target_focus);
                } else {
                    self.focus_x = Some(next_focus);
                    active = true;
                }
            }
            let next_progress = self.progress + enter_alpha * (1.0 - self.progress);
            if (1.0 - next_progress).abs() <= PROGRESS_SETTLE_EPS {
                self.progress = 1.0;
            } else {
                self.progress = next_progress;
                active = true;
            }
        } else if self.progress > 0.0 {
            let exit_alpha = alpha_for(settings.exit_tau);
            let next_progress = self.progress * (1.0 - exit_alpha);
            if next_progress <= PROGRESS_SETTLE_EPS {
                self.progress = 0.0;
                self.focus_x = None;
            } else {
                self.progress = next_progress;
                active = true;
            }
        } else {
            self.focus_x = None;
        }

        let mut changed = false;
        let focus = self.focus_x.filter(|_| self.progress > 0.0);
        let gain = (settings.max_scale - 1.0) * self.progress;
        for (i, (scale, &anchor)) in self.current.iter_mut().zip(anchors).enumerate() {
            let prev = *scale;
            let is_separator = stretch_ctx.is_some_and(|(geometry, _)| geometry.is_separator(i));
            let next = if is_separator {
                1.0
            } else if let Some(fx) = focus {
                1.0 + gain * weight((fx - anchor).abs(), settings.radius)
            } else {
                1.0
            };
            *scale = next;
            if *scale != prev {
                changed = true;
            }
        }
        self.active = active;
        self.last_changed = changed;
        &self.current
    }

    /// Current scales.
    #[must_use]
    pub fn scales(&self) -> &[f32] {
        &self.current
    }

    /// Current shared focus X in rest-anchor space, if active.
    #[cfg(test)]
    #[must_use]
    pub fn focus_x(&self) -> Option<f32> {
        self.focus_x
    }

    /// Current overall enter/exit progress in `0..=1`.
    #[cfg(test)]
    #[must_use]
    pub fn progress(&self) -> f32 {
        self.progress
    }

    /// Whether the field still needs animation frames.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Whether the most recent update or `reset` modified any scale.
    #[must_use]
    pub fn last_changed(&self) -> bool {
        self.last_changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{DockGeometry, Metrics};
    use crate::models::{Appearance, Behavior, MotionConfig};

    fn setup(count: usize) -> (DockGeometry, Metrics, MagnificationAnchors) {
        let metrics = Metrics::new(
            &Appearance::default(),
            &Behavior::default(),
            &MotionConfig::default(),
            1.0,
        );
        let geometry = DockGeometry::new(count, &metrics);
        let anchors = MagnificationAnchors::from_geometry(&geometry, count);
        (geometry, metrics, anchors)
    }

    #[test]
    fn centre_grows_and_neighbours_follow() {
        let (geometry, _metrics, anchors) = setup(3);
        let mut controller = MagnificationController::new();
        let settings = MagnificationSettings::classic(1.35, 112.2);
        let cursor = Some(geometry.slot_centers()[1]);
        let mut scales = Vec::new();
        for _ in 0..30 {
            scales = controller
                .update(1.0 / 60.0, cursor, &anchors, &settings)
                .to_vec();
        }
        assert!(scales[1] > 1.34);
        assert!(scales[0] > 1.0 && scales[0] < scales[1]);
        assert!(scales[2] > 1.0 && scales[2] < scales[1]);
    }

    #[test]
    fn leaving_smoothly_returns_to_one() {
        let (geometry, _metrics, anchors) = setup(3);
        let mut controller = MagnificationController::new();
        let settings = MagnificationSettings::classic(1.35, 112.2);
        let cursor = Some(geometry.slot_centers()[1]);
        for _ in 0..30 {
            controller.update(1.0 / 60.0, cursor, &anchors, &settings);
        }
        for _ in 0..50 {
            controller.update(1.0 / 60.0, None, &anchors, &settings);
        }
        assert!(controller.scales().iter().all(|scale| *scale == 1.0));
        assert!(!controller.is_active());
    }

    #[test]
    fn reentry_continues_from_the_current_scale() {
        let (geometry, _metrics, anchors) = setup(3);
        let mut controller = MagnificationController::new();
        let settings = MagnificationSettings::classic(1.35, 112.2);
        let cursor = Some(geometry.slot_centers()[1]);
        for _ in 0..10 {
            controller.update(1.0 / 60.0, cursor, &anchors, &settings);
        }
        let before = controller.scales()[1];
        controller.update(
            1.0 / 60.0,
            Some(geometry.slot_centers()[0]),
            &anchors,
            &settings,
        );
        let after = controller.scales()[1];
        assert!(after > 1.0 && after < before);
    }

    #[test]
    fn disabled_settings_neutralize_immediately() {
        let (geometry, _metrics, anchors) = setup(2);
        let mut controller = MagnificationController::new();
        let settings = MagnificationSettings::classic(1.35, 112.2);
        let cursor = Some(geometry.slot_centers()[0]);
        for _ in 0..5 {
            controller.update(1.0 / 60.0, cursor, &anchors, &settings);
        }
        controller.update(
            1.0 / 60.0,
            cursor,
            &anchors,
            &MagnificationSettings::disabled(),
        );
        assert!(controller.scales().iter().all(|scale| *scale == 1.0));
        assert!(!controller.is_active());
    }

    #[test]
    fn settles_exactly_without_residual_frames() {
        let (geometry, _metrics, anchors) = setup(3);
        let mut controller = MagnificationController::new();
        let settings = MagnificationSettings::classic(1.35, 112.2);
        for _ in 0..300 {
            controller.update(
                1.0 / 60.0,
                Some(geometry.slot_centers()[1]),
                &anchors,
                &settings,
            );
        }
        assert!(!controller.is_active());
        assert!((controller.scales()[1] - 1.35).abs() < 1e-6);
    }

    #[test]
    fn frame_rate_does_not_change_the_result() {
        let (_geometry, _metrics, anchors) = setup(3);
        let settings = MagnificationSettings::classic(1.35, 112.2);
        let cursor = Some(66.0);
        let mut sixty = MagnificationController::new();
        for _ in 0..10 {
            sixty.update(1.0 / 60.0, cursor, &anchors, &settings);
        }
        let mut high = MagnificationController::new();
        for _ in 0..24 {
            high.update(1.0 / 144.0, cursor, &anchors, &settings);
        }
        let mut middle = MagnificationController::new();
        for _ in 0..20 {
            middle.update(1.0 / 120.0, cursor, &anchors, &settings);
        }
        let a = sixty.scales()[1];
        let b = high.scales()[1];
        let c = middle.scales()[1];
        assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        assert!((a - c).abs() < 1e-3, "{a} vs {c}");
    }

    #[test]
    fn midpoint_between_two_icons_is_symmetric() {
        let (_geometry, _metrics, anchors) = setup(3);
        let settings = MagnificationSettings::classic(1.35, 112.2);
        let cursor = (anchors.as_slice()[1] + anchors.as_slice()[2]) / 2.0;
        let mut controller = MagnificationController::new();
        for _ in 0..60 {
            controller.update(1.0 / 60.0, Some(cursor), &anchors, &settings);
        }
        let scales = controller.scales();
        assert!((scales[1] - scales[2]).abs() < 1e-4);
        assert!(scales[1] > 1.0);
        assert!(scales[0] < scales[1]);
    }

    #[test]
    fn dpi_does_not_change_the_relative_field() {
        for dpi in [1.0, 1.25, 1.5, 2.0] {
            let metrics = Metrics::new(
                &Appearance::default(),
                &Behavior::default(),
                &MotionConfig::default(),
                dpi,
            );
            let geometry = DockGeometry::new(3, &metrics);
            let anchors = MagnificationAnchors::from_geometry(&geometry, 3);
            let mut controller = MagnificationController::new();
            let settings = MagnificationSettings::classic(1.35, 112.2 * dpi);
            for _ in 0..60 {
                controller.update(
                    1.0 / 120.0,
                    Some(geometry.slot_centers()[1]),
                    &anchors,
                    &settings,
                );
            }
            let scales = controller.scales();
            assert!((scales[1] - 1.35).abs() < 0.01, "dpi {dpi}: {scales:?}");
            assert!(scales[0] > 1.0 && scales[0] < scales[1], "dpi {dpi}");
        }
    }

    #[test]
    fn shared_focus_prevents_multiple_lagging_peaks_on_fast_sweep() {
        let (geometry, metrics, _) = setup(10);
        let mut controller = MagnificationController::new();
        let settings = MagnificationSettings::classic(1.65, 165.0);
        for &target_idx in &[1usize, 8, 2, 7] {
            let cursor = Some(geometry.slot_centers()[target_idx]);
            for _ in 0..4 {
                let scales = controller.update_for_geometry(
                    1.0 / 120.0,
                    cursor,
                    &geometry,
                    &metrics,
                    &settings,
                );
                let mut local_peaks = 0usize;
                for i in 0..scales.len() {
                    if scales[i] <= 1.001 {
                        continue;
                    }
                    let left = i.checked_sub(1).map_or(0.0, |j| scales[j]);
                    let right = scales.get(i + 1).copied().unwrap_or(0.0);
                    if scales[i] > left + 1e-4 && scales[i] >= right - 1e-4 {
                        local_peaks += 1;
                    }
                }
                assert!(local_peaks <= 1, "expected unimodal peak, got {scales:?}");
            }
        }
    }

    #[test]
    fn edge_compensation_tracks_shifted_first_and_last_icons() {
        let (geometry, metrics, _) = setup(7);
        let settings = MagnificationSettings::classic(1.65, 165.0);
        let mut controller = MagnificationController::new();
        // First settle at rest center of icon 0, then follow its shifted visual center.
        let mut cursor_x = geometry.slot_centers()[0];
        for _ in 0..60 {
            let scales = controller
                .update_for_geometry(1.0 / 60.0, Some(cursor_x), &geometry, &metrics, &settings)
                .to_vec();
            let layout = crate::layout::FrameLayout::compute(&geometry, &metrics, &scales);
            cursor_x = layout.icons[0].center().x;
        }
        assert!(
            (controller.scales()[0] - 1.65).abs() < 0.02,
            "first icon did not stay near peak: {:?}",
            controller.scales()
        );
        assert!(cursor_x < geometry.slot_centers()[0] - 10.0);

        controller.reset();
        let mut right_x = geometry.slot_centers()[6];
        for _ in 0..60 {
            let scales = controller
                .update_for_geometry(1.0 / 60.0, Some(right_x), &geometry, &metrics, &settings)
                .to_vec();
            let layout = crate::layout::FrameLayout::compute(&geometry, &metrics, &scales);
            right_x = layout.icons[6].center().x;
        }
        assert!(
            (controller.scales()[6] - 1.65).abs() < 0.02,
            "last icon did not stay near peak: {:?}",
            controller.scales()
        );
        assert!(right_x > geometry.slot_centers()[6] + 10.0);
    }

    #[test]
    fn time_scale_scales_enter_exit_and_focus_constants() {
        let fast = MagnificationSettings::classic_scaled(1.65, 165.0, 0.5);
        let base = MagnificationSettings::classic_scaled(1.65, 165.0, 1.0);
        let slow = MagnificationSettings::classic_scaled(1.65, 165.0, 2.0);
        assert!((fast.enter_tau - 0.015).abs() < 1e-6);
        assert!((base.enter_tau - 0.030).abs() < 1e-6);
        assert!((slow.enter_tau - 0.060).abs() < 1e-6);
        assert!((fast.exit_tau - 0.0225).abs() < 1e-6);
        assert!((base.exit_tau - 0.045).abs() < 1e-6);
        assert!((slow.exit_tau - 0.090).abs() < 1e-6);
        assert!((fast.focus_tau - 0.006).abs() < 1e-6);
        assert!((base.focus_tau - 0.012).abs() < 1e-6);
        assert!((slow.focus_tau - 0.024).abs() < 1e-6);
    }

    #[test]
    fn dpi_invariance_100_to_250_percent() {
        for dpi in [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let metrics = Metrics::new(
                &Appearance::default(),
                &Behavior::default(),
                &MotionConfig::default(),
                dpi,
            );
            let geometry = DockGeometry::new(7, &metrics);
            let settings = MagnificationSettings::classic(1.65, 2.5 * (metrics.icon + metrics.gap));
            let mut controller = MagnificationController::new();
            let cursor = Some(geometry.slot_centers()[3]);
            for _ in 0..90 {
                controller.update_for_geometry(1.0 / 120.0, cursor, &geometry, &metrics, &settings);
            }
            let scales = controller.scales();
            assert!((scales[3] - 1.65).abs() < 1e-3, "dpi={dpi}: {scales:?}");
            assert!(
                (scales[2] - scales[4]).abs() < 1e-4,
                "dpi={dpi}: {scales:?}"
            );
            assert!((scales[2] - 1.4212).abs() < 0.01, "dpi={dpi}: {scales:?}");
        }
    }

    #[test]
    fn continuous_sweep_continuity_and_exact_return_to_rest() {
        let (geometry, metrics, _) = setup(7);
        let settings = MagnificationSettings::classic(1.65, 165.0);
        let mut controller = MagnificationController::new();
        let left = geometry.slot_centers()[0];
        let right = geometry.slot_centers()[6];
        let mut prev = [1.0; 7];
        for i in 0..120 {
            let u = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 60.0).cos();
            let cursor = left + u * (right - left);
            let scales = controller.update_for_geometry(
                1.0 / 120.0,
                Some(cursor),
                &geometry,
                &metrics,
                &settings,
            );
            for (a, b) in prev.iter().zip(scales) {
                assert!((a - b).abs() < 0.25, "discontinuity {a} -> {b} at i={i}");
            }
            prev.copy_from_slice(scales);
        }
        for _ in 0..120 {
            controller.update_for_geometry(1.0 / 120.0, None, &geometry, &metrics, &settings);
        }
        assert!(controller.scales().iter().all(|&s| s == 1.0));
        assert!(controller.focus_x().is_none());
        assert_eq!(controller.progress(), 0.0);
        assert!(!controller.is_active());
        assert!(!controller.last_changed());
    }
}
