use super::*;
#[cfg(not(glide_uninstaller))]
use slint::Model;
use slint::VecModel;
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use std::{sync::Arc, time::Instant};
slint::include_modules!();

fn register_bundled_fonts() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        use slint::fontique_012::fontique::{Blob, Collection, CollectionOptions};
        let mut collection = Collection::new(CollectionOptions {
            shared: true,
            system_fonts: true,
        });
        for bytes in [
            include_bytes!("../assets/fonts/GlideSetupSans-Regular.ttf").as_slice(),
            include_bytes!("../assets/fonts/GlideSetupSans-Medium.ttf").as_slice(),
        ] {
            collection.register_fonts(Blob::new(Arc::new(bytes.to_vec())), None);
        }
        let _ = slint::fontique_012::set_shared_collection(collection);
    });
}

pub fn run(session: Session) -> Result<(), String> {
    register_bundled_fonts();
    let ui = Wizard::new().map_err(|e| e.to_string())?;
    ui.set_dwm_rounded(dock_platform_windows::system::windows_build() >= 22000);
    let weak = ui.as_weak();
    ui.on_drag(move || {
        use slint::winit_030::WinitWindowAccessor;
        weak.unwrap().window().with_winit_window(|window| {
            let _ = window.drag_window();
        });
    });
    #[cfg(all(debug_assertions, not(glide_uninstaller)))]
    if let Ok(page) = std::env::var("GLIDE_SETUP_PREVIEW") {
        return preview(&ui, &page);
    }
    let session = Arc::new(session);
    ui.set_dark(!dock_platform_windows::system::prefers_light_theme());
    ui.set_motion(dock_platform_windows::system::animations_enabled());
    ui.set_automatic(session.auto_update);
    ui.set_launch(!session.auto_update);
    ui.set_removing(session.mode == "uninstall");
    ui.set_updating(session.mode == "update");
    let weak = ui.as_weak();
    ui.on_cancel(move || {
        let u = weak.unwrap();
        if !u.get_busy() {
            let _ = u.hide();
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        let u = weak.unwrap();
        if u.get_details() {
            u.set_details(false);
            CloseRequestResponse::KeepWindowShown
        } else if u.get_confirming() {
            u.set_confirming(false);
            CloseRequestResponse::KeepWindowShown
        } else if !u.get_document().is_empty() {
            u.set_document("".into());
            CloseRequestResponse::KeepWindowShown
        } else if u.get_busy() {
            CloseRequestResponse::KeepWindowShown
        } else {
            CloseRequestResponse::HideWindow
        }
    });
    #[cfg(not(glide_uninstaller))]
    bind_install(&ui, session.clone());
    let weak = ui.as_weak();
    let s = session.clone();
    std::thread::spawn(move || {
        let result = setup_info(&s);
        let _ = weak.upgrade_in_event_loop(move |u| {
            let info = match result {
                Ok(i) => i,
                Err(e) => {
                    u.set_unavailable(true);
                    u.set_status(e.into());
                    return;
                }
            };
            u.set_version(format!("v{}", info.version).into());
            u.set_folder(info.install_directory.into());
            if let Some(record) = info.existing {
                u.set_scope(i32::from(record.scope == InstallScope::AllUsers));
                u.set_installed(record.version.unwrap_or_else(|| "未知".into()).into());
                if u.get_removing() {
                    u.set_summary(rows(location_rows(&u)));
                }
            }
            u.set_checks(rows(
                info.checks
                    .iter()
                    .map(|c| Detail {
                        name: c.name.into(),
                        value: c.message.clone().into(),
                        bad: !c.passed,
                    })
                    .collect(),
            ));
            u.set_status("".into());
            u.set_valid(info.payload_ready && info.checks.iter().all(|c| c.passed));
            #[cfg(not(glide_uninstaller))]
            {
                if u.get_updating() {
                    if let Some(e) = info.update_eligibility {
                        let same = e.same_version;
                        u.set_same_version(same);
                        if same {
                            resize(&u, false);
                        }
                        u.set_status(if same {
                            "已安装相同版本，无需更新。可在 Windows 设置的“已安装的应用”中卸载。"
                                .into()
                        } else {
                            e.message.into()
                        });
                        u.set_valid(u.get_valid() && e.allowed);
                    } else {
                        u.set_valid(false);
                        u.set_status("无法判断已安装版本。".into());
                    }
                    summary(&u);
                }
                if !u.get_removing() && !u.get_updating() {
                    load_apps(&u, info.apps);
                }
            }
            u.set_ready(true);
            #[cfg(not(glide_uninstaller))]
            if info.mode == "update" && u.get_valid() {
                u.set_checking(true);
                u.invoke_validate();
            }
        });
    });
    let weak = ui.as_weak();
    ui.on_advance(move || {
        let u = weak.unwrap();
        if u.get_busy() || !u.get_ready() || u.get_details() || !u.get_document().is_empty() {
            return;
        }
        if u.get_done() {
            #[cfg(not(glide_uninstaller))]
            if !u.get_removing()
                && u.get_launch()
                && let Err(e) = launch_installed_app(&session)
            {
                u.set_status(e.into());
                u.set_has_feedback(true);
                u.set_details(true);
                return;
            }
            let _ = u.hide();
            return;
        }
        if u.get_removing() {
            if !u.get_confirming() {
                return;
            }
            u.set_confirming(false);
        } else if !u.get_valid()
            || !u.get_path_ok()
            || u.get_checking()
            || (!u.get_updating() && u.get_page() != 2)
        {
            return;
        }
        let delete = !u.get_keep();
        let s = session.clone();
        let job: Box<dyn FnOnce() -> Result<String, String> + Send> = if u.get_removing() {
            Box::new(move || start_uninstall(&s, delete))
        } else {
            #[cfg(glide_uninstaller)]
            return;
            #[cfg(not(glide_uninstaller))]
            {
                let update = u.get_updating();
                let options = options(&u, &session);
                Box::new(move || start_install(&s, update, options))
            }
        };
        u.set_failed(false);
        u.set_has_feedback(false);
        u.set_busy(true);
        u.set_progress(0.);
        u.set_status(Default::default());
        resize(&u, true);
        let weak = u.as_weak();
        let s = session.clone();
        std::thread::spawn(move || match job() {
            Ok(token) => {
                let _ = weak.upgrade_in_event_loop(move |u| poll(&u, s, token));
            }
            Err(e) => {
                let _ = weak.upgrade_in_event_loop(move |u| fail(&u, e));
            }
        });
    });
    show_and_configure(&ui)?;
    slint::run_event_loop().map_err(|e| e.to_string())
}

pub(super) fn show_and_configure(u: &Wizard) -> Result<(), String> {
    use slint::winit_030::WinitWindowAccessor;
    let dwm_rounded = dock_platform_windows::system::windows_build() >= 22000;
    u.set_dwm_rounded(dwm_rounded);
    let applied = std::rc::Rc::new(std::cell::Cell::new(false));
    let weak = u.as_weak();
    let flag = applied.clone();
    u.window().on_winit_window_event(move |_window, _event| {
        if !flag.get()
            && let Some(u) = weak.upgrade()
            && !owner_handle(&u).0.is_null()
        {
            flag.set(true);
            apply_window_chrome(&u);
            position_window_now(&u, u.get_busy() || u.get_done());
        }
        slint::winit_030::EventResult::Propagate
    });
    u.show().map_err(|e| e.to_string())?;
    // If the native HWND already exists (e.g. reused window), configure immediately.
    if !applied.get() && !owner_handle(u).0.is_null() {
        applied.set(true);
        apply_window_chrome(u);
        position_window_now(u, u.get_busy() || u.get_done());
    }
    Ok(())
}

pub(super) fn apply_window_chrome(u: &Wizard) {
    let hwnd = owner_handle(u);
    let dwm_rounded = dock_platform_windows::system::windows_build() >= 22000;
    u.set_dwm_rounded(dwm_rounded);
    if hwnd.0.is_null() {
        return;
    }
    dock_platform_windows::apply_dwm_window_chrome(hwnd, true, u.get_dark(), false);
    if dwm_rounded {
        // Match the native Windows 11 DWM border exactly to the palette (COLORREF 0x00BBGGRR)
        // so corners stay flush with zero white wedges or double borders.
        use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
        let border_color: u32 = if u.get_dark() {
            0x0034_3434
        } else {
            0x00D8_D8D8
        };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(34), // DWMWA_BORDER_COLOR
                std::ptr::from_ref(&border_color).cast(),
                std::mem::size_of_val(&border_color) as u32,
            );
        }
    }
    // Paint newly exposed resize strips with the canvas color instead of default white/black.
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::CreateSolidBrush;
    use windows::Win32::UI::WindowsAndMessaging::{GCLP_HBRBACKGROUND, SetClassLongPtrW};
    static LIGHT_BRUSH: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    static DARK_BRUSH: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    let slot = if u.get_dark() {
        &DARK_BRUSH
    } else {
        &LIGHT_BRUSH
    };
    let mut brush = slot.load(std::sync::atomic::Ordering::Relaxed);
    if brush == 0 {
        let color = if u.get_dark() {
            COLORREF(0x0014_1414)
        } else {
            COLORREF(0x00FF_FFFF)
        };
        let created = unsafe { CreateSolidBrush(color) };
        if !created.is_invalid() {
            brush = created.0 as isize;
            slot.store(brush, std::sync::atomic::Ordering::Relaxed);
        }
    }
    if brush != 0 {
        unsafe {
            let _ = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush);
        }
    }
}

fn apply_round_region(hwnd: HWND, width: i32, height: i32, scale: f32) {
    // Windows 11 uses DWM anti-aliased corner rounding natively; clip via GDI region only on Windows 10.
    if hwnd.0.is_null()
        || width <= 0
        || height <= 0
        || dock_platform_windows::system::windows_build() >= 22000
    {
        return;
    }
    use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, HGDIOBJ, SetWindowRgn};
    let diameter = (16. * scale).round().max(2.) as i32;
    unsafe {
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
        if !region.is_invalid() && SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(region.0));
        }
    }
}

fn location_rows(u: &Wizard) -> Vec<Detail> {
    vec![
        Detail {
            name: "安装位置".into(),
            value: u.get_folder(),
            bad: false,
        },
        Detail {
            name: "安装范围".into(),
            value: if u.get_scope() == 1 {
                "所有用户"
            } else {
                "当前账户"
            }
            .into(),
            bad: false,
        },
    ]
}

fn owner_handle(u: &Wizard) -> HWND {
    use slint::winit_030::{
        WinitWindowAccessor,
        winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
    };
    let mut owner = HWND::default();
    u.window().with_winit_window(|w| {
        if let Ok(handle) = w.window_handle()
            && let RawWindowHandle::Win32(h) = handle.as_raw()
        {
            owner = HWND(h.hwnd.get() as _);
        }
    });
    owner
}

thread_local! {
    static RESIZE_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn target_window_metrics(u: &Wizard, hwnd: HWND, compact: bool) -> (i32, i32, WindowRect, f32) {
    let metrics = dock_platform_windows::monitor::metrics_for_window(hwnd);
    let area = metrics.work;
    let scale = metrics.dpi_scale;
    let (w, h) = if compact {
        (640., 480.)
    } else if u.get_removing() || u.get_same_version() {
        (640., 388.)
    } else if u.get_updating() {
        (640., 432.)
    } else {
        (840., 620.)
    };
    let w = ((w * scale) as i32).min((area.width() - (16. * scale) as i32).max(1));
    let h = ((h * scale) as i32).min((area.height() - (48. * scale) as i32).max(1));
    let work = WindowRect {
        x: area.left,
        y: area.top,
        width: area.width(),
        height: area.height(),
    };
    (w, h, work, scale)
}

fn set_window_rect_atomic(hwnd: HWND, rect: WindowRect, scale: f32, frame_changed: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowRect, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOCOPYBITS,
        SWP_NOZORDER, SetWindowPos,
    };
    let mut outer = windows::Win32::Foundation::RECT::default();
    let mut inner = windows::Win32::Foundation::RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut outer).is_ok() && GetClientRect(hwnd, &mut inner).is_ok() {
            let dx = outer.right - outer.left - inner.right;
            let dy = outer.bottom - outer.top - inner.bottom;
            let mut flags = SWP_NOCOPYBITS | SWP_NOZORDER | SWP_NOACTIVATE;
            if frame_changed {
                flags |= SWP_FRAMECHANGED;
            }
            let _ = SetWindowPos(
                hwnd,
                None,
                rect.x,
                rect.y,
                rect.width + dx,
                rect.height + dy,
                flags,
            );
            apply_round_region(hwnd, rect.width + dx, rect.height + dy, scale);
        }
    }
}

fn position_window_now(u: &Wizard, compact: bool) {
    let hwnd = owner_handle(u);
    if hwnd.0.is_null() {
        return;
    }
    let (w, h, work, scale) = target_window_metrics(u, hwnd, compact);
    let rect = WindowRect {
        x: work.x + (work.width - w) / 2,
        y: work.y + (work.height - h) / 2,
        width: w,
        height: h,
    };
    set_window_rect_atomic(hwnd, rect, scale, true);
    u.window().request_redraw();
}

fn frame_interval(hwnd: windows::Win32::Foundation::HWND) -> Duration {
    let hz = dock_platform_windows::monitor::metrics_for_window(hwnd)
        .refresh_hz
        .clamp(30, 240);
    Duration::from_secs_f64(1.0 / f64::from(hz))
}

fn resize(u: &Wizard, compact: bool) {
    let hwnd = owner_handle(u);
    if hwnd.0.is_null() {
        return;
    }
    let generation = RESIZE_GEN.with(|g| {
        let next = g.get() + 1;
        g.set(next);
        next
    });
    let (w, h, work, scale) = target_window_metrics(u, hwnd, compact);
    let window = u.window();
    let pos = window.position();
    let size = window.size();
    let start = WindowRect {
        x: pos.x,
        y: pos.y,
        width: size.width as i32,
        height: size.height as i32,
    };
    if !u.get_motion() || (start.width == w && start.height == h) {
        let end = interpolate_window_rect(start, w, h, Some(work), 1.);
        set_window_rect_atomic(hwnd, end, scale, false);
        window.request_redraw();
        return;
    }
    let mut previous = start;
    let dpi = window.scale_factor();
    let began = Instant::now();
    let weak = u.as_weak();
    let timer = std::rc::Rc::new(Timer::default());
    timer
        .clone()
        .start(TimerMode::Repeated, frame_interval(hwnd), move || {
            if RESIZE_GEN.with(std::cell::Cell::get) != generation {
                timer.stop();
                return;
            }
            let Some(u) = weak.upgrade() else {
                timer.stop();
                return;
            };
            if u.window().scale_factor() != dpi {
                timer.stop();
                resize(&u, compact);
                return;
            }
            let t = began.elapsed().as_secs_f64() / 0.24;
            let r = interpolate_window_rect(start, w, h, Some(work), t);
            let hwnd = owner_handle(&u);
            if hwnd.0.is_null() {
                timer.stop();
                return;
            }
            // Do not pass SWP_DEFERERASE or call RedrawWindow(RDW_UPDATENOW | RDW_NOERASE)
            // here: winit skips WM_PAINT while `should_buffer()` is true inside a timer,
            // which leaves newly resized redirection surface pixels transparent.
            // Let WM_ERASEBKGND paint the matching canvas brush and schedule a redraw.
            if r != previous {
                set_window_rect_atomic(hwnd, r, scale, false);
                previous = r;
                u.window().request_redraw();
            }
            if t >= 1. {
                timer.stop();
            }
        });
}

fn fail(u: &Wizard, e: String) {
    u.set_busy(false);
    u.set_failed(true);
    u.set_status(e.into());
    resize(u, false);
}

fn smooth(current: f32, reported: f32, complete: bool, motion: bool, dt: f32) -> f32 {
    let dt = dt.clamp(0., 0.05);
    if !motion {
        return if complete {
            100.
        } else {
            current.max(reported).min(99.)
        };
    }
    if complete {
        let next = current + ((100. - current) / 0.14 * 1.1).clamp(18., 140.) * dt;
        return if 100. - next < 0.35 { 100. } else { next };
    }
    let ceiling = (reported + ((98. - reported) * 0.22).clamp(0., 12.)).min(98.);
    let next = if current < reported {
        reported.min(current + ((reported - current) / 0.22).clamp(6., 68.) * dt)
    } else {
        ceiling.min(current + ((ceiling - current) / 3.2).min(4.5) * dt)
    };
    current.max(next.min(98.))
}

enum ProgressEvent {
    Progress(f32),
    Done { warnings: bool, message: String },
    Failed { message: String, unavailable: bool },
}

fn monitor_operation(
    s: Arc<Session>,
    token: String,
    tx: std::sync::mpsc::SyncSender<ProgressEvent>,
) {
    let mut readable = Instant::now();
    loop {
        let event = match operation_status(token.clone(), &s) {
            Ok(st) if st.phase == "running" => {
                readable = Instant::now();
                Some(ProgressEvent::Progress(st.percent as f32))
            }
            Ok(st) => {
                let warnings = !st.warnings.is_empty();
                let message = std::iter::once(st.message)
                    .chain(st.warnings)
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(match finish_operation(token.clone(), &s) {
                    Err(e) => ProgressEvent::Failed {
                        message: format!("{message}\n无法清理操作状态：{e}"),
                        unavailable: true,
                    },
                    Ok(()) if st.phase == "complete" => ProgressEvent::Done { warnings, message },
                    Ok(()) => ProgressEvent::Failed {
                        message,
                        unavailable: false,
                    },
                })
            }
            Err(e) if readable.elapsed() > Duration::from_secs(OPERATION_WATCHDOG_SECS) => {
                Some(ProgressEvent::Failed {
                    message: format!("{e}。无法确认操作状态，请等待后台任务结束后重新打开向导。"),
                    unavailable: true,
                })
            }
            Err(_) => None,
        };
        if let Some(event) = event {
            let terminal = !matches!(event, ProgressEvent::Progress(_));
            if tx.send(event).is_err() || terminal {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn poll(u: &Wizard, s: Arc<Session>, token: String) {
    let weak = u.as_weak();
    let timer = std::rc::Rc::new(Timer::default());
    let mut last = Instant::now();
    let mut complete = false;
    let mut auto_close = false;
    let mut reported = 0.0_f32;
    let auto_update = s.auto_update;
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    if let Err(error) = std::thread::Builder::new()
        .name("glide-setup-status".into())
        .spawn(move || monitor_operation(s, token, tx))
    {
        u.set_ready(false);
        u.set_unavailable(true);
        fail(u, error.to_string());
        return;
    }
    timer.clone().start(
        TimerMode::Repeated,
        frame_interval(owner_handle(u)),
        move || {
            let Some(u) = weak.upgrade() else {
                timer.stop();
                return;
            };
            while !complete {
                let event = match rx.try_recv() {
                    Ok(event) => event,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(_) => ProgressEvent::Failed {
                        message: "安装状态监测已中断，请等待后台任务结束后重新打开向导。".into(),
                        unavailable: true,
                    },
                };
                match event {
                    ProgressEvent::Progress(p) => reported = reported.max(p),
                    ProgressEvent::Done { warnings, message } => {
                        auto_close = auto_update && !warnings;
                        u.set_has_feedback(warnings);
                        u.set_status(if warnings {
                            message.into()
                        } else {
                            Default::default()
                        });
                        complete = true;
                    }
                    ProgressEvent::Failed {
                        unavailable,
                        message,
                    } => {
                        timer.stop();
                        if unavailable {
                            u.set_ready(false);
                            u.set_unavailable(true);
                        }
                        fail(&u, message);
                        return;
                    }
                }
            }
            let p = smooth(
                u.get_progress(),
                reported,
                complete,
                u.get_motion(),
                last.elapsed().as_secs_f32(),
            );
            last = Instant::now();
            u.set_progress(p);
            if p >= 100. {
                timer.stop();
                finish_stage(&u, auto_close);
            }
        },
    );
}

fn finish_stage(u: &Wizard, auto_close: bool) {
    // Paint the final 100% frame before collapsing the progress region.
    let weak = u.as_weak();
    Timer::single_shot(
        Duration::from_millis(if u.get_motion() { 150 } else { 0 }),
        move || {
            let Some(u) = weak.upgrade() else { return };
            u.set_done(true);
            u.set_busy(false);
            if auto_close {
                let weak = u.as_weak();
                Timer::single_shot(
                    Duration::from_millis(if u.get_motion() { 800 } else { 0 }),
                    move || {
                        if let Some(u) = weak.upgrade() {
                            let _ = u.hide();
                        }
                    },
                );
            }
        },
    );
}

fn rows<T: Clone + 'static>(v: Vec<T>) -> slint::ModelRc<T> {
    std::rc::Rc::new(VecModel::from(v)).into()
}

#[cfg(not(glide_uninstaller))]
mod picker;
#[cfg(not(glide_uninstaller))]
use picker::*;

#[cfg(not(glide_uninstaller))]
fn scope(u: &Wizard) -> InstallScope {
    if u.get_scope() == 1 {
        InstallScope::AllUsers
    } else {
        InstallScope::CurrentUser
    }
}
#[cfg(not(glide_uninstaller))]
fn route(u: &Wizard) -> dock_core::ReleaseRouteMode {
    use dock_core::ReleaseRouteMode::*;
    match u.get_route() {
        1 => Cnb,
        2 => Github,
        _ => Smart,
    }
}

#[cfg(not(glide_uninstaller))]
fn options(u: &Wizard, s: &Session) -> InstallOptions {
    use dock_core::LockRecover;
    let apps = s.cached_apps.lock_recover();
    InstallOptions {
        scope: scope(u),
        install_directory: PathBuf::from(u.get_folder().trim()),
        create_desktop_shortcut: u.get_desktop() && !u.get_updating(),
        enable_startup: !u.get_updating() && u.get_startup(),
        startup_mode: if u.get_method() == 0 {
            StartupMode::Task
        } else {
            StartupMode::Run
        },
        launch_after_install: s.auto_update,
        theme: match u.get_theme() {
            1 => ThemeMode::Light,
            2 => ThemeMode::Dark,
            _ => ThemeMode::System,
        },
        selected_apps: apps
            .iter()
            .flatten()
            .zip(u.get_apps().iter())
            .filter(|(_, row)| row.selected)
            .map(|(a, _)| a.clone())
            .collect(),
        selected_fonts: u
            .get_fonts()
            .iter()
            .filter(|f| f.selected)
            .map(|f| f.key.to_string())
            .collect(),
        font_route_mode: route(u),
        update: u.get_updating(),
    }
}

#[cfg(not(glide_uninstaller))]
fn load_apps(u: &Wizard, apps: Vec<RecommendedApp>) {
    u.set_apps(
        std::rc::Rc::new(VecModel::from(
            apps.iter()
                .map(|a| Choice {
                    label: a.name.clone().into(),
                    key: a.path.to_string_lossy().into_owned().into(),
                    fallback: a.name.chars().take(1).collect::<String>().into(),
                    meta: a.source.clone().into(),
                    language: if a.source.contains("桌面") { 2 } else { 1 },
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    refresh(u);
    let weak = u.as_weak();
    std::thread::spawn(move || {
        let _com = dock_platform_windows::ComGuard::sta();
        for (i, a) in apps.into_iter().enumerate() {
            if let Ok(icon) = dock_platform_windows::extract_icon(&a.path.to_string_lossy(), 64) {
                let _ = weak.upgrade_in_event_loop(move |u| {
                    let model = u.get_apps();
                    if let Some(mut row) = model.row_data(i) {
                        row.icon = slint::Image::from_rgba8_premultiplied(
                            slint::SharedPixelBuffer::clone_from_slice(
                                &icon.rgba,
                                icon.width,
                                icon.height,
                            ),
                        );
                        model.set_row_data(i, row);
                    }
                });
            }
        }
    });
}

#[cfg(not(glide_uninstaller))]
fn bind_install(ui: &Wizard, session: Arc<Session>) {
    bind_picker(ui);
    let weak = ui.as_weak();
    let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
    ui.on_validate(move || {
        use std::sync::atomic::Ordering;
        let u = weak.unwrap();
        let folder = u.get_folder().trim().to_string();
        let selected = scope(&u);
        let update = u.get_updating();
        let session = session.clone();
        let weak = u.as_weak();
        let generation = generation.clone();
        let id = generation.fetch_add(1, Ordering::Relaxed) + 1;
        std::thread::spawn(move || {
            let result = check_destination(folder.clone(), selected, update, &session);
            let _ = weak.upgrade_in_event_loop(move |u| {
                if id != generation.load(Ordering::Relaxed)
                    || scope(&u) != selected
                    || folder != u.get_folder().trim()
                {
                    return;
                }
                u.set_checking(false);
                u.set_path_ok(result.valid);
                u.set_capacity(format!("{}   {}", result.message, result.space).into());
                if update {
                    if !result.valid {
                        u.set_status(result.message.into());
                        u.set_valid(false);
                    } else if u.get_automatic() {
                        u.invoke_advance();
                    }
                }
            });
        });
    });
    let weak = ui.as_weak();
    ui.on_change_scope(move || {
        let u = weak.unwrap();
        match default_destination(scope(&u)) {
            Ok(path) => u.set_folder(path.into()),
            Err(e) => u.set_status(e.into()),
        }
    });
    let weak = ui.as_weak();
    ui.on_browse(move || {
        let u = weak.unwrap();
        match choose_folder(owner_handle(&u)) {
            Ok(Some(p)) => u.set_folder(p.into()),
            Err(e) => u.set_status(e.to_string().into()),
            _ => (),
        }
    });
    bind_documents(ui);
    bind_catalog(ui);
}

#[cfg(not(glide_uninstaller))]
fn bind_documents(ui: &Wizard) {
    let weak = ui.as_weak();
    ui.on_legal(move |i| {
        let u = weak.unwrap();
        let text = match i {
            0 => include_str!("../../docs/USER_AGREEMENT.md"),
            1 => include_str!("../../docs/PRIVACY_POLICY.md"),
            2 => concat!(
                "# MIT License\n",
                include_str!("../../LICENSE-MIT"),
                "\n# Apache License 2.0\n",
                include_str!("../../LICENSE-APACHE")
            ),
            _ => "",
        };
        let paragraphs = text
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() || line == "---" {
                    return None;
                }
                let (kind, value) = if let Some(title) = line.strip_prefix("# ") {
                    ("title", title)
                } else if let Some(section) = line.strip_prefix("## ") {
                    ("section", section)
                } else {
                    ("", line.trim_start_matches("> "))
                };
                let value = if i == 2 {
                    value.to_string()
                } else {
                    value.replace("**", "").replace('`', "")
                };
                Some(Detail {
                    name: kind.into(),
                    value: value.into(),
                    bad: false,
                })
            })
            .collect();
        u.set_paragraphs(rows(paragraphs));
        u.set_document(if text.is_empty() {
            "".into()
        } else {
            i.to_string().into()
        });
    });
}
#[cfg(not(glide_uninstaller))]
fn bind_catalog(ui: &Wizard) {
    let weak = ui.as_weak();
    let mut generation = 0;
    ui.on_fetch(move || {
        let u = weak.unwrap();
        let mode = route(&u);
        generation += 1;
        u.set_request(generation);
        u.set_loading(true);
        u.set_catalog_error(false);
        u.set_catalog(Default::default());
        let weak = u.as_weak();
        let id = generation;
        std::thread::spawn(move || {
            let result = dock_platform_windows::font_release::fetch_cloud_font_catalog(mode);
            let _ = weak.upgrade_in_event_loop(move |u| {
                if id != u.get_request() {
                    return;
                }
                u.set_loading(false);
                match result {
                    Ok(remote) => {
                        u.set_catalog(format!("{} · {}", remote.source.label(), remote.tag).into());
                        let old = u.get_fonts();
                        let rows = remote
                            .catalog
                            .fonts
                            .into_iter()
                            .map(|f| Choice {
                                meta: font_meta(&f).into(),
                                size_kib: (f.archive_bytes.div_ceil(1024).min(i32::MAX as u64))
                                    as i32,
                                language: language_id(f.language),
                                recommended: f.bundled,
                                selected: old.iter().any(|r| r.selected && r.key.as_str() == f.id),
                                label: f.name.into(),
                                key: f.id.into(),
                                ..Default::default()
                            })
                            .collect::<Vec<_>>();
                        u.set_fonts(std::rc::Rc::new(VecModel::from(rows)).into());
                        refresh(&u);
                        if u.get_page() == 2 {
                            summary(&u);
                        }
                    }
                    Err(e) => {
                        u.set_catalog_error(true);
                        u.set_catalog(e.to_string().into());
                    }
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::smooth;

    #[test]
    fn progress_stays_monotonic_until_worker_finishes() {
        let mut value = 0.;
        for reported in [10., 50., 42., 100.] {
            for _ in 0..200 {
                let next = smooth(value, reported, false, true, 0.016);
                assert!((value..=98.).contains(&next));
                value = next;
            }
        }
        for _ in 0..120 {
            value = smooth(value, 100., true, true, 0.016);
        }
        assert_eq!(value, 100.);
    }

    #[test]
    fn disabled_motion_obeys_worker_status() {
        assert_eq!(smooth(20., 10., false, false, 0.), 20.);
        assert_eq!(smooth(20., 100., false, false, 0.), 99.);
        assert_eq!(smooth(20., 100., true, false, 0.), 100.);
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    use slint::platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    };
    use std::rc::Rc;

    thread_local! {
        static TEST_ADAPTER: std::cell::RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { std::cell::RefCell::new(None) };
    }
    struct TestPlatform;
    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            TEST_ADAPTER.with_borrow_mut(|slot| *slot = Some(adapter.clone()));
            Ok(adapter)
        }
    }

    fn wizard() -> Wizard {
        register_bundled_fonts();
        let _ = slint::platform::set_platform(Box::new(TestPlatform));
        let u = Wizard::new().unwrap();
        u.set_ready(true);
        u
    }

    #[test]
    fn progress_and_completion_stay_centered_when_the_track_collapses() {
        let u = wizard();
        u.set_motion(false);
        u.set_busy(true);
        u.set_progress(100.);
        u.show().unwrap();
        let adapter = TEST_ADAPTER.with_borrow(|slot| slot.clone().unwrap());
        adapter.set_size(slint::PhysicalSize::new(640, 480));
        let snapshot = || {
            let mut pixels = vec![slint::Rgb8Pixel::default(); 640 * 480];
            slint::platform::update_timers_and_animations();
            u.window().request_redraw();
            assert!(adapter.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 640);
            }));
            pixels
        };
        let running = snapshot();
        u.set_status("A very long worker path that must never reach the progress view".into());
        assert!(
            running == snapshot(),
            "worker status changed visible progress content"
        );
        let accent = |pixel: &slint::Rgb8Pixel| pixel.b > 145 && pixel.r < 70 && pixel.g < 155;
        let track = (80..420)
            .find(|y| {
                running[y * 640..(y + 1) * 640]
                    .iter()
                    .filter(|p| accent(p))
                    .count()
                    >= 275
            })
            .expect("280px track");
        let centered = |pixels: &[slint::Rgb8Pixel], range: std::ops::Range<usize>| {
            let xs = range
                .flat_map(|y| (0..640).filter(move |x| accent(&pixels[y * 640 + x])))
                .collect::<Vec<_>>();
            let left = *xs.iter().min().expect("missing accent pixels");
            let right = *xs.iter().max().unwrap();
            assert!(
                (left + right).abs_diff(639) <= 3,
                "horizontal bounds {left}..{right}"
            );
        };
        centered(&running, 80..track);
        centered(&running, track..track + 8);
        centered(&running, track + 10..track + 45);
        u.set_done(true);
        u.set_busy(false);
        let done = snapshot();
        // Ignore the check badge and the footer, and locate the small brand mark.
        centered(&done, 190..218);
        assert!(!done[300 * 640..400 * 640].iter().any(accent));
        u.hide().unwrap();
    }

    #[test]
    fn removal_requires_confirmation_and_resets_data_choice() {
        let u = wizard();
        u.set_removing(true);
        let calls = Rc::new(std::cell::Cell::new(0));
        let count = calls.clone();
        u.on_advance(move || count.set(count.get() + 1));
        u.invoke_next();
        assert!(u.get_confirming() && u.get_keep());
        u.set_keep(false);
        u.invoke_dismiss();
        assert!(!u.get_confirming());
        u.invoke_next();
        assert!(u.get_keep());
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn primary_button_ignores_double_click_and_activates_on_key_release() {
        use slint::platform::{PointerEventButton, WindowEvent};
        let u = wizard();
        u.set_motion(false);
        u.show().unwrap();
        let adapter = TEST_ADAPTER.with_borrow(|slot| slot.clone().unwrap());
        adapter.set_size(slint::PhysicalSize::new(840, 620));
        slint::platform::update_timers_and_animations();
        u.set_checking(false);
        u.set_path_ok(true);
        let position = slint::LogicalPosition::new(775., 588.);
        let button = PointerEventButton::Left;
        let click = || {
            u.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            u.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            u.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        u.set_checking(true);
        click();
        assert_eq!(u.get_page(), 0);
        u.set_checking(false);
        click();
        click();
        assert_eq!((u.get_page(), u.get_tab()), (1, 0));
        for _ in 0..2 {
            u.window()
                .dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
        }
        assert_eq!(u.get_tab(), 0);
        u.window()
            .dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
        assert_eq!(u.get_tab(), 1);
        u.hide().unwrap();
    }

    #[test]
    fn active_worker_blocks_close_and_navigation() {
        let u = wizard();
        u.set_path_ok(true);
        u.set_busy(true);
        u.on_cancel(|| panic!("closed during operation"));
        u.on_advance(|| panic!("duplicate dispatch"));
        u.invoke_dismiss();
        u.invoke_next();
        assert_eq!(u.get_page(), 0);
    }

    #[cfg(not(glide_uninstaller))]
    #[test]
    fn wizard_preserves_choices_and_submits_engine_values() {
        let u = wizard();
        bind_picker(&u);
        bind_documents(&u);
        assert!(u.get_startup() && !u.get_desktop());
        u.invoke_next();
        assert_eq!(u.get_page(), 0);
        u.set_path_ok(true);
        u.set_valid(true);
        u.set_folder(r"C:\Apps\Dock".into());
        u.invoke_next();
        assert_eq!((u.get_page(), u.get_tab()), (1, 0));
        u.set_method(1);
        u.set_theme(2);
        u.set_route(2);
        u.invoke_next();
        assert_eq!(u.get_tab(), 1);
        u.set_apps(rows(vec![Choice {
            label: "Editor".into(),
            ..Default::default()
        }]));
        u.invoke_refresh();
        u.invoke_select(0);
        u.invoke_next();
        assert_eq!(u.get_tab(), 2);
        u.set_fonts(rows(vec![Choice {
            key: "font-id".into(),
            label: "示例字体".into(),
            recommended: true,
            size_kib: 2048,
            ..Default::default()
        }]));
        u.invoke_select(-3);
        u.invoke_next();
        assert_eq!(u.get_page(), 2);
        assert!(u.get_summary().iter().any(|d| d.value.contains("示例字体")));
        u.invoke_previous();
        assert_eq!((u.get_page(), u.get_tab()), (1, 2));
        u.invoke_previous();
        assert_eq!(u.get_tab(), 1);
        assert_eq!((u.get_app_count(), u.get_font_count()), (1, 1));
        let session = Session {
            mode: "install",
            auto_update: false,
            existing: None,
            operation: Mutex::new(None),
            cached_apps: Mutex::new(Some(vec![RecommendedApp {
                name: "Editor".into(),
                path: r"C:\Apps\Editor.exe".into(),
                source: "桌面".into(),
            }])),
        };
        let request = options(&u, &session);
        assert_eq!(request.selected_fonts, ["font-id"]);
        assert_eq!(request.selected_apps[0].name, "Editor");
        assert_eq!(request.startup_mode, StartupMode::Run);
        assert_eq!(request.theme, ThemeMode::Dark);
        assert_eq!(request.font_route_mode, dock_core::ReleaseRouteMode::Github);
        for tab in 0..3 {
            u.invoke_legal(tab);
            assert!(u.get_paragraphs().row_count() > 10);
            u.invoke_dismiss();
            assert!(u.get_document().is_empty());
        }
    }
}
