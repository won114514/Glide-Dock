//! Standalone `AuthWindow` controller for desktop PKCE sign-in and animated completion feedback.

use std::sync::mpsc::Sender;

use dock_core::settings_ipc::{SettingsAccountView, SettingsCommand};
use dock_platform_windows::{animations_enabled, metrics_for_window};
use slint::ComponentHandle;
use windows::Win32::Foundation::HWND;

use crate::AuthWindow;
use crate::settings_window::focus_and_sync_chrome;

pub(crate) struct AuthWindowInit<'a> {
    pub(crate) dock_hwnd: isize,
    pub(crate) commands: &'a Sender<SettingsCommand>,
    pub(crate) font_family: &'a str,
    pub(crate) theme_id: &'a str,
    pub(crate) accent_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) view: &'a SettingsAccountView,
}

pub(crate) struct AuthWindowAppearance<'a> {
    pub(crate) theme_id: &'a str,
    pub(crate) accent_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) font_family: &'a str,
}

pub(crate) fn create_auth_window(
    init: &AuthWindowInit<'_>,
) -> Result<AuthWindow, slint::PlatformError> {
    let window = AuthWindow::new()?;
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
    apply_auth_window_view(&window, init.view, false);

    window.window().on_close_requested(|| {
        crate::on_auth_window_closed();
        slint::CloseRequestResponse::HideWindow
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_action(move |action| match action.as_str() {
        "close" => {
            if let Some(win) = weak.upgrade() {
                win.set_auth_success(false);
                let _ = win.hide();
            }
            crate::on_auth_window_closed();
        }
        "start-auth" => {
            if let Some(win) = weak.upgrade() {
                win.set_auth_success(false);
            }
            let _ = actions.send(SettingsCommand::StartDesktopAuth);
        }
        "cancel-auth" => {
            let _ = actions.send(SettingsCommand::CancelDesktopAuth);
        }
        "logout" => {
            if let Some(win) = weak.upgrade() {
                win.set_auth_success(false);
            }
            let _ = actions.send(SettingsCommand::LogoutDesktopAuth);
        }
        "open-portal" => {
            let _ = actions.send(SettingsCommand::OpenAccountPortal);
        }
        "dismiss-error" => {
            let _ = actions.send(SettingsCommand::ClearAccountError);
        }
        _ => {}
    });

    let actions = init.commands.clone();
    window.on_submit_manual_code(move |code| {
        let _ = actions.send(SettingsCommand::SubmitManualAuthCode(code.to_string()));
    });

    Ok(window)
}

pub(crate) fn apply_auth_window_view(
    window: &AuthWindow,
    view: &SettingsAccountView,
    just_logged_in: bool,
) {
    window.set_logged_in(view.logged_in);
    window.set_authorizing(view.authorizing);
    window.set_user_name(view.user_name.clone().into());
    window.set_user_email(view.user_email.clone().into());
    window.set_status(view.status.clone().into());
    window.set_error(view.error.clone().into());
    if !view.logged_in {
        window.set_auth_success(false);
    } else if just_logged_in {
        window.set_auth_success(true);
        window.invoke_replay_success_animation();
    }
}

pub(crate) fn show_auth_window(
    window: &AuthWindow,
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
        448.0_f32.min(available_width),
        420.0_f32.min(available_height),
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
            eprintln!("could not show auth window: {error}");
            return false;
        }
    }
    window.set_theme(theme_id.into());
    window.set_accent(accent_id.into());
    window.set_system_dark(system_dark);
    focus_and_sync_chrome(window.window(), theme_id, system_dark);
    true
}

pub(crate) fn sync_auth_window_appearance(
    window: &AuthWindow,
    appearance: &AuthWindowAppearance<'_>,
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
            if let Some(win) = weak.upgrade() {
                win.set_font_family(family.into());
            }
        });
    } else {
        window.set_font_family(appearance.font_family.into());
    }
}
