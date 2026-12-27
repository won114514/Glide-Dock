//! Keep DWM thumbnails from showing the unobscured desktop through a Snap preview.
use super::*;
use crate::app::TIMER_SNAP_WATCH;
use dock_platform_windows::{GlassSpec, is_window_in_move_size, is_window_visible, snap_backdrop};
use std::sync::{Arc, mpsc};
use tiny_skia::Pixmap;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, SPI_GETDOCKMOVING, SPI_GETMOUSEDOCKTHRESHOLD, SPI_GETMOUSEDRAGOUTTHRESHOLD,
    SPI_GETWINARRANGING, SystemParametersInfoW,
};

#[derive(Clone, Copy, Default)]
struct SnapThresholds {
    enter_px: i32,
    leave_px: i32,
}

impl SnapThresholds {
    // Query once per drag. Windows already reports these values in pixels.
    // Win11 can draw a preview without an HWND or ARRANGMENTPREVIEW event.
    fn system(scale: f32) -> Self {
        let read = |action| {
            let mut value = 0u32;
            unsafe {
                SystemParametersInfoW(action, 0, Some((&raw mut value).cast()), Default::default())
            }
            .ok()
            .and_then(|()| i32::try_from(value).ok())
        };
        if read(SPI_GETWINARRANGING) == Some(0) || read(SPI_GETDOCKMOVING) == Some(0) {
            return Self::default();
        }
        let enter_px = read(SPI_GETMOUSEDOCKTHRESHOLD)
            .unwrap_or_else(|| (52.0 * scale).ceil() as i32)
            .max(1);
        let leave_px = read(SPI_GETMOUSEDRAGOUTTHRESHOLD)
            .unwrap_or_else(|| (112.0 * scale).ceil() as i32)
            .max(enter_px);
        Self { enter_px, leave_px }
    }
}

#[derive(Default)]
pub(in crate::app) struct SnapState {
    pub(in crate::app) moving: Option<HWND>,
    pub(in crate::app) covered: bool,
    preview: Option<HWND>,
    hint: Option<POINT>,
    thresholds: SnapThresholds,
    sample: Option<SnapSample>,
}

struct SnapSample {
    spec: GlassSpec,
    anchor: POINT,
    since: Instant,
    stage: SampleStage,
}

enum SampleStage {
    Settling,
    Pending(mpsc::Receiver<Pixmap>),
    Ready(Arc<Pixmap>),
    Unavailable,
}

impl SnapSample {
    fn matches(&self, spec: GlassSpec, p: POINT) -> bool {
        let tolerance = (12.0 * spec.dpi_scale).ceil() as u32;
        self.spec == spec
            && self.anchor.x.abs_diff(p.x).max(self.anchor.y.abs_diff(p.y)) < tolerance
    }
}

fn intersects(a: WorkArea, b: WorkArea) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

// Some builds expose the preview as a separate HWND. A hint referring to
// the actual app (or a hidden/empty surface) has no usable preview bounds.
fn preview_rect(hwnd: HWND) -> Option<WorkArea> {
    let mut r = RECT::default();
    if !is_window_visible(hwnd) || unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
        return None;
    }
    (r.right > r.left && r.bottom > r.top).then_some(WorkArea {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

fn near_snap_target(
    p: POINT,
    screen: WorkArea,
    dock: WorkArea,
    scale: f32,
    hint: Option<POINT>,
    held: bool,
    thresholds: SnapThresholds,
) -> bool {
    if p.x < screen.left || p.x >= screen.right || p.y < screen.top || p.y >= screen.bottom {
        return false;
    }
    let dip = |v: f32| (v * scale).ceil() as i32;
    let edge = if held {
        thresholds.leave_px
    } else {
        thresholds.enter_px
    };
    let top = p.y - screen.top;
    // A layout selected in the top bar can target any column.
    if top < edge
        || hint.is_some_and(|q| {
            (p.x.abs_diff(q.x).max(p.y.abs_diff(q.y)) <= dip(32.0) as u32)
                || (q.y - screen.top < dip(160.0) && top < dip(180.0))
        })
    {
        return true;
    }
    let mid = screen.left + screen.width() / 2;
    (p.x - screen.left < edge && dock.left < mid)
        || (screen.right - 1 - p.x < edge && dock.right > mid)
}

impl DockApp {
    pub(in crate::app) fn reset_snap_watch(&mut self) {
        if self.snap.moving.is_some() {
            self.kill_timer(TIMER_SNAP_WATCH);
        }
        self.discard_snap_sample();
        self.snap = SnapState::default();
    }

    pub(super) fn on_external_move_size(&mut self, hwnd: HWND, starting: bool) {
        if starting {
            if !self.persist
                || self.config.appearance.background_style != BackgroundStyle::LiquidGlass
                || hwnd.is_invalid()
                || self.own_hwnds().contains(&hwnd)
            {
                return;
            }
            self.discard_snap_sample();
            self.snap.moving = Some(hwnd);
            self.snap.thresholds = SnapThresholds::system(self.monitor.dpi_scale);
            self.snap.hint = None;
            self.snap.preview = None;
            // Only during an external move. LOCATIONCHANGE can stop while
            // the pointer is held against a screen edge.
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_SNAP_WATCH, 32, None);
            }
            self.update_snap_coverage();
            self.schedule_or_sync_live_lens(true);
        } else if self.snap.moving == Some(hwnd) {
            let covered = self.snap.covered;
            self.reset_snap_watch();
            if covered && self.desired_placement() == DockZPlacement::Desktop {
                self.sync_liquid_glass_mode(false);
            }
            self.schedule_or_sync_live_lens(true);
            // Recheck after DWM settles using the existing display debounce.
            self.on_display_state_event();
        }
    }

    pub(super) fn on_snap_preview(&mut self, hwnd: HWND) {
        // A dock shown mid-drag can miss MOVESIZESTART. Recover only for
        // an actual move loop, never from an unrelated foreground change.
        if self.snap.moving.is_none()
            && let Some(fg) = foreground_window()
            && is_window_in_move_size(fg) == Some(true)
        {
            self.on_external_move_size(fg, true);
        }
        let Some(moving) = self.snap.moving else {
            return;
        };
        self.snap.preview =
            (!hwnd.is_invalid() && hwnd != moving && !self.own_hwnds().contains(&hwnd))
                .then_some(hwnd);
        self.snap.hint = cursor_position();
        self.update_snap_coverage();
    }

    pub(in crate::app) fn on_snap_watch(&mut self) {
        let Some(moving) = self.snap.moving else {
            return;
        };
        if is_window_in_move_size(moving) == Some(false) {
            self.on_external_move_size(moving, false);
        } else {
            self.update_snap_coverage();
            self.update_snap_sample();
        }
    }

    fn discard_snap_sample(&mut self) {
        // Dropping the receiver also invalidates an in-flight sample. It can
        // never repaint after release, a layout change, or a subsequent drag.
        if self
            .snap
            .sample
            .take()
            .is_some_and(|s| matches!(s.stage, SampleStage::Ready(_)))
        {
            self.animate_background();
        }
    }

    fn can_sample_snap(&self) -> bool {
        self.snap.covered
            && self.window_visible
            && !self.dock_hidden
            && self.native_glass
            && self.config.appearance.background_style == BackgroundStyle::LiquidGlass
            && self.config.appearance.liquid_window_refraction
            && self.config.appearance.opacity > 0.0
    }

    #[cfg(test)]
    pub(in crate::app) fn snap_rim(&self) -> Option<Arc<Pixmap>> {
        self.snap_rim_for(self.layout.dock)
    }

    pub(in crate::app) fn snap_rim_for(&self, dock: dock_core::Rect) -> Option<Arc<Pixmap>> {
        let sample = self.snap.sample.as_ref()?;
        if self.can_sample_snap()
            && sample.spec == self.glass_spec_for(dock)
            && let SampleStage::Ready(rim) = &sample.stage
        {
            return Some(Arc::clone(rim));
        }
        None
    }

    fn update_snap_sample(&mut self) {
        let Some(p) = cursor_position().filter(|_| self.can_sample_snap()) else {
            self.discard_snap_sample();
            return;
        };
        let spec = self.glass_spec();
        if spec.clip_bottom_px.is_some() || self.pending_glass.is_some() {
            self.discard_snap_sample();
            return;
        }
        if self
            .snap
            .sample
            .as_ref()
            .is_none_or(|s| !s.matches(spec, p))
        {
            self.discard_snap_sample();
            self.snap.sample = Some(SnapSample {
                spec,
                anchor: p,
                since: Instant::now(),
                stage: SampleStage::Settling,
            });
            return;
        }
        let sample = self.snap.sample.as_ref().unwrap();
        let stage = match &sample.stage {
            SampleStage::Settling if sample.since.elapsed() >= Duration::from_millis(150) => {
                // One read per settled position, never a screen capture loop.
                let rect = WorkArea {
                    left: spec.x,
                    top: spec.y,
                    right: spec.x + spec.width as i32,
                    bottom: spec.y + spec.height as i32,
                };
                let own = self.own_hwnds();
                let excluded: Vec<_> = own.into_iter().map(|w| w.0 as usize).collect();
                let theme = self.theme;
                let (tx, rx) = mpsc::channel();
                let job = std::thread::Builder::new()
                    .name("glide-snap".into())
                    .spawn(move || {
                        #[cfg(test)]
                        eprintln!("sample requested {rect:?}");
                        let own: Vec<_> = excluded.into_iter().map(|id| HWND(id as _)).collect();
                        let Some(size) = tiny_skia::IntSize::from_wh(spec.width, spec.height)
                        else {
                            return;
                        };
                        if let Some(pixels) = snap_backdrop::sample(rect, &own)
                            && let Some(image) = Pixmap::from_vec(pixels, size)
                            && let Some(rim) = dock_render::refract_snap_rim(
                                &image,
                                spec.radius,
                                spec.dpi_scale,
                                theme,
                                spec.opacity,
                            )
                        {
                            let _ = tx.send(rim);
                        }
                    });
                if job.is_ok() {
                    SampleStage::Pending(rx)
                } else {
                    SampleStage::Unavailable
                }
            }
            SampleStage::Pending(rx) => match rx.try_recv() {
                Ok(rim) => {
                    self.animate_background();
                    SampleStage::Ready(Arc::new(rim))
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    #[cfg(test)]
                    eprintln!("no sample");
                    SampleStage::Unavailable
                }
            },
            _ => return,
        };
        self.snap.sample.as_mut().unwrap().stage = stage;
    }

    pub(super) fn update_snap_coverage(&mut self) {
        if self.snap.moving.is_none() {
            return;
        }
        let dock = self.dock_rest_screen_rect();
        // The event HWND can be the top layout picker, not the shaded target.
        // An unrelated rectangle must never override a valid edge detection.
        let covered = self
            .snap
            .preview
            .and_then(preview_rect)
            .is_some_and(|rect| intersects(rect, dock))
            || cursor_position().is_some_and(|p| {
                near_snap_target(
                    p,
                    self.monitor.screen,
                    dock,
                    self.monitor.dpi_scale,
                    self.snap.hint,
                    self.snap.covered,
                    self.snap.thresholds,
                )
            });
        if !covered {
            self.snap.hint = None;
            self.snap.preview = None;
        }
        self.set_snap_covered(covered);
    }

    fn set_snap_covered(&mut self, covered: bool) {
        if self.snap.covered == covered {
            return;
        }
        self.snap.covered = covered;
        self.discard_snap_sample();
        tracing::info!(
            covered,
            enter_px = self.snap.thresholds.enter_px,
            leave_px = self.snap.thresholds.leave_px,
            "liquid glass snap preview"
        );
        if covered {
            self.clear_lens_sync_timer();
            if let Some(glass) = &mut self.glass {
                glass.clear_live_lens();
            }
        }
        if self.desired_placement() == DockZPlacement::Desktop {
            self.sync_liquid_glass_mode(false);
        }
        if !covered {
            self.schedule_or_sync_live_lens(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A real move loop exercises WinEvent delivery, including systems where
    // the compositor never announces the arrangement preview itself.
    #[test]
    #[ignore = "Drag a window to the right edge, retreat partway and release within 15 s"]
    fn live_right_edge_drag() {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
        crate::app::with_test_dock(1, |app| {
            app.persist = true;
            app.window_visible = true;
            app.native_glass = true;
            app.config.appearance.liquid_window_refraction = true;
            app.config.appearance.opacity = 0.65;
            app.config.appearance.layer = DockLayer::Topmost;
            app.config.appearance.background_style = BackgroundStyle::LiquidGlass;
            let screen = app.monitor.screen;
            let base = app.geometry.dock_base;
            app.window_origin = (
                screen.left + screen.width() / 2 - (base.x + base.width / 2.0).round() as i32,
                screen.bottom - (base.y + base.height).round() as i32 - 55,
            );
            let started = Instant::now();
            let mut observed = false;
            let mut refracted = false;
            let mut last = None;
            while started.elapsed() < Duration::from_secs(15) {
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if msg.hwnd == app.hwnd
                        && matches!(
                            msg.message,
                            WM_APP_MOVE_SIZE
                                | WM_APP_DISPLAY_STATE
                                | WM_APP_SNAP_PREVIEW
                                | WM_TIMER
                        )
                    {
                        app.handle_message(msg.hwnd, msg.message, msg.wParam, msg.lParam);
                    }
                }
                if let Some(pos) = cursor_position() {
                    let distance = screen.right - 1 - pos.x;
                    let state = (distance, app.snap.moving.is_some(), app.snap.covered);
                    if Some(state) != last && (state.1 || observed) {
                        eprintln!("edge_px={distance} moving={} covered={}", state.1, state.2);
                    }
                    last = Some(state);
                    observed |= app.snap.covered;
                    if !refracted && app.snap_rim().is_some() {
                        eprintln!("composited rim ready");
                        refracted = true;
                    }
                    if observed && app.snap.moving.is_none() {
                        assert!(!app.snap.covered);
                        assert!(app.snap_rim().is_none());
                        assert!(refracted, "no composited rim received during preview");
                        return;
                    }
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            panic!("did not observe a complete snap preview and release");
        });
    }

    #[test]
    fn preview_cancels_pending_lens_and_recovers_after_move_or_style_change() {
        crate::app::with_test_dock(1, |app| {
            app.persist = true;
            app.window_visible = true;
            app.native_glass = true;
            app.config.appearance.layer = DockLayer::Topmost;
            app.config.appearance.background_style = BackgroundStyle::LiquidGlass;
            let moving = HWND(0x1234 as *mut c_void);
            app.snap.moving = Some(moving);
            app.sync_live_lens();
            assert!(app.last_lens_sync.is_some());
            app.lens_sync_timer = true;
            app.set_snap_covered(true);
            assert!(!app.lens_sync_timer);
            assert!(!app.is_live_liquid_lens_active());
            app.last_lens_sync = None;
            app.on_timer(TIMER_LENS_SYNC);
            assert!(app.last_lens_sync.is_none());
            app.on_external_move_size(HWND(0x5678 as *mut c_void), false);
            assert!(app.snap.covered);
            app.on_external_move_size(moving, false);
            assert!(app.snap.moving.is_none());
            assert!(app.is_live_liquid_lens_active());
            assert!(app.last_lens_sync.is_some());
            app.snap.moving = Some(moving);
            app.set_snap_covered(true);
            app.config.appearance.background_style = BackgroundStyle::Frosted;
            app.refresh_glass_state();
            assert!(!app.snap.covered && app.snap.moving.is_none());
        });
    }

    #[test]
    fn snap_targets_track_monitor_edges_layout_bar_and_release() {
        let screen = WorkArea {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let dock = WorkArea {
            left: -1400,
            top: 940,
            right: -520,
            bottom: 1040,
        };
        let thresholds = SnapThresholds {
            enter_px: 64,
            leave_px: 138,
        };
        let hit = |x, y, hint, held| {
            near_snap_target(POINT { x, y }, screen, dock, 1.25, hint, held, thresholds)
        };
        assert!(!hit(-960, 450, None, false));
        assert!(hit(-960, 2, None, false));
        assert!(hit(-1920, 700, None, false));
        assert!(hit(-1, 1079, None, false));
        assert!(!hit(0, 0, None, true));
        assert!(!hit(-960, 100, None, false));
        let hint = Some(POINT { x: -950, y: 10 });
        assert!(hit(-800, 100, hint, true));
        assert!(!hit(-800, 420, hint, true));
        assert!(intersects(screen, dock));
        assert!(!intersects(
            WorkArea {
                bottom: dock.top,
                ..screen
            },
            dock
        ));
    }

    #[test]
    fn right_snap_remains_covered_at_screenshot_position_without_shell_hint() {
        let screen = WorkArea {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        let dock = WorkArea {
            left: 771,
            top: 1274,
            right: 1787,
            bottom: 1385,
        };
        let thresholds = SnapThresholds {
            enter_px: 64,
            leave_px: 138,
        };
        let mut held = false;
        // Approach, touch the edge, retreat to x=2474, then leave the preview.
        for (x, expected) in [
            (2474, false),
            (2499, true),
            (2559, true),
            (2474, true),
            (2434, true),
            (2420, false),
            (2474, false),
        ] {
            held = near_snap_target(
                POINT { x, y: 266 },
                screen,
                dock,
                1.25,
                None,
                held,
                thresholds,
            );
            assert_eq!(held, expected, "x={x}");
        }
    }
}
