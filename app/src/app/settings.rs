//! Out-of-process settings window host, IPC dispatch, and settings mutations.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dock_core::ConfigExportKind;
use dock_core::FontCatalogEntry;
use dock_core::icon_packs::{CustomIconRef, IconOrigin};
use dock_core::layout::Metrics;
use dock_core::models::{DockConfig, DockFont, ItemKind};
use dock_core::settings_ipc::{
    AnnouncementViewItem, AnnouncementWindowUpdate, COPYDATA_UI_MAGIC, DockItemIconView,
    DockToUiEvent, DockToUiEventFrame, HotkeyStatusView, IconPackView, NoticeKind, NoticeUpdate,
    SettingsAnnouncementsView, SettingsCommand, SettingsCommandFrame, SettingsDiagnosticsView,
    SettingsFontManageView, SettingsIconManageView, SettingsUpdate, SettingsUpdateView,
    SettingsValues, StartupChoice, TrayAppearance, UiBootstrap, UiLaunchMode, UpdateWindowUpdate,
};
use dock_platform_windows::{
    find_catalog_entry, fonts_dir_writable, fonts_root, is_builtin_admin_without_approval,
    is_elevated, is_window, open_path, prefers_light_theme, secure_random_hex, send_copydata_from,
    startup::{self, StartupMode, StartupState},
    window_process_id,
};
use dock_storage::LoadOutcome;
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
    sender: Option<SettingsEventSender>,
    /// Random token authenticating IPC frames to/from the spawned settings process.
    session_token: String,
    /// Last time an intermediate update-progress view was pushed (throttle anchor).
    last_update_view_push: Option<Instant>,
    /// Font catalog version last delivered to the live settings process.
    sent_font_catalog_version: Option<u64>,
}

struct SettingsSendTarget {
    owner: isize,
    ui: isize,
    token: String,
}

struct SettingsSendState {
    target: Option<SettingsSendTarget>,
    queue: VecDeque<DockToUiEvent>,
    stop: bool,
}

struct SettingsEventSender {
    shared: Arc<(Mutex<SettingsSendState>, Condvar)>,
    failed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn merge_settings_update(target: &mut SettingsUpdate, next: SettingsUpdate) {
    if next.error.is_some() {
        target.error = next.error;
    }
    if next.tone.is_some() {
        target.tone = next.tone;
    }
    if next.diagnostics_view.is_some() {
        target.diagnostics_view = next.diagnostics_view;
    }
    if next.values.is_some() {
        target.values = next.values;
        target.tray_appearance = None;
    }
    if next.tray_appearance.is_some() {
        target.tray_appearance = next.tray_appearance;
    }
    if next.startup.is_some() {
        target.startup = next.startup;
    }
    if next.available_fonts.is_some() {
        target.available_fonts = next.available_fonts;
    }
    if next.font_manage.is_some() {
        target.font_manage = next.font_manage;
    }
    if next.icon_packs.is_some() {
        target.icon_packs = next.icon_packs;
    }
    if next.dock_item_icons.is_some() {
        target.dock_item_icons = next.dock_item_icons;
    }
    if next.icon_manage.is_some() {
        target.icon_manage = next.icon_manage;
    }
    if next.system_dark.is_some() {
        target.system_dark = next.system_dark;
    }
    if next.update_view.is_some() {
        target.update_view = next.update_view;
    }
    if next.announcements_view.is_some() {
        target.announcements_view = next.announcements_view;
    }
    target.open_font_manager |= next.open_font_manager;
    if next.toggle_hotkey_status.is_some() {
        target.toggle_hotkey_status = next.toggle_hotkey_status;
    }
    target.show |= next.show;
}

fn enqueue_coalesced(queue: &mut VecDeque<DockToUiEvent>, event: DockToUiEvent) {
    match event {
        DockToUiEvent::UpdateSettings(next) => {
            if let Some(DockToUiEvent::UpdateSettings(existing)) = queue
                .iter_mut()
                .rev()
                .find(|item| matches!(item, DockToUiEvent::UpdateSettings(_)))
            {
                merge_settings_update(existing, *next);
                return;
            }
            if queue.len() >= MAX_PENDING_EVENTS {
                queue.pop_front();
            }
            queue.push_back(DockToUiEvent::UpdateSettings(next));
        }
        DockToUiEvent::UpdateWindow(next) => {
            if let Some(DockToUiEvent::UpdateWindow(existing)) = queue
                .iter_mut()
                .rev()
                .find(|item| matches!(item, DockToUiEvent::UpdateWindow(_)))
            {
                if next.view.is_some() {
                    existing.view = next.view;
                }
                if next.theme.is_some() {
                    existing.theme = next.theme;
                }
                if next.accent.is_some() {
                    existing.accent = next.accent;
                }
                if next.system_dark.is_some() {
                    existing.system_dark = next.system_dark;
                }
                existing.show |= next.show;
                return;
            }
            if queue.len() >= MAX_PENDING_EVENTS {
                queue.pop_front();
            }
            queue.push_back(DockToUiEvent::UpdateWindow(next));
        }
        DockToUiEvent::UpdateAnnouncementWindow(next) => {
            if let Some(DockToUiEvent::UpdateAnnouncementWindow(existing)) = queue
                .iter_mut()
                .rev()
                .find(|item| matches!(item, DockToUiEvent::UpdateAnnouncementWindow(_)))
            {
                if next.item.is_some() {
                    existing.item = next.item;
                }
                if next.theme.is_some() {
                    existing.theme = next.theme;
                }
                if next.accent.is_some() {
                    existing.accent = next.accent;
                }
                if next.system_dark.is_some() {
                    existing.system_dark = next.system_dark;
                }
                existing.show |= next.show;
                return;
            }
            if queue.len() >= MAX_PENDING_EVENTS {
                queue.pop_front();
            }
            queue.push_back(DockToUiEvent::UpdateAnnouncementWindow(next));
        }
        DockToUiEvent::UpdateNotice(next) => {
            if let Some(DockToUiEvent::UpdateNotice(existing)) = queue
                .iter_mut()
                .rev()
                .find(|item| matches!(item, DockToUiEvent::UpdateNotice(_)))
            {
                if next.kind.is_some() {
                    existing.kind = next.kind;
                }
                if next.theme.is_some() {
                    existing.theme = next.theme;
                }
                if next.system_dark.is_some() {
                    existing.system_dark = next.system_dark;
                }
                if next.feedback.is_some() {
                    existing.feedback = next.feedback;
                }
                existing.show |= next.show;
                return;
            }
            if queue.len() >= MAX_PENDING_EVENTS {
                queue.pop_front();
            }
            queue.push_back(DockToUiEvent::UpdateNotice(next));
        }
        other => {
            if queue.len() >= MAX_PENDING_EVENTS {
                queue.pop_front();
            }
            queue.push_back(other);
        }
    }
}

impl SettingsEventSender {
    fn spawn(target: SettingsSendTarget, initial: Vec<DockToUiEvent>) -> Option<Self> {
        let mut queue = VecDeque::with_capacity(initial.len().min(MAX_PENDING_EVENTS));
        for event in initial {
            enqueue_coalesced(&mut queue, event);
        }
        let shared = Arc::new((
            Mutex::new(SettingsSendState {
                target: Some(target),
                queue,
                stop: false,
            }),
            Condvar::new(),
        ));
        let failed = Arc::new(AtomicBool::new(false));
        let worker_shared = Arc::clone(&shared);
        let worker_failed = Arc::clone(&failed);
        let thread = std::thread::Builder::new()
            .name("glide-dock-settings-ipc".to_string())
            .spawn(move || {
                let (lock, cvar) = &*worker_shared;
                loop {
                    let (owner, ui, token, event) = {
                        let mut state = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        while state.queue.is_empty() && !state.stop {
                            state = cvar
                                .wait(state)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                        if state.stop {
                            break;
                        }
                        let (owner, ui, token) = {
                            let Some(target) = &state.target else {
                                state.queue.clear();
                                continue;
                            };
                            (
                                HWND(target.owner as *mut _),
                                HWND(target.ui as *mut _),
                                target.token.clone(),
                            )
                        };
                        let Some(event) = state.queue.pop_front() else {
                            continue;
                        };
                        (owner, ui, token, event)
                    };
                    if !is_window(ui) {
                        worker_failed.store(true, Ordering::Release);
                        continue;
                    }
                    let frame = DockToUiEventFrame { token, event };
                    if let Ok(payload) = serde_json::to_vec(&frame)
                        && send_copydata_from(owner, ui, COPYDATA_UI_MAGIC, &payload).is_err()
                    {
                        worker_failed.store(true, Ordering::Release);
                    }
                }
            })
            .ok()?;
        Some(Self {
            shared,
            failed,
            thread: Some(thread),
        })
    }

    fn enqueue(&self, event: DockToUiEvent) -> bool {
        if self.failed.load(Ordering::Acquire) {
            return false;
        }
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.stop {
            return false;
        }
        enqueue_coalesced(&mut state.queue, event);
        cvar.notify_one();
        true
    }

    fn stop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.stop = true;
            state.queue.clear();
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SettingsEventSender {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Maximum queued events awaiting UI window registration before dropping oldest.
const MAX_PENDING_EVENTS: usize = 64;

/// Snapshot of Dock state passed when opening or spawning the settings UI.
pub(super) struct SettingsUiContext<'a> {
    pub(super) owner: HWND,
    pub(super) values: SettingsValues,
    pub(super) config_path: &'a Path,
    pub(super) update_snapshot: &'a UpdateSnapshot,
    pub(super) announcements_view: &'a SettingsAnnouncementsView,
    pub(super) popup_announcement: Option<&'a AnnouncementViewItem>,
    pub(super) font_catalog: &'a [FontCatalogEntry],
    pub(super) font_catalog_loaded: bool,
    pub(super) font_catalog_version: u64,
    pub(super) font_manage: &'a SettingsFontManageView,
    pub(super) icon_packs: &'a [IconPackView],
    pub(super) dock_item_icons: &'a [DockItemIconView],
    pub(super) icon_manage: &'a SettingsIconManageView,
    pub(super) diagnostics_view: &'a SettingsDiagnosticsView,
    pub(super) startup: Option<(bool, StartupChoice)>,
    pub(super) toggle_hotkey_status: &'a HotkeyStatusView,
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
        store: cfg!(feature = "store"),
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
        installer_size: snapshot.installer_size,
        can_cancel: snapshot.can_cancel,
        has_partial: snapshot.has_partial,
        error: snapshot.error.clone(),
    }
}

/// What the platform layer has to redo after a settings write.
///
/// The configuration itself is updated by [`apply_settings_command`]; anything needing a
/// window, timer, hotkey or mouse handle is reported here instead, which keeps the mapping
/// from settings to consequences testable without an HWND.
#[derive(Debug, Default, PartialEq, Eq)]
struct SettingsEffect {
    /// Any of the four editable configuration sections actually changed.
    changed: bool,
    /// The dock became locked, so a live drag must be released.
    release_drag: bool,
    /// A layer or hide/hotkey setting changed, so the manual-hide latch no longer applies.
    reset_manual_hidden: bool,
    /// The background style changed and the glass state must be recomputed.
    refresh_glass: bool,
    /// Live window refraction policy for Liquid Glass changed.
    liquid_window_refraction_changed: bool,
    /// Change the live compositor filter in place without replacing its source.
    precision_changed: bool,
    /// Backdrop tint, opacity, radius, or theme changed for the live glass window.
    update_glass: bool,
    radius_changed: bool,
    /// Motion parameters or hover/launch enablement changed.
    motion_changed: bool,
    /// Theme mode or accent changed.
    theme_changed: bool,
    /// Fullscreen yield behavior changed.
    refresh_fullscreen: bool,
    /// Layer style changed (activatable window flag must be updated).
    layer_style_changed: bool,
    /// Layer, fullscreen-yield, or auto-hide settings changed, requiring a Z-order refresh.
    layer_changed: bool,
    /// Auto-hide or edge-reveal configuration changed.
    auto_hide_changed: bool,
    /// Icon metrics or the monitor offset moved, so the window needs a new geometry.
    relayout: bool,
    /// A configuration section changed, so the file must be rewritten.
    save: bool,
    /// The active icon pack changed, so loaded icon bitmaps must be refreshed.
    icons_changed: bool,
    /// The toggle hotkey changed, so registrations must be re-synced.
    sync_hotkeys: bool,
    /// Push the editable sections back to the panel so it shows the restored defaults.
    push_values: bool,
    /// Rebuild the diagnostics report after the write.
    push_diagnostics: bool,
}

/// Writes a settings panel snapshot into the configuration and reports the consequences.
fn apply_values(
    config: &mut DockConfig,
    mut values: SettingsValues,
    previous_metrics: Metrics,
    dpi_scale: f32,
) -> SettingsEffect {
    values.normalize();
    let changed = config.appearance != values.appearance
        || config.behavior != values.behavior
        || config.motion != values.motion
        || config.monitor != values.monitor;
    let mut prev_geom_appearance = config.appearance.clone();
    prev_geom_appearance.corner_radius = 0.0;
    let previous_layout_metrics = Metrics::new(
        &prev_geom_appearance,
        &config.behavior,
        &config.motion,
        dpi_scale,
    );
    let dpi_changed = (previous_metrics.scale - previous_layout_metrics.scale).abs() > f32::EPSILON;
    let previous_offset = config.monitor.offset;
    let previous_style = config.appearance.background_style;
    let previous_render_mode = config.appearance.render_mode;
    let previous_window_refraction = config.appearance.liquid_window_refraction;
    let previous_precise_refraction = config.appearance.precise_liquid_refraction;
    let previous_opacity = config.appearance.opacity;
    let previous_radius = config.appearance.corner_radius;
    let previous_theme = config.appearance.theme;
    let previous_accent = config.appearance.accent;
    let previous_layer = config.appearance.layer;
    let previous_icon_pack = config.appearance.icon_pack.clone();
    let previous_auto_hide = config.behavior.auto_hide;
    let previous_auto_hide_mode = config.behavior.auto_hide_mode;
    let previous_edge_reveal = config.behavior.edge_reveal;
    let previous_yield = config.behavior.yield_to_fullscreen;
    let previous_hotkey = config.behavior.toggle_hotkey.clone();
    let previous_motion = config.motion.clone();
    let previous_magnification = config.behavior.magnification;
    let previous_launch = config.behavior.launch_animation;
    let previous_indicator = config.behavior.show_running_indicator;
    config.appearance = values.appearance;
    config.behavior = values.behavior;
    config.motion = values.motion;
    config.monitor = values.monitor;
    let mut next_geom_appearance = config.appearance.clone();
    next_geom_appearance.corner_radius = 0.0;
    let next_layout_metrics = Metrics::new(
        &next_geom_appearance,
        &config.behavior,
        &config.motion,
        dpi_scale,
    );
    let hotkey_changed = config.behavior.toggle_hotkey != previous_hotkey;
    let theme_changed =
        config.appearance.theme != previous_theme || config.appearance.accent != previous_accent;
    let refresh_glass = config.appearance.background_style != previous_style
        || config.appearance.render_mode != previous_render_mode;
    let liquid_window_refraction_changed =
        config.appearance.liquid_window_refraction != previous_window_refraction;
    let precision_changed =
        config.appearance.precise_liquid_refraction != previous_precise_refraction;
    let radius_changed = config.appearance.corner_radius != previous_radius;
    let update_glass = refresh_glass
        || theme_changed
        || (config.appearance.opacity - previous_opacity).abs() > f32::EPSILON
        || radius_changed;
    let layer_style_changed = config.appearance.layer != previous_layer;
    let icons_changed = config.appearance.icon_pack != previous_icon_pack;
    let refresh_fullscreen = config.behavior.yield_to_fullscreen != previous_yield;
    let layer_changed = layer_style_changed
        || config.behavior.auto_hide != previous_auto_hide
        || config.behavior.auto_hide_mode != previous_auto_hide_mode
        || refresh_fullscreen;
    let auto_hide_changed = layer_changed || config.behavior.edge_reveal != previous_edge_reveal;
    let motion_changed = config.motion != previous_motion
        || config.behavior.magnification != previous_magnification
        || config.behavior.launch_animation != previous_launch
        || config.behavior.show_running_indicator != previous_indicator;
    SettingsEffect {
        changed,
        release_drag: changed && config.behavior.locked,
        reset_manual_hidden: changed
            && (layer_style_changed
                || config.behavior.auto_hide != previous_auto_hide
                || config.behavior.auto_hide_mode != previous_auto_hide_mode
                || config.behavior.toggle_hotkey.enabled != previous_hotkey.enabled
                || !config.behavior.auto_hide),
        refresh_glass,
        liquid_window_refraction_changed,
        precision_changed,
        update_glass,
        radius_changed,
        motion_changed,
        theme_changed,
        refresh_fullscreen,
        layer_style_changed,
        layer_changed,
        auto_hide_changed,
        relayout: dpi_changed
            || next_layout_metrics != previous_layout_metrics
            || (config.monitor.offset - previous_offset).abs() > f32::EPSILON,
        save: changed,
        icons_changed,
        sync_hotkeys: hotkey_changed,
        push_values: false,
        push_diagnostics: false,
    }
}

/// Pure command dispatch: the only place a settings command may mutate `DockConfig`.
///
/// Commands that persist nothing (`SetStartup`, update checks, font jobs, …) return the
/// default effect and their platform work stays in the shell; live edits and resets report every
/// consequence so the shell never has to re-derive them from the configuration.
fn apply_settings_command(
    config: &mut DockConfig,
    command: &SettingsCommand,
    previous_metrics: Metrics,
    dpi_scale: f32,
) -> SettingsEffect {
    match command {
        SettingsCommand::Apply(values) => {
            // A slider update may have been queued before a tray selection. Only
            // SetAppearance writes those shared fields. Import/reset still use
            // apply_values directly to replace every section intentionally.
            let mut values = (**values).clone();
            TrayAppearance::from(&config.appearance).apply(&mut values.appearance);
            apply_values(config, values, previous_metrics, dpi_scale)
        }
        SettingsCommand::SetAppearance(edit) => {
            let mut values = SettingsValues::from_config(config);
            edit.apply(&mut values.appearance);
            apply_values(config, values, previous_metrics, dpi_scale)
        }
        SettingsCommand::Reset => {
            // Items, update and font settings live outside `SettingsValues`, so the
            // defaults only restore the four editable sections.
            let mut effect = apply_values(
                config,
                SettingsValues::default(),
                previous_metrics,
                dpi_scale,
            );
            effect.push_values = true;
            effect.push_diagnostics = true;
            effect
        }
        _ => SettingsEffect::default(),
    }
}

fn bootstrap_fonts(
    mode: UiLaunchMode,
    loaded: bool,
    catalog: &[FontCatalogEntry],
) -> Vec<FontCatalogEntry> {
    if matches!(mode, UiLaunchMode::Settings) && loaded {
        catalog.to_vec()
    } else {
        Vec::new()
    }
}

/// User-facing name of an export scope.
fn scope_label(scope: ConfigExportKind) -> &'static str {
    match scope {
        ConfigExportKind::Full => "完整配置",
        ConfigExportKind::Settings => "设置",
    }
}

/// Whether a command targets icon packs or custom item icons.
fn is_icon_command(command: &SettingsCommand) -> bool {
    matches!(
        command,
        SettingsCommand::RefreshIconPacks
            | SettingsCommand::ImportIconPackFolder(_)
            | SettingsCommand::ImportIconPackZip(_)
            | SettingsCommand::ApplyIconPack(_)
            | SettingsCommand::DeleteIconPack(_)
            | SettingsCommand::SetItemCustomIcon { .. }
            | SettingsCommand::SetItemPackIcon { .. }
            | SettingsCommand::ResetItemIcon(_)
            | SettingsCommand::ResetAllCustomIcons
            | SettingsCommand::OpenIconsDirectory
    )
}

/// Whether a command must be refused while the configuration is read-only.
///
/// Export is deliberately absent: a read-only file can still be backed up.
fn blocked_in_read_only(command: &SettingsCommand) -> bool {
    matches!(
        command,
        SettingsCommand::Apply(_)
            | SettingsCommand::SetAppearance(_)
            | SettingsCommand::Reset
            | SettingsCommand::ImportConfig { .. }
            | SettingsCommand::ImportIconPackFolder(_)
            | SettingsCommand::ImportIconPackZip(_)
            | SettingsCommand::ApplyIconPack(_)
            | SettingsCommand::DeleteIconPack(_)
            | SettingsCommand::SetItemCustomIcon { .. }
            | SettingsCommand::SetItemPackIcon { .. }
            | SettingsCommand::ResetItemIcon(_)
            | SettingsCommand::ResetAllCustomIcons
    )
}

/// Whether a command can change what the update panel shows.
///
/// Slider drags send an `Apply` per move, and pushing an unchanged update view costs a
/// full IPC round trip.
fn touches_updates(command: &SettingsCommand) -> bool {
    matches!(
        command,
        SettingsCommand::CheckForUpdates
            | SettingsCommand::CheckForUpdatesIfNeeded
            | SettingsCommand::DownloadUpdate
            | SettingsCommand::CancelUpdateDownload
            | SettingsCommand::SetUpdateConfig { .. }
            | SettingsCommand::InstallUpdate
    )
}

/// Maps a registration attempt plus the freshly queried state onto the startup row.
///
/// The query wins over the request: a failed or only partially applied registration must
/// not leave the switch showing a state the system does not actually have.
fn startup_outcome(
    result: std::io::Result<Option<String>>,
    state: std::io::Result<StartupState>,
    requested: StartupMode,
) -> (Option<String>, bool, StartupMode) {
    let error = match result {
        Ok(Some(warning)) => Some(warning),
        Ok(None) => None,
        Err(error) => Some(format!("开机启动设置失败：{error}")),
    };
    (
        error,
        state.as_ref().is_ok_and(|state| state.enabled),
        state.map_or(requested, |state| state.preferred),
    )
}

impl SettingsHost {
    /// Whether a `WM_COPYDATA` sender belongs to the spawned settings process.
    pub(super) fn accepts_sender(&mut self, sender: HWND) -> bool {
        // Reap an exited child first so a recycled PID cannot match a stale child.
        self.poll_child();
        let Some(sender_pid) = window_process_id(sender) else {
            return false;
        };
        self.child
            .as_ref()
            .is_some_and(|child| sender_pid == child.id())
    }

    pub(super) fn has_live_child(&mut self) -> bool {
        self.poll_child();
        self.child.is_some()
    }

    fn poll_child(&mut self) {
        let exited = match self.child.as_mut() {
            Some(child) => !matches!(child.try_wait(), Ok(None)),
            None => false,
        };
        if exited {
            self.clear_session();
        }
    }

    fn clear_session(&mut self) {
        if let Some(mut sender) = self.sender.take() {
            sender.stop();
        }
        self.child = None;
        self.ui_hwnd = None;
        self.pending_events = Vec::new();
        self.session_token = String::new();
        self.sent_font_catalog_version = None;
    }

    fn needs_font_catalog(&self, version: u64) -> bool {
        self.sent_font_catalog_version != Some(version)
    }

    fn mark_font_catalog_sent(&mut self, version: u64) {
        self.sent_font_catalog_version = Some(version);
    }

    fn prepare_open_fonts(&self, ctx: &SettingsUiContext<'_>) -> Option<Vec<FontCatalogEntry>> {
        (ctx.font_catalog_loaded && self.needs_font_catalog(ctx.font_catalog_version))
            .then(|| ctx.font_catalog.to_vec())
    }

    fn send_event(&mut self, event: DockToUiEvent) -> bool {
        self.poll_child();
        if self.child.is_none() {
            return false;
        }
        if let Some(hwnd) = self.ui_hwnd {
            if !is_window(hwnd) {
                self.clear_session();
                return false;
            }
            if let Some(sender) = &self.sender {
                if sender.enqueue(event) {
                    return true;
                }
                self.clear_session();
                return false;
            }
            let frame = DockToUiEventFrame {
                token: self.session_token.clone(),
                event,
            };
            match serde_json::to_vec(&frame) {
                Ok(payload) => {
                    if send_copydata_from(self.owner, hwnd, COPYDATA_UI_MAGIC, &payload).is_ok() {
                        return true;
                    }
                    self.clear_session();
                    return false;
                }
                Err(_) => {
                    self.queue_pending(frame.event);
                    return true;
                }
            }
        }
        self.queue_pending(event);
        true
    }

    fn queue_pending(&mut self, event: DockToUiEvent) {
        if self.pending_events.len() >= MAX_PENDING_EVENTS {
            self.pending_events.remove(0);
        }
        self.pending_events.push(event);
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
        let (startup_enabled, startup_mode) = ctx.startup.unwrap_or((false, StartupChoice::Task));
        let session_token = secure_random_hex(16)
            .ok_or_else(|| std::io::Error::other("无法生成设置进程会话语令"))?;
        let include_fonts = matches!(mode, UiLaunchMode::Settings) && ctx.font_catalog_loaded;
        let boot = UiBootstrap {
            mode,
            dock_hwnd: ctx.owner.0 as isize,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            available_fonts: bootstrap_fonts(mode, ctx.font_catalog_loaded, ctx.font_catalog),
            values: ctx.values.clone(),
            startup_enabled,
            startup_mode,
            store: cfg!(feature = "store"),
            system_dark: !prefers_light_theme(),
            update_view: update_view_from_snapshot(ctx.update_snapshot),
            announcements_view: ctx.announcements_view.clone(),
            popup_announcement: ctx.popup_announcement.cloned(),
            font_manage: ctx.font_manage.clone(),
            icon_packs: if matches!(mode, UiLaunchMode::Settings) {
                ctx.icon_packs.to_vec()
            } else {
                Vec::new()
            },
            dock_item_icons: if matches!(mode, UiLaunchMode::Settings) {
                ctx.dock_item_icons.to_vec()
            } else {
                Vec::new()
            },
            icon_manage: ctx.icon_manage.clone(),
            diagnostics_view: ctx.diagnostics_view.clone(),
            toggle_hotkey_status: ctx.toggle_hotkey_status.clone(),
            session_token: session_token.clone(),
            config_dir: config_directory.to_string_lossy().into_owned(),
        };
        let payload = serde_json::to_vec(&boot).map_err(std::io::Error::other)?;
        let mut child = Command::new(&helper)
            .arg("--dock-hwnd")
            .arg((ctx.owner.0 as isize).to_string())
            .stdin(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        if let Some(mut sender) = self.sender.take() {
            sender.stop();
        }
        self.child = Some(child);
        self.owner = ctx.owner;
        self.ui_hwnd = None;
        self.session_token = session_token;
        self.pending_events = Vec::new();
        self.sent_font_catalog_version = include_fonts.then_some(ctx.font_catalog_version);
        if let Some(mut stdin) = stdin {
            // Write the bootstrap off the UI thread: a slow child start (e.g. AV
            // scanning glide-settings.exe) must not freeze the dock message loop.
            // Dropping stdin afterwards signals EOF so a failed write cannot leave
            // the child blocked waiting for a complete bootstrap.
            std::thread::spawn(move || {
                if let Err(error) = stdin.write_all(&payload) {
                    tracing::warn!(%error, "failed to write settings bootstrap");
                }
            });
        }
        Ok(())
    }

    pub(super) fn register_ui_window(&mut self, ui_hwnd: HWND) {
        self.poll_child();
        if self.child.is_none() || !is_window(ui_hwnd) {
            return;
        }
        if let Some(mut sender) = self.sender.take() {
            sender.stop();
        }
        self.ui_hwnd = Some(ui_hwnd);
        let queued = std::mem::take(&mut self.pending_events);
        let target = SettingsSendTarget {
            owner: self.owner.0 as isize,
            ui: ui_hwnd.0 as isize,
            token: self.session_token.clone(),
        };
        if let Some(sender) = SettingsEventSender::spawn(target, queued) {
            self.sender = Some(sender);
        }
    }

    pub(super) fn open(&mut self, ctx: &SettingsUiContext<'_>) -> Result<(), SettingsLaunchError> {
        let available_fonts = self.prepare_open_fonts(ctx);
        let sent_fonts = available_fonts.is_some();
        let update = SettingsUpdate {
            values: Some(ctx.values.clone()),
            startup: ctx.startup,
            available_fonts,
            font_manage: Some(ctx.font_manage.clone()),
            icon_packs: Some(ctx.icon_packs.to_vec()),
            dock_item_icons: Some(ctx.dock_item_icons.to_vec()),
            icon_manage: Some(ctx.icon_manage.clone()),
            update_view: Some(update_view_from_snapshot(ctx.update_snapshot)),
            announcements_view: Some(ctx.announcements_view.clone()),
            diagnostics_view: Some(ctx.diagnostics_view.clone()),
            toggle_hotkey_status: Some(ctx.toggle_hotkey_status.clone()),
            show: true,
            ..Default::default()
        };
        if self.send_event(DockToUiEvent::UpdateSettings(Box::new(update))) {
            if sent_fonts {
                self.mark_font_catalog_sent(ctx.font_catalog_version);
            }
            return Ok(());
        }
        self.spawn_helper(UiLaunchMode::Settings, ctx)
    }

    pub(super) fn open_update_window(
        &mut self,
        ctx: &SettingsUiContext<'_>,
    ) -> Result<(), SettingsLaunchError> {
        let update = UpdateWindowUpdate {
            view: Some(update_view_from_snapshot(ctx.update_snapshot)),
            theme: Some(ctx.values.appearance.theme),
            accent: Some(ctx.values.appearance.accent),
            system_dark: Some(!prefers_light_theme()),
            show: true,
        };
        if self.send_event(DockToUiEvent::UpdateWindow(Box::new(update))) {
            return Ok(());
        }
        self.spawn_helper(UiLaunchMode::Update, ctx)
    }

    pub(super) fn open_announcement_window(
        &mut self,
        ctx: &SettingsUiContext<'_>,
    ) -> Result<(), SettingsLaunchError> {
        let update = AnnouncementWindowUpdate {
            item: ctx.popup_announcement.cloned(),
            theme: Some(ctx.values.appearance.theme),
            accent: Some(ctx.values.appearance.accent),
            system_dark: Some(!prefers_light_theme()),
            show: true,
        };
        if self.send_event(DockToUiEvent::UpdateAnnouncementWindow(Box::new(update))) {
            return Ok(());
        }
        self.spawn_helper(UiLaunchMode::Announcement, ctx)
    }

    pub(super) fn open_notice(
        &mut self,
        kind: NoticeKind,
        ctx: &SettingsUiContext<'_>,
    ) -> Result<(), SettingsLaunchError> {
        let update = NoticeUpdate {
            kind: Some(kind),
            theme: Some(ctx.values.appearance.theme),
            system_dark: Some(!prefers_light_theme()),
            feedback: Some(String::new()),
            show: true,
        };
        if self.send_event(DockToUiEvent::UpdateNotice(update)) {
            return Ok(());
        }
        self.spawn_helper(UiLaunchMode::Notice(kind), ctx)
    }

    pub(super) fn shutdown(&mut self) {
        if let Some(mut sender) = self.sender.take() {
            sender.stop();
        }
        if let Some(hwnd) = self.ui_hwnd.take()
            && is_window(hwnd)
            && !self.session_token.is_empty()
        {
            let frame = DockToUiEventFrame {
                token: self.session_token.clone(),
                event: DockToUiEvent::CloseUi,
            };
            if let Ok(payload) = serde_json::to_vec(&frame) {
                let _ = send_copydata_from(self.owner, hwnd, COPYDATA_UI_MAGIC, &payload);
            }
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
        let _ = self.send_event(DockToUiEvent::UpdateWindow(Box::new(UpdateWindowUpdate {
            system_dark: Some(dark),
            ..Default::default()
        })));
        let _ = self.send_event(DockToUiEvent::UpdateAnnouncementWindow(Box::new(
            AnnouncementWindowUpdate {
                system_dark: Some(dark),
                ..Default::default()
            },
        )));
        let _ = self.send_event(DockToUiEvent::UpdateNotice(NoticeUpdate {
            system_dark: Some(dark),
            ..Default::default()
        }));
    }

    pub(super) fn update(&mut self, update: SettingsUpdate) {
        let _ = self.update_sent(update);
    }

    fn update_sent(&mut self, update: SettingsUpdate) -> bool {
        self.poll_child();
        if self.child.is_some() {
            self.send_event(DockToUiEvent::UpdateSettings(Box::new(update)))
        } else {
            false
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

    pub(super) fn update_announcements_view(&mut self, view: SettingsAnnouncementsView) {
        self.poll_child();
        if self.child.is_none() {
            return;
        }
        self.update(SettingsUpdate {
            announcements_view: Some(view),
            ..Default::default()
        });
    }

    pub(super) fn update_update_view(&mut self, snapshot: &UpdateSnapshot) {
        self.poll_child();
        if self.child.is_none() {
            return;
        }
        // Each download percent posts a worker message; pushing every one through
        // a blocking SendMessageTimeout can stall the dock when the UI is busy.
        // Throttle intermediate progress, but always push terminal states.
        let terminal = !snapshot.downloading || snapshot.ready || !snapshot.error.is_empty();
        let now = Instant::now();
        if !terminal
            && let Some(last) = self.last_update_view_push
            && now.duration_since(last) < Duration::from_millis(200)
        {
            return;
        }
        self.last_update_view_push = Some(now);
        self.update(SettingsUpdate {
            update_view: Some(update_view_from_snapshot(snapshot)),
            ..Default::default()
        });
    }
}

impl DockApp {
    pub(super) fn publish_diagnostics(&mut self, view: SettingsDiagnosticsView, copy: bool) {
        let startup = self
            .static_diagnostics
            .as_ref()
            .and_then(|info| info.startup_state)
            .map(|(enabled, mode)| (enabled, startup_choice(mode)));
        let mut update = SettingsUpdate {
            startup,
            ..Default::default()
        };
        if copy {
            match copy_diagnostics(self.hwnd, &view.report) {
                Ok(()) => {
                    update.error = Some("诊断报告已复制到剪贴板".into());
                    update.tone = Some("success".into());
                }
                Err(e) => update.error = Some(format!("复制失败：{e}")),
            }
        }
        update.diagnostics_view = Some(view);
        self.settings.update(update);
    }

    fn dispatch_settings_ui(
        &mut self,
        mode: UiLaunchMode,
        update_snapshot: &UpdateSnapshot,
    ) -> Result<(), SettingsLaunchError> {
        self.dispatch_settings_ui_with_popup(mode, update_snapshot, None)
    }

    fn dispatch_settings_ui_with_popup(
        &mut self,
        mode: UiLaunchMode,
        update_snapshot: &UpdateSnapshot,
        popup_announcement: Option<&AnnouncementViewItem>,
    ) -> Result<(), SettingsLaunchError> {
        let has_child = self.settings.has_live_child();
        if !has_child && self.hotkeys_suspended {
            self.hotkeys_suspended = false;
            self.sync_hotkeys(false);
        }
        let font_manage = if matches!(mode, UiLaunchMode::Settings) {
            self.font_service().snapshot()
        } else {
            self.font_service
                .get()
                .map_or_else(SettingsFontManageView::default, |service| {
                    service.snapshot()
                })
        };
        let announcements_view = if matches!(mode, UiLaunchMode::Settings) {
            self.announcements.view()
        } else {
            SettingsAnnouncementsView::default()
        };
        // A notice or update window never displays diagnostics. If the same
        // child later opens Settings it receives both fields in the show event.
        let (diagnostics_view, startup, icon_packs, dock_item_icons, icon_manage) =
            if matches!(mode, UiLaunchMode::Settings) {
                let diagnostics = self.diagnostics_cache.clone();
                let startup = self
                    .static_diagnostics
                    .as_ref()
                    .and_then(|info| info.startup_state)
                    .map(|(enabled, mode)| (enabled, startup_choice(mode)));
                (
                    diagnostics,
                    startup,
                    self.build_icon_pack_views(),
                    self.build_dock_item_icon_views(),
                    self.icon_manage_service()
                        .snapshot(&self.config.appearance.icon_pack),
                )
            } else {
                (
                    SettingsDiagnosticsView::default(),
                    None,
                    Vec::new(),
                    Vec::new(),
                    SettingsIconManageView::default(),
                )
            };
        let ctx = SettingsUiContext {
            owner: self.hwnd,
            values: SettingsValues::from_config(&self.config),
            config_path: self.store.path(),
            update_snapshot,
            announcements_view: &announcements_view,
            popup_announcement,
            font_catalog: &self.font_catalog,
            font_catalog_loaded: self.font_catalog_loaded,
            font_catalog_version: self.font_catalog_version,
            font_manage: &font_manage,
            icon_packs: &icon_packs,
            dock_item_icons: &dock_item_icons,
            icon_manage: &icon_manage,
            diagnostics_view: &diagnostics_view,
            startup,
            toggle_hotkey_status: &self.toggle_hotkey_status,
        };
        if !has_child {
            return self.settings.spawn_helper(mode, &ctx);
        }
        match mode {
            UiLaunchMode::Settings => self.settings.open(&ctx),
            UiLaunchMode::Update => self.settings.open_update_window(&ctx),
            UiLaunchMode::Announcement => self.settings.open_announcement_window(&ctx),
            UiLaunchMode::Notice(kind) => self.settings.open_notice(kind, &ctx),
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
            if let Err(error) = self.dispatch_settings_ui(UiLaunchMode::Notice(kind), &snapshot) {
                tracing::error!(%error, "failed to open privilege notice dialog");
            }
        }
    }

    /// Opens the settings center UI window.
    pub(super) fn open_settings(&mut self) {
        if self.read_only {
            // Still open: exporting a backup must stay reachable, and the window
            // is the only place that explains why edits will not be saved.
            self.set_error("配置为只读：可导出备份，修改与导入将被拒绝".to_string());
        }
        if !self.font_catalog_loaded {
            self.font_service().request_local_catalog();
        }
        self.font_service().refresh_catalog(false);
        self.ensure_icon_packs_loaded();
        self.invalidate_static_diagnostics();
        self.updater.check_if_needed();
        self.announcements.check_if_needed();
        let snapshot = self.updater.snapshot();
        if let Err(error) = self.dispatch_settings_ui(UiLaunchMode::Settings, &snapshot) {
            tracing::error!(%error, "failed to open settings");
            self.set_error(format!("无法打开设置窗口：{error}"));
        } else {
            self.request_diagnostics();
        }
    }

    /// Send just the tray choices, leaving in-flight slider edits untouched.
    pub(super) fn sync_settings_values(&mut self) {
        self.settings.update(SettingsUpdate {
            tray_appearance: Some(TrayAppearance::from(&self.config.appearance)),
            ..Default::default()
        });
    }

    /// Pushes live global hotkey status strings to an open settings window.
    pub(super) fn sync_hotkey_statuses(&mut self) {
        self.settings.update(SettingsUpdate {
            toggle_hotkey_status: Some(self.toggle_hotkey_status.clone()),
            ..Default::default()
        });
    }

    pub(super) fn on_update_worker_ready(&mut self) {
        let snapshot = self.updater.snapshot();
        self.settings.update_update_view(&snapshot);
        let Some(popup_snapshot) = self.updater.take_pending_update_popup() else {
            return;
        };
        if popup_snapshot.latest_version.is_empty() {
            return;
        }
        if let Err(error) = self.dispatch_settings_ui(UiLaunchMode::Update, &popup_snapshot) {
            tracing::warn!(%error, "failed to open update window");
        }
    }

    pub(super) fn on_announcements_ready(&mut self) {
        let view = self.announcements.view();
        self.settings.update_announcements_view(view);
        if is_builtin_admin_without_approval() || is_elevated() {
            return;
        }
        let Some(popup_item) = self.announcements.take_pending_popup() else {
            return;
        };
        let snapshot = self.updater.snapshot();
        if let Err(error) = self.dispatch_settings_ui_with_popup(
            UiLaunchMode::Announcement,
            &snapshot,
            Some(&popup_item),
        ) {
            tracing::warn!(%error, "failed to open announcement popup");
        }
    }

    fn icon_manage_snapshot(&self) -> SettingsIconManageView {
        self.icon_manage_service
            .get()
            .map(|service| service.snapshot(&self.config.appearance.icon_pack))
            .unwrap_or_else(|| SettingsIconManageView {
                active_pack_id: self.config.appearance.icon_pack.clone(),
                icons_dir: dock_storage::icons_dir().to_string_lossy().into_owned(),
                ..Default::default()
            })
    }

    pub(super) fn sync_settings_icons_if_open(&mut self) {
        self.sync_settings_icons_with_toast(None);
    }

    pub(super) fn sync_settings_icons_with_toast(&mut self, toast: Option<(String, bool)>) {
        if !self.settings.has_live_child() {
            return;
        }
        let icon_packs = self.build_icon_pack_views();
        let dock_item_icons = self.build_dock_item_icon_views();
        let icon_manage = self.icon_manage_snapshot();
        let (error, tone) = match toast {
            Some((msg, success)) => (
                Some(msg),
                Some(if success { "success" } else { "error" }.to_string()),
            ),
            None => (None, None),
        };
        self.settings.update(SettingsUpdate {
            values: Some(SettingsValues::from_config(&self.config)),
            icon_packs: Some(icon_packs),
            dock_item_icons: Some(dock_item_icons),
            icon_manage: Some(icon_manage),
            error,
            tone,
            ..Default::default()
        });
    }

    pub(super) fn build_icon_pack_views(&self) -> Vec<IconPackView> {
        let active_id = self.config.appearance.icon_pack.as_str();
        let bin_full = self.recycle_bin_full();
        let matchable_items: Vec<&dock_core::DockItem> = self
            .config
            .items
            .iter()
            .filter(|item| item.kind != ItemKind::Separator)
            .collect();
        let total_matchable = matchable_items.len() as u32;
        self.icon_packs
            .iter()
            .map(|pack| {
                let manifest = pack.index.manifest();
                let matched_count = matchable_items
                    .iter()
                    .filter(|item| {
                        let manual_same = item
                            .custom_icon
                            .as_deref()
                            .and_then(CustomIconRef::parse)
                            .is_some_and(|r| match r {
                                CustomIconRef::Pack { pack_id, rel_path } => {
                                    pack_id == manifest.id && pack.index.contains_file(&rel_path)
                                }
                                CustomIconRef::Custom(_) => false,
                            });
                        manual_same || pack.index.match_item(item, bin_full).is_some()
                    })
                    .count() as u32;
                IconPackView {
                    id: manifest.id.clone(),
                    name: manifest.name.clone(),
                    author: manifest.author.clone(),
                    description: manifest.description.clone(),
                    license: manifest.license.clone(),
                    source: manifest.source,
                    icon_count: pack.index.files().len() as u32,
                    matched_count,
                    total_matchable,
                    active: !active_id.is_empty() && manifest.id.eq_ignore_ascii_case(active_id),
                    preview_paths: pack
                        .preview_paths
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect(),
                }
            })
            .collect()
    }

    pub(super) fn build_dock_item_icon_views(&self) -> Vec<DockItemIconView> {
        let icons_dir = dock_storage::icons_dir();
        let active_pack = self.active_icon_pack();
        let has_active_pack = active_pack.is_some();
        let bin_full = self.recycle_bin_full();
        self.config
            .items
            .iter()
            .filter(|item| item.kind != ItemKind::Separator)
            .map(|item| {
                let (origin, override_path) = super::render::resolve_item_icon_override(
                    item,
                    &icons_dir,
                    active_pack,
                    bin_full,
                );
                let resolved_icon_path = match override_path {
                    Some(path) => path.to_string_lossy().into_owned(),
                    None if item.kind == ItemKind::Widget => String::new(),
                    None if item.launch_type == dock_core::LaunchType::PackagedApp => {
                        let aumid = item.target_path.trim();
                        if aumid.is_empty() {
                            String::new()
                        } else {
                            format!("shell:AppsFolder\\{aumid}")
                        }
                    }
                    None => item
                        .icon_location
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(item.target_path.trim())
                        .to_string(),
                };
                let target_summary = if item.kind == ItemKind::Widget {
                    "系统小组件".to_string()
                } else if item.launch_type == dock_core::LaunchType::PackagedApp {
                    "商店应用".to_string()
                } else if item.launch_type == dock_core::LaunchType::ShellItem {
                    "系统项".to_string()
                } else if item.kind == ItemKind::Folder {
                    "文件夹".to_string()
                } else {
                    std::path::Path::new(&item.target_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(item.target_path.as_str())
                        .to_string()
                };
                let unmatched = has_active_pack && origin == IconOrigin::Default;
                DockItemIconView {
                    id: item.id,
                    display_name: item.label().to_string(),
                    target_summary,
                    kind: item.kind,
                    custom_icon: item.custom_icon.clone(),
                    origin,
                    resolved_icon_path,
                    unmatched,
                }
            })
            .collect()
    }

    pub(crate) fn on_icon_manage_updated(&mut self) {
        let Some(service) = self.icon_manage_service.get() else {
            return;
        };
        let updates = service.take_updates(&self.config.appearance.icon_pack);
        let packs_changed = updates.loaded_packs.is_some();
        if let Some(packs) = updates.loaded_packs {
            self.icon_packs = packs;
            self.icon_packs_loaded = true;
        }
        let mut config_changed = false;
        let mut reload_all = false;
        if let Some(deleted_id) = updates.deleted_pack_id.as_deref() {
            if self
                .config
                .appearance
                .icon_pack
                .eq_ignore_ascii_case(deleted_id)
            {
                self.config.appearance.icon_pack.clear();
                config_changed = true;
                reload_all = true;
            }
            for item in &mut self.config.items {
                if let Some(raw) = item.custom_icon.as_deref()
                    && let Some(CustomIconRef::Pack { pack_id, .. }) = CustomIconRef::parse(raw)
                    && pack_id.eq_ignore_ascii_case(deleted_id)
                {
                    item.custom_icon = None;
                    config_changed = true;
                    reload_all = true;
                }
            }
        }
        let mut custom_changed = false;
        for (item_id, icon_ref) in updates.imported_custom {
            custom_changed |= self.set_item_custom_icon_ref_inner(item_id, icon_ref, false);
        }
        if let Some(imported_id) = updates.imported_pack_id.as_deref()
            && self
                .config
                .appearance
                .icon_pack
                .eq_ignore_ascii_case(imported_id)
        {
            reload_all = true;
        }
        if config_changed {
            self.config.normalize();
            self.mark_dirty();
        }
        if reload_all {
            self.reload_all_icons();
        }
        let (error, tone) = match updates.toast {
            Some((msg, success)) => (
                Some(msg),
                Some(if success { "success" } else { "error" }.to_string()),
            ),
            None => (None, None),
        };
        let mut view = updates.view;
        view.active_pack_id = self.config.appearance.icon_pack.clone();
        self.settings.update(SettingsUpdate {
            values: (config_changed || custom_changed)
                .then(|| SettingsValues::from_config(&self.config)),
            icon_packs: (packs_changed || custom_changed).then(|| self.build_icon_pack_views()),
            dock_item_icons: (packs_changed || reload_all || custom_changed)
                .then(|| self.build_dock_item_icon_views()),
            icon_manage: Some(view),
            error,
            tone,
            ..Default::default()
        });
    }

    pub(super) fn on_font_manage_updated(&mut self) {
        let Some(service) = self.font_service.get() else {
            return;
        };
        let (view, dirty, loaded_catalog, removed_ids) = service.take_updates();
        if !dirty && loaded_catalog.is_none() {
            self.settings.update(SettingsUpdate {
                font_manage: Some(view),
                ..Default::default()
            });
            return;
        }
        let mut catalog_changed = false;
        if let Some(catalog) = loaded_catalog {
            catalog_changed = !self.font_catalog_loaded || self.font_catalog != catalog;
            self.font_catalog = catalog;
            self.font_catalog_loaded = true;
            if catalog_changed {
                self.font_catalog_version = self.font_catalog_version.wrapping_add(1);
            }
        }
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
            self.save_now();
        }
        if catalog_changed || !removed_ids.is_empty() {
            self.sync_dock_font_force(true);
        }
        let send_fonts =
            self.font_catalog_loaded && self.settings.needs_font_catalog(self.font_catalog_version);
        let diagnostics_view = self.settings_diagnostics_view();
        let update = SettingsUpdate {
            values: Some(SettingsValues::from_config(&self.config)),
            available_fonts: send_fonts.then(|| self.font_catalog.clone()),
            font_manage: Some(view),
            diagnostics_view: Some(diagnostics_view),
            ..Default::default()
        };
        if self.settings.update_sent(update) && send_fonts {
            self.settings
                .mark_font_catalog_sent(self.font_catalog_version);
        }
    }

    pub(super) fn on_settings_copydata(&mut self, bytes: &[u8]) {
        let Ok(frame) = serde_json::from_slice::<SettingsCommandFrame>(bytes) else {
            tracing::warn!("ignoring malformed settings IPC payload");
            return;
        };
        // The sender HWND in wparam is attacker-controlled, so the PID check alone
        // is spoofable; require the per-session token delivered over private stdin.
        if frame.token.is_empty() || frame.token != self.settings.session_token {
            tracing::warn!("ignoring settings IPC frame with invalid session token");
            return;
        }
        match frame.command {
            SettingsCommand::RegisterUiWindow(raw_hwnd) => {
                self.settings.register_ui_window(HWND(raw_hwnd as *mut _));
            }
            other => {
                let refresh_updates = touches_updates(&other);
                self.handle_settings_command(other);
                if refresh_updates {
                    let snapshot = self.updater.snapshot();
                    self.settings.update_update_view(&snapshot);
                }
            }
        }
    }

    fn handle_settings_command(&mut self, command: SettingsCommand) {
        if self.read_only && blocked_in_read_only(&command) {
            let msg = "配置为只读，导入与修改不会保存".to_string();
            self.set_error(msg.clone());
            self.settings.update(SettingsUpdate {
                error: Some(msg),
                tone: Some("error".to_string()),
                values: Some(SettingsValues::from_config(&self.config)),
                icon_manage: is_icon_command(&command).then(|| self.icon_manage_snapshot()),
                ..Default::default()
            });
            return;
        }
        let fonts_before = (
            self.active_dock_font.clone(),
            self.active_dock_font_en.clone(),
        );
        let effect = apply_settings_command(
            &mut self.config,
            &command,
            self.metrics,
            self.monitor.dpi_scale,
        );
        match command {
            SettingsCommand::RegisterUiWindow(_) => {}
            SettingsCommand::Apply(_) | SettingsCommand::SetAppearance(_) => {
                self.apply_config_effect(&effect);
                if matches!(command, SettingsCommand::SetAppearance(_)) {
                    self.sync_settings_values();
                }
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
            SettingsCommand::ExportConfig { path, scope } => self.export_config(&path, scope),
            SettingsCommand::ImportConfig { path } => self.import_config(&path),
            SettingsCommand::OpenLogDirectory => {
                let directory = dock_storage::log_dir();
                if let Err(error) = std::fs::create_dir_all(&directory) {
                    let msg = format!("无法创建日志目录：{error}");
                    self.set_error(msg.clone());
                    self.settings.update(SettingsUpdate {
                        error: Some(msg),
                        ..Default::default()
                    });
                } else if let Err(error) = open_path(&directory.to_string_lossy()) {
                    let msg = format!("无法打开日志目录：{error}");
                    self.set_error(msg.clone());
                    self.settings.update(SettingsUpdate {
                        error: Some(msg),
                        ..Default::default()
                    });
                }
            }
            SettingsCommand::Reset => {
                self.apply_config_effect(&effect);
                let diagnostics_view = effect
                    .push_diagnostics
                    .then(|| self.settings_diagnostics_view());
                self.settings.update(SettingsUpdate {
                    values: effect
                        .push_values
                        .then(|| SettingsValues::from_config(&self.config)),
                    diagnostics_view,
                    error: Some("已恢复默认设置".to_string()),
                    tone: Some("success".to_string()),
                    ..Default::default()
                });
            }
            SettingsCommand::Reload => {
                if self.reload_config() {
                    let diagnostics_view = self.settings_diagnostics_view();
                    self.settings.update(SettingsUpdate {
                        values: Some(SettingsValues::from_config(&self.config)),
                        diagnostics_view: Some(diagnostics_view),
                        error: Some("已重新加载配置".to_string()),
                        tone: Some("success".to_string()),
                        ..Default::default()
                    });
                } else {
                    self.settings.update(SettingsUpdate {
                        error: Some("读取配置失败，Dock 保留了原设置。请查看日志了解详情。".into()),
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
            SettingsCommand::RefreshFontCatalog => {
                self.font_catalog_loaded = false;
                self.font_service().refresh_catalog(true);
            }
            SettingsCommand::DownloadFont(id) => {
                if let Some(entry) = find_catalog_entry(&self.font_catalog, &id).cloned() {
                    self.font_service().start_batch_download(vec![entry]);
                }
            }
            SettingsCommand::RemoveFont(id) => {
                if let Some(entry) = find_catalog_entry(&self.font_catalog, &id).cloned() {
                    self.release_dock_font_for_ids(std::slice::from_ref(&entry.id));
                    self.font_service().start_batch_remove(vec![entry]);
                }
            }
            SettingsCommand::DownloadFonts(ids) => {
                let entries: Vec<FontCatalogEntry> = ids
                    .iter()
                    .filter_map(|id| find_catalog_entry(&self.font_catalog, id).cloned())
                    .filter(|entry| !entry.installed)
                    .collect();
                self.font_service().start_batch_download(entries);
            }
            SettingsCommand::RemoveFonts(ids) => {
                let entries: Vec<FontCatalogEntry> = ids
                    .iter()
                    .filter_map(|id| find_catalog_entry(&self.font_catalog, id).cloned())
                    .filter(|entry| entry.installed)
                    .collect();
                let removed_ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
                self.release_dock_font_for_ids(&removed_ids);
                self.font_service().start_batch_remove(entries);
            }
            SettingsCommand::CancelFontManage => {
                if let Some(service) = self.font_service.get() {
                    service.cancel();
                }
            }
            SettingsCommand::ImportLocalFonts(paths) => {
                self.font_service()
                    .start_local_import(paths.into_iter().map(PathBuf::from).collect());
            }
            SettingsCommand::OpenFontsDirectory => {
                let Some(dir) = fonts_root() else {
                    self.settings.update(SettingsUpdate {
                        error: Some("无法定位字体目录。".into()),
                        ..Default::default()
                    });
                    return;
                };
                let target = if dir.exists() {
                    dir
                } else if fonts_dir_writable(&dir) {
                    if let Err(error) = std::fs::create_dir_all(&dir) {
                        self.settings.update(SettingsUpdate {
                            error: Some(format!("无法创建字体目录：{error}")),
                            ..Default::default()
                        });
                        return;
                    }
                    dir
                } else {
                    dir.ancestors()
                        .find(|p| p.exists())
                        .map(Path::to_path_buf)
                        .unwrap_or(dir)
                };
                if let Err(error) = open_path(&target.to_string_lossy()) {
                    self.settings.update(SettingsUpdate {
                        error: Some(format!("无法打开字体目录：{error}")),
                        ..Default::default()
                    });
                } else {
                    self.font_catalog_loaded = false;
                }
            }
            SettingsCommand::RefreshIconPacks => {
                self.icon_manage_service().scan_packs(true);
            }
            SettingsCommand::ImportIconPackFolder(path) => {
                self.icon_manage_service()
                    .import_folder(PathBuf::from(path));
            }
            SettingsCommand::ImportIconPackZip(path) => {
                self.icon_manage_service().import_zip(PathBuf::from(path));
            }
            SettingsCommand::ApplyIconPack(pack_id) => {
                self.ensure_icon_packs_loaded();
                let normalized = dock_core::normalize_icon_pack_id(&pack_id);
                if !normalized.is_empty()
                    && !self
                        .icon_packs
                        .iter()
                        .any(|pack| pack.index.manifest().id.eq_ignore_ascii_case(&normalized))
                {
                    self.sync_settings_icons_with_toast(Some((
                        "未找到所选图标包，请刷新后重试".to_string(),
                        false,
                    )));
                    return;
                }
                if self.config.appearance.icon_pack != normalized {
                    self.config.appearance.icon_pack = normalized.clone();
                    self.config.normalize();
                    self.reload_all_icons();
                    self.mark_dirty();
                }
                let msg = if normalized.is_empty() {
                    "已切回程序默认图标".to_string()
                } else if let Some(pack) = self.active_icon_pack() {
                    format!("已应用图标包「{}」", pack.index.manifest().name)
                } else {
                    "图标包已切换".to_string()
                };
                self.sync_settings_icons_with_toast(Some((msg, true)));
            }
            SettingsCommand::DeleteIconPack(pack_id) => {
                self.icon_manage_service().delete_pack(pack_id);
            }
            SettingsCommand::SetItemCustomIcon {
                item_id,
                source_path,
            } => {
                self.icon_manage_service()
                    .import_custom_icon(item_id, PathBuf::from(source_path));
            }
            SettingsCommand::SetItemPackIcon {
                item_id,
                pack_id,
                rel_path,
            } => {
                let raw = CustomIconRef::Pack { pack_id, rel_path }.to_storage_string();
                if dock_platform_windows::resolve_custom_icon_path(&dock_storage::icons_dir(), &raw)
                    .is_none()
                {
                    self.sync_settings_icons_with_toast(Some((
                        "图标包中未找到该图片文件".to_string(),
                        false,
                    )));
                    return;
                }
                if self.set_item_custom_icon_ref_inner(item_id, raw, false) {
                    self.sync_settings_icons_with_toast(Some((
                        "已应用所选图标包图标".to_string(),
                        true,
                    )));
                }
            }
            SettingsCommand::ResetItemIcon(item_id) => {
                if self.reset_item_icon_inner(item_id, false) {
                    self.sync_settings_icons_with_toast(Some((
                        "已恢复默认/图标包图标".to_string(),
                        true,
                    )));
                }
            }
            SettingsCommand::ResetAllCustomIcons => {
                let count = self.reset_all_custom_icons_inner(false);
                if count > 0 {
                    self.sync_settings_icons_with_toast(Some((
                        format!("已恢复 {count} 项自定义图标"),
                        true,
                    )));
                }
            }
            SettingsCommand::OpenIconsDirectory => {
                let dir = dock_storage::icons_dir();
                let _ = std::fs::create_dir_all(dir.join("custom"));
                let _ = std::fs::create_dir_all(dir.join("packs"));
                if let Err(error) = open_path(&dir.to_string_lossy()) {
                    self.sync_settings_icons_with_toast(Some((
                        format!("无法打开图标目录：{error}"),
                        false,
                    )));
                }
            }
            SettingsCommand::RefreshDiagnostics => self.request_diagnostics(),
            SettingsCommand::CopyDiagnostics => {
                self.copy_report = true;
                self.invalidate_static_diagnostics();
                self.request_diagnostics();
            }
            SettingsCommand::CopyMotionConfig => {
                if let Err(error) = serde_json::to_string_pretty(&self.config.motion)
                    .map_err(std::io::Error::other)
                    .and_then(|text| copy_diagnostics(self.hwnd, &text))
                {
                    self.settings.update(SettingsUpdate {
                        error: Some(format!("复制动画配置失败：{error}")),
                        ..Default::default()
                    });
                } else {
                    self.notify_settings("动画参数已复制到剪贴板".to_string(), true);
                }
            }
            SettingsCommand::CheckForUpdates => {
                self.updater.check_now();
            }
            SettingsCommand::CheckForUpdatesIfNeeded => {
                self.updater.check_if_needed();
            }
            SettingsCommand::DownloadUpdate => {
                self.updater.start_download();
            }
            SettingsCommand::CancelUpdateDownload => {
                self.updater.cancel_download();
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
                if let Some(service) = self.font_service.get() {
                    service.set_route_mode(route_mode);
                }
                self.announcements.set_route_mode(route_mode);
                let snapshot = self.updater.snapshot();
                self.settings.update(SettingsUpdate {
                    update_view: Some(update_view_from_snapshot(&snapshot)),
                    ..Default::default()
                });
            }
            SettingsCommand::InstallUpdate => {
                self.updater.launch_update();
            }
            SettingsCommand::RefreshAnnouncements => {
                self.announcements.check_now();
                self.settings
                    .update_announcements_view(self.announcements.view());
            }
            SettingsCommand::CheckAnnouncementsIfNeeded => {
                self.announcements.check_if_needed();
                self.settings
                    .update_announcements_view(self.announcements.view());
            }
            SettingsCommand::MarkAnnouncementRead(id) => {
                self.announcements.mark_read(&id);
                self.settings
                    .update_announcements_view(self.announcements.view());
            }
            SettingsCommand::MarkAllAnnouncementsRead => {
                self.announcements.mark_all_read();
                self.settings
                    .update_announcements_view(self.announcements.view());
            }
            SettingsCommand::DismissAnnouncement(id) => {
                self.announcements.dismiss(&id);
                self.settings
                    .update_announcements_view(self.announcements.view());
            }
            SettingsCommand::SnoozeAnnouncement { id, hours } => {
                self.announcements.snooze(&id, hours);
                self.settings
                    .update_announcements_view(self.announcements.view());
            }
            SettingsCommand::TriggerAnnouncementAction(id) => {
                self.announcements.mark_read(&id);
                let resolved = self.announcements.resolve_action(&id);
                self.settings
                    .update_announcements_view(self.announcements.view());
                if let Some(action) = resolved {
                    match action {
                        crate::announcements::ResolvedAnnouncementAction::AppAction(app_action) => {
                            match app_action {
                                dock_core::AnnouncementAppAction::OpenUpdate => {
                                    self.updater.check_now();
                                }
                                dock_core::AnnouncementAppAction::OpenSettings => {
                                    self.open_settings();
                                }
                                dock_core::AnnouncementAppAction::OpenFonts => {
                                    self.open_settings();
                                    self.settings.update(SettingsUpdate {
                                        open_font_manager: true,
                                        show: true,
                                        ..Default::default()
                                    });
                                }
                            }
                        }
                        crate::announcements::ResolvedAnnouncementAction::OpenUrl(url) => {
                            let _ = open_path(&url);
                        }
                    }
                }
            }
            SettingsCommand::SetAnnouncementConfig {
                enabled,
                popup_enabled,
            } => {
                self.announcements.set_config(enabled, popup_enabled);
                self.settings
                    .update_announcements_view(self.announcements.view());
            }
            SettingsCommand::OpenCnbReleases => {
                let _ = open_path("https://cnb.cool/won114514/Glide-Dock/-/releases");
            }
            SettingsCommand::OpenGithubReleases => {
                let _ = open_path("https://github.com/won114514/Glide-Dock/releases");
            }
            SettingsCommand::OpenGithubIssues => {
                let _ = open_path("https://github.com/won114514/Glide-Dock/issues");
            }
            SettingsCommand::OpenMicrosoftStore => {
                let _ = open_path("ms-windows-store://pdp/?PFN=won114514.Glide-Dock_myk48m89yn5ta");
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
            SettingsCommand::UiClosed => {
                self.settings.clear_session();
                self.invalidate_static_diagnostics();
                self.copy_report = false;
                self.diagnostics_cache = Default::default();
                self.working_set_buf = Vec::new();
                if self.hotkeys_suspended {
                    self.hotkeys_suspended = false;
                    self.sync_hotkeys(false);
                }
                if !self.frames.active() {
                    self.arm_idle_trim_timers();
                }
            }
        }
    }

    /// Writes an export file the user already picked in the settings process.
    fn export_config(&mut self, path: &str, scope: ConfigExportKind) {
        let destination = Path::new(path);
        match dock_storage::export_config(
            &self.config,
            scope,
            env!("CARGO_PKG_VERSION"),
            destination,
        ) {
            Ok(()) => self.notify_settings(
                format!("已导出{}到 {}", scope_label(scope), destination.display()),
                true,
            ),
            Err(error) => {
                let msg = format!("导出失败：{error}");
                self.set_error(msg.clone());
                self.notify_settings(msg, false);
            }
        }
    }

    /// Replaces the configuration from a user-picked export file.
    fn import_config(&mut self, path: &str) {
        // Validate the import file before flushing or rotating backup slots so
        // rejected files leave the existing backups and config untouched.
        let imported = match dock_storage::read_import(Path::new(path)) {
            Ok(imported) => imported.with_local_preferences(&self.config),
            Err(error) => {
                let msg = format!("导入失败：{error}");
                self.set_error(msg.clone());
                self.notify_settings(msg, false);
                return;
            }
        };
        let kind = imported.kind;
        let (candidate, effect) = match kind {
            ConfigExportKind::Full => (imported.config, None),
            ConfigExportKind::Settings => {
                let Some(values) = imported.values else {
                    return;
                };
                let mut candidate = self.config.clone();
                let mut effect =
                    apply_values(&mut candidate, values, self.metrics, self.monitor.dpi_scale);
                effect.save = false;
                (candidate, Some(effect))
            }
        };
        // Do not change live settings until the replacement is safely on disk.
        let had_pending_edit = self.config_writer.discard_pending_and_wait();
        if let Err(error) = self.store.commit_import(&self.config, &candidate) {
            let msg = format!("无法保存或备份配置，已取消导入：{error}");
            self.set_error(msg.clone());
            self.notify_settings(msg, false);
            if had_pending_edit {
                self.mark_dirty();
            }
            return;
        }
        self.kill_timer(super::TIMER_SAVE);
        self.save_timer = false;
        if let Some(effect) = effect {
            self.config = candidate;
            self.apply_config_effect(&effect);
        } else {
            self.apply_loaded_outcome(LoadOutcome {
                config: candidate,
                warnings: Vec::new(),
                backup: None,
                read_only: false,
                migrated: false,
            });
        }
        let mut message = format!("已导入{}", scope_label(kind));
        let unresolved = self.state.unresolved.len();
        if unresolved > 0 {
            message.push_str(&format!("；{unresolved} 个条目在本机不存在，已标记为失效"));
        }
        let diagnostics_view = self.settings_diagnostics_view();
        self.settings.update(SettingsUpdate {
            values: Some(SettingsValues::from_config(&self.config)),
            diagnostics_view: Some(diagnostics_view),
            error: Some(message),
            tone: Some("success".to_string()),
            ..Default::default()
        });
    }

    /// Pushes a transient message to the settings window only.
    ///
    /// Success must not raise the Dock's red error bubble.
    fn notify_settings(&mut self, message: String, success: bool) {
        self.settings.update(SettingsUpdate {
            error: Some(message),
            tone: Some(if success { "success" } else { "error" }.to_string()),
            ..Default::default()
        });
    }

    fn apply_config_effect(&mut self, effect: &SettingsEffect) {
        if !effect.changed && !effect.relayout && !effect.sync_hotkeys && !effect.save {
            return;
        }
        if effect.release_drag {
            self.cancel_drag(true);
        }
        if effect.reset_manual_hidden {
            self.manual_hidden = false;
        }
        if effect.changed {
            if effect.motion_changed {
                self.apply_motion_config();
            }
            if effect.theme_changed {
                self.theme = resolve_theme(self.config.appearance.theme);
            }
            if effect.theme_changed || effect.refresh_glass {
                self.palette = palette_for(&self.config, self.theme);
            }
            if effect.radius_changed && !effect.relayout {
                let (metrics, _) = self.fitted_metrics(self.monitor);
                self.metrics.radius = metrics.radius;
                self.geometry.radius = metrics.radius;
            }
            if effect.refresh_glass {
                if self.config.appearance.background_style
                    != dock_core::models::BackgroundStyle::LiquidGlass
                {
                    self.reset_glint();
                }
                self.refresh_glass_state();
            }
            if effect.update_glass {
                self.update_native_glass();
            }
            if effect.update_glass
                || effect.refresh_glass
                || effect.liquid_window_refraction_changed
                || effect.precision_changed
            {
                self.sync_live_refraction();
            }
            if effect.refresh_fullscreen {
                self.refresh_fullscreen_state();
            }
            if effect.layer_style_changed {
                self.sync_window_activatable();
            }
            if effect.layer_changed {
                self.apply_dock_layer_with_force(true);
            }
            if effect.sync_hotkeys {
                self.sync_hotkeys(true);
            }
            if effect.auto_hide_changed {
                self.sync_auto_hide_state();
                self.sync_edge_poll_timer();
            }
            self.sync_dock_font();
            if effect.icons_changed {
                self.ensure_icon_packs_loaded();
                self.reload_all_icons();
                self.sync_settings_icons_if_open();
            }
        } else if effect.sync_hotkeys {
            self.sync_hotkeys(true);
        }
        if effect.relayout {
            self.relayout_window(self.window_visible);
        }
        self.animate();
        if effect.save {
            self.mark_dirty();
        }
    }

    fn set_startup(&mut self, enabled: bool, mode: StartupMode) {
        let directory = self.store.path().parent().unwrap_or_else(|| Path::new("."));
        let result = if enabled {
            std::env::current_exe().and_then(|exe| startup::enable(mode, &exe, directory))
        } else {
            startup::disable().map(|()| None)
        };
        let state = startup::query(directory);
        let (error, enabled, mode) = startup_outcome(result, state, mode);
        self.invalidate_static_diagnostics();
        let diagnostics_view = self.settings_diagnostics_view();
        let message = error.clone().unwrap_or_else(|| {
            if enabled {
                "开机自启动已开启".to_string()
            } else {
                "开机自启动已关闭".to_string()
            }
        });
        self.settings.update(SettingsUpdate {
            error: Some(message),
            tone: Some(if error.is_some() { "error" } else { "success" }.to_string()),
            startup: Some((enabled, startup_choice(mode))),
            diagnostics_view: Some(diagnostics_view),
            ..Default::default()
        });
    }

    fn set_startup_mode(&mut self, mode: StartupMode) {
        let directory = self.store.path().parent().unwrap_or_else(|| Path::new("."));
        let result = startup::set_preferred_mode(mode, directory);
        let error = result
            .err()
            .map(|err| format!("启动方式偏好无法保存：{err}"));
        // Report the real registration state; the mode preference alone must
        // not make the switch look disabled.
        let enabled = startup::query(directory).is_ok_and(|state| state.enabled);
        self.invalidate_static_diagnostics();
        let diagnostics_view = self.settings_diagnostics_view();
        let message = error.clone().unwrap_or_else(|| {
            format!(
                "启动方式已切换为{}",
                match mode {
                    StartupMode::Task => "计划任务",
                    StartupMode::Run => "注册表",
                }
            )
        });
        self.settings.update(SettingsUpdate {
            error: Some(message),
            tone: Some(if error.is_some() { "error" } else { "success" }.to_string()),
            startup: Some((enabled, startup_choice(mode))),
            diagnostics_view: Some(diagnostics_view),
            ..Default::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use dock_core::models::{Appearance, BackgroundStyle, Behavior, DockItem, MonitorConfig};
    use dock_core::settings_ipc::ReleaseRouteMode;

    use super::*;

    fn metrics_of(config: &DockConfig, dpi_scale: f32) -> Metrics {
        Metrics::new(
            &config.appearance,
            &config.behavior,
            &config.motion,
            dpi_scale,
        )
    }

    #[test]
    fn apply_values_writes_the_normalized_sections_only() {
        let mut config = DockConfig::default();
        config
            .items
            .push(DockItem::application(1, "A", "C:\\Apps\\a.exe"));
        let items = config.items.clone();
        let version = config.version;

        let mut requested = SettingsValues::from_config(&config);
        requested.appearance.icon_size = 9_000.0;
        let mut expected = requested.clone();
        expected.normalize();
        assert!(
            expected.appearance.icon_size < 9_000.0,
            "the request must be out of range for this to prove anything"
        );

        let effect = apply_values(
            &mut config,
            requested,
            metrics_of(&DockConfig::default(), 1.0),
            1.0,
        );
        assert_eq!(config.appearance, expected.appearance);
        assert_eq!(config.behavior, expected.behavior);
        assert_eq!(config.motion, expected.motion);
        assert_eq!(config.monitor, expected.monitor);
        assert_eq!(config.items, items, "a settings write owns no items");
        assert_eq!(config.version, version);
        assert!(effect.relayout);
    }

    #[test]
    fn settings_import_keeps_the_dock_list() {
        let mut config = DockConfig::default();
        config
            .items
            .push(DockItem::application(1, "A", "C:\\Apps\\a.exe"));
        config
            .items
            .push(DockItem::application(2, "B", "C:\\Apps\\b.exe"));
        let items = config.items.clone();
        let next_id = config.next_item_id;
        let previous_metrics = metrics_of(&config, 1.0);

        let mut imported = SettingsValues::default();
        imported.appearance.icon_size = 72.0;
        imported.appearance.background_style = BackgroundStyle::LiquidLite;
        imported.appearance.render_mode = dock_core::models::RenderMode::Cpu;
        imported.behavior.auto_hide = true;
        // Settings-only import deliberately replaces shared preferences as well.
        let effect = apply_values(&mut config, imported, previous_metrics, 1.0);

        assert_eq!(
            config.items, items,
            "a settings import must not touch the dock"
        );
        assert_eq!(config.next_item_id, next_id);
        assert_eq!(config.appearance.icon_size, 72.0);
        assert_eq!(
            config.appearance.background_style,
            BackgroundStyle::LiquidLite
        );
        assert_eq!(
            config.appearance.render_mode,
            dock_core::models::RenderMode::Cpu
        );
        assert!(config.behavior.auto_hide);
        assert!(effect.save);
    }

    #[test]
    fn full_snapshot_replaces_older_tray_updates_but_not_newer_ones() {
        let mut update = SettingsUpdate::default();
        let tray = SettingsUpdate {
            tray_appearance: Some(TrayAppearance::from(&Appearance {
                background_style: BackgroundStyle::Aurora,
                ..Default::default()
            })),
            ..Default::default()
        };
        merge_settings_update(&mut update, tray.clone());
        merge_settings_update(
            &mut update,
            SettingsUpdate {
                values: Some(SettingsValues::default()),
                ..Default::default()
            },
        );
        assert!(update.tray_appearance.is_none());
        merge_settings_update(&mut update, tray.clone());
        assert_eq!(update.tray_appearance, tray.tray_appearance);
        assert!(update.values.is_some());
    }

    #[test]
    fn queued_slider_does_not_revert_tray_selections() {
        use dock_core::models::{DockLayer, RenderMode};
        use dock_core::settings_ipc::AppearanceEdit;
        use dock_core::theme::ThemeMode;
        let mut config = DockConfig::default();
        let metrics = metrics_of(&config, 1.0);
        let mut queued = SettingsValues::from_config(&config);
        queued.appearance.spacing = 25.0;
        config.appearance.theme = ThemeMode::Dark;
        config.appearance.background_style = BackgroundStyle::ModernGlass;
        config.appearance.render_mode = RenderMode::Gpu;
        config.appearance.layer = DockLayer::Topmost;
        let effect = apply_settings_command(
            &mut config,
            &SettingsCommand::Apply(Box::new(queued)),
            metrics,
            1.0,
        );
        assert!(effect.relayout && effect.save);
        assert!(!effect.refresh_glass);
        assert_eq!(config.appearance.spacing, 25.0);
        assert_eq!(config.appearance.theme, ThemeMode::Dark);
        assert_eq!(
            config.appearance.background_style,
            BackgroundStyle::ModernGlass
        );
        assert_eq!(config.appearance.render_mode, RenderMode::Gpu);
        assert_eq!(config.appearance.layer, DockLayer::Topmost);
        for edit in [
            AppearanceEdit::RenderMode(RenderMode::Auto),
            AppearanceEdit::Material(BackgroundStyle::Aurora),
        ] {
            let cmd = SettingsCommand::SetAppearance(edit);
            assert!(blocked_in_read_only(&cmd));
            let wire = serde_json::to_vec(&cmd).unwrap();
            let decoded = serde_json::from_slice(&wire).unwrap();
            let metrics = metrics_of(&config, 1.0);
            let effect = apply_settings_command(&mut config, &decoded, metrics, 1.0);
            assert!(effect.save && effect.changed && effect.refresh_glass && effect.update_glass);
            assert!(!effect.relayout);
        }
        assert_eq!(config.appearance.render_mode, RenderMode::Auto);
        assert_eq!(config.appearance.background_style, BackgroundStyle::Aurora);
        assert_eq!(config.appearance.spacing, 25.0);
        assert_eq!(config.appearance.layer, DockLayer::Topmost);
    }

    #[test]
    fn read_only_blocks_import_but_not_export() {
        assert!(blocked_in_read_only(&SettingsCommand::ImportConfig {
            path: "x.json".into(),
        }));
        assert!(blocked_in_read_only(&SettingsCommand::ApplyIconPack(
            "demo".into()
        )));
        assert!(blocked_in_read_only(&SettingsCommand::ImportIconPackZip(
            "demo.zip".into()
        )));
        assert!(blocked_in_read_only(&SettingsCommand::ResetAllCustomIcons));
        assert!(blocked_in_read_only(&SettingsCommand::Reset));
        assert!(blocked_in_read_only(
            &SettingsCommand::Apply(Box::default())
        ));
        for scope in [ConfigExportKind::Full, ConfigExportKind::Settings] {
            assert!(
                !blocked_in_read_only(&SettingsCommand::ExportConfig {
                    path: "x.json".into(),
                    scope,
                }),
                "a read-only config must still be exportable"
            );
        }
        assert!(!blocked_in_read_only(&SettingsCommand::Reload));
    }

    #[test]
    fn live_radius_tracks_fitted_geometry_and_glass_without_moving_the_window() {
        crate::app::with_test_dock(500, |app| {
            let origin = app.window_origin;
            for radius in [0.0, 32.0] {
                let mut values = SettingsValues::from_config(&app.config);
                values.appearance.corner_radius = radius;
                let effect =
                    apply_values(&mut app.config, values, app.metrics, app.monitor.dpi_scale);
                app.apply_config_effect(&effect);
                let expected = app.fitted_metrics(app.monitor).0.radius;
                assert_eq!(app.geometry.radius, expected);
                assert_eq!(app.glass_spec().radius, expected);
                assert_eq!(app.window_origin, origin);
            }
        });
    }

    #[test]
    fn toggling_launch_or_indicator_alone_updates_motion_tuning() {
        let config = DockConfig::default();
        let before = metrics_of(&config, 1.0);
        for launch in [true, false] {
            let mut values = SettingsValues::from_config(&config);
            if launch {
                values.behavior.launch_animation = !values.behavior.launch_animation;
            } else {
                values.behavior.show_running_indicator = !values.behavior.show_running_indicator;
            }
            let effect = apply_values(&mut config.clone(), values, before, 1.0);
            assert!(effect.motion_changed && !effect.relayout);
        }
    }

    #[test]
    fn live_launch_toggle_applies_before_the_next_launch() {
        crate::app::with_test_dock(1, |app| {
            let mut values = SettingsValues::from_config(&app.config);
            values.behavior.launch_animation = false;
            let effect = apply_values(&mut app.config, values, app.metrics, app.monitor.dpi_scale);
            app.apply_config_effect(&effect);
            app.motion.begin_launch(0.0, 1, false);
            let frame = app.motion.update(
                0.09,
                0.01,
                &app.config.items,
                &app.geometry,
                &app.metrics,
                &app.state.running,
            );
            assert_eq!(frame.icons[0].scale, 1.0);
            assert_eq!(frame.icons[0].offset_y, 0.0);
            assert!(frame.icons[0].waiting_opacity.is_some());
        });
    }

    #[test]
    fn effects_separate_glass_layout_and_drag() {
        let config = DockConfig::default();
        let before = metrics_of(&config, 1.0);

        // Metrics ignore the background style, so only the glass state is redone.
        let mut styled = SettingsValues::from_config(&config);
        styled.appearance.background_style = BackgroundStyle::Crystal;
        let effect = apply_values(&mut config.clone(), styled, before, 1.0);
        assert!(effect.changed);
        assert!(effect.refresh_glass);
        assert!(!effect.icons_changed);
        assert!(!effect.relayout);
        assert!(!effect.release_drag);
        assert!(!effect.sync_hotkeys);
        assert!(effect.save);

        // Changing icon_pack reloads icons without triggering layout or glass work.
        let mut packed = SettingsValues::from_config(&config);
        packed.appearance.icon_pack = "macos".into();
        let effect = apply_values(&mut config.clone(), packed, before, 1.0);
        assert!(effect.changed);
        assert!(effect.icons_changed);
        assert!(!effect.relayout);
        assert!(!effect.refresh_glass);
        assert!(effect.save);

        // Re-applying unchanged values skips relayout, hotkey sync, and saving.
        let same = SettingsValues::from_config(&config);
        let effect = apply_values(&mut config.clone(), same, before, 1.0);
        assert_eq!(effect, SettingsEffect::default());

        // Shrunk display metrics (fit_to_width) must not trigger spurious relayout
        // when only non-layout settings change at the same DPI.
        let mut shrunk = before;
        shrunk.icon *= 0.75;
        let mut tinted = SettingsValues::from_config(&config);
        tinted.appearance.opacity = 0.55;
        let effect = apply_values(&mut config.clone(), tinted, shrunk, 1.0);
        assert!(effect.changed);
        assert!(effect.save);
        assert!(!effect.relayout);
        assert!(!effect.sync_hotkeys);

        let mut locked = SettingsValues::from_config(&config);
        locked.behavior.locked = true;
        let mut cfg_locked = config;
        let effect = apply_values(&mut cfg_locked, locked, before, 1.0);
        assert!(effect.release_drag);
        assert!(!effect.sync_hotkeys);
    }

    #[test]
    fn relayout_follows_metrics_offset_and_scaling() {
        let config = DockConfig::default();
        let before = metrics_of(&config, 1.0);

        let mut moved = SettingsValues::from_config(&config);
        moved.monitor.offset = config.monitor.offset + 40.0;
        let effect = apply_values(&mut config.clone(), moved, before, 1.0);
        assert!(
            effect.relayout,
            "metrics alone would not notice a moved dock"
        );
        assert!(effect.save);
        assert!(!effect.sync_hotkeys);

        let mut rounded = SettingsValues::from_config(&config);
        rounded.appearance.corner_radius = config.appearance.corner_radius + 4.0;
        let effect = apply_values(&mut config.clone(), rounded, before, 1.0);
        assert!(effect.update_glass);
        assert!(!effect.relayout, "corner radius must not relayout the dock");
        assert!(effect.save);

        // Same values, different DPI: the geometry changes under the dock,
        // without re-saving or re-registering hotkeys.
        let unchanged = SettingsValues::from_config(&config);
        let mut cfg_dpi = config;
        let effect = apply_values(&mut cfg_dpi, unchanged, before, 2.0);
        assert!(effect.relayout);
        assert!(!effect.save);
        assert!(!effect.sync_hotkeys);
    }

    #[test]
    fn reset_restores_defaults_and_keeps_the_dock_list() {
        let mut config = DockConfig::default();
        config.appearance.icon_size = 96.0;
        config.behavior.locked = true;
        config
            .items
            .push(DockItem::application(7, "A", "C:\\Apps\\a.exe"));

        let before = metrics_of(&config, 1.0);
        apply_values(&mut config, SettingsValues::default(), before, 1.0);
        assert_eq!(config.appearance, Appearance::default());
        assert_eq!(config.behavior, Behavior::default());
        assert_eq!(config.motion, dock_core::models::MotionConfig::default());
        assert_eq!(config.monitor, MonitorConfig::default());
        assert_eq!(config.items.len(), 1, "reset must keep the user's items");
    }

    #[test]
    fn only_update_commands_refresh_the_update_panel() {
        for command in [
            SettingsCommand::CheckForUpdates,
            SettingsCommand::CheckForUpdatesIfNeeded,
            SettingsCommand::DownloadUpdate,
            SettingsCommand::CancelUpdateDownload,
            SettingsCommand::SetUpdateConfig {
                check_on_startup: true,
                check_interval_hours: 24,
                notify_popup: true,
                route_mode: ReleaseRouteMode::Smart,
            },
            SettingsCommand::InstallUpdate,
        ] {
            assert!(touches_updates(&command), "{command:?}");
        }
        for command in [
            SettingsCommand::Apply(Box::default()),
            SettingsCommand::Reset,
            SettingsCommand::RefreshDiagnostics,
            SettingsCommand::QuitDock,
        ] {
            assert!(!touches_updates(&command), "{command:?}");
        }
    }

    #[test]
    fn command_dispatch_mutates_config_only_for_apply_and_reset() {
        let mut config = DockConfig::default();
        config.appearance.icon_size = 96.0;
        let before = metrics_of(&config, 1.0);

        let mut values = SettingsValues::default();
        values.appearance.icon_size = 48.0;
        let effect = apply_settings_command(
            &mut config,
            &SettingsCommand::Apply(Box::new(values)),
            before,
            1.0,
        );
        assert_eq!(config.appearance.icon_size, 48.0);
        assert!(effect.save, "an apply must persist");
        assert!(
            !effect.sync_hotkeys,
            "unchanged hotkey must not re-register"
        );
        assert!(effect.relayout, "icon size moves the metrics");
        assert!(!effect.push_values, "apply must not echo values back");

        let mut rekey = SettingsValues::from_config(&config);
        rekey.behavior.toggle_hotkey.enabled = !rekey.behavior.toggle_hotkey.enabled;
        let current_metrics = metrics_of(&config, 1.0);
        let effect = apply_settings_command(
            &mut config,
            &SettingsCommand::Apply(Box::new(rekey)),
            current_metrics,
            1.0,
        );
        assert!(effect.save);
        assert!(effect.sync_hotkeys, "changed hotkey must re-register");
        assert!(!effect.relayout);

        let effect = apply_settings_command(&mut config, &SettingsCommand::Reset, before, 1.0);
        assert_eq!(config.appearance, Appearance::default());
        assert!(effect.save);
        assert!(effect.sync_hotkeys);
        assert!(effect.push_values, "reset must show the restored defaults");
        assert!(effect.push_diagnostics);
    }

    #[test]
    fn platform_commands_leave_the_configuration_untouched() {
        let mut config = DockConfig::default();
        config.appearance.icon_size = 96.0;
        let snapshot = config.clone();
        let before = metrics_of(&config, 1.0);
        for command in [
            SettingsCommand::SetStartup {
                enabled: true,
                mode: StartupChoice::Task,
            },
            SettingsCommand::SetStartupMode(StartupChoice::Run),
            SettingsCommand::SetUpdateConfig {
                check_on_startup: false,
                check_interval_hours: 7,
                notify_popup: false,
                route_mode: ReleaseRouteMode::Cnb,
            },
            SettingsCommand::CheckForUpdates,
            SettingsCommand::SuspendHotkeys(true),
            SettingsCommand::QuitDock,
        ] {
            let effect = apply_settings_command(&mut config, &command, before, 1.0);
            assert_eq!(effect, SettingsEffect::default(), "{command:?}");
            assert_eq!(config, snapshot, "{command:?} must not write config");
        }
    }

    fn startup_state(enabled: bool, preferred: StartupMode) -> StartupState {
        StartupState {
            enabled,
            preferred,
            executable: None,
        }
    }

    #[test]
    fn startup_row_reports_the_queried_state_not_the_request() {
        let (error, enabled, mode) = startup_outcome(
            Ok(None),
            Ok(startup_state(false, StartupMode::Run)),
            StartupMode::Task,
        );
        assert!(error.is_none());
        assert!(
            !enabled,
            "a registration that did not take must not look enabled"
        );
        assert_eq!(mode, StartupMode::Run);
    }

    #[test]
    fn startup_failure_reports_the_error_and_keeps_the_real_state() {
        let (error, enabled, mode) = startup_outcome(
            Err(std::io::Error::other("拒绝访问")),
            Ok(startup_state(true, StartupMode::Run)),
            StartupMode::Task,
        );
        assert!(error.is_some_and(|msg| msg.contains("拒绝访问")));
        assert!(enabled);
        assert_eq!(mode, StartupMode::Run);
    }

    #[test]
    fn startup_warning_survives_a_successful_registration() {
        let (error, enabled, mode) = startup_outcome(
            Ok(Some("已回退到 Run 注册".into())),
            Ok(startup_state(true, StartupMode::Run)),
            StartupMode::Task,
        );
        assert_eq!(error.as_deref(), Some("已回退到 Run 注册"));
        assert!(enabled);
        assert_eq!(mode, StartupMode::Run);
    }

    #[test]
    fn settings_host_omits_and_dedups_font_catalog_and_clears_session() {
        let entry = FontCatalogEntry {
            id: "test-font".into(),
            name: "Test Font".into(),
            family: "Test Font".into(),
            language: dock_core::FontLanguage::Both,
            dir: "test-font".into(),
            files: Vec::new(),
            license: String::new(),
            bundled: false,
            archive: String::new(),
            archive_bytes: 0,
            sha256: String::new(),
            total_bytes: 0,
            installed: true,
            local: false,
        };
        let catalog = vec![entry];
        assert!(bootstrap_fonts(UiLaunchMode::Update, true, &catalog).is_empty());
        assert!(
            bootstrap_fonts(
                UiLaunchMode::Notice(NoticeKind::ElevatedWarning),
                true,
                &catalog
            )
            .is_empty()
        );
        assert!(bootstrap_fonts(UiLaunchMode::Settings, false, &catalog).is_empty());
        assert_eq!(
            bootstrap_fonts(UiLaunchMode::Settings, true, &catalog).len(),
            1
        );

        let update_snapshot = UpdateSnapshot::default();
        let announcements_view = SettingsAnnouncementsView::default();
        let font_manage = SettingsFontManageView::default();
        let icon_manage = SettingsIconManageView::default();
        let diagnostics_view = SettingsDiagnosticsView::default();
        let hotkey_status = HotkeyStatusView::default();
        let ctx = SettingsUiContext {
            owner: HWND::default(),
            values: SettingsValues::default(),
            config_path: Path::new("config.json"),
            update_snapshot: &update_snapshot,
            announcements_view: &announcements_view,
            popup_announcement: None,
            font_catalog: &catalog,
            font_catalog_loaded: true,
            font_catalog_version: 2,
            font_manage: &font_manage,
            icon_packs: &[],
            dock_item_icons: &[],
            icon_manage: &icon_manage,
            diagnostics_view: &diagnostics_view,
            startup: None,
            toggle_hotkey_status: &hotkey_status,
        };
        let mut host = SettingsHost {
            session_token: "secret-token".into(),
            ..Default::default()
        };
        host.pending_events.push(DockToUiEvent::CloseUi);
        assert!(host.prepare_open_fonts(&ctx).is_some());
        host.mark_font_catalog_sent(2);
        assert!(!host.needs_font_catalog(2));
        assert!(host.prepare_open_fonts(&ctx).is_none());
        assert!(host.needs_font_catalog(3));

        host.clear_session();
        assert_eq!(host.pending_events.capacity(), 0);
        assert!(host.session_token.is_empty());
        assert!(host.needs_font_catalog(2));
    }

    #[test]
    fn icon_pack_view_ignores_stale_manual_pack_file_references() {
        crate::app::with_test_dock(2, |app| {
            let mut manifest = dock_core::icon_packs::IconPackManifest {
                id: "demo".into(),
                name: "Demo".into(),
                ..Default::default()
            };
            manifest.normalize().expect("manifest");
            let index = dock_core::icon_packs::IconPackIndex::build(
                manifest,
                vec!["apps/existing.png".into()],
            );
            app.icon_packs = vec![dock_platform_windows::InstalledIconPack {
                root_dir: PathBuf::from("demo"),
                index,
                preview_paths: Vec::new(),
            }];
            app.icon_packs_loaded = true;
            app.config.items[0].custom_icon = Some("pack/demo/apps/existing.png".into());
            app.config.items[1].custom_icon = Some("pack/demo/apps/deleted.png".into());

            let views = app.build_icon_pack_views();
            assert_eq!(views.len(), 1);
            assert_eq!(views[0].total_matchable, 2);
            assert_eq!(
                views[0].matched_count, 1,
                "deleted pack file reference must not inflate matched_count"
            );
        });
    }

    #[test]
    fn startup_query_failure_falls_back_to_the_requested_mode() {
        let (error, enabled, mode) = startup_outcome(
            Ok(None),
            Err(std::io::Error::other("注册表不可读")),
            StartupMode::Task,
        );
        assert!(
            error.is_none(),
            "an unreadable query is not a failed registration"
        );
        assert!(!enabled);
        assert_eq!(mode, StartupMode::Task);
    }

    #[test]
    fn toggling_liquid_window_refraction_saves_and_updates_without_relayout() {
        let mut config = DockConfig::default();
        config.appearance.background_style = BackgroundStyle::LiquidGlass;
        config.appearance.liquid_window_refraction = false;
        let previous_metrics = metrics_of(&config, 1.0);
        let mut values = SettingsValues::from_config(&config);
        values.appearance.liquid_window_refraction = true;

        let effect = apply_values(&mut config, values, previous_metrics, 1.0);
        assert!(effect.changed);
        assert!(effect.save);
        assert!(effect.liquid_window_refraction_changed);
        assert!(!effect.relayout);
        assert!(config.appearance.liquid_window_refraction);

        let mut values = SettingsValues::from_config(&config);
        values.appearance.precise_liquid_refraction = true;
        let effect = apply_values(&mut config, values, previous_metrics, 1.0);
        assert!(effect.changed && effect.save && effect.precision_changed);
        assert!(!effect.liquid_window_refraction_changed);
        assert!(!effect.relayout && !effect.refresh_glass);
        assert!(config.appearance.precise_liquid_refraction);
    }
}
