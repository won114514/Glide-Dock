//! Standalone `AnnouncementWindow` controller for official popup notifications.

use std::sync::mpsc::Sender;

use dock_core::settings_ipc::{AnnouncementViewItem, SettingsCommand};
use dock_platform_windows::animations_enabled;
use slint::ComponentHandle;

use crate::AnnouncementWindow;

pub(crate) struct AnnouncementWindowInit<'a> {
    pub(crate) dock_hwnd: isize,
    pub(crate) commands: &'a Sender<SettingsCommand>,
    pub(crate) font_family: &'a str,
    pub(crate) theme_id: &'a str,
    pub(crate) accent_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) item: &'a AnnouncementViewItem,
}

pub(crate) fn create_announcement_window(
    init: &AnnouncementWindowInit<'_>,
) -> Result<AnnouncementWindow, slint::PlatformError> {
    let window = AnnouncementWindow::new()?;
    let area = crate::appearance::WindowArea::for_dock(init.dock_hwnd);
    window.set_available_width(area.width);
    window.set_available_height(area.height);
    window.set_theme(init.theme_id.into());
    window.set_accent(init.accent_id.into());
    window.set_system_dark(init.system_dark);
    window.set_system_animations(animations_enabled());
    window.set_motion_enabled(init.motion_enabled);
    window.set_respect_reduced_motion(init.respect_reduced_motion);
    window.set_font_family(init.font_family.into());
    window.set_dwm_rounded(crate::settings_window::dwm_rounded_supported());
    {
        let weak = window.as_weak();
        crate::settings_window::install_window_chrome_hook(
            window.window(),
            move || {
                weak.upgrade().is_some_and(|w| {
                    crate::settings_window::is_dark_mode(
                        crate::settings_window::theme_mode_from_id(w.get_theme().as_str()),
                        w.get_system_dark(),
                    )
                })
            },
            || false,
        );
    }
    apply_announcement_window_item(&window, init.item);

    window.window().on_close_requested(|| {
        crate::on_announcement_window_closed();
        slint::CloseRequestResponse::HideWindow
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_action(move |action| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let id = window.get_announcement_id().to_string();
        match action.as_str() {
            "close" => {
                let _ = window.hide();
                crate::on_announcement_window_closed();
            }
            "dismiss" => {
                if !id.is_empty() {
                    let _ = actions.send(SettingsCommand::DismissAnnouncement(id));
                }
                let _ = window.hide();
                crate::on_announcement_window_closed();
            }
            "snooze-24h" => {
                if !id.is_empty() {
                    let _ = actions.send(SettingsCommand::SnoozeAnnouncement { id, hours: 24 });
                }
                let _ = window.hide();
                crate::on_announcement_window_closed();
            }
            "trigger-action" => {
                if !id.is_empty() {
                    let _ = actions.send(SettingsCommand::TriggerAnnouncementAction(id));
                }
                let _ = window.hide();
                crate::on_announcement_window_closed();
            }
            _ => {}
        }
    });

    Ok(window)
}

pub(crate) fn apply_announcement_window_item(
    window: &AnnouncementWindow,
    item: &AnnouncementViewItem,
) {
    if window.get_announcement_id().as_str() != item.id {
        window.set_announcement_id(item.id.as_str().into());
    }
    if window.get_title_text().as_str() != item.title {
        window.set_title_text(item.title.as_str().into());
    }
    if window.get_summary_text().as_str() != item.summary {
        window.set_summary_text(item.summary.as_str().into());
    }
    if window.get_body_text().as_str() != item.body {
        window.set_body_text(item.body.as_str().into());
    }
    if window.get_level().as_str() != item.level {
        window.set_level(item.level.as_str().into());
    }
    if window.get_level_label().as_str() != item.level_label {
        window.set_level_label(item.level_label.as_str().into());
    }
    if window.get_category_label().as_str() != item.category_label {
        window.set_category_label(item.category_label.as_str().into());
    }
    if window.get_pinned() != item.pinned {
        window.set_pinned(item.pinned);
    }
    if window.get_published_text().as_str() != item.published_text {
        window.set_published_text(item.published_text.as_str().into());
    }
    if window.get_expires_text().as_str() != item.expires_text {
        window.set_expires_text(item.expires_text.as_str().into());
    }
    if window.get_action_label().as_str() != item.action_label {
        window.set_action_label(item.action_label.as_str().into());
    }
    if window.get_has_action() != item.has_action {
        window.set_has_action(item.has_action);
    }
}

pub(crate) fn show_announcement_window(
    window: &AnnouncementWindow,
    dock_hwnd: isize,
    theme_id: &str,
    accent_id: &str,
    system_dark: bool,
) -> bool {
    let area = crate::appearance::WindowArea::for_dock(dock_hwnd);
    window.set_available_width(area.width);
    window.set_available_height(area.height);
    window.set_system_animations(animations_enabled());
    window.set_theme(theme_id.into());
    window.set_accent(accent_id.into());
    window.set_system_dark(system_dark);
    crate::appearance::show_auxiliary(window, &area, 540.0, 420.0, theme_id, system_dark)
}
