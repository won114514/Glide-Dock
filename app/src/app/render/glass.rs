use super::*;

impl DockApp {
    pub(in crate::app) fn glass_spec(&self) -> GlassSpec {
        self.glass_spec_for(self.layout.dock)
    }

    pub(in crate::app) fn glass_spec_for(&self, dock: dock_core::Rect) -> GlassSpec {
        let (local_x, local_y, width, height) = dock_core::snapped_dock_bounds(dock);
        let slide_y = self.current_slide_offset_px();
        let x = self.window_origin.0 + local_x;
        let y = self.window_origin.1 + slide_y + local_y;
        let clip_bottom_px = if self.reveal_spring.value() >= 0.999 && !self.dock_hidden {
            None
        } else {
            let visible_h = self.monitor.work.bottom - y;
            if visible_h >= height as i32 {
                None
            } else {
                Some(visible_h.max(0) as u32)
            }
        };
        GlassSpec {
            x,
            y,
            width,
            height,
            radius: self.metrics.radius,
            style: self.config.appearance.background_style,
            dark: self.theme == ResolvedTheme::Dark,
            opacity: self.config.appearance.opacity,
            dpi_scale: self.monitor.dpi_scale,
            clip_bottom_px,
        }
    }

    pub(in crate::app) fn wants_native_glass(&self) -> bool {
        self.config
            .appearance
            .background_style
            .uses_native_backdrop()
    }

    // Build offscreen. An existing backdrop stays attached until the new
    // frame (native glass or painted fallback) and its input region are ready.
    pub(in crate::app) fn ensure_native_glass(&mut self) {
        if self.pending_glass.is_none()
            && !self.native_glass
            && !self.glass_failed
            && !self.glass_retry_timer
            && self.wants_native_glass()
        {
            self.rebuild_glass(false);
        }
    }

    /// Immediately hides and discards a misbehaving glass backdrop, repainting
    /// the translucent fallback and scheduling a bounded recovery attempt.
    pub(in crate::app) fn degrade_glass_to_fallback(&mut self, reason: &'static str) {
        let snapshot = inspect_dock_stack(
            self.hwnd,
            self.glass.as_ref().and_then(GlassBackdrop::popup_hwnd),
        );
        tracing::warn!(
            reason,
            ?snapshot,
            retry = self.glass_retry_index,
            "degrading native glass to painted fallback backdrop"
        );
        if let Some(glass) = self.glass.take() {
            glass.set_visible(false);
        }
        self.native_glass = false;
        self.glass_z_sync_queued = false;
        self.glass_z_repair_streak = 0;
        if self.window_visible {
            self.animate_background();
            self.apply_dock_stack(false, false);
        }
        self.schedule_glass_retry();
    }

    pub(in crate::app) fn rebuild_glass(&mut self, invalidate: bool) {
        self.rebuild_glass_for_backend(invalidate, self.prefers_gpu());
        if self.window_visible {
            self.animate_background();
        }
    }

    // Stage the next host before crossing between CPU and GPU. Called again
    // if the presenter unexpectedly switches to software during submission.
    // False means we lost a native background and need a painted replacement.
    pub(super) fn sync_backdrop_backend(&mut self, gpu: bool) -> bool {
        if self.retire_glass || (!self.native_glass && self.pending_glass.is_none()) {
            return true;
        }
        let style = self.config.appearance.background_style;
        let compatible = |g: &GlassBackdrop| g.style() == style && g.supports(style, gpu);
        if self.pending_glass.as_ref().is_some_and(compatible) {
            return true;
        }
        if self.native_glass && self.glass.as_ref().is_some_and(compatible) {
            // A pending GPU promotion failed. Keep the current compatibility
            // popup instead of destroying it and immediately creating another.
            self.pending_glass = None;
            return true;
        }
        if !self.wants_native_glass() {
            return true;
        }
        self.rebuild_glass_for_backend(true, gpu);
        self.pending_glass.is_some() || (self.native_glass && !self.retire_glass)
    }

    fn refraction(&self) -> (bool, bool) {
        let appearance = &self.config.appearance;
        let enabled = appearance.background_style == BackgroundStyle::LiquidGlass
            && appearance.liquid_window_refraction;
        (enabled, enabled && appearance.precise_liquid_refraction)
    }

    // Only explicit preferences change the material. Window drags and Snap
    // overlays remain ordinary changes in the compositor's background.
    pub(in crate::app) fn sync_live_refraction(&mut self) {
        let (enabled, precise) = self.refraction();
        for glass in self.glass.iter_mut().chain(self.pending_glass.iter_mut()) {
            if glass.style() == BackgroundStyle::LiquidGlass
                && !glass.set_refraction(enabled, precise)
            {
                tracing::warn!("failed to change live diffusion, retaining the existing filter");
            }
        }
    }

    fn rebuild_glass_for_backend(&mut self, invalidate: bool, gpu: bool) {
        let (enabled, precise) = self.refraction();
        let spec = self.glass_spec();
        let started = Instant::now();
        // Only one lower composition target can be bound to the Dock.
        self.pending_glass = None;
        if self
            .glass
            .as_ref()
            .is_some_and(|g| g.popup_hwnd().is_none() && g.supports(spec.style, gpu))
        {
            if let Some(glass) = &mut self.glass
                && glass.is_valid()
                && glass.update(spec)
                && glass.set_refraction(enabled, precise)
            {
                glass.set_visible(!self.window_visible || self.presenter.gpu_active());
                self.native_glass = true;
                self.retire_glass = false;
                self.reset_glass_retry();
                return;
            }
            self.glass = None;
            self.native_glass = false;
        }
        let parked = if !invalidate && !self.window_visible {
            self.glass
                .take()
                .filter(|g| g.supports(spec.style, gpu) && g.is_valid())
                .and_then(|mut g| {
                    (g.update(spec) && g.set_refraction(enabled, precise)).then_some(g)
                })
        } else {
            None
        };
        let next = parked.or_else(|| {
            let glass =
                GlassBackdrop::for_frame_with_refraction(self.hwnd, spec, gpu, enabled, precise)
                    .filter(GlassBackdrop::is_valid)?;
            if glass.popup_hwnd().is_some() {
                glass.set_z_observer(self.hwnd);
                glass.place_below(self.hwnd);
            }
            Some(glass)
        });
        if let Some(stats) = &mut self.frame_stats {
            stats.glass_rebuilt(started.elapsed().as_micros());
        }
        tracing::debug!(
            elapsed_us = started.elapsed().as_micros(),
            success = next.is_some(),
            single_window = next.as_ref().is_some_and(|g| g.popup_hwnd().is_none()),
            "glass rebuild"
        );
        if self.window_visible {
            self.retire_glass = next.is_none();
            self.pending_glass = next;
        } else {
            self.glass = next;
            self.retire_glass = false;
            if let Some(glass) = &self.glass
                && glass.popup_hwnd().is_none()
            {
                glass.set_visible(true);
            }
            self.native_glass = self.glass.is_some();
            if self.native_glass {
                self.reset_glass_retry();
            } else {
                self.schedule_glass_retry();
            }
        }
    }

    pub(super) fn invalidate_native_glass(&mut self) {
        if self.window_visible {
            self.retire_glass = true;
            self.animate_background();
        } else {
            self.glass = None;
            self.native_glass = false;
            self.schedule_glass_retry();
        }
    }

    pub(super) fn sync_underlay_visibility(&self) {
        // Only the GPU surface can display a foreground over this visual.
        // Track actual submissions even when retrying a failed input mask.
        if let Some(glass) = &self.glass
            && glass.popup_hwnd().is_none()
        {
            glass.set_visible(self.native_glass && self.presenter.gpu_active());
        }
    }

    // Only retire the previous host after pixels and the input mask have both landed.
    pub(super) fn commit_glass_for(&mut self, dock: dock_core::Rect) {
        if let Some(mut next) = self.pending_glass.take() {
            if !next.update(self.glass_spec_for(dock)) {
                self.invalidate_native_glass();
                return;
            }
            let old = self.glass.replace(next);
            self.native_glass = true;
            self.retire_glass = false;
            let placed = self.apply_dock_stack_excluding(
                true,
                true,
                old.as_ref().and_then(GlassBackdrop::popup_hwnd),
            );
            if placed != StackPlacementResult::Verified {
                self.glass = old;
                self.native_glass = self.glass.is_some();
                self.invalidate_native_glass();
            } else {
                self.sync_underlay_visibility();
                self.reset_glass_retry();
            }
        } else if std::mem::take(&mut self.retire_glass) {
            self.glass = None;
            self.native_glass = false;
            self.schedule_glass_retry();
        }
    }

    pub(in crate::app) fn schedule_glass_retry(&mut self) {
        if self.shutdown_done
            || !self.persist
            || self.glass_retry_timer
            || self.native_glass
            || !self.wants_native_glass()
        {
            return;
        }
        let Some(delay) = glass_retry_delay(self.glass_retry_index) else {
            self.glass_failed = true;
            tracing::warn!(
                "glass backdrop retries exhausted; waiting for Explorer/DWM event or style change"
            );
            return;
        };
        let created = unsafe { SetTimer(Some(self.hwnd), TIMER_GLASS_RETRY, delay, None) };
        if created == 0 {
            self.glass_failed = true;
            tracing::warn!(delay, "could not schedule glass backdrop retry");
            return;
        }
        self.glass_retry_timer = true;
    }

    pub(in crate::app) fn reset_glass_retry(&mut self) {
        if self.glass_retry_timer {
            self.kill_timer(TIMER_GLASS_RETRY);
        }
        self.glass_retry_timer = false;
        self.glass_retry_index = 0;
    }

    pub(in crate::app) fn on_glass_retry(&mut self) {
        self.kill_timer(TIMER_GLASS_RETRY);
        self.glass_retry_timer = false;
        if self.shutdown_done
            || !self.window_visible
            || self.native_glass
            || !self.wants_native_glass()
        {
            self.reset_glass_retry();
            return;
        }
        self.glass_retry_index += 1;
        self.ensure_native_glass();
    }

    pub(super) fn active_glass_spec_for(&self, dock: dock_core::Rect) -> Option<GlassSpec> {
        // A pending visual receives its bounds on commit. A retiring one must
        // stay exactly where the last successfully presented frame placed it.
        (self.native_glass && !self.retire_glass && self.pending_glass.is_none())
            .then(|| self.glass_spec_for(dock))
    }

    pub(in crate::app) fn sync_native_glass_bounds_for(&mut self, dock: dock_core::Rect) -> bool {
        if let Some(spec) = self.active_glass_spec_for(dock)
            && let Some(glass) = &mut self.glass
            && !glass.update(spec)
        {
            self.invalidate_native_glass();
            return false;
        }
        true
    }

    pub(in crate::app) fn update_native_glass(&mut self) {
        if !self.native_glass || self.retire_glass || self.pending_glass.is_some() {
            return;
        }
        if self
            .glass
            .as_ref()
            .is_some_and(|glass| glass.style() != self.config.appearance.background_style)
        {
            self.rebuild_glass(true);
            return;
        }
        let spec = self.glass_spec();
        if let Some(glass) = &mut self.glass
            && !glass.update(spec)
        {
            self.invalidate_native_glass();
        }
    }

    pub(in crate::app) fn refresh_glass_state(&mut self) {
        self.reset_glass_retry();
        // A second style request may arrive before the first one is shown.
        if self
            .pending_glass
            .as_ref()
            .is_some_and(|g| g.style() != self.config.appearance.background_style)
        {
            self.pending_glass = None;
        }
        self.glass_failed = false;
        if !self.wants_native_glass() {
            self.pending_glass = None;
            self.retire_glass = self.window_visible && self.glass.is_some();
            if !self.window_visible {
                self.glass = None;
                self.native_glass = false;
            }
            self.animate_background();
            return;
        }
        self.retire_glass = false;
        if self.window_visible {
            self.ensure_native_glass();
            self.animate_background();
        }
    }
}

#[cfg(test)]
mod tests;
