use super::*;

impl DockApp {
    pub(super) fn update_motion_layout(
        &mut self,
        now: f64,
        dt: f32,
    ) -> (MotionSnapshot, FrameLayout) {
        let start = self.viewport_offset.min(self.config.items.len());
        let end = start
            .saturating_add(self.visible_item_count)
            .min(self.config.items.len());
        let snapshot = self.motion.update_reusing(
            now,
            dt,
            &self.config.items[start..end],
            &self.geometry,
            &self.metrics,
            &self.state.running,
            std::mem::take(&mut self.snapshot),
        );
        let layout = FrameLayout::compute_reusing_with_mode(
            &self.geometry,
            &self.metrics,
            &snapshot.layout_scales,
            snapshot.layout_mode,
            std::mem::take(&mut self.layout_buffer),
        );
        (snapshot, layout)
    }

    pub(super) fn drag_visual(&self) -> Option<DragVisual> {
        let drag = self.state.drag.as_ref()?;
        if !drag.active {
            return None;
        }
        Some(DragVisual {
            index: drag.from,
            cursor: drag.cursor,
            grab_dx: drag.grab_dx,
            insertion_x: self.drag_insertion_x,
            active: true,
            removing: drag.removing,
        })
    }

    pub(super) fn glint_sample(&self, layout: &FrameLayout) -> Option<(i32, u8)> {
        let strength = (self.liquid_glint_opacity.value().clamp(0.0, 1.0) * 255.0).round() as u8;
        (self.config.appearance.background_style == BackgroundStyle::LiquidGlass && strength > 1)
            .then(|| {
                let x = layout.dock.x + layout.dock.width * self.liquid_glint_x.value()
                    - layout.dock.x.round();
                ((x * 0.5).round() as i32 * 2, strength)
            })
    }

    pub(super) fn prepare_frame(
        &mut self,
        snapshot: &MotionSnapshot,
        layout: &FrameLayout,
    ) -> DockFrame {
        let drag = self.drag_visual();
        let liquid_glint = self
            .glint_sample(layout)
            .map(|(x, a)| (layout.dock.x.round() + x as f32, f32::from(a) / 255.0));
        let liquid_backdrop = self.build_liquid_backdrop_for(layout.dock);
        let (dock_x, dock_y, dock_w, dock_h) = dock_core::snapped_dock_bounds(layout.dock);
        let scene = DockScene {
            config: &self.config,
            metrics: &self.metrics,
            geometry: &self.geometry,
            layout,
            animations: &snapshot.icons,
            state: &self.state,
            palette: self.palette,
            icons: &self.icons,
            native_glass: self.pending_glass.is_some()
                || (self.native_glass && (!self.retire_glass || liquid_backdrop.is_some())),
            liquid_glint,
            liquid_backdrop: liquid_backdrop.as_ref(),
            tooltip_progress: self.tooltip_spring.value(),
            item_offset: self.viewport_offset.min(self.config.items.len()),
            error: self.error_message.as_deref(),
            error_progress: self.error_spring.value(),
            drag,
        };
        let mut frame = self.renderer.prepare_frame(&scene);
        if let Some(rim) = self.snap_rim_for(layout.dock)
            && rim.width() == dock_w
            && rim.height() == dock_h
        {
            frame.commands.insert(
                0,
                dock_render::DrawCommand::Bitmap {
                    pixels: rim,
                    src_rect: None,
                    transform: tiny_skia::Transform::from_translate(dock_x as f32, dock_y as f32),
                    opacity: 1.0,
                },
            );
        }
        frame.clip_bottom = self.current_clip_bottom();
        frame
    }

    /// Only a hidden window may wait for a GPU slot before reveal.
    /// Do not expose a blank or unclickable window on a partial submission.
    pub(in crate::app) fn stage_frame(&mut self) -> bool {
        let start = Instant::now();
        let (snapshot, layout) = self.update_motion_layout(self.now(), 0.0);
        let result = self.present(&snapshot, layout, !self.window_visible);
        self.snapshot = snapshot;
        let ready = result == Submission::Presented;
        if ready
            && self.native_glass
            && let Some(glass) = &self.glass
        {
            glass.flush();
        }
        if !self.window_visible && (self.startup.diagnosing() || !self.startup.displayed || !ready)
        {
            tracing::info!(
                ?result,
                gpu = self.presenter.gpu_active(),
                glass = self.native_glass,
                elapsed_ms = start.elapsed().as_millis(),
                "first frame before reveal"
            );
        }
        if ready {
            self.sync_launch_wait_timer(self.snapshot.next_deadline_s, self.snapshot.active);
            if self.snapshot.active {
                self.request_frames();
            }
        }
        ready
    }

    pub(super) fn present(
        &mut self,
        snapshot: &MotionSnapshot,
        layout: FrameLayout,
        staging: bool,
    ) -> Submission {
        let gpu = self.config.appearance.gpu_acceleration;
        if !staging && !self.presenter.try_prepare_gpu_slot(gpu) {
            self.layout_buffer = layout.icons;
            self.present_menu();
            return Submission::Busy;
        }
        let mut frame = self.prepare_frame(snapshot, &layout);
        let mut result = if staging {
            self.presenter.present_before_show(
                &mut self.renderer,
                &frame,
                &self.hit_shapes,
                gpu,
                self.monitor.refresh_hz,
            )
        } else {
            self.presenter
                .present(&mut self.renderer, &frame, &self.hit_shapes, gpu)
        };
        if result == Submission::Presented {
            let slide = self.current_slide_offset_px();
            let dock_bounds = dock_core::snapped_dock_bounds(layout.dock);
            let input_ok = self.apply_input_region(&frame);
            let bounds_ok = if !input_ok {
                false
            } else if !staging && slide != self.presented_slide {
                self.apply_window_slide_position_for(layout.dock)
            } else if !staging && Some(dock_bounds) != self.presented_dock_bounds {
                self.sync_native_glass_bounds_for(layout.dock)
            } else {
                true
            };
            if input_ok && bounds_ok {
                self.commit_glass_for(layout.dock);
                self.presented_slide = slide;
                self.presented_dock_bounds = Some(dock_bounds);
                self.presented_glint = self.glint_sample(&layout);
                self.presented_clip = self.current_clip_bottom();
                self.presented_offset = self.viewport_offset;
                self.presented_ids.clear();
                self.presented_ids.extend(
                    self.config
                        .items
                        .iter()
                        .skip(self.viewport_offset)
                        .take(layout.icons.len())
                        .map(|item| item.id),
                );
                std::mem::swap(&mut self.hit_shapes, &mut frame.hit_shapes);
            } else {
                result = Submission::Failed;
            }
        }
        if result == Submission::Failed {
            // A GPU submission may have reached the screen before its mask failed.
            self.presented_ids.clear();
            self.hit_shapes.clear();
            self.input_region = None;
            self.presenter.invalidate_input_mask();
        }
        self.layout_buffer = if result == Submission::Presented {
            std::mem::replace(&mut self.layout, layout).icons
        } else {
            layout.icons
        };
        self.renderer.recycle_frame(frame);
        self.present_menu();
        result
    }

    /// Clips the window to what the frame actually paints.
    ///
    /// The layered window reserves hundreds of pixels of slack around the
    /// capsule for magnified icons and tooltips. A click landing in that slack
    /// reaches the dock window instead of the window underneath, and neither
    /// the layered mask nor `HTTRANSPARENT` forwards it to another process.
    pub(super) fn apply_input_region(&mut self, frame: &DockFrame) -> bool {
        let Some(bounds) = self.presenter.presented_bounds(frame) else {
            return self.set_input_region(RECT::default());
        };
        let clip_bottom = frame
            .clip_bottom
            .unwrap_or(frame.height as f32)
            .floor()
            .max(0.0);
        let rect = RECT {
            left: bounds.left().floor().max(0.0) as i32,
            top: bounds.top().floor().max(0.0) as i32,
            right: bounds.right().ceil().min(frame.width as f32) as i32,
            bottom: bounds
                .bottom()
                .ceil()
                .min(clip_bottom)
                .min(frame.height as f32) as i32,
        };
        // A fully clipped reveal starts with an empty region. Inverting
        // top/bottom here would give the invisible window a clickable strip.
        self.set_input_region(if rect.top >= rect.bottom || rect.left >= rect.right {
            RECT::default()
        } else {
            rect
        })
    }

    pub(super) fn set_input_region(&mut self, rect: RECT) -> bool {
        #[cfg(test)]
        if self.fail_input_region {
            return false;
        }
        let next = [rect.left, rect.top, rect.right, rect.bottom];
        if self.input_region == Some(next) {
            return true;
        }
        if set_window_input_region(self.hwnd, rect) {
            self.input_region = Some(next);
            return true;
        }
        false
    }
}

/// Exercise the real timer, presenter and input mask with a hidden test HWND.
/// This measures submissions, not scan-out or the latency of a visible window.
#[cfg(test)]
#[test]
#[ignore = "manual 60 second Windows Release submission benchmark"]
fn perf_hidden_dock_submissions() {
    use dock_core::geometry::Point;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;
    for gpu in [false, true] {
        crate::app::with_test_dock(20, |app| {
            app.config.appearance.gpu_acceleration = gpu;
            app.config.appearance.background_style = BackgroundStyle::LiquidGlass;
            app.config.motion.max_scale = 2.0;
            app.apply_motion_config();
            app.relayout_for_monitor(app.monitor, false);
            assert!(app.stage_frame());
            assert_eq!(app.presenter.gpu_active(), gpu);
            let mut intervals = Vec::with_capacity(8000);
            let (mut submitted, mut busy, mut failed) = (0u32, 0u32, 0u32);
            let mut last: Option<Instant> = None;
            let start = Instant::now();
            app.frames.start();
            while start.elapsed().as_secs_f64() < 30.0 {
                let timer = app
                    .frames
                    .wait_handle()
                    .expect("high precision frame timer");
                assert_eq!(unsafe { WaitForSingleObject(timer, 1000) }, WAIT_OBJECT_0);
                let instant = Instant::now();
                let now = instant.duration_since(app.animation_epoch).as_secs_f64();
                let delta = app.frames.begin_frame(instant);
                let u = (0.5 - 0.48 * (start.elapsed().as_secs_f64() * std::f64::consts::PI).cos())
                    as f32;
                let dock = app.geometry.dock_base;
                let point = Point::new(dock.x + dock.width * u, dock.center().y);
                let hover = app.hit_icon(point);
                app.motion.set_pointer(now, Some(point), hover);
                app.liquid_glint_x.set_target(u);
                app.liquid_glint_opacity.set_target(1.0);
                let _ = app.liquid_glint_x.step_outcome(delta);
                let _ = app.liquid_glint_opacity.step_outcome(delta);
                let (snapshot, layout) = app.update_motion_layout(now, delta);
                match app.present(&snapshot, layout, false) {
                    Submission::Presented => {
                        submitted += 1;
                        let at = Instant::now();
                        if let Some(prev) = last.replace(at) {
                            intervals.push(at.duration_since(prev).as_micros());
                        }
                    }
                    Submission::Busy => busy += 1,
                    Submission::Failed => failed += 1,
                }
                app.snapshot = snapshot;
                app.frames.continue_frames();
            }
            app.frames.stop();
            assert_eq!(app.presenter.gpu_active(), gpu);
            assert!(!intervals.is_empty());
            intervals.sort_unstable();
            let p = |percent: usize| {
                intervals[(intervals.len() * percent).div_ceil(100) - 1] as f64 / 1000.0
            };
            let rate = f64::from(submitted) / f64::from(submitted + busy + failed);
            let textures = app.presenter.take_texture_stats();
            println!(
                "hidden gpu={gpu} hz={} dpi={} submitted={submitted} busy={busy} failed={failed} submit_rate={rate:.4} p95_ms={:.3} p99_ms={:.3} texture_hits={}/{} upload_bytes={}",
                app.monitor.refresh_hz,
                app.monitor.dpi_scale,
                p(95),
                p(99),
                textures.hits,
                textures.requests,
                textures.upload_bytes
            );
            assert_eq!(failed, 0);
        });
    }
}
