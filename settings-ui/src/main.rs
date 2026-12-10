//! On-demand Slint UI process for Glide-Dock (`SettingsWindow`, `FontManagerWindow`,
//! `UpdateWindow`, and `NoticeDialog`).
//!
//! Keeping Slint, Winit, Parley, ICU, and fontique isolated inside this
//! short-lived child process keeps `glide-dock.exe` completely free of UI
//! framework and font overhead while idle, and releases all UI resources back
//! to Windows as soon as all windows close.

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
use dock_core::format_byte_size;
use dock_core::settings_ipc::{
    DockToUiEvent, HotkeyStatusView, NoticeUpdate, SettingsAccountView, SettingsCommand,
    SettingsDiagnosticsView, SettingsFeedbackView, SettingsFontManageView, SettingsUpdateView,
    SettingsValues, StartupChoice, UiBootstrap, UiLaunchMode,
};
use dock_core::theme::ThemeMode;
use dock_platform_windows::fonts::load_font_catalog;
use dock_platform_windows::{
    ComGuard, pick_feedback_files, prefers_light_theme, sample_hotkey_keyboard,
};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, ModelRc, VecModel};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

mod auth_window;
mod font_manager_window;
mod fonts;
mod ipc;
mod notice;
#[cfg(any(debug_assertions, feature = "preview"))]
mod preview;
mod settings_window;
mod update_window;

use auth_window::{
    AuthWindowAppearance, AuthWindowInit, apply_auth_window_view, create_auth_window,
    show_auth_window, sync_auth_window_appearance,
};
use font_manager_window::{
    FontManagerWindowInit, create_font_manager_window, show_font_manager_window,
    sync_font_manager_appearance,
};
use fonts::{
    FontCatalogLists, FontManager, ResolvedFontPair, apply_font_catalog_to_font_manager,
    apply_font_manage_view_to_font_manager, apply_font_pickers_to_settings_window,
    apply_notice_font_family, apply_settings_font_family,
};
use notice::{apply_notice_update, create_notice_dialog};
use settings_window::{
    HotkeyPollOutcome, HotkeyRecorder, SettingsWindowInit, apply_settings_update,
    commit_toggle_hotkey, create_settings_window, is_dark_mode, show_settings_window, theme_id,
    theme_mode_from_id,
};
use update_window::{
    UpdateWindowAppearance, UpdateWindowInit, apply_update_window_view, create_update_window,
    show_update_window, sync_update_window_appearance,
};

slint::include_modules!();

#[derive(Clone)]
struct SelectedFeedbackFile {
    name: String,
    size_text: String,
    path: String,
}

thread_local! {
    static UI_STATE: RefCell<Option<UiAppState>> = const { RefCell::new(None) };
}

struct UiAppState {
    dock_hwnd: isize,
    commands: Sender<SettingsCommand>,
    latest_values: Arc<Mutex<SettingsValues>>,
    settings: Option<SettingsWindow>,
    font_manager_window: Option<FontManagerWindow>,
    update_window: Option<UpdateWindow>,
    auth_window: Option<AuthWindow>,
    notice: Option<NoticeDialog>,
    settings_open: bool,
    font_manager_open: bool,
    update_window_open: bool,
    auth_window_open: bool,
    notice_open: bool,
    selected_feedback_files: Vec<SelectedFeedbackFile>,
    font_id: String,
    font_en_id: String,
    font_family: String,
    font_catalog: Vec<FontCatalogEntry>,
    font_lists: Arc<FontCatalogLists>,
    font_manager: Arc<FontManager>,
    font_manage: SettingsFontManageView,
    selected_font_ids: HashSet<String>,
    update_view: SettingsUpdateView,
    diagnostics_view: SettingsDiagnosticsView,
    toggle_hotkey_status: HotkeyStatusView,
    account_view: SettingsAccountView,
    feedback_view: SettingsFeedbackView,
    app_version: String,
    startup_enabled: bool,
    startup_mode: StartupChoice,
    live_timer: slint::Timer,
    live_timer_running: bool,
    hotkey_timer: slint::Timer,
    hotkey_recorder: HotkeyRecorder,
}

impl UiAppState {
    fn sync_live_timer(&mut self) {
        let needs_live = self.settings_open
            && self
                .settings
                .as_ref()
                .is_some_and(|window| window.get_page() == 5);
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
                            if window.get_page() == 5 {
                                let _ = state.commands.send(SettingsCommand::RefreshDiagnostics);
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

    fn stop_hotkey_recording(&mut self) {
        self.hotkey_timer.stop();
        let was_active = self.hotkey_recorder.is_active();
        self.hotkey_recorder.stop();
        if let Some(window) = self.settings.as_ref() {
            window.set_toggle_hotkey_recording(false);
            window.set_toggle_hotkey_preview("".into());
        }
        if was_active {
            let _ = self.commands.send(SettingsCommand::SuspendHotkeys(false));
        }
    }

    fn maybe_quit_if_all_closed(&self) {
        if !self.settings_open
            && !self.font_manager_open
            && !self.update_window_open
            && !self.auth_window_open
            && !self.notice_open
        {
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
            font_family: &self.font_family,
            font_catalog: &self.font_catalog,
            font_lists: &self.font_lists,
            system_dark,
            update_view,
            diagnostics_view: &self.diagnostics_view,
            toggle_hotkey_status: &self.toggle_hotkey_status,
            account_view: &self.account_view,
            feedback_view: &self.feedback_view,
        })
    }

    fn apply_resolved_font_pair(&mut self, resolved: ResolvedFontPair) {
        let nudge = resolved.fallback_changed && resolved.primary_family == self.font_family;
        self.font_id = resolved.zh_id;
        self.font_en_id = resolved.en_id;
        self.font_family = resolved.primary_family;

        if let Some(window) = self.settings.as_ref() {
            apply_settings_font_family(window, &self.font_family, nudge);
        }
        if let Some(dialog) = self.notice.as_ref() {
            apply_notice_font_family(dialog, &self.font_family, nudge);
        }
        if let Some(fm) = self.font_manager_window.as_ref() {
            let theme_str = self
                .settings
                .as_ref()
                .map(|w| w.get_theme().to_string())
                .unwrap_or_else(|| {
                    theme_id(self.latest_values.lock_recover().appearance.theme).into()
                });
            let sys_dark = self
                .settings
                .as_ref()
                .map(SettingsWindow::get_system_dark)
                .unwrap_or_else(|| !prefers_light_theme());
            let (motion_enabled, reduced) = self
                .settings
                .as_ref()
                .map(|w| (w.get_motion_enabled(), w.get_respect_reduced_motion()))
                .unwrap_or_else(|| {
                    let g = self.latest_values.lock_recover();
                    (g.motion.enabled, g.motion.respect_reduced_motion)
                });
            sync_font_manager_appearance(
                fm,
                &theme_str,
                sys_dark,
                motion_enabled,
                reduced,
                &self.font_family,
                nudge,
            );
        }
        if let Some(uw) = self.update_window.as_ref() {
            let (theme_str, accent_str, sys_dark, motion_enabled, reduced) = self
                .settings
                .as_ref()
                .map(|w| {
                    (
                        w.get_theme().to_string(),
                        w.get_accent().to_string(),
                        w.get_system_dark(),
                        w.get_motion_enabled(),
                        w.get_respect_reduced_motion(),
                    )
                })
                .unwrap_or_else(|| {
                    let g = self.latest_values.lock_recover();
                    (
                        theme_id(g.appearance.theme).into(),
                        g.appearance.accent.id().into(),
                        !prefers_light_theme(),
                        g.motion.enabled,
                        g.motion.respect_reduced_motion,
                    )
                });
            sync_update_window_appearance(
                uw,
                &UpdateWindowAppearance {
                    theme_id: &theme_str,
                    accent_id: &accent_str,
                    system_dark: sys_dark,
                    motion_enabled,
                    respect_reduced_motion: reduced,
                    font_family: &self.font_family,
                },
                nudge,
            );
        }
        if let Some(aw) = self.auth_window.as_ref() {
            let (theme_str, accent_str, sys_dark, motion_enabled, reduced) = self
                .settings
                .as_ref()
                .map(|w| {
                    (
                        w.get_theme().to_string(),
                        w.get_accent().to_string(),
                        w.get_system_dark(),
                        w.get_motion_enabled(),
                        w.get_respect_reduced_motion(),
                    )
                })
                .unwrap_or_else(|| {
                    let g = self.latest_values.lock_recover();
                    (
                        theme_id(g.appearance.theme).into(),
                        g.appearance.accent.id().into(),
                        !prefers_light_theme(),
                        g.motion.enabled,
                        g.motion.respect_reduced_motion,
                    )
                });
            sync_auth_window_appearance(
                aw,
                &AuthWindowAppearance {
                    theme_id: &theme_str,
                    accent_id: &accent_str,
                    system_dark: sys_dark,
                    motion_enabled,
                    respect_reduced_motion: reduced,
                    font_family: &self.font_family,
                },
                nudge,
            );
        }
    }
}

pub(crate) fn on_settings_closed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.stop_hotkey_recording();
            let _ = state.commands.send(SettingsCommand::SuspendHotkeys(false));
            state.settings_open = false;
            if let Some(fm) = state.font_manager_window.as_ref() {
                let _ = fm.hide();
            }
            state.font_manager_open = false;
            state.sync_live_timer();
            state.maybe_quit_if_all_closed();
        }
    });
}

pub(crate) fn open_font_manager() {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        let (theme_id_str, system_dark, motion_enabled, respect_reduced) = state
            .settings
            .as_ref()
            .map(|w| {
                (
                    w.get_theme().to_string(),
                    w.get_system_dark(),
                    w.get_motion_enabled(),
                    w.get_respect_reduced_motion(),
                )
            })
            .unwrap_or_else(|| {
                let guard = state.latest_values.lock_recover();
                (
                    theme_id(guard.appearance.theme).to_string(),
                    !prefers_light_theme(),
                    guard.motion.enabled,
                    guard.motion.respect_reduced_motion,
                )
            });

        if state.font_manager_window.is_none() {
            match create_font_manager_window(&FontManagerWindowInit {
                dock_hwnd: state.dock_hwnd,
                commands: &state.commands,
                font_family: &state.font_family,
                theme_id: &theme_id_str,
                system_dark,
                motion_enabled,
                respect_reduced_motion: respect_reduced,
                font_catalog: &state.font_catalog,
                font_manage: &state.font_manage,
                selected_font_ids: &state.selected_font_ids,
            }) {
                Ok(window) => state.font_manager_window = Some(window),
                Err(error) => {
                    if let Some(settings) = state.settings.as_ref() {
                        settings.set_error_toast(format!("无法打开字体资源管理器：{error}").into());
                    }
                    return;
                }
            }
        }

        if let Some(window) = state.font_manager_window.as_ref() {
            sync_font_manager_appearance(
                window,
                &theme_id_str,
                system_dark,
                motion_enabled,
                respect_reduced,
                &state.font_family,
                false,
            );
            apply_font_catalog_to_font_manager(
                window,
                &state.font_catalog,
                &state.selected_font_ids,
            );
            apply_font_manage_view_to_font_manager(window, &state.font_manage, false);
            if show_font_manager_window(window, state.dock_hwnd, &theme_id_str, system_dark) {
                state.font_manager_open = true;
            }
        }
    });
}

pub(crate) fn on_font_manager_closed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.font_manager_open = false;
            state.maybe_quit_if_all_closed();
        }
    });
}

pub(crate) fn sync_open_font_manager_appearance(values: &SettingsValues, dark: bool) {
    UI_STATE.with_borrow(|slot| {
        let Some(state) = slot.as_ref() else {
            return;
        };
        let Some(window) = state.font_manager_window.as_ref() else {
            return;
        };
        let sys_dark = state
            .settings
            .as_ref()
            .map(SettingsWindow::get_system_dark)
            .unwrap_or_else(|| !prefers_light_theme());
        sync_font_manager_appearance(
            window,
            theme_id(values.appearance.theme),
            sys_dark,
            values.motion.enabled,
            values.motion.respect_reduced_motion,
            &state.font_family,
            false,
        );
        if state.font_manager_open {
            settings_window::sync_slint_window_chrome(window.window(), dark);
        }
    });
}

pub(crate) fn open_update_window() {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        let (theme_id_str, accent_id_str, system_dark, motion_enabled, respect_reduced) = state
            .settings
            .as_ref()
            .map(|w| {
                (
                    w.get_theme().to_string(),
                    w.get_accent().to_string(),
                    w.get_system_dark(),
                    w.get_motion_enabled(),
                    w.get_respect_reduced_motion(),
                )
            })
            .unwrap_or_else(|| {
                let guard = state.latest_values.lock_recover();
                (
                    theme_id(guard.appearance.theme).to_string(),
                    guard.appearance.accent.id().to_string(),
                    !prefers_light_theme(),
                    guard.motion.enabled,
                    guard.motion.respect_reduced_motion,
                )
            });

        if state.update_window.is_none() {
            match create_update_window(&UpdateWindowInit {
                dock_hwnd: state.dock_hwnd,
                commands: &state.commands,
                font_family: &state.font_family,
                theme_id: &theme_id_str,
                accent_id: &accent_id_str,
                system_dark,
                motion_enabled,
                respect_reduced_motion: respect_reduced,
                view: &state.update_view,
            }) {
                Ok(window) => state.update_window = Some(window),
                Err(error) => {
                    if let Some(settings) = state.settings.as_ref() {
                        settings.set_error_toast(format!("无法打开软件更新窗口：{error}").into());
                    }
                    return;
                }
            }
        }

        if let Some(window) = state.update_window.as_ref() {
            sync_update_window_appearance(
                window,
                &UpdateWindowAppearance {
                    theme_id: &theme_id_str,
                    accent_id: &accent_id_str,
                    system_dark,
                    motion_enabled,
                    respect_reduced_motion: respect_reduced,
                    font_family: &state.font_family,
                },
                false,
            );
            apply_update_window_view(window, &state.update_view);
            if show_update_window(
                window,
                state.dock_hwnd,
                &theme_id_str,
                &accent_id_str,
                system_dark,
            ) {
                state.update_window_open = true;
            }
        }
    });
}

pub(crate) fn on_update_window_closed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.update_window_open = false;
            state.maybe_quit_if_all_closed();
        }
    });
}

pub(crate) fn sync_open_update_window_appearance(values: &SettingsValues, dark: bool) {
    UI_STATE.with_borrow(|slot| {
        let Some(state) = slot.as_ref() else {
            return;
        };
        let Some(window) = state.update_window.as_ref() else {
            return;
        };
        let sys_dark = state
            .settings
            .as_ref()
            .map(SettingsWindow::get_system_dark)
            .unwrap_or_else(|| !prefers_light_theme());
        sync_update_window_appearance(
            window,
            &UpdateWindowAppearance {
                theme_id: theme_id(values.appearance.theme),
                accent_id: values.appearance.accent.id(),
                system_dark: sys_dark,
                motion_enabled: values.motion.enabled,
                respect_reduced_motion: values.motion.respect_reduced_motion,
                font_family: &state.font_family,
            },
            false,
        );
        if state.update_window_open {
            settings_window::sync_slint_window_chrome(window.window(), dark);
        }
    });
}

pub(crate) fn open_auth_window() {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        let (theme_id_str, accent_id_str, system_dark, motion_enabled, respect_reduced) = state
            .settings
            .as_ref()
            .map(|w| {
                (
                    w.get_theme().to_string(),
                    w.get_accent().to_string(),
                    w.get_system_dark(),
                    w.get_motion_enabled(),
                    w.get_respect_reduced_motion(),
                )
            })
            .unwrap_or_else(|| {
                let guard = state.latest_values.lock_recover();
                (
                    theme_id(guard.appearance.theme).to_string(),
                    guard.appearance.accent.id().to_string(),
                    !prefers_light_theme(),
                    guard.motion.enabled,
                    guard.motion.respect_reduced_motion,
                )
            });

        if state.auth_window.is_none() {
            match create_auth_window(&AuthWindowInit {
                dock_hwnd: state.dock_hwnd,
                commands: &state.commands,
                font_family: &state.font_family,
                theme_id: &theme_id_str,
                accent_id: &accent_id_str,
                system_dark,
                motion_enabled,
                respect_reduced_motion: respect_reduced,
                view: &state.account_view,
            }) {
                Ok(window) => state.auth_window = Some(window),
                Err(error) => {
                    if let Some(settings) = state.settings.as_ref() {
                        settings.set_error_toast(format!("无法打开登录窗口：{error}").into());
                    }
                    return;
                }
            }
        }

        if let Some(window) = state.auth_window.as_ref() {
            sync_auth_window_appearance(
                window,
                &AuthWindowAppearance {
                    theme_id: &theme_id_str,
                    accent_id: &accent_id_str,
                    system_dark,
                    motion_enabled,
                    respect_reduced_motion: respect_reduced,
                    font_family: &state.font_family,
                },
                false,
            );
            apply_auth_window_view(window, &state.account_view, false);
            if show_auth_window(
                window,
                state.dock_hwnd,
                &theme_id_str,
                &accent_id_str,
                system_dark,
            ) {
                state.auth_window_open = true;
            }
        }
    });
}

pub(crate) fn on_auth_window_closed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.auth_window_open = false;
            state.maybe_quit_if_all_closed();
        }
    });
}

pub(crate) fn sync_open_auth_window_appearance(values: &SettingsValues, dark: bool) {
    UI_STATE.with_borrow(|slot| {
        let Some(state) = slot.as_ref() else {
            return;
        };
        let Some(window) = state.auth_window.as_ref() else {
            return;
        };
        let sys_dark = state
            .settings
            .as_ref()
            .map(SettingsWindow::get_system_dark)
            .unwrap_or_else(|| !prefers_light_theme());
        sync_auth_window_appearance(
            window,
            &AuthWindowAppearance {
                theme_id: theme_id(values.appearance.theme),
                accent_id: values.appearance.accent.id(),
                system_dark: sys_dark,
                motion_enabled: values.motion.enabled,
                respect_reduced_motion: values.motion.respect_reduced_motion,
                font_family: &state.font_family,
            },
            false,
        );
        if state.auth_window_open {
            settings_window::sync_slint_window_chrome(window.window(), dark);
        }
    });
}

fn sync_feedback_files_model(window: &SettingsWindow, files: &[SelectedFeedbackFile]) {
    let items: Vec<FeedbackAttachmentItem> = files
        .iter()
        .map(|f| FeedbackAttachmentItem {
            name: f.name.clone().into(),
            size_text: f.size_text.clone().into(),
            path: f.path.clone().into(),
        })
        .collect();
    window.set_feedback_files(ModelRc::new(VecModel::from(items)));
}

pub(crate) fn pick_feedback_files_for_settings() {
    const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
    const MAX_ATTACHMENTS: usize = 5;

    let owner = UI_STATE.with_borrow(|slot| {
        let mut hwnd = HWND::default();
        if let Some(state) = slot.as_ref()
            && let Some(window) = state.settings.as_ref()
        {
            window.window().with_winit_window(|native| {
                use slint::winit_030::winit::raw_window_handle::{
                    HasWindowHandle, RawWindowHandle,
                };
                if let Ok(handle) = native.window_handle()
                    && let RawWindowHandle::Win32(win32) = handle.as_raw()
                {
                    hwnd = HWND(win32.hwnd.get() as *mut _);
                }
            });
        }
        hwnd
    });

    let picked = match pick_feedback_files(owner) {
        Ok(paths) => paths,
        Err(error) => {
            UI_STATE.with_borrow(|slot| {
                if let Some(state) = slot.as_ref()
                    && let Some(window) = state.settings.as_ref()
                {
                    window.set_error_toast(error.into());
                }
            });
            return;
        }
    };
    if picked.is_empty() {
        return;
    }

    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        let mut warning: Option<String> = None;
        for path in picked {
            if state.selected_feedback_files.len() >= MAX_ATTACHMENTS {
                warning = Some("最多只能添加 5 个附件。".into());
                break;
            }
            let path_str = path.to_string_lossy().into_owned();
            if state
                .selected_feedback_files
                .iter()
                .any(|item| item.path.eq_ignore_ascii_case(&path_str))
            {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                warning = Some(format!("无法读取文件：{name}"));
                continue;
            };
            if !meta.is_file() || meta.len() == 0 {
                warning = Some(format!("不支持空文件：{name}"));
                continue;
            }
            if meta.len() > MAX_ATTACHMENT_BYTES {
                warning = Some(format!("文件 {name} 超过 20 MB 限制。"));
                continue;
            }
            state.selected_feedback_files.push(SelectedFeedbackFile {
                name,
                size_text: format_byte_size(meta.len()),
                path: path_str,
            });
        }
        if let Some(window) = state.settings.as_ref() {
            sync_feedback_files_model(window, &state.selected_feedback_files);
            if let Some(msg) = warning {
                window.set_error_toast(msg.into());
            }
        }
    });
}

pub(crate) fn remove_feedback_file_at(index: i32) {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        let idx = index as usize;
        if index >= 0 && idx < state.selected_feedback_files.len() {
            state.selected_feedback_files.remove(idx);
            if let Some(window) = state.settings.as_ref() {
                sync_feedback_files_model(window, &state.selected_feedback_files);
            }
        }
    });
}

pub(crate) fn submit_desktop_feedback_with_files(
    category: String,
    title: String,
    description: String,
    attach_logs: bool,
) {
    UI_STATE.with_borrow(|slot| {
        let Some(state) = slot.as_ref() else {
            return;
        };
        let extra_files: Vec<String> = state
            .selected_feedback_files
            .iter()
            .map(|f| f.path.clone())
            .collect();
        let _ = state.commands.send(SettingsCommand::SubmitDesktopFeedback {
            category,
            title,
            description,
            attach_logs,
            extra_files,
        });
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
            if state
                .settings
                .as_ref()
                .is_some_and(|window| window.get_page() != 2 || !window.get_subpage().is_empty())
            {
                state.stop_hotkey_recording();
            }
            state.sync_live_timer();
        }
    });
}

pub(crate) fn stop_hotkey_recording() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.stop_hotkey_recording();
        }
    });
}

pub(crate) fn on_hotkey_recording_changed(active: bool) {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        if !active {
            state.stop_hotkey_recording();
            let _ = state.commands.send(SettingsCommand::SuspendHotkeys(false));
            return;
        }

        state.hotkey_recorder.start(sample_hotkey_keyboard());
        if let Some(window) = state.settings.as_ref() {
            window.set_toggle_hotkey_preview("".into());
            window.set_error_toast("".into());
        }
        let _ = state.commands.send(SettingsCommand::SuspendHotkeys(true));
        state.hotkey_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(25),
            || {
                UI_STATE.with_borrow_mut(|slot| {
                    let Some(state) = slot.as_mut() else {
                        return;
                    };
                    if !state.settings_open {
                        state.stop_hotkey_recording();
                        return;
                    }
                    let outcome = state.hotkey_recorder.poll(sample_hotkey_keyboard());
                    let Some(window) = state.settings.as_ref() else {
                        state.stop_hotkey_recording();
                        return;
                    };
                    match outcome {
                        HotkeyPollOutcome::Idle => {}
                        HotkeyPollOutcome::Preview(text) => {
                            window.set_toggle_hotkey_preview(text.into());
                        }
                        HotkeyPollOutcome::Committed(binding) => {
                            state.hotkey_timer.stop();
                            window.set_toggle_hotkey_recording(false);
                            window.set_toggle_hotkey_preview("".into());
                            commit_toggle_hotkey(
                                window,
                                &state.latest_values,
                                &state.commands,
                                binding,
                            );
                        }
                        HotkeyPollOutcome::Rejected(msg) => {
                            window.set_error_toast(msg.into());
                        }
                        HotkeyPollOutcome::Cancelled => {
                            state.hotkey_timer.stop();
                            window.set_toggle_hotkey_recording(false);
                            window.set_toggle_hotkey_preview("".into());
                            let _ = state.commands.send(SettingsCommand::SuspendHotkeys(false));
                        }
                    }
                });
            },
        );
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
        if let Some(window) = state.font_manager_window.as_ref() {
            apply_font_catalog_to_font_manager(
                window,
                &state.font_catalog,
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
        if let Some(window) = state.font_manager_window.as_ref() {
            apply_font_catalog_to_font_manager(
                window,
                &state.font_catalog,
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

pub(crate) fn sync_ui_fonts_from_ids(zh_id: &str, en_id: &str) {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            let resolved = state.font_manager.apply_pair(zh_id, en_id);
            state.apply_resolved_font_pair(resolved);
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
    let resolved_fonts = font_manager.apply_pair(
        boot.values.appearance.dock_font.as_id(),
        boot.values.appearance.dock_font_en.as_id(),
    );
    let cmd_tx = ipc::spawn_ipc_threads(dock_hwnd_arg);

    let latest_values = Arc::new(Mutex::new(boot.values.clone()));
    let mut state = UiAppState {
        dock_hwnd: dock_hwnd_arg,
        commands: cmd_tx,
        latest_values,
        settings: None,
        font_manager_window: None,
        update_window: None,
        auth_window: None,
        notice: None,
        settings_open: false,
        font_manager_open: false,
        update_window_open: false,
        auth_window_open: false,
        notice_open: false,
        selected_feedback_files: Vec::new(),
        font_id: resolved_fonts.zh_id,
        font_en_id: resolved_fonts.en_id,
        font_family: resolved_fonts.primary_family,
        font_catalog,
        font_lists,
        font_manager,
        font_manage: boot.font_manage.clone(),
        selected_font_ids: HashSet::new(),
        update_view: boot.update_view.clone(),
        diagnostics_view: boot.diagnostics_view.clone(),
        toggle_hotkey_status: boot.toggle_hotkey_status.clone(),
        account_view: boot.account_view.clone(),
        feedback_view: boot.feedback_view.clone(),
        app_version: boot.app_version.clone(),
        startup_enabled: boot.startup_enabled,
        startup_mode: boot.startup_mode,
        live_timer: slint::Timer::default(),
        live_timer_running: false,
        hotkey_timer: slint::Timer::default(),
        hotkey_recorder: HotkeyRecorder::default(),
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
        UiLaunchMode::Update => {
            let theme_str = theme_id(boot.values.appearance.theme);
            let accent_str = boot.values.appearance.accent.id();
            let Ok(window) = create_update_window(&UpdateWindowInit {
                dock_hwnd: state.dock_hwnd,
                commands: &state.commands,
                font_family: &state.font_family,
                theme_id: theme_str,
                accent_id: accent_str,
                system_dark: boot.system_dark,
                motion_enabled: boot.values.motion.enabled,
                respect_reduced_motion: boot.values.motion.respect_reduced_motion,
                view: &state.update_view,
            }) else {
                return ExitCode::FAILURE;
            };
            if show_update_window(
                &window,
                state.dock_hwnd,
                theme_str,
                accent_str,
                boot.system_dark,
            ) {
                state.update_window_open = true;
            }
            state.update_window = Some(window);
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
    if SettingsWindow::new().is_err()
        || FontManagerWindow::new().is_err()
        || UpdateWindow::new().is_err()
        || AuthWindow::new().is_err()
        || NoticeDialog::new().is_err()
    {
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
                if let Some(fm) = state.font_manager_window.as_ref() {
                    let _ = fm.hide();
                }
                if let Some(uw) = state.update_window.as_ref() {
                    let _ = uw.hide();
                }
                if let Some(aw) = state.auth_window.as_ref() {
                    let _ = aw.hide();
                }
                if let Some(dialog) = state.notice.as_ref() {
                    let _ = dialog.hide();
                }
                let _ = slint::quit_event_loop();
            }
            DockToUiEvent::UpdateSettings(update) => {
                let mut update = *update;
                let was_busy = state.font_manage.busy;
                let font_manage_update = update.font_manage.take();
                if let Some(font_manage) = font_manage_update.as_ref() {
                    state.font_manage = font_manage.clone();
                    if was_busy && !state.font_manage.busy && update.available_fonts.is_some() {
                        state.selected_font_ids.clear();
                    }
                    if let Some(fm) = state.font_manager_window.as_ref() {
                        apply_font_manage_view_to_font_manager(fm, font_manage, true);
                    }
                }
                let mut catalog_updated = false;
                if let Some(catalog) = update.available_fonts.take() {
                    catalog_updated = true;
                    state.font_catalog = catalog.clone();
                    state
                        .selected_font_ids
                        .retain(|id| catalog.iter().any(|entry| &entry.id == id));
                    state.font_lists = Arc::new(FontCatalogLists::from_catalog(&catalog));
                    state.font_manager.update_catalog(catalog.clone());
                    if let Some(window) = state.settings.as_ref() {
                        apply_font_pickers_to_settings_window(window, &catalog, &state.font_lists);
                    }
                    if let Some(fm) = state.font_manager_window.as_ref() {
                        apply_font_catalog_to_font_manager(fm, &catalog, &state.selected_font_ids);
                    }
                }
                if let Some(diagnostics_view) = update.diagnostics_view.as_ref() {
                    state.diagnostics_view = diagnostics_view.clone();
                }
                if let Some(status) = update.toggle_hotkey_status.as_ref() {
                    state.toggle_hotkey_status = status.clone();
                }
                if let Some(account_view) = update.account_view.as_ref() {
                    let just_logged_in = !state.account_view.logged_in && account_view.logged_in;
                    state.account_view = account_view.clone();
                    if let Some(aw) = state.auth_window.as_ref() {
                        apply_auth_window_view(aw, account_view, just_logged_in);
                        if just_logged_in && state.auth_window_open {
                            let (theme_str, accent_str, sys_dark) = state
                                .settings
                                .as_ref()
                                .map(|w| {
                                    (
                                        w.get_theme().to_string(),
                                        w.get_accent().to_string(),
                                        w.get_system_dark(),
                                    )
                                })
                                .unwrap_or_else(|| {
                                    let g = state.latest_values.lock_recover();
                                    (
                                        theme_id(g.appearance.theme).into(),
                                        g.appearance.accent.id().into(),
                                        !prefers_light_theme(),
                                    )
                                });
                            let _ = show_auth_window(
                                aw,
                                state.dock_hwnd,
                                &theme_str,
                                &accent_str,
                                sys_dark,
                            );
                        }
                    }
                }
                if let Some(feedback_view) = update.feedback_view.as_ref() {
                    let ticket_created = state.feedback_view.last_ticket_code.is_empty()
                        && !feedback_view.last_ticket_code.is_empty();
                    state.feedback_view = feedback_view.clone();
                    if ticket_created {
                        state.selected_feedback_files.clear();
                        if let Some(window) = state.settings.as_ref() {
                            sync_feedback_files_model(window, &state.selected_feedback_files);
                        }
                    }
                }
                if let Some((enabled, mode)) = update.startup {
                    state.startup_enabled = enabled;
                    state.startup_mode = mode;
                }
                if let Some(view) = update.update_view.as_ref() {
                    state.update_view = view.clone();
                    if let Some(uw) = state.update_window.as_ref() {
                        apply_update_window_view(uw, view);
                    }
                }
                let mut values_for_sync: Option<SettingsValues> = None;
                if let Some(values) = update.values.as_ref() {
                    *state.latest_values.lock_recover() = values.clone();
                    values_for_sync = Some(values.clone());
                    let next_zh = values.appearance.dock_font.as_id();
                    let next_en = values.appearance.dock_font_en.as_id();
                    if catalog_updated || next_zh != state.font_id || next_en != state.font_en_id {
                        let resolved = state.font_manager.apply_pair(next_zh, next_en);
                        state.apply_resolved_font_pair(resolved);
                    }
                } else if catalog_updated {
                    let (cur_zh, cur_en) = {
                        let guard = state.latest_values.lock_recover();
                        (
                            guard.appearance.dock_font.as_id().to_string(),
                            guard.appearance.dock_font_en.as_id().to_string(),
                        )
                    };
                    let resolved = state.font_manager.apply_pair(&cur_zh, &cur_en);
                    state.apply_resolved_font_pair(resolved);
                }

                if state.settings.is_none() && update.show {
                    let values = update
                        .values
                        .clone()
                        .unwrap_or_else(|| state.latest_values.lock_recover().clone());
                    let view = update
                        .update_view
                        .clone()
                        .unwrap_or_else(|| state.update_view.clone());
                    let sys_dark = update.system_dark.unwrap_or_else(|| !prefers_light_theme());
                    if let Ok(window) = state.create_window(&values, sys_dark, &view) {
                        state.settings = Some(window);
                    }
                }
                let sys_dark_override = update.system_dark;
                if let Some(window) = state.settings.as_ref() {
                    let showed = apply_settings_update(window, update, &state.font_lists);
                    if showed {
                        state.settings_open = true;
                    }
                    if let Some(fm) = state.font_manager_window.as_ref() {
                        let dark = is_dark_mode(
                            theme_mode_from_id(window.get_theme().as_str()),
                            window.get_system_dark(),
                        );
                        sync_font_manager_appearance(
                            fm,
                            window.get_theme().as_str(),
                            window.get_system_dark(),
                            window.get_motion_enabled(),
                            window.get_respect_reduced_motion(),
                            &state.font_family,
                            false,
                        );
                        if state.font_manager_open {
                            settings_window::sync_slint_window_chrome(fm.window(), dark);
                        }
                    }
                    if let Some(uw) = state.update_window.as_ref() {
                        let dark = is_dark_mode(
                            theme_mode_from_id(window.get_theme().as_str()),
                            window.get_system_dark(),
                        );
                        sync_update_window_appearance(
                            uw,
                            &UpdateWindowAppearance {
                                theme_id: window.get_theme().as_str(),
                                accent_id: window.get_accent().as_str(),
                                system_dark: window.get_system_dark(),
                                motion_enabled: window.get_motion_enabled(),
                                respect_reduced_motion: window.get_respect_reduced_motion(),
                                font_family: &state.font_family,
                            },
                            false,
                        );
                        if state.update_window_open {
                            settings_window::sync_slint_window_chrome(uw.window(), dark);
                        }
                    }
                    if let Some(aw) = state.auth_window.as_ref() {
                        let dark = is_dark_mode(
                            theme_mode_from_id(window.get_theme().as_str()),
                            window.get_system_dark(),
                        );
                        sync_auth_window_appearance(
                            aw,
                            &AuthWindowAppearance {
                                theme_id: window.get_theme().as_str(),
                                accent_id: window.get_accent().as_str(),
                                system_dark: window.get_system_dark(),
                                motion_enabled: window.get_motion_enabled(),
                                respect_reduced_motion: window.get_respect_reduced_motion(),
                                font_family: &state.font_family,
                            },
                            false,
                        );
                        if state.auth_window_open {
                            settings_window::sync_slint_window_chrome(aw.window(), dark);
                        }
                    }
                } else if let Some(values) = values_for_sync.as_ref() {
                    let sys_dark = sys_dark_override.unwrap_or_else(|| !prefers_light_theme());
                    let dark = is_dark_mode(values.appearance.theme, sys_dark);
                    if let Some(fm) = state.font_manager_window.as_ref() {
                        sync_font_manager_appearance(
                            fm,
                            theme_id(values.appearance.theme),
                            sys_dark,
                            values.motion.enabled,
                            values.motion.respect_reduced_motion,
                            &state.font_family,
                            false,
                        );
                        if state.font_manager_open {
                            settings_window::sync_slint_window_chrome(fm.window(), dark);
                        }
                    }
                    if let Some(uw) = state.update_window.as_ref() {
                        sync_update_window_appearance(
                            uw,
                            &UpdateWindowAppearance {
                                theme_id: theme_id(values.appearance.theme),
                                accent_id: values.appearance.accent.id(),
                                system_dark: sys_dark,
                                motion_enabled: values.motion.enabled,
                                respect_reduced_motion: values.motion.respect_reduced_motion,
                                font_family: &state.font_family,
                            },
                            false,
                        );
                        if state.update_window_open {
                            settings_window::sync_slint_window_chrome(uw.window(), dark);
                        }
                    }
                    if let Some(aw) = state.auth_window.as_ref() {
                        sync_auth_window_appearance(
                            aw,
                            &AuthWindowAppearance {
                                theme_id: theme_id(values.appearance.theme),
                                accent_id: values.appearance.accent.id(),
                                system_dark: sys_dark,
                                motion_enabled: values.motion.enabled,
                                respect_reduced_motion: values.motion.respect_reduced_motion,
                                font_family: &state.font_family,
                            },
                            false,
                        );
                        if state.auth_window_open {
                            settings_window::sync_slint_window_chrome(aw.window(), dark);
                        }
                    }
                }
                state.sync_live_timer();
            }
            DockToUiEvent::UpdateWindow(update) => {
                let update = *update;
                if let Some(view) = update.view {
                    state.update_view = view;
                    if let Some(window) = state.settings.as_ref() {
                        settings_window::apply_update_view(window, &state.update_view);
                    }
                }
                let (theme_mode, accent, motion_enabled, reduced) = {
                    let guard = state.latest_values.lock_recover();
                    (
                        update.theme.unwrap_or(guard.appearance.theme),
                        update.accent.unwrap_or(guard.appearance.accent),
                        guard.motion.enabled,
                        guard.motion.respect_reduced_motion,
                    )
                };
                let theme_str = theme_id(theme_mode);
                let accent_str = accent.id();
                let sys_dark = update.system_dark.unwrap_or_else(|| {
                    state
                        .settings
                        .as_ref()
                        .map(SettingsWindow::get_system_dark)
                        .unwrap_or_else(|| !prefers_light_theme())
                });
                if state.update_window.is_none()
                    && update.show
                    && let Ok(window) = create_update_window(&UpdateWindowInit {
                        dock_hwnd: state.dock_hwnd,
                        commands: &state.commands,
                        font_family: &state.font_family,
                        theme_id: theme_str,
                        accent_id: accent_str,
                        system_dark: sys_dark,
                        motion_enabled,
                        respect_reduced_motion: reduced,
                        view: &state.update_view,
                    })
                {
                    state.update_window = Some(window);
                }
                if let Some(uw) = state.update_window.as_ref() {
                    apply_update_window_view(uw, &state.update_view);
                    sync_update_window_appearance(
                        uw,
                        &UpdateWindowAppearance {
                            theme_id: theme_str,
                            accent_id: accent_str,
                            system_dark: sys_dark,
                            motion_enabled,
                            respect_reduced_motion: reduced,
                            font_family: &state.font_family,
                        },
                        false,
                    );
                    if update.show {
                        if show_update_window(uw, state.dock_hwnd, theme_str, accent_str, sys_dark)
                        {
                            state.update_window_open = true;
                        }
                    } else if state.update_window_open {
                        let dark = is_dark_mode(theme_mode, sys_dark);
                        settings_window::sync_slint_window_chrome(uw.window(), dark);
                    }
                }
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
    use std::rc::Rc;

    use dock_core::models::{DockFont, HotkeyBinding, HotkeyModifiers};
    use dock_core::settings_ipc::{NoticeKind, ReleaseRouteMode};
    use dock_platform_windows::HotkeyKeyboardSample;
    use slint::platform::WindowAdapter;

    use super::*;
    use crate::fonts::{
        apply_font_catalog_to_font_manager, apply_font_manage_view_to_font_manager,
        apply_font_pickers_to_settings_window,
    };
    use crate::settings_window::{
        HotkeyPollOutcome, HotkeyRecorder, apply_diagnostics_view, apply_hotkey_statuses,
        apply_update_view, populate_values, values_from_window,
    };
    use crate::update_window::apply_update_window_view;

    #[test]
    fn about_page_update_window_and_notice_dialog_initialize_and_update() {
        ensure_test_platform();
        let window = SettingsWindow::new().expect("settings component should initialize");
        let fm_window = FontManagerWindow::new().expect("font manager component should initialize");
        let update_win = UpdateWindow::new().expect("update window component should initialize");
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

        // Discovered new version (Available, not yet downloaded)
        snapshot.checking = false;
        snapshot.latest_version = "0.5.3".into();
        snapshot.source = "CNB（32 ms）".into();
        snapshot.installer_size = 24_500_000;
        snapshot.release_notes = "• 优化更新体验".into();
        snapshot.status = "发现新版本 v0.5.3，可在更新窗口中下载安装。".into();
        apply_update_view(&window, &snapshot);
        apply_update_window_view(&update_win, &snapshot);
        assert!(!update_win.get_downloading());
        assert!(!update_win.get_ready());
        assert_eq!(update_win.get_latest_version().as_str(), "0.5.3");
        assert!(!update_win.get_installer_size_text().is_empty());

        // Downloading with cancel enabled
        snapshot.downloading = true;
        snapshot.can_cancel = true;
        snapshot.progress = 42;
        snapshot.status = "正在从 CNB 下载 v0.5.3（42% · 2.1 MB/s）…".into();
        apply_update_view(&window, &snapshot);
        apply_update_window_view(&update_win, &snapshot);
        assert!(window.get_update_downloading());
        assert!(update_win.get_downloading());
        assert!(update_win.get_can_cancel());
        assert_eq!(window.get_update_version().as_str(), "0.5.3");
        assert_eq!(window.get_update_source().as_str(), "CNB（32 ms）");
        assert!((update_win.get_progress() - 0.42).abs() < 0.001);

        // Cancelled preserving partial checkpoint
        snapshot.downloading = false;
        snapshot.can_cancel = false;
        snapshot.has_partial = true;
        snapshot.status = "已取消下载（已保留断点，可随时继续）。".into();
        apply_update_window_view(&update_win, &snapshot);
        assert!(!update_win.get_downloading());
        assert!(update_win.get_has_partial());

        // Download failure error surface
        snapshot.error = "网络超时".into();
        apply_update_window_view(&update_win, &snapshot);
        assert_eq!(update_win.get_error().as_str(), "网络超时");

        // Ready (verified, no progress bar / ready to install)
        snapshot.error.clear();
        snapshot.has_partial = false;
        snapshot.ready = true;
        snapshot.progress = 100;
        apply_update_view(&window, &snapshot);
        apply_update_window_view(&update_win, &snapshot);
        assert!(!window.get_update_downloading());
        assert!(window.get_update_ready());
        assert!(update_win.get_ready());
        assert!(!update_win.get_downloading());

        snapshot.ready = false;
        snapshot.launching = true;
        apply_update_view(&window, &snapshot);
        apply_update_window_view(&update_win, &snapshot);
        assert!(window.get_update_launching());
        assert!(update_win.get_launching());

        // Switch UI to About page and confirm all properties bind cleanly.
        window.set_page(6);
        assert_eq!(window.get_page(), 6);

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
            ..Default::default()
        };
        apply_diagnostics_view(&window, &diag);
        window.set_page(5);
        assert_eq!(window.get_page(), 5);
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
                local: false,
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
                local: true,
            },
        ];
        let lists = FontCatalogLists::from_catalog(&catalog);
        assert!(
            lists
                .zh_labels
                .iter()
                .all(|label| !label.contains("MB") && !label.contains("KB"))
        );
        apply_font_pickers_to_settings_window(&window, &catalog, &lists);
        apply_font_catalog_to_font_manager(&fm_window, &catalog, &HashSet::new());
        apply_font_manage_view_to_font_manager(
            &fm_window,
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
                error: "测试错误弹窗".into(),
            },
            true,
        );
        assert!(fm_window.get_requires_uac());
        assert_eq!(fm_window.get_catalog_tag().as_str(), "v1.0.0");
        assert_eq!(fm_window.get_error_toast().as_str(), "测试错误弹窗");
        assert_eq!(window.get_installed_fonts_summary().as_str(), "已安装 2 套");
        let initial = SettingsValues::default();
        populate_values(&window, &initial, &lists);
        assert_eq!(window.get_dock_font().as_str(), "system");
        assert_eq!(window.get_dock_font_en().as_str(), "system");
        assert_eq!(window.get_font_zh_index(), 0);
        assert_eq!(window.get_font_en_index(), 1);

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
        assert!(window.get_font_zh_index() > 0);
        assert!(window.get_font_en_index() > 1);

        window.set_error_toast("示例错误提示".into());
        assert_eq!(window.get_error_toast().as_str(), "示例错误提示");

        window.set_page(5);
        window.set_subpage("open-source".into());
        assert_eq!(window.get_subpage().as_str(), "open-source");
        window.set_page(2);
        window.set_subpage("".into());
        assert_eq!(window.get_subpage().as_str(), "");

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

        // Verify Behavior page properties & hotkey status sync.
        window.set_page(2);
        assert_eq!(window.get_page(), 2);
        apply_hotkey_statuses(
            &window,
            Some(&HotkeyStatusView {
                active: true,
                status: "已生效：Ctrl + Alt + D".into(),
            }),
        );
        assert!(window.get_toggle_hotkey_active());
        assert_eq!(
            window.get_toggle_hotkey_status().as_str(),
            "已生效：Ctrl + Alt + D"
        );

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

        let mut recorder = HotkeyRecorder::default();
        recorder.start(HotkeyKeyboardSample::default());
        assert!(recorder.is_active());

        // Holding Ctrl alone shows a modifier preview and never commits Ctrl+Q.
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample {
                ctrl: true,
                ..Default::default()
            }),
            HotkeyPollOutcome::Preview("Ctrl + …".to_string())
        );
        assert!(recorder.is_active());
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample {
                ctrl: true,
                alt: true,
                ..Default::default()
            }),
            HotkeyPollOutcome::Preview("Ctrl + Alt + …".to_string())
        );
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample::default()),
            HotkeyPollOutcome::Preview(String::new())
        );

        // Bare letter key is rejected while keeping recorder active; holding it is idle.
        assert!(matches!(
            recorder.poll(HotkeyKeyboardSample {
                key: Some(0x41),
                ..Default::default()
            }),
            HotkeyPollOutcome::Rejected(_)
        ));
        assert!(recorder.is_active());
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample {
                key: Some(0x41),
                ..Default::default()
            }),
            HotkeyPollOutcome::Idle
        );

        // Release then press Ctrl + Alt + D commits and stops recording.
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample::default()),
            HotkeyPollOutcome::Idle
        );
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample {
                ctrl: true,
                alt: true,
                key: Some(0x44),
                ..Default::default()
            }),
            HotkeyPollOutcome::Committed(HotkeyBinding {
                enabled: true,
                modifiers: HotkeyModifiers {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
                key: 0x44,
            })
        );
        assert!(!recorder.is_active());

        // Standalone F5 commits, and Escape cancels cleanly.
        recorder.start(HotkeyKeyboardSample::default());
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample {
                key: Some(0x74),
                ..Default::default()
            }),
            HotkeyPollOutcome::Committed(HotkeyBinding {
                enabled: true,
                modifiers: HotkeyModifiers::default(),
                key: 0x74,
            })
        );
        recorder.start(HotkeyKeyboardSample::default());
        assert_eq!(
            recorder.poll(HotkeyKeyboardSample {
                escape: true,
                ..Default::default()
            }),
            HotkeyPollOutcome::Cancelled
        );
        assert!(!recorder.is_active());
    }

    fn ensure_test_platform() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct TestPlatform;
        impl slint::platform::Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                let msw = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
                LAST_TEST_WINDOW.with(|slot| *slot.borrow_mut() = Some(msw.clone()));
                Ok(msw)
            }
        }
        let _ = slint::platform::set_platform(Box::new(TestPlatform));
    }

    thread_local! {
        static LAST_TEST_WINDOW: RefCell<Option<std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    }

    fn pump_software_window(
        msw: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
        buffer: &mut slint::SharedPixelBuffer<slint::Rgb8Pixel>,
    ) {
        slint::platform::update_timers_and_animations();
        msw.window().request_redraw();
        let _ = msw.draw_if_needed(|renderer| {
            let stride = buffer.width() as usize;
            renderer.render(buffer.make_mut_slice(), stride);
        });
    }

    fn click_logical(
        msw: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
        x: f32,
        y: f32,
    ) {
        use slint::LogicalPosition;
        use slint::platform::{PointerEventButton, WindowEvent};
        let pos = LogicalPosition::new(x, y);
        msw.window()
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
        msw.window().dispatch_event(WindowEvent::PointerPressed {
            position: pos,
            button: PointerEventButton::Left,
        });
        msw.window().dispatch_event(WindowEvent::PointerReleased {
            position: pos,
            button: PointerEventButton::Left,
        });
    }

    #[test]
    fn dock_select_clicks_without_wheel_drift() {
        use slint::platform::WindowEvent;
        use slint::{LogicalPosition, PhysicalSize, Rgb8Pixel, SharedPixelBuffer};
        use std::cell::Cell;

        ensure_test_platform();
        let window = SettingsWindow::new().expect("settings component should initialize");
        let msw = LAST_TEST_WINDOW
            .with(|slot| slot.borrow().clone())
            .expect("software window adapter should be captured");

        window.set_available_width(1920.0);
        window.set_available_height(1080.0);
        window.set_motion_enabled(false);
        window.set_theme("system".into());
        window.set_startup_enabled(false);
        window.set_page(0);
        window.set_subpage("".into());

        let changes = Rc::new(Cell::new(0usize));
        let changes_ref = Rc::clone(&changes);
        window.on_settings_changed(move || {
            changes_ref.set(changes_ref.get() + 1);
        });

        msw.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        msw.set_size(PhysicalSize::new(980, 720));
        window.show().expect("show test window");

        let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(980, 720);
        pump_software_window(&msw, &mut buffer);

        // Click the `颜色主题` DockSelect on GeneralPage, then pick index 2 (`深色`).
        click_logical(&msw, 824.0, 179.0);
        pump_software_window(&msw, &mut buffer);
        click_logical(&msw, 824.0, 284.0);
        pump_software_window(&msw, &mut buffer);

        assert_eq!(window.get_theme().as_str(), "dark");
        assert_eq!(changes.get(), 1);

        // Reset from parent state (`system`), reopen, and pick index 1 (`浅色`) to verify the
        // declarative `current-index` binding stays alive after selection.
        window.set_theme("system".into());
        pump_software_window(&msw, &mut buffer);
        click_logical(&msw, 824.0, 179.0);
        pump_software_window(&msw, &mut buffer);
        click_logical(&msw, 824.0, 252.0);
        pump_software_window(&msw, &mut buffer);

        assert_eq!(window.get_theme().as_str(), "light");
        assert_eq!(changes.get(), 2);

        // Verify the scrollable DockSelect path (`use-scroll`, model.length > 7) right on GeneralPage.
        let zh_picked = Rc::new(Cell::new(-1i32));
        let zh_picked_ref = Rc::clone(&zh_picked);
        window.on_font_zh_selected(move |idx| {
            zh_picked_ref.set(idx);
        });
        let many_fonts: Vec<slint::SharedString> =
            (0..10).map(|i| format!("Font Option {i}").into()).collect();
        window.set_font_zh_labels(Rc::new(slint::VecModel::from(many_fonts)).into());
        window.set_font_zh_index(0);
        pump_software_window(&msw, &mut buffer);

        // On GeneralPage (`颜色主题` row ends ~204px, `字体` label + `Dock 字体` CardHeader -> first row `DockSelect` at y ≈ 333).
        click_logical(&msw, 804.0, 333.0);
        pump_software_window(&msw, &mut buffer);
        click_logical(&msw, 804.0, 415.0);
        pump_software_window(&msw, &mut buffer);
        assert!(
            zh_picked.get() > 0,
            "scrollable DockSelect option click should fire selected callback, got {}",
            zh_picked.get()
        );

        // Mouse wheel scrolling while hovering/focused on DockSelect must scroll the page instead
        // of altering the selected theme or firing `settings-changed`.
        msw.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(804.0, 333.0),
        });
        msw.window().dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(804.0, 333.0),
            delta_x: 0.0,
            delta_y: -60.0,
        });
        pump_software_window(&msw, &mut buffer);
        assert_eq!(window.get_theme().as_str(), "light");
        assert_eq!(changes.get(), 2);
    }
}
