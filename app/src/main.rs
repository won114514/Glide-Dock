//! Glide-Dock entry point: CLI, logging, window creation and message loop.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod announcements;
mod app;
mod font_manager;
mod guard;
mod icon_manager;
mod launcher;
mod logging;
mod presenter;
#[cfg(any(debug_assertions, feature = "preview"))]
mod preview;
mod render_loop;
mod text;
mod update;
mod wndproc;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dock_platform_windows::startup;
use dock_platform_windows::{
    ComGuard, DOCK_WINDOW_CLASS, SingleInstance, SingleInstanceOutcome, create_layered_popup,
    register_class, wait_for_desktop_report, wide,
};
use dock_storage::ConfigStore;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA, GetMessageW, MSG,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, SetWindowLongPtrW, TranslateMessage,
};
use windows::core::PCWSTR;

use crate::app::{DockApp, WM_APP_ENSURE_TRAY, WM_APP_OPEN_SETTINGS};
use crate::wndproc::{DockWindowState, dock_wndproc};

fn main() -> std::process::ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args
        .first()
        .is_some_and(|arg| arg == startup::STARTUP_WORKER_FLAG)
    {
        return std::process::ExitCode::from(startup::run_startup_worker(&args) as u8);
    }
    if args
        .first()
        .is_some_and(|arg| arg == dock_platform_windows::font_release::FONT_WORKER_FLAG)
    {
        return std::process::ExitCode::from(dock_platform_windows::font_release::run_font_worker(
            &args,
        ) as u8);
    }
    let options = match Options::parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => return std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            return std::process::ExitCode::FAILURE;
        }
    };

    logging::init_session_logging(!options.guard && !options.is_selftest());
    let result = run(options);
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "fatal error");
            eprintln!("Glide-Dock: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[derive(Debug, Default)]
struct Options {
    #[cfg(any(debug_assertions, feature = "preview"))]
    selftest: bool,
    #[cfg(any(debug_assertions, feature = "preview"))]
    demo: bool,
    open_settings: bool,
    autostart: bool,
    guard: bool,
    guard_pid: Option<u32>,
    #[cfg(any(debug_assertions, feature = "preview"))]
    preview: Option<PathBuf>,
    #[cfg(any(debug_assertions, feature = "preview"))]
    preview_icons: preview::PreviewIconMode,
    config: Option<PathBuf>,
}

impl Options {
    fn is_selftest(&self) -> bool {
        #[cfg(any(debug_assertions, feature = "preview"))]
        {
            self.selftest
        }
        #[cfg(not(any(debug_assertions, feature = "preview")))]
        {
            false
        }
    }

    fn parse(args: Vec<String>) -> Result<Option<Self>, String> {
        let mut options = Self::default();
        let mut index = 0;
        while index < args.len() {
            let argument = &args[index];
            match argument.as_str() {
                "--help" | "-h" => {
                    print_usage();
                    return Ok(None);
                }
                #[cfg(any(debug_assertions, feature = "preview"))]
                "--selftest" => options.selftest = true,
                #[cfg(any(debug_assertions, feature = "preview"))]
                "--demo" => options.demo = true,
                "--settings" => options.open_settings = true,
                "--autostart" => options.autostart = true,
                "--guard" => options.guard = true,
                "--guard-pid" => {
                    let value = args
                        .get(index + 1)
                        .filter(|value| !value.starts_with('-'))
                        .ok_or_else(|| "--guard-pid requires a number".to_string())?;
                    options.guard_pid = Some(
                        value
                            .parse()
                            .map_err(|_| format!("invalid --guard-pid: {value}"))?,
                    );
                    index += 1;
                }
                #[cfg(any(debug_assertions, feature = "preview"))]
                "--render-preview" => {
                    let next = args.get(index + 1);
                    if let Some(path) = next.filter(|value| !value.starts_with('-')) {
                        options.preview = Some(PathBuf::from(path));
                        index += 1;
                    } else {
                        options.preview = Some(PathBuf::from("preview"));
                    }
                }
                #[cfg(any(debug_assertions, feature = "preview"))]
                "--preview-icons" => {
                    let value = args
                        .get(index + 1)
                        .filter(|value| !value.starts_with('-'))
                        .ok_or_else(|| {
                            "--preview-icons requires `auto`, `showcase`, or `system`".to_string()
                        })?;
                    options.preview_icons = match value.as_str() {
                        "auto" => preview::PreviewIconMode::Auto,
                        "showcase" => preview::PreviewIconMode::Showcase,
                        "system" => preview::PreviewIconMode::System,
                        other => {
                            return Err(format!(
                                "invalid --preview-icons `{other}` (expected `auto`, `showcase`, or `system`)"
                            ));
                        }
                    };
                    index += 1;
                }
                "--config" => {
                    let path = args
                        .get(index + 1)
                        .filter(|value| !value.starts_with('-'))
                        .ok_or_else(|| "--config requires a path".to_string())?;
                    options.config = Some(PathBuf::from(path));
                    index += 1;
                }
                other => return Err(format!("unknown argument: {other}")),
            }
            index += 1;
        }
        Ok(Some(options))
    }
}

fn print_usage() {
    #[cfg(any(debug_assertions, feature = "preview"))]
    println!(
        "Glide-Dock {}\n\
         \n\
         Usage: glide-dock [options]\n\
         \n\
         Options:\n\
           --selftest             render one frame, verify idle state, exit\n\
           --render-preview [dir] render PNG previews into dir (default: preview)\n\
           --preview-icons <mode> icon source for --render-preview: auto (default) | showcase | system\n\
           --demo                 start with a curated sample dock\n\
           --settings             open the settings center on launch\n\
           --autostart            wait briefly for Explorer before showing\n\
           --guard                run the hidden watchdog (internal)\n\
           --guard-pid <pid>      dock process watched by --guard\n\
           --config <path>        use an explicit configuration file\n\
           -h, --help             show this help",
        env!("CARGO_PKG_VERSION")
    );
    #[cfg(not(any(debug_assertions, feature = "preview")))]
    println!(
        "Glide-Dock {}\n\
         \n\
         Usage: glide-dock [options]\n\
         \n\
         Options:\n\
           --settings             open the settings center on launch\n\
           --autostart            wait briefly for Explorer before showing\n\
           --guard                run the hidden watchdog (internal)\n\
           --guard-pid <pid>      dock process watched by --guard\n\
           --config <path>        use an explicit configuration file\n\
           -h, --help             show this help",
        env!("CARGO_PKG_VERSION")
    );
}

fn run(options: Options) -> Result<(), Box<dyn std::error::Error>> {
    if options.guard {
        return guard::run(
            options.guard_pid,
            options.config.as_deref(),
            options.autostart,
        );
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _com = ComGuard::sta();

    #[cfg(any(debug_assertions, feature = "preview"))]
    if let Some(directory) = &options.preview {
        preview::render_previews_with_mode(directory, options.preview_icons)?;
        return Ok(());
    }

    let store = open_config_store(&options);
    let guard_config = store.path().to_path_buf();

    let selftest = options.is_selftest();

    if options.autostart && !selftest {
        repair_autostart_task();
    }

    let _single_instance = if selftest {
        None
    } else {
        match SingleInstance::acquire() {
            SingleInstanceOutcome::Acquired(instance) => Some(instance),
            SingleInstanceOutcome::AlreadyRunning => {
                tracing::info!("another Glide-Dock instance is already running");
                if options.autostart {
                    request_from_running_instance(WM_APP_ENSURE_TRAY, "restore the tray icon");
                }
                if options.open_settings {
                    request_settings_from_running_instance();
                }
                return Ok(());
            }
            SingleInstanceOutcome::Failed(error) => {
                // Losing the mutex must not prevent the dock from working.
                tracing::warn!(%error, "single-instance mutex unavailable; continuing");
                None
            }
        }
    };

    #[cfg(feature = "store")]
    let desktop_starting = !selftest && dock_platform_windows::desktop_starting();
    #[cfg(feature = "store")]
    let logon = options.autostart || desktop_starting;
    #[cfg(not(feature = "store"))]
    let desktop_starting = false;
    #[cfg(not(feature = "store"))]
    let logon = options.autostart;
    let launch_reason = if selftest {
        "selftest"
    } else if options.autostart {
        "autostart"
    } else if desktop_starting {
        "store_desktop_starting"
    } else {
        "manual"
    };
    let desktop = if logon && !selftest {
        let report = wait_for_desktop_report(Duration::from_secs(5));
        tracing::info!(
            launch_reason,
            ready = report.ready,
            elapsed_ms = report.elapsed_ms,
            samples = report.samples,
            streak = report.streak,
            resets = report.resets,
            last_failure = report.last_failure.unwrap_or("none"),
            dpi = report.dpi.unwrap_or(0),
            "autostart desktop readiness"
        );
        Some(report)
    } else {
        None
    };

    #[cfg(any(debug_assertions, feature = "preview"))]
    if options.demo && !selftest && !store.path().exists() {
        let demo = preview::demo_config();
        if let Err(error) = store.save(&demo) {
            tracing::warn!(%error, "could not write demo configuration");
        }
    }

    let outcome = store.load()?;
    let instance = register_class(DOCK_WINDOW_CLASS, Some(dock_wndproc))
        .map_err(|error| format!("failed to register window class: {error}"))?;
    let hwnd = create_layered_popup(instance, DOCK_WINDOW_CLASS, "Glide-Dock", 2, 2)
        .map_err(|error| format!("failed to create dock window: {error}"))?;

    let app = match DockApp::new(hwnd, store, outcome, !selftest, !selftest) {
        Ok(app) => app,
        Err(error) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(Box::new(error));
        }
    };
    app.log_startup_header(launch_reason);
    let window = Box::new(DockWindowState::new(hwnd, app));
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            std::ptr::from_ref(window.as_ref()) as isize,
        );
    }
    if !selftest {
        window.app.borrow_mut().present_and_show_initial(desktop);
    }

    let result = finish_dock_run(&window, &guard_config, &options);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
    result
}

fn open_config_store(options: &Options) -> ConfigStore {
    if let Some(path) = &options.config {
        return ConfigStore::new(path.clone());
    }
    #[cfg(any(debug_assertions, feature = "preview"))]
    {
        if options.demo {
            return ConfigStore::new("preview/demo-config.json");
        }
        if options.selftest {
            // Never touch the user's configuration during a self test.
            return ConfigStore::new(
                std::env::temp_dir()
                    .join(format!("glide-dock-selftest-{}.json", std::process::id())),
            );
        }
    }
    ConfigStore::default_location()
}

fn finish_dock_run(
    window: &DockWindowState,
    guard_config: &std::path::Path,
    options: &Options,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(any(debug_assertions, feature = "preview"))]
    if options.selftest {
        let passed = window.app.borrow_mut().selftest();
        window.app.borrow_mut().shutdown_without_save();
        return if passed {
            println!("selftest: OK");
            Ok(())
        } else {
            Err("selftest failed".into())
        };
    }
    if options.open_settings {
        window.app.borrow_mut().show_settings();
    }
    if let Err(error) = guard::spawn(guard_config, options.autostart) {
        tracing::warn!(%error, "could not start dock guard");
    }
    message_loop(window);
    window.app.borrow_mut().shutdown();
    Ok(())
}

fn repair_autostart_task() {
    if cfg!(feature = "store") {
        return;
    }
    let result =
        std::env::current_exe().and_then(|executable| startup::repair_existing_task(&executable));
    match result {
        Ok(true) => tracing::info!("repaired the existing Glide-Dock logon task"),
        Ok(false) => {}
        Err(error) => tracing::warn!(%error, "could not repair the existing logon task"),
    }
}

fn request_settings_from_running_instance() {
    let _ = request_from_running_instance(WM_APP_OPEN_SETTINGS, "open settings");
}

fn request_from_running_instance(message: u32, action: &str) -> bool {
    let class = wide(DOCK_WINDOW_CLASS);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR::from_raw(class.as_ptr()), PCWSTR::null()) } {
            let mut result = 0usize;
            let response = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    message,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    500,
                    Some(&mut result),
                )
            };
            if response.0 != 0 && result == 1 {
                return true;
            }
        }
        if Instant::now() >= deadline {
            tracing::warn!(action, "running Dock did not acknowledge the request");
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn message_loop(window: &DockWindowState) {
    use windows::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::INFINITE;
    use windows::Win32::UI::WindowsAndMessaging::{
        MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
        WM_QUIT,
    };

    let mut message = MSG::default();
    let app = &window.app;
    loop {
        window.drain_deferred_events();
        // No DockApp borrow may span a call that dispatches window messages.
        let wait_handle = app.borrow().frame_wait_handle();
        if let Some(timer) = wait_handle {
            let ready = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&[timer]),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if ready == WAIT_OBJECT_0 {
                app.borrow_mut().on_frame();
                continue;
            }
            if ready == WAIT_FAILED {
                tracing::warn!("frame wait failed; using WM_TIMER");
                app.borrow_mut().use_frame_timer_fallback();
                continue;
            }
            if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                continue;
            }
            if message.message == WM_QUIT {
                break;
            }
        } else if unsafe { GetMessageW(&mut message, None, 0, 0) }.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_autostart_flag() {
        let options = Options::parse(vec!["--autostart".to_string()])
            .expect("parse")
            .expect("options");
        assert!(options.autostart);
    }

    #[test]
    fn parses_settings_flag() {
        let options = Options::parse(vec!["--settings".to_string()])
            .expect("parse")
            .expect("options");
        assert!(options.open_settings);
    }

    #[test]
    fn rejects_unknown_flag() {
        assert!(Options::parse(vec!["--nope".to_string()]).is_err());
    }

    #[test]
    fn parses_guard_arguments() {
        let options = Options::parse(vec![
            "--guard".to_string(),
            "--guard-pid".to_string(),
            "42".to_string(),
        ])
        .expect("parse")
        .expect("options");
        assert!(options.guard);
        assert_eq!(options.guard_pid, Some(42));
    }

    #[test]
    fn rejects_invalid_guard_pid() {
        assert!(
            Options::parse(vec![
                "--guard".to_string(),
                "--guard-pid".to_string(),
                "nope".to_string(),
            ])
            .is_err()
        );
    }

    #[cfg(any(debug_assertions, feature = "preview"))]
    #[test]
    fn parses_preview_icons_modes() {
        let default_opts = Options::parse(vec!["--render-preview".to_string()])
            .expect("parse")
            .expect("options");
        assert_eq!(default_opts.preview, Some(PathBuf::from("preview")));
        assert_eq!(default_opts.preview_icons, preview::PreviewIconMode::Auto);

        let showcase_opts = Options::parse(vec![
            "--render-preview".to_string(),
            "--preview-icons".to_string(),
            "showcase".to_string(),
        ])
        .expect("parse")
        .expect("options");
        assert_eq!(
            showcase_opts.preview_icons,
            preview::PreviewIconMode::Showcase
        );

        let system_opts = Options::parse(vec![
            "--render-preview".to_string(),
            "out".to_string(),
            "--preview-icons".to_string(),
            "system".to_string(),
        ])
        .expect("parse")
        .expect("options");
        assert_eq!(system_opts.preview, Some(PathBuf::from("out")));
        assert_eq!(system_opts.preview_icons, preview::PreviewIconMode::System);

        assert!(
            Options::parse(vec!["--preview-icons".to_string(), "unknown".to_string(),]).is_err()
        );
    }
}
