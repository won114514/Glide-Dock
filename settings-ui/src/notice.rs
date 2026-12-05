//! Modal privilege warning and update-ready notification dialog controller.

use std::sync::mpsc::Sender;

use dock_core::settings_ipc::{NoticeKind, NoticeUpdate, SettingsCommand};
use dock_core::theme::ThemeMode;
use dock_platform_windows::{animations_enabled, metrics_for_window};
use slint::ComponentHandle;
use windows::Win32::Foundation::HWND;

use crate::NoticeDialog;
use crate::settings_window::{focus_and_sync_chrome, theme_id};

pub(crate) fn create_notice_dialog(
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
    dialog.set_system_animations(animations_enabled());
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
        "install-update" => {
            let _ = actions.send(SettingsCommand::InstallUpdate);
            if let Some(dialog) = weak.upgrade() {
                let _ = dialog.hide();
            }
            crate::on_notice_closed();
        }
        "quit-dock" => {
            let _ = actions.send(SettingsCommand::QuitDock);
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
        focus_and_sync_chrome(
            dialog.window(),
            dialog.get_theme().as_str(),
            dialog.get_system_dark(),
        );
    }
}
