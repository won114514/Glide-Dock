//! Cost-based backend selection. Decisions are stable within a gesture. An
//! overloaded backend is retired only at rest, unless the device itself fails.
use dock_core::models::{BackgroundStyle, RenderMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Workload {
    pub mode: RenderMode,
    pub material: BackgroundStyle,
    /// Resting viewport area, independent of animated icon geometry.
    pub pixels: u64,
    pub hz: u32,
}

impl Workload {
    pub fn initial_gpu(self) -> bool {
        match self.mode {
            RenderMode::Cpu => false,
            RenderMode::Gpu => true,
            RenderMode::Auto => {
                // A live system brush benefits from sharing the compositor.
                // Small, simple strips should not pay the cost of device setup.
                self.material.uses_native_backdrop()
                    || self.pixels.saturating_mul(u64::from(self.hz)) >= 12_000_000
                    || (matches!(
                        self.material,
                        BackgroundStyle::LiquidLite | BackgroundStyle::Aurora
                    ) && self.hz >= 100)
            }
        }
    }
}

/// Per-window feedback. No timers or allocations in the hot path. A full
/// observation window must see sustained congestion before changing course.
#[derive(Default)]
pub struct Scheduler {
    workload: Option<Workload>,
    samples: u16,
    late: u16,
    gpu: bool,
    tried_gpu: bool,
    pending: Option<bool>,
}

impl Scheduler {
    pub fn wants_gpu(&self, work: Workload) -> bool {
        if self.workload == Some(work) {
            self.gpu
        } else {
            work.initial_gpu()
        }
    }

    pub fn begin(&mut self, work: Workload) {
        if self.workload != Some(work) {
            let gpu = work.initial_gpu();
            *self = Self {
                workload: Some(work),
                gpu,
                tried_gpu: gpu,
                ..Default::default()
            };
        }
    }

    /// Record CPU wall time or hardware backpressure, never the idle time
    /// between input events. Hard device failures are handled by the presenter.
    pub fn observe(&mut self, gpu_active: bool, busy: bool, elapsed_us: u64) {
        let Some(work) = self.workload else { return };
        if work.mode != RenderMode::Auto || gpu_active != self.gpu || self.pending.is_some() {
            return;
        }
        self.samples += 1;
        let over = elapsed_us.saturating_mul(u64::from(work.hz.max(1))) > 850_000;
        self.late += u16::from(busy || over);
        if self.samples == 48 {
            if self.late >= 8 && (self.gpu || !self.tried_gpu) {
                self.pending = Some(!self.gpu);
            }
            self.samples = 0;
            self.late = 0;
        }
    }

    /// Latch the next decision without presenting a frame or dropping resources.
    pub fn finish_gesture(&mut self) {
        if let Some(next) = self.pending.take() {
            self.gpu = next;
            self.tried_gpu |= next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn work() -> Workload {
        Workload {
            mode: RenderMode::Auto,
            material: BackgroundStyle::ClearGlass,
            pixels: 48000,
            hz: 60,
        }
    }
    #[test]
    fn hardware_for_complex_or_large_surfaces() {
        assert!(!work().initial_gpu());
        assert!(
            Workload {
                material: BackgroundStyle::Frosted,
                ..work()
            }
            .initial_gpu()
        );
        assert!(
            Workload {
                pixels: 160000,
                hz: 144,
                ..work()
            }
            .initial_gpu()
        );
    }
    #[test]
    fn defers_switch_and_does_not_oscillate() {
        let mut scheduler = Scheduler::default();
        let w = work();
        scheduler.begin(w);
        for _ in 0..48 {
            scheduler.observe(false, false, 17_000);
        }
        assert!(!scheduler.wants_gpu(w));
        scheduler.finish_gesture();
        assert!(scheduler.wants_gpu(w));
        for _ in 0..48 {
            scheduler.observe(true, true, 3);
        }
        assert!(scheduler.wants_gpu(w));
        scheduler.finish_gesture();
        for _ in 0..96 {
            scheduler.observe(false, false, 17_000);
        }
        scheduler.finish_gesture();
        assert!(!scheduler.wants_gpu(w));
    }
    #[test]
    fn preferences_and_sparse_spikes_are_stable() {
        for mode in [RenderMode::Cpu, RenderMode::Gpu, RenderMode::Auto] {
            let w = Workload { mode, ..work() };
            let mut s = Scheduler::default();
            s.begin(w);
            for i in 0..144 {
                s.observe(w.initial_gpu(), mode != RenderMode::Auto || i % 8 == 0, 30);
            }
            s.finish_gesture();
            assert_eq!(s.wants_gpu(w), w.initial_gpu());
        }
    }
}
