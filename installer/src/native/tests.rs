use super::{Command, Document, Edit, Event, Plan, Step, Wizard, install_folder};
use crate::{
    InstallRecord,
    InstallScope::{self, *},
    Session, engine,
};
use dock_ui::setup::{self, Screen};
use gpui::{prelude::*, px, size};
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Mutex, time::Duration};

fn session(mode: &'static str) -> Session {
    Session {
        mode,
        auto_update: false,
        operation: Mutex::new(None),
        existing: (mode != "install").then(|| InstallRecord {
            scope: AllUsers,
            version: Some("0.6.9".into()),
            install_directory: r"C:\Program Files\Glide-Dock".into(),
        }),
    }
}

#[test]
fn scope_is_required_and_switching_resets_the_default_and_invalidates_checks() {
    let session = session("install");
    let mut plan = Plan::default();
    assert!(plan.options(&session).is_none());
    assert!(!plan.expanded);
    plan.change_location(CurrentUser, None);
    let current = plan.options(&session).unwrap();
    assert_eq!(
        current.install_directory,
        engine::default_install_directory(CurrentUser).unwrap()
    );
    assert!(!current.create_desktop_shortcut && !current.update && !current.launch_after_install);
    plan.change_location(CurrentUser, Some(r"D:\软件\Glide-Dock".into()));
    let stale = plan.generation;
    plan.change_location(AllUsers, None);
    assert!(!plan.checked(stale, Ok("stale".into())) && !plan.valid());
    assert!(!plan.custom);
    assert_eq!(
        plan.path,
        engine::default_install_directory(AllUsers).unwrap()
    );
    assert!(plan.checked(plan.generation, Err("已被占用".into())));
    assert!(plan.expanded && !plan.valid());
    plan.change_location(AllUsers, Some(r"D:\软件\Glide-Dock".into()));
    assert!(plan.checked(plan.generation, Ok("ok".into())));
    assert!(plan.valid() && plan.custom);
    let custom = plan.options(&session).unwrap();
    assert_eq!(custom.scope, InstallScope::AllUsers);
    assert_eq!(
        custom.install_directory,
        PathBuf::from(r"D:\软件\Glide-Dock")
    );
}

#[test]
fn reselect_discards_the_path_and_pending_checks_but_keeps_consent_choice() {
    let mut plan = Plan::default();
    plan.change_location(CurrentUser, Some(r"D:\Apps\Glide-Dock".into()));
    let old = plan.generation;
    assert!(plan.checked(old, Ok("ok".into())));
    assert!(plan.valid());
    plan.declined = true;
    assert!(!plan.valid());
    plan.reselect();
    assert!(plan.scope.is_none() && plan.path.as_os_str().is_empty());
    assert!(!plan.checked(old, Ok("stale".into())));
    plan.change_location(AllUsers, None);
    plan.checked(plan.generation, Ok("ok".into()));
    assert!(!plan.valid());
}

#[test]
fn picker_uses_a_dedicated_directory_exactly_once() {
    for folder in [r"D:\Apps", r"D:\Apps\Glide-Dock", r"D:\Apps\glide-dock\"] {
        assert_eq!(
            install_folder(folder.into())
                .display()
                .to_string()
                .trim_end_matches('\\')
                .to_lowercase(),
            r"d:\apps\glide-dock"
        );
    }
}

#[test]
fn automatic_updates_always_keep_registered_location_and_scope() {
    let mut session = session("update");
    session.auto_update = true;
    let mut plan = Plan::default();
    plan.change_location(CurrentUser, Some(r"E:\Ignored".into()));
    let options = plan.options(&session).unwrap();
    assert!(options.update && options.launch_after_install);
    assert_eq!(options.scope, AllUsers);
    assert_eq!(
        options.install_directory,
        session.existing.unwrap().install_directory
    );
}

/// Uses hidden windows and synthetic state. No writes to the registry or the installed Dock.
#[test]
#[ignore = "requires a Windows desktop and D3D11"]
fn hidden_setup_windows() -> anyhow::Result<()> {
    let output = Rc::new(RefCell::new(None));
    let result = output.clone();
    dock_ui::application()?
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |app| {
            app.spawn(async move |cx| {
                *result.borrow_mut() = Some(exercise(cx).await);
                cx.update(|app| app.quit());
            })
            .detach()
        });
    output
        .take()
        .expect("the GPUI event loop exited prematurely")
}

async fn exercise(cx: &mut gpui::AsyncApp) -> anyhow::Result<()> {
    let out = std::env::var_os("GLIDE_SETUP_TEST_OUTPUT").map(PathBuf::from);
    if let Some(dir) = &out {
        std::fs::create_dir_all(dir)?;
    }
    // A flow shares its HWND throughout. Rendering each page in its own window
    // would hide regressions in native resizing and re-centering.
    let fresh = [
        ("choose", 548., 470.),
        ("install", 500., 444.),
        ("expanded", 500., 492.),
        ("editing", 500., 492.),
        ("invalid", 500., 492.),
        ("custom", 500., 492.),
        ("long-path", 500., 492.),
        ("collapsed", 500., 444.),
        ("terms", 548., 500.),
        ("back", 500., 444.),
        ("running", 480., 352.),
        ("retry", 500., 444.),
        ("resumed", 480., 352.),
        ("done", 480., 352.),
    ];
    let removal = [
        ("remove", 548., 382.),
        ("checked", 548., 382.),
        ("confirm", 480., 352.),
        ("cancelled", 548., 382.),
        ("keep", 480., 352.),
        ("uninstalling", 480., 352.),
        ("removed", 480., 352.),
    ];
    let update = [
        ("update", 548., 382.),
        ("updating", 480., 352.),
        ("updated", 480., 352.),
    ];
    let compact = [("compact", 360., 360.)];
    let dark = [("chosen", 500., 444.)];
    for pages in [
        &fresh[..],
        &removal[..],
        &update[..],
        &compact[..],
        &dark[..],
    ] {
        let (first, width, height) = pages[0];
        let mut opt = cx.update(|app| setup::options("Glide-Dock", height, app));
        opt.show = false;
        opt.focus = false;
        let handle = cx
            .open_window(opt, move |w, app| {
                app.new(|cx| {
                    let mut view = Wizard::new(
                        session(if first == "remove" {
                            "uninstall"
                        } else {
                            "install"
                        }),
                        w,
                        cx,
                    );
                    view.step = Step::Ready;
                    view.feedback.clear();
                    view.dark = Some(matches!(first, "chosen" | "compact"));
                    if first == "update" {
                        // Bypass the real updater and its disk checks.
                        view.session = std::sync::Arc::new(session("update"));
                        view.plan.checked(view.plan.generation, Ok("ok".into()));
                    } else if matches!(first, "chosen" | "compact") {
                        select_location(&mut view, w, cx);
                        if first == "compact" {
                            view.edit(Edit::Location, w, cx);
                        }
                    }
                    view
                })
            })
            .await?;
        let target = size(px(width), px(height));
        handle.update(cx, |_, w, _| w.resize(target))?;
        let mut resized = false;
        for _ in 0..100 {
            cx.background_executor()
                .timer(Duration::from_millis(12))
                .await;
            // Fractional scaling can round the requested DIP size to a physical pixel.
            resized = handle.update(cx, |_, w, _| {
                let actual = w.viewport_size();
                f32::from(actual.width - target.width).abs() < 2.
                    && f32::from(actual.height - target.height).abs() < 2.
            })?;
            if resized {
                break;
            }
        }
        anyhow::ensure!(resized, "incorrect window size for {first}");
        let mut center = None;
        let mut previous_size = (width, height);
        let mut progress_mark = None;
        for &(name, width, height) in pages {
            handle.update(cx, |view, w, cx| {
                match name {
                    "choose" => {
                        view.plan.change_location(CurrentUser, None);
                        view.edit(Edit::Read(Document::Privacy), w, cx);
                        view.escape(w, cx);
                        assert!(view.back().is_some());
                        view.escape(w, cx);
                        assert!(view.back().is_none() && view.plan.scope.is_none());
                    }
                    "install" => {
                        view.set_location(AllUsers, None, w, cx);
                        view.plan.checked(
                            view.plan.generation,
                            Ok("至少需要 256 MiB  ·  可用 150.7 GiB".into()),
                        );
                        assert!(view.back().is_some());
                        view.edit(Edit::ToggleAgreement, w, cx);
                        assert!(!view.plan.valid());
                        view.edit(Edit::Submit, w, cx);
                        assert_eq!(view.step, Step::Ready);
                        view.edit(Edit::ToggleAgreement, w, cx);
                    }
                    "editing" | "invalid" => {
                        use gpui::EntityInputHandler;
                        view.path_input.update(cx, |field, cx| {
                            w.focus(&field.focus, cx);
                            let end = field.text.encode_utf16().count();
                            if name == "editing" {
                                field.replace_and_mark_text_in_range(
                                    Some(0..end),
                                    r"D:\工具\界面",
                                    None,
                                    w,
                                    cx,
                                );
                            } else {
                                field.replace_text_in_range(None, r"软件\测试", w, cx);
                            }
                        });
                    }
                    "custom" => select_location(view, w, cx),
                    "long-path" => {
                        view.frame.reset_focus(w, cx);
                        view.set_location(
                            AllUsers,
                            Some(PathBuf::from(
                                r"D:\Applications\桌面工具\Long folder with spaces\Glide-Dock",
                            )),
                            w,
                            cx,
                        );
                        view.plan.checked(
                            view.plan.generation,
                            Ok("至少需要 256 MiB  ·  可用 120.4 GiB".into()),
                        );
                    }
                    "expanded" | "collapsed" => view.edit(Edit::Location, w, cx),
                    "terms" => view.edit(Edit::Read(Document::Terms), w, cx),
                    "back" => view.escape(w, cx),
                    "running" | "resumed" | "updating" | "uninstalling" => {
                        view.feedback.clear();
                        let status = if view.removing() {
                            "正在移除文件…"
                        } else {
                            "正在解压程序文件…"
                        };
                        view.receive(Event::Running(38, status.into()));
                        assert!(!view.can_close());
                    }
                    "retry" => view.receive(Event::Failed("请关闭占用文件的程序后重试。".into())),
                    "remove" => assert!(!view.delete_data),
                    "checked" => view.act(Command::ToggleData, w, cx),
                    "confirm" | "keep" => {
                        view.dark = Some(name == "confirm");
                        view.act(Command::AskRemove, w, cx);
                        assert_eq!(view.step, Step::ConfirmRemoval);
                    }
                    "cancelled" => {
                        view.escape(w, cx);
                        assert!(view.step == Step::Ready && !view.delete_data);
                    }
                    "done" | "removed" | "updated" => view.receive(Event::Done(Vec::new())),
                    _ => {}
                }
                cx.notify();
            })?;
            if name == "editing" {
                handle.update(cx, |v, _, cx| {
                    assert!(!v.plan.valid());
                    assert_eq!(v.plan.path, PathBuf::from(r"D:\工具\界面"));
                    assert!(v.path_input.read(cx).marked.is_some());
                })?;
            }
            if name == "invalid" {
                for _ in 0..100 {
                    if handle.update(cx, |v, _, _| v.check_error().is_some())? {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                }
                handle.update(cx, |v, _, _| {
                    assert!(!v.plan.valid());
                    assert!(
                        v.check_error()
                            .is_some_and(|error| error.contains("完整文件夹路径"))
                    );
                    assert_eq!(v.plan.path, PathBuf::from(r"软件\测试"));
                })?;
            }
            let mut sizes = std::collections::HashSet::new();
            let mut frames = 0;
            let mut changed = 0;
            let mut previous = None;
            let image = loop {
                // Hidden windows do not receive compositor ticks. Deliver only the
                // callbacks requested by the view, so a stalled animation fails.
                let image = cx.update_window(handle.into(), |_, w, app| {
                    w.simulate_next_frame(app);
                    w.draw(app).clear(app);
                    sizes.insert((
                        f32::from(w.viewport_size().width).round() as i32,
                        f32::from(w.viewport_size().height).round() as i32,
                    ));
                    w.render_to_image()
                })??;
                if previous.as_ref().is_some_and(|last| last != &image) {
                    changed += 1;
                }
                if !handle.update(cx, |v, _, _| v.frame.motion.is_active())? {
                    break image;
                }
                previous = Some(image);
                frames += 1;
                anyhow::ensure!(frames < 60, "animation never settled in {name}");
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            };
            if previous_size == (width, height) {
                anyhow::ensure!(sizes.len() == 1, "{name} resized unnecessarily: {sizes:?}");
            } else if dock_platform_windows::animations_enabled() {
                anyhow::ensure!(
                    frames >= 2 && sizes.len() >= 2,
                    "{name} did not animate its window dimensions: {sizes:?}"
                );
                if previous_size.0 == width {
                    anyhow::ensure!(
                        sizes.iter().all(|&(x, _)| (x as f32 - width).abs() < 2.),
                        "{name} changed width while unfolding: {sizes:?}"
                    );
                }
            }
            previous_size = (width, height);
            if frames > 1 {
                anyhow::ensure!(changed >= 2, "no visible intermediate frames in {name}");
            }
            anyhow::ensure!(
                image.pixels().any(|p| p != image.get_pixel(0, 0)),
                "empty window: {name}"
            );
            // The final SetWindowPos runs after the renderer releases the window.
            cx.background_executor()
                .timer(Duration::from_millis(24))
                .await;
            let (actual, current) =
                handle.update(cx, |_, w, _| (w.viewport_size(), w.bounds().center()))?;
            let original = *center.get_or_insert(current);
            anyhow::ensure!(
                (current.x - original.x).abs() < px(2.) && (current.y - original.y).abs() < px(2.),
                "window moved during {name}: {original:?} -> {current:?}"
            );
            anyhow::ensure!(
                (f32::from(actual.width) - width).abs() < 2.
                    && (f32::from(actual.height) - height).abs() < 2.,
                "{name} settled at {actual:?}, expected {width} x {height}, frames: {sizes:?}"
            );
            if matches!(
                name,
                "running"
                    | "resumed"
                    | "uninstalling"
                    | "updating"
                    | "done"
                    | "removed"
                    | "updated"
            ) {
                let mark = cx
                    .update_window(handle.into(), |_, w, app| {
                        // The last deferred SetWindowPos has now taken effect.
                        w.draw(app).clear(app);
                        let edge = 72. * w.scale_factor();
                        w.painted_quads().into_iter().map(|q| q.bounds).find(|b| {
                            (b.size.width.0 - edge).abs() <= 1.
                                && (b.size.height.0 - edge).abs() <= 1.
                        })
                    })?
                    .expect("progress or completion logo");
                if matches!(name, "done" | "removed" | "updated") {
                    anyhow::ensure!(
                        Some(mark) == progress_mark,
                        "title shifted at {name}: {progress_mark:?} -> {mark:?}"
                    );
                } else {
                    progress_mark = Some(mark);
                }
            }
            if let Some(dir) = &out {
                let frame = cx.update_window(handle.into(), |_, w, app| {
                    w.draw(app).clear(app);
                    w.render_to_image()
                })??;
                frame.save(dir.join(format!("{name}.png")))?;
            }
        }
        handle.update(cx, |_, w, _| w.remove_window())?;
    }
    Ok(())
}

fn select_location(view: &mut Wizard, w: &mut gpui::Window, cx: &mut gpui::Context<Wizard>) {
    view.set_location(
        CurrentUser,
        Some(PathBuf::from(r"D:\常用软件\Glide-Dock")),
        w,
        cx,
    );
    view.plan.checked(
        view.plan.generation,
        Ok("至少需要 256 MiB  ·  可用 120.4 GiB".into()),
    );
}

#[test]
fn manual_paths_replace_the_final_destination_and_invalidate_the_previous_check() {
    let mut plan = Plan::default();
    plan.change_location(CurrentUser, None);
    let initial = plan.generation;
    assert!(plan.checked(initial, Ok("ok".into())));
    plan.typed_path(r#""D:\我的软件\Tools 01""#);
    assert!(!plan.valid() && plan.custom);
    assert!(!plan.checked(initial, Ok("stale".into())));
    assert!(plan.checked(plan.generation, Ok("ok".into())));
    let options = plan.options(&session("install")).unwrap();
    assert_eq!(options.scope, CurrentUser);
    assert_eq!(
        options.install_directory,
        PathBuf::from(r"D:\我的软件\Tools 01")
    );
    plan.typed_path("");
    assert!(!plan.valid() && plan.check.as_ref().unwrap().is_err());
    let default = plan.default_path.display().to_string();
    plan.typed_path(&default);
    assert!(!plan.custom && !plan.valid());
}

#[gpui::test]
fn editable_destination_accepts_paste_and_restores_the_selected_scope(
    cx: &mut gpui::TestAppContext,
) {
    // GPUI's in-memory test clipboard is independent of the system clipboard.
    let (panel, cx) = cx.add_window_view(|w, cx| {
        let mut view = Wizard::new(session("install"), w, cx);
        view.step = Step::Ready;
        view.set_location(CurrentUser, None, w, cx);
        view.plan.checked(view.plan.generation, Ok("ok".into()));
        view.edit(Edit::Location, w, cx);
        view
    });
    cx.simulate_resize(size(px(500.), px(492.)));
    cx.run_until_parked();
    // The centered column can move as the heading and agreement reflow.
    // Read the painted field in device pixels, also in release-mode tests.
    let center = cx.update(|w, _| {
        let scale = w.scale_factor();
        let field = w
            .painted_quads()
            .into_iter()
            .map(|q| q.bounds)
            .find(|b| {
                (b.size.width.0 - super::INSTALL_COLUMN * scale).abs() <= 1.
                    && (b.size.height.0 - super::PATH_HEIGHT * scale).abs() <= 1.
            })
            .expect("visible installation path");
        let mid = field.center();
        gpui::point(px(mid.x.0 / scale), px(mid.y.0 / scale))
    });
    cx.simulate_click(center, Default::default());
    cx.update(|w, app| {
        let v = panel.read(app);
        let field = v.path_input.read(app);
        assert_eq!(field.text, v.plan.path.display().to_string());
        assert!(field.focus.is_focused(w));
        app.write_to_clipboard(gpui::ClipboardItem::new_string(
            r#""D:\应用程序\My Dock""#.into(),
        ));
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    cx.run_until_parked();
    cx.update(|w, app| {
        panel.update(app, |v, cx| {
            assert_eq!(v.plan.path, PathBuf::from(r"D:\应用程序\My Dock"));
            assert!(v.plan.custom && !v.plan.valid());
            v.edit(Edit::DefaultLocation, w, cx);
            let fallback = engine::default_install_directory(CurrentUser).unwrap();
            assert_eq!(v.plan.path, fallback);
            assert!(!v.plan.custom);
            assert_eq!(v.path_input.read(cx).text, fallback.display().to_string());
        });
    });
}
