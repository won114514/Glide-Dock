//! Navigation tests use a mock GPUI window and no live IPC.
use super::{Action, Cmd, Kind, Menu, Page, PageHistory, Panel, Session, Visit};
use crate::preview::fixture;
use gpui::{AppContext, TestAppContext, point, px, size};
use std::sync::mpsc;

#[gpui::test]
fn wheel_tracks_each_notch_and_reverses_from_the_visible_offset(cx: &mut TestAppContext) {
    use gpui::{PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};
    use std::time::Duration;

    let mut data = fixture();
    data.values.motion.enabled = true;
    data.values.motion.respect_reduced_motion = false;
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, false));
    let (panel, window) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    window.simulate_scale_factor_change(1.25);
    window.simulate_resize(size(px(1000.), px(510.)));
    window.update(|w, app| {
        panel.update(app, |p, cx| {
            p.preview_dt = Some(Duration::from_millis(16));
            p.act(Action::Page(Page::Appearance), w, cx);
        });
        w.draw(app).clear(app);
        let scroll = panel.read(app).scroll.clone();
        assert!(scroll.max_offset().y > px(220.));
        let mut frame = |input: Option<ScrollDelta>| {
            if let Some(delta) = input {
                w.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: scroll.bounds().center(),
                        delta,
                        touch_phase: TouchPhase::Moved,
                        ..Default::default()
                    }),
                    app,
                );
            }
            panel.update(app, |_, cx| cx.notify());
            w.draw(app).clear(app);
            -f32::from(scroll.offset().y)
        };
        let lines = |dy| Some(ScrollDelta::Lines(point(0., dy)));
        let first = frame(lines(-3.));
        let second = frame(None);
        assert!(
            first < second && second < 63.,
            "one notch jumped {first} → {second}"
        );
        let mut last = second;
        for i in 0..20 {
            let y = frame(match i {
                0 => lines(-3.),
                2 => lines(-0.5),
                _ => None,
            });
            assert!(
                last <= y && y <= 136.5,
                "scroll reversed or overshot {last} → {y}"
            );
            last = y;
        }
        assert_eq!(last, 136.5);
        frame(lines(-3.));
        let visible = frame(None);
        assert!(visible > last);
        let reversed = frame(lines(1.));
        assert!(reversed <= visible && frame(None) < visible);
        for _ in 0..12 {
            frame(None);
        }
        assert_eq!(frame(None), visible - 21.);

        // Precision input has its own momentum and must not inherit a wheel tail.
        frame(lines(-3.));
        let before = frame(None);
        let touch = frame(Some(ScrollDelta::Pixels(point(px(0.), px(8.)))));
        assert_eq!(touch, before - 8.);
        assert_eq!(frame(None), touch);
    });
}

#[gpui::test]
fn wheel_is_scoped_to_the_rail_menu_or_page_and_stops_on_input(cx: &mut TestAppContext) {
    use gpui::{Bounds, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};
    let mut data = fixture();
    data.values.motion.enabled = true;
    data.values.motion.respect_reduced_motion = false;
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, false));
    let (panel, window) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    window.simulate_resize(size(px(1000.), px(310.)));
    window.update(|w, app| {
        let frame = |w: &mut gpui::Window, app: &mut gpui::App| {
            panel.update(app, |_, cx| cx.notify());
            w.draw(app).clear(app);
        };
        let notch = |w: &mut gpui::Window, app: &mut gpui::App, position| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position,
                    delta: ScrollDelta::Lines(point(0., -3.)),
                    touch_phase: TouchPhase::Moved,
                    ..Default::default()
                }),
                app,
            );
            frame(w, app);
        };
        panel.update(app, |p, cx| {
            p.preview_dt = Some(std::time::Duration::from_millis(16));
            p.act(Action::Page(Page::Appearance), w, cx);
        });
        frame(w, app);
        let body = panel.read(app).scroll.clone();
        let rail = panel.read(app).rail_scroll.clone();
        notch(w, app, rail.bounds().center());
        assert!(rail.offset().y < px(0.) && rail.offset().y > -rail.max_offset().y);
        for _ in 0..16 {
            notch(w, app, rail.bounds().center());
        }
        assert_eq!(rail.offset().y, -rail.max_offset().y);
        assert!(panel.read(app).wheel.is_none());
        assert_eq!(body.offset().y, px(0.));

        notch(w, app, body.bounds().center());
        let visible = body.offset().y;
        assert!(visible < px(0.) && visible > px(-63.));
        panel.update(app, |p, cx| {
            let menu = Menu {
                name: "菜单",
                anchor: Default::default(),
                options: vec![("选项".into(), Action::Back); 24],
                selected: 0,
                cursor: 0,
            };
            menu.anchor.set(Bounds::new(
                point(px(420.), px(50.)),
                size(px(210.), px(36.)),
            ));
            p.act(Action::Menu(Box::new(menu)), w, cx);
        });
        frame(w, app);
        let menu = panel.read(app).list_scroll.clone();
        notch(w, app, menu.bounds().center());
        assert!(menu.offset().y < px(0.) && menu.offset().y > px(-60.));
        for _ in 0..10 {
            frame(w, app);
        }
        assert_eq!(menu.offset().y, px(-60.));
        assert_eq!(body.offset().y, visible);
        panel.update(app, |p, cx| p.act(Action::Back, w, cx));
        frame(w, app);
        notch(w, app, body.bounds().center());
        let interrupted = body.offset().y;
        assert!(interrupted < visible);
        panel.update(app, |p, cx| p.act(Action::Page(Page::General), w, cx));
        frame(w, app);
        assert_eq!(panel.read(app).scroll.offset().y, px(0.));
        panel.update(app, |p, cx| p.act(Action::NavigateBack, w, cx));
        frame(w, app);
        assert_eq!(panel.read(app).scroll.offset().y, interrupted);
        assert!(panel.read(app).wheel.is_none());
    });
}

#[gpui::test]
fn rail_retargets_from_the_last_visible_frame_without_reversing(cx: &mut TestAppContext) {
    use crate::tests::{rail_center, take_trigger};
    use std::time::Duration;

    // Redirect a long slide back toward the top, then try extending a
    // shorter slide across the divider without stopping in between.
    for (first, next) in [(Page::About, Page::Appearance), (Page::Motion, Page::About)] {
        let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
        let (panel, window) =
            cx.add_window_view(|w, cx| Panel::new(session.clone(), Kind::Settings, w, cx));
        window.simulate_resize(size(px(1000.), px(700.)));
        window.run_until_parked();
        window.update(|w, app| {
            let theme = session.read(app).theme();
            let scale = w.scale_factor();
            let mut frame = |target: Option<Page>| {
                panel.update(app, |p, cx| {
                    p.preview_dt = Some(Duration::from_millis(16));
                    if let Some(page) = target {
                        p.act(Action::Page(page), w, cx);
                    }
                    cx.notify();
                });
                w.draw(app).clear(app);
                rail_center(w, theme).expect("navigation highlight disappeared or changed opacity")
            };
            let start = frame(Some(first));
            let mut before = start;
            for _ in 0..5 {
                before = frame(None);
            }
            let center = |page: Page| f32::from(take_trigger(page.title()).center().y) * scale;
            let goal = center(next);
            assert!(start < before && before < center(first));
            let direction = (goal - before).signum();
            assert_eq!(direction, if next == Page::Appearance { -1. } else { 1. });
            let mut last = frame(Some(next));
            assert!(
                (last - before).abs() <= 0.5,
                "{next:?} jumped {before} → {last}"
            );
            for _ in 0..20 {
                let y = frame(None);
                assert!(
                    (y - last) * direction >= -0.5 && (goal - y) * direction >= -0.5,
                    "{next:?} reversed or overshot: {last} → {y}, goal {goal}"
                );
                last = y;
            }
            assert!(
                (last - goal).abs() <= 0.5,
                "{next:?} stopped at {last}, goal {goal}"
            );
        });
    }
}

// A long font list has to open above its trigger in a short window. Keyboard
// scrolling belongs to the popup, while its glass and hit box stay together.
#[gpui::test]
fn upward_font_menu_keeps_its_anchor_at_fractional_dpi(cx: &mut TestAppContext) {
    let mut data = fixture();
    let font = data.available_fonts[0].clone();
    for i in 0..18 {
        data.available_fonts
            .push(dock_core::fonts::FontCatalogEntry {
                id: format!("en-{i}"),
                name: format!("Font {i}"),
                language: dock_core::fonts::FontLanguage::En,
                ..font.clone()
            });
    }
    let s = cx.new(|_| Session::new(data, mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s, Kind::Settings, w, cx));
    for scale in [1., 1.25, 1.5, 2.] {
        cx.simulate_scale_factor_change(scale);
        for width in [px(380.), px(1000.)] {
            cx.simulate_resize(size(width, px(700.)));
            cx.run_until_parked();
            let anchor = crate::tests::take_trigger("英文字体");
            cx.simulate_resize(size(width, anchor.bottom() + px(48.)));
            cx.run_until_parked();
            cx.simulate_click(anchor.center(), Default::default());
            cx.run_until_parked();
            cx.simulate_keystrokes("end");
            cx.run_until_parked();
            cx.update(|_, app| {
                let p = panel.read(app);
                let menu = p.menu.as_ref().expect("English font list");
                assert_eq!(menu.name, "英文字体");
                assert_eq!(menu.anchor.get(), anchor);
                assert_eq!(menu.cursor + 1, menu.options.len());
                let list = &p.list_scroll;
                assert!(list.bounds().bottom() < anchor.top());
                assert!(list.bounds().top() >= px(7.));
                assert!(list.offset().y < px(0.));
                let last = list.bounds_for_item(menu.cursor).unwrap().center() + list.offset();
                assert!(list.bounds().contains(&last), "{scale}x at {width:?}");
            });
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            cx.update(|_, app| {
                let p = panel.read(app);
                assert!(p.menu.is_none());
                assert_eq!(p.scroll.offset().y, px(0.));
            });
        }
    }
}

#[gpui::test]
fn press_releases_on_drag_out_and_never_shifts_the_combo(cx: &mut TestAppContext) {
    let s = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(s, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(650.)));
    for scale in [1., 1.25, 1.5, 2.] {
        cx.simulate_scale_factor_change(scale);
        cx.run_until_parked();
        let bounds = cx.debug_bounds("颜色主题").unwrap();
        cx.simulate_mouse_down(bounds.center(), gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| assert!(panel.read(app).button_down.is_some()));
        assert_eq!(cx.debug_bounds("颜色主题").unwrap(), bounds);
        cx.simulate_mouse_up(
            point(px(400.), px(12.)),
            gpui::MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.update(|_, app| {
            let p = panel.read(app);
            assert!(p.button_down.is_none() && p.menu.is_none());
        });
        assert_eq!(cx.debug_bounds("颜色主题").unwrap(), bounds);
    }
}

#[test]
fn page_visits_keep_only_the_last_position_for_each_page() {
    let mut history = PageHistory::default();
    let mut current = Visit::default();
    for page in [
        Page::Appearance,
        Page::Motion,
        Page::Appearance,
        Page::Appearance,
    ] {
        current.offset = point(px(0.), px(-120.));
        current = history.enter(current, page);
    }
    assert_eq!(current.offset.y, px(-120.));
    assert_eq!(history.back(current.page).unwrap().page, Page::Motion);
    assert_eq!(history.back(Page::Motion).unwrap().page, Page::General);
    assert!(history.back(Page::General).is_none());
}

#[test]
fn direct_links_visit_about_before_returning_to_the_original_page() {
    for child in [Page::Support, Page::Announcements, Page::Licenses] {
        let mut history = PageHistory::default();
        let source = Visit {
            page: Page::Motion,
            offset: point(px(0.), px(-86.)),
            ..Default::default()
        };
        history.enter(source, child);
        assert_eq!(history.back(child).unwrap().page, Page::About);
        assert_eq!(history.back(Page::About), Some(source));
        assert_eq!(history.back(Page::Motion), None);
        assert_eq!(history.back(child).unwrap().page, Page::About);
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn only_about_subpages_show_back_and_restore_the_scrolled_list(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    for width in [380., 1000.] {
        cx.simulate_resize(size(px(width), px(640.)));
        for page in Page::NAV {
            cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(page), w, cx)));
            cx.run_until_parked();
            assert!(cx.debug_bounds("settings-back").is_none(), "{page:?}");
        }
        cx.update(|_, app| {
            panel.update(app, |p, cx| {
                p.scroll.scroll_to_bottom();
                cx.notify();
            })
        });
        cx.run_until_parked();
        let before = cx.update(|_, app| panel.read(app).scroll.offset());
        assert!(before.y < px(0.));
        for child in [Page::Announcements, Page::Support, Page::Licenses] {
            let link = crate::tests::take_trigger(child.title());
            cx.simulate_click(link.center(), Default::default());
            cx.run_until_parked();
            cx.update(|_, app| assert_eq!(panel.read(app).page, child));
            let back = cx.debug_bounds("settings-back").unwrap();
            assert!(back.top() >= cx.debug_bounds("close").unwrap().bottom());
            if child == Page::Licenses {
                cx.update(|_, app| {
                    panel.update(app, |p, cx| {
                        p.scroll.scroll_to_bottom();
                        cx.notify();
                    });
                });
                cx.run_until_parked();
                cx.update(|_, app| assert!(panel.read(app).scroll.offset().y < px(0.)));
                assert_eq!(cx.debug_bounds("settings-back").unwrap(), back);
            }
            cx.simulate_click(back.center(), Default::default());
            cx.run_until_parked();
            cx.update(|_, app| {
                let p = panel.read(app);
                assert_eq!((p.page, p.scroll.offset()), (Page::About, before));
            });
            assert!(cx.debug_bounds("settings-back").is_none());
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn scrolled_subpage_does_not_capture_sidebar_search(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(1000.), px(560.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Licenses), w, cx)));
    cx.run_until_parked();
    cx.update(|_, app| {
        panel.update(app, |p, cx| {
            p.scroll.set_offset(point(px(0.), px(-80.)));
            cx.notify();
        })
    });
    cx.run_until_parked();
    let before = cx.update(|_, app| panel.read(app).scroll.offset());
    assert!(before.y < px(0.));
    let search = cx.debug_bounds("settings-search-field").unwrap();
    let back = cx.debug_bounds("settings-back").unwrap();
    assert!(search.top() < back.bottom());
    cx.simulate_click(search.center(), Default::default());
    cx.run_until_parked();
    cx.update(|_, app| assert!(panel.read(app).nav_search));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_, app| {
        let p = panel.read(app);
        assert_eq!((p.page, p.scroll.offset()), (Page::Licenses, before));
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn clearing_an_empty_focused_search_never_leaves_the_page(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(950.), px(580.)));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Appearance), w, cx)));
    cx.run_until_parked();
    let center = cx.debug_bounds("settings-search").unwrap().center();
    cx.simulate_click(center, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| assert!(panel.read(app).nav_search));
    assert!(cx.debug_bounds("settings-back").is_none());
    let center = cx.debug_bounds("close-search").unwrap().center();
    cx.simulate_click(center, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| {
        let p = panel.read(app);
        assert!(!p.nav_search);
        assert_eq!(p.page, Page::Appearance);
        assert!(p.can_go_back(app));
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn dismiss_is_separate_and_pressing_does_not_resize_search(cx: &mut TestAppContext) {
    let session = cx.new(|_| Session::new(fixture(), mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(Page::Licenses), w, cx)));
    for (width, scale) in [(380., 1.), (650., 1.25), (1000., 1.25), (1160., 2.)] {
        cx.simulate_scale_factor_change(scale);
        cx.simulate_resize(size(px(width), px(640.)));
        cx.simulate_keystrokes("ctrl-k");
        cx.update(|w, app| {
            let input = panel.read(app).input.clone();
            input.update(app, |q, cx| q.set_text("字体授权".into(), w, cx));
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-back").is_none());
        let button = cx.debug_bounds("close-search").unwrap();
        let field = cx.debug_bounds("settings-search-field").unwrap();
        assert!(button.left() - field.right() >= px(2.));
        cx.simulate_mouse_down(button.center(), gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| assert_eq!(panel.read(app).press, Some(crate::glass_controls::DISMISS)));
        assert_eq!(cx.debug_bounds("close-search").unwrap(), button);
        assert_eq!(cx.debug_bounds("settings-search-field").unwrap(), field);
        cx.simulate_mouse_up(button.center(), gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-back").is_some());
        cx.update(|_, app| {
            let p = panel.read(app);
            assert!(p.press.is_none() && !p.nav_search);
            assert_eq!((p.page, p.tab), (Page::Licenses, 0));
        });
    }
}

#[gpui::test]
fn search_result_and_escape_keep_the_original_scroll_position(cx: &mut TestAppContext) {
    let mut data = fixture();
    data.values.motion.enabled = false;
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(900.), px(400.)));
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
    cx.simulate_keystrokes("ctrl-k");
    cx.update(|w, app| {
        let input = panel.read(app).input.clone();
        input.update(app, |q, cx| q.set_text("字体授权".to_string(), w, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|_, app| {
        let p = panel.read(app);
        assert_eq!((p.page, p.tab), (Page::Licenses, 1));
        assert!(!p.nav_search);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_, app| assert_eq!(panel.read(app).page, Page::About));
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    cx.update(|_, app| {
        let p = panel.read(app);
        assert_eq!((p.page, p.scroll.offset()), (Page::General, before));
        assert!(!p.can_go_back(app));
    });
}

#[gpui::test]
fn alt_left_and_safe_back_restore_page_scroll_and_stop_at_the_first_page(cx: &mut TestAppContext) {
    let mut data = fixture();
    data.values.motion.enabled = false;
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(900.), px(400.)));
    cx.run_until_parked();
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            assert!(!p.can_go_back(cx));
            p.act(Action::NavigateBack, w, cx);
            p.scroll.scroll_to_bottom();
            cx.notify();
        })
    });
    cx.run_until_parked();
    let before = cx.update(|_, app| panel.read(app).scroll.offset());
    assert!(before.y < px(0.));
    for page in [Page::Appearance, Page::Motion, Page::Motion] {
        cx.update(|w, app| panel.update(app, |p, cx| p.act(Action::Page(page), w, cx)));
        cx.run_until_parked();
    }
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            assert_eq!(p.page, Page::Appearance);
            assert!(p.can_go_back(cx));
            p.act(Action::NavigateBack, w, cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    cx.update(|_, app| {
        let p = panel.read(app);
        assert_eq!(p.page, Page::General);
        assert_eq!(p.scroll.offset(), before);
        assert!(!p.can_go_back(app));
    });
}

#[gpui::test]
fn menu_confirmation_and_search_dismiss_before_page_history(cx: &mut TestAppContext) {
    let mut data = fixture();
    data.values.motion.enabled = false;
    let session = cx.new(|_| Session::new(data, mpsc::channel().0, true));
    let (panel, cx) = cx.add_window_view(|w, cx| Panel::new(session, Kind::Settings, w, cx));
    cx.simulate_resize(size(px(700.), px(410.)));
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            p.act(Action::Page(Page::Appearance), w, cx);
            p.scroll.scroll_to_bottom();
            cx.notify();
        })
    });
    cx.run_until_parked();
    let before = cx.update(|_, app| panel.read(app).scroll.offset());
    assert!(before.y < px(0.));
    cx.simulate_keystrokes("ctrl-k");
    cx.update(|w, app| {
        let input = panel.read(app).input.clone();
        input.update(app, |q, cx| q.set_text("图标".to_string(), w, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    cx.update(|w, app| {
        panel.update(app, |p, cx| {
            assert!(p.input.read(cx).text.is_empty() && !p.nav_search);
            assert_eq!(p.scroll.offset(), before);
            p.act(
                Action::Confirm("确认", "取消不会修改设置", Cmd::Reset),
                w,
                cx,
            );
            p.act(Action::NavigateBack, w, cx);
            assert!(p.confirm.is_none());
            p.act(
                Action::Menu(Box::new(Menu {
                    name: "菜单",
                    anchor: Default::default(),
                    options: vec![("取消".into(), Action::Back)],
                    selected: 0,
                    cursor: 0,
                })),
                w,
                cx,
            );
            p.act(Action::NavigateBack, w, cx);
            assert!(p.menu.is_none());
            assert_eq!(p.page, Page::Appearance);
            p.act(Action::NavigateBack, w, cx);
            assert_eq!(p.page, Page::General);
        })
    });
}
