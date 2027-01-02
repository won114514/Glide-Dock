//! Bounded logon and post-shell stabilization checks. Idle docks need no
//! permanent composition poll.
use std::time::{Duration, Instant};

use dock_core::models::AutoHideMode;
use dock_platform_windows::{DesktopReadinessReport, StackPlacementResult, focus_dock_window};
use windows::Win32::UI::WindowsAndMessaging::SetTimer;

use super::{DockApp, TIMER_STARTUP};

const SAMPLE_MS: u32 = 100;
const SMART_STABLE_SAMPLES: u8 = 5;
const SMART_SETTLE_TIMEOUT: Duration = Duration::from_millis(2_000);
const STARTUP_WINDOW: Duration = Duration::from_secs(18);
const POST_SHELL_WINDOW: Duration = Duration::from_secs(8);
const STABLE_MONITORS_NEEDED: u8 = 4;
const POST_SHELL_STABLE_NEEDED: u8 = 3;
const RETRY_DELAYS_MS: [u32; 4] = [100, 300, 1_000, 3_000];
const DIAG_LOG_COOLDOWN: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Startup {
    started: Option<Instant>,
    monitor_deadline: Option<Duration>,
    healthy_needed: u8,
    healthy_streak: u8,
    pending_hide: Option<bool>,
    hide_streak: u8,
    samples: u8,
    waiting_smart_hide: bool,
    defer_initial_glass: bool,
    waiting_reveal_retry: bool,
    retries: usize,
    last_diag_log: Option<Instant>,
    pub(super) displayed: bool,
}

impl Startup {
    pub(super) fn diagnosing(&self) -> bool {
        let window = self.monitor_deadline.unwrap_or(STARTUP_WINDOW);
        self.started.is_some_and(|t| t.elapsed() < window)
    }

    pub(super) fn waiting(&self) -> bool {
        self.waiting_smart_hide || self.waiting_reveal_retry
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

    fn observe_health(&mut self, healthy: bool) -> bool {
        if healthy {
            self.healthy_streak = self.healthy_streak.saturating_add(1);
        } else {
            self.healthy_streak = 0;
        }
        self.healthy_needed > 0 && self.healthy_streak >= self.healthy_needed
    }

    pub(super) fn begin_post_shell_monitor(&mut self) {
        self.started = Some(Instant::now());
        self.monitor_deadline = Some(POST_SHELL_WINDOW);
        self.healthy_needed = POST_SHELL_STABLE_NEEDED;
        self.healthy_streak = 0;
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

    pub(super) fn start_initial_display(&mut self, desktop: Option<DesktopReadinessReport>) {
        let logon = desktop.is_some();
        self.startup.defer_initial_glass = desktop.is_some_and(|report| !report.ready);
        self.startup.started = logon.then(Instant::now);
        self.startup.monitor_deadline = logon.then_some(STARTUP_WINDOW);
        self.startup.healthy_needed = if logon { STABLE_MONITORS_NEEDED } else { 0 };
        self.startup.healthy_streak = 0;
        self.startup.pending_hide = None;
        self.startup.hide_streak = 0;
        self.startup.samples = 0;
        self.startup.waiting_smart_hide = true;
        self.startup.waiting_reveal_retry = false;
        self.on_startup_tick();
    }

    pub(super) fn begin_post_shell_monitor(&mut self) {
        if self.shutdown_done || !self.persist || self.startup.waiting() {
            return;
        }
        self.startup.begin_post_shell_monitor();
        self.schedule_startup(1_000);
    }

    pub(super) fn on_startup_tick(&mut self) {
        self.kill_timer(TIMER_STARTUP);
        if self.shutdown_done {
            return;
        }
        let monitoring = self.startup.diagnosing();
        if self.startup.waiting_smart_hide {
            let auto_hide = self.config.behavior.auto_hide;
            let always_hide =
                auto_hide && self.config.behavior.auto_hide_mode == AutoHideMode::Always;
            let smart = auto_hide && self.config.behavior.auto_hide_mode == AutoHideMode::Smart;
            let hide = if always_hide {
                true
            } else if smart {
                self.should_auto_hide()
            } else {
                false
            };
            if smart && monitoring && !self.startup.stable(hide) && self.schedule_startup(SAMPLE_MS)
            {
                return;
            }
            if smart {
                tracing::info!(
                    logon = monitoring,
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
            self.startup.waiting_smart_hide = false;
            if hide || self.manual_hidden {
                self.startup.defer_initial_glass = false;
                self.finish_hide();
            } else if !self.complete_reveal() {
                return;
            }
        } else if self.startup.waiting_reveal_retry {
            self.startup.waiting_reveal_retry = false;
            // A failed reveal itself sets dock_hidden. Only a new hide request cancels it.
            if self.should_auto_hide() {
                self.startup.retries = 0;
                self.sync_edge_poll_timer();
            } else if !self.complete_reveal() {
                return;
            } else if self.summoned && self.state.keyboard_focused {
                focus_dock_window(self.hwnd);
                self.apply_dock_layer_with_force(true);
            }
        } else if monitoring {
            if self.window_visible && self.presenter.recover_on_paint() {
                self.animate();
            }
            let glass_wanted = self.wants_native_glass();
            let glass_before = self.native_glass;
            self.check_glass_health(false);
            self.refresh_display_mode_state(false);
            let glass_healthy = !self.window_visible
                || !glass_wanted
                || self.glass_failed
                || (self.native_glass
                    && glass_before
                    && self.glass.as_ref().is_some_and(|g| {
                        g.is_valid()
                            && g.style() == self.config.appearance.background_style
                            && g.supports(
                                self.config.appearance.background_style,
                                self.presenter.gpu_active(),
                            )
                            && self.input_region.is_some()
                            && g.popup_hwnd().is_none_or(|popup| {
                                dock_platform_windows::is_glass_immediately_below(self.hwnd, popup)
                            })
                    }));
            if self.startup.observe_health(glass_healthy) {
                self.startup.started = None;
                self.startup.monitor_deadline = None;
                tracing::info!(
                    visible = self.window_visible,
                    hidden = self.dock_hidden,
                    gpu = self.presenter.gpu_active(),
                    glass = self.native_glass,
                    healthy_streak = self.startup.healthy_streak,
                    "startup stabilization finished early"
                );
                return;
            }
        }
        if self.startup.diagnosing() {
            self.schedule_startup(1_000);
        } else if self.startup.started.take().is_some() {
            self.startup.monitor_deadline = None;
            tracing::info!(
                visible = self.window_visible,
                hidden = self.dock_hidden,
                gpu = self.presenter.gpu_active(),
                glass = self.native_glass,
                "startup stabilization finished"
            );
        }
    }

    fn complete_reveal(&mut self) -> bool {
        if !self.reveal_window() {
            return false;
        }
        self.sync_auto_hide_state();
        self.sync_edge_poll_timer();
        if self.reveal_spring.value() < 0.999 {
            self.animate();
        } else if !self.frames.active() {
            self.stop_frames();
        }
        true
    }

    pub(super) fn defer_reveal(&mut self) {
        self.dock_hidden = true;
        self.window_visible = false;
        dock_platform_windows::hide_dock_and_glass(
            self.hwnd,
            self.glass.as_ref().and_then(|g| g.popup_hwnd()),
        );
        self.native_glass = false;
        self.reset_glass_retry();
        self.stop_frames();
        if let Some(&delay) = RETRY_DELAYS_MS.get(self.startup.retries) {
            self.startup.retries += 1;
            self.startup.waiting_reveal_retry = self.schedule_startup(delay);
            tracing::warn!(
                retry = self.startup.retries,
                delay_ms = delay,
                "Dock reveal failed, retry scheduled"
            );
        }
        if !self.startup.waiting_reveal_retry {
            tracing::error!("Dock reveal deferred until the next user or shell event");
        }
    }

    /// The HWNDs remain hidden while we submit and install their input bounds.
    pub(super) fn reveal_window(&mut self) -> bool {
        if std::mem::take(&mut self.icons_suspended) {
            self.request_viewport_icons();
            if let Some(id) = self.recycle_bin_item_id() {
                self.refresh_icon(id);
            }
        }
        self.startup.waiting_smart_hide = false;
        self.startup.waiting_reveal_retry = false;
        self.dock_hidden = false;
        if std::mem::take(&mut self.startup.defer_initial_glass) {
            // The desktop didn't settle. Stage a painted frame and let the
            // existing bounded glass retry take over after the first reveal.
            self.schedule_glass_retry();
        } else {
            self.ensure_native_glass();
        }
        let ready = self.apply_window_slide_position()
            && self.geometry.window.width >= 1.0
            && self.geometry.window.height >= 1.0
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.stage_frame()))
                .unwrap_or_else(|_| {
                    tracing::error!("panic preparing Dock frame");
                    false
                })
            && self.input_region.is_some();
        if !ready {
            self.defer_reveal();
            return false;
        }
        let stack = self.apply_dock_stack(true, true);
        if stack == StackPlacementResult::DockShowFailed {
            self.defer_reveal();
            return false;
        }
        self.startup.displayed = true;
        self.startup.retries = 0;
        self.window_visible = true;
        self.sync_live_refraction();
        self.dock_dirty = false;
        if stack == StackPlacementResult::GlassOrderFailed {
            self.degrade_glass_to_fallback("reveal_z_order_failed");
        }
        if self.startup.allow_diag_log() {
            tracing::info!(
                hidden = false,
                gpu = self.presenter.gpu_active(),
                glass = self.native_glass,
                ?stack,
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
    fn desktop_timeout_starts_with_painted_background_and_schedules_glass_recovery() {
        crate::app::with_test_dock(1, |app| {
            app.persist = true;
            app.config.appearance.background_style = dock_core::models::BackgroundStyle::Frosted;
            app.start_initial_display(Some(DesktopReadinessReport {
                ready: false,
                elapsed_ms: 5000,
                samples: 50,
                streak: 0,
                resets: 1,
                last_failure: Some("test"),
                dpi: None,
                work: None,
            }));
            assert!(app.window_visible && !app.native_glass && app.glass_retry_timer);
            assert!(app.glass.is_none());
        });
    }

    #[test]
    fn failed_second_reveal_retries_after_geometry_recovers() {
        crate::app::with_test_dock(1, |app| {
            app.startup.displayed = true;
            let width = app.geometry.window.width;
            app.geometry.window.width = 0.0;
            assert!(!app.reveal_window());
            assert!(app.startup.waiting() && app.dock_hidden);
            app.geometry.window.width = width;
            app.on_startup_tick();
            assert!(app.window_visible && !app.dock_hidden);
            assert!(!app.startup.waiting());
            assert_eq!(app.startup.retries, 0);
        });
    }

    #[test]
    fn explicit_hide_cancels_pending_reveal_without_spending_the_next_retry_budget() {
        crate::app::with_test_dock(1, |app| {
            app.defer_reveal();
            app.manual_hidden = true;
            app.on_startup_tick();
            assert!(!app.startup.waiting() && !app.window_visible && app.dock_hidden);
            assert_eq!(app.startup.retries, 0);
        });
    }

    #[test]
    fn startup_waits_for_five_matching_overlap_samples_but_is_bounded() {
        let mut state = Startup {
            started: Some(Instant::now()),
            monitor_deadline: Some(STARTUP_WINDOW),
            ..Startup::default()
        };
        // Oscillating overlap during logon must not settle early.
        assert!(!state.stable(true));
        assert!(!state.stable(false));
        assert!(!state.stable(true));
        assert!(!state.stable(true));
        assert!(!state.stable(true));
        assert!(!state.stable(true));
        assert!(state.stable(true));
        assert_eq!(state.samples, 7);
        assert_eq!(state.hide_streak, 5);

        // Once the settle timeout expires, even a brand-new reading settles immediately.
        state.started = Some(Instant::now() - SMART_SETTLE_TIMEOUT);
        assert!(state.stable(false));

        // After the full startup window, diagnostic polling stops.
        state.started = Some(Instant::now() - STARTUP_WINDOW);
        assert!(!state.diagnosing());
    }

    #[test]
    fn startup_health_monitor_exits_early_only_after_consecutive_healthy_ticks() {
        let mut state = Startup {
            started: Some(Instant::now()),
            monitor_deadline: Some(STARTUP_WINDOW),
            healthy_needed: STABLE_MONITORS_NEEDED,
            ..Startup::default()
        };
        assert!(!state.observe_health(true));
        assert!(!state.observe_health(true));
        assert!(!state.observe_health(false));
        assert_eq!(state.healthy_streak, 0);
        assert!(!state.observe_health(true));
        assert!(!state.observe_health(true));
        assert!(!state.observe_health(true));
        assert!(state.observe_health(true));
    }

    #[test]
    fn startup_diagnostic_logging_is_rate_limited() {
        let mut state = Startup {
            started: Some(Instant::now()),
            monitor_deadline: Some(STARTUP_WINDOW),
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
