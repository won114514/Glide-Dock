//! Standalone `FontManagerWindow` popup controller for cloud and local font management.

use std::collections::HashSet;
use std::sync::mpsc::Sender;

use dock_core::FontCatalogEntry;
use dock_core::settings_ipc::{SettingsCommand, SettingsFontManageView};
use dock_platform_windows::{animations_enabled, metrics_for_window, pick_local_font_files};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use windows::Win32::Foundation::HWND;

use crate::FontManagerWindow;
use crate::fonts::{apply_font_catalog_to_font_manager, apply_font_manage_view_to_font_manager};
use crate::settings_window::focus_and_sync_chrome;

pub(crate) struct FontManagerWindowInit<'a> {
    pub(crate) dock_hwnd: isize,
    pub(crate) commands: &'a Sender<SettingsCommand>,
    pub(crate) font_family: &'a str,
    pub(crate) theme_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) font_catalog: &'a [FontCatalogEntry],
    pub(crate) font_manage: &'a SettingsFontManageView,
    pub(crate) selected_font_ids: &'a HashSet<String>,
}

pub(crate) fn create_font_manager_window(
    init: &FontManagerWindowInit<'_>,
) -> Result<FontManagerWindow, slint::PlatformError> {
    let window = FontManagerWindow::new()?;
    let monitor = metrics_for_window(HWND(init.dock_hwnd as *mut _));
    window.set_available_width((monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_available_height((monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_theme(init.theme_id.into());
    window.set_system_dark(init.system_dark);
    window.set_system_animations(animations_enabled());
    window.set_motion_enabled(init.motion_enabled);
    window.set_respect_reduced_motion(init.respect_reduced_motion);
    window.set_font_family(init.font_family.into());

    apply_font_catalog_to_font_manager(&window, init.font_catalog, init.selected_font_ids);
    apply_font_manage_view_to_font_manager(&window, init.font_manage, false);

    window.window().on_close_requested(|| {
        crate::on_font_manager_closed();
        slint::CloseRequestResponse::HideWindow
    });

    let weak = window.as_weak();
    window.on_close_requested(move || {
        if let Some(window) = weak.upgrade() {
            let _ = window.hide();
        }
        crate::on_font_manager_closed();
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_import_local_fonts(move || {
        let mut owner = HWND::default();
        if let Some(window) = weak.upgrade() {
            window.window().with_winit_window(|native| {
                use slint::winit_030::winit::raw_window_handle::{
                    HasWindowHandle, RawWindowHandle,
                };
                if let Ok(handle) = native.window_handle()
                    && let RawWindowHandle::Win32(win32) = handle.as_raw()
                {
                    owner = HWND(win32.hwnd.get() as *mut _);
                }
            });
        }
        match pick_local_font_files(owner) {
            Ok(paths) if !paths.is_empty() => {
                let raw_paths: Vec<String> = paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let _ = actions.send(SettingsCommand::ImportLocalFonts(raw_paths));
            }
            Ok(_) => {}
            Err(error) => {
                if let Some(window) = weak.upgrade() {
                    window.set_error_toast(error.into());
                }
            }
        }
    });

    let actions = init.commands.clone();
    window.on_open_fonts_dir(move || {
        let _ = actions.send(SettingsCommand::OpenFontsDirectory);
    });

    let actions = init.commands.clone();
    window.on_refresh_catalog(move || {
        let _ = actions.send(SettingsCommand::RefreshFontCatalog);
    });

    let actions = init.commands.clone();
    window.on_download_font(move |id| {
        let _ = actions.send(SettingsCommand::DownloadFont(id.to_string()));
    });

    let actions = init.commands.clone();
    window.on_remove_font(move |id| {
        let _ = actions.send(SettingsCommand::RemoveFont(id.to_string()));
    });

    window.on_toggle_select(move |id| {
        crate::on_font_toggle_select(id.as_str());
    });

    window.on_batch_download(move || {
        crate::on_font_batch_download();
    });

    window.on_batch_remove(move || {
        crate::on_font_batch_remove();
    });

    window.on_clear_selection(move || {
        crate::on_font_clear_selection();
    });

    let actions = init.commands.clone();
    window.on_cancel_manage(move || {
        let _ = actions.send(SettingsCommand::CancelFontManage);
    });

    Ok(window)
}

pub(crate) fn show_font_manager_window(
    window: &FontManagerWindow,
    dock_hwnd: isize,
    theme_id: &str,
    system_dark: bool,
) -> bool {
    let monitor = metrics_for_window(HWND(dock_hwnd as *mut _));
    let available_width = (monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0);
    let available_height = (monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0);
    window.set_available_width(available_width);
    window.set_available_height(available_height);
    let size = slint::LogicalSize::new(
        740.0_f32.min(available_width),
        600.0_f32.min(available_height),
    );
    let visible = window.window().is_visible();
    if !visible {
        window.window().set_size(size);
        window.window().set_position(slint::PhysicalPosition::new(
            monitor.work.left
                + ((monitor.work.width() as f32 - size.width * monitor.dpi_scale) / 2.0) as i32,
            monitor.work.top
                + ((monitor.work.height() as f32 - size.height * monitor.dpi_scale) / 2.0) as i32,
        ));
        if let Err(error) = window.show() {
            eprintln!("could not show font manager window: {error}");
            return false;
        }
    }
    window.set_theme(theme_id.into());
    window.set_system_dark(system_dark);
    focus_and_sync_chrome(window.window(), theme_id, system_dark);
    true
}

pub(crate) fn sync_font_manager_appearance(
    window: &FontManagerWindow,
    theme_id: &str,
    system_dark: bool,
    motion_enabled: bool,
    respect_reduced_motion: bool,
    font_family: &str,
    nudge_relayout: bool,
) {
    if window.get_theme().as_str() != theme_id {
        window.set_theme(theme_id.into());
    }
    if window.get_system_dark() != system_dark {
        window.set_system_dark(system_dark);
    }
    let animations = animations_enabled();
    if window.get_system_animations() != animations {
        window.set_system_animations(animations);
    }
    if window.get_motion_enabled() != motion_enabled {
        window.set_motion_enabled(motion_enabled);
    }
    if window.get_respect_reduced_motion() != respect_reduced_motion {
        window.set_respect_reduced_motion(respect_reduced_motion);
    }
    if nudge_relayout {
        window.set_font_family("".into());
        let weak = window.as_weak();
        let family = font_family.to_string();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(window) = weak.upgrade() {
                window.set_font_family(family.into());
            }
        });
    } else if window.get_font_family().as_str() != font_family {
        window.set_font_family(font_family.into());
    }
}
