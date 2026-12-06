//! Out-of-process settings window host, IPC dispatch, and settings mutations.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dock_core::layout::Metrics;
use dock_core::models::{Appearance, Behavior, DockFont, DockLayer, MonitorConfig, MotionConfig};
use dock_core::settings_ipc::{
    COPYDATA_UI_MAGIC, DockToUiEvent, HotkeyStatusView, NoticeKind, NoticeUpdate, SettingsCommand,
    SettingsDiagnosticsView, SettingsFontManageView, SettingsUpdate, SettingsUpdateView,
    SettingsValues, StartupChoice, UiBootstrap, UiLaunchMode,
};
use dock_core::{DEFAULT_BUNDLED_FONT_ID, FOLLOW_ZH_FONT_ID, FontCatalogEntry, SYSTEM_FONT_ID};
use dock_platform_windows::{
    find_catalog_entry, find_font_by_id, is_builtin_admin_without_approval, is_elevated, is_window,
    load_font_catalog, open_path, prefers_light_theme, release_mouse, send_copydata_from,
    startup::{self, StartupMode, StartupState},
    window_process_id,
};
use windows::Win32::Foundation::HWND;

use super::diagnostics::{BUILTIN_ADMIN_COMMAND_TEXT, copy_diagnostics, set_clipboard_text};
use super::{DockApp, palette_for, resolve_theme};
use crate::update::UpdateSnapshot;

#[derive(Default)]
pub(super) struct SettingsHost {
    child: Option<Child>,
    ui_hwnd: Option<HWND>,
    /// The dock window, passed as the sender of every `WM_COPYDATA`.
    owner: HWND,
    pending_events: Vec<DockToUiEvent>,
}

/// Snapshot of Dock state passed when opening or spawning the settings UI.
pub(super) struct SettingsUiContext<'a> {
    pub(super) owner: HWND,
    pub(super) values: SettingsValues,
    pub(super) config_path: &'a Path,
    pub(super) update_snapshot: &'a UpdateSnapshot,
    pub(super) font_catalog: &'a [FontCatalogEntry],
    pub(super) font_manage: &'a SettingsFontManageView,
    pub(super) diagnostics_view: &'a SettingsDiagnosticsView,
    pub(super) toggle_hotkey_status: &'a HotkeyStatusView,
    pub(super) pin_hotkey_status: &'a HotkeyStatusView,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum SettingsLaunchError {
    #[error("无法启动设置窗口：{0}")]
    Spawn(#[from] std::io::Error),
    #[error("找不到独立设置程序：{}", .0.display())]
    MissingHelper(PathBuf),
}

fn startup_choice(mode: StartupMode) -> StartupChoice {
    match mode {
        StartupMode::Task => StartupChoice::Task,
        StartupMode::Run => StartupChoice::Run,
    }
}

fn startup_mode_from(choice: StartupChoice) -> StartupMode {
    match choice {
        StartupChoice::Task => StartupMode::Task,
        StartupChoice::Run => StartupMode::Run,
    }
}

pub(super) fn update_view_from_snapshot(snapshot: &UpdateSnapshot) -> SettingsUpdateView {
    SettingsUpdateView {
        managed: snapshot.managed,
        checking: snapshot.checking,
        downloading: snapshot.downloading,
        ready: snapshot.ready,
        launching: snapshot.launching,
        progress: snapshot.progress,
        status: snapshot.status.clone(),
        current_version: snapshot.current_version.clone(),
        latest_version: snapshot.latest_version.clone(),
        release_notes: snapshot.release_notes.clone(),
        source: snapshot.source.clone(),
        cnb_status: snapshot.cnb_status.clone(),
        github_status: snapshot.github_status.clone(),
        last_check_text: snapshot.last_check_text.clone(),
        check_on_startup: snapshot.check_on_startup,
        check_interval_hours: snapshot.check_interval_hours,
        notify_popup: snapshot.notify_popup,
        route_mode: snapshot.route_mode,
    }
}

impl SettingsHost {
    /// Whether a `WM_COPYDATA` sender belongs to the spawned settings process.
    pub(super) fn accepts_sender(&self, sender: HWND) -> bool {
        let Some(sender_pid) = window_process_id(sender) else {
            return false;
        };
        self.child
            .as_ref()
            .is_some_and(|child| sender_pid == child.id())
    }

    fn has_live_child(&mut self) -> bool {
        self.poll_child();
        self.child.is_some()
    }

    fn poll_child(&mut self) {
        let exited = match self.child.as_mut() {
            Some(child) => !matches!(child.try_wait(), Ok(None)),
            None => false,
        };
        if exited {
            self.child = None;
            self.ui_hwnd = None;
            self.pending_events.clear();
        }
    }

    fn send_event(&mut self, event: DockToUiEvent) -> bool {
        self.poll_child();
        if self.child.is_none() {
            return false;
        }
        if let Some(hwnd) = self.ui_hwnd {
            if !is_window(hwnd) {
                self.ui_hwnd = None;
                self.child = None;
                self.pending_events.clear();
                return false;
            }
            if let Ok(payload) = serde_json::to_vec(&event) {
                if send_copydata_from(self.owner, hwnd, COPYDATA_UI_MAGIC, &payload).is_ok() {
                    return true;
                }
                self.ui_hwnd = None;
                self.child = None;
                self.pending_events.clear();
                return false;
            }
        }
        self.pending_events.push(event);
        true
    }

    fn spawn_helper(
        &mut self,
        mode: UiLaunchMode,
        ctx: &SettingsUiContext<'_>,
    ) -> Result<(), SettingsLaunchError> {
        let helper = std::env::current_exe()?.with_file_name("glide-settings.exe");
        if !helper.is_file() {
            return Err(SettingsLaunchError::MissingHelper(helper));
        }
        let config_directory = ctx.config_path.parent().unwrap_or_else(|| Path::new("."));
        let startup_state = startup::query(config_directory).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read startup registrations");
            StartupState {
                enabled: false,
                preferred: StartupMode::Task,
                executable: None,
            }
        });
        let (font_id, font_en_id) = read_font_preferences(config_directory, ctx.font_catalog);
        let boot = UiBootstrap {
            mode,
            dock_hwnd: ctx.owner.0 as isize,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            font_id,
            font_en_id,
            available_fonts: ctx.font_catalog.to_vec(),
            values: ctx.values.clone(),
            startup_enabled: startup_state.enabled,
            startup_mode: startup_choice(startup_state.preferred),
            system_dark: !prefers_light_theme(),
            update_view: update_view_from_snapshot(ctx.update_snapshot),
            font_manage: ctx.font_manage.clone(),
            diagnostics_view: ctx.diagnostics_view.clone(),
            toggle_hotkey_status: ctx.toggle_hotkey_status.clone(),
            pin_hotkey_status: ctx.pin_hotkey_status.clone(),
        };
        let payload = serde_json::to_vec(&boot).map_err(std::io::Error::other)?;
        let mut child = Command::new(&helper)
            .arg("--dock-hwnd")
            .arg((ctx.owner.0 as isize).to_string())
            .stdin(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&payload)?;
        }
        self.child = Some(child);
        self.owner = ctx.owner;
        self.ui_hwnd = None;
        self.pending_events.clear();
        Ok(())
    }

    pub(super) fn register_ui_window(&mut self, ui_hwnd: HWND) {
        self.poll_child();
        if self.child.is_none() || !is_window(ui_hwnd) {
            return;
        }
        self.ui_hwnd = Some(ui_hwnd);
        let queued = std::mem::take(&mut self.pending_events);
        for event in queued {
            if let Ok(payload) = serde_json::to_vec(&event) {
                let _ = send_copydata_from(self.owner, ui_hwnd, COPYDATA_UI_MAGIC, &payload);
            }
        }
    }

    pub(super) fn open(&mut self, ctx: &SettingsUiContext<'_>) -> Result<(), SettingsLaunchError> {
        let update = SettingsUpdate {
            values: Some(ctx.values.clone()),
            available_fonts: Some(ctx.font_catalog.to_vec()),
            font_manage: Some(ctx.font_manage.clone()),
            update_view: Some(update_view_from_snapshot(ctx.update_snapshot)),
            diagnostics_view: Some(ctx.diagnostics_view.clone()),
            toggle_hotkey_status: Some(ctx.toggle_hotkey_status.clone()),
            pin_hotkey_status: Some(ctx.pin_hotkey_status.clone()),
            show: true,
            ..Default::default()
        };
        if self.send_event(DockToUiEvent::UpdateSettings(Box::new(update))) {
            return Ok(());
        }
        self.spawn_helper(UiLaunchMode::Settings, ctx)
    }

    pub(super) fn open_notice(
        &mut self,
        kind: NoticeKind,
        ctx: &SettingsUiContext<'_>,
    ) -> Result<(), SettingsLaunchError> {
        let snap = ctx.update_snapshot;
        let update = NoticeUpdate {
            kind: Some(kind),
            theme: Some(ctx.values.appearance.theme),
            system_dark: Some(!prefers_light_theme()),
            feedback: Some(String::new()),
            update_versions: if kind == NoticeKind::UpdateReady {
                Some((snap.current_version.clone(), snap.latest_version.clone()))
            } else {
                None
            },
            update_source: if kind == NoticeKind::UpdateReady {
                Some(if snap.source.is_empty() {
                    "校验完成".into()
                } else {
                    format!("线路 {} · 校验完成", snap.source)
                })
            } else {
                None
            },
            update_notes: if kind == NoticeKind::UpdateReady {
                Some(snap.release_notes.clone())
            } else {
                None
            },
            show: true,
        };
        if self.send_event(DockToUiEvent::UpdateNotice(update)) {
            return Ok(());
        }
        self.spawn_helper(UiLaunchMode::Notice(kind), ctx)
    }

    pub(super) fn shutdown(&mut self) {
        if let Some(hwnd) = self.ui_hwnd.take()
            && is_window(hwnd)
            && let Ok(payload) = serde_json::to_vec(&DockToUiEvent::CloseUi)
        {
            let _ = send_copydata_from(self.owner, hwnd, COPYDATA_UI_MAGIC, &payload);
        }
        self.pending_events.clear();
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(400);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                }
            }
        }
    }

    pub(super) fn sync_system_theme(&mut self) {
        self.poll_child();
        if self.child.is_none() {
            return;
        }
        let dark = !prefers_light_theme();
        self.update(SettingsUpdate {
            system_dark: Some(dark),
            ..Default::default()
        });
        let _ = self.send_event(DockToUiEvent::UpdateNotice(NoticeUpdate {
            system_dark: Some(dark),
            ..Default::default()
        }));
    }

    pub(super) fn update(&mut self, update: SettingsUpdate) {
        self.poll_child();
        if self.child.is_some() {
            let _ = self.send_event(DockToUiEvent::UpdateSettings(Box::new(update)));
        }
    }

    fn update_notice_feedback(&mut self, feedback: impl Into<String>) {
        self.poll_child();
        if self.child.is_some() {
            let _ = self.send_event(DockToUiEvent::UpdateNotice(NoticeUpdate {
                feedback: Some(feedback.into()),
                ..Default::default()
            }));
        }
    }

    pub(super) fn update_update_view(&mut self, snapshot: &UpdateSnapshot) {
        self.poll_child();
        if self.child.is_some() {
            self.update(SettingsUpdate {
                update_view: Some(update_view_from_snapshot(snapshot)),
                ..Default::default()
            });
        }
    }
}

fn font_preference_path(directory: &Path) -> PathBuf {
    directory.join("settings-ui.json")
}

fn read_font_preferences(directory: &Path, catalog: &[FontCatalogEntry]) -> (String, String) {
    let parsed = std::fs::read(font_preference_path(directory))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());

    let raw_zh = parsed.as_ref().and_then(|value| {
        value
            .get("FontId")
            .or_else(|| value.get("fontId"))
            .and_then(serde_json::Value::as_str)
    });
    let raw_en = parsed.as_ref().and_then(|value| {
        value
            .get("FontEnId")
            .or_else(|| value.get("fontEnId"))
            .and_then(serde_json::Value::as_str)
    });

    let zh_id = match raw_zh {
        Some(id) if id.eq_ignore_ascii_case(SYSTEM_FONT_ID) => SYSTEM_FONT_ID.to_string(),
        Some(id) if find_font_by_id(catalog, id).is_some() => dock_core::normalize_font_id(id),
        _ if find_font_by_id(catalog, DEFAULT_BUNDLED_FONT_ID).is_some() => {
            DEFAULT_BUNDLED_FONT_ID.to_string()
        }
        _ => SYSTEM_FONT_ID.to_string(),
    };

    let en_id = match raw_en {
        Some(id) if id.eq_ignore_ascii_case(SYSTEM_FONT_ID) => SYSTEM_FONT_ID.to_string(),
        Some(id) if id.eq_ignore_ascii_case(FOLLOW_ZH_FONT_ID) => FOLLOW_ZH_FONT_ID.to_string(),
        Some(id) if find_font_by_id(catalog, id).is_some() => dock_core::normalize_en_font_id(id),
        _ => SYSTEM_FONT_ID.to_string(),
    };

    (zh_id, en_id)
}

fn validate_settings_font_pair(
    zh_id: &str,
    en_id: &str,
    catalog: &[FontCatalogEntry],
) -> (String, String) {
    let zh = if zh_id.eq_ignore_ascii_case(SYSTEM_FONT_ID) {
        SYSTEM_FONT_ID.to_string()
    } else if let Some(entry) = find_font_by_id(catalog, zh_id) {
        entry.id.clone()
    } else {
        SYSTEM_FONT_ID.to_string()
    };

    let en = if en_id.eq_ignore_ascii_case(SYSTEM_FONT_ID) {
        SYSTEM_FONT_ID.to_string()
    } else if en_id.eq_ignore_ascii_case(FOLLOW_ZH_FONT_ID) {
        FOLLOW_ZH_FONT_ID.to_string()
    } else if let Some(entry) = find_font_by_id(catalog, en_id) {
        entry.id.clone()
    } else {
        SYSTEM_FONT_ID.to_string()
    };

    (zh, en)
}

fn write_font_preferences(directory: &Path, zh_id: &str, en_id: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    let path = font_preference_path(directory);
    let temporary = path.with_extension("json.tmp");
    let mut value = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    let object = value
        .as_object_mut()
        .ok_or_else(|| std::io::Error::other("settings preference is not an object"))?;
    object.insert("Version".into(), serde_json::json!(1));
    object.insert("FontId".into(), serde_json::json!(zh_id));
    object.insert("FontEnId".into(), serde_json::json!(en_id));
    let mut bytes = serde_json::to_vec_pretty(&value).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    std::fs::write(&temporary, bytes)?;
    match std::fs::rename(&temporary, &path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(temporary);
            Err(error)
        }
    }
}

impl DockApp {
    fn dispatch_settings_ui(
        &mut self,
        notice: Option<NoticeKind>,
        update_snapshot: &UpdateSnapshot,
    ) -> Result<(), SettingsLaunchError> {
        if !self.settings.has_live_child() && self.hotkeys_suspended {
            self.hotkeys_suspended = false;
            self.sync_hotkeys(false);
        }
        let font_manage = self.font_service.snapshot();
        let diagnostics_view = self.settings_diagnostics_view();
        let ctx = SettingsUiContext {
            owner: self.hwnd,
            values: SettingsValues::from_config(&self.config),
            config_path: self.store.path(),
            update_snapshot,
            font_catalog: &self.font_catalog,
            font_manage: &font_manage,
            diagnostics_view: &diagnostics_view,
            toggle_hotkey_status: &self.toggle_hotkey_status,
            pin_hotkey_status: &self.pin_hotkey_status,
        };
        match notice {
            Some(kind) => self.settings.open_notice(kind, &ctx),
            None => self.settings.open(&ctx),
        }
    }

    pub(super) fn check_startup_privilege_notice(&mut self) {
        let notice = if is_builtin_admin_without_approval() {
            tracing::warn!("built-in Administrator account is running without Admin Approval Mode");
            Some(NoticeKind::BuiltinAdminApproval)
        } else if is_elevated() {
            tracing::warn!("Glide-Dock is running elevated; UIPI will block drag-and-drop");
            Some(NoticeKind::ElevatedWarning)
        } else {
            None
        };
        if let Some(kind) = notice {
            let snapshot = self.updater.snapshot();
            if let Err(error) = self.dispatch_settings_ui(Some(kind), &snapshot) {
                tracing::error!(%error, "failed to open privilege notice dialog");
            }
        }
    }

    /// Opens the settings center UI window.
    pub(super) fn open_settings(&mut self) {
        if self.read_only {
            self.set_error("配置为只读，暂时无法打开设置".to_string());
            return;
        }
        self.font_catalog = load_font_catalog();
        self.font_service.refresh_catalog(false);
        self.updater.check_if_needed();
        let snapshot = self.updater.snapshot();
        if let Err(error) = self.dispatch_settings_ui(None, &snapshot) {
            tracing::error!(%error, "failed to open settings");
            self.set_error(format!("无法打开设置窗口：{error}"));
        }
    }

    /// Pushes the current editable settings to an open settings window, for
    /// changes made outside it (for example from the tray menu).
    pub(super) fn sync_settings_values(&mut self) {
        self.settings.update(SettingsUpdate {
            values: Some(SettingsValues::from_config(&self.config)),
            toggle_hotkey_status: Some(self.toggle_hotkey_status.clone()),
            pin_hotkey_status: Some(self.pin_hotkey_status.clone()),
            ..Default::default()
        });
    }

    /// Pushes live global hotkey status strings to an open settings window.
    pub(super) fn sync_hotkey_statuses(&mut self) {
        self.settings.update(SettingsUpdate {
            toggle_hotkey_status: Some(self.toggle_hotkey_status.clone()),
            pin_hotkey_status: Some(self.pin_hotkey_status.clone()),
            ..Default::default()
        });
    }

    pub(super) fn on_update_worker_ready(&mut self) {
        let snapshot = self.updater.snapshot();
        self.settings.update_update_view(&snapshot);
        let Some(popup_snapshot) = self.updater.take_pending_popup() else {
            return;
        };
        if !popup_snapshot.ready || popup_snapshot.latest_version.is_empty() {
            return;
        }
        if let Err(error) =
            self.dispatch_settings_ui(Some(NoticeKind::UpdateReady), &popup_snapshot)
        {
            tracing::warn!(%error, "failed to open update-ready notification");
        }
    }

    pub(super) fn on_font_manage_updated(&mut self) {
        let (view, dirty, removed_ids) = self.font_service.take_updates();
        if !dirty {
            self.settings.update(SettingsUpdate {
                font_manage: Some(view),
                ..Default::default()
            });
            return;
        }
        self.font_catalog = load_font_catalog();
        let mut config_changed = false;
        if !removed_ids.is_empty() {
            if removed_ids
                .iter()
                .any(|id| id == self.config.appearance.dock_font.as_id())
            {
                self.config.appearance.dock_font = DockFont::system();
                config_changed = true;
            }
            if removed_ids
                .iter()
                .any(|id| id == self.config.appearance.dock_font_en.as_id())
            {
                self.config.appearance.dock_font_en = DockFont::system();
                config_changed = true;
            }
        }
        if config_changed {
            self.config.normalize();
            let _ = self.store.save(&self.config);
        }
        self.sync_dock_font();
        let directory = self.store.path().parent().unwrap_or_else(|| Path::new("."));
        let (ui_zh, ui_en) = read_font_preferences(directory, &self.font_catalog);
        let _ = write_font_preferences(directory, &ui_zh, &ui_en);
        let diagnostics_view = self.settings_diagnostics_view();
        self.settings.update(SettingsUpdate {
            status: (!view.status.is_empty()).then(|| view.status.clone()),
            values: Some(SettingsValues::from_config(&self.config)),
            font_id: Some(ui_zh),
            font_en_id: Some(ui_en),
            available_fonts: Some(self.font_catalog.clone()),
            font_manage: Some(view),
            diagnostics_view: Some(diagnostics_view),
            ..Default::default()
        });
    }

    pub(super) fn on_settings_copydata(&mut self, bytes: &[u8]) {
        let Ok(command) = serde_json::from_slice::<SettingsCommand>(bytes) else {
            tracing::warn!("ignoring malformed settings IPC payload");
            return;
        };
        match command {
            SettingsCommand::RegisterUiWindow(raw_hwnd) => {
                self.settings.register_ui_window(HWND(raw_hwnd as *mut _));
            }
            other => {
                // Slider drags send many `Apply` commands; the update panel only
                // changes for update-related commands, so skip the extra IPC
                // round trip for everything else.
                let touches_updates = matches!(
                    other,
                    SettingsCommand::CheckForUpdates
                        | SettingsCommand::CheckForUpdatesIfNeeded
                        | SettingsCommand::SetUpdateConfig { .. }
                        | SettingsCommand::InstallUpdate
                );
                self.handle_settings_command(other);
                if touches_updates {
                    let snapshot = self.updater.snapshot();
                    self.settings.update_update_view(&snapshot);
                }
            }
        }
    }

    fn handle_settings_command(&mut self, command: SettingsCommand) {
        match command {
            SettingsCommand::RegisterUiWindow(_) => {}
            SettingsCommand::Apply(values) => {
                let fonts_before = (
                    self.active_dock_font.clone(),
                    self.active_dock_font_en.clone(),
                );
                self.apply_settings(*values);
                // Diagnostics query the registry, Task Scheduler and the token;
                // only rebuild them when something they display changed.
                let fonts_after = (
                    self.active_dock_font.clone(),
                    self.active_dock_font_en.clone(),
                );
                if fonts_before != fonts_after {
                    let diagnostics_view = self.settings_diagnostics_view();
                    self.settings.update(SettingsUpdate {
                        diagnostics_view: Some(diagnostics_view),
                        ..Default::default()
                    });
                }
            }
            SettingsCommand::OpenConfigDirectory => self.open_config_dir(),
            SettingsCommand::OpenLogDirectory => {
                let directory = dock_storage::log_dir();
                if let Err(error) = std::fs::create_dir_all(&directory) {
                    self.set_error(format!("无法创建日志目录：{error}"));
                } else if let Err(error) = open_path(&directory.to_string_lossy()) {
                    self.set_error(format!("无法打开日志目录：{error}"));
                }
            }
            SettingsCommand::Reset => {
                let mut values = SettingsValues::from_config(&self.config);
                values.appearance = Appearance::default();
                values.behavior = Behavior::default();
                values.motion = MotionConfig::default();
                values.monitor = MonitorConfig::default();
                self.apply_settings(values);
                let diagnostics_view = self.settings_diagnostics_view();
                self.settings.update(SettingsUpdate {
                    values: Some(SettingsValues::from_config(&self.config)),
                    diagnostics_view: Some(diagnostics_view),
                    ..Default::default()
                });
            }
            SettingsCommand::Reload => {
                if self.reload_config() {
                    let diagnostics_view = self.settings_diagnostics_view();
                    self.settings.update(SettingsUpdate {
                        values: Some(SettingsValues::from_config(&self.config)),
                        status: Some("配置已重新加载。".into()),
                        diagnostics_view: Some(diagnostics_view),
                        ..Default::default()
                    });
                } else {
                    self.settings.update(SettingsUpdate {
                        status: Some(
                            "读取配置失败，Dock 保留了原设置。请查看日志了解详情。".into(),
                        ),
                        ..Default::default()
                    });
                }
            }
            SettingsCommand::SetStartup { enabled, mode } => {
                self.set_startup(enabled, startup_mode_from(mode));
            }
            SettingsCommand::SetStartupMode(mode) => {
                self.set_startup_mode(startup_mode_from(mode));
            }
            SettingsCommand::SetFonts { zh_id, en_id } => {
                self.set_settings_fonts(zh_id, en_id);
            }
            SettingsCommand::RefreshFontCatalog => {
                self.font_service.refresh_catalog(true);
            }
            SettingsCommand::DownloadFont(id) => {
                if let Some(entry) = find_catalog_entry(&self.font_catalog, &id) {
                    self.font_service.start_batch_download(vec![entry.clone()]);
                }
            }
            SettingsCommand::RemoveFont(id) => {
                if let Some(entry) = find_catalog_entry(&self.font_catalog, &id) {
                    self.font_service.start_batch_remove(vec![entry.clone()]);
                }
            }
            SettingsCommand::DownloadFonts(ids) => {
                let entries: Vec<FontCatalogEntry> = ids
                    .iter()
                    .filter_map(|id| find_catalog_entry(&self.font_catalog, id).cloned())
                    .filter(|entry| !entry.installed)
                    .collect();
                self.font_service.start_batch_download(entries);
            }
            SettingsCommand::RemoveFonts(ids) => {
                let entries: Vec<FontCatalogEntry> = ids
                    .iter()
                    .filter_map(|id| find_catalog_entry(&self.font_catalog, id).cloned())
                    .filter(|entry| entry.installed)
                    .collect();
                self.font_service.start_batch_remove(entries);
            }
            SettingsCommand::CancelFontManage => {
                self.font_service.cancel();
            }
            SettingsCommand::RefreshDiagnostics => {
                let diagnostics_view = self.settings_diagnostics_view();
                self.settings.update(SettingsUpdate {
                    diagnostics_view: Some(diagnostics_view),
                    ..Default::default()
                });
            }
            SettingsCommand::CopyDiagnostics => {
                let diagnostics_view = self.settings_diagnostics_view();
                match copy_diagnostics(self.hwnd, &diagnostics_view.report) {
                    Ok(()) => self.settings.update(SettingsUpdate {
                        diagnostics_view: Some(diagnostics_view),
                        status: Some("诊断信息已复制到剪贴板。".into()),
                        ..Default::default()
                    }),
                    Err(error) => self.settings.update(SettingsUpdate {
                        status: Some(format!("复制失败：{error}")),
                        ..Default::default()
                    }),
                }
            }
            SettingsCommand::CopyMotionConfig => {
                let result = serde_json::to_string_pretty(&self.config.motion)
                    .map_err(std::io::Error::other)
                    .and_then(|text| copy_diagnostics(self.hwnd, &text));
                let status = result.map_or_else(
                    |error| format!("复制动画配置失败：{error}"),
                    |_| "动画配置 JSON 已复制到剪贴板。".into(),
                );
                self.settings.update(SettingsUpdate {
                    status: Some(status),
                    ..Default::default()
                });
            }
            SettingsCommand::CheckForUpdates => {
                self.updater.check_now();
            }
            SettingsCommand::CheckForUpdatesIfNeeded => {
                self.updater.check_if_needed();
            }
            SettingsCommand::SetUpdateConfig {
                check_on_startup,
                check_interval_hours,
                notify_popup,
                route_mode,
            } => {
                self.updater.set_config(
                    check_on_startup,
                    check_interval_hours,
                    notify_popup,
                    route_mode,
                );
                self.font_service.set_route_mode(route_mode);
                let snapshot = self.updater.snapshot();
                self.settings.update(SettingsUpdate {
                    status: Some("更新检测与线路设置已保存。".into()),
                    update_view: Some(update_view_from_snapshot(&snapshot)),
                    ..Default::default()
                });
            }
            SettingsCommand::InstallUpdate => {
                self.updater.launch_update();
            }
            SettingsCommand::OpenCnbReleases => {
                let _ = open_path("https://cnb.cool/won114514/Glide-Dock/-/releases");
            }
            SettingsCommand::OpenGithubReleases => {
                let _ = open_path("https://github.com/won114514/Glide-Dock/releases");
            }
            SettingsCommand::OpenLocalSecurityPolicy => {
                if let Err(secpol_error) = open_path("secpol.msc")
                    && let Err(gpedit_error) = open_path("gpedit.msc")
                {
                    tracing::warn!(
                        %secpol_error,
                        %gpedit_error,
                        "could not open local security or group policy editor"
                    );
                    self.settings.update_notice_feedback(
                        "无法打开 secpol.msc 或 gpedit.msc（Windows 家庭版可参考上方方法二执行命令）。",
                    );
                }
            }
            SettingsCommand::CopyNoticeCommand => {
                match set_clipboard_text(self.hwnd, BUILTIN_ADMIN_COMMAND_TEXT) {
                    Ok(()) => {
                        self.settings.update_notice_feedback("命令已复制到剪贴板。");
                    }
                    Err(error) => {
                        self.settings
                            .update_notice_feedback(format!("复制命令失败：{error}"));
                    }
                }
            }
            SettingsCommand::QuitDock => {
                self.quit();
            }
            SettingsCommand::SuspendHotkeys(suspended) => {
                if self.hotkeys_suspended != suspended {
                    self.hotkeys_suspended = suspended;
                    self.sync_hotkeys(true);
                }
            }
        }
    }

    fn apply_settings(&mut self, mut values: SettingsValues) {
        if self.read_only {
            self.set_error("配置为只读，设置不会保存".to_string());
            return;
        }
        values.normalize();
        let previous_metrics = self.metrics;
        let previous_offset = self.config.monitor.offset;
        let previous_glass = self.config.appearance.frosted_glass;
        let previous_auto_hide = self.config.behavior.auto_hide;
        let previous_auto_hide_mode = self.config.behavior.auto_hide_mode;
        if values.appearance.layer != DockLayer::Topmost {
            self.last_non_topmost_layer = values.appearance.layer;
        }
        if values.behavior.locked
            && let Some(drag) = self.state.drag.take()
        {
            release_mouse();
            if drag.active {
                self.motion
                    .set_drag(&self.config.items, &self.geometry, &self.metrics, None);
            }
            self.state.pressed = None;
        }
        self.config.appearance = values.appearance;
        self.config.behavior = values.behavior;
        self.config.motion = values.motion;
        self.config.monitor = values.monitor;
        if previous_auto_hide && !self.config.behavior.auto_hide {
            self.manual_hidden = false;
        }
        self.apply_motion_config();
        self.theme = resolve_theme(self.config.appearance.theme);
        self.palette = palette_for(&self.config, self.theme);
        self.update_native_glass();
        self.refresh_fullscreen_state();
        self.apply_dock_layer_with_force(true);
        self.sync_hotkeys(true);
        if self.config.behavior.auto_hide != previous_auto_hide
            || self.config.behavior.auto_hide_mode != previous_auto_hide_mode
            || self.config.behavior.auto_hide
        {
            self.sync_auto_hide_state();
        }
        self.sync_edge_poll_timer();
        self.sync_dock_font();
        let next_metrics = Metrics::new(
            &self.config.appearance,
            &self.config.behavior,
            &self.config.motion,
            self.monitor.dpi_scale,
        );
        if self.config.appearance.frosted_glass != previous_glass {
            self.refresh_glass_state();
        }
        if next_metrics != previous_metrics
            || (self.config.monitor.offset - previous_offset).abs() > f32::EPSILON
        {
            self.relayout_window(self.window_visible);
        }
        self.animate();
        self.mark_dirty();
    }

    fn set_startup(&mut self, enabled: bool, mode: StartupMode) {
        let directory = self.store.path().parent().unwrap_or_else(|| Path::new("."));
        let result = if enabled {
            std::env::current_exe().and_then(|exe| startup::enable(mode, &exe, directory))
        } else {
            startup::disable().map(|()| None)
        };
        let state = startup::query(directory);
        let (status, enabled, mode) = match result {
            Ok(Some(warning)) => (
                warning,
                state.as_ref().is_ok_and(|s| s.enabled),
                state.map_or(mode, |s| s.preferred),
            ),
            Ok(None) => (
                if enabled {
                    "已设置开机启动。"
                } else {
                    "已关闭开机启动。"
                }
                .into(),
                state.as_ref().is_ok_and(|s| s.enabled),
                state.map_or(mode, |s| s.preferred),
            ),
            Err(error) => (
                format!("开机启动设置失败：{error}"),
                state.as_ref().is_ok_and(|s| s.enabled),
                state.map_or(mode, |s| s.preferred),
            ),
        };
        let diagnostics_view = self.settings_diagnostics_view();
        self.settings.update(SettingsUpdate {
            status: Some(status),
            startup: Some((enabled, startup_choice(mode))),
            diagnostics_view: Some(diagnostics_view),
            ..Default::default()
        });
    }

    fn set_startup_mode(&mut self, mode: StartupMode) {
        let directory = self.store.path().parent().unwrap_or_else(|| Path::new("."));
        let result = startup::set_preferred_mode(mode, directory);
        let status = result.map_or_else(
            |error| format!("启动方式偏好无法保存：{error}"),
            |_| "启动方式偏好已保存。".into(),
        );
        // Report the real registration state; the mode preference alone must
        // not make the switch look disabled.
        let enabled = startup::query(directory).is_ok_and(|state| state.enabled);
        let diagnostics_view = self.settings_diagnostics_view();
        self.settings.update(SettingsUpdate {
            status: Some(status),
            startup: Some((enabled, startup_choice(mode))),
            diagnostics_view: Some(diagnostics_view),
            ..Default::default()
        });
    }

    fn set_settings_fonts(&mut self, zh_id: String, en_id: String) {
        let directory = self.store.path().parent().unwrap_or_else(|| Path::new("."));
        let (zh, en) = validate_settings_font_pair(&zh_id, &en_id, &self.font_catalog);
        match write_font_preferences(directory, &zh, &en) {
            Ok(()) => self.settings.update(SettingsUpdate {
                font_id: Some(zh),
                font_en_id: Some(en),
                status: Some("设置窗口字体偏好已保存。".into()),
                ..Default::default()
            }),
            Err(error) => {
                let (fallback_zh, fallback_en) =
                    read_font_preferences(directory, &self.font_catalog);
                self.settings.update(SettingsUpdate {
                    status: Some(format!("设置窗口字体偏好无法保存：{error}")),
                    font_id: Some(fallback_zh),
                    font_en_id: Some(fallback_en),
                    ..Default::default()
                });
            }
        }
    }
}
