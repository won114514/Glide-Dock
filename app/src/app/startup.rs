//! Bounded logon checks. Idle docks need no permanent composition poll.
use std::time::{Duration, Instant};

use dock_core::models::AutoHideMode;
use windows::Win32::UI::WindowsAndMessaging::SetTimer;

use super::{DockApp, TIMER_STARTUP};

const SAMPLE_MS: u32 = 150;
const SMART_STABLE_SAMPLES: u8 = 3;
const SMART_SETTLE_TIMEOUT: Duration = Duration::from_millis(1_500);
const STARTUP_WINDOW: Duration = Duration::from_secs(6);
const RETRY_DELAYS_MS: [u32; 4] = [100, 300, 1_000, 3_000];
const DIAG_LOG_COOLDOWN: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Startup {
    started: Option<Instant>,
    pending_hide: Option<bool>,
    hide_streak: u8,
    samples: u8,
    waiting: bool,
    retries: usize,
    last_diag_log: Option<Instant>,
    pub(super) displayed: bool,
}

impl Startup {
    pub(super) fn diagnosing(&self) -> bool {
        self.started.is_some_and(|t| t.elapsed() < STARTUP_WINDOW)
    }

    pub(super) fn waiting(&self) -> bool {
        self.waiting
    }

    fn stable(&mut self, hide: bool) -> bool {
        self.samples = self.samples.saturating_add(1);
        if self.pending_hide == Some(hide) {
            self.hide_streak = self.hide_streak.saturating_add(1);
        } else {
            self.pending_hide = Some(hide);
            self.hide_streak = 1;
        }
        self.hide_streak >= SMART_STABLE_SAMPLES
            || self
                .started
                .is_none_or(|start| start.elapsed() >= SMART_SETTLE_TIMEOUT)
    }

    pub(super) fn allow_diag_log(&mut self) -> bool {
        if !self.diagnosing() {
            return false;
        }
        let now = Instant::now();
        if self
            .last_diag_log
            .is_some_and(|last| now.duration_since(last) < DIAG_LOG_COOLDOWN)
        {
            return false;
        }
        self.last_diag_log = Some(now);
        true
    }
}

impl DockApp {
    fn schedule_startup(&self, delay_ms: u32) -> bool {
        !self.shutdown_done
            && unsafe { SetTimer(Some(self.hwnd), TIMER_STARTUP, delay_ms, None) } != 0
    }

    pub(super) fn start_initial_display(&mut self, logon: bool) {
        self.startup.started = logon.then(Instant::now);
        self.startup.pending_hide = None;
        self.startup.hide_streak = 0;
        self.startup.samples = 0;
        self.startup.waiting = true;
        self.on_startup_tick();
    }

    pub(super) fn on_startup_tick(&mut self) {
        self.kill_timer(TIMER_STARTUP);
        if self.shutdown_done {
            return;
        }
        let logon = self.startup.diagnosing();
        if self.startup.waiting {
            let smart = logon
                && self.config.behavior.auto_hide
                && self.config.behavior.auto_hide_mode == AutoHideMode::Smart;
            let hide = smart && self.should_auto_hide();
            if smart && !self.startup.stable(hide) && self.schedule_startup(SAMPLE_MS) {
                return;
            }
            if smart {
                tracing::info!(
                    initial_hide = hide,
                    samples = self.startup.samples,
                    streak = self.startup.hide_streak,
                    elapsed_ms = self
                        .startup
                        .started
                        .map_or(0, |start| start.elapsed().as_millis()),
                    "startup smart auto-hide settled"
                );
            }
            self.startup.waiting = false;
            if hide || self.manual_hidden {
                self.finish_hide();
            } else if !self.reveal_window() {
                return;
            } else {
                self.sync_auto_hide_state();
                self.sync_edge_poll_timer();
                if self.reveal_spring.value() < 0.999 {
                    self.animate();
                } else if !self.frames.active() {
                    self.stop_frames();
                }
            }
        } else if logon {
            if self.window_visible && self.presenter.recover_on_paint() {
                self.animate();
            }
            self.check_glass_health(false);
            self.refresh_display_mode_state(false);
        }
        if logon {
            self.schedule_startup(1_000);
        } else if self.startup.started.take().is_some() {
            tracing::info!(
                visible = self.window_visible,
                hidden = self.dock_hidden,
                gpu = self.presenter.gpu_active(),
                glass = self.native_glass,
                "startup stabilization finished"
            );
        }
    }

    /// The HWNDs remain hidden while we submit and install their input bounds.
    pub(super) fn reveal_window(&mut self) -> bool {
        self.startup.waiting = false;
        self.dock_hidden = false;
        self.ensure_native_glass();
        self.apply_window_slide_position();
        let ready = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.stage_frame()))
            .unwrap_or_else(|_| {
                tracing::error!("panic preparing Dock frame");
                false
            });
        if !ready {
            self.dock_hidden = true;
            if let Some(glass) = &self.glass {
                glass.set_visible(false);
            }
            self.native_glass = false;
            self.reset_glass_retry();
            self.stop_frames();
            if let Some(&delay) = RETRY_DELAYS_MS.get(self.startup.retries) {
                self.startup.retries += 1;
                self.startup.waiting = self.schedule_startup(delay);
                tracing::warn!(
                    retry = self.startup.retries,
                    delay_ms = delay,
                    "first frame not ready; keeping Dock hidden for retry"
                );
            }
            if !self.startup.waiting {
                tracing::error!("Dock reveal deferred until the next user or shell event");
            }
            return false;
        }
        self.startup.displayed = true;
        self.startup.retries = 0;
        self.window_visible = true;
        self.dock_dirty = false;
        self.apply_dock_stack(true, true);
        if self.startup.allow_diag_log() {
            tracing::info!(
                hidden = false,
                gpu = self.presenter.gpu_active(),
                glass = self.native_glass,
                "Dock visibility changed"
            );
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_waits_for_three_matching_overlap_samples_but_is_bounded() {
        let mut state = Startup {
            started: Some(Instant::now()),
            ..Startup::default()
        };
        // Oscillating overlap during logon must not settle early.
        assert!(!state.stable(true));
        assert!(!state.stable(false));
        assert!(!state.stable(true));
        assert!(!state.stable(true));
        assert!(state.stable(true));
        assert_eq!(state.samples, 5);
        assert_eq!(state.hide_streak, 3);

        // Once the settle timeout expires, even a brand-new reading settles immediately.
        state.started = Some(Instant::now() - SMART_SETTLE_TIMEOUT);
        assert!(state.stable(false));

        // After the full startup window, diagnostic polling stops.
        state.started = Some(Instant::now() - STARTUP_WINDOW);
        assert!(!state.diagnosing());
    }

    #[test]
    fn startup_diagnostic_logging_is_rate_limited() {
        let mut state = Startup {
            started: Some(Instant::now()),
            ..Startup::default()
        };
        assert!(state.allow_diag_log());
        assert!(!state.allow_diag_log());
        state.last_diag_log = Some(Instant::now() - DIAG_LOG_COOLDOWN);
        assert!(state.allow_diag_log());
        state.started = None;
        assert!(!state.allow_diag_log());
    }
}
