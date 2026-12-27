use super::*;

impl DockApp {
    pub(in crate::app) fn apply_dock_layer(&mut self) {
        self.apply_dock_layer_with_force(false);
    }

    pub(in crate::app) fn desired_placement(&self) -> DockZPlacement {
        let reveal_active =
            self.reveal_spring.value() < 0.999 || self.reveal_spring.spring.target < 0.999;
        compute_desired_placement(
            self.config.appearance.layer,
            self.config.behavior.auto_hide,
            self.config.behavior.auto_hide_mode,
            self.config.behavior.yield_to_fullscreen,
            self.fullscreen_active,
            self.summoned,
            self.state.menu_open || self.menu.is_some(),
            self.state.cursor.is_some(),
            self.state.drag.is_some(),
            self.state.keyboard_focused,
            self.auto_hide_timer,
            reveal_active,
            self.manual_hidden,
            self.layer_placement != DockZPlacement::Desktop,
        )
    }

    pub(in crate::app) fn apply_dock_layer_with_force(&mut self, force_z: bool) {
        if self.apply_dock_stack(force_z, false) == StackPlacementResult::GlassOrderFailed {
            self.degrade_glass_to_fallback("layer_change_failed");
        }
    }

    pub(in crate::app) fn apply_dock_stack(
        &mut self,
        force_z: bool,
        show: bool,
    ) -> StackPlacementResult {
        self.apply_dock_stack_excluding(force_z, show, None)
    }

    pub(in crate::app) fn apply_dock_stack_excluding(
        &mut self,
        force_z: bool,
        show: bool,
        extra_excluded: Option<HWND>,
    ) -> StackPlacementResult {
        if !show && !self.window_visible {
            return StackPlacementResult::Verified;
        }
        let placement = self.desired_placement();
        let glass = self
            .glass
            .as_ref()
            .filter(|_| self.native_glass)
            .map(GlassBackdrop::hwnd);
        let menu = self.menu.as_ref().map(MenuView::hwnd);
        let mut excluded = self.own_hwnds();
        if let Some(hwnd) = extra_excluded {
            excluded.push(hwnd);
        }
        let result = place_dock_stack(self.hwnd, glass, menu, placement, force_z, show, &excluded);
        let changed = self.layer_placement != placement;
        self.layer_placement = placement;
        if changed {
            self.sync_liquid_glass_mode(false);
        }
        result
    }

    pub(super) fn queue_glass_z_sync(&mut self) {
        if !self.glass_z_sync_queued {
            self.glass_z_sync_queued = true;
            let _ = unsafe {
                PostMessageW(Some(self.hwnd), WM_APP_GLASS_Z_DRIFT, WPARAM(0), LPARAM(0))
            };
        }
    }

    pub(super) fn repair_glass_z_order(&mut self) {
        if !self.window_visible || !self.native_glass {
            return;
        }
        let Some(glass_hwnd) = self.glass.as_ref().map(GlassBackdrop::hwnd) else {
            return;
        };
        if is_glass_immediately_below(self.hwnd, glass_hwnd) {
            self.glass_z_repair_streak = 0;
            return;
        }
        let now = Instant::now();
        if self
            .last_glass_z_repair
            .is_some_and(|last| now.duration_since(last) < GLASS_Z_REPAIR_WINDOW)
        {
            self.glass_z_repair_streak = self.glass_z_repair_streak.saturating_add(1);
        } else {
            self.glass_z_repair_streak = 1;
        }
        self.last_glass_z_repair = Some(now);
        if self.glass_z_repair_streak > GLASS_Z_REPAIR_BURST_LIMIT {
            self.degrade_glass_to_fallback("z_order_repair_burst_limit");
            return;
        }
        if self.glass_z_repair_streak == 1 {
            tracing::info!(
                above = is_glass_above_dock(self.hwnd, glass_hwnd),
                "repairing glass Z-order"
            );
        }
        let placed = self.apply_dock_stack(false, false);
        if placed == StackPlacementResult::GlassOrderFailed
            || is_glass_above_dock(self.hwnd, glass_hwnd)
        {
            self.degrade_glass_to_fallback("z_order_repair_failed");
        }
    }

    pub(crate) fn on_setting_changed(&mut self) {
        self.system_animations = animations_enabled();
        self.apply_motion_config();
        self.on_theme_changed();
        self.sync_liquid_wallpaper(true);
        self.settings.sync_system_theme();
        self.animate();
    }

    pub(crate) fn on_dwm_changed(&mut self) {
        if self.window_visible && self.presenter.recover_on_paint() {
            self.shell_changed = true;
            self.animate();
        }
        // Avoid tearing down a healthy composition tree on benign DWM notifications.
        let healthy = self
            .glass
            .as_ref()
            .is_none_or(GlassBackdrop::is_composition_healthy);
        if !healthy {
            self.shell_changed = true;
        }
        self.shell_z_pending = true;
        self.sync_liquid_wallpaper(true);
        self.begin_post_shell_monitor();
        self.on_display_state_event();
    }

    pub(crate) fn on_taskbar_created(&mut self) {
        self.restore_tray_after_taskbar();
        self.sync_liquid_wallpaper(true);
        self.begin_post_shell_monitor();
        self.on_display_state_event();
    }

    pub(crate) fn on_power_resumed(&mut self) {
        tracing::info!("system resumed from sleep; validating GPU, glass, and Z-order");
        self.shell_changed = true;
        self.monitor_changed = true;
        self.shell_z_pending = true;
        self.sync_liquid_wallpaper(true);
        self.begin_post_shell_monitor();
        self.flush_display_events();
    }

    pub(crate) fn on_deferred_paint_recovery(&mut self) {
        if self.window_visible && self.presenter.recover_on_paint() {
            self.animate();
        }
    }

    pub(crate) fn on_deferred_z_drift(&mut self) {
        clear_glass_z_drift_pending();
        self.glass_z_sync_queued = false;
        self.repair_glass_z_order();
    }

    pub(in crate::app) fn on_shell_changed(&mut self) {
        self.shell_changed = true;
        self.shell_z_pending = true;
        self.on_display_state_event();
    }

    pub(in crate::app) fn flush_display_events(&mut self) {
        if self.display_sync_timer {
            self.kill_timer(TIMER_DISPLAY_SYNC);
            self.display_sync_timer = false;
        }
        let shell = std::mem::take(&mut self.shell_changed);
        let monitor = std::mem::take(&mut self.monitor_changed);
        let force = std::mem::take(&mut self.shell_z_pending);
        if (monitor || shell) && self.window_visible && self.presenter.recover_on_paint() {
            self.animate();
        }
        if monitor || shell {
            self.device_profile.take();
            if self.diagnostics_rx.take().is_some() {
                self.request_diagnostics();
            }
            self.update_monitor();
            self.check_glass_health(shell);
        }
        self.refresh_display_mode_state(force);
    }

    pub(in crate::app) fn check_glass_health(&mut self, invalidate: bool) {
        if !self.wants_native_glass() {
            return;
        }
        let failed = self.glass.as_ref().is_some_and(|glass| !glass.is_valid());
        if !invalidate && !failed {
            return;
        }
        self.glass_failed = false;
        self.reset_glass_retry();
        if self.window_visible {
            self.rebuild_glass(true);
        } else {
            self.glass = None;
            self.native_glass = false;
        }
    }

    pub(in crate::app) fn refresh_display_mode_state(&mut self, force_shell_z: bool) {
        let prev_placement = self.layer_placement;
        self.refresh_fullscreen_state();
        if !self.state.menu_open
            && self.state.drag.is_none()
            && foreground_window().is_some_and(|fg| !self.own_hwnds().contains(&fg))
        {
            if self.state.keyboard_focused {
                self.state.keyboard_focused = false;
                self.state.keyboard_selected = None;
                if self.state.cursor.is_none() {
                    self.summoned = false;
                    self.summoned_interacted = false;
                    self.edge_wake_grace_until = None;
                    self.prev_foreground = None;
                    self.state.hovered = None;
                    self.motion.set_pointer(self.now(), None, None);
                    self.hide_tooltip(true);
                }
            } else if self.summoned && self.state.cursor.is_none() {
                self.summoned = false;
                self.summoned_interacted = false;
                self.edge_wake_grace_until = None;
                self.prev_foreground = None;
            }
        }
        self.sync_auto_hide_state();
        let next_placement = self.desired_placement();
        // Only force an anchor scan on shell changes, band changes or a
        // throttled topmost check. Ordinary calls still repair a split pair.
        let now = Instant::now();
        let cooldown_ready = self
            .last_stack_check
            .is_none_or(|last| now.duration_since(last) >= GLASS_Z_REPAIR_WINDOW);
        let force_z = next_placement != prev_placement
            || (force_shell_z && next_placement != DockZPlacement::Normal && cooldown_ready)
            || (next_placement == DockZPlacement::Topmost && cooldown_ready);
        if force_z {
            self.last_stack_check = Some(now);
        }
        let stack = self.apply_dock_stack(force_z, false);
        if stack == StackPlacementResult::GlassOrderFailed && self.native_glass {
            self.degrade_glass_to_fallback("display_mode_z_order_failed");
        }

        self.sync_edge_poll_timer();
    }

    pub(in crate::app) fn clear_lens_sync_timer(&mut self) {
        if self.lens_sync_timer {
            self.kill_timer(TIMER_LENS_SYNC);
            self.lens_sync_timer = false;
        }
    }

    pub(in crate::app) fn is_live_liquid_lens_active(&self) -> bool {
        self.persist
            && !self.snap.covered
            && self.window_visible
            && self.native_glass
            && self.config.appearance.background_style == BackgroundStyle::LiquidGlass
    }

    pub(in crate::app) fn sync_live_lens(&mut self) {
        if !self.is_live_liquid_lens_active() {
            return;
        }
        self.last_lens_sync = Some(Instant::now());
        let own = self.own_hwnds();
        let allow_windows = self.config.appearance.liquid_window_refraction;
        let rect = self.dock_max_stretch_screen_rect();
        let scan_bounds = windows::Win32::Foundation::RECT {
            left: rect.0,
            top: rect.1,
            right: rect.0 + rect.2 as i32,
            bottom: rect.1 + rect.3 as i32,
        };
        if let Some(glass) = &mut self.glass {
            glass.sync_live_lens(allow_windows, &own, Some(scan_bounds));
        }
    }

    pub(super) fn schedule_or_sync_live_lens(&mut self, immediate: bool) {
        if !self.is_live_liquid_lens_active() {
            self.clear_lens_sync_timer();
            return;
        }
        let min_interval =
            Duration::from_millis((1000 / self.monitor.refresh_hz.max(60)).clamp(5, 16) as u64);
        if immediate
            || self
                .last_lens_sync
                .is_none_or(|t| t.elapsed() >= min_interval)
        {
            self.clear_lens_sync_timer();
            self.sync_live_lens();
        } else if !self.lens_sync_timer {
            let created = unsafe {
                SetTimer(
                    Some(self.hwnd),
                    TIMER_LENS_SYNC,
                    min_interval.as_millis() as u32,
                    None,
                )
            };
            if created == 0 {
                self.sync_live_lens();
            } else {
                self.lens_sync_timer = true;
            }
        }
    }

    pub(in crate::app) fn on_display_state_event(&mut self) {
        if self.display_sync_timer || self.running_timer {
            return;
        }
        let timer = unsafe {
            SetTimer(
                Some(self.hwnd),
                TIMER_DISPLAY_SYNC,
                DISPLAY_SYNC_DEBOUNCE_MS,
                None,
            )
        };
        if timer == 0 {
            self.flush_display_events();
        } else {
            self.display_sync_timer = true;
        }
    }

    pub(in crate::app) fn on_foreground_changed(&mut self, foreground: HWND) {
        let own = self.own_hwnds();
        if !foreground.0.is_null() && own.contains(&foreground) {
            return;
        }
        self.schedule_or_sync_live_lens(true);
        self.shell_z_pending |= !foreground.0.is_null() && is_desktop_or_taskbar_window(foreground);
        self.on_display_state_event();
    }
}
