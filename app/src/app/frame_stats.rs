//! Opt-in submission statistics for the manual refresh-rate acceptance run.

use std::time::Instant;

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

use crate::presenter::Submission;

// One histogram bin per 0.1 ms. The last bin covers intervals >= 1 second.
const BIN_US: u128 = 100;
const BINS: usize = 10_001;

#[derive(Clone, Copy)]
pub(super) enum FrameOutcome {
    Dock(Submission),
    MenuOnly,
    Skipped,
    Hidden,
}

pub(super) struct FrameStats {
    posted_pointer: bool,
    cpu_start: Option<u64>,
    first: Option<Instant>,
    last: Option<Instant>,
    bins: Box<[u32]>,
    wakes: u32,
    submitted: u32,
    busy: u32,
    failed: u32,
    run: RunMetrics,
    menu_only: u32,
    skipped: u32,
    hidden: u32,
}

#[derive(Default)]
struct RunMetrics {
    started: Option<Instant>,
    budget_us: u128,
    longest_frame_us: u128,
    longest_interval_us: u128,
    over_budget: u32,
    failures: u32,
    peak_failures: u32,
    glass_rebuild_us: u128,
    textures: crate::presenter::TextureStats,
}

impl FrameStats {
    pub(super) fn from_env() -> Option<Self> {
        let posted_pointer = match std::env::var("GLIDE_DOCK_FRAME_STATS").as_deref() {
            Ok("1") => false,
            Ok("posted") if cfg!(debug_assertions) => true,
            _ => return None,
        };
        Some(Self::new(posted_pointer))
    }

    fn new(posted_pointer: bool) -> Self {
        Self {
            posted_pointer,
            cpu_start: None,
            first: None,
            last: None,
            bins: vec![0; BINS].into_boxed_slice(),
            wakes: 0,
            submitted: 0,
            busy: 0,
            failed: 0,
            run: Default::default(),
            menu_only: 0,
            skipped: 0,
            hidden: 0,
        }
    }

    /// A benchmark posts mouse movement and leave messages itself.
    pub(super) fn uses_posted_pointer(&self) -> bool {
        self.posted_pointer
    }

    pub(super) fn record_textures(&mut self, sample: crate::presenter::TextureStats) {
        let totals = &mut self.run.textures;
        totals.hits += sample.hits;
        totals.requests += sample.requests;
        totals.upload_bytes += sample.upload_bytes;
    }

    pub(super) fn glass_rebuilt(&mut self, us: u128) {
        self.run.glass_rebuild_us += us;
    }

    pub(super) fn begin_frame(&mut self, hz: u32) {
        self.run.started = Some(Instant::now());
        self.run.budget_us = 1_000_000 / u128::from(hz.max(1));
        if self.wakes == 0 {
            self.cpu_start = process_cpu_time();
        }
        self.wakes += 1;
    }

    pub(super) fn record(&mut self, result: FrameOutcome) {
        if let Some(started) = self.run.started.take() {
            let us = started.elapsed().as_micros();
            self.run.longest_frame_us = self.run.longest_frame_us.max(us);
            self.run.over_budget += u32::from(us > self.run.budget_us);
        }
        match result {
            FrameOutcome::Dock(Submission::Presented) => {
                self.run.failures = 0;
                let now = Instant::now();
                self.first.get_or_insert(now);
                if let Some(last) = self.last.replace(now) {
                    let us = now.duration_since(last).as_micros();
                    self.run.longest_interval_us = self.run.longest_interval_us.max(us);
                    let interval = us / BIN_US;
                    self.bins[interval.min((BINS - 1) as u128) as usize] += 1;
                }
                self.submitted += 1;
            }
            FrameOutcome::Dock(Submission::Busy) => self.busy += 1,
            FrameOutcome::Dock(Submission::Failed) => {
                self.failed += 1;
                self.run.failures += 1;
                self.run.peak_failures = self.run.peak_failures.max(self.run.failures);
            }
            FrameOutcome::MenuOnly => self.menu_only += 1,
            FrameOutcome::Skipped => self.skipped += 1,
            FrameOutcome::Hidden => self.hidden += 1,
        }
    }

    pub(super) fn finish(&mut self, gpu: bool) {
        if self.wakes == 0 {
            return;
        }
        let intervals = self.submitted.saturating_sub(1);
        let elapsed = self.first.zip(self.last).map_or(0.0, |(first, last)| {
            last.duration_since(first).as_secs_f64()
        });
        let p95_ms = percentile(&self.bins, intervals, 95) as f64 * BIN_US as f64 / 1000.0;
        let cpu_ms_per_frame =
            self.cpu_start
                .zip(process_cpu_time())
                .map_or(0.0, |(start, end)| {
                    (end.saturating_sub(start)) as f64 / 10_000.0 / f64::from(self.submitted.max(1))
                });
        let dock_attempts = self.submitted + self.busy + self.failed;
        let submit_rate = if dock_attempts > 0 {
            f64::from(self.submitted) / f64::from(dock_attempts)
        } else {
            1.0
        };
        tracing::info!(
            gpu,
            wakes = self.wakes,
            submitted = self.submitted,
            busy = self.busy,
            failed = self.failed,
            submit_rate,
            menu_only = self.menu_only,
            skipped = self.skipped,
            hidden = self.hidden,
            elapsed_s = elapsed,
            fps = f64::from(intervals) / elapsed.max(1e-9),
            p95_ms,
            p99_ms = percentile(&self.bins, intervals, 99) as f64 * BIN_US as f64 / 1000.0,
            longest_frame_ms = self.run.longest_frame_us as f64 / 1000.0,
            longest_interval_ms = self.run.longest_interval_us as f64 / 1000.0,
            over_budget_ratio = f64::from(self.run.over_budget) / f64::from(self.wakes),
            peak_failures = self.run.peak_failures,
            glass_rebuild_ms = self.run.glass_rebuild_us as f64 / 1000.0,
            texture_requests = self.run.textures.requests,
            texture_hit_rate =
                self.run.textures.hits as f64 / self.run.textures.requests.max(1) as f64,
            texture_upload_bytes = self.run.textures.upload_bytes,
            cpu_ms_per_frame,
            "Dock frame run finished"
        );
        self.first = None;
        self.last = None;
        self.bins.fill(0);
        self.run = Default::default();
        self.wakes = 0;
        self.submitted = 0;
        self.busy = 0;
        self.failed = 0;
        self.menu_only = 0;
        self.skipped = 0;
        self.hidden = 0;
    }
}

fn percentile(bins: &[u32], intervals: u32, percent: u64) -> usize {
    let rank = (u64::from(intervals) * percent).div_ceil(100) as u32;
    let mut total = 0;
    bins.iter()
        .position(|count| {
            total += count;
            total >= rank
        })
        .unwrap_or_default()
}

pub(super) fn process_cpu_time() -> Option<u64> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    let ticks =
        |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Some(ticks(kernel) + ticks(user))
}

#[test]
fn stats_only_count_real_dock_submissions() {
    let mut stats = FrameStats::new(false);
    for result in [
        FrameOutcome::Hidden,
        FrameOutcome::MenuOnly,
        FrameOutcome::Dock(Submission::Busy),
        FrameOutcome::Dock(Submission::Failed),
        FrameOutcome::Dock(Submission::Presented),
    ] {
        stats.begin_frame(180);
        stats.record(result);
    }
    assert_eq!(
        (
            stats.wakes,
            stats.submitted,
            stats.busy,
            stats.failed,
            stats.menu_only,
            stats.hidden
        ),
        (5, 1, 1, 1, 1, 1)
    );
    assert_eq!(stats.bins.iter().sum::<u32>(), 0);
    stats.finish(true);
    assert_eq!(
        stats.wakes + stats.failed + stats.hidden + stats.menu_only,
        0
    );
}

#[test]
fn percentiles_and_consecutive_failures_are_distinct() {
    let bins = [0, 95, 3, 1, 1];
    assert_eq!(percentile(&bins, 100, 95), 1);
    assert_eq!(percentile(&bins, 100, 99), 3);
    let mut stats = FrameStats::new(false);
    for outcome in [
        Submission::Failed,
        Submission::Failed,
        Submission::Presented,
        Submission::Failed,
    ] {
        stats.begin_frame(144);
        stats.record(FrameOutcome::Dock(outcome));
    }
    assert_eq!(stats.run.peak_failures, 2);
    assert_eq!(stats.run.failures, 1);
}
