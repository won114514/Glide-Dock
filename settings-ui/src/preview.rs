//! Developer-only checks use the same windows and renderer as the shipped UI.
//! All IPC and on-demand downloads are disabled for these fixtures.
use crate::{
    panel::{Action, IconPicker, Kind, Panel},
    session::Session,
    settings::{Edit, Page, Slider},
};
use dock_core::{IconOrigin, IconPackSource, ItemKind, fonts::FontCatalogEntry, settings_ipc::*};
use gpui::{AppContext, AsyncApp, Pixels, Size, Task, WindowHandle, px};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

pub enum Dev {
    Test,
    Capture(PathBuf),
    LiquidPreview(PathBuf),
}
pub fn parse(args: &[String]) -> Option<Dev> {
    if args.iter().any(|arg| arg == "--selftest") {
        return Some(Dev::Test);
    }
    let i = args
        .iter()
        .position(|arg| matches!(arg.as_str(), "--render-preview" | "--render-liquid-preview"))?;
    let path = args
        .get(i + 1)
        .filter(|p| !p.starts_with('-'))
        .map_or_else(|| PathBuf::from("preview"), PathBuf::from);
    Some(if args[i] == "--render-liquid-preview" {
        Dev::LiquidPreview(path)
    } else {
        Dev::Capture(path)
    })
}

#[test]
fn liquid_preview_is_opt_in() {
    let dir = "preview path";
    assert!(matches!(
        parse(&["--render-liquid-preview".into(), dir.into()]),
        Some(Dev::LiquidPreview(path)) if path == Path::new(dir)
    ));
    assert!(matches!(
        parse(&["--render-preview".into()]),
        Some(Dev::Capture(path)) if path == Path::new("preview")
    ));
    assert!(parse(&["--dock-hwnd".into(), "123".into()]).is_none());
}

pub fn run(dev: Dev) -> anyhow::Result<()> {
    let result = Rc::new(RefCell::new(None));
    let out = result.clone();
    crate::application()?.run(move |cx| {
        cx.spawn(async move |cx| {
            *out.borrow_mut() = Some(check(cx, dev).await);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    result.take().unwrap_or_else(|| {
        Err(anyhow::anyhow!(
            "GPUI event loop stopped before selftest finished"
        ))
    })
}
async fn check(cx: &mut AsyncApp, dev: Dev) -> anyhow::Result<()> {
    use Kind::*;
    use Page::*;
    if let Dev::Capture(dir) | Dev::LiquidPreview(dir) = &dev {
        std::fs::create_dir_all(dir)?
    }
    if let Dev::LiquidPreview(dir) = &dev {
        return liquid_preview(cx, dir).await;
    }
    let cases = [
        ("11-settings-light.png", Settings, General),
        ("12-settings-dark.png", Settings, Appearance),
        ("30-settings-behavior-light.png", Settings, Behavior),
        ("31-settings-motion-dark.png", Settings, Motion),
        ("32-settings-diagnostics-dark.png", Settings, Diagnostics),
        ("33-settings-about-light.png", Settings, About),
        ("34-font-manager-light.png", Fonts, General),
        ("35-settings-open-source-light.png", Settings, Licenses),
        ("36-update-available-light.png", Update, General),
        ("37-update-ready-dark.png", Update, General),
        ("41-settings-support-light.png", Settings, Support),
        ("42-settings-support-dark.png", Settings, Support),
        ("43-icon-manager-packs-light.png", Icons, General),
        ("44-icon-manager-items-dark.png", Icons, General),
        ("45-icon-manager-picker-light.png", Icons, General),
        (
            "46-settings-announcements-light.png",
            Settings,
            Announcements,
        ),
        ("47-announcement-dark.png", Announcement, General),
        ("48-notice-light.png", Notice, General),
        ("49-notice-approval-dark.png", Notice, General),
    ];
    for (file, kind, page) in cases {
        let mut data = fixture();
        data.system_dark = file.ends_with("dark.png");
        if kind == Notice && data.system_dark {
            data.mode = UiLaunchMode::Notice(NoticeKind::BuiltinAdminApproval);
        }
        if kind == Update {
            data.update_view = if data.system_dark {
                preview_ready_update_view()
            } else {
                preview_available_update_view()
            }
        }
        let s = cx.new(|_| Session::new(data, std::sync::mpsc::channel().0, true));
        let options = cx.update(|app| kind.options(s.read(app), app, true));
        let target = options.window_bounds.unwrap().get_bounds().size;
        let handle = cx
            .open_window(options, move |w, cx| {
                cx.new(|cx| {
                    let mut panel = Panel::new(s, kind, w, cx);
                    if kind == Settings && page != General {
                        panel.act(Action::Page(page), w, cx);
                    }
                    if kind == Fonts {
                        panel.selected.insert("smiley-sans".into());
                        panel.selected.insert("open-runde".into());
                    }
                    if file.starts_with("44") || file.starts_with("45") {
                        panel.tab = 1
                    }
                    if file.starts_with("45") {
                        let entries = [
                            "应用",
                            "文件夹",
                            "回收站",
                            "文档",
                            "音乐",
                            "浏览器",
                            "设置",
                            "邮件",
                        ]
                        .into_iter()
                        .map(|s| (format!("{s}.png"), PathBuf::from(format!("{s}.png"))))
                        .collect();
                        panel.picker = Some(IconPicker {
                            id: 1,
                            name: "文件资源管理器".into(),
                            pack: "minimal-rounded".into(),
                            pending: false,
                            entries,
                        });
                    }
                    panel
                })
            })
            .await?;
        resize(cx, handle, target).await?;
        let frame = snapshot(cx, handle, file)?;
        if kind != Settings
            && let Some(root) = std::env::var_os("GLIDE_AUX_MATRIX").filter(|p| !p.is_empty())
        {
            // Resize the same live panel and send the host's theme update.
            // Reopening would hide stale controls and cached glass textures.
            resize(cx, handle, gpui::size(px(380.), px(530.))).await?;
            for dark in [false, true] {
                handle.update(cx, |p, _, cx| {
                    p.session.update(cx, |s, cx| {
                        s.event(
                            DockToUiEvent::UpdateSettings(Box::new(SettingsUpdate {
                                system_dark: Some(dark),
                                ..Default::default()
                            })),
                            cx,
                        );
                    });
                })?;
                let name = file.replace("-light", "").replace("-dark", "");
                let dir = Path::new(&root).join(if dark { "narrow-dark" } else { "narrow" });
                std::fs::create_dir_all(&dir)?;
                let image = snapshot(cx, handle, &name)?;
                anyhow::ensure!(
                    (image.get_pixel(3, 3)[0] < 128) == dark,
                    "stale theme in {name}"
                );
                encode_png(cx, image, dir.join(name)).await?;
            }
        }
        handle.update(cx, |_, w, _| w.remove_window())?;
        if let Dev::Capture(dir) = &dev {
            frame.save(dir.join(file))?;
        }
    }
    println!("glide-settings selftest: OK");
    Ok(())
}

// Reuse one hidden panel so only the pressed control changes in the first three
// frames. Dev sessions already settle all motion immediately and suppress IPC.
async fn liquid_preview(cx: &mut AsyncApp, dir: &Path) -> anyhow::Result<()> {
    let mut data = fixture();
    data.values.appearance.background_style = dock_core::models::BackgroundStyle::LiquidGlass;
    data.values.appearance.opacity = 0.58;
    data.values.appearance.accent = dock_core::theme::AccentColor::Teal;
    data.values.appearance.liquid_window_refraction = true;
    data.values.behavior.auto_hide = false;
    let session = cx.new(|_| Session::new(data, std::sync::mpsc::channel().0, true));
    let options = cx.update(|app| Kind::Settings.options(session.read(app), app, true));
    let target = options.window_bounds.unwrap().get_bounds().size;
    let handle = cx
        .open_window(options, move |w, cx| {
            cx.new(|cx| {
                let mut panel = Panel::new(session, Kind::Settings, w, cx);
                panel.act(Action::Page(Page::Appearance), w, cx);
                panel
            })
        })
        .await?;
    resize(cx, handle, target).await?;
    let mut writes = Vec::new();
    let mut save = |cx: &mut AsyncApp, file: &str| -> anyhow::Result<()> {
        writes.push(save_png(cx, handle, dir, file)?);
        Ok(())
    };
    save(cx, "51-settings-liquid-light.png")?;
    if let Some(path) = std::env::var_os("GLIDE_HEADER_FRAMES").filter(|p| !p.is_empty()) {
        header_frames(cx, handle, Path::new(&path))?;
    }
    let caption_dir = std::env::var_os("GLIDE_CAPTION_FRAMES").filter(|path| !path.is_empty());
    if let Some(path) = std::env::var_os("GLIDE_LIQUID_FRAMES").filter(|p| !p.is_empty()) {
        liquid_frames(cx, handle, Path::new(&path)).await?;
    }
    for (name, file) in [
        ("实时折射", "52-settings-liquid-switch-light.png"),
        ("背景透明度", "53-settings-liquid-slider-light.png"),
    ] {
        handle.update(cx, |p, _, cx| {
            p.press = Some(name);
            cx.notify();
        })?;
        save(cx, file)?;
    }
    handle.update(cx, |p, w, cx| {
        p.end_drag();
        p.act(Action::Search, w, cx);
        p.input.update(cx, |q, cx| q.set_text("背景".into(), w, cx));
    })?;
    save(cx, "54-settings-liquid-search-light.png")?;
    let returned = handle.update(cx, |p, w, cx| {
        p.act(Action::NavigateBack, w, cx);
        p.session.update(cx, |s, cx| {
            s.d.system_dark = true;
            cx.notify();
        });
        p.page == Page::Appearance && p.input.read(cx).text.is_empty() && p.can_go_back(cx)
    })?;
    anyhow::ensure!(returned, "search did not restore the appearance page");
    save(cx, "55-settings-liquid-dark.png")?;
    handle.update(cx, |p, w, cx| {
        p.act(Action::Page(Page::Behavior), w, cx);
        p.press = Some("自动隐藏 Dock");
    })?;
    save(cx, "56-settings-liquid-switch-dark.png")?;
    resize(cx, handle, gpui::size(px(560.), target.height)).await?;
    handle.update(cx, |p, w, cx| {
        p.end_drag();
        p.act(Action::Search, w, cx);
    })?;
    save(cx, "57-settings-liquid-search-dark.png")?;
    handle.update(cx, |p, w, cx| -> anyhow::Result<()> {
        for page in [Page::Behavior, Page::Appearance, Page::General] {
            p.act(Action::NavigateBack, w, cx);
            anyhow::ensure!(
                p.page == page && !p.nav_search,
                "failed to return to {page:?}"
            );
        }
        Ok(())
    })??;
    resize(cx, handle, target).await?;
    handle.update(cx, |p, w, cx| p.act(Action::Page(Page::Licenses), w, cx))?;
    if let Some(path) = &caption_dir {
        caption_frames(cx, handle, &Path::new(path).join("dark"))?;
    }
    if let Some(path) = std::env::var_os("GLIDE_TABS_FRAMES").filter(|p| !p.is_empty()) {
        tab_frames(cx, handle, &Path::new(&path).join("dark"))?;
    }
    handle.update(cx, |p, _, cx| {
        p.session.update(cx, |s, cx| {
            s.d.system_dark = false;
            cx.notify();
        });
        cx.notify();
    })?;
    if let Some(path) = &caption_dir {
        caption_frames(cx, handle, &Path::new(path).join("light"))?;
    }
    if let Some(path) = std::env::var_os("GLIDE_TABS_FRAMES").filter(|p| !p.is_empty()) {
        tab_frames(cx, handle, Path::new(&path))?;
    }
    handle.update(cx, |p, w, cx| p.act(Action::Tab(1), w, cx))?;
    save(cx, "59-settings-tabs-light.png")?;
    handle.update(cx, |p, _, cx| {
        p.press = Some("字体授权");
        cx.notify();
    })?;
    save(cx, "60-settings-tabs-held-light.png")?;
    handle.update(cx, |p, w, cx| {
        p.session.update(cx, |s, cx| {
            s.d.system_dark = true;
            cx.notify();
        });
        p.preview_dt = Some(Duration::from_secs(1) / 30);
        p.act(Action::Tab(0), w, cx);
    })?;
    // The first draw starts the 200 ms slide. Capture the fourth at 100 ms.
    for _ in 0..3 {
        cx.update_window(handle.into(), |_, w, app| w.draw(app).clear(app))?;
        handle.update(cx, |_, _, cx| cx.notify())?;
    }
    save(cx, "61-settings-tabs-dark.png")?;
    handle.update(cx, |_, w, _| w.remove_window())?;
    for write in writes {
        write.await?;
    }
    if let Some(path) = std::env::var_os("GLIDE_SETTINGS_MATRIX").filter(|p| !p.is_empty()) {
        for dark in [false, true] {
            for narrow in [false, true] {
                settings_matrix(cx, Path::new(&path), dark, narrow).await?;
            }
        }
    }
    println!("glide-settings liquid preview: OK");
    Ok(())
}

// Keep this optional suite separate from the release previews. Each size/theme
// starts with a fresh session so scroll history, tab selection and focus are real.
async fn settings_matrix(
    cx: &mut AsyncApp,
    root: &Path,
    dark: bool,
    narrow: bool,
) -> anyhow::Result<()> {
    let width = if narrow { "narrow" } else { "wide" };
    let theme = if dark { "dark" } else { "light" };
    let dir = root.join(format!("{width}-{theme}"));
    std::fs::create_dir_all(&dir)?;
    let mut data = fixture();
    data.system_dark = dark;
    data.values.appearance.background_style = dock_core::models::BackgroundStyle::LiquidGlass;
    data.values.behavior.toggle_hotkey.enabled = true;
    data.values.motion.enabled = true;
    let session = cx.new(|_| Session::new(data, std::sync::mpsc::channel().0, true));
    let options = cx.update(|app| Kind::Settings.options(session.read(app), app, true));
    let handle = cx
        .open_window(options, move |w, cx| {
            cx.new(|cx| Panel::new(session, Kind::Settings, w, cx))
        })
        .await?;
    let size = gpui::size(px(if narrow { 380. } else { 1000. }), px(700.));
    resize(cx, handle, size).await?;
    let save = async |cx: &mut AsyncApp, name: &str| -> anyhow::Result<()> {
        // A visible sidebar still passes snapshot's whole-window check when
        // the page is blank. Measure only the physical content viewport here.
        let frame = snapshot(cx, handle, name)?;
        let (view, scale) = handle.update(cx, |p, w, _| (p.scroll.bounds(), w.scale_factor()))?;
        let device = |dip: Pixels| (f32::from(dip) * scale).round() as u32;
        let mut darkest = 765;
        let mut lightest = 0;
        for y in (device(view.top())..device(view.bottom()).min(frame.height())).step_by(3) {
            for x in (device(view.left())..device(view.right()).min(frame.width())).step_by(3) {
                let [r, g, b, _] = frame.get_pixel(x, y).0;
                let sum = i32::from(r) + i32::from(g) + i32::from(b);
                darkest = darkest.min(sum);
                lightest = lightest.max(sum);
            }
        }
        anyhow::ensure!(
            lightest - darkest >= 180,
            "empty page in {width}-{theme}/{name}"
        );
        // Await each write to bound readback memory even on high-DPI displays.
        encode_png(cx, frame, dir.join(format!("{name}.png"))).await?;
        Ok(())
    };
    let act = |cx: &mut AsyncApp, action| handle.update(cx, |p, w, cx| p.act(action, w, cx));
    for page in Page::NAV
        .into_iter()
        .chain([Page::Announcements, Page::Support, Page::Licenses])
    {
        act(cx, Action::Page(page))?;
        save(cx, page.glyph()).await?;
        match page {
            Page::General => {
                handle.update(cx, |p, _, cx| {
                    p.scroll.scroll_to_bottom();
                    cx.notify();
                })?;
                act(
                    cx,
                    Action::Confirm(
                        "恢复默认设置？",
                        "当前的自定义设置将被重置。",
                        SettingsCommand::Reset,
                    ),
                )?;
                save(cx, "confirm").await?;
                act(cx, Action::Back)?;
            }
            Page::Behavior => {
                // Show the recording UI without polling the user's keyboard.
                act(cx, Action::Locate(page, "快捷键"))?;
                handle.update(cx, |p, w, cx| {
                    p.recording = Some(String::new());
                    w.refresh();
                    cx.notify();
                })?;
                cx.update_window(handle.into(), |_, w, app| w.draw(app).clear(app))?;
                save(cx, "shortcut").await?;
            }
            Page::Motion => {
                act(cx, Action::Advanced)?;
                handle.update(cx, |p, _, cx| {
                    p.scroll.scroll_to_bottom();
                    cx.notify();
                })?;
                save(cx, "advanced").await?;
            }
            Page::Diagnostics => {
                handle.update(cx, |p, _, cx| {
                    p.session.update(cx, |s, cx| {
                        s.toast = Some(("已复制诊断报告".into(), false));
                        cx.notify();
                    })
                })?;
                save(cx, "toast").await?;
                handle.update(cx, |p, _, cx| {
                    p.session.update(cx, |s, cx| {
                        s.toast = None;
                        cx.notify();
                    })
                })?;
            }
            Page::About => {
                for failed in [false, true] {
                    handle.update(cx, |p, _, cx| {
                        p.session.update(cx, |s, cx| {
                            let mut update = preview_available_update_view();
                            if failed {
                                update.error = "下载中断，请检查网络连接。".into();
                            } else {
                                update.downloading = true;
                                update.progress = 63;
                                update.status = "正在下载更新，已完成 63%".into();
                            }
                            s.d.update_view = update;
                            cx.notify();
                        })
                    })?;
                    save(cx, if failed { "download-error" } else { "download" }).await?;
                }
            }
            Page::Announcements => {
                act(cx, Action::Filter(2))?;
                save(cx, "announcements-empty").await?;
            }
            Page::Licenses => {
                act(cx, Action::Tab(1))?;
                save(cx, "font-licenses").await?;
            }
            Page::Appearance | Page::Support => {}
        }
    }
    act(cx, Action::Search)?;
    for (query, file) in [("动画", "search-results"), ("护眼模式", "search-empty")] {
        handle.update(cx, |p, w, cx| {
            p.input.update(cx, |q, cx| q.set_text(query.into(), w, cx))
        })?;
        save(cx, file).await?;
    }
    act(cx, Action::Back)?;
    anyhow::ensure!(
        handle.update(cx, |p, _, _| p.page == Page::Licenses
            && p.tab == 1
            && !p.nav_search)?,
        "search did not restore font licenses in {width}-{theme}"
    );
    handle.update(cx, |_, w, _| w.remove_window())?;
    Ok(())
}

// Record one downward scroll at 30 fps, then restore the preview fixture.
// A loop can reuse the same frames in reverse on the way back to the top.
fn header_frames(cx: &mut AsyncApp, handle: WindowHandle<Panel>, dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let (scale, initial) = handle.update(cx, |p, w, _| (w.scale_factor(), p.scroll.offset()))?;
    let mut timings = Vec::with_capacity(55);
    let mut scene_times = Vec::with_capacity(55);
    for frame in 0..=54 {
        let t = frame as f32 / 54.;
        let offset = 214. * t * t * (3. - 2. * t);
        handle.update(cx, |p, _, cx| {
            p.scroll.set_offset(gpui::point(px(0.), px(-offset)));
            cx.notify();
        })?;
        let file = format!("{frame:03}.png");
        let start = std::time::Instant::now();
        let (image, draw) = timed_snapshot(cx, handle, &file)?;
        scene_times.push(draw.as_secs_f64() * 1000.);
        // The hidden D3D11 path includes CPU readback, not PNG encoding
        // or monitor presentation. Do not infer display FPS from it.
        timings.push(start.elapsed().as_secs_f64() * 1000.);
        let h = image.height().min((208. * scale).round() as u32);
        image::imageops::crop_imm(&image, 0, 0, image.width(), h)
            .to_image()
            .save(dir.join(file))?;
    }
    handle.update(cx, |p, _, cx| {
        scene_times.sort_by(f64::total_cmp);
        println!(
            "55 scroll frames GPUI scene construction, ms: median {:.3}, p95 {:.3}",
            scene_times[27], scene_times[52]
        );
        timings.sort_by(f64::total_cmp);
        println!(
            "55 scroll frames including GPU readback, ms: median {:.3}, p95 {:.3}",
            timings[27], timings[52]
        );
        p.scroll.set_offset(initial);
        cx.notify();
    })?;
    Ok(())
}

// Exercise the actual hover and press handlers. Drag off Close before
// releasing so the preview can verify cancellation without closing the panel.
fn caption_frames(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    dir: &Path,
) -> anyhow::Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point};
    std::fs::create_dir_all(dir)?;
    let scale = handle.update(cx, |_, w, _| w.scale_factor())?;
    for frame in 0..56 {
        handle.update(cx, |p, _, cx| {
            p.preview_dt = Some(Duration::from_secs(1) / 30);
            cx.notify();
        })?;
        cx.update_window(handle.into(), |_, w, app| {
            let width = w.viewport_size().width;
            let x = match frame {
                // The 1000 DIP preview places the subpage heading after
                // the sidebar and the content inset.
                3 => px(crate::theme::RAIL + 30. + 20.),
                16 => width - px(crate::theme::CAPTION_BUTTON_WIDTH * 1.5),
                29 | 36 => width - px(crate::theme::CAPTION_BUTTON_WIDTH * 0.5),
                44 | 45 => width * 0.5,
                _ => return,
            };
            let position = point(x, px(if frame == 3 { 71. } else { 24. }));
            let button = MouseButton::Left;
            let event = match frame {
                36 => PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    click_count: 1,
                    ..Default::default()
                }),
                45 => PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position,
                    click_count: 1,
                    ..Default::default()
                }),
                _ => PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: (frame == 44).then_some(button),
                    ..Default::default()
                }),
            };
            w.dispatch_event(event, app);
        })?;
        let name = format!("{frame:03}.png");
        let image = snapshot(cx, handle, &name)?;
        if frame == 10 {
            anyhow::ensure!(
                handle.update(cx, |p, _, _| p.caption_hover == Some("返回"))?,
                "subpage back button was not hovered"
            );
        }
        image::imageops::crop_imm(&image, 0, 0, image.width(), (96. * scale).round() as u32)
            .to_image()
            .save(dir.join(name))?;
    }
    let cleared = handle.update(cx, |p, _, _| {
        p.preview_dt = None;
        p.press.is_none() && p.caption_hover.is_none()
    })?;
    anyhow::ensure!(cleared, "title button stayed active after cancelling");
    Ok(())
}

fn tab_frames(cx: &mut AsyncApp, handle: WindowHandle<Panel>, dir: &Path) -> anyhow::Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point};
    std::fs::create_dir_all(dir)?;
    let scale = handle.update(cx, |_, w, _| w.scale_factor())?;
    let dp = |dip: f32| (dip * scale).round() as u32;
    for frame in 0..40 {
        handle.update(cx, |p, _, cx| {
            // Let the page settle before advancing the press and release.
            p.preview_dt = (frame > 0).then_some(Duration::from_secs(1) / 30);
            cx.notify();
        })?;
        // Drive the real pointer path in both directions. Release slightly
        // short of the destination to exercise the final snap into place.
        let step = frame % 20;
        let forward = frame < 20;
        cx.update_window(handle.into(), |_, w, app| {
            let progress = ((step as f32 - 5.) / 10.).clamp(0., 0.8);
            let cell = if forward { progress } else { 1. - progress };
            let position = point(px(268. + 86. * cell), px(151.));
            let button = MouseButton::Left;
            let event = match step {
                2 => PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    click_count: 1,
                    ..Default::default()
                }),
                6..=13 => PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(button),
                    ..Default::default()
                }),
                14 => PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position,
                    click_count: 1,
                    ..Default::default()
                }),
                _ => return,
            };
            w.dispatch_event(event, app);
        })?;
        let file = format!("{frame:03}.png");
        let image = snapshot(cx, handle, &file)?;
        if step == 10 || step == 14 {
            let valid = handle.update(cx, |p, _, _| {
                if step == 10 {
                    p.tab == usize::from(!forward)
                        && p.tab_drag
                            .as_ref()
                            .is_some_and(|drag| (drag.position - 0.5).abs() < 0.02)
                } else {
                    p.tab == usize::from(forward) && p.tab_drag.is_none() && p.press.is_none()
                }
            })?;
            anyhow::ensure!(valid, "unexpected tab drag on frame {frame}");
        }
        // Only keep the segmented control at the default 1000 DIP window width.
        image::imageops::crop_imm(&image, dp(199.), dp(120.), dp(224.), dp(62.))
            .to_image()
            .save(dir.join(file))?;
    }
    handle.update(cx, |p, _, _| p.preview_dt = None)?;
    Ok(())
}

fn save_png(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    dir: &Path,
    file: &str,
) -> anyhow::Result<Task<image::ImageResult<()>>> {
    let frame = snapshot(cx, handle, file)?;
    Ok(encode_png(cx, frame, dir.join(file)))
}

fn encode_png(
    cx: &mut AsyncApp,
    frame: image::RgbaImage,
    path: PathBuf,
) -> Task<image::ImageResult<()>> {
    cx.background_executor().spawn(async move {
        frame.write_with_encoder(PngEncoder::new_with_quality(
            std::fs::File::create(path)?,
            CompressionType::Default,
            FilterType::Adaptive,
        ))
    })
}

// At 30 fps only the simulated input changes here. GPUI still draws every
// frame and the panel's own timelines handle lift, switch travel and settling.
async fn liquid_frames(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    dir: &Path,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut writes = std::collections::VecDeque::new();
    let rail = gpui::Bounds::new(
        gpui::Point::default(),
        gpui::size(
            px(crate::liquid::SLIDER_LENGTH),
            px(crate::liquid::SLIDER_RAIL_HEIGHT),
        ),
    );
    let x_at = |percent: f32| rail.size.width * (percent / 100.);
    for frame in 0..90 {
        handle.update(cx, |p, w, cx| {
            p.preview_dt = Some(Duration::from_secs(1) / 30);
            match frame {
                5 | 70 => p.press = Some("实时折射"),
                10 | 75 => {
                    p.end_drag();
                    p.act(Edit::Refraction(frame == 75).into(), w, cx);
                }
                26 => {
                    p.press = Some("背景透明度");
                    p.drag = Some(crate::glass_controls::SliderDrag::new(
                        Slider::Opacity,
                        rail,
                        x_at(58.),
                        0.58,
                        0.,
                    ));
                }
                31..=62 => {
                    // Drag left, then right, and release at the starting value
                    // so a loop ends on the same settings as the first frame.
                    let (start, end, from, to) = match frame {
                        31..=41 => (31, 41, 58., 21.),
                        42..=54 => (41, 54, 21., 82.),
                        _ => (54, 62, 82., 58.),
                    };
                    let t = (frame - start) as f32 / (end - start) as f32;
                    let value = from + (to - from) * t * t * (3. - 2. * t);
                    p.seek(x_at(value), cx);
                }
                63 => p.release_controls(gpui::point(x_at(58.), rail.center().y), w, cx),
                _ => {}
            }
            cx.notify();
        })?;
        writes.push_back(save_png(cx, handle, dir, &format!("{frame:03}.png"))?);
        // Ignore incidental paints while a worker is writing to disk. Keep
        // only a few full-resolution readbacks in memory at a time.
        handle.update(cx, |p, _, _| p.preview_dt = Some(Duration::ZERO))?;
        if writes.len() >= 4
            && let Some(write) = writes.pop_front()
        {
            write.await?;
        }
    }
    handle.update(cx, |p, _, _| p.preview_dt = None)?;
    for write in writes {
        write.await?;
    }
    Ok(())
}

async fn resize(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    target: Size<Pixels>,
) -> anyhow::Result<()> {
    // Hidden Win32 windows only apply their initial placement when activated.
    handle.update(cx, |_, w, _| w.resize(target))?;
    for _ in 0..100 {
        cx.background_executor()
            .timer(Duration::from_millis(12))
            .await;
        if handle.update(cx, |_, w, _| {
            let size = w.viewport_size();
            f32::from(size.width - target.width).abs() < 2.
                && f32::from(size.height - target.height).abs() < 2.
        })? {
            return Ok(());
        }
    }
    anyhow::bail!("failed to apply requested DIP bounds {target:?}")
}

fn snapshot(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    file: &str,
) -> anyhow::Result<image::RgbaImage> {
    Ok(timed_snapshot(cx, handle, file)?.0)
}

fn timed_snapshot(
    cx: &mut AsyncApp,
    handle: WindowHandle<Panel>,
    file: &str,
) -> anyhow::Result<(image::RgbaImage, Duration)> {
    let (frame, draw) = cx.update_window(handle.into(), |_, w, app| {
        let start = std::time::Instant::now();
        w.draw(app).clear(app);
        let elapsed = start.elapsed();
        (w.render_to_image(), elapsed)
    })?;
    let frame = frame?;
    anyhow::ensure!(
        frame.width() > 0
            && frame.height() > 0
            && frame.pixels().any(|p| p != frame.get_pixel(0, 0)),
        "empty frame in {file}"
    );
    Ok((frame, draw))
}

pub(crate) fn fixture() -> UiBootstrap {
    let announcement = AnnouncementViewItem {
        unread: true,
        id: "settings".into(),
        title: "设置中心已更新".into(),
        body: "按 Ctrl + K 即可搜索设置项。\n\n选中结果后，会自动打开对应的页面并定位到该项。"
            .into(),
        level_label: "通知".into(),
        category_label: "功能更新".into(),
        ..Default::default()
    };
    UiBootstrap {
        mode: UiLaunchMode::Settings,
        dock_hwnd: 0,
        app_version: env!("CARGO_PKG_VERSION").into(),
        available_fonts: preview_font_catalog(),
        values: SettingsValues::default(),
        startup_enabled: true,
        startup_mode: StartupChoice::Task,
        store: false,
        system_dark: false,
        update_view: preview_update_view(),
        announcements_view: SettingsAnnouncementsView {
            enabled: true,
            popup_enabled: true,
            unread_count: 1,
            items: vec![announcement.clone()],
            ..Default::default()
        },
        popup_announcement: Some(announcement),
        font_manage: preview_font_manage_view(),
        icon_packs: preview_icon_packs(),
        dock_item_icons: preview_dock_item_icons(),
        icon_manage: SettingsIconManageView {
            active_pack_id: "minimal-rounded".into(),
            ..Default::default()
        },
        diagnostics_view: preview_diagnostics_view(),
        toggle_hotkey_status: Default::default(),
        session_token: String::new(),
        config_dir: String::new(),
    }
}
fn preview_icon_packs() -> Vec<IconPackView> {
    vec![
        IconPackView {
            id: "minimal-rounded".into(),
            name: "Minimal Rounded 极简圆角".into(),
            author: "Glide Studio".into(),
            description: "统一 256×256 正视圆角矩形与柔和光影，适配浅色与深色主题。".into(),
            license: "CC-BY-4.0".into(),
            source: IconPackSource::Local,
            icon_count: 186,
            matched_count: 4,
            total_matchable: 6,
            active: true,
            preview_paths: (0..4)
                .map(|i| format!("preview-pack://minimal/{i}"))
                .collect(),
        },
        IconPackView {
            id: "fluent-mono".into(),
            name: "Fluent Mono 单色线稿".into(),
            author: "Community".into(),
            description: "极简低饱和图标风格，适合清透玻璃与液态玻璃材质。".into(),
            license: "MIT".into(),
            source: IconPackSource::Local,
            icon_count: 94,
            matched_count: 3,
            total_matchable: 6,
            active: false,
            preview_paths: (0..4).map(|i| format!("preview-pack://mono/{i}")).collect(),
        },
    ]
}

fn preview_dock_item_icons() -> Vec<DockItemIconView> {
    vec![
        DockItemIconView {
            id: 1,
            display_name: "开始菜单".into(),
            target_summary: "系统小组件".into(),
            kind: ItemKind::Widget,
            custom_icon: None,
            origin: IconOrigin::Default,
            resolved_icon_path: String::new(),
            unmatched: true,
        },
        DockItemIconView {
            id: 2,
            display_name: "Visual Studio Code".into(),
            target_summary: "Code.exe".into(),
            kind: ItemKind::Application,
            custom_icon: None,
            origin: IconOrigin::PackAuto,
            resolved_icon_path: "preview-item://code".into(),
            unmatched: false,
        },
        DockItemIconView {
            id: 3,
            display_name: "Microsoft Edge".into(),
            target_summary: "msedge.exe".into(),
            kind: ItemKind::Application,
            custom_icon: None,
            origin: IconOrigin::PackAuto,
            resolved_icon_path: "preview-item://edge".into(),
            unmatched: false,
        },
        DockItemIconView {
            id: 4,
            display_name: "OBS Studio".into(),
            target_summary: "obs64.exe".into(),
            kind: ItemKind::Application,
            custom_icon: None,
            origin: IconOrigin::Default,
            resolved_icon_path: "preview-item://obs".into(),
            unmatched: true,
        },
        DockItemIconView {
            id: 5,
            display_name: "网易云音乐".into(),
            target_summary: "cloudmusic.exe".into(),
            kind: ItemKind::Application,
            custom_icon: Some("custom/0123456789abcdef.png".into()),
            origin: IconOrigin::CustomFile,
            resolved_icon_path: "preview-item://music".into(),
            unmatched: false,
        },
        DockItemIconView {
            id: 6,
            display_name: "下载".into(),
            target_summary: "文件夹".into(),
            kind: ItemKind::Folder,
            custom_icon: Some("pack/minimal-rounded/generic/folder.png".into()),
            origin: IconOrigin::PackManual,
            resolved_icon_path: "preview-item://folder".into(),
            unmatched: false,
        },
    ]
}
fn preview_font_catalog() -> Vec<FontCatalogEntry> {
    vec![
        FontCatalogEntry {
            id: "noto-sans-sc".into(),
            name: "思源黑体 (Noto Sans SC)".into(),
            family: "Noto Sans SC".into(),
            language: dock_core::FontLanguage::Zh,
            dir: "NotoSansSC".into(),
            files: vec!["NotoSansSC-VF.ttf".into()],
            license: "SIL OFL 1.1".into(),
            bundled: true,
            archive: "Glide-Dock-font-noto-sans-sc.zip".into(),
            archive_bytes: 8_400_000,
            sha256: String::new(),
            total_bytes: 16_800_000,
            installed: true,
            local: false,
        },
        FontCatalogEntry {
            id: "smiley-sans".into(),
            name: "得意黑 (Smiley Sans)".into(),
            family: "Smiley Sans".into(),
            language: dock_core::FontLanguage::Zh,
            dir: "SmileySans".into(),
            files: vec!["SmileySans-Oblique.ttf".into()],
            license: "SIL OFL 1.1".into(),
            bundled: true,
            archive: "Glide-Dock-font-smiley-sans.zip".into(),
            archive_bytes: 1_632_000,
            sha256: String::new(),
            total_bytes: 0,
            installed: false,
            local: false,
        },
        FontCatalogEntry {
            id: "open-runde".into(),
            name: "Open Runde".into(),
            family: "Open Runde".into(),
            language: dock_core::FontLanguage::En,
            dir: "OpenRunde".into(),
            files: vec!["OpenRunde-Regular.otf".into()],
            license: "SIL OFL 1.1".into(),
            bundled: true,
            archive: "Glide-Dock-font-open-runde.zip".into(),
            archive_bytes: 1_180_000,
            sha256: String::new(),
            total_bytes: 0,
            installed: false,
            local: false,
        },
    ]
}
fn preview_font_manage_view() -> SettingsFontManageView {
    SettingsFontManageView {
        busy: false,
        active_id: String::new(),
        progress: 0,
        status: "支持从云端仓库按需批量下载并即时应用，卸载后自动恢复默认系统字体。".to_string(),
        requires_uac: false,
        can_cancel: false,
        catalog_loading: false,
        catalog_tag: "v1.0.0".into(),
        catalog_source: "CNB（28 ms）".into(),
        catalog_error: String::new(),
        error: String::new(),
    }
}

fn preview_diagnostics_view() -> SettingsDiagnosticsView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsDiagnosticsView {
        version: version.clone(),
        pid: "18420".to_string(),
        memory: "14.8 MiB 专用工作集".to_string(),
        privilege: "标准用户权限（Medium 完整性）".to_string(),
        uac: "已启用（需要时按需提权）".to_string(),
        guard: "运行中（--guard 自动守护）".to_string(),
        explorer_pid: "9240".to_string(),
        startup: "已启用（计划任务 · 无需管理员权限）".to_string(),
        dock_zh_font: "系统默认（微软雅黑）".to_string(),
        dock_en_font: "跟随中文字体（Segoe UI）".to_string(),
        compatibility: "正常（无兼容模式覆盖）".to_string(),
        shortcut: "开始菜单快捷方式就绪".to_string(),
        exe_path: "C:\\Program Files\\Glide-Dock\\glide-dock.exe".to_string(),
        config_path: "%APPDATA%\\Glide-Dock\\config.json".to_string(),
        log_dir: "%LOCALAPPDATA%\\Glide-Dock\\logs".to_string(),
        report: format!("Glide-Dock v{version} diagnostics OK"),
        device_model: "Lenovo ThinkBook 16+ G6 AHP".to_string(),
        os_version: "Windows 11 24H2 (Build 26100.2605)".to_string(),
        cpu_memory: "AMD Ryzen 7 8845H（16 核心 / 32.0 GB）".to_string(),
        gpu_name: "AMD Radeon 780M Graphics（2048 MB 显存）".to_string(),
        displays: "主屏 2560×1600 @120Hz (150%)".to_string(),
        renderer_mode: "Direct2D GPU 硬件加速".to_string(),
    }
}

fn preview_update_view() -> SettingsUpdateView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsUpdateView {
        managed: true,
        store: false,
        checking: false,
        downloading: false,
        ready: false,
        launching: false,
        progress: 0,
        current_version: version,
        latest_version: String::new(),
        source: "CNB 国内源".to_string(),
        status: "当前已是最新版本，双源连接正常。".to_string(),
        cnb_status: "可用（42 ms · CNB 国内镜像）".to_string(),
        github_status: "可用（168 ms · GitHub Releases）".to_string(),
        last_check_text: "刚刚检查 · 无可用更新".to_string(),
        release_notes: String::new(),
        check_on_startup: true,
        check_interval_hours: 6,
        notify_popup: true,
        route_mode: ReleaseRouteMode::Smart,
        installer_size: 0,
        can_cancel: false,
        has_partial: false,
        error: String::new(),
    }
}

fn preview_available_update_view() -> SettingsUpdateView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsUpdateView {
        managed: true,
        current_version: version,
        latest_version: "0.7.1".into(),
        source: "CNB（36 ms）".into(),
        installer_size: 24_800_000,
        release_notes: "【新特性】\n• 全局字体配置统一同步至所有设置与弹窗界面\n• 独立软件更新窗口，支持手动检查后按需下载与断点续传\n\n【修复与优化】\n• 精简关于页结构，减少常驻布局开销".into(),
        status: "发现新版本 v0.7.1，可在更新窗口中下载安装。".into(),
        ..Default::default()
    }
}

fn preview_ready_update_view() -> SettingsUpdateView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsUpdateView {
        managed: true,
        ready: true,
        progress: 100,
        current_version: version,
        latest_version: "0.7.1".into(),
        source: "CNB（36 ms）".into(),
        installer_size: 24_800_000,
        release_notes: "【新特性】\n• 全局字体配置统一同步至所有设置与弹窗界面\n• 独立软件更新窗口，支持后台静默下载后直接一键安装".into(),
        status: "v0.7.1 已下载并校验完成，确认后即可安装。".into(),
        ..Default::default()
    }
}
