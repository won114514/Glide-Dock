//! On-demand Slint UI process for Glide-Dock (`SettingsWindow` and `NoticeDialog`).
//!
//! Keeping Slint, Winit, Parley, ICU, and Noto Sans SC isolated inside this
//! short-lived child process keeps `glide-dock.exe` completely free of UI
//! framework and font overhead while idle, and releases all UI resources back
//! to Windows as soon as the window closes.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::Read;
use std::process::ExitCode;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dock_core::LockRecover;
use dock_core::fonts::FontCatalogEntry;
use dock_core::settings_ipc::{
    DockToUiEvent, HotkeyStatusView, NoticeKind, NoticeUpdate, SettingsCommand,
    SettingsDiagnosticsView, SettingsFontManageView, SettingsUpdateView, SettingsValues,
    StartupChoice, UiBootstrap, UiLaunchMode,
};
use dock_core::theme::ThemeMode;
use dock_platform_windows::fonts::load_font_catalog;
use dock_platform_windows::{ComGuard, prefers_light_theme};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

mod fonts;
mod ipc;
mod notice;
#[cfg(any(debug_assertions, feature = "preview"))]
mod preview;
mod settings_window;

use fonts::{
    FontCatalogLists, FontManager, ResolvedFontPair, apply_font_catalog_to_window_with_selection,
    apply_notice_font_family,
};
use notice::{apply_notice_update, create_notice_dialog};
use settings_window::{
    SettingsWindowInit, apply_settings_update, create_settings_window, show_settings_window,
};

slint::include_modules!();

thread_local! {
    static UI_STATE: RefCell<Option<UiAppState>> = const { RefCell::new(None) };
}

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
    selected_font_ids: HashSet<String>,
    diagnostics_view: SettingsDiagnosticsView,
    toggle_hotkey_status: HotkeyStatusView,
    pin_hotkey_status: HotkeyStatusView,
    app_version: String,
    startup_enabled: bool,
    startup_mode: StartupChoice,
    live_timer: slint::Timer,
    live_timer_running: bool,
}

impl UiAppState {
    fn sync_live_timer(&mut self) {
        let needs_live = self.settings_open
            && self
                .settings
                .as_ref()
                .is_some_and(|window| matches!(window.get_page(), 4 | 5));
        if needs_live {
            if !self.live_timer_running {
                self.live_timer
                    .start(slint::TimerMode::Repeated, Duration::from_secs(2), || {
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
                                    let _ =
                                        state.commands.send(SettingsCommand::RefreshDiagnostics);
                                }
                                5 => {
                                    let _ = state
                                        .commands
                                        .send(SettingsCommand::CheckForUpdatesIfNeeded);
                                }
                                _ => {}
                            }
                        });
                    });
                self.live_timer_running = true;
            }
        } else if self.live_timer_running {
            self.live_timer.stop();
            self.live_timer_running = false;
        }
    }

    fn maybe_quit_if_all_closed(&self) {
        if !self.settings_open && !self.notice_open {
            ipc::close_ipc_window();
            let _ = slint::quit_event_loop();
        }
    }

    fn create_window(
        &self,
        initial: &SettingsValues,
        system_dark: bool,
        update_view: &SettingsUpdateView,
    ) -> Result<SettingsWindow, slint::PlatformError> {
        create_settings_window(&SettingsWindowInit {
            dock_hwnd: self.dock_hwnd,
            commands: &self.commands,
            latest_values: &self.latest_values,
            initial,
            app_version: &self.app_version,
            startup_enabled: self.startup_enabled,
            startup_mode: self.startup_mode,
            font_id: &self.font_id,
            font_en_id: &self.font_en_id,
            font_family: &self.font_family,
            font_catalog: &self.font_catalog,
            font_lists: &self.font_lists,
            font_manager: &self.font_manager,
            font_manage: &self.font_manage,
            system_dark,
            update_view,
            diagnostics_view: &self.diagnostics_view,
            toggle_hotkey_status: &self.toggle_hotkey_status,
            pin_hotkey_status: &self.pin_hotkey_status,
        })
    }
}

pub(crate) fn on_settings_closed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            if let Some(window) = state.settings.as_ref() {
                window.set_toggle_hotkey_recording(false);
                window.set_pin_hotkey_recording(false);
            }
            let _ = state.commands.send(SettingsCommand::SuspendHotkeys(false));
            state.settings_open = false;
            state.sync_live_timer();
            state.maybe_quit_if_all_closed();
        }
    });
}

pub(crate) fn on_notice_closed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.notice_open = false;
            state.maybe_quit_if_all_closed();
        }
    });
}

pub(crate) fn on_settings_page_changed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            if let Some(window) = state.settings.as_ref()
                && window.get_page() != 2
                && (window.get_toggle_hotkey_recording() || window.get_pin_hotkey_recording())
            {
                window.set_toggle_hotkey_recording(false);
                window.set_pin_hotkey_recording(false);
                let _ = state.commands.send(SettingsCommand::SuspendHotkeys(false));
            }
            state.sync_live_timer();
        }
    });
}

pub(crate) fn on_font_toggle_select(id: &str) {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        if state.font_manage.busy {
            return;
        }
        let normalized = dock_core::normalize_font_id(id);
        if !state.selected_font_ids.remove(&normalized) {
            state.selected_font_ids.insert(normalized);
        }
        if let Some(window) = state.settings.as_ref() {
            apply_font_catalog_to_window_with_selection(
                window,
                &state.font_catalog,
                &state.font_lists,
                &state.selected_font_ids,
            );
        }
    });
}

pub(crate) fn on_font_clear_selection() {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        if state.font_manage.busy {
            return;
        }
        state.selected_font_ids.clear();
        if let Some(window) = state.settings.as_ref() {
            apply_font_catalog_to_window_with_selection(
                window,
                &state.font_catalog,
                &state.font_lists,
                &state.selected_font_ids,
            );
        }
    });
}

pub(crate) fn on_font_batch_download() {
    UI_STATE.with_borrow(|slot| {
        let Some(state) = slot.as_ref() else {
            return;
        };
        if state.font_manage.busy {
            return;
        }
        let ids: Vec<String> = state
            .font_catalog
            .iter()
            .filter(|entry| !entry.installed && state.selected_font_ids.contains(&entry.id))
            .map(|entry| entry.id.clone())
            .collect();
        if !ids.is_empty() {
            let _ = state.commands.send(SettingsCommand::DownloadFonts(ids));
        }
    });
}

pub(crate) fn on_font_batch_remove() {
    UI_STATE.with_borrow(|slot| {
        let Some(state) = slot.as_ref() else {
            return;
        };
        if state.font_manage.busy {
            return;
        }
        let ids: Vec<String> = state
            .font_catalog
            .iter()
            .filter(|entry| entry.installed && state.selected_font_ids.contains(&entry.id))
            .map(|entry| entry.id.clone())
            .collect();
        if !ids.is_empty() {
            let _ = state.commands.send(SettingsCommand::RemoveFonts(ids));
        }
    });
}

pub(crate) fn current_font_lists(fallback: &Arc<FontCatalogLists>) -> Arc<FontCatalogLists> {
    UI_STATE
        .with_borrow(|slot| slot.as_ref().map(|state| Arc::clone(&state.font_lists)))
        .unwrap_or_else(|| Arc::clone(fallback))
}

pub(crate) fn apply_ui_font_state(resolved: &ResolvedFontPair, nudge: bool) {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.font_id = resolved.zh_id.clone();
            state.font_en_id = resolved.en_id.clone();
            state.font_family = resolved.primary_family.clone();
            if let Some(dialog) = state.notice.as_ref() {
                apply_notice_font_family(dialog, &state.font_family, nudge);
            }
        }
    });
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(any(debug_assertions, feature = "preview"))]
    {
        if args.iter().any(|arg| arg == "--selftest") {
            return run_selftest();
        }
        if let Some(dir) = parse_render_preview_dir(&args) {
            if let Err(error) = preview::render_settings_previews(std::path::Path::new(&dir)) {
                eprintln!("failed to render settings previews: {error}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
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
    ipc::init_ipc_globals(dock_hwnd_arg);

    let font_catalog = if boot.available_fonts.is_empty() {
        load_font_catalog()
    } else {
        boot.available_fonts.clone()
    };
    let font_lists = Arc::new(FontCatalogLists::from_catalog(&font_catalog));
    let font_manager = Arc::new(FontManager::new(font_catalog.clone()));
    let resolved_fonts = font_manager.apply_pair(&boot.font_id, &boot.font_en_id);
    let cmd_tx = ipc::spawn_ipc_threads(dock_hwnd_arg);

    let latest_values = Arc::new(Mutex::new(boot.values.clone()));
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
        font_catalog,
        font_lists,
        font_manager,
        font_manage: boot.font_manage.clone(),
        selected_font_ids: HashSet::new(),
        diagnostics_view: boot.diagnostics_view.clone(),
        toggle_hotkey_status: boot.toggle_hotkey_status.clone(),
        pin_hotkey_status: boot.pin_hotkey_status.clone(),
        app_version: boot.app_version.clone(),
        startup_enabled: boot.startup_enabled,
        startup_mode: boot.startup_mode,
        live_timer: slint::Timer::default(),
        live_timer_running: false,
    };

    match boot.mode {
        UiLaunchMode::Settings => {
            let Ok(window) = state.create_window(&boot.values, boot.system_dark, &boot.update_view)
            else {
                return ExitCode::FAILURE;
            };
            if show_settings_window(&window) {
                state.settings_open = true;
            }
            state.settings = Some(window);
            state.sync_live_timer();
        }
        UiLaunchMode::Notice(kind) => {
            let Ok(dialog) = create_notice_dialog(
                &state.commands,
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

#[cfg(any(debug_assertions, feature = "preview"))]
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

#[cfg(any(debug_assertions, feature = "preview"))]
fn parse_render_preview_dir(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--render-preview" {
            let dir = iter
                .next()
                .filter(|value| !value.starts_with('-'))
                .cloned()
                .unwrap_or_else(|| "preview".to_string());
            return Some(dir);
        }
    }
    None
}

pub(crate) fn handle_dock_event(event: DockToUiEvent) {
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
                let was_busy = state.font_manage.busy;
                if let Some(font_manage) = update.font_manage.as_ref() {
                    state.font_manage = font_manage.clone();
                    if was_busy && !state.font_manage.busy && update.available_fonts.is_some() {
                        state.selected_font_ids.clear();
                    }
                }
                if let Some(catalog) = update.available_fonts.take() {
                    state.font_catalog = catalog.clone();
                    state
                        .selected_font_ids
                        .retain(|id| catalog.iter().any(|entry| &entry.id == id));
                    state.font_lists = Arc::new(FontCatalogLists::from_catalog(&catalog));
                    state.font_manager.update_catalog(catalog.clone());
                    if let Some(window) = state.settings.as_ref() {
                        apply_font_catalog_to_window_with_selection(
                            window,
                            &catalog,
                            &state.font_lists,
                            &state.selected_font_ids,
                        );
                    }
                }
                if let Some(diagnostics_view) = update.diagnostics_view.as_ref() {
                    state.diagnostics_view = diagnostics_view.clone();
                }
                if let Some(status) = update.toggle_hotkey_status.as_ref() {
                    state.toggle_hotkey_status = status.clone();
                }
                if let Some(status) = update.pin_hotkey_status.as_ref() {
                    state.pin_hotkey_status = status.clone();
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
                    *state.latest_values.lock_recover() = values.clone();
                }
                if state.settings.is_none() && update.show {
                    let values = update
                        .values
                        .clone()
                        .unwrap_or_else(|| state.latest_values.lock_recover().clone());
                    let view = update.update_view.clone().unwrap_or_default();
                    let sys_dark = update.system_dark.unwrap_or_else(|| !prefers_light_theme());
                    if let Ok(window) = state.create_window(&values, sys_dark, &view) {
                        state.settings = Some(window);
                    }
                }
                if let Some(window) = state.settings.as_ref()
                    && apply_settings_update(window, update, &state.font_family, &state.font_lists)
                {
                    state.settings_open = true;
                }
                state.sync_live_timer();
            }
            DockToUiEvent::UpdateNotice(update) => {
                if state.notice.is_none() && update.show {
                    let theme = update.theme.unwrap_or(ThemeMode::System);
                    let sys_dark = update.system_dark.unwrap_or_else(|| !prefers_light_theme());
                    if let Ok(dialog) =
                        create_notice_dialog(&state.commands, &state.font_family, theme, sys_dark)
                    {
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

#[cfg(test)]
mod update_view_tests {
    use dock_core::models::DockFont;
    use dock_core::settings_ipc::ReleaseRouteMode;

    use super::*;
    use crate::fonts::{apply_font_catalog_to_window, apply_font_manage_view};
    use crate::settings_window::{
        apply_diagnostics_view, apply_hotkey_statuses, apply_update_view,
        build_hotkey_binding_from_event, parse_slint_hotkey_vk, populate_values,
        values_from_window,
    };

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
            route_mode: ReleaseRouteMode::Smart,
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

        let catalog = vec![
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
                sha256: "a".repeat(64),
                total_bytes: 16_000_000,
                installed: true,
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
                archive_bytes: 1_200_000,
                sha256: "b".repeat(64),
                total_bytes: 2_400_000,
                installed: true,
            },
        ];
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
                status: "可从云端下载".into(),
                requires_uac: true,
                can_cancel: false,
                catalog_loading: false,
                catalog_tag: "v1.0.0".into(),
                catalog_source: "CNB（25 ms）".into(),
                catalog_error: String::new(),
            },
        );
        assert!(window.get_font_manage_requires_uac());
        assert_eq!(window.get_font_catalog_tag().as_str(), "v1.0.0");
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

        // Verify Behavior page properties & hotkey status sync.
        window.set_page(2);
        assert_eq!(window.get_page(), 2);
        apply_hotkey_statuses(
            &window,
            Some(&HotkeyStatusView {
                active: true,
                status: "已生效：Ctrl + Alt + D".into(),
            }),
            Some(&HotkeyStatusView {
                active: false,
                status: "已停用".into(),
            }),
        );
        assert!(window.get_toggle_hotkey_active());
        assert_eq!(
            window.get_toggle_hotkey_status().as_str(),
            "已生效：Ctrl + Alt + D"
        );
        assert!(!window.get_pin_hotkey_active());

        window.set_auto_hide(true);
        window.set_auto_hide_mode("smart".into());
        window.set_auto_hide_delay_ms(600);
        window.set_edge_reveal(false);
        window.set_yield_to_fullscreen(false);
        window.set_locked(true);
        window.set_focus_running_window(false);
        let behavior_updated = values_from_window(&window, &initial);
        assert!(behavior_updated.behavior.auto_hide);
        assert_eq!(
            behavior_updated.behavior.auto_hide_mode,
            dock_core::models::AutoHideMode::Smart
        );
        assert_eq!(behavior_updated.behavior.auto_hide_delay_ms, 600);
        assert!(!behavior_updated.behavior.edge_reveal);
        assert!(!behavior_updated.behavior.yield_to_fullscreen);
        assert!(behavior_updated.behavior.locked);
        assert!(!behavior_updated.behavior.focus_running_window);

        assert_eq!(parse_slint_hotkey_vk("\x04"), Some(0x44));
        assert_eq!(parse_slint_hotkey_vk("!"), Some(0x31));
        assert!(build_hotkey_binding_from_event("d", false, false, false, false, false).is_none());
        let f5 = build_hotkey_binding_from_event(
            &String::from(char::from(slint::platform::Key::F5)),
            false,
            false,
            false,
            false,
            false,
        )
        .expect("standalone function key should bind");
        assert_eq!(f5.key, 0x74);
        let chord = build_hotkey_binding_from_event("\x04", true, true, false, false, false)
            .expect("Ctrl+Alt+D should parse from control char");
        assert_eq!(chord.format_label(), "Ctrl + Alt + D");
    }
}
