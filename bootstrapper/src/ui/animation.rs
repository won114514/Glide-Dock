use super::*;
impl AppState {
    pub(super) fn step_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now
            .duration_since(self.anim.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.anim.last_frame = now;

        let target_footer = f32::from(self.shows_footer());
        let target_strip = f32::from(self.shows_strip());
        let target_bar = f32::from(self.is_running_progress());
        let target_panel_h = self.target_panel_h();
        let target_progress = self.target_progress();
        let target_src = mode_index(self.mode);

        if !self.motion {
            for i in 0..HIT_COUNT {
                self.anim.hover[i] = f32::from(self.hovered.is_some_and(|h| h.index() == i));
                self.anim.press[i] = f32::from(self.pressed.is_some_and(|p| p.index() == i));
            }
            self.anim.source_pos = target_src;
            self.anim.footer_t = target_footer;
            self.anim.strip_t = target_strip;
            self.anim.bar_t = target_bar;
            self.anim.panel_h = target_panel_h;
            self.anim.display_progress = target_progress;
            return false;
        }

        let mut active = self.is_running_progress()
            || self.anim_start.elapsed().as_secs_f32() < 0.45
            || self.anim.phase_change_at.elapsed().as_secs_f32() < 0.34
            || self
                .anim
                .done_at
                .is_some_and(|at| at.elapsed().as_secs_f32() < 0.72);

        for i in 0..HIT_COUNT {
            let h_target = f32::from(self.hovered.is_some_and(|h| h.index() == i));
            let p_target = f32::from(self.pressed.is_some_and(|p| p.index() == i));
            let h_lambda = if h_target > self.anim.hover[i] {
                24.0
            } else {
                16.0
            };
            let p_lambda = if p_target > self.anim.press[i] {
                34.0
            } else {
                18.0
            };
            self.anim.hover[i] = exp_smooth(self.anim.hover[i], h_target, dt, h_lambda);
            self.anim.press[i] = exp_smooth(self.anim.press[i], p_target, dt, p_lambda);
            if (self.anim.hover[i] - h_target).abs() > 0.002
                || (self.anim.press[i] - p_target).abs() > 0.002
            {
                active = true;
            }
        }

        self.anim.source_pos = exp_smooth(self.anim.source_pos, target_src, dt, 16.0);
        self.anim.footer_t = exp_smooth(self.anim.footer_t, target_footer, dt, 13.0);
        self.anim.strip_t = exp_smooth(self.anim.strip_t, target_strip, dt, 12.0);
        self.anim.bar_t = exp_smooth(self.anim.bar_t, target_bar, dt, 13.0);
        self.anim.panel_h = exp_smooth(self.anim.panel_h, target_panel_h, dt, 12.0);
        self.anim.display_progress =
            exp_smooth(self.anim.display_progress, target_progress, dt, 11.0);

        if (self.anim.source_pos - target_src).abs() > 0.002
            || (self.anim.footer_t - target_footer).abs() > 0.002
            || (self.anim.strip_t - target_strip).abs() > 0.002
            || (self.anim.bar_t - target_bar).abs() > 0.002
            || (self.anim.panel_h - target_panel_h).abs() > 0.1
            || (self.anim.display_progress - target_progress).abs() > 0.002
        {
            active = true;
        }
        active
    }

    pub(super) fn ensure_animating(&mut self) {
        if self.minimized {
            return;
        }
        if !self.timer_running {
            self.anim.last_frame = Instant::now();
        }
        if self.motion && !self.timer_running {
            unsafe {
                self.timer_running = SetTimer(Some(self.hwnd), TIMER_ANIM, 10, None) != 0;
            }
        }
        self.invalidate();
    }

    pub(super) fn stop_timer_if_idle(&mut self, active: bool) {
        if !active && self.timer_running {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
            }
            self.timer_running = false;
        }
    }
}
