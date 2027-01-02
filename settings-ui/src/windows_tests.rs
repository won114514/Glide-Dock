//! Native renderer checks. All state is synthetic and IPC goes to a closed channel.
use crate::{
    fonts::text_runs,
    panel::{Action, Kind, Panel},
    preview::fixture,
    session::Session,
    settings::{Edit, Page},
};
use dock_core::fonts::{FOLLOW_ZH_FONT_ID, FontCatalogEntry, FontLanguage, SYSTEM_FONT_ID};
use gpui::{AppContext, AsyncApp, WindowHandle, px};
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::mpsc, time::Duration};

#[test]
#[ignore = "requires a Windows desktop, D3D11, SimHei and Consolas"]
fn hidden_settings_transitions_and_fonts() -> anyhow::Result<()> {
    let result = Rc::new(RefCell::new(None));
    let out = result.clone();
    crate::application()?.run(move |cx| {
        cx.spawn(async move |cx| {
            *out.borrow_mut() = Some(exercise(cx).await);
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    result
        .take()
        .expect("GPUI exited before the rendering test finished")
}

async fn exercise(cx: &mut AsyncApp) -> anyhow::Result<()> {
    let mut data = fixture();
    data.values.motion.enabled = true;
    data.values.motion.respect_reduced_motion = false;
    let state = cx.new(|_| Session::new(data, mpsc::channel().0, false));
    let session = state.clone();
    let options = cx.update(|app| Kind::Settings.options(state.read(app), app, true));
    let target = options.window_bounds.unwrap().get_bounds().size;
    let handle = cx
        .open_window(options, move |w, cx| {
            cx.new(|cx| Panel::new(session, Kind::Settings, w, cx))
        })
        .await?;
    resize(cx, handle, target).await?;
    settle(cx, handle, false).await?;
    for (index, action) in [
        Action::Page(Page::Motion),
        Action::Edit(Edit::Reduced(true)),
        Action::Advanced,
        Action::Advanced,
    ]
    .into_iter()
    .enumerate()
    {
        handle.update(cx, |panel, w, cx| {
            panel.session.update(cx, |s, _| s.motion = true);
            panel.act(action, w, cx)
        })?;
        settle(cx, handle, true).await?;
        if index == 0 {
            click_menu(cx, handle, "悬停动效")?;
            settle(cx, handle, true).await?;
            if let Some(dir) = std::env::var_os("GLIDE_SETTINGS_TEST_OUTPUT") {
                let dir = PathBuf::from(dir);
                std::fs::create_dir_all(&dir)?;
                let frame = cx.update_window(handle.into(), |_, w, _| w.render_to_image())??;
                frame.save(dir.join("hover-list.png"))?;
            }
            handle.update(cx, |p, w, cx| p.act(Action::Back, w, cx))?;
        }
    }
    if let Some(dir) = std::env::var_os("GLIDE_SIDEBAR_FRAMES") {
        sidebar_frames(cx, handle, PathBuf::from(dir))?;
        settle(cx, handle, false).await?;
    }
    // Track the highlight itself as it glides past the group divider.
    for page in [
        Page::Behavior,
        Page::Motion,
        Page::Diagnostics,
        Page::Support,
        Page::Appearance,
    ] {
        let start = handle.update(cx, |_, w, app| {
            crate::tests::rail_center(w, state.read(app).theme()).expect("initial highlight")
        })?;
        handle.update(cx, |p, w, cx| p.act(Action::Page(page), w, cx))?;
        let positions = settle(cx, handle, true).await?;
        let end = handle.update(cx, |_, w, app| {
            crate::tests::rail_center(w, state.read(app).theme()).expect("final highlight")
        })?;
        let at_endpoint = |y: &f32| (*y - start).abs() <= 0.5 || (*y - end).abs() <= 0.5;
        anyhow::ensure!(
            positions.iter().any(|y| !at_endpoint(y)),
            "skipped rail glide {page:?}"
        );
        for pair in positions.windows(2) {
            anyhow::ensure!(
                (pair[1] - pair[0]) * (end - start).signum() >= -0.5,
                "rail reversed: {pair:?}"
            );
        }
        anyhow::ensure!((positions.last().unwrap() - end).abs() <= 0.5);
    }
    check_native_wheel(cx, handle).await?;
    state.update(cx, |s, cx| {
        s.motion = false;
        s.d.values.motion.respect_reduced_motion = true;
        cx.notify()
    });
    handle.update(cx, |p, w, cx| p.act(Action::Page(Page::General), w, cx))?;
    cx.update_window(handle.into(), |_, w, cx| w.draw(cx).clear(cx))?;
    anyhow::ensure!(!handle.update(cx, |p, _, _| p.motion.is_active())?);
    handle.update(cx, |p, w, cx| p.act(Action::Page(Page::Appearance), w, cx))?;
    for dark in [true, false] {
        state.update(cx, |s, cx| {
            s.d.system_dark = dark;
            cx.notify();
        });
        settle(cx, handle, false).await?;
        check_close_hover(cx, handle, dark).await?;
        check_scrolling_header(cx, handle, dark).await?;
        check_menu_backdrop(cx, handle, dark).await?;
    }
    if let Some(dir) = std::env::var_os("GLIDE_SETTINGS_TEST_OUTPUT") {
        handle.update(cx, |p, w, cx| p.act(Action::Page(Page::About), w, cx))?;
        cx.update_window(handle.into(), |_, w, cx| w.draw(cx).clear(cx))?;
        handle.update(cx, |p, _, cx| {
            p.scroll.scroll_to_bottom();
            cx.notify();
        })?;
        // Finish scroll layout and its deferred hover update before moving the mouse.
        settle(cx, handle, false).await?;
        cx.update_window(handle.into(), |_, w, app| {
            let position = crate::tests::take_trigger(Page::Support.title()).center();
            w.dispatch_event(
                gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position,
                    ..Default::default()
                }),
                app,
            );
        })?;
        settle(cx, handle, false).await?;
        let frame = cx.update_window(handle.into(), |_, w, _| w.render_to_image())??;
        let dir = PathBuf::from(dir);
        frame.save(dir.join("about-links.png"))?;
        resize(cx, handle, gpui::size(px(380.), px(660.))).await?;
        for (page, file) in [
            (Page::About, "about-narrow.png"),
            (Page::Support, "support-narrow.png"),
        ] {
            handle.update(cx, |p, w, cx| {
                p.act(Action::Page(page), w, cx);
            })?;
            settle(cx, handle, false).await?;
            let frame = cx.update_window(handle.into(), |_, w, _| w.render_to_image())??;
            frame.save(dir.join(file))?;
        }
        resize(cx, handle, target).await?;
    }
    // The catalog contains deliberately inaccurate family names. Match the actual files.
    let mut chinese = fixture().available_fonts[0].clone();
    chinese.id = "local-zh".into();
    chinese.files = vec!["simhei.ttf".into()];
    let mut latin = chinese.clone();
    latin.id = "local-latin".into();
    latin.files = vec!["consola.ttf".into()];
    latin.language = FontLanguage::En;
    state.update(cx, |s, _| s.d.available_fonts = vec![chinese, latin]);
    for (en, expected) in [
        ("local-latin", "Consolas"),
        (SYSTEM_FONT_ID, "Segoe UI"),
        (FOLLOW_ZH_FONT_ID, "SimHei"),
        ("local-latin", "Consolas"),
    ] {
        state.update(cx, |s, cx| {
            Edit::Chinese("local-zh".into()).apply(&mut s.d);
            Edit::English(en.into()).apply(&mut s.d);
            s.load_fonts(cx, system_files);
        });
        let mut matched = false;
        for _ in 0..100 {
            cx.background_executor()
                .timer(Duration::from_millis(15))
                .await;
            matched = cx.update_window(handle.into(), |_, w, app| {
                let text = "中文Dock";
                let runs = text_runs(text, w.text_style().to_run(text.len()), app);
                if runs[0].font.family != "SimHei" || runs.last().unwrap().font.family != expected {
                    return false;
                }
                let system = w.text_system();
                let line = system.shape_line(text.into(), px(14.), &runs, None);
                let zh = system.resolve_font(&gpui::font("SimHei"));
                let en = system.resolve_font(&gpui::font(expected.to_string()));
                line.runs.first().is_some_and(|r| r.font_id == zh)
                    && line.runs.last().is_some_and(|r| r.font_id == en)
                    && ((zh == en) == (expected == "SimHei"))
            })?;
            if matched {
                break;
            }
        }
        anyhow::ensure!(
            matched,
            "incorrect rendered family for Chinese + {expected}"
        );
    }
    // Drive Close through its client hit area instead of bypassing the
    // title bar when tearing down this hidden test window.
    cx.update_window(handle.into(), |_, w, app| {
        use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
        w.draw(app).clear(app);
        let position = gpui::point(w.viewport_size().width - px(23.), px(24.));
        let button = MouseButton::Left;
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
    })?;
    anyhow::ensure!(
        handle.update(cx, |_, _, _| ()).is_err(),
        "settings close button did not close window"
    );
    Ok(())
}

fn system_files(entry: &FontCatalogEntry) -> Vec<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
    entry.files.iter().map(|name| dir.join(name)).collect()
}

fn click_menu(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    name: &'static str,
) -> anyhow::Result<()> {
    click_trigger(cx, handle, name)?;
    anyhow::ensure!(
        handle.update(cx, |p, _, _| p
            .menu
            .as_ref()
            .is_some_and(|m| m.name == name))?,
        "{name} menu did not open"
    );
    Ok(())
}

fn click_trigger(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    name: &'static str,
) -> anyhow::Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    cx.update_window(handle.into(), |_, w, app| {
        let position = crate::tests::take_trigger(name).center();
        let button = MouseButton::Left;
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
    })?;
    Ok(())
}

// Replay pointer events at 60 Hz. Include a reversal before the previous
// glide finishes, and end on the starting row for a seamless loop.
fn sidebar_frames(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    dir: PathBuf,
) -> anyhow::Result<()> {
    use gpui::{MouseMoveEvent, PlatformInput};
    std::fs::create_dir_all(&dir)?;
    let scale = handle.update(cx, |_, w, _| w.scale_factor())?;
    let physical = |v: f32| (v * scale).round() as u32;
    let top = physical(f32::from(crate::tests::take_trigger(Page::General.title()).top()) - 8.);
    let bottom = physical(f32::from(crate::tests::take_trigger(Page::About.title()).bottom()) + 8.);
    let width = physical(crate::theme::RAIL);
    cx.update_window(handle.into(), |_, w, app| w.draw(app).clear(app))?;
    let mut frame = 0;
    for (page, hover, after) in [
        (Page::About, 12, 18),
        (Page::General, 9, 4),
        (Page::Diagnostics, 3, 16),
        (Page::Motion, 9, 16),
    ] {
        for i in 0..hover + after {
            handle.update(cx, |p, _, cx| {
                p.preview_dt = Some(Duration::from_secs(1) / 60);
                cx.notify();
            })?;
            if i == 0 {
                cx.update_window(handle.into(), |_, w, app| {
                    let position = crate::tests::take_trigger(page.title()).center();
                    w.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position,
                            ..Default::default()
                        }),
                        app,
                    );
                })?;
            } else if i == hover {
                click_trigger(cx, handle, page.title())?;
                anyhow::ensure!(
                    handle.update(cx, |p, _, _| p.page == page)?,
                    "missed {page:?}"
                );
            }
            let image = cx.update_window(handle.into(), |_, w, app| {
                w.draw(app).clear(app);
                w.render_to_image()
            })??;
            image::imageops::crop_imm(&image, 0, top, width, bottom - top)
                .to_image()
                .save(dir.join(format!("{frame:03}.png")))?;
            frame += 1;
        }
    }
    handle.update(cx, |p, _, cx| {
        p.preview_dt = None;
        cx.notify();
    })?;
    Ok(())
}

// Hold menu geometry and labels constant while the slider underneath changes.
// Both this menu and the pinned header need a backdrop in the same D3D11 frame.
async fn check_menu_backdrop(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    dark: bool,
) -> anyhow::Result<()> {
    let original = handle.update(cx, |p, _, cx| {
        p.scroll.set_offset(gpui::point(px(0.), px(-78.)));
        p.session.update(cx, |s, cx| {
            let a = &mut s.d.values.appearance;
            let original = (a.background_style, a.opacity);
            a.background_style = dock_core::models::BackgroundStyle::LiquidGlass;
            a.opacity = 0.1;
            cx.notify();
            original
        })
    })?;
    settle(cx, handle, false).await?;
    click_menu(cx, handle, "背景材质")?;
    settle(cx, handle, false).await?;
    let center = crate::tests::take_trigger("背景透明度").center();
    let (scale, covered) = handle.update(cx, |p, w, _| {
        (w.scale_factor(), p.list_scroll.bounds().contains(&center))
    })?;
    anyhow::ensure!(covered, "menu no longer covers the opacity slider");
    let before = cx.update_window(handle.into(), |_, w, _| w.render_to_image())??;
    handle.update(cx, |p, _, cx| {
        p.session.update(cx, |s, cx| {
            s.d.values.appearance.opacity = 0.9;
            cx.notify();
        });
    })?;
    settle(cx, handle, false).await?;
    let after = cx.update_window(handle.into(), |_, w, _| w.render_to_image())??;
    if let Some(dir) = std::env::var_os("GLIDE_SETTINGS_TEST_OUTPUT") {
        let theme = if dark { "dark" } else { "light" };
        after.save(PathBuf::from(dir).join(format!("menu-{theme}.png")))?;
    }
    let device = |x| (f32::from(x) * scale).round() as u32;
    let mut change = 0;
    for y in device(center.y - px(8.))..device(center.y + px(8.)) {
        for x in device(center.x - px(44.))..device(center.x + px(44.)) {
            for i in 0..3 {
                change = change.max(before.get_pixel(x, y)[i].abs_diff(after.get_pixel(x, y)[i]));
            }
        }
    }
    anyhow::ensure!(
        change >= 2,
        "menu missed its backdrop (dark={dark}, delta={change})"
    );
    let idle = cx.update_window(handle.into(), |_, w, app| w.simulate_next_frame(app))?;
    anyhow::ensure!(idle == 0, "idle menu requested {idle} frame callbacks");
    handle.update(cx, |p, w, cx| {
        p.act(Action::Back, w, cx);
        p.scroll.set_offset(Default::default());
        p.session.update(cx, |s, cx| {
            let a = &mut s.d.values.appearance;
            (a.background_style, a.opacity) = original;
            cx.notify();
        });
    })?;
    settle(cx, handle, false).await?;
    Ok(())
}

async fn check_close_hover(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    dark: bool,
) -> anyhow::Result<()> {
    // Leave the button first so the second theme must also deliver a fresh
    // hover event. The top corner belongs to the hit area outside the lens.
    for (inset, expected) in [(140., None), (10., Some("关闭"))] {
        cx.update_window(handle.into(), |_, w, app| {
            let position = gpui::point(w.viewport_size().width - px(inset), px(3.));
            w.dispatch_event(
                gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position,
                    ..Default::default()
                }),
                app,
            );
        })?;
        settle(cx, handle, false).await?;
        let hovered = handle.update(cx, |p, _, _| p.caption_hover)?;
        anyhow::ensure!(
            hovered == expected,
            "caption hover at {inset} DIP: {hovered:?}"
        );
    }
    let (scale, fg) = handle.update(cx, |p, w, app| {
        (w.scale_factor(), p.session.read(app).theme().fg.to_rgb())
    })?;
    let frame = cx.update_window(handle.into(), |_, w, _| w.render_to_image())??;
    if let Some(dir) = std::env::var_os("GLIDE_SETTINGS_TEST_OUTPUT") {
        frame.save(PathBuf::from(dir).join(if dark {
            "caption-dark.png"
        } else {
            "caption-light.png"
        }))?;
    }
    let device = |dip: f32| (dip * scale).round() as u32;
    let width = device(crate::theme::CAPTION_BUTTON_WIDTH);
    let height = device(48.);
    let left = frame.width() - width;
    let (x, y) = (left + width / 2, height / 2);
    let rgb = |x, y| {
        let [r, g, b, _] = frame.get_pixel(x, y).0;
        [r, g, b]
    };
    let near = |x, y, expected: [u8; 3], tolerance| {
        rgb(x, y)
            .into_iter()
            .zip(expected)
            .all(|(a, b)| a.abs_diff(b) <= tolerance)
    };
    // Accept antialiasing at the intersection of the two SVG strokes.
    let ink = [fg.r, fg.g, fg.b].map(|c| (c * 255.).round() as u8);
    let glyph = (y - 1..=y + 1).any(|j| (x - 1..=x + 1).any(|i| near(i, j, ink, 24)));
    anyhow::ensure!(
        glyph,
        "close glyph did not use the theme foreground {ink:?}"
    );

    // Sample the same header outside both buttons, then between the arms
    // of the X and at all four corners of the rectangular hit area.
    let header = rgb(frame.width() - device(140.), y);
    for i in [x - device(6.), x + device(6.)] {
        anyhow::ensure!(
            near(i, y, header, 2),
            "close lens tinted the header at {i},{y}"
        );
    }
    let pad = device(2.);
    for i in [left + pad, frame.width() - 1 - pad] {
        for j in [pad, height - 1 - pad] {
            anyhow::ensure!(near(i, j, header, 2), "close hover leaked at {i},{j}");
        }
    }
    Ok(())
}

// Exercise the real frame scheduler, including its wake-up from idle. A
// direct set_offset followed by a screenshot would miss a one-frame jump.
async fn check_native_wheel(cx: &mut AsyncApp, handle: WindowHandle<Panel>) -> anyhow::Result<()> {
    use gpui::{PlatformInput, ScrollDelta, ScrollEvent, TouchPhase, point};
    let scroll = handle.update(cx, |p, _, _| p.scroll.clone())?;
    anyhow::ensure!(scroll.offset().y == px(0.) && scroll.max_offset().y >= px(63.));
    for (lines, end) in [(-3., px(-63.)), (3., px(0.))] {
        cx.update_window(handle.into(), |_, w, app| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: scroll.bounds().center(),
                    delta: ScrollDelta::Lines(point(0., lines)),
                    touch_phase: TouchPhase::Moved,
                    ..Default::default()
                }),
                app,
            );
        })?;
        let mut offsets = Vec::new();
        for _ in 0..40 {
            cx.update_window(handle.into(), |_, w, app| {
                w.simulate_next_frame(app);
                w.draw(app).clear(app);
            })?;
            offsets.push(scroll.offset().y);
            if !handle.update(cx, |p, _, _| p.motion.is_active())? {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(12))
                .await;
        }
        eprintln!("wheel {lines} lines: {offsets:?}");
        anyhow::ensure!(
            offsets.iter().any(|&y| y > px(-63.) && y < px(0.)),
            "skipped the glide"
        );
        anyhow::ensure!(
            offsets
                .windows(2)
                .all(|pair| (pair[1] - pair[0]) * lines >= px(0.))
        );
        anyhow::ensure!(
            scroll.offset().y == end && !handle.update(cx, |p, _, _| p.motion.is_active())?
        );
    }
    Ok(())
}

async fn check_scrolling_header(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    dark: bool,
) -> anyhow::Result<()> {
    let (scale, limit) = handle.update(cx, |p, w, _| {
        (w.scale_factor(), f32::from(p.scroll.max_offset().y))
    })?;
    let device = |dip: f32| (dip * scale).round() as u32;
    let capture = async |cx: &mut AsyncApp,
                         offset: f32,
                         file: Option<&str>|
           -> anyhow::Result<image::RgbaImage> {
        handle.update(cx, |p, w, cx| {
            p.scroll.set_offset(gpui::point(px(0.), px(-offset)));
            cx.notify();
            w.refresh();
        })?;
        settle(cx, handle, false).await?;
        let actual = handle.update(cx, |p, _, _| -f32::from(p.scroll.offset().y))?;
        anyhow::ensure!(
            (actual - offset).abs() <= 1.,
            "scrolled to {actual}, expected {offset}"
        );
        let frame = cx.update_window(handle.into(), |_, w, _| w.render_to_image())??;
        if let (Some(dir), Some(file)) = (std::env::var_os("GLIDE_SETTINGS_TEST_OUTPUT"), file) {
            frame.save(PathBuf::from(dir).join(file))?;
        }
        Ok(image::imageops::crop_imm(&frame, 0, 0, frame.width(), device(48.)).to_image())
    };

    // The accent swatches on Appearance are centred at about 164 DIP.
    // Move them from below the header to the middle of the 48 DIP strip.
    let offset = limit.min(140.);
    anyhow::ensure!(offset >= 130., "Appearance only scrolls {limit} DIP");
    let top = capture(cx, 0., (!dark).then_some("header-top.png")).await?;
    let before = capture(cx, offset - 44., None).await?;
    let file = if dark {
        "header-dark.png"
    } else {
        "header-scroll.png"
    };
    let scrolled = capture(cx, offset, Some(file)).await?;
    let restored = capture(cx, 0., None).await?;

    let delta = |a: &image::Rgba<u8>, b: &image::Rgba<u8>| {
        (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap()
    };
    let y = device(24.);
    let band = device(crate::theme::RAIL + 12.)..top.width() - device(108.);
    let change = |a: &image::RgbaImage, b: &image::RgbaImage| {
        band.clone()
            .map(|x| delta(a.get_pixel(x, y), b.get_pixel(x, y)))
            .max()
            .unwrap()
    };
    anyhow::ensure!(
        change(&top, &restored) <= 2,
        "header did not reset at the top"
    );
    anyhow::ensure!(
        change(&top, &scrolled) >= 4 && change(&before, &scrolled) >= 3,
        "header did not track the scrolling content (dark={dark})"
    );

    // A flat overlay has no variation. Unfiltered text or a translucent
    // copy of the swatches has single-pixel jumps comparable to the range.
    let sample = |x| scrolled.get_pixel(x, y);
    let spread = band
        .clone()
        .map(|x| delta(sample(x), sample(band.start)))
        .max()
        .unwrap();
    let step = band.map(|x| delta(sample(x), sample(x + 1))).max().unwrap();
    anyhow::ensure!(
        spread >= 4 && step <= spread / 2 + 1,
        "expected a soft backdrop, got spread={spread}, step={step} (dark={dark})"
    );
    for button in [0.5, 1.5] {
        let x = scrolled.width() - device(crate::theme::CAPTION_BUTTON_WIDTH * button);
        let background = scrolled.get_pixel(x, y - device(6.));
        anyhow::ensure!(
            (y - 1..=y + 1).any(|j| delta(scrolled.get_pixel(x, j), background) >= 48),
            "caption glyph lost contrast at x={x} (dark={dark})"
        );
    }
    Ok(())
}

async fn resize(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    target: gpui::Size<gpui::Pixels>,
) -> anyhow::Result<()> {
    handle.update(cx, |_, w, _| w.resize(target))?;
    for _ in 0..100 {
        cx.background_executor()
            .timer(Duration::from_millis(12))
            .await;
        if handle.update(cx, |_, w, _| {
            (w.viewport_size().width - target.width).abs() < px(2.)
                && (w.viewport_size().height - target.height).abs() < px(2.)
        })? {
            return Ok(());
        }
    }
    anyhow::bail!("window did not resize to {target:?}")
}

async fn settle(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    expect_motion: bool,
) -> anyhow::Result<Vec<f32>> {
    let mut positions = Vec::new();
    let mut last = None;
    let mut changed = 0;
    let theme = handle.update(cx, |p, _, app| p.session.read(app).theme())?;
    for _ in 0..60 {
        let frame = cx.update_window(handle.into(), |_, w, app| {
            w.simulate_next_frame(app);
            w.draw(app).clear(app);
            if let Some(y) = crate::tests::rail_center(w, theme) {
                positions.push(y);
            }
            w.render_to_image()
        })??;
        if last.as_ref().is_some_and(|image| image != &frame) {
            changed += 1;
        }
        last = Some(frame);
        if !handle.update(cx, |panel, _, _| panel.motion.is_active())? {
            anyhow::ensure!(
                !expect_motion || changed >= 2,
                "transition skipped its intermediate frames ({changed} changes)"
            );
            return Ok(positions);
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
    anyhow::bail!("window never stopped requesting animation frames")
}
