//! SettingsWindow construction, bidirectional Slint state mapping, and action callbacks.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use dock_core::models::{
    AutoHideMode, DockFont, DockLayer, HotkeyBinding, HotkeyModifiers, HoverPreset, LaunchPreset,
};
use dock_core::settings_ipc::{
    HotkeyStatusView, ReleaseRouteMode, SettingsCommand, SettingsDiagnosticsView,
    SettingsFontManageView, SettingsUpdate, SettingsUpdateView, SettingsValues, StartupChoice,
};
use dock_core::theme::{AccentColor, ThemeMode};
use dock_core::{FontCatalogEntry, LockRecover};
use dock_platform_windows::{
    animations_enabled, apply_dwm_window_chrome, metrics_for_window, parse_ascii_hotkey_vk,
    prefers_light_theme, probe_active_hotkey_from_state,
};
use slint::ComponentHandle;
use slint::platform::Key;
use slint::winit_030::WinitWindowAccessor;
use windows::Win32::Foundation::HWND;

use crate::SettingsWindow;
use crate::fonts::{
    FontCatalogLists, FontManager, apply_font_catalog_to_window, apply_font_manage_view,
    apply_settings_font_selection, apply_settings_ui_font_props,
};

pub(crate) struct SettingsWindowInit<'a> {
    pub(crate) dock_hwnd: isize,
    pub(crate) commands: &'a Sender<SettingsCommand>,
    pub(crate) latest_values: &'a Arc<Mutex<SettingsValues>>,
    pub(crate) initial: &'a SettingsValues,
    pub(crate) app_version: &'a str,
    pub(crate) startup_enabled: bool,
    pub(crate) startup_mode: StartupChoice,
    pub(crate) font_id: &'a str,
    pub(crate) font_en_id: &'a str,
    pub(crate) font_family: &'a str,
    pub(crate) font_catalog: &'a [FontCatalogEntry],
    pub(crate) font_lists: &'a Arc<FontCatalogLists>,
    pub(crate) font_manager: &'a Arc<FontManager>,
    pub(crate) font_manage: &'a SettingsFontManageView,
    pub(crate) system_dark: bool,
    pub(crate) update_view: &'a SettingsUpdateView,
    pub(crate) diagnostics_view: &'a SettingsDiagnosticsView,
    pub(crate) toggle_hotkey_status: &'a HotkeyStatusView,
    pub(crate) pin_hotkey_status: &'a HotkeyStatusView,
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
    apply_font_catalog_to_window(&window, init.font_catalog, init.font_lists);
    apply_font_manage_view(&window, init.font_manage);
    populate_values(&window, init.initial, init.font_lists);
    window.set_startup_enabled(init.startup_enabled);
    window.set_startup_mode(init.startup_mode.as_id().into());
    apply_settings_ui_font_props(
        &window,
        init.font_id,
        init.font_en_id,
        init.font_family,
        init.font_lists,
        false,
    );
    window.set_status_message("设置已连接到 Glide-Dock 主程序。".into());
    apply_diagnostics_view(&window, init.diagnostics_view);
    apply_update_view(&window, init.update_view);
    apply_hotkey_statuses(
        &window,
        Some(init.toggle_hotkey_status),
        Some(init.pin_hotkey_status),
    );

    window.window().on_close_requested(|| {
        crate::on_settings_closed();
        slint::CloseRequestResponse::HideWindow
    });

    window.on_page_changed(|_| {
        crate::on_settings_page_changed();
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
        window.set_status_message("已保存设置，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_hotkey_recording_changed(move |kind, active| {
        if let Some(window) = weak.upgrade() {
            if active {
                if kind.as_str() == "toggle" {
                    window.set_pin_hotkey_recording(false);
                } else {
                    window.set_toggle_hotkey_recording(false);
                }
            }
            let suspended =
                window.get_toggle_hotkey_recording() || window.get_pin_hotkey_recording();
            let _ = actions.send(SettingsCommand::SuspendHotkeys(suspended));
        } else {
            let _ = actions.send(SettingsCommand::SuspendHotkeys(false));
        }
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    window.on_hotkey_key_captured(move |kind, text, ctrl, alt, shift, win| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Some(binding) =
            build_hotkey_binding_from_event(text.as_str(), ctrl, alt, shift, win, true)
        else {
            if !text.is_empty() && parse_slint_hotkey_vk(text.as_str()).is_some() {
                window.set_status_message(
                    "请同时按下 Ctrl / Alt / Shift / Win 修饰键，或直接使用 F1–F12 功能键。".into(),
                );
            }
            return;
        };

        let mut next = {
            let mut guard = live.lock_recover();
            let current = values_from_window(&window, &guard);
            *guard = current.clone();
            current
        };
        let label = binding.format_label();
        if kind.as_str() == "pin" {
            let enabled = next.behavior.pin_hotkey.enabled;
            next.behavior.pin_hotkey = HotkeyBinding { enabled, ..binding };
            window.set_pin_hotkey_label(label.into());
            window.set_pin_hotkey_recording(false);
        } else {
            let enabled = next.behavior.toggle_hotkey.enabled;
            next.behavior.toggle_hotkey = HotkeyBinding { enabled, ..binding };
            window.set_toggle_hotkey_label(label.into());
            window.set_toggle_hotkey_recording(false);
        }
        next.normalize();
        *live.lock_recover() = next.clone();
        window.set_status_message("已保存快捷键设置，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::SuspendHotkeys(false));
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    window.on_hotkey_preset_applied(move |kind, preset| {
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
        window.set_pin_hotkey_recording(false);

        if kind.as_str() == "pin" {
            next.behavior.pin_hotkey = HotkeyBinding::default_pin();
            window.set_pin_hotkey_enabled(next.behavior.pin_hotkey.enabled);
            window.set_pin_hotkey_label(next.behavior.pin_hotkey.format_label().into());
        } else {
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
        }
        next.normalize();
        *live.lock_recover() = next.clone();
        window.set_status_message("已应用快捷键预设，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::SuspendHotkeys(false));
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    let lists_for_dock_zh = Arc::clone(init.font_lists);
    window.on_dock_zh_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = crate::current_font_lists(&lists_for_dock_zh);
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
        window.set_status_message("已保存 Dock 字体设置，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let changes = init.commands.clone();
    let live = Arc::clone(init.latest_values);
    let lists_for_dock_en = Arc::clone(init.font_lists);
    window.on_dock_en_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = crate::current_font_lists(&lists_for_dock_en);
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
        window.set_status_message("已保存 Dock 字体设置，Dock 已同步更新。".into());
        let _ = changes.send(SettingsCommand::Apply(Box::new(next)));
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    let lists_for_ui_zh = Arc::clone(init.font_lists);
    let manager_for_ui_zh = Arc::clone(init.font_manager);
    window.on_settings_zh_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = crate::current_font_lists(&lists_for_ui_zh);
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
    let actions = init.commands.clone();
    let lists_for_ui_en = Arc::clone(init.font_lists);
    let manager_for_ui_en = Arc::clone(init.font_manager);
    window.on_settings_en_selected(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lists = crate::current_font_lists(&lists_for_ui_en);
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

    let actions = init.commands.clone();
    window.on_font_download(move |id| {
        let _ = actions.send(SettingsCommand::DownloadFont(id.to_string()));
    });

    let actions = init.commands.clone();
    window.on_font_remove(move |id| {
        let _ = actions.send(SettingsCommand::RemoveFont(id.to_string()));
    });

    let actions = init.commands.clone();
    window.on_font_refresh(move || {
        let _ = actions.send(SettingsCommand::RefreshFontCatalog);
    });

    window.on_font_toggle_select(move |id| {
        crate::on_font_toggle_select(id.as_str());
    });

    window.on_font_batch_download(move || {
        crate::on_font_batch_download();
    });

    window.on_font_batch_remove(move || {
        crate::on_font_batch_remove();
    });

    window.on_font_clear_selection(move || {
        crate::on_font_clear_selection();
    });

    let actions = init.commands.clone();
    window.on_font_cancel(move || {
        let _ = actions.send(SettingsCommand::CancelFontManage);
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
                window.set_pin_hotkey_recording(false);
                let _ = window.hide();
            }
            crate::on_settings_closed();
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
    font_family: &str,
    font_lists: &FontCatalogLists,
) -> bool {
    if let Some(dark) = update.system_dark {
        window.set_system_dark(dark);
    }
    if let Some(status) = update.status {
        window.set_status_message(status.into());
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
    apply_hotkey_statuses(
        window,
        update.toggle_hotkey_status.as_ref(),
        update.pin_hotkey_status.as_ref(),
    );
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
    window.set_frosted_glass(appearance.frosted_glass);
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
    window.set_pin_hotkey_enabled(behavior.pin_hotkey.enabled);
    window.set_pin_hotkey_label(behavior.pin_hotkey.format_label().into());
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
    values.appearance.frosted_glass = window.get_frosted_glass();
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
    values.behavior.pin_hotkey.enabled = window.get_pin_hotkey_enabled();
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

pub(crate) fn apply_hotkey_statuses(
    window: &SettingsWindow,
    toggle: Option<&HotkeyStatusView>,
    pin: Option<&HotkeyStatusView>,
) {
    if let Some(status) = toggle {
        window.set_toggle_hotkey_status(status.status.clone().into());
        window.set_toggle_hotkey_active(status.active);
    }
    if let Some(status) = pin {
        window.set_pin_hotkey_status(status.status.clone().into());
        window.set_pin_hotkey_active(status.active);
    }
}

const SLINT_SPECIAL_KEYS: &[(Key, u32)] = &[
    (Key::Space, 0x20),
    (Key::PageUp, 0x21),
    (Key::PageDown, 0x22),
    (Key::End, 0x23),
    (Key::Home, 0x24),
    (Key::LeftArrow, 0x25),
    (Key::UpArrow, 0x26),
    (Key::RightArrow, 0x27),
    (Key::DownArrow, 0x28),
    (Key::Insert, 0x2D),
    (Key::Delete, 0x2E),
    (Key::F1, 0x70),
    (Key::F2, 0x71),
    (Key::F3, 0x72),
    (Key::F4, 0x73),
    (Key::F5, 0x74),
    (Key::F6, 0x75),
    (Key::F7, 0x76),
    (Key::F8, 0x77),
    (Key::F9, 0x78),
    (Key::F10, 0x79),
    (Key::F11, 0x7A),
    (Key::F12, 0x7B),
];

pub(crate) fn parse_slint_hotkey_vk(text: &str) -> Option<u32> {
    let ch = text.chars().next()?;
    if let Some(vk) = parse_ascii_hotkey_vk(ch) {
        return Some(vk);
    }
    SLINT_SPECIAL_KEYS
        .iter()
        .find_map(|&(key, vk)| (char::from(key) == ch).then_some(vk))
        .filter(|&vk| HotkeyBinding::is_valid_key(vk))
}

pub(crate) fn build_hotkey_binding_from_event(
    text: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    probe_hardware: bool,
) -> Option<HotkeyBinding> {
    let resolved = if let Some(vk) = parse_slint_hotkey_vk(text) {
        Some((vk, ctrl, alt, shift, win))
    } else if probe_hardware {
        probe_active_hotkey_from_state(text.chars().next(), ctrl, alt, shift, win)
    } else {
        None
    };
    let (key, ctrl, alt, shift, win) = resolved?;
    let candidate = HotkeyBinding {
        enabled: true,
        modifiers: HotkeyModifiers {
            ctrl,
            alt,
            shift,
            win,
        },
        key,
    };
    candidate.is_valid().then_some(candidate)
}
