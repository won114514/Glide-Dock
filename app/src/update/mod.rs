//! Background release checks and verified installer downloads.

mod provider;
mod storage;
#[cfg(feature = "store")]
mod store;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dock_core::{LockRecover, ReleaseRouteMode};
use dock_platform_windows::http::{file_sha256_hex as file_sha256, sha256_matches};
#[cfg(test)]
use dock_platform_windows::release::APP_RELEASE_REPO;
use dock_platform_windows::release::ReleaseSource;
use semver::Version;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::WM_APP_SETTINGS_COMMAND;

use provider::{
    ReleaseCandidate, UpdateDownloadError, add_origin_fallback, available_candidates,
    candidates_for_latest, candidates_from_snapshot_metadata, check_latest_releases,
    clean_release_notes, download_verified_resumable, order_candidates_by_route,
};
pub(super) use storage::UpdateSnapshot;
use storage::{
    cleanup_cached_installer, format_last_checked, has_partial_download, load_snapshot,
    normalize_interval_hours, reconcile_loaded_snapshot, registered_running_install, save_snapshot,
    should_check_for_interval, state_path, unix_now, verified_cached_setup,
};

const UI_AUTO_CHECK_COOLDOWN_SECS: u64 = 60;

enum WorkerCommand {
    /// About page explicit "Check for updates" button: check-only, open UpdateWindow if available.
    CheckManual,
    /// About page passive refresh: check-only, never auto-downloads or pops up.
    CheckSilent,
    /// User clicked "Download / Resume / Retry" in UpdateWindow.
    DownloadUpdate,
    /// User clicked "Install now" in UpdateWindow.
    LaunchUpdate,
    /// Reload periodic schedule interval.
    ReloadSchedule,
}

/// A UI-safe handle to the background update worker.
#[derive(Clone)]
pub(super) struct UpdateService {
    snapshot: Arc<Mutex<UpdateSnapshot>>,
    commands: Sender<WorkerCommand>,
    cancel_flag: Arc<AtomicBool>,
    owner: isize,
}

impl UpdateService {
    pub(super) fn new(enabled: bool, owner: isize) -> Self {
        // Store builds must receive updates exclusively through the Microsoft Store.
        let managed =
            enabled && cfg!(not(feature = "store")) && registered_running_install().is_some();
        let state_path = state_path()
            .unwrap_or_else(|| std::env::temp_dir().join("Glide-Dock-update-state.json"));
        // A self-test must never reconcile, clean up or write the live update cache.
        let mut initial = enabled.then(load_snapshot).unwrap_or_default();
        if enabled && reconcile_loaded_snapshot(&mut initial, managed, env!("CARGO_PKG_VERSION")) {
            save_snapshot(&state_path, &initial);
        }
        if cfg!(feature = "store") {
            initial.status = "更新由 Microsoft Store 自动交付，也可手动检查。".into();
        }
        initial.last_check_text = format_last_checked(initial.last_checked, unix_now());
        let snapshot = Arc::new(Mutex::new(initial));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (commands, receiver) = mpsc::channel();
        if enabled && (managed || cfg!(feature = "store")) {
            let worker_snapshot = Arc::clone(&snapshot);
            let worker_cancel = Arc::clone(&cancel_flag);
            if let Err(error) = thread::Builder::new()
                .name("glide-update-worker".into())
                .spawn(move || {
                    update_worker(
                        receiver,
                        worker_snapshot,
                        state_path,
                        managed,
                        owner,
                        worker_cancel,
                    )
                })
            {
                // Updates are optional; the dock must keep running without them.
                tracing::error!(%error, "could not start the update worker");
            }
        }
        Self {
            snapshot,
            commands,
            cancel_flag,
            owner,
        }
    }

    pub(super) fn snapshot(&self) -> UpdateSnapshot {
        let mut state = self.snapshot.lock_recover().clone();
        state.last_check_text = format_last_checked(state.last_checked, unix_now());
        state
    }

    pub(super) fn check_now(&self) {
        {
            let mut state = self.snapshot.lock_recover();
            if !state.managed && cfg!(not(feature = "store")) {
                return;
            }
            if state.downloading {
                state.manual_popup_pending = true;
                drop(state);
                notify_owner(self.owner);
                return;
            }
            if state.checking {
                state.open_after_inflight_check = true;
                return;
            }
        }
        let _ = self.commands.send(WorkerCommand::CheckManual);
    }

    pub(super) fn check_if_needed(&self) {
        let should_trigger = {
            let state = self.snapshot.lock_recover();
            if (!state.managed && cfg!(not(feature = "store")))
                || state.checking
                || state.downloading
                || state.launching
                || state.ready
            {
                false
            } else {
                let now = unix_now();
                let failed_before = !state.error.is_empty()
                    || state.status.contains("失败")
                    || state.status.contains("不可用")
                    || state.cnb_status.contains("失败")
                    || state.github_status.contains("失败");
                state.last_checked == 0
                    || failed_before
                    || now < state.last_checked
                    || now - state.last_checked >= UI_AUTO_CHECK_COOLDOWN_SECS
            }
        };
        if should_trigger {
            let _ = self.commands.send(WorkerCommand::CheckSilent);
        }
    }

    pub(super) fn start_download(&self) {
        {
            let state = self.snapshot.lock_recover();
            if !state.managed || state.checking || state.downloading || state.launching {
                return;
            }
            if state.ready && verified_cached_setup(&state).is_ok() {
                return;
            }
        }
        self.cancel_flag.store(false, Ordering::Relaxed);
        let _ = self.commands.send(WorkerCommand::DownloadUpdate);
    }

    pub(super) fn cancel_download(&self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
    }

    pub(super) fn launch_update(&self) {
        let state = self.snapshot();
        if state.ready || (cfg!(feature = "store") && !state.latest_version.is_empty()) {
            let _ = self.commands.send(WorkerCommand::LaunchUpdate);
        }
    }

    pub(super) fn set_config(
        &self,
        check_on_startup: bool,
        check_interval_hours: u32,
        notify_popup: bool,
        route_mode: ReleaseRouteMode,
    ) {
        {
            let mut state = self.snapshot.lock_recover();
            apply_update_config(
                &mut state,
                check_on_startup,
                check_interval_hours,
                notify_popup,
                route_mode,
            );
            if let Some(path) = state_path() {
                save_snapshot(&path, &state);
            }
        }
        let _ = self.commands.send(WorkerCommand::ReloadSchedule);
    }

    pub(super) fn take_pending_update_popup(&self) -> Option<UpdateSnapshot> {
        let mut state = self.snapshot.lock_recover();
        if state.manual_popup_pending {
            state.manual_popup_pending = false;
            if !state.latest_version.is_empty() {
                let mut copy = state.clone();
                copy.last_check_text = format_last_checked(copy.last_checked, unix_now());
                return Some(copy);
            }
        }
        if !state.popup_pending || !state.ready || !state.notify_popup {
            state.popup_pending = false;
            return None;
        }
        state.popup_pending = false;
        if state.latest_version.is_empty() {
            return None;
        }
        state.notified_version = state.latest_version.clone();
        if let Some(path) = state_path() {
            save_snapshot(&path, &state);
        }
        let mut copy = state.clone();
        copy.last_check_text = format_last_checked(copy.last_checked, unix_now());
        Some(copy)
    }
}

/// Writes update preferences into a snapshot, leaving persistence and the worker reload
/// to the caller so the preference mapping stays testable without a service instance.
fn apply_update_config(
    state: &mut UpdateSnapshot,
    check_on_startup: bool,
    check_interval_hours: u32,
    notify_popup: bool,
    route_mode: ReleaseRouteMode,
) {
    state.check_on_startup = check_on_startup;
    state.check_interval_hours = normalize_interval_hours(check_interval_hours);
    state.notify_popup = notify_popup;
    state.route_mode = route_mode;
}

fn update_worker(
    receiver: Receiver<WorkerCommand>,
    snapshot: Arc<Mutex<UpdateSnapshot>>,
    path: std::path::PathBuf,
    managed: bool,
    owner: isize,
    cancel_flag: Arc<AtomicBool>,
) {
    let mut cached_candidates: Vec<ReleaseCandidate> = Vec::new();
    if managed {
        let (check_on_startup, last_checked, interval_hours) = {
            let state = snapshot.lock_recover();
            (
                state.check_on_startup,
                state.last_checked,
                state.check_interval_hours,
            )
        };
        if check_on_startup || should_check_for_interval(last_checked, unix_now(), interval_hours) {
            run_check_and_download(
                &snapshot,
                &path,
                owner,
                &cancel_flag,
                &mut cached_candidates,
            );
        } else {
            notify_owner(owner);
        }
    }

    loop {
        let wait_duration = {
            let hours = normalize_interval_hours(snapshot.lock_recover().check_interval_hours);
            if hours == 0 {
                Duration::from_secs(24 * 60 * 60)
            } else {
                Duration::from_secs(u64::from(hours) * 3600)
            }
        };
        match receiver.recv_timeout(wait_duration) {
            Ok(WorkerCommand::CheckManual) if managed => {
                run_check_only(&snapshot, &path, owner, true, &mut cached_candidates);
            }
            Ok(WorkerCommand::CheckSilent) if managed => {
                run_check_only(&snapshot, &path, owner, false, &mut cached_candidates);
            }
            Ok(WorkerCommand::DownloadUpdate) if managed => {
                run_download_update(
                    &snapshot,
                    &path,
                    owner,
                    &cancel_flag,
                    &mut cached_candidates,
                );
            }
            Ok(WorkerCommand::LaunchUpdate) if managed => {
                launch_cached_update(&snapshot, owner);
            }
            #[cfg(feature = "store")]
            Ok(WorkerCommand::CheckManual) => {
                store::run_check(&snapshot, owner);
            }
            #[cfg(feature = "store")]
            Ok(WorkerCommand::CheckSilent) => {
                store::run_check(&snapshot, owner);
            }
            #[cfg(feature = "store")]
            Ok(WorkerCommand::LaunchUpdate) => {
                store::request_install(&snapshot, owner);
            }
            Ok(WorkerCommand::ReloadSchedule) => {}
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) if managed => {
                let (last_checked, hours) = {
                    let state = snapshot.lock_recover();
                    (state.last_checked, state.check_interval_hours)
                };
                if should_check_for_interval(last_checked, unix_now(), hours) {
                    run_check_and_download(
                        &snapshot,
                        &path,
                        owner,
                        &cancel_flag,
                        &mut cached_candidates,
                    );
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

enum CheckOutcome {
    AlreadyReady,
    Available(Vec<ReleaseCandidate>),
    UpToDate,
    Failed,
    Busy,
}

fn check_remote_releases(
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    state_file: &Path,
    owner: isize,
) -> CheckOutcome {
    let (prev_ready, prev_tag) = {
        let mut state = snapshot.lock_recover();
        if state.checking || state.downloading || state.launching {
            return CheckOutcome::Busy;
        }
        let prev_ready = state.ready;
        let prev_tag = state.release_tag.clone();
        state.checking = true;
        state.error.clear();
        state.status = "正在同时检查 CNB 与 GitHub…".into();
        (prev_ready, prev_tag)
    };
    notify_owner(owner);

    let (cnb, github) = check_latest_releases();
    let mut source_status = [String::new(), String::new()];
    for (source, result) in [(ReleaseSource::Cnb, &cnb), (ReleaseSource::Github, &github)] {
        let message = match result {
            Ok(Some(candidate)) => {
                format!(
                    "{}：v{} 可用（{} ms）",
                    candidate.source.label(),
                    candidate.version,
                    candidate.elapsed.as_millis().max(1)
                )
            }
            Ok(None) => format!("{}：未发现稳定版本", source.label()),
            Err((_, error)) => format!("{}：检查失败（{error}）", source.label()),
        };
        source_status[source_index(source)] = message;
    }

    let both_sources_failed = cnb.is_err() && github.is_err();
    let candidates = available_candidates(cnb, github);
    let Ok(current) = Version::parse(env!("CARGO_PKG_VERSION")) else {
        tracing::error!("the package version is not valid semver; skipping update check");
        snapshot.lock_recover().checking = false;
        notify_owner(owner);
        return CheckOutcome::Failed;
    };
    let newest = candidates
        .iter()
        .map(|candidate| candidate.version.clone())
        .max();
    let mut candidates = candidates_for_latest(candidates, &current);
    let latest = candidates
        .first()
        .map(|candidate| candidate.version.clone());

    let mut state = snapshot.lock_recover();
    state.checking = false;
    state.last_checked = unix_now();
    state.last_check_text = "刚刚".into();
    state.cnb_status = source_status[0].clone();
    state.github_status = source_status[1].clone();

    let Some(latest) = latest else {
        if both_sources_failed && prev_ready && verified_cached_setup(&state).is_ok() {
            state.status = format!(
                "网络检查失败，但本地已就绪的 v{} 仍可直接安装。",
                state.latest_version
            );
            save_snapshot(state_file, &state);
            return CheckOutcome::AlreadyReady;
        }
        if !both_sources_failed && !prev_tag.is_empty() {
            cleanup_cached_installer(&prev_tag);
        }
        state.ready = false;
        state.downloading = false;
        state.can_cancel = false;
        state.progress = 0;
        if !both_sources_failed {
            state.latest_version.clear();
            state.release_tag.clear();
            state.sha256.clear();
            state.release_notes.clear();
            state.source.clear();
            state.installer_size = 0;
            state.has_partial = false;
        }
        state.status = if newest.is_some() {
            format!("当前已是最新版本 v{current}。")
        } else if both_sources_failed {
            "两个发布源暂时都不可用，请稍后重试。".into()
        } else {
            format!("未找到可用的稳定更新版本（当前 v{current}）。")
        };
        save_snapshot(state_file, &state);
        return if both_sources_failed {
            CheckOutcome::Failed
        } else {
            CheckOutcome::UpToDate
        };
    };

    let tag = candidates[0].tag.clone();
    // Asset names are deterministic for a stable tag. Try the other release
    // origin even if its metadata endpoint is unavailable; the expected SHA-256
    // asset must still validate the downloaded installer before it is cached.
    add_origin_fallback(&mut candidates, latest.clone(), &tag);
    order_candidates_by_route(&mut candidates, state.route_mode);
    let chosen_primary = candidates[0].source;
    let chosen_latency = candidates[0].elapsed;
    let installer_size = candidates
        .iter()
        .find_map(|candidate| (candidate.installer_size > 0).then_some(candidate.installer_size))
        .unwrap_or(0);
    let raw_notes = candidates
        .iter()
        .find(|candidate| !candidate.notes.trim().is_empty())
        .map_or_else(String::new, |candidate| candidate.notes.clone());
    let cleaned_notes = clean_release_notes(&raw_notes);
    let source_label = if chosen_latency < Duration::MAX {
        format!(
            "{}（{} ms）",
            chosen_primary.label(),
            chosen_latency.as_millis().max(1)
        )
    } else {
        chosen_primary.label().into()
    };

    if prev_ready && prev_tag == tag && verified_cached_setup(&state).is_ok() {
        state.ready = true;
        state.downloading = false;
        state.can_cancel = false;
        state.progress = 100;
        state.has_partial = false;
        state.error.clear();
        if installer_size > 0 {
            state.installer_size = installer_size;
        }
        if !cleaned_notes.is_empty() {
            state.release_notes = cleaned_notes;
        }
        if state.source.is_empty() {
            state.source = source_label;
        }
        state.status = format!("v{latest} 已下载并校验完成，确认后即可安装。");
        save_snapshot(state_file, &state);
        return CheckOutcome::AlreadyReady;
    }

    if !prev_tag.is_empty() && prev_tag != tag {
        cleanup_cached_installer(&prev_tag);
    }

    state.ready = false;
    state.downloading = false;
    state.can_cancel = false;
    state.progress = 0;
    state.sha256.clear();
    state.error.clear();
    state.latest_version = latest.to_string();
    state.release_tag = tag.clone();
    state.release_notes = cleaned_notes;
    state.installer_size = installer_size;
    state.source = source_label;
    state.has_partial = has_partial_download(&tag);
    state.status = if state.has_partial {
        format!("发现新版本 v{latest}（已保留断点，可在更新窗口继续下载）。")
    } else {
        format!("发现新版本 v{latest}，可在更新窗口中下载安装。")
    };
    save_snapshot(state_file, &state);
    CheckOutcome::Available(candidates)
}

fn run_check_only(
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    state_file: &Path,
    owner: isize,
    manual: bool,
    cached_candidates: &mut Vec<ReleaseCandidate>,
) {
    match check_remote_releases(snapshot, state_file, owner) {
        CheckOutcome::Busy => return,
        CheckOutcome::Available(candidates) => {
            *cached_candidates = candidates;
            let mut state = snapshot.lock_recover();
            let open_after = std::mem::take(&mut state.open_after_inflight_check);
            if manual || open_after {
                state.manual_popup_pending = true;
            }
        }
        CheckOutcome::AlreadyReady => {
            let mut state = snapshot.lock_recover();
            let open_after = std::mem::take(&mut state.open_after_inflight_check);
            if manual || open_after {
                state.manual_popup_pending = true;
            }
        }
        CheckOutcome::UpToDate | CheckOutcome::Failed => {
            snapshot.lock_recover().open_after_inflight_check = false;
        }
    }
    notify_owner(owner);
}

fn run_check_and_download(
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    state_file: &Path,
    owner: isize,
    cancel_flag: &Arc<AtomicBool>,
    cached_candidates: &mut Vec<ReleaseCandidate>,
) {
    match check_remote_releases(snapshot, state_file, owner) {
        CheckOutcome::Busy => {}
        CheckOutcome::AlreadyReady => {
            let mut state = snapshot.lock_recover();
            let open_after = std::mem::take(&mut state.open_after_inflight_check);
            if open_after {
                state.manual_popup_pending = true;
            } else if state.notify_popup
                && !state.latest_version.is_empty()
                && state.notified_version != state.latest_version
            {
                state.popup_pending = true;
            }
            drop(state);
            notify_owner(owner);
        }
        CheckOutcome::Available(candidates) => {
            {
                let mut state = snapshot.lock_recover();
                if std::mem::take(&mut state.open_after_inflight_check) {
                    state.manual_popup_pending = true;
                }
            }
            *cached_candidates = candidates.clone();
            download_candidates(&candidates, snapshot, state_file, owner, cancel_flag, true);
        }
        CheckOutcome::UpToDate | CheckOutcome::Failed => {
            snapshot.lock_recover().open_after_inflight_check = false;
            notify_owner(owner);
        }
    }
}

fn run_download_update(
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    state_file: &Path,
    owner: isize,
    cancel_flag: &Arc<AtomicBool>,
    cached_candidates: &mut Vec<ReleaseCandidate>,
) {
    let (latest_str, tag, installer_size, route_mode) = {
        let state = snapshot.lock_recover();
        if state.checking || state.downloading || state.launching {
            return;
        }
        if state.ready && verified_cached_setup(&state).is_ok() {
            drop(state);
            notify_owner(owner);
            return;
        }
        (
            state.latest_version.clone(),
            state.release_tag.clone(),
            state.installer_size,
            state.route_mode,
        )
    };

    let candidates = if !tag.is_empty()
        && let Ok(version) = Version::parse(&latest_str)
    {
        if cached_candidates
            .first()
            .is_some_and(|candidate| candidate.tag == tag)
        {
            let mut list = cached_candidates.clone();
            order_candidates_by_route(&mut list, route_mode);
            list
        } else {
            candidates_from_snapshot_metadata(version, &tag, installer_size, route_mode)
        }
    } else {
        match check_remote_releases(snapshot, state_file, owner) {
            CheckOutcome::Available(candidates) => {
                *cached_candidates = candidates.clone();
                candidates
            }
            _ => {
                notify_owner(owner);
                return;
            }
        }
    };

    download_candidates(&candidates, snapshot, state_file, owner, cancel_flag, false);
}

fn download_candidates(
    candidates: &[ReleaseCandidate],
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    state_file: &Path,
    owner: isize,
    cancel_flag: &Arc<AtomicBool>,
    is_background_auto: bool,
) {
    let Some(primary) = candidates.first() else {
        return;
    };
    let latest = primary.version.clone();
    let tag = primary.tag.clone();
    cancel_flag.store(false, Ordering::Relaxed);

    {
        let mut state = snapshot.lock_recover();
        state.downloading = true;
        state.can_cancel = true;
        state.ready = false;
        state.error.clear();
        state.status = format!(
            "正在优选 {} 线路下载并验证 v{latest}…",
            primary.source.label()
        );
    }
    notify_owner(owner);

    let result = download_verified_resumable(candidates, snapshot, owner, Some(cancel_flag));
    match result {
        Ok((candidate, hash)) => {
            let mut state = snapshot.lock_recover();
            state.downloading = false;
            state.can_cancel = false;
            state.ready = true;
            state.progress = 100;
            state.has_partial = false;
            state.error.clear();
            state.source = if candidate.elapsed < Duration::MAX {
                format!(
                    "{}（{} ms）",
                    candidate.source.label(),
                    candidate.elapsed.as_millis().max(1)
                )
            } else {
                candidate.source.label().into()
            };
            state.sha256 = hash;
            state.status = format!("v{latest} 已下载并校验完成，确认后即可安装。");
            set_source_status_locked(&mut state, candidate.source, "下载并校验成功");
            if is_background_auto
                && state.notify_popup
                && state.notified_version != state.latest_version
            {
                state.popup_pending = true;
            }
            save_snapshot(state_file, &state);
        }
        Err(UpdateDownloadError::Cancelled) => {
            let mut state = snapshot.lock_recover();
            state.downloading = false;
            state.can_cancel = false;
            state.ready = false;
            state.has_partial = has_partial_download(&tag);
            state.error.clear();
            state.status = if state.has_partial {
                "已取消下载（已保留断点，可随时继续）。".into()
            } else {
                "已取消下载，可随时重新开始。".into()
            };
            save_snapshot(state_file, &state);
        }
        Err(UpdateDownloadError::Failed(failures)) => {
            let mut state = snapshot.lock_recover();
            let reason = failures.join("；");
            state.downloading = false;
            state.can_cancel = false;
            state.ready = false;
            state.has_partial = has_partial_download(&tag);
            state.error = reason.clone();
            state.status =
                format!("新版 v{latest} 下载失败：{reason}。请重试或打开发布页手动下载。");
            save_snapshot(state_file, &state);
        }
    }
    notify_owner(owner);
}

fn launch_cached_update(snapshot: &Arc<Mutex<UpdateSnapshot>>, owner: isize) {
    if cfg!(feature = "store") {
        return;
    }
    let (path, expected_hash) = {
        let mut state = snapshot.lock_recover();
        if !state.ready || state.launching {
            return;
        }
        state.launching = true;
        state.error.clear();
        state.status = "正在启动已校验的更新程序…".into();
        match verified_cached_setup(&state) {
            Ok(path) => (path, state.sha256.clone()),
            Err(error) => {
                state.launching = false;
                state.ready = false;
                state.has_partial = has_partial_download(&state.release_tag);
                let msg = format!("更新文件验证失败：{error}。请重新下载更新。");
                state.error = msg.clone();
                state.status = msg;
                drop(state);
                notify_owner(owner);
                return;
            }
        }
    };
    notify_owner(owner);

    if !file_sha256(&path).is_ok_and(|hash| sha256_matches(&hash, &expected_hash)) {
        let mut state = snapshot.lock_recover();
        state.launching = false;
        state.ready = false;
        state.has_partial = has_partial_download(&state.release_tag);
        let msg = "更新文件发生变化，已阻止启动；请重新下载更新。".to_string();
        state.error = msg.clone();
        state.status = msg;
        drop(state);
        notify_owner(owner);
        return;
    }
    notify_owner(owner);
    let result = std::process::Command::new(&path)
        .arg("--auto-update")
        .current_dir(path.parent().unwrap_or_else(|| Path::new(".")))
        .spawn();
    let mut state = snapshot.lock_recover();
    state.launching = false;
    match result {
        Ok(_) => state.status = "更新程序已启动；请完成可能出现的 Windows 管理员确认。".into(),
        Err(error) => {
            let msg = format!("无法启动更新程序：{error}。请重试。");
            state.error = msg.clone();
            state.status = msg;
        }
    }
    drop(state);
    notify_owner(owner);
}

pub(super) fn notify_owner(owner: isize) {
    if owner != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(windows::Win32::Foundation::HWND(owner as *mut _)),
                WM_APP_SETTINGS_COMMAND,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}

fn source_index(source: ReleaseSource) -> usize {
    match source {
        ReleaseSource::Cnb => 0,
        ReleaseSource::Github => 1,
    }
}

fn set_source_status_locked(snapshot: &mut UpdateSnapshot, source: ReleaseSource, message: &str) {
    let status = format!("{}：{message}", source.label());
    match source {
        ReleaseSource::Cnb => snapshot.cnb_status = status,
        ReleaseSource::Github => snapshot.github_status = status,
    }
}

#[cfg(test)]
mod tests {
    use dock_platform_windows::http::{
        DOWNLOAD_TIMEOUTS_MS, METADATA_TIMEOUTS_MS, sha256_hex as sha256, split_https_url,
    };

    use super::provider::{
        ReleaseCandidate, download_with_fallback, parse_candidate, parse_latest_candidates,
        parse_sha256, stable_release_version,
    };
    use super::storage::should_check_for_interval;
    use super::*;

    #[test]
    fn disabled_updater_has_no_cached_release_or_worker() {
        let service = UpdateService::new(false, 0);
        let state = service.snapshot();
        assert!(!state.managed && !state.ready);
        assert_eq!(state.last_checked, 0);
        assert!(state.release_tag.is_empty());
        assert!(service.commands.send(WorkerCommand::CheckSilent).is_err());
    }

    fn should_check(last_checked: u64, now: u64) -> bool {
        should_check_for_interval(last_checked, now, 24)
    }

    fn release_json(tag: &str, draft: bool, prerelease: bool) -> Vec<u8> {
        serde_json::json!({
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "body": "release notes",
            "assets": [
                { "name": format!("Glide-Dock-{tag}-Setup.exe") },
                { "name": format!("Glide-Dock-{tag}-Setup.exe.sha256") },
            ],
        })
        .to_string()
        .into_bytes()
    }

    fn candidate(source: ReleaseSource, version: &str, elapsed_ms: u64) -> ReleaseCandidate {
        let version = Version::parse(version).unwrap();
        ReleaseCandidate {
            source,
            tag: format!("v{version}"),
            version,
            notes: String::new(),
            elapsed: Duration::from_millis(elapsed_ms),
            installer_size: 30_000_000,
            installer_sha256: None,
        }
    }

    #[test]
    fn one_source_timeout_does_not_hide_the_other_source_release() {
        let candidates = available_candidates(
            Err((ReleaseSource::Cnb, "模拟请求超时".into())),
            Ok(Some(candidate(ReleaseSource::Github, "1.3.0", 100))),
        );
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].source, ReleaseSource::Github);
    }

    #[test]
    fn selects_newest_version_without_downgrading_and_prefers_faster_equal_source() {
        let candidates = vec![
            candidate(ReleaseSource::Github, "1.2.0", 20),
            candidate(ReleaseSource::Cnb, "1.3.0", 40),
            candidate(ReleaseSource::Github, "1.3.0", 10),
        ];
        let selected = candidates_for_latest(candidates.clone(), &Version::new(1, 2, 9));
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].source, ReleaseSource::Github);
        assert_eq!(selected[0].version, Version::new(1, 3, 0));
        assert!(candidates_for_latest(candidates, &Version::new(1, 3, 0)).is_empty());
    }

    #[test]
    fn download_failure_falls_back_to_other_source() {
        let mut candidates = vec![candidate(ReleaseSource::Cnb, "1.3.0", 5)];
        add_origin_fallback(&mut candidates, Version::new(1, 3, 0), "v1.3.0");
        assert_eq!(candidates[1].source, ReleaseSource::Github);
        let mut attempted = Vec::new();
        let result = download_with_fallback(&candidates, |item| {
            attempted.push(item.source);
            if item.source == ReleaseSource::Cnb {
                Err("模拟下载超时".into())
            } else {
                Ok("verified".into())
            }
        })
        .unwrap();
        assert_eq!(attempted, [ReleaseSource::Cnb, ReleaseSource::Github]);
        assert_eq!(result.0.source, ReleaseSource::Github);
        assert_eq!(result.1, "verified");
    }

    #[test]
    fn http_timeout_is_bounded_and_checksum_mismatch_is_rejected() {
        assert_eq!(METADATA_TIMEOUTS_MS, [10_000, 10_000, 15_000, 20_000]);
        assert_eq!(DOWNLOAD_TIMEOUTS_MS, [15_000, 15_000, 30_000, 45_000]);
        let expected = sha256(b"known installer bytes");
        assert!(sha256_matches(&expected, &expected.to_ascii_uppercase()));
        assert!(!sha256_matches(
            &expected,
            &sha256(b"different installer bytes")
        ));
        assert!(!sha256_matches("bad", &expected));
    }

    #[test]
    fn accepts_only_stable_semver_release_tags() {
        assert_eq!(
            stable_release_version("v1.2.3").unwrap(),
            Version::new(1, 2, 3)
        );
        for tag in ["1.2.3", "v1.2", "v1.2.3-beta.1", "v01.2.3", "v1.2.3+meta"] {
            assert!(stable_release_version(tag).is_none(), "{tag}");
        }
    }

    #[test]
    fn parses_release_only_when_installer_and_checksum_are_present() {
        let candidate = parse_candidate(
            ReleaseSource::Github,
            &release_json("v1.2.3", false, false),
            Duration::from_millis(10),
        )
        .unwrap()
        .unwrap();
        assert_eq!(candidate.version, Version::new(1, 2, 3));
        assert_eq!(candidate.notes, "release notes");
        assert!(
            parse_candidate(
                ReleaseSource::Github,
                &release_json("v1.2.3-beta.1", false, true),
                Duration::ZERO
            )
            .unwrap()
            .is_none()
        );
        let missing_asset = serde_json::json!({"tag_name":"v1.2.3", "assets":[]}).to_string();
        assert!(
            parse_candidate(
                ReleaseSource::Github,
                missing_asset.as_bytes(),
                Duration::ZERO
            )
            .is_err()
        );
    }

    #[test]
    fn latest_release_list_selects_highest_valid_stable_version() {
        let releases = serde_json::json!([
            serde_json::from_slice::<serde_json::Value>(&release_json("v1.2.3", false, false))
                .unwrap(),
            serde_json::from_slice::<serde_json::Value>(&release_json(
                "v1.4.0-beta.1",
                false,
                true
            ))
            .unwrap(),
            serde_json::from_slice::<serde_json::Value>(&release_json("v1.3.0", false, false))
                .unwrap(),
        ]);
        let latest = parse_latest_candidates(
            ReleaseSource::Cnb,
            releases.to_string().as_bytes(),
            Duration::ZERO,
        )
        .unwrap()
        .unwrap();
        assert_eq!(latest.version, Version::new(1, 3, 0));
    }

    #[test]
    fn cnb_release_list_can_be_read_from_data_wrapper() {
        let release: serde_json::Value =
            serde_json::from_slice(&release_json("v1.2.3", false, false)).unwrap();
        let wrapped = serde_json::json!({"data": {"releases": [release]}});
        let latest = parse_latest_candidates(
            ReleaseSource::Cnb,
            wrapped.to_string().as_bytes(),
            Duration::ZERO,
        )
        .unwrap()
        .unwrap();
        assert_eq!(latest.version, Version::new(1, 2, 3));
    }

    #[test]
    fn public_cnb_openapi_list_selects_latest_published_stable_release() {
        let payload = serde_json::json!([
            {"tag_name": "v1.2.0", "draft": false, "prerelease": false,
             "body": "old notes", "assets": []},
            {"tag_name": "v1.3.0", "draft": false, "prerelease": false,
             "body": "latest notes", "assets": [
                {"name": "Glide-Dock-v1.3.0-Setup.exe", "size": 31457280, "hash_algo": "sha256", "hash_value": "a".repeat(64)},
                {"name": "Glide-Dock-v1.3.0-Setup.exe.sha256", "size": 96}
             ]},
            {"tag_name": "v1.4.0-beta.1", "draft": false, "prerelease": true,
             "body": "preview", "assets": []},
            {"tag_name": "v1.5.0", "draft": true, "prerelease": false,
             "body": "draft", "assets": []}
        ]);
        let latest = parse_latest_candidates(
            ReleaseSource::Cnb,
            payload.to_string().as_bytes(),
            Duration::ZERO,
        )
        .unwrap()
        .unwrap();
        assert_eq!(latest.version, Version::new(1, 3, 0));
        assert_eq!(latest.tag, "v1.3.0");
        assert_eq!(latest.notes, "latest notes");
        assert_eq!(latest.installer_size, 31_457_280);
        assert_eq!(
            latest.installer_sha256.as_deref(),
            Some("a".repeat(64).as_str())
        );
    }

    #[test]
    fn checksum_must_match_filename_and_sha256_shape() {
        let hash = "a".repeat(64);
        assert_eq!(
            parse_sha256(format!("{hash}  setup.exe\n").as_bytes(), "setup.exe"),
            Some(hash.clone())
        );
        assert_eq!(
            parse_sha256(format!("{hash}  other.exe\n").as_bytes(), "setup.exe"),
            None
        );
        assert_eq!(parse_sha256(b"deadbeef setup.exe", "setup.exe"), None);
    }

    #[test]
    fn auto_check_is_throttled_for_twenty_four_hours() {
        let interval = 24 * 3600;
        assert!(should_check(0, 500));
        assert!(!should_check(1_000, 1_000 + interval - 1));
        assert!(should_check(1_000, 1_000 + interval));
        assert!(should_check(2_000, 1_000));
        assert!(!should_check_for_interval(0, 500, 0));
        assert!(should_check_for_interval(1_000, 1_000 + 6 * 3600, 6));
        assert!(!should_check_for_interval(1_000, 1_000 + 6 * 3600 - 1, 6));
    }

    #[test]
    fn smart_and_explicit_route_modes_order_candidates_and_keep_fallback() {
        let mut candidates = vec![
            candidate(ReleaseSource::Github, "1.3.0", 120),
            candidate(ReleaseSource::Cnb, "1.3.0", 280),
        ];
        // Smart mode favors CNB when within the 350ms domestic advantage window.
        order_candidates_by_route(&mut candidates, ReleaseRouteMode::Smart);
        assert_eq!(candidates[0].source, ReleaseSource::Cnb);
        assert_eq!(candidates[1].source, ReleaseSource::Github);

        // Explicit GitHub mode puts GitHub first and CNB as fallback.
        order_candidates_by_route(&mut candidates, ReleaseRouteMode::Github);
        assert_eq!(candidates[0].source, ReleaseSource::Github);
        assert_eq!(candidates[1].source, ReleaseSource::Cnb);

        // Explicit CNB mode puts CNB first and GitHub as fallback.
        order_candidates_by_route(&mut candidates, ReleaseRouteMode::Cnb);
        assert_eq!(candidates[0].source, ReleaseSource::Cnb);
        assert_eq!(candidates[1].source, ReleaseSource::Github);
    }

    #[test]
    fn reconciles_stale_ready_snapshot_after_updating_to_latest_version() {
        let mut stale = UpdateSnapshot {
            managed: true,
            checking: false,
            downloading: false,
            ready: true,
            launching: false,
            progress: 100,
            status: "v0.4.6 已下载并校验完成，确认后即可安装。".into(),
            current_version: "0.4.5".into(),
            latest_version: "0.4.6".into(),
            release_notes: "notes".into(),
            source: "CNB".into(),
            cnb_status: "CNB：下载并校验成功".into(),
            github_status: "GitHub：v0.4.6 可用".into(),
            last_check_text: "刚刚".into(),
            check_on_startup: true,
            check_interval_hours: 6,
            notify_popup: true,
            route_mode: ReleaseRouteMode::Smart,
            installer_size: 31_457_280,
            has_partial: false,
            error: String::new(),
            last_checked: 1_000,
            release_tag: "v0.4.6".into(),
            sha256: "a".repeat(64),
            notified_version: "0.4.6".into(),
            can_cancel: false,
            popup_pending: false,
            manual_popup_pending: false,
            open_after_inflight_check: false,
        };
        let changed = reconcile_loaded_snapshot(&mut stale, true, "0.4.6");
        assert!(changed);
        assert!(!stale.ready);
        assert_eq!(stale.progress, 0);
        assert_eq!(stale.installer_size, 0);
        assert!(stale.latest_version.is_empty());
        assert!(stale.release_tag.is_empty());
        assert!(stale.status.contains("当前已是最新版本 v0.4.6"));
    }

    #[test]
    fn reconciles_discovered_undownloaded_update_without_clearing_metadata() {
        let mut discovered = UpdateSnapshot {
            managed: true,
            latest_version: "99.0.0".into(),
            release_tag: "v99.0.0".into(),
            release_notes: "• 新特性".into(),
            installer_size: 20_000_000,
            downloading: true,
            status: "正在从 CNB 下载 v99.0.0…".into(),
            ..Default::default()
        };
        let changed = reconcile_loaded_snapshot(&mut discovered, true, "0.5.2");
        assert!(changed);
        assert!(!discovered.downloading);
        assert!(!discovered.ready);
        assert_eq!(discovered.latest_version, "99.0.0");
        assert_eq!(discovered.release_tag, "v99.0.0");
        assert_eq!(discovered.installer_size, 20_000_000);
        assert!(discovered.status.contains("发现新版本 v99.0.0"));
    }

    #[test]
    fn pending_update_popup_distinguishes_manual_from_background_auto() {
        let (commands, _rx) = mpsc::channel();
        let service = UpdateService {
            snapshot: Arc::new(Mutex::new(UpdateSnapshot {
                managed: true,
                ready: false,
                notify_popup: false,
                latest_version: "9.0.0".into(),
                notified_version: "8.0.0".into(),
                manual_popup_pending: true,
                popup_pending: true,
                ..Default::default()
            })),
            commands,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            owner: 0,
        };

        // Manual popup fires even when `ready == false` and `notify_popup == false`,
        // and does not mark `notified_version`.
        let manual = service
            .take_pending_update_popup()
            .expect("manual popup should surface");
        assert_eq!(manual.latest_version, "9.0.0");
        assert!(!manual.ready);
        assert_eq!(service.snapshot().notified_version, "8.0.0");

        // Remaining `popup_pending` is ignored while `!ready || !notify_popup`.
        assert!(service.take_pending_update_popup().is_none());

        // Background auto popup fires once `ready && notify_popup` and updates `notified_version`.
        {
            let mut guard = service.snapshot.lock_recover();
            guard.ready = true;
            guard.notify_popup = true;
            guard.popup_pending = true;
        }
        let auto = service
            .take_pending_update_popup()
            .expect("background auto popup should surface");
        assert!(auto.ready);
        assert_eq!(service.snapshot().notified_version, "9.0.0");
        let path = state_path().expect("isolated update cache");
        let target = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("target")
            .join("test-data");
        assert!(path.starts_with(target));
        assert_eq!(load_snapshot().notified_version, "9.0.0");
    }

    #[test]
    fn snapshot_metadata_candidates_respect_route_mode() {
        let cnb_first = candidates_from_snapshot_metadata(
            Version::new(1, 5, 0),
            "v1.5.0",
            1024,
            ReleaseRouteMode::Cnb,
        );
        assert_eq!(cnb_first[0].source, ReleaseSource::Cnb);

        let gh_first = candidates_from_snapshot_metadata(
            Version::new(1, 5, 0),
            "v1.5.0",
            1024,
            ReleaseRouteMode::Github,
        );
        assert_eq!(gh_first[0].source, ReleaseSource::Github);
    }

    #[test]
    fn source_urls_are_https_and_point_to_expected_release_paths() {
        assert_eq!(
            split_https_url(&ReleaseSource::Cnb.latest_url_for(APP_RELEASE_REPO)).unwrap(),
            (
                "api.cnb.cool",
                "/won114514/Glide-Dock/-/releases?page=1&page_size=20"
            )
        );
        assert_eq!(
            split_https_url(&ReleaseSource::Github.latest_url_for(APP_RELEASE_REPO)).unwrap(),
            (
                "api.github.com",
                "/repos/won114514/Glide-Dock/releases/latest"
            )
        );
        assert_eq!(
            split_https_url(&ReleaseSource::Cnb.asset_url("v1.2.3", "file.exe")).unwrap(),
            (
                "cnb.cool",
                "/won114514/Glide-Dock/-/releases/download/v1.2.3/file.exe"
            )
        );
        assert_eq!(
            split_https_url(&ReleaseSource::Github.asset_url("v1.2.3", "file.exe")).unwrap(),
            (
                "github.com",
                "/won114514/Glide-Dock/releases/download/v1.2.3/file.exe"
            )
        );
        assert!(split_https_url("http://github.com/evil.exe").is_err());
        assert!(split_https_url("https://attacker.invalid/file.exe").is_err());
    }

    #[test]
    fn update_config_write_normalizes_the_interval_and_keeps_unrelated_state() {
        let mut state = UpdateSnapshot {
            latest_version: "0.6.3".into(),
            progress: 42,
            ..Default::default()
        };

        apply_update_config(&mut state, false, 7, false, ReleaseRouteMode::Cnb);

        assert!(!state.check_on_startup);
        assert_eq!(
            state.check_interval_hours, 6,
            "7 hours snaps to the offered 6 hour slot"
        );
        assert!(!state.notify_popup);
        assert_eq!(state.route_mode, ReleaseRouteMode::Cnb);
        assert_eq!(state.latest_version, "0.6.3");
        assert_eq!(state.progress, 42);
    }

    #[test]
    fn update_config_keeps_every_offered_interval() {
        for hours in [0u32, 1, 6, 12, 24] {
            let mut state = UpdateSnapshot::default();
            apply_update_config(&mut state, true, hours, true, ReleaseRouteMode::Smart);
            assert_eq!(state.check_interval_hours, hours);
            assert!(state.check_on_startup);
            assert!(state.notify_popup);
            assert_eq!(state.route_mode, ReleaseRouteMode::Smart);
        }
    }
}
