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

    pub(in crate::app) fn dock_max_stretch_screen_rect(&self) -> (i32, i32, u32, u32) {
        let (local_x, local_y, width, height) =
            dock_core::snapped_dock_bounds(self.geometry.max_stretched_dock(&self.metrics));
        (
            self.window_origin.0 + local_x,
            self.window_origin.1 + local_y,
            width,
            height,
        )
    }

    pub(in crate::app) fn wants_liquid_wallpaper_refraction(&self) -> bool {
        self.persist
            && self.config.appearance.background_style == BackgroundStyle::LiquidGlass
            && self.desired_placement() == DockZPlacement::Desktop
            && !self.snap.covered
            && !self.liquid_wallpaper_blocked
    }

    pub(in crate::app) fn active_liquid_backdrop(&self) -> Option<&CachedLiquidWallpaper> {
        if !self.wants_liquid_wallpaper_refraction()
            || self.wallpaper_screen != Some(self.monitor.screen)
        {
            return None;
        }
        let cached = self.liquid_wallpaper.as_ref()?;
        if cached.band_rect_screen != self.dock_max_stretch_screen_rect() {
            return None;
        }
        Some(cached)
    }

    pub(in crate::app) fn build_liquid_backdrop_for(
        &self,
        dock: dock_core::Rect,
    ) -> Option<dock_render::LiquidBackdropSource> {
        let cached = self.active_liquid_backdrop()?;
        let (local_x, local_y, dock_w, dock_h) = dock_core::snapped_dock_bounds(dock);
        let sx = self.window_origin.0 + local_x;
        let sy = self.window_origin.1 + local_y;
        let band = cached.band_rect_screen;
        let band_rect = dock_core::Rect::new(
            (band.0 - cached.crop_origin.0) as f32,
            (band.1 - cached.crop_origin.1) as f32,
            band.2 as f32,
            band.3 as f32,
        );
        let dock_rect = dock_core::Rect::new(
            (sx - cached.crop_origin.0) as f32,
            (sy - cached.crop_origin.1) as f32,
            dock_w as f32,
            dock_h as f32,
        );
        Some(dock_render::LiquidBackdropSource {
            pixels: Arc::clone(&cached.pixels),
            dock_rect,
            band_rect,
            generation: cached.generation,
        })
    }

    pub(in crate::app) fn wants_native_glass(&self) -> bool {
        self.config
            .appearance
            .background_style
            .uses_native_backdrop()
            && self.active_liquid_backdrop().is_none()
    }

    pub(in crate::app) fn sync_liquid_wallpaper(&mut self, force: bool) {
        if self.config.appearance.background_style != BackgroundStyle::LiquidGlass || !self.persist
        {
            self.liquid_wallpaper = None;
            self.liquid_wallpaper_blocked = false;
            self.wallpaper_request = None;
            return;
        }
        if force {
            self.liquid_wallpaper_blocked = false;
        }
        if !self.wants_liquid_wallpaper_refraction() {
            return;
        }
        let rect = self.dock_max_stretch_screen_rect();
        let has_current_strip = self.wallpaper_screen == Some(self.monitor.screen)
            && self
                .liquid_wallpaper
                .as_ref()
                .is_some_and(|w| w.band_rect_screen == rect);
        let key = (self.monitor.screen, rect);
        if !force && (self.wallpaper_request == Some(key) || has_current_strip) {
            return;
        }
        self.wallpaper_request = Some(key);
        let pad_px = (28.0 * self.monitor.dpi_scale.clamp(0.5, 4.0)).ceil() as u32;
        self.liquid_wallpaper_gen = self.liquid_wallpaper_gen.wrapping_add(1);
        self.wallpaper_service().request(WallpaperRequest {
            generation: self.liquid_wallpaper_gen,
            monitor_screen: self.monitor.screen,
            dock_rect: rect,
            pad_px,
            force_refresh: force,
            has_current_strip,
        });
    }

    pub(in crate::app) fn sync_liquid_glass_mode(&mut self, force: bool) {
        if self.config.appearance.background_style != BackgroundStyle::LiquidGlass {
            return;
        }
        self.sync_liquid_wallpaper(force);
        self.refresh_glass_state();
    }

    pub(crate) fn on_wallpaper_ready(&mut self) {
        if self.renderer.liquid_pending() {
            self.animate_background();
        }
        let Some(service) = self.wallpaper_service.get() else {
            return;
        };
        let Some(latest) = service.take_latest() else {
            return;
        };
        let expected = self.dock_max_stretch_screen_rect();
        if self.wallpaper_request != Some((self.monitor.screen, expected)) {
            return;
        }
        match latest {
            WallpaperResult::Ready {
                generation,
                dock_rect,
                crop_origin,
                width,
                height,
                rgba,
            } if generation == self.liquid_wallpaper_gen && dock_rect == expected => {
                self.wallpaper_request = None;
                if let Some(size) = tiny_skia::IntSize::from_wh(width, height)
                    && let Some(pixmap) = tiny_skia::Pixmap::from_vec(rgba, size)
                {
                    self.liquid_wallpaper = Some(CachedLiquidWallpaper {
                        pixels: std::sync::Arc::new(pixmap),
                        crop_origin,
                        band_rect_screen: dock_rect,
                        generation,
                    });
                    self.wallpaper_screen = Some(self.monitor.screen);
                    self.liquid_wallpaper_blocked = false;
                } else {
                    self.liquid_wallpaper = None;
                    self.wallpaper_request = None;
                }
                if self.config.appearance.background_style == BackgroundStyle::LiquidGlass {
                    self.refresh_glass_state();
                    self.animate();
                }
            }
            WallpaperResult::DynamicWallpaper { generation }
                if generation == self.liquid_wallpaper_gen =>
            {
                self.liquid_wallpaper_blocked = true;
                self.liquid_wallpaper = None;
                self.wallpaper_request = None;
                if self.config.appearance.background_style == BackgroundStyle::LiquidGlass {
                    self.refresh_glass_state();
                    self.animate();
                }
            }
            WallpaperResult::Unavailable { generation }
                if generation == self.liquid_wallpaper_gen =>
            {
                self.liquid_wallpaper = None;
                self.wallpaper_request = None;
                if self.config.appearance.background_style == BackgroundStyle::LiquidGlass {
                    self.refresh_glass_state();
                    self.animate();
                }
            }
            _ => {}
        }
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
        let snapshot = inspect_dock_stack(self.hwnd, self.glass.as_ref().map(GlassBackdrop::hwnd));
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
        let spec = self.glass_spec();
        let started = Instant::now();
        let parked = if !invalidate && !self.window_visible {
            self.glass
                .take()
                .filter(GlassBackdrop::is_valid)
                .and_then(|mut g| g.update(spec).then_some(g))
        } else {
            None
        };
        let next = parked.or_else(|| {
            GlassBackdrop::create_hidden_for_dock(self.hwnd, spec).filter(GlassBackdrop::is_valid)
        });
        if let Some(stats) = &mut self.frame_stats {
            stats.glass_rebuilt(started.elapsed().as_micros());
        }
        tracing::debug!(
            elapsed_us = started.elapsed().as_micros(),
            success = next.is_some(),
            "glass rebuild"
        );
        if self.window_visible {
            self.retire_glass = next.is_none();
            self.pending_glass = next;
            self.animate_background();
        } else {
            self.glass = next;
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

    // Only retire the previous HWND after pixels and the input mask have both landed.
    pub(super) fn commit_glass_for(&mut self, dock: dock_core::Rect) {
        if self.retire_glass
            && self.renderer.liquid_pending()
            && self.active_liquid_backdrop().is_some()
        {
            return;
        }
        if let Some(mut next) = self.pending_glass.take() {
            if !next.update(self.glass_spec_for(dock)) {
                self.invalidate_native_glass();
                return;
            }
            let old = self.glass.replace(next);
            self.native_glass = true;
            self.retire_glass = false;
            let placed =
                self.apply_dock_stack_excluding(true, true, old.as_ref().map(GlassBackdrop::hwnd));
            if placed != StackPlacementResult::Verified {
                self.glass = old;
                self.native_glass = self.glass.is_some();
                self.invalidate_native_glass();
            } else {
                self.reset_glass_retry();
                self.sync_live_lens();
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

    pub(in crate::app) fn sync_native_glass_bounds_for(&mut self, dock: dock_core::Rect) -> bool {
        let keeping_glass =
            self.renderer.liquid_pending() && self.active_liquid_backdrop().is_some();
        if !(self.native_glass && (!self.retire_glass || keeping_glass)) {
            return true;
        }
        let spec = self.glass_spec_for(dock);
        if let Some(glass) = &mut self.glass
            && !glass.update_animated_bounds(spec)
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
        if self.window_visible
            && self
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
        if self.config.appearance.background_style != BackgroundStyle::LiquidGlass {
            self.reset_snap_watch();
            self.clear_lens_sync_timer();
            if let Some(glass) = &mut self.glass {
                glass.clear_live_lens();
            }
            self.liquid_wallpaper = None;
            self.liquid_wallpaper_blocked = false;
            self.wallpaper_request = None;
            self.renderer.clear_liquid();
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
