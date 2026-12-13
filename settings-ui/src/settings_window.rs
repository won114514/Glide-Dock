//! SettingsWindow construction, bidirectional Slint state mapping, and action callbacks.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use dock_core::models::{
    AutoHideMode, BackgroundStyle, DockFont, DockLayer, HotkeyBinding, HotkeyModifiers,
    HoverPreset, LaunchPreset,
};
use dock_core::settings_ipc::{
    HotkeyStatusView, ReleaseRouteMode, SettingsCommand, SettingsDiagnosticsView, SettingsUpdate,
    SettingsUpdateView, SettingsValues, StartupChoice,
};
use dock_core::theme::{AccentColor, ThemeMode};
use dock_core::{ConfigExportKind, FontCatalogEntry, LockRecover};
use dock_platform_windows::{
    HotkeyKeyboardSample, animations_enabled, apply_dwm_window_chrome, metrics_for_window,
    pick_open_path, pick_save_path, prefers_light_theme,
};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::core::w;

use crate::SettingsWindow;
use crate::fonts::{
    FontCatalogLists, apply_font_pickers_to_settings_window, apply_settings_font_family,
};

pub(crate) struct SettingsWindowInit<'a> {
    pub(crate) dock_hwnd: isize,
    pub(crate) commands: &'a Sender<SettingsCommand>,
    pub(crate) latest_values: &'a Arc<Mutex<SettingsValues>>,
    pub(crate) initial: &'a SettingsValues,
    pub(crate) app_version: &'a str,
    pub(crate) config_dir: &'a str,
    pub(crate) startup_enabled: bool,
    pub(crate) startup_mode: StartupChoice,
    pub(crate) store: bool,
    pub(crate) font_family: &'a str,
    pub(crate) font_catalog: &'a [FontCatalogEntry],
    pub(crate) font_lists: &'a Arc<FontCatalogLists>,
    pub(crate) system_dark: bool,
    pub(crate) update_view: &'a SettingsUpdateView,
    pub(crate) diagnostics_view: &'a SettingsDiagnosticsView,
    pub(crate) toggle_hotkey_status: &'a HotkeyStatusView,
}

pub(crate) fn create_settings_window(
    init: &SettingsWindowInit<'_>,
) -> Result<SettingsWindow, slint::PlatformError> {
    let window = SettingsWindow::new()?;
    let monitor = metrics_for_window(HWND(init.dock_hwnd as *mut _));
    window.set_available_width((monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_available_height((monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_app_version(init.app_version.into());
    window.set_system_dark(init.system_dark);
    window.set_system_animations(animations_enabled());
    apply_font_pickers_to_settings_window(&window, init.font_catalog, init.font_lists);
    populate_values(&window, init.initial, init.font_lists);
    window.set_startup_enabled(init.startup_enabled);
    window.set_startup_mode(init.startup_mode.as_id().into());
    window.set_store_build(init.store);
    apply_settings_font_family(&window, init.font_family, false);
    window.set_error_toast("".into());
    apply_diagnostics_view(&window, init.diagnostics_view);
    apply_update_view(&window, init.update_view);
    apply_hotkey_statuses(&window, Some(init.toggle_hotkey_status));

    window.window().on_close_requested(|| {
        crate::on_settings_closed();
        slint::CloseRequestResponse::HideWindow
    });

    window.on_page_changed(|_| {
        crate::on_settings_page_changed();
    });

    window.on_open_font_manager(|| {
        crate::open_font_manager();
    });

    window.on_open_update_window(|| {
        crate::open_update_window();
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    window.on_settings_changed(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let next = {
            let mut guard = live.lock_recover();
            let values = values_from_window(&window, &guard);
            *guard = values.clone();
            values
        };
        let dark = is_dark_mode(next.appearance.theme, window.get_system_dark());
        sync_slint_window_chrome(window.window(), dark);
        crate::sync_open_font_manager_appearance(&next, dark);
        crate::sync_open_update_window_appearance(&next, dark);
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    window.on_hotkey_recording_changed(|active| {
        crate::on_hotkey_recording_changed(active);
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    window.on_hotkey_preset_applied(move |preset| {
        crate::stop_hotkey_recording();
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut next = {
            let mut guard = live.lock_recover();
            let current = values_from_window(&window, &guard);
            *guard = current.clone();
            current
        };
        window.set_toggle_hotkey_recording(false);
        window.set_toggle_hotkey_preview("".into());

        let enabled = next.behavior.toggle_hotkey.enabled;
        next.behavior.toggle_hotkey = match preset.as_str() {
            "alt-space" => HotkeyBinding {
                enabled,
                modifiers: HotkeyModifiers {
                    alt: true,
                    ..Default::default()
                },
                key: 0x20,
            },
            "alt-grave" => HotkeyBinding {
                enabled,
                modifiers: HotkeyModifiers {
                    alt: true,
                    ..Default::default()
                },
                key: 0xC0,
            },
            "ctrl-alt-d" => HotkeyBinding {
                enabled,
                ..HotkeyBinding::default_toggle()
            },
            _ => HotkeyBinding::default_toggle(),
        };
        window.set_toggle_hotkey_enabled(next.behavior.toggle_hotkey.enabled);
        window.set_toggle_hotkey_label(next.behavior.toggle_hotkey.format_label().into());
        next.normalize();
        *live.lock_recover() = next.clone();
        let _ = changes.send(SettingsCommand::SuspendHotkeys(false));
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    let lists_for_zh = Arc::clone(init.font_lists);
    window.on_font_zh_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = crate::current_font_lists(&lists_for_zh);
        let zh_id = lists.zh_id_at(index).to_string();
        let mut next = {
            let mut guard = live.lock_recover();
            guard.appearance.dock_font = DockFont::from_id(&zh_id);
            guard.normalize();
            guard.clone()
        };
        populate_dock_font_fields(&window, &next, &lists);
        next = values_from_window(&window, &next);
        *live.lock_recover() = next.clone();
        crate::sync_ui_fonts_from_ids(
            next.appearance.dock_font.as_id(),
            next.appearance.dock_font_en.as_id(),
        );
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    let lists_for_en = Arc::clone(init.font_lists);
    window.on_font_en_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = crate::current_font_lists(&lists_for_en);
        let en_id = lists.en_id_at(index).to_string();
        let mut next = {
            let mut guard = live.lock_recover();
            guard.appearance.dock_font_en = DockFont::from_en_id(&en_id);
            guard.normalize();
            guard.clone()
        };
        populate_dock_font_fields(&window, &next, &lists);
        next = values_from_window(&window, &next);
        *live.lock_recover() = next.clone();
        crate::sync_ui_fonts_from_ids(
            next.appearance.dock_font.as_id(),
            next.appearance.dock_font_en.as_id(),
        );
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_update_config_changed(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let _ = actions.send(SettingsCommand::SetUpdateConfig {
            check_on_startup: window.get_update_check_on_startup(),
            check_interval_hours: window.get_update_check_interval_hours() as u32,
            notify_popup: window.get_update_notify_popup(),
            route_mode: ReleaseRouteMode::parse(window.get_update_route_mode().as_str()),
        });
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    let config_dir = init.config_dir.to_string();
    window.on_action(move |action| {
        if action == "window-minimize" {
            if let Some(window) = weak.upgrade() {
                window
                    .window()
                    .with_winit_window(|native| native.set_minimized(true));
            }
            return;
        }
        if action == "window-close" {
            if let Some(window) = weak.upgrade() {
                window.set_toggle_hotkey_recording(false);
                let _ = window.hide();
            }
            crate::on_settings_closed();
            return;
        }
        // Export/import open a modal dialog first, so they cannot go through the
        // plain string -> command table below. The dialog must run here rather
        // than in the Dock process, whose IPC send times out after 1500 ms.
        if action == "export-full" || action == "export-settings" {
            let scope = if action == "export-full" {
                ConfigExportKind::Full
            } else {
                ConfigExportKind::Settings
            };
            let (default_name, title) = match scope {
                ConfigExportKind::Full => ("glide-dock-full.json", "导出完整配置（含 Dock 应用）"),
                ConfigExportKind::Settings => (
                    "glide-dock-settings.json",
                    "导出设置（外观/行为/动画/显示器）",
                ),
            };
            let owner = weak.upgrade().map(|w| native_hwnd(&w)).unwrap_or_default();
            let initial = initial_dir(&config_dir);
            let filters = [COMDLG_FILTERSPEC {
                pszName: w!("Glide-Dock 配置 (*.json)"),
                pszSpec: w!("*.json"),
            }];
            match pick_save_path(owner, title, default_name, &filters, initial.as_deref()) {
                Ok(Some(path)) => {
                    let _ = actions.send(SettingsCommand::ExportConfig {
                        path: path.to_string_lossy().into_owned(),
                        scope,
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    if let Some(window) = weak.upgrade() {
                        show_toast(&window, error, false);
                    }
                }
            }
            return;
        }
        if action == "import-config" {
            let owner = weak.upgrade().map(|w| native_hwnd(&w)).unwrap_or_default();
            let initial = initial_dir(&config_dir);
            let filters = [COMDLG_FILTERSPEC {
                pszName: w!("配置文件 (*.json; *.bak)"),
                pszSpec: w!("*.json;*.bak"),
            }];
            match pick_open_path(owner, "导入配置", &filters, initial.as_deref()) {
                Ok(Some(path)) => {
                    let _ = actions.send(SettingsCommand::ImportConfig {
                        path: path.to_string_lossy().into_owned(),
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    if let Some(window) = weak.upgrade() {
                        show_toast(&window, error, false);
                    }
                }
            }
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
            "open-github-issues" => SettingsCommand::OpenGithubIssues,
            "open-microsoft-store" => SettingsCommand::OpenMicrosoftStore,
            _ => return,
        };
        let _ = actions.send(command);
    });
    Ok(window)
}

/// Shows a transient toast with an explicit tone.
///
/// Every settings-window message must go through here (or set the tone itself)
/// so a previous success tone cannot leak into a later error.
pub(crate) fn show_toast(
    window: &SettingsWindow,
    message: impl Into<slint::SharedString>,
    success: bool,
) {
    window.set_error_toast(message.into());
    window.set_toast_tone(if success { "success" } else { "error" }.into());
}

/// Sets the native icon every Glide-Dock window shows in the taskbar and Alt-Tab.
///
/// The brand icon comes from the icon group `build.rs` embeds in this executable.
/// `ExtractAssociatedIconW` is avoided: it resolves the icon through the shell
/// association and always yields a single 32px frame, so it cannot supply the
/// distinct small and large sizes these surfaces request at high DPI.
pub(crate) fn apply_window_icon(window: &slint::Window) {
    use windows::Win32::UI::WindowsAndMessaging::{ICON_BIG, ICON_SMALL, SendMessageW, WM_SETICON};
    window.with_winit_window(|native| {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = native.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(win32.hwnd.get() as *mut _);
        let (small, big) = window_icons(hwnd);
        unsafe {
            if small != 0 {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(small)),
                );
            }
            if big != 0 {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(big)),
                );
            }
        }
    });
}

/// Loads the embedded brand icon at the small and large sizes this window's DPI
/// needs, caching one pair per scale factor.
///
/// Handles stay alive for the process: the window keeps referencing them after
/// `WM_SETICON` returns, so they must not be destroyed, and only a handful of
/// scale factors ever occur. A failed load is not cached so a later call retries.
fn window_icons(hwnd: HWND) -> (isize, isize) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON};
    static CACHE: OnceLock<Mutex<HashMap<u32, (isize, isize)>>> = OnceLock::new();
    let dpi = {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 { 96 } else { dpi }
    };
    let cache = CACHE.get_or_init(Default::default);
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = guard.get(&dpi) {
        return *entry;
    }
    let small = unsafe {
        (
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
            GetSystemMetricsForDpi(SM_CYSMICON, dpi),
        )
    };
    let large = unsafe {
        (
            GetSystemMetricsForDpi(SM_CXICON, dpi),
            GetSystemMetricsForDpi(SM_CYICON, dpi),
        )
    };
    let entry = (
        embedded_icon(small.0, small.1),
        embedded_icon(large.0, large.1),
    );
    if entry != (0, 0) {
        guard.insert(dpi, entry);
    }
    entry
}

/// Loads one size of the icon group embedded in this executable. When the icon
/// group has no frame that exact size, the system picks the closest one.
fn embedded_icon(width: i32, height: i32) -> isize {
    dock_platform_windows::icons::load_icon_resource(width, height)
        .or_else(|| dock_platform_windows::icons::load_icon_resource(0, 0))
        .map(|icon| icon.0 as isize)
        .unwrap_or(0)
}

/// Native owner HWND for modal dialogs, or a null handle when unavailable.
fn native_hwnd(window: &SettingsWindow) -> HWND {
    let mut hwnd = HWND::default();
    window.window().with_winit_window(|native| {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = native.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            hwnd = HWND(win32.hwnd.get() as *mut _);
        }
    });
    hwnd
}

/// Initial dialog folder, or `None` when the Dock sent no usable directory.
fn initial_dir(config_dir: &str) -> Option<PathBuf> {
    let trimmed = config_dir.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

pub(crate) fn is_dark_mode(theme: ThemeMode, system_dark: bool) -> bool {
    match theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => system_dark,
    }
}

pub(crate) fn theme_mode_from_id(id: &str) -> ThemeMode {
    match id {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => ThemeMode::System,
    }
}

pub(crate) fn sync_slint_window_chrome(window: &slint::Window, dark: bool) {
    // The native window only exists after show(), so the icon is set here rather
    // than at component creation or WM_SETICON silently misses the HWND. Every
    // DPI and theme change re-enters here too.
    apply_window_icon(window);
    window.with_winit_window(|native| {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = native.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            let hwnd = HWND(win32.hwnd.get() as *mut _);
            apply_dwm_window_chrome(hwnd, true, dark, false);
        }
    });
}

pub(crate) fn focus_and_sync_chrome(window: &slint::Window, theme_id_str: &str, system_dark: bool) {
    let dark = is_dark_mode(theme_mode_from_id(theme_id_str), system_dark);
    sync_slint_window_chrome(window, dark);
    window.with_winit_window(|native| {
        if native.is_minimized() == Some(true) {
            native.set_minimized(false);
        }
        native.focus_window();
    });
}

pub(crate) fn show_settings_window(window: &SettingsWindow) -> bool {
    let visible = window.window().is_visible();
    if !visible && let Err(error) = window.show() {
        eprintln!("could not show settings window: {error}");
        return false;
    }
    focus_and_sync_chrome(
        window.window(),
        window.get_theme().as_str(),
        window.get_system_dark(),
    );
    true
}

pub(crate) fn apply_settings_update(
    window: &SettingsWindow,
    update: SettingsUpdate,
    font_lists: &FontCatalogLists,
) -> bool {
    if let Some(dark) = update.system_dark {
        window.set_system_dark(dark);
    }
    if let Some(err) = update.error
        && !err.is_empty()
    {
        show_toast(window, err, update.tone.as_deref() == Some("success"));
    }
    if let Some(diagnostics_view) = update.diagnostics_view {
        apply_diagnostics_view(window, &diagnostics_view);
    }
    if let Some((enabled, mode)) = update.startup {
        window.set_startup_enabled(enabled);
        window.set_startup_mode(mode.as_id().into());
    }
    if let Some(update_view) = update.update_view {
        apply_update_view(window, &update_view);
    }
    apply_hotkey_statuses(window, update.toggle_hotkey_status.as_ref());
    if let Some(values) = update.values {
        populate_values(window, &values, font_lists);
    }
    window.set_system_animations(animations_enabled());
    let dark = is_dark_mode(
        theme_mode_from_id(window.get_theme().as_str()),
        window.get_system_dark(),
    );
    sync_slint_window_chrome(window.window(), dark);
    if update.show {
        show_settings_window(window)
    } else {
        false
    }
}

pub(crate) fn apply_update_view(window: &SettingsWindow, update: &SettingsUpdateView) {
    window.set_update_managed(update.managed);
    window.set_update_store(update.store);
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
    window.set_update_check_on_startup(update.check_on_startup);
    window.set_update_check_interval_hours(update.check_interval_hours as i32);
    window.set_update_notify_popup(update.notify_popup);
    window.set_update_route_mode(update.route_mode.as_id().into());
}

pub(crate) fn apply_diagnostics_view(window: &SettingsWindow, view: &SettingsDiagnosticsView) {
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
    window.set_diag_device_model(view.device_model.clone().into());
    window.set_diag_os_version(view.os_version.clone().into());
    window.set_diag_cpu_memory(view.cpu_memory.clone().into());
    window.set_diag_gpu_name(view.gpu_name.clone().into());
    window.set_diag_displays(view.displays.clone().into());
    window.set_diag_renderer_mode(view.renderer_mode.clone().into());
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
    window.set_font_zh_index(lists.zh_index(zh.as_id()));
    window.set_font_en_index(lists.en_index(en.as_id()));
}

pub(crate) fn populate_values(
    window: &SettingsWindow,
    values: &SettingsValues,
    lists: &FontCatalogLists,
) {
    let appearance = &values.appearance;
    let behavior = &values.behavior;
    let motion = &values.motion;
    window.set_system_dark(!prefers_light_theme());
    window.set_system_animations(animations_enabled());
    window.set_theme(theme_id(appearance.theme).into());
    window.set_accent(appearance.accent.id().into());
    window.set_layer(layer_id(appearance.layer).into());
    populate_dock_font_fields(window, values, lists);
    window.set_icon_size(appearance.icon_size);
    window.set_spacing(appearance.spacing);
    window.set_dock_padding(appearance.padding);
    window.set_corner_radius(appearance.corner_radius);
    window.set_dock_opacity(appearance.opacity * 100.0);
    window.set_background_style(appearance.background_style.id().into());
    window.set_gpu_acceleration(appearance.gpu_acceleration);
    window.set_edge_margin(appearance.edge_margin);
    window.set_monitor_offset(values.monitor.offset);
    window.set_magnification(behavior.magnification);
    window.set_focus_running_window(behavior.focus_running_window);
    window.set_launch_animation(behavior.launch_animation);
    window.set_show_tooltips(behavior.show_tooltips);
    window.set_show_running_indicator(behavior.show_running_indicator);
    window.set_auto_hide(behavior.auto_hide);
    window.set_auto_hide_mode(
        match behavior.auto_hide_mode {
            AutoHideMode::Always => "always",
            AutoHideMode::Smart => "smart",
        }
        .into(),
    );
    window.set_auto_hide_delay_ms(behavior.auto_hide_delay_ms as i32);
    window.set_edge_reveal(behavior.edge_reveal);
    window.set_yield_to_fullscreen(behavior.yield_to_fullscreen);
    window.set_locked(behavior.locked);
    window.set_toggle_hotkey_enabled(behavior.toggle_hotkey.enabled);
    window.set_toggle_hotkey_label(behavior.toggle_hotkey.format_label().into());
    window.set_motion_enabled(motion.enabled);
    window.set_respect_reduced_motion(motion.respect_reduced_motion);
    window.set_hover_preset(motion.hover_preset.id().into());
    window.set_launch_preset(motion.launch_preset.id().into());
    window.set_max_scale(motion.max_scale);
    window.set_range_slots(motion.range_slots);
    window.set_hover_ms(motion.hover_ms as i32);
    window.set_elasticity(motion.elasticity * 100.0);
}

pub(crate) fn values_from_window(
    window: &SettingsWindow,
    previous: &SettingsValues,
) -> SettingsValues {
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
    values.appearance.background_style =
        BackgroundStyle::from_id(window.get_background_style().as_str()).unwrap_or_default();
    values.appearance.gpu_acceleration = window.get_gpu_acceleration();
    values.appearance.edge_margin = window.get_edge_margin();
    values.behavior.magnification = window.get_magnification();
    values.behavior.focus_running_window = window.get_focus_running_window();
    values.behavior.launch_animation = window.get_launch_animation();
    values.behavior.show_tooltips = window.get_show_tooltips();
    values.behavior.show_running_indicator = window.get_show_running_indicator();
    values.behavior.auto_hide = window.get_auto_hide();
    values.behavior.auto_hide_mode = if window.get_auto_hide_mode().as_str() == "smart" {
        AutoHideMode::Smart
    } else {
        AutoHideMode::Always
    };
    values.behavior.auto_hide_delay_ms = window.get_auto_hide_delay_ms().max(0) as u32;
    values.behavior.edge_reveal = window.get_edge_reveal();
    values.behavior.yield_to_fullscreen = window.get_yield_to_fullscreen();
    values.behavior.locked = window.get_locked();
    values.behavior.toggle_hotkey.enabled = window.get_toggle_hotkey_enabled();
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

pub(crate) fn theme_id(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::System => "system",
        ThemeMode::Light => "light",
        ThemeMode::Dark => "dark",
    }
}

fn layer_id(layer: DockLayer) -> &'static str {
    match layer {
        DockLayer::Desktop => "desktop",
        DockLayer::Dynamic => "dynamic",
        DockLayer::Topmost => "topmost",
    }
}

pub(crate) fn apply_hotkey_statuses(window: &SettingsWindow, toggle: Option<&HotkeyStatusView>) {
    if let Some(status) = toggle {
        window.set_toggle_hotkey_status(status.status.clone().into());
        window.set_toggle_hotkey_active(status.active);
    }
}

pub(crate) fn commit_toggle_hotkey(
    window: &SettingsWindow,
    live: &Arc<Mutex<SettingsValues>>,
    commands: &Sender<SettingsCommand>,
    binding: HotkeyBinding,
) {
    let mut next = {
        let mut guard = live.lock_recover();
        let current = values_from_window(window, &guard);
        *guard = current.clone();
        current
    };
    let enabled = next.behavior.toggle_hotkey.enabled;
    next.behavior.toggle_hotkey = HotkeyBinding { enabled, ..binding };
    next.normalize();
    window.set_toggle_hotkey_label(next.behavior.toggle_hotkey.format_label().into());
    *live.lock_recover() = next.clone();
    let _ = commands.send(SettingsCommand::SuspendHotkeys(false));
    let _ = commands.send(SettingsCommand::Apply(Box::new(next)));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HotkeyPollOutcome {
    Idle,
    Preview(String),
    Committed(HotkeyBinding),
    Rejected(&'static str),
    Cancelled,
}

#[derive(Debug, Default)]
pub(crate) struct HotkeyRecorder {
    active: bool,
    baseline_key: Option<u32>,
    last_preview: String,
}

impl HotkeyRecorder {
    pub(crate) fn start(&mut self, initial: HotkeyKeyboardSample) {
        self.active = true;
        self.baseline_key = initial.key;
        self.last_preview.clear();
    }

    pub(crate) fn stop(&mut self) {
        self.active = false;
        self.baseline_key = None;
        self.last_preview.clear();
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn poll(&mut self, sample: HotkeyKeyboardSample) -> HotkeyPollOutcome {
        if !self.active {
            return HotkeyPollOutcome::Idle;
        }
        if sample.escape {
            self.stop();
            return HotkeyPollOutcome::Cancelled;
        }

        let Some(vk) = sample.key else {
            self.baseline_key = None;
            let preview = format_modifier_preview(sample);
            if preview != self.last_preview {
                self.last_preview = preview.clone();
                return HotkeyPollOutcome::Preview(preview);
            }
            return HotkeyPollOutcome::Idle;
        };

        if self.baseline_key == Some(vk) {
            return HotkeyPollOutcome::Idle;
        }

        let candidate = HotkeyBinding {
            enabled: true,
            modifiers: HotkeyModifiers {
                ctrl: sample.ctrl,
                alt: sample.alt,
                shift: sample.shift,
                win: sample.win,
            },
            key: vk,
        };
        if candidate.is_valid() {
            self.stop();
            HotkeyPollOutcome::Committed(candidate)
        } else {
            self.baseline_key = Some(vk);
            HotkeyPollOutcome::Rejected("需配合 Ctrl / Alt / Shift / Win 修饰键，或使用 F1–F12")
        }
    }
}

fn format_modifier_preview(sample: HotkeyKeyboardSample) -> String {
    let mut parts = Vec::with_capacity(5);
    if sample.ctrl {
        parts.push("Ctrl");
    }
    if sample.alt {
        parts.push("Alt");
    }
    if sample.shift {
        parts.push("Shift");
    }
    if sample.win {
        parts.push("Win");
    }
    if parts.is_empty() {
        String::new()
    } else {
        parts.push("…");
        parts.join(" + ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows paints an icon whose transparent area was lost on an opaque tile, so
    /// every size a legacy extractor may request has to stay an uncompressed 32bpp
    /// BMP frame. PNG frames are only reliable for the 256px entry.
    #[test]
    fn shipped_icon_keeps_bmp_frames_for_legacy_consumers() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../assets/brand/03-Windows-ICO/Glide-Dock-FullColor.ico");
        let bytes = std::fs::read(path).expect("the brand icon must ship in the repository");
        assert_eq!(
            &bytes[2..4],
            &[1, 0],
            "the file must be an icon, not a cursor"
        );
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        assert_eq!(count, 10, "the icon carries one frame per brand size");
        for index in 0..count {
            let entry = 6 + index * 16;
            let size = match bytes[entry] {
                0 => 256,
                other => usize::from(other),
            };
            let offset =
                u32::from_le_bytes(bytes[entry + 12..entry + 16].try_into().unwrap()) as usize;
            let is_png = bytes[offset..offset + 4] == [0x89, b'P', b'N', b'G'];
            if size <= 64 {
                assert!(
                    !is_png,
                    "{size}px frame must be BMP so alpha survives extraction"
                );
                let height = i32::from_le_bytes(bytes[offset + 8..offset + 12].try_into().unwrap());
                assert_eq!(
                    height,
                    size as i32 * 2,
                    "{size}px frame is missing its AND mask"
                );
                let bits = u16::from_le_bytes(bytes[offset + 14..offset + 16].try_into().unwrap());
                assert_eq!(bits, 32, "{size}px frame must carry an alpha channel");
            } else {
                assert!(
                    is_png,
                    "{size}px frame should stay PNG to keep the payload small"
                );
            }
        }
    }

    /// A failed load is what left every Glide-Dock window without a taskbar icon.
    #[test]
    fn window_icon_loads_from_the_embedded_resource() {
        for size in [16, 24, 32, 48] {
            assert!(
                dock_platform_windows::icons::load_icon_resource(size, size).is_some(),
                "resource id 1 should provide a {size}px icon"
            );
        }
    }
}
