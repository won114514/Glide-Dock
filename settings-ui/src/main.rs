//! On-demand Slint UI process for Glide-Dock (`SettingsWindow` and `NoticeDialog`).
//!
//! Keeping Slint, Winit, Parley, ICU, and Noto Sans SC isolated inside this
//! short-lived child process keeps `glide-dock.exe` completely free of UI
//! framework and font overhead while idle, and releases all UI resources back
//! to Windows as soon as the window closes.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use dock_core::fonts::{
    FOLLOW_ZH_FONT_ID, FontCatalogEntry, SYSTEM_FONT_ID, normalize_en_font_id, normalize_font_id,
};
use dock_core::models::{DockFont, DockLayer, HoverPreset, LaunchPreset};
use dock_core::settings_ipc::{
    COPYDATA_UI_MAGIC, DockToUiEvent, MAX_COPYDATA_BYTES, NoticeKind, NoticeUpdate,
    SettingsCommand, SettingsDiagnosticsView, SettingsFontManageView, SettingsUpdate,
    SettingsUpdateView, SettingsValues, StartupChoice, UiBootstrap, UiLaunchMode,
};
use dock_core::theme::{AccentColor, ThemeMode};
use dock_platform_windows::fonts::{find_font_by_id, load_font_catalog, resolve_font_files};
use dock_platform_windows::{
    ComGuard, copydata_payload, create_message_window, is_window, metrics_for_window,
    prefers_light_theme, register_class, send_copydata,
};
use slint::winit_030::WinitWindowAccessor;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, MSG, PostQuitMessage, SetTimer,
    TranslateMessage, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_TIMER,
};

slint::include_modules!();

const UI_IPC_CLASS: &str = "Glide-Dock.SettingsIpc";
const TIMER_WATCH_DOCK: usize = 1;
const WATCH_DOCK_MS: u32 = 500;

thread_local! {
    static UI_STATE: RefCell<Option<UiAppState>> = const { RefCell::new(None) };
}

static IPC_OWNER_HWND: OnceLock<isize> = OnceLock::new();
static IPC_CLOSE_PENDING: OnceLock<Arc<Mutex<Option<isize>>>> = OnceLock::new();

struct UiAppState {
    dock_hwnd: isize,
    commands: Sender<SettingsCommand>,
    latest_values: Arc<Mutex<SettingsValues>>,
    settings: Option<SettingsWindow>,
    notice: Option<NoticeDialog>,
    settings_open: bool,
    notice_open: bool,
    font_id: String,
    font_en_id: String,
    font_family: String,
    font_catalog: Vec<FontCatalogEntry>,
    font_lists: Arc<FontCatalogLists>,
    font_manager: Arc<FontManager>,
    font_manage: SettingsFontManageView,
    diagnostics_view: SettingsDiagnosticsView,
    app_version: String,
    startup_enabled: bool,
    startup_mode: StartupChoice,
    _live_timer: slint::Timer,
}

impl UiAppState {
    fn maybe_quit_if_all_closed(&self) {
        if !self.settings_open && !self.notice_open {
            if let Some(slot) = IPC_CLOSE_PENDING.get()
                && let Some(raw_hwnd) = *slot.lock().unwrap()
            {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(HWND(raw_hwnd as *mut _)),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            let _ = slint::quit_event_loop();
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--selftest") {
        return run_selftest();
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _com = ComGuard::sta();

    let mut boot_bytes = Vec::new();
    if let Err(error) = std::io::stdin().read_to_end(&mut boot_bytes) {
        eprintln!("failed to read bootstrap payload: {error}");
        return ExitCode::FAILURE;
    }
    let boot: UiBootstrap = match serde_json::from_slice(&boot_bytes) {
        Ok(boot) => boot,
        Err(error) => {
            eprintln!("invalid bootstrap payload: {error}");
            return ExitCode::FAILURE;
        }
    };

    let dock_hwnd_arg = parse_dock_hwnd(&args).unwrap_or(boot.dock_hwnd);
    let _ = IPC_OWNER_HWND.set(dock_hwnd_arg);
    let _ = IPC_CLOSE_PENDING.set(Arc::new(Mutex::new(None)));

    let font_catalog = if boot.available_fonts.is_empty() {
        load_font_catalog()
    } else {
        boot.available_fonts.clone()
    };
    let font_lists = Arc::new(FontCatalogLists::from_catalog(&font_catalog));
    let font_manager = Arc::new(FontManager::new(font_catalog.clone()));
    let resolved_fonts = font_manager.apply_pair(&boot.font_id, &boot.font_en_id);
    let (cmd_tx, cmd_rx) = mpsc::channel::<SettingsCommand>();

    // Off-thread WM_COPYDATA sender so rapid slider drags never block or deadlock UI rendering.
    std::thread::spawn(move || {
        let target = HWND(dock_hwnd_arg as *mut _);
        while let Ok(command) = cmd_rx.recv() {
            let Ok(payload) = serde_json::to_vec(&command) else {
                continue;
            };
            let _ = send_copydata(target, COPYDATA_UI_MAGIC, &payload);
        }
    });

    // Dedicated message-only IPC listener receiving live updates from glide-dock.exe.
    let ipc_commands = cmd_tx.clone();
    std::thread::spawn(move || run_ipc_listener(dock_hwnd_arg, ipc_commands));

    let latest_values = Arc::new(Mutex::new(boot.values.clone()));
    let live_timer = slint::Timer::default();
    live_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(2),
        move || {
            UI_STATE.with_borrow(|slot| {
                let Some(state) = slot.as_ref() else {
                    return;
                };
                if !state.settings_open {
                    return;
                }
                let Some(window) = state.settings.as_ref() else {
                    return;
                };
                match window.get_page() {
                    4 => {
                        let _ = state.commands.send(SettingsCommand::RefreshDiagnostics);
                    }
                    5 => {
                        let _ = state
                            .commands
                            .send(SettingsCommand::CheckForUpdatesIfNeeded);
                    }
                    _ => {}
                }
            });
        },
    );
    let mut state = UiAppState {
        dock_hwnd: dock_hwnd_arg,
        commands: cmd_tx,
        latest_values,
        settings: None,
        notice: None,
        settings_open: false,
        notice_open: false,
        font_id: resolved_fonts.zh_id,
        font_en_id: resolved_fonts.en_id,
        font_family: resolved_fonts.primary_family,
        font_catalog: font_catalog.clone(),
        font_lists,
        font_manager,
        font_manage: boot.font_manage.clone(),
        diagnostics_view: boot.diagnostics_view.clone(),
        app_version: boot.app_version.clone(),
        startup_enabled: boot.startup_enabled,
        startup_mode: boot.startup_mode,
        _live_timer: live_timer,
    };

    match boot.mode {
        UiLaunchMode::Settings => {
            let Ok(window) = create_settings_window(
                state.dock_hwnd,
                &state.commands,
                &state.latest_values,
                &boot.values,
                &state.app_version,
                state.startup_enabled,
                state.startup_mode,
                &state.font_id,
                &state.font_en_id,
                &state.font_family,
                &state.font_catalog,
                &state.font_lists,
                &state.font_manager,
                &state.font_manage,
                boot.system_dark,
                &boot.update_view,
                &state.diagnostics_view,
            ) else {
                return ExitCode::FAILURE;
            };
            if show_settings_window(&window) {
                state.settings_open = true;
            }
            state.settings = Some(window);
        }
        UiLaunchMode::Notice(kind) => {
            let Ok(dialog) = create_notice_dialog(
                &state.commands,
                &state.font_id,
                &state.font_family,
                boot.values.appearance.theme,
                boot.system_dark,
            ) else {
                return ExitCode::FAILURE;
            };
            apply_notice_update(
                &dialog,
                state.dock_hwnd,
                NoticeUpdate {
                    kind: Some(kind),
                    theme: Some(boot.values.appearance.theme),
                    system_dark: Some(boot.system_dark),
                    feedback: Some(String::new()),
                    update_versions: if kind == NoticeKind::UpdateReady {
                        Some((
                            boot.update_view.current_version.clone(),
                            boot.update_view.latest_version.clone(),
                        ))
                    } else {
                        None
                    },
                    update_source: if kind == NoticeKind::UpdateReady {
                        Some(boot.update_view.source.clone())
                    } else {
                        None
                    },
                    update_notes: if kind == NoticeKind::UpdateReady {
                        Some(boot.update_view.release_notes.clone())
                    } else {
                        None
                    },
                    show: true,
                },
            );
            state.notice_open = true;
            state.notice = Some(dialog);
        }
    }

    UI_STATE.with_borrow_mut(|slot| {
        *slot = Some(state);
    });

    if let Err(error) = slint::run_event_loop_until_quit() {
        eprintln!("settings UI event loop error: {error}");
        return ExitCode::FAILURE;
    }
    UI_STATE.with_borrow_mut(|slot| {
        *slot = None;
    });
    ExitCode::SUCCESS
}

fn run_selftest() -> ExitCode {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if SettingsWindow::new().is_err() || NoticeDialog::new().is_err() {
        return ExitCode::FAILURE;
    }
    println!("glide-settings selftest: OK");
    ExitCode::SUCCESS
}

fn parse_dock_hwnd(args: &[String]) -> Option<isize> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--dock-hwnd" {
            return iter.next().and_then(|value| value.parse::<isize>().ok());
        }
    }
    None
}

unsafe extern "system" fn ipc_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            if let Some(bytes) =
                unsafe { copydata_payload(lparam, COPYDATA_UI_MAGIC, MAX_COPYDATA_BYTES) }
                && let Ok(event) = serde_json::from_slice::<DockToUiEvent>(&bytes)
            {
                let _ = slint::invoke_from_event_loop(move || handle_dock_event(event));
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_WATCH_DOCK
                && let Some(&dock_raw) = IPC_OWNER_HWND.get()
                && dock_raw != 0
                && !is_window(HWND(dock_raw as *mut _))
            {
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_WATCH_DOCK);
                    PostQuitMessage(0);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_WATCH_DOCK);
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_ipc_listener(dock_hwnd: isize, commands: Sender<SettingsCommand>) {
    let Ok(instance) = register_class(UI_IPC_CLASS, Some(ipc_wndproc)) else {
        return;
    };
    let Ok(ipc_hwnd) = create_message_window(instance, UI_IPC_CLASS, "Glide-Dock Settings IPC")
    else {
        return;
    };
    if let Some(slot) = IPC_CLOSE_PENDING.get() {
        *slot.lock().unwrap() = Some(ipc_hwnd.0 as isize);
    }
    unsafe {
        let _ = SetTimer(Some(ipc_hwnd), TIMER_WATCH_DOCK, WATCH_DOCK_MS, None);
    }
    let _ = commands.send(SettingsCommand::RegisterUiWindow(ipc_hwnd.0 as isize));

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = dock_hwnd;
}

fn handle_dock_event(event: DockToUiEvent) {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        match event {
            DockToUiEvent::CloseUi => {
                if let Some(window) = state.settings.as_ref() {
                    let _ = window.hide();
                }
                if let Some(dialog) = state.notice.as_ref() {
                    let _ = dialog.hide();
                }
                let _ = slint::quit_event_loop();
            }
            DockToUiEvent::UpdateSettings(update) => {
                let mut update = *update;
                if let Some(catalog) = update.available_fonts.take() {
                    state.font_catalog = catalog.clone();
                    state.font_lists = Arc::new(FontCatalogLists::from_catalog(&catalog));
                    state.font_manager.update_catalog(catalog.clone());
                    if let Some(window) = state.settings.as_ref() {
                        apply_font_catalog_to_window(window, &catalog, &state.font_lists);
                    }
                }
                if let Some(font_manage) = update.font_manage.as_ref() {
                    state.font_manage = font_manage.clone();
                }
                if let Some(diagnostics_view) = update.diagnostics_view.as_ref() {
                    state.diagnostics_view = diagnostics_view.clone();
                }
                if update.font_id.is_some() || update.font_en_id.is_some() {
                    let prev_family = state.font_family.clone();
                    let next_zh = update.font_id.as_deref().unwrap_or(&state.font_id);
                    let next_en = update.font_en_id.as_deref().unwrap_or(&state.font_en_id);
                    let resolved = state.font_manager.apply_pair(next_zh, next_en);
                    state.font_id = resolved.zh_id.clone();
                    state.font_en_id = resolved.en_id.clone();
                    state.font_family = resolved.primary_family.clone();
                    update.font_id = Some(resolved.zh_id);
                    update.font_en_id = Some(resolved.en_id);
                    if let Some(dialog) = state.notice.as_ref() {
                        dialog.set_font_id(state.font_id.clone().into());
                        apply_notice_font_family(
                            dialog,
                            &state.font_family,
                            resolved.fallback_changed && state.font_family == prev_family,
                        );
                    }
                }
                if let Some((enabled, mode)) = update.startup {
                    state.startup_enabled = enabled;
                    state.startup_mode = mode;
                }
                if let Some(values) = update.values.as_ref() {
                    *state.latest_values.lock().unwrap() = values.clone();
                }
                if state.settings.is_none() && update.show {
                    let values = update
                        .values
                        .clone()
                        .unwrap_or_else(|| state.latest_values.lock().unwrap().clone());
                    let view = update.update_view.clone().unwrap_or_default();
                    let sys_dark = update.system_dark.unwrap_or_else(|| !prefers_light_theme());
                    if let Ok(window) = create_settings_window(
                        state.dock_hwnd,
                        &state.commands,
                        &state.latest_values,
                        &values,
                        &state.app_version,
                        state.startup_enabled,
                        state.startup_mode,
                        &state.font_id,
                        &state.font_en_id,
                        &state.font_family,
                        &state.font_catalog,
                        &state.font_lists,
                        &state.font_manager,
                        &state.font_manage,
                        sys_dark,
                        &view,
                        &state.diagnostics_view,
                    ) {
                        state.settings = Some(window);
                    }
                }
                if let Some(window) = state.settings.as_ref()
                    && apply_settings_update(window, update, &state.font_family, &state.font_lists)
                {
                    state.settings_open = true;
                }
            }
            DockToUiEvent::UpdateNotice(update) => {
                if state.notice.is_none() && update.show {
                    let theme = update.theme.unwrap_or(ThemeMode::System);
                    let sys_dark = update.system_dark.unwrap_or_else(|| !prefers_light_theme());
                    if let Ok(dialog) = create_notice_dialog(
                        &state.commands,
                        &state.font_id,
                        &state.font_family,
                        theme,
                        sys_dark,
                    ) {
                        state.notice = Some(dialog);
                    }
                }
                if let Some(dialog) = state.notice.as_ref() {
                    let showed = update.show;
                    apply_notice_update(dialog, state.dock_hwnd, update);
                    if showed {
                        state.notice_open = true;
                    }
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn create_settings_window(
    dock_hwnd: isize,
    commands: &Sender<SettingsCommand>,
    latest_values: &Arc<Mutex<SettingsValues>>,
    initial: &SettingsValues,
    app_version: &str,
    startup_enabled: bool,
    startup_mode: StartupChoice,
    font_id: &str,
    font_en_id: &str,
    font_family: &str,
    font_catalog: &[FontCatalogEntry],
    font_lists: &Arc<FontCatalogLists>,
    font_manager: &Arc<FontManager>,
    font_manage: &SettingsFontManageView,
    system_dark: bool,
    update_view: &SettingsUpdateView,
    diagnostics_view: &SettingsDiagnosticsView,
) -> Result<SettingsWindow, slint::PlatformError> {
    let window = SettingsWindow::new()?;
    let monitor = metrics_for_window(HWND(dock_hwnd as *mut _));
    window.set_available_width((monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_available_height((monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_app_version(app_version.into());
    window.set_system_dark(system_dark);
    apply_font_catalog_to_window(&window, font_catalog, font_lists);
    apply_font_manage_view(&window, font_manage);
    populate_values(&window, initial, font_lists);
    window.set_startup_enabled(startup_enabled);
    window.set_startup_mode(startup_mode.as_id().into());
    apply_settings_ui_font_props(&window, font_id, font_en_id, font_family, font_lists, false);
    window.set_status_message("设置已连接到 Glide-Dock 主程序。".into());
    apply_diagnostics_view(&window, diagnostics_view);
    apply_update_view(&window, update_view);

    window.window().on_close_requested(|| {
        UI_STATE.with_borrow_mut(|slot| {
            if let Some(state) = slot.as_mut() {
                state.settings_open = false;
                state.maybe_quit_if_all_closed();
            }
        });
        slint::CloseRequestResponse::HideWindow
    });

    let weak = window.as_weak();
    let changes = commands.clone();
    let live = Arc::clone(latest_values);
    window.on_settings_changed(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let next = {
            let mut guard = live.lock().unwrap();
            let values = values_from_window(&window, &guard);
            *guard = values.clone();
            values
        };
        window.set_status_message("已保存设置，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let changes = commands.clone();
    let live = Arc::clone(latest_values);
    let lists_for_dock_zh = Arc::clone(font_lists);
    window.on_dock_zh_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = current_font_lists(&lists_for_dock_zh);
        let zh_id = lists.zh_id_at(index).to_string();
        let mut next = {
            let mut guard = live.lock().unwrap();
            guard.appearance.dock_font = DockFont::from_id(&zh_id);
            guard.normalize();
            guard.clone()
        };
        populate_dock_font_fields(&window, &next, &lists);
        next = values_from_window(&window, &next);
        *live.lock().unwrap() = next.clone();
        window.set_status_message("已保存 Dock 字体设置，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let changes = commands.clone();
    let live = Arc::clone(latest_values);
    let lists_for_dock_en = Arc::clone(font_lists);
    window.on_dock_en_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = current_font_lists(&lists_for_dock_en);
        let en_id = lists.en_id_at(index).to_string();
        let mut next = {
            let mut guard = live.lock().unwrap();
            guard.appearance.dock_font_en = DockFont::from_en_id(&en_id);
            guard.normalize();
            guard.clone()
        };
        populate_dock_font_fields(&window, &next, &lists);
        next = values_from_window(&window, &next);
        *live.lock().unwrap() = next.clone();
        window.set_status_message("已保存 Dock 字体设置，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let actions = commands.clone();
    let lists_for_ui_zh = Arc::clone(font_lists);
    let manager_for_ui_zh = Arc::clone(font_manager);
    window.on_settings_zh_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = current_font_lists(&lists_for_ui_zh);
        let req_zh = lists.zh_id_at(index).to_string();
        let req_en = window.get_font_en_id().to_string();
        apply_settings_font_selection(
            &window,
            &req_zh,
            &req_en,
            &lists,
            &manager_for_ui_zh,
            &actions,
        );
    });

    let weak = window.as_weak();
    let actions = commands.clone();
    let lists_for_ui_en = Arc::clone(font_lists);
    let manager_for_ui_en = Arc::clone(font_manager);
    window.on_settings_en_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = current_font_lists(&lists_for_ui_en);
        let req_zh = window.get_font_id().to_string();
        let req_en = lists.en_id_at(index).to_string();
        apply_settings_font_selection(
            &window,
            &req_zh,
            &req_en,
            &lists,
            &manager_for_ui_en,
            &actions,
        );
    });

    let actions = commands.clone();
    window.on_font_download(move |id| {
        let _ = actions.send(SettingsCommand::DownloadFont(id.to_string()));
    });

    let actions = commands.clone();
    window.on_font_remove(move |id| {
        let _ = actions.send(SettingsCommand::RemoveFont(id.to_string()));
    });

    let weak = window.as_weak();
    let actions = commands.clone();
    window.on_update_config_changed(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let _ = actions.send(SettingsCommand::SetUpdateConfig {
            check_on_startup: window.get_update_check_on_startup(),
            check_interval_hours: window.get_update_check_interval_hours() as u32,
            notify_popup: window.get_update_notify_popup(),
            route_mode: window.get_update_route_mode().to_string(),
        });
    });

    let weak = window.as_weak();
    let actions = commands.clone();
    window.on_action(move |action| {
        if action == "window-minimize" {
            if let Some(window) = weak.upgrade() {
                window
                    .window()
                    .with_winit_window(|native| native.set_minimized(true));
            }
            return;
        }
        if action == "window-toggle-maximize" {
            if let Some(window) = weak.upgrade() {
                window.window().with_winit_window(|native| {
                    native.set_maximized(!native.is_maximized());
                });
            }
            return;
        }
        if action == "window-close" {
            if let Some(window) = weak.upgrade() {
                let _ = window.hide();
            }
            UI_STATE.with_borrow_mut(|slot| {
                if let Some(state) = slot.as_mut() {
                    state.settings_open = false;
                    state.maybe_quit_if_all_closed();
                }
            });
            return;
        }

        let command = match action.as_str() {
            "open-config" => SettingsCommand::OpenConfigDirectory,
            "open-logs" => SettingsCommand::OpenLogDirectory,
            "reset" => SettingsCommand::Reset,
            "reload" => SettingsCommand::Reload,
            "startup-enable" => SettingsCommand::SetStartup {
                enabled: true,
                mode: startup_choice_from_window(&weak),
            },
            "startup-disable" => SettingsCommand::SetStartup {
                enabled: false,
                mode: startup_choice_from_window(&weak),
            },
            "startup-update" => SettingsCommand::SetStartup {
                enabled: true,
                mode: startup_choice_from_window(&weak),
            },
            "startup-mode" => SettingsCommand::SetStartupMode(startup_choice_from_window(&weak)),
            "refresh-diagnostics" => SettingsCommand::RefreshDiagnostics,
            "copy-diagnostics" => SettingsCommand::CopyDiagnostics,
            "copy-motion" => SettingsCommand::CopyMotionConfig,
            "check-updates" => SettingsCommand::CheckForUpdates,
            "auto-check-updates" => SettingsCommand::CheckForUpdatesIfNeeded,
            "install-update" => SettingsCommand::InstallUpdate,
            "open-cnb-releases" => SettingsCommand::OpenCnbReleases,
            "open-github-releases" => SettingsCommand::OpenGithubReleases,
            _ => return,
        };
        let _ = actions.send(command);
    });
    Ok(window)
}

fn show_settings_window(window: &SettingsWindow) -> bool {
    let visible = window.window().is_visible();
    if !visible && let Err(error) = window.show() {
        eprintln!("could not show settings window: {error}");
        return false;
    }
    window.window().with_winit_window(|native| {
        if native.is_minimized() == Some(true) {
            native.set_minimized(false);
        }
        native.focus_window();
    });
    true
}

fn apply_settings_update(
    window: &SettingsWindow,
    update: SettingsUpdate,
    font_family: &str,
    font_lists: &FontCatalogLists,
) -> bool {
    if let Some(dark) = update.system_dark {
        window.set_system_dark(dark);
    }
    if let Some(status) = update.status {
        window.set_status_message(status.into());
    }
    if let Some(diagnostics) = update.diagnostics {
        window.set_diagnostics(diagnostics.into());
    }
    if let Some(diagnostics_view) = update.diagnostics_view {
        apply_diagnostics_view(window, &diagnostics_view);
    }
    if let Some((enabled, mode)) = update.startup {
        window.set_startup_enabled(enabled);
        window.set_startup_mode(mode.as_id().into());
    }
    if update.font_id.is_some() || update.font_en_id.is_some() {
        let next_zh = update
            .font_id
            .unwrap_or_else(|| window.get_font_id().to_string());
        let next_en = update
            .font_en_id
            .unwrap_or_else(|| window.get_font_en_id().to_string());
        let same_family = window.get_font_family().as_str() == font_family;
        apply_settings_ui_font_props(
            window,
            &next_zh,
            &next_en,
            font_family,
            font_lists,
            same_family,
        );
    }
    if let Some(update_view) = update.update_view {
        apply_update_view(window, &update_view);
    }
    if let Some(font_manage) = update.font_manage {
        apply_font_manage_view(window, &font_manage);
    }
    if let Some(values) = update.values {
        populate_values(window, &values, font_lists);
    }
    if update.show {
        show_settings_window(window)
    } else {
        false
    }
}

fn apply_update_view(window: &SettingsWindow, update: &SettingsUpdateView) {
    window.set_update_managed(update.managed);
    window.set_update_checking(update.checking);
    window.set_update_downloading(update.downloading);
    window.set_update_ready(update.ready);
    window.set_update_launching(update.launching);
    window.set_update_progress(update.progress as f32 / 100.0);
    window.set_update_message(update.status.clone().into());
    window.set_update_version(update.latest_version.clone().into());
    window.set_update_source(update.source.clone().into());
    window.set_update_cnb_status(update.cnb_status.clone().into());
    window.set_update_github_status(update.github_status.clone().into());
    window.set_update_last_check(update.last_check_text.clone().into());
    window.set_update_notes(update.release_notes.clone().into());
    window.set_update_check_on_startup(update.check_on_startup);
    window.set_update_check_interval_hours(update.check_interval_hours as i32);
    window.set_update_notify_popup(update.notify_popup);
    window.set_update_route_mode(update.route_mode.clone().into());
}

fn apply_diagnostics_view(window: &SettingsWindow, view: &SettingsDiagnosticsView) {
    if !view.report.is_empty() {
        window.set_diagnostics(view.report.clone().into());
    }
    window.set_diag_version(view.version.clone().into());
    window.set_diag_pid(view.pid.clone().into());
    window.set_diag_memory(view.memory.clone().into());
    window.set_diag_privilege(view.privilege.clone().into());
    window.set_diag_uac(view.uac.clone().into());
    window.set_diag_guard(view.guard.clone().into());
    window.set_diag_explorer_pid(view.explorer_pid.clone().into());
    window.set_diag_startup(view.startup.clone().into());
    window.set_diag_dock_zh_font(view.dock_zh_font.clone().into());
    window.set_diag_dock_en_font(view.dock_en_font.clone().into());
    window.set_diag_compatibility(view.compatibility.clone().into());
    window.set_diag_shortcut(view.shortcut.clone().into());
    window.set_diag_exe_path(view.exe_path.clone().into());
    window.set_diag_config_path(view.config_path.clone().into());
    window.set_diag_log_dir(view.log_dir.clone().into());
}

fn create_notice_dialog(
    commands: &Sender<SettingsCommand>,
    font_id: &str,
    font_family: &str,
    theme: ThemeMode,
    system_dark: bool,
) -> Result<NoticeDialog, slint::PlatformError> {
    let dialog = NoticeDialog::new()?;
    dialog.set_font_id(font_id.into());
    dialog.set_font_family(font_family.into());
    dialog.set_theme(theme_id(theme).into());
    dialog.set_system_dark(system_dark);
    dialog.window().on_close_requested(|| {
        UI_STATE.with_borrow_mut(|slot| {
            if let Some(state) = slot.as_mut() {
                state.notice_open = false;
                state.maybe_quit_if_all_closed();
            }
        });
        slint::CloseRequestResponse::HideWindow
    });

    let weak = dialog.as_weak();
    let actions = commands.clone();
    dialog.on_action(move |action| match action.as_str() {
        "close" => {
            if let Some(dialog) = weak.upgrade() {
                let _ = dialog.hide();
            }
            UI_STATE.with_borrow_mut(|slot| {
                if let Some(state) = slot.as_mut() {
                    state.notice_open = false;
                    state.maybe_quit_if_all_closed();
                }
            });
        }
        "open-secpol" => {
            let _ = actions.send(SettingsCommand::OpenLocalSecurityPolicy);
        }
        "copy-command" => {
            let _ = actions.send(SettingsCommand::CopyNoticeCommand);
        }
        "install-update" => {
            let _ = actions.send(SettingsCommand::InstallUpdate);
            if let Some(dialog) = weak.upgrade() {
                let _ = dialog.hide();
            }
            UI_STATE.with_borrow_mut(|slot| {
                if let Some(state) = slot.as_mut() {
                    state.notice_open = false;
                    state.maybe_quit_if_all_closed();
                }
            });
        }
        "quit-dock" => {
            let _ = actions.send(SettingsCommand::QuitDock);
            let _ = slint::quit_event_loop();
        }
        _ => {}
    });
    Ok(dialog)
}

fn apply_notice_update(dialog: &NoticeDialog, dock_hwnd: isize, update: NoticeUpdate) {
    if let Some(theme) = update.theme {
        dialog.set_theme(theme_id(theme).into());
    }
    if let Some(dark) = update.system_dark {
        dialog.set_system_dark(dark);
    }
    if let Some(feedback) = update.feedback {
        dialog.set_feedback_message(feedback.into());
    }
    if let Some((current, latest)) = update.update_versions {
        dialog.set_update_current_version(current.into());
        dialog.set_update_latest_version(latest.into());
    }
    if let Some(source) = update.update_source {
        dialog.set_update_source(source.into());
    }
    if let Some(notes) = update.update_notes {
        dialog.set_update_notes(notes.into());
    }
    if let Some(kind) = update.kind {
        dialog.set_kind(kind.id().into());
    }
    if update.show {
        let kind =
            NoticeKind::parse(dialog.get_kind().as_str()).unwrap_or(NoticeKind::ElevatedWarning);
        let monitor = metrics_for_window(HWND(dock_hwnd as *mut _));
        let available_width = (monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0);
        let available_height = (monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0);
        dialog.set_available_width(available_width);
        dialog.set_available_height(available_height);
        let (target_w, target_h) = match kind {
            NoticeKind::BuiltinAdminApproval => (620.0_f32, 540.0_f32),
            NoticeKind::ElevatedWarning => (520.0_f32, 292.0_f32),
            NoticeKind::UpdateReady => (560.0_f32, 380.0_f32),
        };
        let size = slint::LogicalSize::new(
            target_w.min(available_width),
            target_h.min(available_height),
        );
        dialog.window().set_size(size);
        dialog.window().set_position(slint::PhysicalPosition::new(
            monitor.work.left
                + ((monitor.work.width() as f32 - size.width * monitor.dpi_scale) / 2.0) as i32,
            monitor.work.top
                + ((monitor.work.height() as f32 - size.height * monitor.dpi_scale) / 2.0) as i32,
        ));
        if !dialog.window().is_visible()
            && let Err(error) = dialog.show()
        {
            eprintln!("could not show notice dialog: {error}");
            return;
        }
        dialog.window().with_winit_window(|native| {
            if native.is_minimized() == Some(true) {
                native.set_minimized(false);
            }
            native.focus_window();
        });
    }
}

struct FontCatalogLists {
    zh_ids: Vec<String>,
    zh_labels: Vec<slint::SharedString>,
    en_ids: Vec<String>,
    en_labels: Vec<slint::SharedString>,
}

impl FontCatalogLists {
    fn from_catalog(catalog: &[FontCatalogEntry]) -> Self {
        let mut zh_ids = vec![SYSTEM_FONT_ID.to_string()];
        let mut zh_labels = vec!["系统默认（Segoe UI / 微软雅黑）".into()];
        let mut en_ids = vec![FOLLOW_ZH_FONT_ID.to_string(), SYSTEM_FONT_ID.to_string()];
        let mut en_labels = vec![
            "跟随中文字体（与上方中文保持一致）".into(),
            "系统默认（Segoe UI）".into(),
        ];

        for entry in catalog {
            if !entry.installed {
                continue;
            }
            if entry.language.supports_chinese() {
                zh_ids.push(entry.id.clone());
                zh_labels.push(entry.picker_label().into());
            }
            if entry.language.supports_english() {
                en_ids.push(entry.id.clone());
                en_labels.push(entry.picker_label().into());
            }
        }

        Self {
            zh_ids,
            zh_labels,
            en_ids,
            en_labels,
        }
    }

    fn zh_model(&self) -> slint::ModelRc<slint::SharedString> {
        Rc::new(slint::VecModel::from(self.zh_labels.clone())).into()
    }

    fn en_model(&self) -> slint::ModelRc<slint::SharedString> {
        Rc::new(slint::VecModel::from(self.en_labels.clone())).into()
    }

    fn zh_index(&self, id: &str) -> i32 {
        self.zh_ids
            .iter()
            .position(|candidate| candidate == id)
            .unwrap_or(0) as i32
    }

    fn en_index(&self, id: &str) -> i32 {
        self.en_ids
            .iter()
            .position(|candidate| candidate == id)
            .unwrap_or(0) as i32
    }

    fn zh_id_at(&self, index: i32) -> &str {
        self.zh_ids
            .get(index.max(0) as usize)
            .map(String::as_str)
            .unwrap_or(SYSTEM_FONT_ID)
    }

    fn en_id_at(&self, index: i32) -> &str {
        self.en_ids
            .get(index.max(0) as usize)
            .map(String::as_str)
            .unwrap_or(FOLLOW_ZH_FONT_ID)
    }
}

fn current_font_lists(fallback: &Arc<FontCatalogLists>) -> Arc<FontCatalogLists> {
    UI_STATE
        .with_borrow(|slot| slot.as_ref().map(|state| Arc::clone(&state.font_lists)))
        .unwrap_or_else(|| Arc::clone(fallback))
}

fn apply_font_catalog_to_window(
    window: &SettingsWindow,
    catalog: &[FontCatalogEntry],
    lists: &FontCatalogLists,
) {
    window.set_dock_zh_labels(lists.zh_model());
    window.set_dock_en_labels(lists.en_model());
    window.set_settings_zh_labels(lists.zh_model());
    window.set_settings_en_labels(lists.en_model());
    let rows: Vec<FontCatalogItem> = catalog
        .iter()
        .map(|entry| FontCatalogItem {
            id: entry.id.clone().into(),
            name: entry.name.clone().into(),
            badge: entry.language.badge().into(),
            installed: entry.installed,
        })
        .collect();
    window.set_font_library_items(Rc::new(slint::VecModel::from(rows)).into());
    window.set_dock_zh_index(lists.zh_index(window.get_dock_font().as_str()));
    window.set_dock_en_index(lists.en_index(window.get_dock_font_en().as_str()));
    window.set_settings_zh_index(lists.zh_index(window.get_font_id().as_str()));
    window.set_settings_en_index(lists.en_index(window.get_font_en_id().as_str()));
}

fn apply_font_manage_view(window: &SettingsWindow, view: &SettingsFontManageView) {
    window.set_font_manage_busy(view.busy);
    window.set_font_manage_active_id(view.active_id.clone().into());
    window.set_font_manage_progress(view.progress as f32 / 100.0);
    window.set_font_manage_status(view.status.clone().into());
    window.set_font_manage_requires_uac(view.requires_uac);
}

struct ResolvedFontPair {
    zh_id: String,
    en_id: String,
    primary_family: String,
    fallback_changed: bool,
}

struct FontManager {
    inner: Mutex<FontManagerState>,
}

#[derive(Default)]
struct FontManagerState {
    catalog: Vec<FontCatalogEntry>,
    collection: Option<slint::fontique_012::fontique::Collection>,
    default_hani_fallbacks: Vec<slint::fontique_012::fontique::FamilyId>,
    registered: HashMap<String, (slint::fontique_012::fontique::FamilyId, String)>,
    active_fallback_family: Option<slint::fontique_012::fontique::FamilyId>,
}

impl FontManager {
    fn new(catalog: Vec<FontCatalogEntry>) -> Self {
        Self {
            inner: Mutex::new(FontManagerState {
                catalog,
                ..FontManagerState::default()
            }),
        }
    }

    fn update_catalog(&self, catalog: Vec<FontCatalogEntry>) {
        let mut state = self.inner.lock().unwrap();
        state.catalog = catalog;
    }

    fn ensure_collection(state: &mut FontManagerState) -> bool {
        if state.collection.is_some() {
            return true;
        }
        use slint::fontique_012::fontique::{Collection, CollectionOptions, FallbackKey, Script};
        let mut collection = Collection::new(CollectionOptions {
            shared: true,
            system_fonts: true,
        });
        let hani_key = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
        let default_hani_fallbacks: Vec<_> = collection.fallback_families(hani_key).collect();
        if slint::fontique_012::set_shared_collection(collection.clone()).is_err() {
            return false;
        }
        state.default_hani_fallbacks = default_hani_fallbacks;
        state.collection = Some(collection);
        true
    }

    fn register_entry(
        state: &mut FontManagerState,
        entry: &FontCatalogEntry,
    ) -> Option<(slint::fontique_012::fontique::FamilyId, String)> {
        if let Some(cached) = state.registered.get(&entry.id) {
            return Some(cached.clone());
        }
        let collection = state.collection.as_mut()?;
        let paths = resolve_font_files(entry);
        let mut first_family = None;
        for path in paths {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let registered = collection.register_fonts(
                slint::fontique_012::fontique::Blob::new(Arc::new(bytes)),
                None,
            );
            if first_family.is_none() {
                first_family = registered.first().map(|(fid, _)| *fid);
            }
        }
        let fid = collection.family_id(&entry.family).or(first_family)?;
        let family_name = collection
            .family_name(fid)
            .map(str::to_string)
            .unwrap_or_else(|| entry.family.clone());
        let info = (fid, family_name);
        state.registered.insert(entry.id.clone(), info.clone());
        Some(info)
    }

    fn apply_pair(&self, requested_zh: &str, requested_en: &str) -> ResolvedFontPair {
        use slint::fontique_012::fontique::{FallbackKey, Script};

        let zh_req = normalize_font_id(requested_zh);
        let en_req = normalize_en_font_id(requested_en);
        let mut state = self.inner.lock().unwrap();
        let has_collection = Self::ensure_collection(&mut state);

        let mut zh_id = SYSTEM_FONT_ID.to_string();
        let mut zh_info: Option<(slint::fontique_012::fontique::FamilyId, String)> = None;
        if zh_req != SYSTEM_FONT_ID
            && let Some(entry) = find_font_by_id(&state.catalog, &zh_req).cloned()
            && entry.language.supports_chinese()
            && has_collection
            && let Some(info) = Self::register_entry(&mut state, &entry)
        {
            zh_id = entry.id.clone();
            zh_info = Some(info);
        }

        let target_fid = zh_info.as_ref().map(|(fid, _)| *fid);
        let fallback_changed = target_fid != state.active_fallback_family;
        if fallback_changed {
            let mut fallbacks = Vec::with_capacity(1 + state.default_hani_fallbacks.len());
            if let Some(fid) = target_fid {
                fallbacks.push(fid);
            }
            for &default_fid in &state.default_hani_fallbacks {
                if !fallbacks.contains(&default_fid) {
                    fallbacks.push(default_fid);
                }
            }
            if let Some(collection) = state.collection.as_mut() {
                let hani_key = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
                collection.set_fallbacks(hani_key, fallbacks.into_iter());
                state.active_fallback_family = target_fid;
            }
        }

        let (en_id, primary_family) = if en_req == FOLLOW_ZH_FONT_ID {
            (
                FOLLOW_ZH_FONT_ID.to_string(),
                zh_info
                    .map(|(_, name)| name)
                    .unwrap_or_else(|| "Segoe UI".to_string()),
            )
        } else if en_req == SYSTEM_FONT_ID {
            (SYSTEM_FONT_ID.to_string(), "Segoe UI".to_string())
        } else if let Some(entry) = find_font_by_id(&state.catalog, &en_req).cloned()
            && entry.language.supports_english()
            && has_collection
            && let Some((_, en_family)) = Self::register_entry(&mut state, &entry)
        {
            (entry.id.clone(), en_family)
        } else {
            (SYSTEM_FONT_ID.to_string(), "Segoe UI".to_string())
        };

        ResolvedFontPair {
            zh_id,
            en_id,
            primary_family,
            fallback_changed,
        }
    }
}

fn apply_settings_ui_font_props(
    window: &SettingsWindow,
    font_id: &str,
    font_en_id: &str,
    font_family: &str,
    lists: &FontCatalogLists,
    nudge_relayout: bool,
) {
    window.set_font_id(font_id.into());
    window.set_font_en_id(font_en_id.into());
    window.set_settings_zh_index(lists.zh_index(font_id));
    window.set_settings_en_index(lists.en_index(font_en_id));
    if nudge_relayout {
        window.set_font_family("".into());
        let weak = window.as_weak();
        let family = font_family.to_string();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(window) = weak.upgrade() {
                window.set_font_family(family.into());
            }
        });
    } else {
        window.set_font_family(font_family.into());
    }
}

fn apply_notice_font_family(dialog: &NoticeDialog, font_family: &str, nudge_relayout: bool) {
    if nudge_relayout {
        dialog.set_font_family("".into());
        let weak = dialog.as_weak();
        let family = font_family.to_string();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(dialog) = weak.upgrade() {
                dialog.set_font_family(family.into());
            }
        });
    } else {
        dialog.set_font_family(font_family.into());
    }
}

fn apply_settings_font_selection(
    window: &SettingsWindow,
    req_zh: &str,
    req_en: &str,
    lists: &FontCatalogLists,
    manager: &FontManager,
    commands: &Sender<SettingsCommand>,
) {
    let prev_family = window.get_font_family().to_string();
    let resolved = manager.apply_pair(req_zh, req_en);
    let nudge = resolved.fallback_changed && resolved.primary_family == prev_family;
    apply_settings_ui_font_props(
        window,
        &resolved.zh_id,
        &resolved.en_id,
        &resolved.primary_family,
        lists,
        nudge,
    );
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.font_id = resolved.zh_id.clone();
            state.font_en_id = resolved.en_id.clone();
            state.font_family = resolved.primary_family.clone();
            if let Some(dialog) = state.notice.as_ref() {
                dialog.set_font_id(state.font_id.clone().into());
                apply_notice_font_family(dialog, &state.font_family, nudge);
            }
        }
    });
    window.set_status_message("已保存设置窗口字体设置。".into());
    let _ = commands.send(SettingsCommand::SetFonts {
        zh_id: resolved.zh_id,
        en_id: resolved.en_id,
    });
}

fn startup_choice_from_window(weak: &slint::Weak<SettingsWindow>) -> StartupChoice {
    weak.upgrade()
        .map(|window| StartupChoice::from_id(window.get_startup_mode().as_str()))
        .unwrap_or(StartupChoice::Task)
}

fn populate_dock_font_fields(
    window: &SettingsWindow,
    values: &SettingsValues,
    lists: &FontCatalogLists,
) {
    let zh = &values.appearance.dock_font;
    let en = &values.appearance.dock_font_en;
    window.set_dock_font(zh.as_id().into());
    window.set_dock_font_en(en.as_id().into());
    window.set_dock_zh_index(lists.zh_index(zh.as_id()));
    window.set_dock_en_index(lists.en_index(en.as_id()));
}

fn populate_values(window: &SettingsWindow, values: &SettingsValues, lists: &FontCatalogLists) {
    let appearance = &values.appearance;
    let behavior = &values.behavior;
    let motion = &values.motion;
    window.set_system_dark(!prefers_light_theme());
    window.set_theme(theme_id(appearance.theme).into());
    window.set_accent(accent_id(appearance.accent).into());
    window.set_layer(layer_id(appearance.layer).into());
    populate_dock_font_fields(window, values, lists);
    window.set_icon_size(appearance.icon_size);
    window.set_spacing(appearance.spacing);
    window.set_dock_padding(appearance.padding);
    window.set_corner_radius(appearance.corner_radius);
    window.set_dock_opacity(appearance.opacity * 100.0);
    window.set_frosted_glass(appearance.frosted_glass);
    window.set_gpu_acceleration(appearance.gpu_acceleration);
    window.set_edge_margin(appearance.edge_margin);
    window.set_monitor_offset(values.monitor.offset);
    window.set_magnification(behavior.magnification);
    window.set_launch_animation(behavior.launch_animation);
    window.set_show_tooltips(behavior.show_tooltips);
    window.set_show_running_indicator(behavior.show_running_indicator);
    window.set_motion_enabled(motion.enabled);
    window.set_respect_reduced_motion(motion.respect_reduced_motion);
    window.set_hover_preset(motion.hover_preset.id().into());
    window.set_launch_preset(motion.launch_preset.id().into());
    window.set_max_scale(motion.max_scale);
    window.set_range_slots(motion.range_slots);
    window.set_hover_ms(motion.hover_ms as i32);
    window.set_elasticity(motion.elasticity * 100.0);
}

fn values_from_window(window: &SettingsWindow, previous: &SettingsValues) -> SettingsValues {
    let mut values = previous.clone();
    values.appearance.theme = match window.get_theme().as_str() {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => ThemeMode::System,
    };
    values.appearance.accent = match window.get_accent().as_str() {
        "teal" => AccentColor::Teal,
        "violet" => AccentColor::Violet,
        "orange" => AccentColor::Orange,
        "pink" => AccentColor::Pink,
        _ => AccentColor::Blue,
    };
    values.appearance.layer = match window.get_layer().as_str() {
        "dynamic" => DockLayer::Dynamic,
        "topmost" => DockLayer::Topmost,
        _ => DockLayer::Desktop,
    };
    values.appearance.dock_font = DockFont::from_id(window.get_dock_font().as_str());
    values.appearance.dock_font_en = DockFont::from_en_id(window.get_dock_font_en().as_str());
    values.appearance.icon_size = window.get_icon_size();
    values.appearance.spacing = window.get_spacing();
    values.appearance.padding = window.get_dock_padding();
    values.appearance.corner_radius = window.get_corner_radius();
    values.appearance.opacity = window.get_dock_opacity() / 100.0;
    values.appearance.frosted_glass = window.get_frosted_glass();
    values.appearance.gpu_acceleration = window.get_gpu_acceleration();
    values.appearance.edge_margin = window.get_edge_margin();
    values.behavior.magnification = window.get_magnification();
    values.behavior.launch_animation = window.get_launch_animation();
    values.behavior.show_tooltips = window.get_show_tooltips();
    values.behavior.show_running_indicator = window.get_show_running_indicator();
    values.motion.enabled = window.get_motion_enabled();
    values.motion.respect_reduced_motion = window.get_respect_reduced_motion();
    values.motion.hover_preset =
        HoverPreset::from_id(window.get_hover_preset().as_str()).unwrap_or_default();
    values.motion.launch_preset =
        LaunchPreset::from_id(window.get_launch_preset().as_str()).unwrap_or_default();
    values.motion.max_scale = window.get_max_scale();
    values.motion.range_slots = window.get_range_slots();
    values.motion.hover_ms = window.get_hover_ms().max(0) as u32;
    values.motion.elasticity = window.get_elasticity() / 100.0;
    values.monitor.offset = window.get_monitor_offset();
    values.normalize();
    values
}

fn theme_id(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::System => "system",
        ThemeMode::Light => "light",
        ThemeMode::Dark => "dark",
    }
}

fn accent_id(accent: AccentColor) -> &'static str {
    match accent {
        AccentColor::Blue => "blue",
        AccentColor::Teal => "teal",
        AccentColor::Violet => "violet",
        AccentColor::Orange => "orange",
        AccentColor::Pink => "pink",
    }
}

fn layer_id(layer: DockLayer) -> &'static str {
    match layer {
        DockLayer::Desktop => "desktop",
        DockLayer::Dynamic => "dynamic",
        DockLayer::Topmost => "topmost",
    }
}

#[cfg(test)]
mod update_view_tests {
    use super::*;

    #[test]
    fn about_page_and_notice_dialog_initialize_and_update() {
        let window = SettingsWindow::new().expect("settings component should initialize");
        window.set_app_version(env!("CARGO_PKG_VERSION").into());
        let mut snapshot = SettingsUpdateView {
            managed: true,
            latest_version: env!("CARGO_PKG_VERSION").into(),
            status: format!("当前已是最新版本 v{}。", env!("CARGO_PKG_VERSION")),
            check_on_startup: true,
            check_interval_hours: 6,
            notify_popup: true,
            route_mode: "smart".into(),
            ..Default::default()
        };
        apply_update_view(&window, &snapshot);
        assert!(window.get_update_managed());
        assert_eq!(window.get_app_version().as_str(), env!("CARGO_PKG_VERSION"));
        assert!(!window.get_update_checking());
        assert!(window.get_update_check_on_startup());
        assert_eq!(window.get_update_check_interval_hours(), 6);
        assert!(window.get_update_notify_popup());
        assert_eq!(window.get_update_route_mode().as_str(), "smart");

        snapshot.checking = true;
        snapshot.status = "正在检查更新…".into();
        apply_update_view(&window, &snapshot);
        assert!(window.get_update_checking());
        assert_eq!(window.get_update_message().as_str(), "正在检查更新…");

        snapshot.checking = false;
        snapshot.downloading = true;
        snapshot.progress = 42;
        snapshot.latest_version = "0.5.0".into();
        snapshot.source = "CNB".into();
        apply_update_view(&window, &snapshot);
        assert!(window.get_update_downloading());
        assert_eq!(window.get_update_version().as_str(), "0.5.0");
        assert_eq!(window.get_update_source().as_str(), "CNB");
        assert!((window.get_update_progress() - 0.42).abs() < 0.001);

        snapshot.downloading = false;
        snapshot.ready = true;
        snapshot.progress = 100;
        apply_update_view(&window, &snapshot);
        assert!(!window.get_update_downloading());
        assert!(window.get_update_ready());

        snapshot.ready = false;
        snapshot.launching = true;
        apply_update_view(&window, &snapshot);
        assert!(window.get_update_launching());

        // Switch UI to About page and confirm all properties bind cleanly.
        window.set_page(5);
        assert_eq!(window.get_page(), 5);

        let diag = SettingsDiagnosticsView {
            version: env!("CARGO_PKG_VERSION").into(),
            pid: "1234".into(),
            memory: "12.5 MiB".into(),
            privilege: "普通用户权限".into(),
            uac: "已开启".into(),
            guard: "运行中".into(),
            explorer_pid: "4321".into(),
            startup: "已启用".into(),
            dock_zh_font: "Windows 系统字体".into(),
            dock_en_font: "Windows 系统字体（Segoe UI）".into(),
            compatibility: "未设置".into(),
            shortcut: r"C:\Glide-Dock.lnk".into(),
            exe_path: r"C:\Program Files\Glide-Dock\glide-dock.exe".into(),
            config_path: r"C:\Users\me\AppData\Roaming\Glide-Dock\config.json".into(),
            log_dir: r"C:\Users\me\AppData\Local\Glide-Dock\logs".into(),
            report: "版本：0.4.6\n".into(),
        };
        apply_diagnostics_view(&window, &diag);
        window.set_page(4);
        assert_eq!(window.get_page(), 4);
        assert_eq!(window.get_diag_pid().as_str(), "1234");
        assert_eq!(window.get_diag_memory().as_str(), "12.5 MiB");
        assert_eq!(window.get_diag_guard().as_str(), "运行中");

        let catalog = load_font_catalog();
        let lists = FontCatalogLists::from_catalog(&catalog);
        assert!(
            lists
                .zh_labels
                .iter()
                .all(|label| !label.contains("MB") && !label.contains("KB"))
        );
        apply_font_catalog_to_window(&window, &catalog, &lists);
        apply_font_manage_view(
            &window,
            &SettingsFontManageView {
                busy: false,
                active_id: String::new(),
                progress: 0,
                status: "可从 Release 下载".into(),
                requires_uac: true,
            },
        );
        assert!(window.get_font_manage_requires_uac());
        let initial = SettingsValues::default();
        populate_values(&window, &initial, &lists);
        assert_eq!(window.get_dock_font().as_str(), "system");
        assert_eq!(window.get_dock_font_en().as_str(), "system");
        assert_eq!(window.get_dock_zh_index(), 0);
        assert_eq!(window.get_dock_en_index(), 1);

        window.set_dock_font("noto-sans-sc".into());
        window.set_dock_font_en("open-runde".into());
        let updated = values_from_window(&window, &initial);
        assert_eq!(
            updated.appearance.dock_font,
            DockFont::from_id("noto-sans-sc")
        );
        assert_eq!(
            updated.appearance.dock_font_en,
            DockFont::from_en_id("open-runde")
        );
        populate_values(&window, &updated, &lists);
        assert!(window.get_dock_zh_index() > 0);
        assert!(window.get_dock_en_index() > 1);

        let dialog = NoticeDialog::new().expect("notice dialog should initialize");
        dialog.set_font_family("Open Runde".into());
        assert_eq!(dialog.get_font_family().as_str(), "Open Runde");
        dialog.set_kind(NoticeKind::BuiltinAdminApproval.id().into());
        assert!(dialog.get_builtin_mode());
        assert_eq!(
            dialog.get_dialog_title().as_str(),
            "建议开启内置管理员审批模式"
        );

        dialog.set_kind(NoticeKind::ElevatedWarning.id().into());
        assert!(!dialog.get_builtin_mode());
        assert_eq!(dialog.get_dialog_title().as_str(), "检测到管理员权限");

        apply_notice_update(
            &dialog,
            0,
            NoticeUpdate {
                kind: Some(NoticeKind::UpdateReady),
                update_versions: Some(("0.4.6".into(), "0.5.0".into())),
                update_source: Some("线路 CNB".into()),
                update_notes: Some("• 修复更新下载".into()),
                ..Default::default()
            },
        );
        assert_eq!(dialog.get_dialog_title().as_str(), "发现新版本");
        assert_eq!(dialog.get_update_current_version().as_str(), "0.4.6");
        assert_eq!(dialog.get_update_latest_version().as_str(), "0.5.0");
        assert_eq!(dialog.get_update_source().as_str(), "线路 CNB");
    }
}
