//! Integration tests use GPUI's mock platform with the real panels, event routing and commands.
use super::{
    panel::{Action, Kind, Panel},
    preview::fixture,
    session::Session,
    settings::{Edit, Page, Slider},
};
use dock_core::{
    models::{BackgroundStyle, RenderMode},
    settings_ipc::{AppearanceEdit, ReleaseRouteMode, SettingsCommand as Cmd, StartupChoice},
    theme::{AccentColor, ThemeMode},
};
use gpui::{
    AppContext, Bounds, EntityInputHandler, Pixels, TestAppContext, VisualTestContext, point, px,
    size,
};
use std::{cell::RefCell, collections::BTreeMap, sync::mpsc};

// Native windows and release tests cannot read GPUI's debug selectors.
// Take the last measured hit rectangle on the UI thread, then require a
// fresh prepaint before clicking that control again.
thread_local! {
    static TRIGGERS: RefCell<BTreeMap<&'static str, Bounds<Pixels>>> =
        const { RefCell::new(BTreeMap::new()) };
}

pub(super) fn record_trigger(name: &'static str, bounds: Bounds<Pixels>) {
    TRIGGERS.with_borrow_mut(|map| map.insert(name, bounds));
}

pub(super) fn take_trigger(name: &'static str) -> Bounds<Pixels> {
    TRIGGERS
        .with_borrow_mut(|map| map.remove(name))
        .unwrap_or_else(|| panic!("missing prepaint for {name}"))
}

fn control_bounds(cx: &mut VisualTestContext, name: &'static str) -> Bounds<Pixels> {
    if cfg!(debug_assertions) {
        cx.debug_bounds(name)
            .unwrap_or_else(|| panic!("missing control {name}"))
    } else {
        take_trigger(name)
    }
}

fn click_control(cx: &mut VisualTestContext, name: &'static str) -> Bounds<Pixels> {
    let bounds = control_bounds(cx, name);
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
    bounds
}

#[gpui::test]
fn chinese_search_and_keyboard_controls(cx: &mut TestAppContext) {
    let (tx, rx) = mpsc::channel();
    let s = cx.new(|_| {
        let mut session = Session::new(fixture(), tx, false);
        session.d.values.motion.enabled = false;
        session
    });
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s.clone(), Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-k");
    cx.update(|w, app| {
        let field = panel.read(app).input.clone();
        assert!(field.read(app).focus.is_focused(w));
        field.update(app, |input, cx| {
            input.replace_and_mark_text_in_range(None, "tu", Some(2..2), w, cx);
            input.replace_text_in_range(None, "图标大小", w, cx);
            assert_eq!(input.text, "图标大小");
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|_, app| {
        let p = panel.read(app);
        assert_eq!(p.page, Page::Appearance);
        assert_eq!(p.target, Some("图标大小"));
        assert!(p.input.read(app).text.is_empty());
        assert!(p.search_results.is_empty());
        assert!(!p.target_pending);
    });
    // Select the first page from the rail and change theme through the actual select menu.
    click_control(cx, Page::General.title());
    cx.update(|_, app| assert_eq!(panel.read(app).page, Page::General));
    click_control(cx, "颜色主题");
    cx.update(|_, app| assert_eq!(panel.read(app).menu.as_ref().unwrap().name, "颜色主题"));
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    assert!(matches!(
        rx.try_recv(),
        Ok(Cmd::SetAppearance(AppearanceEdit::Theme(ThemeMode::Dark)))
    ));
    cx.update(|_, app| assert!(s.read(app).theme().dark));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn visible_switch_and_slider_tracks_align_with_combo_boxes(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    for scale in [1., 1.25, 1.5, 2.] {
        cx.simulate_scale_factor_change(scale);
        for width in [1000., 1500.] {
            cx.simulate_resize(size(px(width), px(800.)));
            cx.update(|w, app| {
                panel.update(app, |p, cx| p.act(Action::Page(Page::General), w, cx))
            });
            cx.run_until_parked();
            // Compare the visible border, not the menu anchor reconstructed from its inset.
            let combo = cx.debug_bounds("颜色主题").unwrap();
            let switch = take_trigger("开机自启动");
            let device = |x: Pixels| (f32::from(x) * scale).round() as i32;
            assert!(device(switch.right()).abs_diff(device(combo.right())) <= 1);
            cx.update(|w, app| {
                panel.update(app, |p, cx| p.act(Action::Page(Page::Appearance), w, cx))
            });
            cx.run_until_parked();
            let material = cx.debug_bounds("背景材质").unwrap();
            for name in ["背景透明度", "图标大小", "图标间距"] {
                let rail = take_trigger(name);
                assert!(device(rail.left()).abs_diff(device(material.left())) <= 1);
                assert_eq!(
                    device(rail.size.width),
                    device(px(crate::liquid::SLIDER_LENGTH)),
                    "{name} scale={scale} width={width}"
                );
            }
        }
    }
}

#[gpui::test]
fn dpi_and_responsive_layout_keep_scrollable_fields_reachable(cx: &mut TestAppContext) {
    let s = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s, Kind::Settings, w, cx));
    for scale in [1., 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3.] {
        cx.simulate_scale_factor_change(scale);
        for width in [380., 650., 1000., 1536.] {
            cx.simulate_resize(size(px(width), px(510.)));
            cx.run_until_parked();
            cx.update(|w, app| {
                assert_eq!(w.scale_factor(), scale);
                assert_eq!(w.viewport_size().width, px(width));
                let scroll = &panel.read(app).scroll;
                let rail = if width < 770. { 60. } else { 192. };
                assert_eq!(scroll.bounds().left(), px(rail));
                assert!(scroll.max_offset().y > px(0.));
            });
        }
    }
}

pub(super) fn rail_center(w: &gpui::Window, theme: crate::theme::Theme) -> Option<f32> {
    let scale = w.scale_factor();
    let color = crate::material::selection_wash(theme);
    w.painted_quads()
        .into_iter()
        .find(|q| {
            q.bounds.left().0 < 24. * scale
                && (q.bounds.size.height.0 - 38. * scale).abs() <= 1.
                && q.background
                    .as_solid()
                    .is_some_and(|c| u32::from(c.to_rgb()) == u32::from(color.to_rgb()))
        })
        .map(|q| q.bounds.center().y.0)
}

#[gpui::test]
fn sidebar_hover_never_transfers_to_another_row_on_navigation(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    let frame = |cx: &mut VisualTestContext| {
        cx.update(|w, app| {
            panel.update(app, |p, cx| {
                p.preview_dt = Some(std::time::Duration::from_millis(16));
                cx.notify();
            });
            w.draw(app).clear(app);
            let scale = w.scale_factor();
            w.painted_quads()
                .into_iter()
                .filter_map(|q| {
                    let alpha = q.background.as_solid()?.a;
                    (q.bounds.left().0 < 24. * scale
                        && (q.bounds.size.height.0 - 38. * scale).abs() <= 1.
                        && alpha > 0.001
                        && alpha <= 0.06)
                        .then_some(q.bounds.center().y.0 / scale)
                })
                .collect::<Vec<_>>()
        })
    };
    for width in [1000., 650.] {
        cx.simulate_resize(size(px(width), px(700.)));
        cx.run_until_parked();
        for page in [
            Page::Motion,
            Page::About,
            Page::General,
            Page::Behavior,
            Page::Appearance,
            Page::Diagnostics,
        ] {
            frame(cx);
            let point = take_trigger(page.title()).center();
            cx.simulate_mouse_move(point, None, Default::default());
            for _ in 0..8 {
                frame(cx);
            }
            let expected = f32::from(point.y);
            let hovered = frame(cx);
            assert!(
                !hovered.is_empty() && hovered.iter().all(|y| (*y - expected).abs() < 1.),
                "{page:?} expected {expected}, got {hovered:?}"
            );
            cx.simulate_click(point, Default::default());
            for _ in 0..14 {
                let hovered = frame(cx);
                assert!(
                    hovered.iter().all(|y| (*y - expected).abs() < 1.),
                    "{page:?} at {expected} transferred hover to {hovered:?}"
                );
            }
            assert!(frame(cx).is_empty());
            cx.update(|_, app| assert_eq!(panel.read(app).page, page));
            // Enter the selected row again. Its hidden hover must not
            // suddenly become visible if we click another row immediately.
            cx.simulate_mouse_move(gpui::point(px(320.), px(35.)), None, Default::default());
            cx.simulate_mouse_move(point, None, Default::default());
            for _ in 0..8 {
                assert!(frame(cx).is_empty());
            }
        }
        let first = take_trigger(Page::General.title()).center();
        cx.simulate_mouse_move(first, None, Default::default());
        cx.simulate_click(first, Default::default());
        assert!(frame(cx).is_empty(), "previous selection flashed on exit");
    }
}

#[gpui::test]
fn rail_indicator_stays_centered_across_separator_and_dpi(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) =
        cx.add_window_view(|w, cx| Panel::new(session.clone(), Kind::Settings, w, cx));
    for scale in [1., 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3.] {
        cx.simulate_scale_factor_change(scale);
        for width in [650., 1000.] {
            cx.simulate_resize(size(px(width), px(700.)));
            for page in Page::NAV.into_iter().chain([Page::Support]) {
                cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(page), w, cx)));
                cx.run_until_parked();
                cx.update(|w, app| {
                    let t = session.read(app).theme();
                    let row = take_trigger(page.parent().title());
                    let expected = f32::from(row.center().y) * scale;
                    let offset =
                        (rail_center(w, t).expect("missing navigation highlight") - expected).abs();
                    assert!(
                        offset <= 0.5,
                        "{page:?} at {scale}x, width {width} drifted {offset} px"
                    );
                });
            }
        }
    }
}

#[gpui::test]
fn caption_buttons_touch_the_top_right_at_all_widths(cx: &mut TestAppContext) {
    use crate::theme::{CAPTION_BUTTON_HEIGHT, CAPTION_BUTTON_WIDTH};
    struct Caption {
        panel: gpui::Entity<Panel>,
    }
    impl gpui::Render for Caption {
        fn render(
            &mut self,
            w: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            self.panel
                .update(cx, |p, cx| {
                    crate::components::Ui::new(p, w, cx).glass_caption()
                })
                .on_children_prepainted(|bounds, w, _| {
                    // Settings title, draggable space, Minimize, Close.
                    assert_eq!(bounds.len(), 4);
                    let mut edge = w.viewport_size().width;
                    let height = bounds.last().unwrap().size.height;
                    assert!(height >= px(CAPTION_BUTTON_HEIGHT));
                    for b in bounds.iter().rev().take(2) {
                        assert_eq!(b.top(), px(0.));
                        assert_eq!(b.right(), edge);
                        assert_eq!(b.size, size(px(CAPTION_BUTTON_WIDTH), height));
                        edge = b.left();
                    }
                })
        }
    }
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (_view, cx) = cx.add_window_view(|w, cx| Caption {
        panel: cx.new(|cx| Panel::new(session, Kind::Settings, w, cx)),
    });
    for width in [380., 1000., 1600.] {
        cx.simulate_resize(size(px(width), px(700.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-back").is_none());
        assert!(cx.debug_bounds("max").is_none());
        assert!(cx.debug_bounds("restore").is_none());
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_caption_and_page_back_keep_layout_on_hover_press_and_cancel(cx: &mut TestAppContext) {
    use gpui::MouseButton;
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Licenses), w, cx)));
    cx.run_until_parked();
    let buttons = [
        ("min", "最小化"),
        ("close", "关闭"),
        ("settings-back", "返回"),
    ];
    let bounds = |cx: &mut VisualTestContext| buttons.map(|(id, _)| control_bounds(cx, id));
    let initial = bounds(cx);
    assert!(initial[2].top() >= initial[1].bottom());
    let outside = point(px(500.), px(24.));
    for ((_, name), area) in buttons.into_iter().zip(initial) {
        let center = area.center();
        cx.simulate_mouse_move(center, None, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| assert_eq!(panel.read(app).caption_hover, Some(name)));
        assert_eq!(bounds(cx), initial);
        cx.simulate_mouse_down(center, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| assert_eq!(panel.read(app).press, Some(name)));
        assert_eq!(bounds(cx), initial);
        cx.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| {
            let p = panel.read(app);
            assert_eq!(p.page, Page::Licenses);
            assert_eq!((p.caption_hover, p.press), (None, None));
        });
        assert_eq!(bounds(cx), initial);
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn about_links_and_support_return_keep_the_scrolled_position(cx: &mut TestAppContext) {
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    let session = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(380.), px(700.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::About), w, cx)));
    cx.run_until_parked();
    let row_top = cx.debug_bounds("问题反馈").unwrap().top();
    for (selector, cmd) in [
        ("问题反馈", Cmd::OpenGithubIssues),
        ("GitHub 发布页", Cmd::OpenGithubReleases),
        ("CNB 发布页", Cmd::OpenCnbReleases),
    ] {
        let link = cx.debug_bounds(selector).unwrap();
        assert_eq!(link.top(), row_top);
        assert!(link.right() <= px(380.));
        cx.simulate_click(link.center(), Default::default());
        cx.run_until_parked();
        assert!(
            rx.try_iter()
                .any(|sent| std::mem::discriminant(&sent) == std::mem::discriminant(&cmd)),
            "{selector}"
        );
    }
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.run_until_parked();
    cx.update(|_, app| {
        panel.update(app, |p, cx| {
            p.scroll.scroll_to_bottom();
            cx.notify();
        })
    });
    cx.run_until_parked();
    let before = cx.update(|_, app| panel.read(app).scroll.offset());
    assert!(before.y < px(0.));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Support), w, cx)));
    cx.run_until_parked();
    let store = cx.debug_bounds("support-store").unwrap();
    cx.simulate_click(store.center(), Default::default());
    cx.run_until_parked();
    assert!(
        rx.try_iter()
            .any(|cmd| matches!(cmd, Cmd::OpenMicrosoftStore))
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_, app| {
        assert_eq!(panel.read(app).page, Page::About);
        assert_eq!(panel.read(app).scroll.offset(), before);
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn support_codes_share_the_store_edges_at_all_widths(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Support), w, cx)));
    for scale in [1., 1.25, 2., 3.] {
        cx.simulate_scale_factor_change(scale);
        for width in [380., 480., 650., 770., 1000., 1600.] {
            cx.simulate_resize(size(px(width), px(700.)));
            cx.run_until_parked();
            let left = cx.debug_bounds("微信支付").unwrap();
            let right = cx.debug_bounds("支付宝").unwrap();
            let store = cx.debug_bounds("support-store").unwrap();
            let center = cx.update(|_, app| panel.read(app).scroll.bounds().center().x);
            assert!((left.left() - store.left()).abs() <= px(1.));
            assert!((right.right() - store.right()).abs() <= px(1.));
            assert!((store.center().x - center).abs() <= px(1.));
            assert!((left.size.width - right.size.width).abs() <= px(1.));
            assert!(left.right() < right.left() && left.bottom() < store.top());
            assert!(left.top() == right.top() && left.size.width >= px(128.));
        }
    }
}

#[gpui::test]
fn attached_windows_follow_settings_and_update_is_independent(cx: &mut TestAppContext) {
    let mut d = fixture();
    d.values.motion.enabled = false;
    let s = cx.new(|_| Session::new(d, mpsc::channel().0, false));
    let weak = s.downgrade();
    cx.update(|app| {
        app.on_window_closed(move |app, id| {
            let _ = weak.update(app, |s, cx| s.closed(id, cx));
        })
        .detach()
    });
    for kind in [Kind::Settings, Kind::Fonts, Kind::Icons, Kind::Update] {
        s.update(cx, |s, cx| {
            s.open(kind, cx);
            s.open(kind, cx)
        });
        cx.run_until_parked();
    }
    assert_eq!(cx.windows().len(), 4);
    let main = cx
        .windows()
        .into_iter()
        .find_map(|h| {
            let window = h.downcast::<Panel>()?;
            window
                .update(cx, |p, _, _| p.kind == Kind::Settings)
                .ok()?
                .then_some(window)
        })
        .unwrap();
    main.update(cx, |p, w, cx| p.act(Action::Close, w, cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    let update = cx.windows()[0].downcast::<Panel>().unwrap();
    update
        .update(cx, |p, _, _| assert_eq!(p.kind, Kind::Update))
        .unwrap();
}

#[gpui::test]
fn aux_windows_repaint_with_the_settings_theme(cx: &mut TestAppContext) {
    use dock_core::settings_ipc::{DockToUiEvent, SettingsUpdate};
    let mut data = fixture();
    data.values.appearance.theme = ThemeMode::System;
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, true));
    for kind in [
        Kind::Settings,
        Kind::Fonts,
        Kind::Icons,
        Kind::Update,
        Kind::Announcement,
        Kind::Notice,
    ] {
        let (_, window) = cx.add_window_view(|w, cx| Panel::new(session.clone(), kind, w, cx));
        window.simulate_resize(size(px(810.), px(600.)));
        window.run_until_parked();
        #[cfg(debug_assertions)]
        {
            let minimize = control_bounds(window, "min");
            let close = control_bounds(window, "close");
            assert_eq!(minimize.right(), close.left(), "{kind:?}");
            assert_eq!(close.right(), px(810.), "{kind:?}");
            assert!(window.debug_bounds("max").is_none(), "{kind:?}");
            assert!(window.debug_bounds("restore").is_none(), "{kind:?}");
        }
    }
    // Reuse the original window handles. Checking Session::theme() alone
    // would miss a window that still paints a legacy canvas or never redraws.
    let windows = cx.windows();
    assert_eq!(windows.len(), 6);
    let verify = |cx: &mut TestAppContext, dark| {
        cx.run_until_parked();
        let expected = u32::from(crate::material::canvas_color(dark).to_rgb());
        for handle in &windows {
            let panel = handle.downcast::<Panel>().unwrap();
            panel
                .update(cx, |p, w, _| {
                    let view = w.viewport_size().scale(w.scale_factor());
                    let painted = w.painted_quads().into_iter().any(|q| {
                        q.bounds.size == view
                            && q.background
                                .as_solid()
                                .is_some_and(|bg| u32::from(bg.to_rgb()) == expected)
                    });
                    assert!(painted, "stale canvas in {:?}, dark={dark}", p.kind);
                })
                .unwrap();
        }
    };
    verify(cx, false);
    session.update(cx, |s, cx| {
        s.event(
            DockToUiEvent::UpdateSettings(Box::new(SettingsUpdate {
                system_dark: Some(true),
                ..Default::default()
            })),
            cx,
        );
    });
    verify(cx, true);
    session.update(cx, |s, cx| s.edit(Edit::Theme(ThemeMode::Light), cx));
    verify(cx, false);
}

#[cfg(debug_assertions)]
#[gpui::test]
fn elevated_notice_fits_its_actions_and_keeps_long_help_separate(cx: &mut TestAppContext) {
    use dock_core::settings_ipc::{NoticeKind, UiLaunchMode};
    let mut data = fixture();
    data.mode = UiLaunchMode::Notice(NoticeKind::ElevatedWarning);
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, true));
    let (panel, window) =
        cx.add_window_view(|w, cx| Panel::new(session.clone(), Kind::Notice, w, cx));
    let initial = window.update(|_, app| {
        Kind::Notice
            .options(session.read(app), app, true)
            .window_bounds
            .unwrap()
            .get_bounds()
            .size
    });
    for scale in [1., 1.25, 1.5, 2., 3.] {
        window.simulate_scale_factor_change(scale);
        for width in [initial.width, px(380.)] {
            window.simulate_resize(size(width, initial.height));
            window.run_until_parked();
            let keep = control_bounds(window, "keep-running");
            let quit = control_bounds(window, "quit-dock");
            assert!(keep.left() >= px(0.) && quit.right() <= width);
            assert!(keep.right() < quit.left() && keep.top() == quit.top());
            let margin = initial.height - quit.bottom();
            assert!(
                margin >= px(12.) && margin < px(60.),
                "footer margin {margin:?}"
            );
            window.update(|_, app| assert!(panel.read(app).scroll.max_offset().y <= px(1.)));
        }
    }
    window.update(|_, app| {
        session.update(app, |s, cx| {
            s.notice = NoticeKind::BuiltinAdminApproval;
            let larger = Kind::Notice
                .options(s, cx, true)
                .window_bounds
                .unwrap()
                .get_bounds()
                .size;
            assert!(larger.height > initial.height && larger.width > initial.width);
            cx.notify();
        });
    });
    window.run_until_parked();
    assert!(window.debug_bounds("quit-dock").is_none());
    window.update(|_, app| assert!(panel.read(app).scroll.max_offset().y > px(0.)));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn aux_managers_share_draggable_tabs_and_search(cx: &mut TestAppContext) {
    use gpui::MouseButton;
    for kind in [Kind::Fonts, Kind::Icons] {
        let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
        let (panel, window) = cx.add_window_view(|w, cx| Panel::new(session, kind, w, cx));
        for width in [380., 890.] {
            window.simulate_resize(size(px(width), px(660.)));
            window.run_until_parked();
            let field = control_bounds(window, "settings-search-field");
            window.simulate_keystrokes("ctrl-k");
            window.update(|w, app| {
                let input = panel.read(app).input.clone();
                assert!(input.read(app).focus.is_focused(w));
                input.update(app, |q, cx| q.replace_text_in_range(None, "测试", w, cx));
            });
            window.run_until_parked();
            let close = control_bounds(window, "close-search");
            let expanded = control_bounds(window, "settings-search-field");
            assert!(expanded.right() <= close.left() && close.right() <= px(width));
            click_control(window, "close-search");
            window.update(|_, app| assert!(panel.read(app).input.read(app).text.is_empty()));
            assert_eq!(field, control_bounds(window, "settings-search-field"));
        }
        let drag = |window: &mut VisualTestContext, from, to, before, after| {
            let a = control_bounds(window, from).center();
            let b = control_bounds(window, to).center();
            window.simulate_mouse_down(a, MouseButton::Left, Default::default());
            window.simulate_mouse_move(b, MouseButton::Left, Default::default());
            window.run_until_parked();
            window.update(|_, app| {
                let p = panel.read(app);
                assert!(p.tab_drag.is_some());
                assert_eq!((p.tab, p.filter), before);
            });
            window.simulate_mouse_up(b, MouseButton::Left, Default::default());
            window.run_until_parked();
            window.update(|_, app| {
                let p = panel.read(app);
                assert!(p.tab_drag.is_none() && p.press.is_none());
                assert_eq!((p.tab, p.filter), after);
            });
        };
        if kind == Kind::Icons {
            drag(window, "图标包", "应用图标", (0, 0), (1, 0));
            drag(window, "全部", "自定义", (1, 0), (1, 2));
            drag(window, "自定义", "未匹配", (1, 2), (1, 1));
            drag(window, "应用图标", "图标包", (1, 1), (0, 0));
        } else {
            drag(window, "全部", "云端", (0, 0), (0, 2));
            drag(window, "云端", "已安装", (0, 2), (0, 1));
        }
    }
}

#[test]
fn every_material_and_render_mode_is_searchable_and_sent_as_a_single_field() {
    let mut d = fixture();
    for style in BackgroundStyle::ALL {
        assert!(crate::pages::results(style.label()).contains(&(Page::Appearance, "背景材质")));
        let cmd = Edit::Material(style).apply(&mut d);
        assert!(matches!(cmd, Cmd::SetAppearance(AppearanceEdit::Material(s)) if s == style));
        assert_eq!(d.values.appearance.background_style, style);
    }
    for mode in RenderMode::ALL {
        assert!(crate::pages::results(mode.label()).contains(&(Page::Appearance, "渲染模式")));
        let cmd = Edit::RenderMode(mode).apply(&mut d);
        assert!(matches!(cmd, Cmd::SetAppearance(AppearanceEdit::RenderMode(m)) if m == mode));
        assert_eq!(d.values.appearance.render_mode, mode);
    }
    for alias in ["智能模式", "GPU 加速", "CPU", "auto"] {
        assert!(crate::pages::results(alias).contains(&(Page::Appearance, "渲染模式")));
    }
    for alias in ["合成器", "曲面折射", "分区折射", "边缘折射", "边缘增强"] {
        assert!(crate::pages::results(alias).contains(&(Page::Appearance, "精确折射")));
    }
    for alias in ["实时背景", "系统合成器", "动态壁纸", "壁纸折射"] {
        assert!(crate::pages::results(alias).contains(&(Page::Appearance, "实时折射")));
    }
}

#[test]
fn commands_preserve_latest_settings_and_preference_siblings() {
    let mut d = fixture();
    d.values.appearance.accent = AccentColor::Violet;
    let Cmd::Apply(v) = Edit::Number(Slider::Spacing, 29.).apply(&mut d) else {
        panic!()
    };
    assert_eq!(v.appearance.spacing, 29.);
    assert_eq!(v.appearance.accent, AccentColor::Violet);
    assert!(matches!(
        Edit::Startup(false).apply(&mut d),
        Cmd::SetStartup { enabled: false, .. }
    ));
    assert!(matches!(
        Edit::Method(StartupChoice::Run).apply(&mut d),
        Cmd::SetStartupMode(StartupChoice::Run)
    ));
    assert!(matches!(
        Edit::Startup(true).apply(&mut d),
        Cmd::SetStartup {
            enabled: true,
            mode: StartupChoice::Run
        }
    ));
    Edit::Source(ReleaseRouteMode::Github).apply(&mut d);
    assert!(matches!(
        Edit::Interval(12).apply(&mut d),
        Cmd::SetUpdateConfig {
            check_interval_hours: 12,
            route_mode: ReleaseRouteMode::Github,
            check_on_startup: true,
            notify_popup: true
        }
    ));
    assert!(matches!(
        Edit::Popup(false).apply(&mut d),
        Cmd::SetAnnouncementConfig {
            enabled: true,
            popup_enabled: false
        }
    ));
}

#[gpui::test]
fn slider_tracks_the_grab_point_between_steps_and_snaps_on_release(cx: &mut TestAppContext) {
    use gpui::MouseButton;

    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.behavior.auto_hide = true;
    data.values.behavior.auto_hide_delay_ms = 800;
    let session = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_scale_factor_change(1.25);
    cx.simulate_resize(size(px(1000.), px(740.)));
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            p.preview_dt = Some(std::time::Duration::from_millis(16));
            p.act(Action::Page(Page::Behavior), w, cx)
        })
    });
    cx.run_until_parked();
    let rail = take_trigger("收起延迟");
    // Read the actual fill edge in device pixels. Its endpoint and the
    // glass thumb share the same continuous position.
    let frame = |cx: &mut VisualTestContext| {
        cx.update(|w, app| {
            panel.update(app, |_, cx| cx.notify());
            w.draw(app).clear(app);
            let scale = w.scale_factor();
            w.painted_quads()
                .into_iter()
                .find(|q| {
                    (q.bounds.center().y.0 - f32::from(rail.center().y) * scale).abs() <= 1.
                        && (q.bounds.left().0 - f32::from(rail.left()) * scale).abs() <= 1.
                        && q.bounds.size.width.0 < f32::from(rail.size.width) * scale - 1.
                })
                .expect("slider fill")
                .bounds
                .right()
                .0
        })
    };
    let start = frame(cx);
    let at = |dx: f32| rail.center() + point(px(10. + dx), px(0.));
    cx.simulate_mouse_down(at(0.), MouseButton::Left, Default::default());
    for _ in 0..9 {
        assert_eq!(frame(cx), start, "grabbing the shoulder moved the thumb");
    }
    // One setting step is 6 DIP. A 2 DIP movement must change the
    // preview without writing the same value back to the Dock.
    cx.simulate_mouse_move(at(2.), MouseButton::Left, Default::default());
    let between = frame(cx);
    assert!((between - start - 2.5).abs() <= 1.);
    assert!(rx.try_recv().is_err());
    // Only mouse-up crosses the midpoint. The lens aligns to the next
    // tick from the last visible position, without an immediate jump.
    cx.simulate_mouse_up(at(4.), MouseButton::Left, Default::default());
    let Cmd::Apply(values) = rx.try_recv().expect("final drag edit") else {
        panic!("wrong slider command");
    };
    assert_eq!(values.behavior.auto_hide_delay_ms, 850);
    assert!(rx.try_recv().is_err());
    let mut last = frame(cx);
    assert!((last - between).abs() <= 1.);
    for _ in 0..12 {
        let next = frame(cx);
        assert!(next >= last);
        last = next;
    }
    assert!((last - start - 7.5).abs() <= 1.);
    cx.update(|_, app| assert!(!panel.read(app).dragging_control()));
    cx.simulate_keystrokes("left");
    assert!(matches!(rx.try_recv(), Ok(Cmd::Apply(v)) if v.behavior.auto_hide_delay_ms == 800));
}

#[gpui::test]
fn slider_drag_preserves_host_updates_and_stops_on_mouse_up(cx: &mut TestAppContext) {
    use dock_core::settings_ipc::{DockToUiEvent, SettingsUpdate, TrayAppearance};
    use gpui::MouseButton;
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    let s = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s.clone(), Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Appearance), w, cx)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let track = control_bounds(cx, "背景透明度");
    let at = |fraction: f32| point(track.left() + track.size.width * fraction, track.center().y);
    cx.simulate_mouse_down(at(0.2), MouseButton::Left, Default::default());
    let Cmd::Apply(first) = rx.try_recv().unwrap() else {
        panic!("missing drag start")
    };
    assert!(first.appearance.opacity < 0.3);
    cx.update(|_, app| {
        s.update(app, |session, cx| {
            let mut values = session.d.values.clone();
            values.appearance.accent = AccentColor::Pink;
            session.event(
                DockToUiEvent::UpdateSettings(Box::new(SettingsUpdate {
                    values: Some(values),
                    ..Default::default()
                })),
                cx,
            );
            let mut stale = fixture().values.appearance;
            stale.render_mode = RenderMode::Cpu;
            stale.background_style = BackgroundStyle::Aurora;
            let tray = SettingsUpdate {
                tray_appearance: Some(TrayAppearance::from(&stale)),
                ..Default::default()
            };
            let wire = serde_json::to_vec(&tray).unwrap();
            session.event(
                DockToUiEvent::UpdateSettings(serde_json::from_slice(&wire).unwrap()),
                cx,
            );
            assert_eq!(
                session.d.values.appearance.opacity,
                first.appearance.opacity
            );
        })
    });
    cx.simulate_mouse_move(at(0.8), MouseButton::Left, Default::default());
    cx.simulate_mouse_up(at(0.8), MouseButton::Left, Default::default());
    cx.simulate_mouse_move(at(0.3), None, Default::default());
    let Cmd::Apply(second) = rx.try_recv().unwrap() else {
        panic!("missing drag update")
    };
    assert!(second.appearance.opacity > first.appearance.opacity);
    assert!(second.appearance.opacity > 0.7);
    assert_eq!(second.appearance.accent, AccentColor::Pink);
    assert_eq!(second.appearance.render_mode, RenderMode::Cpu);
    assert_eq!(second.appearance.background_style, BackgroundStyle::Aurora);
    assert!(rx.try_recv().is_err());
    cx.update(|_, app| assert!(panel.read(app).drag.is_none()));
}

#[gpui::test]
fn font_manager_batch_obeys_filters_and_finishing_clears_selection(cx: &mut TestAppContext) {
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    let s = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s.clone(), Kind::Fonts, w, cx));
    cx.simulate_resize(size(px(810.), px(630.)));
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            p.act(Action::SelectFont("smiley-sans".into()), w, cx);
            p.act(Action::SelectFont("open-runde".into()), w, cx);
            p.act(Action::Filter(2), w, cx);
        })
    });
    cx.run_until_parked();
    click_control(cx, "batch-install");
    assert!(
        matches!(rx.try_recv(),Ok(Cmd::DownloadFonts(ids)) if ids==["smiley-sans","open-runde"])
    );
    for busy in [true, false] {
        cx.update(|_, app| {
            s.update(app, |state, cx| {
                state.d.font_manage.busy = busy;
                cx.notify()
            })
        });
        cx.run_until_parked();
    }
    cx.update(|_, app| assert!(panel.read(app).selected.is_empty()));
}

#[gpui::test]
fn narrow_search_and_confirmation_are_keyboard_accessible(cx: &mut TestAppContext) {
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    let s = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(380.), px(460.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-k");
    cx.update(|w, app| {
        let field = panel.read(app).input.clone();
        field.update(app, |s, cx| s.replace_text_in_range(None, "图标", w, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    cx.update(|w, app| {
        assert_eq!(
            panel.read(app).target,
            Some(crate::pages::results("图标")[1].1)
        );
        assert!(!panel.read(app).nav_search);
        panel.update(app, |p, cx| {
            p.act(
                Action::Confirm("恢复默认设置？", "确认后将重置", Cmd::Reset),
                w,
                cx,
            )
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.update(|w, app| {
        assert!(panel.read(app).confirm.is_none());
        assert!(rx.try_recv().is_err());
        panel.update(app, |p, cx| {
            p.act(
                Action::Confirm("恢复默认设置？", "确认后将重置", Cmd::Reset),
                w,
                cx,
            )
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("tab tab enter");
    assert!(matches!(rx.try_recv(), Ok(Cmd::Reset)));
}

#[gpui::test]
fn picker_filters_when_icons_arrive_and_when_search_changes(cx: &mut TestAppContext) {
    use crate::panel::IconPicker;

    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Icons, w, cx));
    let input = cx.update(|_, app| {
        panel.update(app, |p, _| {
            p.picker = Some(IconPicker::new(1, "App".into(), "minimal-rounded".into()));
            p.input.clone()
        })
    });
    cx.update(|w, app| input.update(app, |q, cx| q.set_text("  cAt ".into(), w, cx)));
    cx.update(|_, app| {
        panel.update(app, |p, cx| {
            let entries = ["CAT.png", "猫.png", "Cat2.png"]
                .map(|name| (name.to_owned(), name.into()))
                .into();
            let picker = p.picker.as_mut().unwrap();
            picker.loaded(entries, &input.read(cx).text);
            assert!(
                picker
                    .matches()
                    .map(|(s, _)| s.as_str())
                    .eq(["CAT.png", "Cat2.png"])
            );
        });
    });
    for (text, count) in [("猫", 1), ("dog", 0), ("   ", 3), ("", 3)] {
        cx.update(|w, app| input.update(app, |q, cx| q.set_text(text.into(), w, cx)));
        cx.update(|_, app| {
            assert_eq!(
                panel.read(app).picker.as_ref().unwrap().matches().len(),
                count
            );
        });
    }
}

#[gpui::test]
fn pack_switch_followed_by_slider_and_manual_icon_use_latest_ids(cx: &mut TestAppContext) {
    use crate::panel::IconPicker;
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    let id = data.dock_item_icons[0].id;
    let s = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s, Kind::Icons, w, cx));
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            p.act(
                Action::Send(Cmd::ApplyIconPack("minimal-rounded".into())),
                w,
                cx,
            );
            p.act(Action::Edit(Edit::Number(Slider::Size, 60.)), w, cx);
            let mut picker = IconPicker::new(id, "App".into(), "minimal-rounded".into());
            picker.loaded(
                (0..1200)
                    .map(|i| (format!("{i}.png"), Default::default()))
                    .collect(),
                "",
            );
            p.picker = Some(picker);
            p.act(Action::GridPage(12), w, cx);
        })
    });
    cx.run_until_parked();
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            assert_eq!(p.grid_page, 12);
            p.act(Action::SetIcon("989.png".into()), w, cx);
            assert!(p.picker.is_none());
        })
    });
    assert!(matches!(rx.try_recv(),Ok(Cmd::ApplyIconPack(pack)) if pack=="minimal-rounded"));
    assert!(
        matches!(rx.try_recv(),Ok(Cmd::Apply(v)) if v.appearance.icon_pack=="minimal-rounded"&&v.appearance.icon_size==60.)
    );
    assert!(
        matches!(rx.try_recv(),Ok(Cmd::SetItemPackIcon{item_id,pack_id,rel_path}) if item_id==id&&pack_id=="minimal-rounded"&&rel_path=="989.png")
    );
}

#[test]
fn hotkey_recorder_ignores_existing_keyboard_state_and_cancels() {
    use crate::hotkey::{HotkeyPollOutcome as Result, HotkeyRecorder};
    use dock_platform_windows::HotkeyKeyboardSample as Sample;
    let mut recorder = HotkeyRecorder::default();
    let held = Sample {
        key: Some(0x44),
        ..Default::default()
    };
    recorder.start(held);
    assert_eq!(recorder.poll(held), Result::Idle);
    recorder.poll(Sample::default());
    assert!(matches!(recorder.poll(held), Result::Rejected(_)));
    recorder.poll(Sample::default());
    assert!(
        matches!(recorder.poll(Sample{ctrl:true,alt:true,..held}),Result::Committed(k) if k.key==0x44)
    );
    assert!(!recorder.is_active());
    recorder.start(Sample::default());
    assert_eq!(
        recorder.poll(Sample {
            escape: true,
            ..Default::default()
        }),
        Result::Cancelled
    );
    assert!(!recorder.is_active());
}

#[gpui::test]
fn material_and_render_mode_menus_work_at_every_scale(cx: &mut TestAppContext) {
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    let session = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) =
        cx.add_window_view(|w, cx| Panel::new(session.clone(), Kind::Settings, w, cx));
    // A short window forces the nine-item popup to scroll.
    cx.simulate_resize(size(px(1000.), px(510.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Appearance), w, cx)));
    for scale in [1., 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3.] {
        cx.simulate_scale_factor_change(scale);
        cx.run_until_parked();
        for (index, style) in BackgroundStyle::ALL.into_iter().enumerate() {
            click_control(cx, "背景材质");
            cx.simulate_keystrokes(if index == 0 { "home" } else { "down" });
            cx.run_until_parked();
            let at = cx.update(|w, app| {
                let p = panel.read(app);
                let menu = p.menu.as_ref().expect("material menu");
                assert_eq!(menu.name, "背景材质");
                assert_eq!(menu.options.len(), 9);
                assert_eq!(menu.cursor, index);
                assert_eq!(menu.options[index].0, style.label());
                let list = &p.list_scroll;
                assert!(list.bounds().bottom() <= w.viewport_size().height);
                let item = list.bounds_for_item(index).unwrap();
                let at = item.center() + list.offset();
                assert!(list.bounds().contains(&at), "{style:?} at {scale}x");
                at
            });
            cx.simulate_click(at, Default::default());
            cx.run_until_parked();
            assert!(
                matches!(
                    rx.try_recv(), Ok(Cmd::SetAppearance(AppearanceEdit::Material(s))) if s == style
                ),
                "{style:?} at {scale}x"
            );
            cx.update(|_, app| {
                assert!(panel.read(app).menu.is_none());
                assert_eq!(
                    session.read(app).d.values.appearance.background_style,
                    style
                );
            });
        }
        for (index, mode) in RenderMode::ALL.into_iter().enumerate() {
            click_control(cx, "渲染模式");
            cx.update(|_, app| assert_eq!(panel.read(app).menu.as_ref().unwrap().name, "渲染模式"));
            cx.simulate_keystrokes(if index == 0 {
                "home enter"
            } else {
                "down enter"
            });
            cx.run_until_parked();
            assert!(
                matches!(
                    rx.try_recv(), Ok(Cmd::SetAppearance(AppearanceEdit::RenderMode(m))) if m == mode
                ),
                "{mode:?} at {scale}x"
            );
            cx.update(|_, app| {
                assert!(panel.read(app).menu.is_none());
                assert_eq!(session.read(app).d.values.appearance.render_mode, mode);
            });
        }
    }
}

#[gpui::test]
fn menus_track_the_trigger_and_stay_clear_of_its_edges(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.run_until_parked();
    let trigger = click_control(cx, "颜色主题");
    cx.update(|w, app| {
        let anchor = panel.read(app).menu.as_ref().unwrap().anchor.get();
        assert_eq!(anchor, trigger);
        assert_eq!(anchor.size.height, px(34.));
        assert_eq!(anchor.size.width, px(248.));
        for y in [28., 150., 340., 638.] {
            let mut trigger = anchor;
            trigger.origin.y = px(y);
            let list = crate::components::menu_bounds(trigger, w.viewport_size(), 14);
            assert_eq!(list.left(), trigger.left());
            assert_eq!(list.right(), trigger.right());
            assert!(list.bottom() < trigger.top() || list.top() > trigger.bottom());
            assert!(list.top() >= px(8.) && list.bottom() <= px(692.));
        }
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_controls_hold_position_during_wheel_and_touchpad_input(cx: &mut TestAppContext) {
    use gpui::{MouseButton, ScrollDelta, ScrollEvent, TouchPhase};

    let mut data = fixture();
    data.values.appearance.background_style = BackgroundStyle::LiquidGlass;
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_scale_factor_change(1.25);
    cx.simulate_resize(size(px(1000.), px(510.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Appearance), w, cx)));
    cx.run_until_parked();

    let scroll = cx.update(|_, app| panel.read(app).scroll.clone());
    let event = |position, delta| ScrollEvent {
        position,
        delta,
        touch_phase: TouchPhase::Started,
        ..Default::default()
    };
    let wheel = ScrollDelta::Lines(point(0., -1.));
    cx.simulate_event(event(scroll.bounds().center(), wheel));
    cx.run_until_parked();
    assert!(scroll.offset().y < px(0.));

    for name in ["背景透明度", "实时折射"] {
        let before = scroll.offset();
        let bounds = cx.debug_bounds(name).unwrap();
        let start = bounds.center();
        for delta in [
            ScrollDelta::Lines(point(-1., 0.)),
            ScrollDelta::Pixels(point(px(-24.), px(-2.))),
        ] {
            cx.simulate_event(event(start, delta));
            cx.run_until_parked();
            assert_eq!(scroll.offset(), before);
        }

        let end = start + point(px(10.), px(3.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| assert_eq!(panel.read(app).press, Some(name)));
        for delta in [wheel, ScrollDelta::Pixels(point(px(0.), px(18.)))] {
            cx.simulate_event(event(end, delta));
            cx.run_until_parked();
            assert_eq!(scroll.offset(), before);
            assert_eq!(cx.debug_bounds(name).unwrap(), bounds);
        }

        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.simulate_event(event(end, wheel));
        cx.run_until_parked();
        assert!(scroll.offset().y < before.y);
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn glass_tabs_preview_on_press_and_commit_only_inside(cx: &mut TestAppContext) {
    use gpui::MouseButton;
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    let session = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(700.)));
    let state = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            let p = panel.read(app);
            if p.press.is_none() {
                assert!(p.tab_drag.is_none());
            }
            (p.press, (p.tab, p.filter))
        })
    };
    for (page, first, last, selected) in [
        (Page::Licenses, "开源组件", "字体授权", (1, 0)),
        (Page::Announcements, "全部", "重要", (0, 2)),
    ] {
        cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(page), w, cx)));
        cx.run_until_parked();
        if page == Page::Announcements {
            assert!(matches!(rx.try_recv(), Ok(Cmd::CheckAnnouncementsIfNeeded)));
        }
        let bounds =
            |cx: &mut VisualTestContext| [first, last].map(|name| control_bounds(cx, name));
        let initial = bounds(cx);
        let target = initial[1].center();
        let outside = point(target.x, initial[1].bottom() + px(12.));
        for release in [outside, target] {
            cx.simulate_mouse_down(target, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert_eq!(state(cx), (Some(last), (0, 0)));
            assert_eq!(bounds(cx), initial);
            cx.simulate_mouse_move(release, MouseButton::Left, Default::default());
            cx.simulate_mouse_up(release, MouseButton::Left, Default::default());
            cx.run_until_parked();
            let expected = if release == target { selected } else { (0, 0) };
            assert_eq!(state(cx), (None, expected));
            assert_eq!(bounds(cx), initial);
        }
        let start = initial[0].center();
        cx.simulate_click(start, Default::default());
        cx.run_until_parked();
        assert_eq!(state(cx), (None, (0, 0)));

        // Releasing over the original button can synthesize a GPUI click
        // even after Escape has cancelled the gesture.
        cx.simulate_mouse_down(target, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(state(cx), (None, (0, 0)));
        cx.simulate_mouse_up(target, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(state(cx), (None, (0, 0)));

        // Half a cell must be a fractional preview even on a three-way rail.
        // Crossing a whole cell must not replace the content until mouse-up.
        let half = point(initial[0].size.width * 0.5, px(0.));
        let end_index = selected.0.max(selected.1) as f32;
        for (from, to, release, before, after) in [
            (start, target, outside, (0, 0), (0, 0)),
            (start, target, target, (0, 0), selected),
            (target, start, start, selected, (0, 0)),
        ] {
            let (mid, expected) = if from == start {
                (start + half, 0.5)
            } else {
                (target - half, end_index - 0.5)
            };
            cx.simulate_mouse_down(from, MouseButton::Left, Default::default());
            cx.simulate_mouse_move(mid, MouseButton::Left, Default::default());
            cx.run_until_parked();
            cx.update(|_, app| {
                let p = panel.read(app);
                let pos = p.tab_drag.as_ref().expect("active tab drag").position;
                assert!((pos - expected).abs() < 0.02, "{page:?} at {pos}");
                assert_eq!((p.tab, p.filter), before);
            });
            assert_eq!(bounds(cx), initial);
            cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert_eq!(state(cx).1, before);
            cx.simulate_mouse_up(release, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert_eq!(state(cx), (None, after));
            assert_eq!(bounds(cx), initial);
        }
        // A page change restores panel focus. Focus the last cell without
        // selecting it, then activate it with a keyboard press and release.
        cx.simulate_mouse_down(target, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(state(cx), (None, (0, 0)));
        cx.simulate_keystrokes("space");
        cx.update(|w, app| {
            use gpui::{InputEvent, KeyUpEvent, Keystroke};
            let keystroke = Keystroke::parse_with_os("space", app.platform_info().os).unwrap();
            w.dispatch_event(KeyUpEvent { keystroke }.to_platform_input(), app);
        });
        cx.run_until_parked();
        assert_eq!(state(cx), (None, selected));
        if page == Page::Announcements {
            // A release between stops should snap to the closest one, even
            // when the final motion was delivered only with the mouse-up.
            let release = target - half * 1.4;
            cx.simulate_mouse_down(target, MouseButton::Left, Default::default());
            cx.simulate_mouse_up(release, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert_eq!(state(cx), (None, (0, 1)));
        }
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn precise_liquid_refraction_requires_an_explicit_click_and_keeps_the_choice(
    cx: &mut TestAppContext,
) {
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    data.values.appearance.background_style = BackgroundStyle::Frosted;
    data.values.appearance.liquid_window_refraction = false;
    assert!(!data.values.appearance.precise_liquid_refraction);
    let session = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) =
        cx.add_window_view(|w, cx| Panel::new(session.clone(), Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(780.)));

    let result = (Page::Appearance, "精确折射");
    assert_eq!(crate::pages::results("精确折射").first(), Some(&result));
    let locate = |cx: &mut VisualTestContext, expected| {
        cx.update(|w, app| {
            panel.update(app, |p, cx| {
                p.act(Action::Locate(result.0, result.1), w, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, app| {
            assert_eq!(panel.read(app).target, Some(expected));
            assert!(!panel.read(app).target_pending);
        });
        assert!(rx.try_recv().is_err());
    };
    locate(cx, "背景材质");
    assert!(cx.debug_bounds("精确折射").is_none());
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            p.act(Edit::Material(BackgroundStyle::LiquidGlass).into(), w, cx)
        })
    });
    cx.run_until_parked();
    assert!(matches!(rx.try_recv(), Ok(Cmd::SetAppearance(_))));
    locate(cx, "实时折射");
    let click = |cx: &mut VisualTestContext, title, expected| {
        click_control(cx, title);
        let values = rx.try_recv().ok().map(|cmd| {
            let Cmd::Apply(values) = cmd else {
                panic!("unexpected edit")
            };
            let a = values.appearance;
            (a.liquid_window_refraction, a.precise_liquid_refraction)
        });
        assert_eq!(values, expected);
        assert!(rx.try_recv().is_err());
    };
    click(cx, "精确折射", None);
    click(cx, "实时折射", Some((true, false)));
    click(cx, "精确折射", Some((true, true)));
    click(cx, "实时折射", Some((false, true)));
    click(cx, "精确折射", None);
    click(cx, "实时折射", Some((true, true)));
    click(cx, "精确折射", Some((true, false)));
    locate(cx, "精确折射");
}

#[cfg(debug_assertions)]
#[gpui::test]
fn liquid_controls_hold_drag_cancel_and_commit_once(cx: &mut TestAppContext) {
    use gpui::MouseButton;
    let (tx, rx) = mpsc::channel();
    let mut data = fixture();
    data.values.motion.enabled = false;
    data.values.appearance.background_style = BackgroundStyle::LiquidGlass;
    data.values.appearance.liquid_window_refraction = false;
    let session = cx.new(|_| Session::new(data, tx, false));
    let (panel, cx) =
        cx.add_window_view(|w, cx| Panel::new(session.clone(), Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Appearance), w, cx)));
    cx.run_until_parked();
    let switch = cx.debug_bounds("实时折射").unwrap();
    let at = |dx: f32| point(switch.center().x + px(dx), switch.center().y);
    cx.simulate_mouse_down(at(-11.), MouseButton::Left, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| assert_eq!(panel.read(app).press, Some("实时折射")));
    assert_eq!(cx.debug_bounds("实时折射").unwrap(), switch);
    cx.simulate_mouse_move(at(10.), MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(rx.try_recv().is_err());
    cx.simulate_mouse_up(at(10.), MouseButton::Left, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| {
        let p = panel.read(app);
        assert!(p.press.is_none() && p.switch_drag.is_none());
        assert!(
            session
                .read(app)
                .d
                .values
                .appearance
                .liquid_window_refraction
        );
    });
    assert_eq!(rx.try_iter().count(), 1);
    cx.simulate_mouse_down(at(11.), MouseButton::Left, Default::default());
    cx.simulate_mouse_move(at(-11.), MouseButton::Left, Default::default());
    cx.simulate_mouse_move(at(11.), MouseButton::Left, Default::default());
    cx.simulate_mouse_up(at(11.), MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert_eq!(rx.try_iter().count(), 0);
    cx.simulate_click(at(0.), Default::default());
    cx.run_until_parked();
    assert_eq!(rx.try_iter().count(), 1);
    cx.update(|_, app| {
        assert!(
            !session
                .read(app)
                .d
                .values
                .appearance
                .liquid_window_refraction
        )
    });
    // simulate_keystrokes only sends key-down. GPUI activates a focused
    // switch on the matching key-up, just as it would for the OS event pair.
    cx.simulate_keystrokes("space");
    assert!(rx.try_recv().is_err());
    cx.update(|w, app| {
        use gpui::{InputEvent, KeyUpEvent, Keystroke};
        let keystroke = Keystroke::parse_with_os("space", app.platform_info().os).unwrap();
        w.dispatch_event(KeyUpEvent { keystroke }.to_platform_input(), app);
    });
    cx.run_until_parked();
    assert_eq!(rx.try_iter().count(), 1);
    cx.update(|_, app| {
        assert!(
            session
                .read(app)
                .d
                .values
                .appearance
                .liquid_window_refraction
        )
    });

    cx.simulate_mouse_down(at(11.), MouseButton::Left, Default::default());
    cx.simulate_mouse_move(at(-11.), MouseButton::Left, Default::default());
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(at(-11.), MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(rx.try_recv().is_err());
    cx.update(|_, app| assert!(panel.read(app).switch_drag.is_none()));

    // A 26×22 thumb with 3 DIP margins travels 18 DIP on a 50×28 rail.
    // Exercise both sides of the midpoint and cancel a full drag off the rail.
    for (start, dx, dy, expected_on) in [
        (9., -8., 0., true),
        (9., -18., 40., true),
        (9., -10., 0., false),
        (-9., 8., 0., false),
        (-9., 10., 0., true),
    ] {
        let end = at(start + dx);
        cx.simulate_mouse_down(at(start), MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(rx.try_recv().is_err());
        let release = end + point(px(0.), px(dy));
        cx.simulate_mouse_up(release, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let changed = expected_on != (start > 0.);
        assert_eq!(rx.try_iter().count(), usize::from(changed));
        cx.update(|_, app| {
            let p = panel.read(app);
            assert!(p.press.is_none() && p.switch_drag.is_none());
            let values = &session.read(app).d.values;
            assert_eq!(values.appearance.liquid_window_refraction, expected_on);
        });
    }

    let track = cx.debug_bounds("背景透明度").unwrap();
    cx.simulate_mouse_down(track.center(), MouseButton::Left, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| assert_eq!(panel.read(app).press, Some("背景透明度")));
    assert_eq!(cx.debug_bounds("背景透明度").unwrap(), track);
    let outside = point(track.left() - px(20.), track.top() - px(20.));
    cx.simulate_mouse_up(outside, MouseButton::Left, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| assert!(panel.read(app).press.is_none() && panel.read(app).drag.is_none()));
}
