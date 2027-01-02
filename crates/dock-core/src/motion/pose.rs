//! The menu owns the last *presented* hover pose, never a queued or dropped frame.
//! Press, launch, running status and drag transforms stay on their own clocks.

use super::tuning::ease_in_out_cubic;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HoverPose {
    pub id: u32,
    pub scale: f32,
    pub lift: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub glow: f32,
}

impl HoverPose {
    fn blend(self, target: Self, progress: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * progress;
        Self {
            id: target.id,
            scale: mix(self.scale, target.scale),
            lift: mix(self.lift, target.lift),
            tilt_x: mix(self.tilt_x, target.tilt_x),
            tilt_y: mix(self.tilt_y, target.tilt_y),
            glow: mix(self.glow, target.glow),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Following,
    Held,
    Switching {
        start: f64,
    },
    Releasing {
        start: f64,
    },
}

#[derive(Clone, Debug, Default)]
pub(super) struct HoverTrack {
    presented: Vec<HoverPose>,
    from: Vec<HoverPose>,
    stationary: Vec<HoverPose>,
    phase: Phase,
}

impl HoverTrack {
    pub fn clear(&mut self) {
        self.presented.clear();
        self.from.clear();
        self.stationary.clear();
        self.phase = Phase::Following;
    }

    pub fn present(&mut self, frame: &[HoverPose]) {
        self.presented.clear();
        self.presented.extend_from_slice(frame);
    }

    pub fn held(&self) -> bool {
        matches!(self.phase, Phase::Held | Phase::Switching { .. })
    }

    pub fn hold(&mut self, target: u32, ids: &[u32]) -> bool {
        if !ids.contains(&target) || !self.presented.iter().map(|p| p.id).eq(ids.iter().copied()) {
            return false;
        }
        self.stationary.clone_from(&self.presented);
        self.phase = Phase::Held;
        true
    }

    pub fn retarget(&mut self, now: f64, target: impl Iterator<Item = HoverPose>) {
        self.from.clone_from(&self.presented);
        self.stationary.clear();
        self.stationary.extend(target);
        self.phase = Phase::Switching { start: now };
    }

    pub fn target_bounds(
        &self,
        slot: usize,
        geometry: &crate::layout::DockGeometry,
        metrics: &crate::layout::Metrics,
        mode: crate::layout::LayoutMode,
    ) -> Option<crate::geometry::Rect> {
        let pose = self.stationary.get(slot)?;
        let scales: Vec<f32> = self.stationary.iter().map(|p| p.scale).collect();
        let layout =
            crate::layout::FrameLayout::compute_with_mode(geometry, metrics, &scales, mode);
        let mut icon = *layout.icons.get(slot)?;
        icon.y += pose.lift;
        Some(icon)
    }

    pub fn release(&mut self, now: f64) {
        if self.held() {
            self.from.clone_from(&self.presented);
            self.phase = Phase::Releasing { start: now };
        }
    }

    /// Always paint the last frame. A retarget goes straight from the committed
    /// pose to the new target, without a return to the resting capsule.
    pub fn advance(&mut self, now: f64, hover_s: f32, exit_s: f32) -> Option<f32> {
        let (start, duration, destination) = match self.phase {
            Phase::Switching { start } => (start, hover_s, Phase::Held),
            Phase::Releasing { start } => (start, exit_s, Phase::Following),
            _ => return None,
        };
        let t = (now - start).max(0.0) as f32 / duration;
        if t >= 1.0 {
            self.phase = destination;
            self.from.clear();
        }
        Some(ease_in_out_cubic(t))
    }

    pub fn sample(&self, index: usize, live: HoverPose, progress: Option<f32>) -> HoverPose {
        match self.phase {
            Phase::Held => self.stationary[index],
            Phase::Switching { .. } => {
                self.from[index].blend(self.stationary[index], progress.unwrap_or(0.0))
            }
            Phase::Releasing { .. } => self.from[index].blend(live, progress.unwrap_or(0.0)),
            Phase::Following => live,
        }
    }
}
