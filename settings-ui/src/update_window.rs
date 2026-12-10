//! Standalone `UpdateWindow` controller for check-then-download and ready-to-install update flows.

use std::sync::mpsc::Sender;

use dock_core::format_byte_size;
use dock_core::settings_ipc::{SettingsCommand, SettingsUpdateView};
use dock_platform_windows::{animations_enabled, metrics_for_window};
use slint::ComponentHandle;
use windows::Win32::Foundation::HWND;

use crate::UpdateWindow;
use crate::settings_window::focus_and_sync_chrome;

pub(crate) struct UpdateWindowInit<'a> {
    pub(crate) dock_hwnd: isize,
    pub(crate) commands: &'a Sender<SettingsCommand>,
    pub(crate) font_family: &'a str,
    pub(crate) theme_id: &'a str,
    pub(crate) accent_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) view: &'a SettingsUpdateView,
}

pub(crate) fn create_update_window(
    init: &UpdateWindowInit<'_>,
) -> Result<UpdateWindow, slint::PlatformError> {
    let window = UpdateWindow::new()?;
    let monitor = metrics_for_window(HWND(init.dock_hwnd as *mut _));
    window.set_available_width((monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_available_height((monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0));
    window.set_theme(init.theme_id.into());
    window.set_accent(init.accent_id.into());
    window.set_system_dark(init.system_dark);
    window.set_system_animations(animations_enabled());
    window.set_motion_enabled(init.motion_enabled);
    window.set_respect_reduced_motion(init.respect_reduced_motion);
    window.set_font_family(init.font_family.into());
    apply_update_window_view(&window, init.view);

    window.window().on_close_requested(|| {
        crate::on_update_window_closed();
        slint::CloseRequestResponse::HideWindow
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_action(move |action| match action.as_str() {
        "close" => {
            if let Some(window) = weak.upgrade() {
                let _ = window.hide();
            }
            crate::on_update_window_closed();
        }
        "download-update" => {
            let _ = actions.send(SettingsCommand::DownloadUpdate);
        }
        "cancel-download" => {
            let _ = actions.send(SettingsCommand::CancelUpdateDownload);
        }
        "install-update" => {
            let _ = actions.send(SettingsCommand::InstallUpdate);
        }
        "open-cnb-releases" => {
            let _ = actions.send(SettingsCommand::OpenCnbReleases);
        }
        "open-github-releases" => {
            let _ = actions.send(SettingsCommand::OpenGithubReleases);
        }
        _ => {}
    });

    Ok(window)
}

pub(crate) fn apply_update_window_view(window: &UpdateWindow, view: &SettingsUpdateView) {
    window.set_current_version(view.current_version.clone().into());
    window.set_latest_version(view.latest_version.clone().into());
    window.set_source(view.source.clone().into());
    window.set_installer_size_text(format_byte_size(view.installer_size).into());
    window.set_status(view.status.clone().into());
    window.set_error(view.error.clone().into());
    window.set_release_notes(view.release_notes.clone().into());
    window.set_downloading(view.downloading);
    window.set_ready(view.ready);
    window.set_launching(view.launching);
    window.set_can_cancel(view.can_cancel);
    window.set_has_partial(view.has_partial);
    window.set_progress(view.progress as f32 / 100.0);
}

pub(crate) fn show_update_window(
    window: &UpdateWindow,
    dock_hwnd: isize,
    theme_id: &str,
    accent_id: &str,
    system_dark: bool,
) -> bool {
    let monitor = metrics_for_window(HWND(dock_hwnd as *mut _));
    let available_width = (monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0);
    let available_height = (monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0);
    window.set_available_width(available_width);
    window.set_available_height(available_height);
    let size = slint::LogicalSize::new(
        580.0_f32.min(available_width),
        460.0_f32.min(available_height),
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
            eprintln!("could not show update window: {error}");
            return false;
        }
    }
    window.set_theme(theme_id.into());
    window.set_accent(accent_id.into());
    window.set_system_dark(system_dark);
    focus_and_sync_chrome(window.window(), theme_id, system_dark);
    true
}

pub(crate) struct UpdateWindowAppearance<'a> {
    pub(crate) theme_id: &'a str,
    pub(crate) accent_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) font_family: &'a str,
}

pub(crate) fn sync_update_window_appearance(
    window: &UpdateWindow,
    appearance: &UpdateWindowAppearance<'_>,
    nudge_relayout: bool,
) {
    window.set_theme(appearance.theme_id.into());
    window.set_accent(appearance.accent_id.into());
    window.set_system_dark(appearance.system_dark);
    window.set_system_animations(animations_enabled());
    window.set_motion_enabled(appearance.motion_enabled);
    window.set_respect_reduced_motion(appearance.respect_reduced_motion);
    if nudge_relayout {
        window.set_font_family("".into());
        let weak = window.as_weak();
        let family = appearance.font_family.to_string();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(window) = weak.upgrade() {
                window.set_font_family(family.into());
            }
        });
    } else {
        window.set_font_family(appearance.font_family.into());
    }
}
