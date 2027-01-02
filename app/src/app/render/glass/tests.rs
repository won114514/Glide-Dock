use super::*;

#[test]
fn refraction_is_independent_of_window_placement() {
    use dock_core::DockLayer;
    crate::app::with_test_dock(3, |app| {
        for layer in [DockLayer::Topmost, DockLayer::Dynamic, DockLayer::Desktop] {
            app.config.appearance.layer = layer;
            for (live, precise) in [(false, false), (false, true), (true, false), (true, true)] {
                app.config.appearance.liquid_window_refraction = live;
                app.config.appearance.precise_liquid_refraction = precise;
                app.config.appearance.background_style = BackgroundStyle::LiquidGlass;
                assert!(app.wants_native_glass());
                assert_eq!(app.refraction(), (live, live && precise));
                app.config.appearance.background_style = BackgroundStyle::Crystal;
                assert!(app.wants_native_glass());
                assert_eq!(app.refraction(), (false, false));
                app.config.appearance.background_style = BackgroundStyle::LiquidLite;
                assert!(!app.wants_native_glass());
            }
        }
    });
}

/// Exercise the real layered hit mask, upper DComp surface, and lower backdrop.
/// This is an opt-in desktop test. It samples only our own synthetic pattern,
/// requires an unobstructed desktop, and saves no images.
#[test]
#[ignore = "visible compositor test on Windows 11 with hardware acceleration"]
fn probe_live_single_window() {
    use dock_core::{Color, Rect};
    use dock_platform_windows::{register_class, wide};
    use dock_render::{DrawCommand, HitShape};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetDC, GetPixel, HGDIOBJ,
        InvalidateRect, PAINTSTRUCT, ReleaseDC, UpdateWindow,
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
        HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
        SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, TranslateMessage, WM_PAINT, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP, WindowFromPoint,
    };
    use windows::core::PCWSTR;
    unsafe extern "system" fn pattern(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg != WM_PAINT {
            return unsafe { DefWindowProcW(hwnd, msg, w, l) };
        }
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let split = 260
                + windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                ) as i32;
            for (left, top, right, bottom, color) in [
                (0, 0, split, 200, 0x00eb_b410),
                (split, 0, 520, 200, 0x0020_78f5),
                (124, 69, 184, 89, 0x0028_1814),
                (88, 60, 126, 120, 0x0014_aaf0),
                // A horizontal seam 24 pixels inside the top edge. The
                // vertical seam alone cannot distinguish focus from bending.
                (348, 0, 520, 84, 0x00eb_b410),
            ] {
                let brush = CreateSolidBrush(COLORREF(color));
                let _ = FillRect(
                    dc,
                    &RECT {
                        left,
                        top,
                        right,
                        bottom,
                    },
                    brush,
                );
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            let _ = EndPaint(hwnd, &ps);
        }
        LRESULT(0)
    }
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let name = "GlideDock.GlassFixture";
    let instance = register_class(name, Some(pattern)).unwrap();
    let class = wide(name);
    // Keep the two test windows together, away from shell overlays, and
    // avoid adding the background to the taskbar while sampling it.
    let xy = unsafe {
        (
            (GetSystemMetrics(SM_CXSCREEN) - 520) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - 200) / 2,
        )
    };
    let top = |hwnd| unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            xy.0,
            xy.1,
            520,
            200,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .unwrap();
        let _ = UpdateWindow(hwnd);
    };
    let bg = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            xy.0,
            xy.1,
            520,
            200,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap()
    };
    let gpu = true;
    crate::app::with_test_dock(1, |app| {
        let hwnd = app.hwnd;
        set_bounds(hwnd, xy.0, xy.1, 520, 200, false);
        let rect = Rect::new(60., 60., 400., 80.);
        let spec = GlassSpec {
            x: xy.0 + 60,
            y: xy.1 + 60,
            width: 400,
            height: 80,
            style: BackgroundStyle::Frosted,
            opacity: 0.78,
            radius: 24.,
            dark: true,
            dpi_scale: 1.,
            clip_bottom_px: None,
        };
        let mut glass =
            GlassBackdrop::for_frame_with_refraction(hwnd, spec, gpu, true, false).expect("attach");
        assert_eq!(glass.popup_hwnd(), None);
        let mut frame = DockFrame::new(520, 200);
        frame.interactive_dock_backdrop = Some((rect, 24.));
        frame.hit_shapes.push(HitShape { rect, radius: 24. });
        frame.commands.push(DrawCommand::Fill {
            rect: Rect::new(290., 60., 40., 70.),
            radius: 0.,
            color: Color::rgb(16, 240, 16),
        });
        assert_eq!(
            app.presenter
                .present_before_show(&mut app.renderer, &frame, &[], gpu, 60),
            Submission::Presented
        );
        assert_eq!(app.presenter.gpu_active(), gpu);
        glass.set_visible(true);
        // Creating the presenter may take several frames. Show the fixture
        // only once both windows are ready so nothing slips between them.
        top(bg);
        top(hwnd);
        let point = |x, y| POINT {
            x: xy.0 + x,
            y: xy.1 + y,
        };
        let sample = |x, y| unsafe {
            let p = point(x, y);
            assert_eq!(
                WindowFromPoint(p),
                if !(60..460).contains(&x) || !(60..140).contains(&y) {
                    bg
                } else {
                    hwnd
                },
                "test surface obscured or hit mask incorrect at {x},{y}"
            );
            let dc = GetDC(None);
            let color = GetPixel(dc, p.x, p.y).0;
            let _ = ReleaseDC(None, dc);
            (color as u8, (color >> 8) as u8, (color >> 16) as u8)
        };
        let pump = |glass: &GlassBackdrop| unsafe {
            for _ in 0..8 {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
                glass.flush();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        for style in [BackgroundStyle::Frosted, BackgroundStyle::Crystal] {
            assert!(glass.update(GlassSpec { style, ..spec }));
            pump(&glass);
            let icon = sample(310, 100);
            let icon_top = sample(310, 61);
            let outer = sample(30, 97);
            let rim = sample(145, 61);
            let core = sample(145, 97);
            let step = i32::from(sample(262, 96).0) - i32::from(sample(257, 96).0);
            println!(
                "gpu={gpu} style={style:?} icon={icon:?} top={icon_top:?} outside={outer:?} rim={rim:?} core={core:?} contrast={step}"
            );
            for (r, g, b) in [icon, icon_top] {
                assert!(
                    r < 50 && g > 210 && b < 50,
                    "foreground obscured by {style:?}"
                );
            }
            assert!(
                outer.2 > 210 && outer.0 < 40,
                "backdrop escaped the capsule"
            );
            assert!(
                core.2 < outer.2 && step.abs() < 85,
                "missing tint/blur for {style:?}"
            );
        }
        // At low tint strength the actual blur must still cover every pixel.
        let liquid = GlassSpec {
            style: BackgroundStyle::LiquidGlass,
            opacity: 0.2,
            dpi_scale: 1.25,
            ..spec
        };
        assert!(glass.update(liquid));
        let mut profile = Vec::new();
        for enabled in [false, true, false] {
            assert!(glass.set_refraction(enabled, false));
            assert!(glass.set_refraction(enabled, false));
            pump(&glass);
            assert_eq!(glass.popup_hwnd(), None);
            let marker = sample(310, 100);
            let cool = sample(202, 100);
            let warm = sample(404, 127);
            let detail = sample(262, 96).0.abs_diff(sample(257, 96).0);
            let span = sample(284, 96).0.abs_diff(sample(235, 96).0);
            let ramp: Vec<_> = (206..=286).step_by(5).map(|x| sample(x, 96).0).collect();
            let lip = [62, 72, 100].map(|y| sample(405, y).0);
            println!(
                "red channel from rim to centre={lip:?}, background={:?}, marker={marker:?}",
                sample(405, 32)
            );
            if enabled {
                assert!(
                    lip[0] > lip[1].saturating_add(15) && lip[2] > lip[1].saturating_add(20),
                    "horizontal seam did not bend back at the rim"
                );
            } else {
                assert!(
                    lip[0] <= lip[1].saturating_add(3) && lip[1] < lip[2],
                    "disabled lens retained a bent edge"
                );
            }
            println!(
                "liquid 125% opacity=0.2 refraction={enabled} marker={marker:?} blue={cool:?} orange={warm:?} edge={detail} span={span} ramp={ramp:?}"
            );
            assert!(
                marker.1 > 210 && marker.0 < 50,
                "liquid filter covered foreground"
            );
            assert!(
                cool.2 > cool.0.saturating_add(90) && warm.0 > warm.2.saturating_add(90),
                "dominant colour lost"
            );
            assert!(
                detail < 50,
                "unfiltered background leaked through the glass"
            );
            assert!(
                ramp.windows(2)
                    .all(|p| p[0].abs_diff(p[1]) < 35 && p[0] <= p[1].saturating_add(2)),
                "discontinuity in the filtered ramp"
            );
            profile.push(span);
        }
        assert!(
            profile[1] > profile[0].saturating_add(3),
            "lens did not recover contrast between colour patches"
        );
        assert!(
            profile[0].abs_diff(profile[2]) <= 2,
            "disabling the lens did not restore uniform blur"
        );
        assert!(glass.set_refraction(true, true));
        pump(&glass);
        let lip = [62, 72, 100].map(|y| sample(405, y).0);
        println!("precise compositor rim to centre={lip:?}");
        assert!(sample(310, 100).1 > 210, "lens obscured the foreground");
        let before = sample(405, 62);
        assert!(lip[0] > lip[1].saturating_add(15) && lip[2] > lip[1].saturating_add(20));
        assert_eq!(glass.popup_hwnd(), None);
        // The compositor must follow a moving source without a Dock
        // submission, a source enumeration, or a refresh timer.
        let mut response: Vec<u8> = Vec::new();
        for (dx, shift) in [(0, 0), (36, 0), (0, 0), (0, 36), (0, 0)] {
            unsafe {
                SetWindowPos(
                    bg,
                    None,
                    xy.0 + dx,
                    xy.1,
                    520,
                    200,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .unwrap();
                windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    bg,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    shift as isize,
                );
                // The synthetic GDI fixture has no application paint loop.
                // Redraw its own surface at the new position.
                let _ = InvalidateRect(Some(bg), None, false);
                let _ = UpdateWindow(bg);
            }
            // DWM publishes the underlying HWND and the sampled backdrop
            // asynchronously. Wait for both, with a bounded test timeout.
            let settled = (0..5).find_map(|_| {
                pump(&glass);
                let red = sample(260, 96).0;
                let source = sample(260, 32).0;
                println!("source move dx={dx} paint={shift} underlying={source} filtered={red}");
                let ready = if dx == 0 && shift == 0 {
                    source > 220
                        && response
                            .first()
                            .is_none_or(|first| first.abs_diff(red) <= 2)
                } else {
                    source < 40 && response[0] > red.saturating_add(30)
                };
                ready.then_some(red)
            });
            response.push(settled.expect("live backdrop did not follow its source"));
        }
        println!("moving background red channel at fixed point={response:?}");
        let after = sample(405, 62);
        assert!(
            before
                .0
                .abs_diff(after.0)
                .max(before.1.abs_diff(after.1))
                .max(before.2.abs_diff(after.2))
                <= 2,
            "restored background left a colour cast"
        );
        assert!(glass.update(GlassSpec {
            x: spec.x + 40,
            width: 330,
            clip_bottom_px: Some(48),
            ..liquid
        }));
        pump(&glass);
        // The original click mask has alpha 1, which can darken a channel by 1.
        let clear = |x, y| {
            let (r, g, b) = sample(x, y);
            let (rr, gg, bb) = sample(30, 97);
            r.abs_diff(rr).max(g.abs_diff(gg)).max(b.abs_diff(bb)) <= 2
        };
        assert!(clear(80, 97), "old edge not cleared");
        assert!(clear(145, 122), "bottom clip ignored");
        assert!(!clear(145, 97), "new backdrop missing");
        glass.set_visible(false);
        pump(&glass);
        assert!(clear(145, 97), "hidden backdrop still visible");
        drop(glass);
        assert!(dock_platform_windows::is_window(hwnd));
    });
    unsafe {
        DestroyWindow(bg).unwrap();
        let _ = SetThreadDpiAwarenessContext(previous);
    }
}

#[test]
#[ignore = "needs Windows 11 and a hardware-accelerated desktop"]
fn probe_live_single_window_lifecycle() {
    use dock_core::models::RenderMode;
    use dock_platform_windows::is_window;
    use windows::Win32::Foundation::HWND;
    fn stage(app: &mut DockApp) {
        assert!(
            (0..8).any(|_| {
                if app.stage_frame() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(17));
                false
            }),
            "no frame reached the compositor"
        );
    }
    fn check(app: &DockApp, gpu: bool, popup: bool) -> Option<HWND> {
        let backdrop = app.glass.as_ref().expect("native material");
        assert!(backdrop.is_valid());
        assert!(app.native_glass && app.pending_glass.is_none() && !app.retire_glass);
        assert_eq!(app.presenter.gpu_active(), gpu);
        assert_eq!(backdrop.style(), app.config.appearance.background_style);
        assert_eq!(backdrop.popup_hwnd().is_some(), popup);
        assert_eq!(
            app.own_hwnds().iter().filter(|h| **h == app.hwnd).count(),
            1
        );
        assert!(is_window(app.hwnd));
        backdrop.popup_hwnd()
    }
    crate::app::with_test_dock(2, |app| {
        app.config.appearance.render_mode = RenderMode::Auto;
        app.config.appearance.background_style = BackgroundStyle::Frosted;
        assert!(app.reveal_window());
        check(app, true, false);
        app.config.appearance.render_mode = RenderMode::Cpu;
        app.fail_input_region = true;
        assert!(!app.stage_frame());
        let hidden = app
            .pending_glass
            .as_ref()
            .and_then(GlassBackdrop::popup_hwnd)
            .unwrap();
        assert!(
            !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hidden) }.as_bool()
        );
        app.fail_input_region = false;
        stage(app);
        let compat = check(app, false, true).unwrap();
        assert_eq!(compat, hidden, "retry recreated the pending host");
        assert!(is_window(compat));
        app.config.appearance.render_mode = RenderMode::Gpu;
        stage(app);
        check(app, true, false);
        assert!(!is_window(compat));
        app.set_background_style(BackgroundStyle::Crystal);
        stage(app);
        check(app, true, false);
        app.finish_hide();
        assert!(app.reveal_window());
        check(app, true, false);

        assert!(!app.persist);
        app.set_background_style(BackgroundStyle::LiquidGlass);
        stage(app);
        check(app, true, false);
        app.config.appearance.render_mode = RenderMode::Cpu;
        stage(app);
        let liquid = check(app, false, true).unwrap();
        app.config.appearance.render_mode = RenderMode::Gpu;
        stage(app);
        check(app, true, false);
        assert!(!is_window(liquid));
        app.set_background_style(BackgroundStyle::Crystal);
        stage(app);
        check(app, true, false);

        // A newer style can supersede an unpresented compatibility window.
        app.set_background_style(BackgroundStyle::LiquidGlass);
        assert!(app.sync_backdrop_backend(false));
        let staged = app
            .pending_glass
            .as_ref()
            .and_then(GlassBackdrop::popup_hwnd)
            .unwrap();
        app.set_background_style(BackgroundStyle::Transparent);
        stage(app);
        assert!(!is_window(staged));
        assert!(!app.native_glass && app.glass.is_none() && app.pending_glass.is_none());
        assert!(is_window(app.hwnd));
        app.set_background_style(BackgroundStyle::Frosted);
        stage(app);
        check(app, true, false);
        app.presenter.force_cpu_fallback("exercise device loss");
        assert!(!app.presenter.hardware_available());
        assert!(
            app.presenter.gpu_active(),
            "detached before the replacement frame"
        );
        // A rejected replacement must preserve the last usable foreground.
        assert_eq!(
            app.presenter
                .present(&mut app.renderer, &DockFrame::new(0, 0), &[], true),
            Submission::Failed
        );
        assert!(
            app.presenter.gpu_active(),
            "detached on failed software frame"
        );
        stage(app);
        check(app, false, true);
    });
}

/// The existing debug fault hooks affect the entire process. Run in a
/// dedicated test process with GLIDE_DOCK_GPU_TEST_FAULT=init, present,
/// or busy_all. No changes to process-global environment from the test.
#[cfg(debug_assertions)]
#[test]
#[ignore = "isolated GPU failure injection on Windows 11"]
fn probe_live_backdrop_fallback() {
    use dock_core::models::RenderMode;
    let fault = std::env::var("GLIDE_DOCK_GPU_TEST_FAULT").expect("set the injected GPU fault");
    assert!(matches!(fault.as_str(), "init" | "present" | "busy_all"));
    crate::app::with_test_dock(2, |app| {
        app.config.appearance.render_mode = RenderMode::Gpu;
        app.config.appearance.background_style = BackgroundStyle::Crystal;
        assert!(app.reveal_window());
        if fault == "present" {
            assert!(app.presenter.gpu_active());
            assert!(app.glass.as_ref().unwrap().popup_hwnd().is_none());
            assert!((0..8).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(17));
                app.stage_frame()
            }));
        }
        assert!(!app.presenter.gpu_active());
        assert_eq!(app.presenter.hardware_available(), fault == "busy_all");
        let popup = app
            .glass
            .as_ref()
            .and_then(GlassBackdrop::popup_hwnd)
            .expect("compatibility window");
        assert!(app.native_glass && app.pending_glass.is_none() && !app.retire_glass);
        assert!(dock_platform_windows::is_glass_immediately_below(
            app.hwnd, popup
        ));
        if fault == "busy_all" {
            // Another attempt at GPU promotion is busy. The staged underlay
            // must not replace the still-working CPU window.
            assert!(!app.stage_frame());
            assert!(
                app.pending_glass
                    .as_ref()
                    .is_some_and(|g| g.popup_hwnd().is_none())
            );
        }
        app.config.appearance.render_mode = RenderMode::Cpu;
        assert!(app.stage_frame());
        assert!(app.pending_glass.is_none());
        assert_eq!(
            app.glass.as_ref().and_then(GlassBackdrop::popup_hwnd),
            Some(popup)
        );
    });
}
