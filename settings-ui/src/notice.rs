//! Modal privilege warning and update-ready notification dialog controller.

use std::sync::mpsc::Sender;

use dock_core::settings_ipc::{NoticeKind, NoticeUpdate, SettingsCommand};
use dock_core::theme::ThemeMode;
use dock_platform_windows::animations_enabled;
use slint::ComponentHandle;

use crate::NoticeDialog;
use crate::settings_window::{focus_and_sync_chrome, theme_id};

pub(crate) fn create_notice_dialog(
    commands: &Sender<SettingsCommand>,
    font_family: &str,
    theme: ThemeMode,
    system_dark: bool,
) -> Result<NoticeDialog, slint::PlatformError> {
    let dialog = NoticeDialog::new()?;
    dialog.set_font_family(font_family.into());
    dialog.set_theme(theme_id(theme).into());
    dialog.set_system_dark(system_dark);
    dialog.set_system_animations(animations_enabled());
    dialog.set_dwm_rounded(crate::settings_window::dwm_rounded_supported());
    {
        let weak = dialog.as_weak();
        crate::settings_window::install_window_chrome_hook(
            dialog.window(),
            move || {
                weak.upgrade().is_some_and(|d| {
                    crate::settings_window::is_dark_mode(
                        crate::settings_window::theme_mode_from_id(d.get_theme().as_str()),
                        d.get_system_dark(),
                    )
                })
            },
            || false,
        );
    }
    dialog.window().on_close_requested(|| {
        crate::on_notice_closed();
        slint::CloseRequestResponse::HideWindow
    });

    let weak = dialog.as_weak();
    let actions = commands.clone();
    dialog.on_action(move |action| match action.as_str() {
        "close" => {
            if let Some(dialog) = weak.upgrade() {
                let _ = dialog.hide();
            }
            crate::on_notice_closed();
        }
        "open-secpol" => {
            let _ = actions.send(SettingsCommand::OpenLocalSecurityPolicy);
        }
        "copy-command" => {
            let _ = actions.send(SettingsCommand::CopyNoticeCommand);
        }
        "quit-dock" => {
            // Transmit QuitDock synchronously before exiting: the async sender
            // thread could be killed mid-send if the event loop quits immediately.
            let _ = crate::ipc::send_command_blocking(SettingsCommand::QuitDock);
            let _ = slint::quit_event_loop();
        }
        _ => {}
    });
    Ok(dialog)
}

pub(crate) fn apply_notice_update(dialog: &NoticeDialog, dock_hwnd: isize, update: NoticeUpdate) {
    if let Some(theme) = update.theme {
        dialog.set_theme(theme_id(theme).into());
    }
    if let Some(dark) = update.system_dark {
        dialog.set_system_dark(dark);
    }
    if let Some(feedback) = update.feedback {
        dialog.set_feedback_message(feedback.into());
    }
    if let Some(kind) = update.kind {
        dialog.set_kind(kind.id().into());
    }
    if update.show {
        let kind =
            NoticeKind::parse(dialog.get_kind().as_str()).unwrap_or(NoticeKind::ElevatedWarning);
        let area = crate::appearance::WindowArea::for_dock(dock_hwnd);
        dialog.set_available_width(area.width);
        dialog.set_available_height(area.height);
        dialog.set_system_animations(animations_enabled());
        let (target_w, target_h) = match kind {
            NoticeKind::BuiltinAdminApproval => (620.0_f32, 540.0_f32),
            NoticeKind::ElevatedWarning => (520.0_f32, 292.0_f32),
        };
        area.center(dialog.window(), target_w, target_h);
        if !dialog.window().is_visible()
            && let Err(error) = dialog.show()
        {
            eprintln!("could not show notice dialog: {error}");
            return;
        }
        focus_and_sync_chrome(
            dialog.window(),
            dialog.get_theme().as_str(),
            dialog.get_system_dark(),
        );
    }
}
