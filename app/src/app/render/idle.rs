use super::*;

impl DockApp {
    pub(in crate::app) fn arm_idle_trim_timers(&mut self) {
        if !self.cache_trim_timer {
            let created =
                unsafe { SetTimer(Some(self.hwnd), TIMER_CACHE_TRIM, CACHE_TRIM_DELAY_MS, None) };
            self.cache_trim_timer = created != 0;
        }
        if !self.idle_trim_timer {
            let created =
                unsafe { SetTimer(Some(self.hwnd), TIMER_IDLE_TRIM, IDLE_TRIM_DELAY_MS, None) };
            self.idle_trim_timer = created != 0;
        }
        if (self.dock_hidden || !self.window_visible) && !self.long_hidden_trim_timer {
            let created = unsafe {
                SetTimer(
                    Some(self.hwnd),
                    TIMER_LONG_HIDDEN_TRIM,
                    LONG_HIDDEN_TRIM_DELAY_MS,
                    None,
                )
            };
            self.long_hidden_trim_timer = created != 0;
        }
    }

    pub(super) fn trim_working_set_if_allowed(&mut self) {
        let pressure = memory_load_percent().is_some_and(|pct| pct >= 80);
        if !(self.dock_hidden || !self.window_visible || pressure) {
            return;
        }
        if self
            .last_working_set_trim
            .is_some_and(|last| last.elapsed() < std::time::Duration::from_secs(60))
        {
            return;
        }
        trim_working_set();
        self.last_working_set_trim = Some(Instant::now());
    }

    pub(super) fn cancel_idle_trim(&mut self) {
        if self.cache_trim_timer {
            self.kill_timer(TIMER_CACHE_TRIM);
            self.cache_trim_timer = false;
        }
        if self.idle_trim_timer {
            self.kill_timer(TIMER_IDLE_TRIM);
            self.idle_trim_timer = false;
        }
        if self.long_hidden_trim_timer {
            self.kill_timer(TIMER_LONG_HIDDEN_TRIM);
            self.long_hidden_trim_timer = false;
        }
    }
}
