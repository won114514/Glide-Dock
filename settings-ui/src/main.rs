//! On-demand Slint UI process for Glide-Dock (`SettingsWindow`, `FontManagerWindow`,
//! `UpdateWindow`, and `NoticeDialog`).
//!
//! Keeping Slint, Winit, Parley, ICU, and fontique isolated inside this
//! short-lived child process keeps `glide-dock.exe` completely free of UI
//! framework and font overhead while idle, and releases all UI resources back
//! to Windows as soon as all windows close.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::process::ExitCode;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dock_core::LockRecover;
use dock_core::fonts::FontCatalogEntry;
use dock_core::settings_ipc::{
    DockToUiEvent, HotkeyStatusView, NoticeUpdate, SettingsCommand, SettingsDiagnosticsView,
    SettingsFontManageView, SettingsUpdateView, SettingsValues, StartupChoice, UiBootstrap,
    UiLaunchMode,
};
use dock_core::theme::ThemeMode;
use dock_platform_windows::fonts::load_font_catalog;
use dock_platform_windows::{ComGuard, prefers_light_theme, sample_hotkey_keyboard};
use slint::ComponentHandle;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

mod appearance;
use appearance::{
    WindowAppearance, sync_font_manager_appearance, sync_notice_appearance,
    sync_update_window_appearance,
};
mod font_manager_window;
mod fonts;
mod ipc;
mod notice;
#[cfg(any(debug_assertions, feature = "preview"))]
mod preview;
mod settings_window;
mod update_window;

use font_manager_window::{
    FontManagerWindowInit, create_font_manager_window, show_font_manager_window,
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
    UpdateWindowInit, apply_update_window_view, create_update_window, show_update_window,
};

slint::include_modules!();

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
    notice: Option<NoticeDialog>,
    settings_open: bool,
    font_manager_open: bool,
    update_window_open: bool,
    notice_open: bool,
    font_id: String,
    font_en_id: String,
    font_family: String,
    font_catalog: Arc<[FontCatalogEntry]>,
    font_lists: Arc<FontCatalogLists>,
    font_manager: Arc<FontManager>,
    font_manage: SettingsFontManageView,
    local_catalog_pending: bool,
    font_loader: fonts::FontLoader,
    font_request: (String, String),
    font_rows: HashMap<String, usize>,
    selected_font_ids: HashSet<String>,
    update_view: SettingsUpdateView,
    diagnostics_view: SettingsDiagnosticsView,
    toggle_hotkey_status: HotkeyStatusView,
    app_version: String,
    config_dir: String,
    startup_enabled: bool,
    startup_mode: StartupChoice,
    store: bool,
    live_timer: slint::Timer,
    live_timer_running: bool,
    hotkey_timer: slint::Timer,
    hotkey_recorder: HotkeyRecorder,
}

impl UiAppState {
    fn request_fonts(&mut self, zh: &str, en: &str) {
        self.font_request = (zh.into(), en.into());
        self.font_loader.request(&self.font_manager, zh, en);
    }
    fn sync_notice(&self, system_dark: Option<bool>) {
        if let Some(dialog) = &self.notice {
            let values = self.latest_values.lock_recover();
            let appearance = WindowAppearance {
                theme_id: theme_id(values.appearance.theme),
                accent_id: values.appearance.accent.id(),
                system_dark: system_dark.unwrap_or_else(|| !prefers_light_theme()),
                motion_enabled: values.motion.enabled,
                respect_reduced_motion: values.motion.respect_reduced_motion,
                font_family: &self.font_family,
            };
            sync_notice_appearance(dialog, &appearance, false);
            if self.notice_open {
                settings_window::sync_slint_window_chrome(
                    dialog.window(),
                    is_dark_mode(values.appearance.theme, appearance.system_dark),
                );
            }
        }
    }
    fn sync_live_timer(&mut self) {
        let needs_live = self.settings_open
            && self
                .settings
                .as_ref()
                .is_some_and(|window| window.get_page() == 4);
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
                            if window.get_page() == 4 {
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
            && !self.notice_open
        {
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
            config_dir: &self.config_dir,
            startup_enabled: self.startup_enabled,
            startup_mode: self.startup_mode,
            store: self.store,
            font_family: &self.font_family,
            font_catalog: &self.font_catalog,
            font_lists: &self.font_lists,
            system_dark,
            update_view,
            diagnostics_view: &self.diagnostics_view,
            toggle_hotkey_status: &self.toggle_hotkey_status,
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
                &WindowAppearance {
                    theme_id: &theme_str,
                    accent_id: self.latest_values.lock_recover().appearance.accent.id(),
                    system_dark: sys_dark,
                    motion_enabled,
                    respect_reduced_motion: reduced,
                    font_family: &self.font_family,
                },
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
                &WindowAppearance {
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

/// Hard maximum bootstrap JSON payload read from stdin (1 MiB).
const MAX_BOOTSTRAP_BYTES: u64 = 1024 * 1024;

pub(crate) fn on_settings_closed() {
    UI_STATE.with_borrow_mut(|slot| {
        if let Some(state) = slot.as_mut() {
            state.stop_hotkey_recording();
            state.settings_open = false;
            if let Some(fm) = state.font_manager_window.as_ref() {
                settings_window::invalidate_slint_window_chrome(fm.window());
                let _ = fm.hide();
            }
            state.font_manager_open = false;
            state.sync_live_timer();
            state.maybe_quit_if_all_closed();
        }
    });
    let _ = slint::invoke_from_event_loop(|| {
        UI_STATE.with_borrow_mut(|slot| {
            if let Some(state) = slot.as_mut()
                && !state.font_manager_open
            {
                state.font_manager_window = None;
            }
        });
    });
}

pub(crate) fn open_font_manager() {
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

        if state.font_manager_window.is_none() {
            match create_font_manager_window(&FontManagerWindowInit {
                dock_hwnd: state.dock_hwnd,
                commands: &state.commands,
                font_family: &state.font_family,
                theme_id: &theme_id_str,
                accent_id: &accent_id_str,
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
                        crate::settings_window::show_toast(
                            settings,
                            format!("无法打开字体资源管理器：{error}"),
                            false,
                        );
                    }
                    return;
                }
            }
        }

        if let Some(window) = state.font_manager_window.as_ref() {
            sync_font_manager_appearance(
                window,
                &WindowAppearance {
                    theme_id: &theme_id_str,
                    accent_id: &accent_id_str,
                    system_dark,
                    motion_enabled,
                    respect_reduced_motion: respect_reduced,
                    font_family: &state.font_family,
                },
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
            if let Some(fm) = state.font_manager_window.as_ref() {
                settings_window::invalidate_slint_window_chrome(fm.window());
            }
            state.maybe_quit_if_all_closed();
        }
    });
    // Drop the hidden popup outside winit's close callback to free Slint/GPU memory safely.
    let _ = slint::invoke_from_event_loop(|| {
        UI_STATE.with_borrow_mut(|slot| {
            if let Some(state) = slot.as_mut()
                && !state.font_manager_open
            {
                state.font_manager_window = None;
            }
        });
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
            &WindowAppearance {
                theme_id: theme_id(values.appearance.theme),
                accent_id: values.appearance.accent.id(),
                system_dark: sys_dark,
                motion_enabled: values.motion.enabled,
                respect_reduced_motion: values.motion.respect_reduced_motion,
                font_family: &state.font_family,
            },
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
                        crate::settings_window::show_toast(
                            settings,
                            format!("无法打开软件更新窗口：{error}"),
                            false,
                        );
                    }
                    return;
                }
            }
        }

        if let Some(window) = state.update_window.as_ref() {
            sync_update_window_appearance(
                window,
                &WindowAppearance {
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
            if let Some(uw) = state.update_window.as_ref() {
                settings_window::invalidate_slint_window_chrome(uw.window());
            }
            state.maybe_quit_if_all_closed();
        }
    });
    let _ = slint::invoke_from_event_loop(|| {
        UI_STATE.with_borrow_mut(|slot| {
            if let Some(state) = slot.as_mut()
                && !state.update_window_open
            {
                state.update_window = None;
            }
        });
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
            &WindowAppearance {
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

pub(crate) fn sync_open_notice_appearance(values: &SettingsValues, dark: bool) {
    UI_STATE.with_borrow(|slot| {
        let Some(state) = slot.as_ref() else {
            return;
        };
        let Some(dialog) = state.notice.as_ref() else {
            return;
        };
        let sys_dark = state
            .settings
            .as_ref()
            .map(SettingsWindow::get_system_dark)
            .unwrap_or_else(|| !prefers_light_theme());
        sync_notice_appearance(
            dialog,
            &WindowAppearance {
                theme_id: theme_id(values.appearance.theme),
                accent_id: values.appearance.accent.id(),
                system_dark: sys_dark,
                motion_enabled: values.motion.enabled,
                respect_reduced_motion: values.motion.respect_reduced_motion,
                font_family: &state.font_family,
            },
            false,
        );
        if state.notice_open {
            settings_window::sync_slint_window_chrome(dialog.window(), dark);
        }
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
                            crate::settings_window::show_toast(window, msg, false);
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
        let Some(&index) = state.font_rows.get(&normalized) else {
            return;
        };
        if !state.selected_font_ids.remove(&normalized) {
            state.selected_font_ids.insert(normalized);
        }
        if let Some(window) = state.font_manager_window.as_ref() {
            fonts::update_selection(
                window,
                &state.font_catalog,
                &state.font_rows,
                &state.selected_font_ids,
                index,
            );
        }
    });
}

pub(crate) fn on_font_clear_selection() {
    UI_STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return;
        };
        if state.font_manage.busy || state.selected_font_ids.is_empty() {
            return;
        }
        let previous = std::mem::take(&mut state.selected_font_ids);
        if let Some(window) = state.font_manager_window.as_ref() {
            fonts::clear_selection(
                window,
                &state.font_catalog,
                &state.font_rows,
                &previous,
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
            state.request_fonts(zh_id, en_id);
        }
    });
}

/// Debug-only cross-process smoke: trigger the production settings callback so the command
/// travels the real coalescing sender and `WM_COPYDATA` to a live dock, without synthetic
/// input. The dock side is exercised end to end; the caller asserts its persisted config.
#[cfg(debug_assertions)]
fn run_ipc_smoke(state: &UiAppState) {
    let Some(window) = state.settings.as_ref() else {
        return;
    };
    window.set_background_style("crystal".into());
    window.set_gpu_acceleration(true);
    window.set_auto_hide(true);
    window.invoke_settings_changed();
    // Exercise immediate close while the last Apply can still be coalescing.
}

/// Bind packaged settings windows to the primary `GlideDock` AUMID before any
/// HWND is created so the taskbar resolves the unplated `Square44x44Logo`
/// without needing a separate `AppListEntry="none"` manifest entry.
fn bind_packaged_aumid() {
    use windows::ApplicationModel::Package;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::HSTRING;

    let Ok(package) = Package::Current() else {
        return;
    };
    let Ok(id) = package.Id() else {
        return;
    };
    let Ok(family) = id.FamilyName() else {
        return;
    };
    let aumid = HSTRING::from(format!("{family}!GlideDock"));
    // SAFETY: `aumid` is a valid null-terminated HSTRING kept alive across the call.
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(&aumid);
    }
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
    bind_packaged_aumid();
    let _com = ComGuard::sta();

    let mut boot_bytes = Vec::new();
    if let Err(error) = std::io::stdin()
        .take(MAX_BOOTSTRAP_BYTES.saturating_add(1))
        .read_to_end(&mut boot_bytes)
    {
        eprintln!("failed to read bootstrap payload: {error}");
        return ExitCode::FAILURE;
    }
    if boot_bytes.len() as u64 > MAX_BOOTSTRAP_BYTES {
        eprintln!("bootstrap payload exceeds {MAX_BOOTSTRAP_BYTES} bytes");
        return ExitCode::FAILURE;
    }
    let boot: UiBootstrap = match serde_json::from_slice(&boot_bytes) {
        Ok(boot) => boot,
        Err(error) => {
            eprintln!("invalid bootstrap payload: {error}");
            return ExitCode::FAILURE;
        }
    };

    drop(boot_bytes);
    let dock_hwnd_arg = parse_dock_hwnd(&args).unwrap_or(boot.dock_hwnd);
    ipc::init_ipc_globals(dock_hwnd_arg, boot.session_token);

    let lazy_fonts = matches!(boot.mode, UiLaunchMode::Update | UiLaunchMode::Notice(_));
    let load_local =
        boot.available_fonts.is_empty() && !lazy_fonts && !boot.font_manage.catalog_loading;
    let font_catalog: Arc<[FontCatalogEntry]> = Arc::from(boot.available_fonts);
    let font_lists = Arc::new(FontCatalogLists::from_catalog(&font_catalog));
    let font_manager = Arc::new(FontManager::new(Arc::clone(&font_catalog)));
    let initial_zh = boot.values.appearance.dock_font.as_id().to_string();
    let initial_en = boot.values.appearance.dock_font_en.as_id().to_string();
    let (cmd_tx, ipc_threads) = ipc::spawn_ipc_threads(dock_hwnd_arg);

    let latest_values = Arc::new(Mutex::new(boot.values.clone()));
    let mut state = UiAppState {
        dock_hwnd: dock_hwnd_arg,
        commands: cmd_tx,
        latest_values,
        settings: None,
        font_manager_window: None,
        update_window: None,
        notice: None,
        settings_open: false,
        font_manager_open: false,
        update_window_open: false,
        notice_open: false,
        font_id: initial_zh.clone(),
        font_en_id: initial_en.clone(),
        font_family: "Segoe UI".into(),
        local_catalog_pending: load_local,
        font_loader: Default::default(),
        font_request: (initial_zh.clone(), initial_en.clone()),
        font_rows: fonts::font_rows(&font_catalog),
        font_catalog,
        font_lists,
        font_manager,
        font_manage: boot.font_manage,
        selected_font_ids: HashSet::new(),
        update_view: boot.update_view,
        diagnostics_view: boot.diagnostics_view,
        toggle_hotkey_status: boot.toggle_hotkey_status,
        app_version: boot.app_version,
        config_dir: boot.config_dir,
        startup_enabled: boot.startup_enabled,
        startup_mode: boot.startup_mode,
        store: boot.store,
        live_timer: slint::Timer::default(),
        live_timer_running: false,
        hotkey_timer: slint::Timer::default(),
        hotkey_recorder: HotkeyRecorder::default(),
    };

    match boot.mode {
        UiLaunchMode::Settings => {
            let Ok(window) =
                state.create_window(&boot.values, boot.system_dark, &state.update_view)
            else {
                return ExitCode::FAILURE;
            };
            if show_settings_window(&window) {
                state.settings_open = true;
            }
            state.settings = Some(window);
            state.sync_live_timer();
            #[cfg(debug_assertions)]
            if std::env::var_os("GLIDE_DOCK_UI_SMOKE").is_some() {
                run_ipc_smoke(&state);
                return ExitCode::SUCCESS;
            }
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

    if initial_zh != "system" || !matches!(initial_en.as_str(), "system" | "follow_zh") {
        state.request_fonts(&initial_zh, &initial_en);
    }
    state.sync_notice(Some(boot.system_dark));
    drop(boot.values);
    UI_STATE.with_borrow_mut(|slot| {
        *slot = Some(state);
    });

    if load_local {
        let _ = std::thread::Builder::new()
            .name("glide-settings-catalog".into())
            .spawn(|| {
                let local = load_font_catalog();
                let _ = slint::invoke_from_event_loop(move || {
                    if UI_STATE
                        .with_borrow(|slot| slot.as_ref().is_some_and(|s| s.local_catalog_pending))
                    {
                        let update = dock_core::settings_ipc::SettingsUpdate {
                            available_fonts: Some(local),
                            ..Default::default()
                        };
                        handle_dock_event(DockToUiEvent::UpdateSettings(Box::new(update)));
                    }
                });
            });
    }
    let exit_code = match slint::run_event_loop_until_quit() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("settings UI event loop error: {error}");
            ExitCode::FAILURE
        }
    };
    UI_STATE.with_borrow_mut(|slot| *slot = None);
    drop(ipc_threads);
    exit_code
}

#[cfg(any(debug_assertions, feature = "preview"))]
fn run_selftest() -> ExitCode {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if SettingsWindow::new().is_err()
        || FontManagerWindow::new().is_err()
        || UpdateWindow::new().is_err()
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
                state.stop_hotkey_recording();
                state.live_timer.stop();
                state.live_timer_running = false;
                state.settings_open = false;
                state.font_manager_open = false;
                state.update_window_open = false;
                state.notice_open = false;
                if let Some(window) = state.settings.take() {
                    settings_window::invalidate_slint_window_chrome(window.window());
                    let _ = window.hide();
                }
                if let Some(fm) = state.font_manager_window.take() {
                    settings_window::invalidate_slint_window_chrome(fm.window());
                    let _ = fm.hide();
                }
                if let Some(uw) = state.update_window.take() {
                    settings_window::invalidate_slint_window_chrome(uw.window());
                    let _ = uw.hide();
                }
                if let Some(dialog) = state.notice.take() {
                    settings_window::invalidate_slint_window_chrome(dialog.window());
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
                    state.local_catalog_pending = false;
                    let catalog: Arc<[FontCatalogEntry]> = Arc::from(catalog);
                    catalog_updated = true;
                    let old_installed = state.font_catalog.iter().filter(|e| e.installed).count();
                    let new_installed = catalog.iter().filter(|e| e.installed).count();
                    let new_lists = FontCatalogLists::from_catalog(&catalog);
                    let lists_changed = !new_lists.same_entries(&state.font_lists);
                    state.font_rows = fonts::font_rows(&catalog);
                    state.font_catalog = Arc::clone(&catalog);
                    state
                        .selected_font_ids
                        .retain(|id| state.font_rows.contains_key(id));
                    if lists_changed {
                        state.font_lists = Arc::new(new_lists);
                    }
                    state.font_manager.update_catalog(Arc::clone(&catalog));
                    if let Some(window) = state.settings.as_ref()
                        && (lists_changed || old_installed != new_installed)
                    {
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
                    if catalog_updated
                        || next_zh != state.font_request.0
                        || next_en != state.font_request.1
                    {
                        state.request_fonts(next_zh, next_en);
                    }
                } else if catalog_updated {
                    let (cur_zh, cur_en) = {
                        let guard = state.latest_values.lock_recover();
                        (
                            guard.appearance.dock_font.as_id().to_string(),
                            guard.appearance.dock_font_en.as_id().to_string(),
                        )
                    };
                    state.request_fonts(&cur_zh, &cur_en);
                }

                state.sync_notice(update.system_dark);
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
                            &WindowAppearance {
                                theme_id: window.get_theme().as_str(),
                                accent_id: window.get_accent().as_str(),
                                system_dark: window.get_system_dark(),
                                motion_enabled: window.get_motion_enabled(),
                                respect_reduced_motion: window.get_respect_reduced_motion(),
                                font_family: &state.font_family,
                            },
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
                            &WindowAppearance {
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
                } else if let Some(values) = values_for_sync.as_ref() {
                    let sys_dark = sys_dark_override.unwrap_or_else(|| !prefers_light_theme());
                    let dark = is_dark_mode(values.appearance.theme, sys_dark);
                    if let Some(fm) = state.font_manager_window.as_ref() {
                        sync_font_manager_appearance(
                            fm,
                            &WindowAppearance {
                                theme_id: theme_id(values.appearance.theme),
                                accent_id: values.appearance.accent.id(),
                                system_dark: sys_dark,
                                motion_enabled: values.motion.enabled,
                                respect_reduced_motion: values.motion.respect_reduced_motion,
                                font_family: &state.font_family,
                            },
                            false,
                        );
                        if state.font_manager_open {
                            settings_window::sync_slint_window_chrome(fm.window(), dark);
                        }
                    }
                    if let Some(uw) = state.update_window.as_ref() {
                        sync_update_window_appearance(
                            uw,
                            &WindowAppearance {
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
                        &WindowAppearance {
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
                state.sync_notice(update.system_dark);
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
        window.set_page(5);
        assert_eq!(window.get_page(), 5);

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
        window.set_page(4);
        assert_eq!(window.get_page(), 4);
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

        // Verify all 6 background styles and 0%-100% opacity round-trip cleanly.
        for style in dock_core::BackgroundStyle::ALL {
            window.set_background_style(style.id().into());
            window.set_dock_opacity(if style == dock_core::BackgroundStyle::ClearGlass {
                0.0
            } else {
                42.0
            });
            let next = values_from_window(&window, &initial);
            assert_eq!(next.appearance.background_style, style);
            if style == dock_core::BackgroundStyle::ClearGlass {
                assert!((next.appearance.opacity - 0.0).abs() < f32::EPSILON);
            } else {
                assert!((next.appearance.opacity - 0.42).abs() < 0.001);
            }
        }
        // Switching to `transparent` preserves the stored opacity value.
        window.set_dock_opacity(65.0);
        window.set_background_style("transparent".into());
        let transparent_vals = values_from_window(&window, &initial);
        assert_eq!(
            transparent_vals.appearance.background_style,
            dock_core::BackgroundStyle::Transparent
        );
        assert!((transparent_vals.appearance.opacity - 0.65).abs() < 0.001);
        populate_values(&window, &initial, &lists);

        window.set_error_toast("示例错误提示".into());
        assert_eq!(window.get_error_toast().as_str(), "示例错误提示");

        window.set_page(5);
        window.set_subpage("open-source".into());
        assert_eq!(window.get_subpage().as_str(), "open-source");
        window.set_subpage("support".into());
        assert_eq!(window.get_subpage().as_str(), "support");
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
    fn settings_panel_clicks_emit_the_expected_commands() {
        use std::sync::mpsc;
        use std::sync::{Arc, Mutex};

        use dock_core::models::BackgroundStyle;
        use dock_core::settings_ipc::{
            HotkeyStatusView, SettingsCommand, SettingsDiagnosticsView, SettingsUpdateView,
            SettingsValues, StartupChoice,
        };
        use dock_core::theme::ThemeMode;
        use slint::platform::WindowEvent;
        use slint::{PhysicalSize, Rgb8Pixel, SharedPixelBuffer};

        use crate::fonts::FontCatalogLists;
        use crate::settings_window::{SettingsWindowInit, create_settings_window};

        ensure_test_platform();
        let (tx, rx) = mpsc::channel();
        let live = Arc::new(Mutex::new(SettingsValues::default()));
        let initial = SettingsValues::default();
        let lists = Arc::new(FontCatalogLists::from_catalog(&[]));
        let update_view = SettingsUpdateView::default();
        let diagnostics = SettingsDiagnosticsView::default();
        let hotkeys = HotkeyStatusView::default();
        let init = SettingsWindowInit {
            dock_hwnd: 0,
            commands: &tx,
            latest_values: &live,
            initial: &initial,
            app_version: env!("CARGO_PKG_VERSION"),
            config_dir: "",
            startup_enabled: false,
            startup_mode: StartupChoice::Task,
            store: false,
            font_family: "system",
            font_catalog: &[],
            font_lists: &lists,
            system_dark: true,
            update_view: &update_view,
            diagnostics_view: &diagnostics,
            toggle_hotkey_status: &hotkeys,
        };
        let window = create_settings_window(&init).expect("settings window should initialize");
        let msw = LAST_TEST_WINDOW
            .with(|slot| slot.borrow().clone())
            .expect("software window adapter should be captured");
        window.set_available_width(1920.0);
        window.set_available_height(1080.0);
        window.set_subpage("".into());
        msw.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        msw.set_size(PhysicalSize::new(980, 720));
        window.show().expect("show test window");
        let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(980, 720);
        pump_software_window(&msw, &mut buffer);

        let drain = || {
            let mut sent = Vec::new();
            while let Ok(command) = rx.try_recv() {
                sent.push(command);
            }
            sent
        };
        // Page switches slide the content over 220ms; clicking mid-transition misses.
        let click = |msw: &Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
                     buffer: &mut SharedPixelBuffer<Rgb8Pixel>,
                     x: f32,
                     y: f32,
                     settle_ms: u64| {
            click_logical(msw, x, y);
            pump_software_window(msw, buffer);
            for _ in 0..(settle_ms / 30) {
                std::thread::sleep(std::time::Duration::from_millis(30));
                pump_software_window(msw, buffer);
            }
        };

        // 常规: open the theme DockSelect and pick 深色.
        click(&msw, &mut buffer, 824.0, 182.0, 0);
        click(&msw, &mut buffer, 824.0, 284.0, 0);
        let sent = drain();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                SettingsCommand::Apply(values) if values.appearance.theme == ThemeMode::Dark
            )),
            "theme click must apply dark, got {sent:?}"
        );

        // 外观: pick 液态玻璃 from the material DockSelect, then enable GPU acceleration.
        click(&msw, &mut buffer, 100.0, 189.0, 360);
        drain();
        click(&msw, &mut buffer, 824.0, 294.0, 0);
        click(&msw, &mut buffer, 824.0, 371.0, 0);
        let sent = drain();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                SettingsCommand::Apply(values)
                    if values.appearance.background_style == BackgroundStyle::LiquidGlass
            )),
            "material click must apply liquid glass, got {sent:?}"
        );
        click(&msw, &mut buffer, 910.0, 433.0, 0);
        let sent = drain();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                SettingsCommand::Apply(values) if values.appearance.gpu_acceleration
            )),
            "GPU switch must apply gpu_acceleration, got {sent:?}"
        );

        // 行为: auto-hide.
        click(&msw, &mut buffer, 100.0, 236.0, 360);
        drain();
        click(&msw, &mut buffer, 910.0, 233.0, 0);
        let sent = drain();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                SettingsCommand::Apply(values) if values.behavior.auto_hide
            )),
            "auto-hide switch must apply auto_hide, got {sent:?}"
        );

        // 动画: the master motion switch turns animation off.
        click(&msw, &mut buffer, 100.0, 282.0, 360);
        drain();
        click(&msw, &mut buffer, 910.0, 178.0, 0);
        let sent = drain();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                SettingsCommand::Apply(values) if !values.motion.enabled
            )),
            "motion switch must disable animation, got {sent:?}"
        );

        // 常规: 恢复默认 asks the dock to reset the four editable sections.
        click(&msw, &mut buffer, 100.0, 144.0, 360);
        drain();
        click(&msw, &mut buffer, 503.0, 673.0, 0);
        let sent = drain();
        assert!(
            sent.iter()
                .any(|command| matches!(command, SettingsCommand::Reset)),
            "reset button must send Reset, got {sent:?}"
        );

        // 常规: the startup switch requests a Task Scheduler registration. Kept last
        // because enabling it grows the 启动 card and pushes the 配置 buttons out of view.
        click(&msw, &mut buffer, 910.0, 561.0, 0);
        let sent = drain();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                SettingsCommand::SetStartup {
                    enabled: true,
                    mode: StartupChoice::Task
                }
            )),
            "startup switch must request task registration, got {sent:?}"
        );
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

    #[test]
    fn support_and_about_store_build_render_cleanly() {
        use std::sync::mpsc;
        use std::sync::{Arc, Mutex};

        use dock_core::settings_ipc::{
            HotkeyStatusView, SettingsCommand, SettingsDiagnosticsView, SettingsUpdateView,
            SettingsValues, StartupChoice,
        };
        use slint::platform::WindowEvent;
        use slint::{PhysicalSize, Rgb8Pixel, SharedPixelBuffer};

        use crate::fonts::FontCatalogLists;
        use crate::settings_window::{SettingsWindowInit, create_settings_window};

        ensure_test_platform();
        let (tx, rx) = mpsc::channel();
        let live = Arc::new(Mutex::new(SettingsValues::default()));
        let initial = SettingsValues::default();
        let lists = Arc::new(FontCatalogLists::from_catalog(&[]));
        let update_view = SettingsUpdateView {
            managed: false,
            store: true,
            status: "当前已是最新版本（Microsoft Store）。".into(),
            ..Default::default()
        };
        let diagnostics = SettingsDiagnosticsView::default();
        let hotkeys = HotkeyStatusView::default();
        let init = SettingsWindowInit {
            dock_hwnd: 0,
            commands: &tx,
            latest_values: &live,
            initial: &initial,
            app_version: env!("CARGO_PKG_VERSION"),
            config_dir: "",
            startup_enabled: false,
            startup_mode: StartupChoice::Task,
            store: true,
            font_family: "Microsoft YaHei",
            font_catalog: &[],
            font_lists: &lists,
            system_dark: false,
            update_view: &update_view,
            diagnostics_view: &diagnostics,
            toggle_hotkey_status: &hotkeys,
        };
        let window = create_settings_window(&init).expect("settings window should initialize");
        let msw = LAST_TEST_WINDOW
            .with(|slot| slot.borrow().clone())
            .expect("software window adapter should be captured");

        window.set_available_width(1920.0);
        window.set_available_height(1080.0);
        window.set_motion_enabled(false);
        msw.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
        msw.set_size(PhysicalSize::new(1470, 1080));
        window.show().expect("show test window");

        let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(1470, 1080);

        #[cfg(any(debug_assertions, feature = "preview"))]
        let dump_dir = std::env::var_os("GLIDE_VERIFY_PREVIEW_DIR").map(std::path::PathBuf::from);
        #[cfg(any(debug_assertions, feature = "preview"))]
        if let Some(ref dir) = dump_dir {
            std::fs::create_dir_all(dir).expect("create preview verify dir");
        }

        #[cfg(any(debug_assertions, feature = "preview"))]
        let maybe_dump = |name: &str, w: u32, h: u32, buf: &SharedPixelBuffer<Rgb8Pixel>| {
            if let Some(ref dir) = dump_dir {
                let png = crate::preview::encode_png_rgb(w, h, buf.as_bytes());
                std::fs::write(dir.join(name), png).expect("write verify png");
            }
        };

        // 1. AboutPage with store-build = true (light)
        window.set_theme("light".into());
        window.set_system_dark(false);
        window.set_store_build(true);
        window.set_page(5);
        window.set_subpage("".into());
        pump_software_window(&msw, &mut buffer);
        #[cfg(any(debug_assertions, feature = "preview"))]
        maybe_dump("about-store-light.png", 1470, 1080, &buffer);

        // 2. SupportPage with store-build = false (light & dark)
        window.set_store_build(false);
        window.set_subpage("support".into());
        pump_software_window(&msw, &mut buffer);
        window.set_theme("dark".into());
        window.set_system_dark(true);
        pump_software_window(&msw, &mut buffer);

        // 3. SupportPage with store-build = true (light & dark)
        window.set_store_build(true);
        window.set_theme("light".into());
        window.set_system_dark(false);
        pump_software_window(&msw, &mut buffer);
        #[cfg(any(debug_assertions, feature = "preview"))]
        maybe_dump("support-store-light.png", 1470, 1080, &buffer);

        window.set_theme("dark".into());
        window.set_system_dark(true);
        pump_software_window(&msw, &mut buffer);
        #[cfg(any(debug_assertions, feature = "preview"))]
        maybe_dump("support-store-dark.png", 1470, 1080, &buffer);

        // 4. SupportPage narrow responsive layout (640x480 logical @ 1.5x)
        window.set_theme("light".into());
        window.set_system_dark(false);
        msw.set_size(PhysicalSize::new(960, 720));
        let mut narrow_buf = SharedPixelBuffer::<Rgb8Pixel>::new(960, 720);
        pump_software_window(&msw, &mut narrow_buf);
        #[cfg(any(debug_assertions, feature = "preview"))]
        maybe_dump("support-store-narrow.png", 960, 720, &narrow_buf);

        // 5. Verify store action callback dispatches OpenMicrosoftStore
        window.invoke_action("open-microsoft-store".into());
        let mut got_open_store = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, SettingsCommand::OpenMicrosoftStore) {
                got_open_store = true;
            }
        }
        assert!(
            got_open_store,
            "open-microsoft-store action should send SettingsCommand::OpenMicrosoftStore"
        );
    }
}
