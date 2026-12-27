use dock_platform_windows::animations_enabled;
use slint::ComponentHandle;
pub(crate) struct WindowAppearance<'a> {
    pub(crate) theme_id: &'a str,
    pub(crate) accent_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) font_family: &'a str,
}

macro_rules! appearance_sync {
    ($name:ident, $ty:ty) => {
        pub(crate) fn $name(window: &$ty, appearance: &WindowAppearance<'_>, nudge_relayout: bool) {
            if window.get_theme().as_str() != appearance.theme_id {
                window.set_theme(appearance.theme_id.into());
            }
            if window.get_accent().as_str() != appearance.accent_id {
                window.set_accent(appearance.accent_id.into());
            }
            if window.get_system_dark() != appearance.system_dark {
                window.set_system_dark(appearance.system_dark);
            }
            let animations = animations_enabled();
            if window.get_system_animations() != animations {
                window.set_system_animations(animations);
            }
            if window.get_motion_enabled() != appearance.motion_enabled {
                window.set_motion_enabled(appearance.motion_enabled);
            }
            if window.get_respect_reduced_motion() != appearance.respect_reduced_motion {
                window.set_respect_reduced_motion(appearance.respect_reduced_motion);
            }
            if nudge_relayout {
                window.set_font_family("".into());
                let weak = window.as_weak();
                let family = appearance.font_family.to_string();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        window.set_font_family(family.into());
                    }
                });
            } else if window.get_font_family().as_str() != appearance.font_family {
                window.set_font_family(appearance.font_family.into());
            }
        }
    };
}
appearance_sync!(sync_update_window_appearance, crate::UpdateWindow);
appearance_sync!(
    sync_announcement_window_appearance,
    crate::AnnouncementWindow
);
appearance_sync!(sync_font_manager_appearance, crate::FontManagerWindow);
appearance_sync!(sync_icon_manager_appearance, crate::IconManagerWindow);
appearance_sync!(sync_notice_appearance, crate::NoticeDialog);

/// Logical size limits and physical centering must use one monitor snapshot.
pub(crate) struct WindowArea {
    monitor: dock_platform_windows::MonitorMetrics,
    pub width: f32,
    pub height: f32,
}

impl WindowArea {
    pub fn for_dock(hwnd: isize) -> Self {
        let monitor = dock_platform_windows::metrics_for_window(windows::Win32::Foundation::HWND(
            hwnd as *mut _,
        ));
        let width = (monitor.work.width() as f32 / monitor.dpi_scale - 32.0).max(1.0);
        let height = (monitor.work.height() as f32 / monitor.dpi_scale - 32.0).max(1.0);
        Self {
            monitor,
            width,
            height,
        }
    }

    pub fn center(&self, window: &slint::Window, width: f32, height: f32) {
        let size = slint::LogicalSize::new(width.min(self.width), height.min(self.height));
        let scale = self.monitor.dpi_scale;
        let work = self.monitor.work;
        window.set_size(size);
        window.set_position(slint::PhysicalPosition::new(
            work.left + ((work.width() as f32 - size.width * scale) / 2.0) as i32,
            work.top + ((work.height() as f32 - size.height * scale) / 2.0) as i32,
        ));
    }
}

pub(crate) fn show_auxiliary(
    component: &impl ComponentHandle,
    area: &WindowArea,
    width: f32,
    height: f32,
    theme: &str,
    system_dark: bool,
) -> bool {
    let window = component.window();
    if !window.is_visible() {
        area.center(window, width, height);
        if let Err(error) = component.show() {
            eprintln!("could not show auxiliary window: {error}");
            return false;
        }
    }
    crate::settings_window::focus_and_sync_chrome(window, theme, system_dark);
    true
}
