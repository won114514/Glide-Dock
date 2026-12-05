//! Background release checks and verified installer downloads.

mod provider;
mod storage;

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dock_core::{LockRecover, ReleaseRouteMode};
use dock_platform_windows::http::{file_sha256_hex as file_sha256, sha256_matches};
use dock_platform_windows::release::ReleaseSource;
use semver::Version;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::WM_APP_SETTINGS_COMMAND;

use provider::{
    add_origin_fallback, available_candidates, candidates_for_latest, check_latest_releases,
    clean_release_notes, download_verified, download_with_fallback, order_candidates_by_route,
};
pub(super) use storage::UpdateSnapshot;
use storage::{
    format_last_checked, load_snapshot, normalize_interval_hours, reconcile_loaded_snapshot,
    registered_running_install, save_snapshot, should_check_for_interval, state_path, unix_now,
    verified_cached_setup,
};

const UI_AUTO_CHECK_COOLDOWN_SECS: u64 = 60;

enum WorkerCommand {
    CheckNow,
    LaunchUpdate,
    ReloadSchedule,
}

/// A UI-safe handle to the background update worker.
#[derive(Clone)]
pub(super) struct UpdateService {
    snapshot: Arc<Mutex<UpdateSnapshot>>,
    commands: Sender<WorkerCommand>,
}

impl UpdateService {
    pub(super) fn new(enabled: bool, owner: isize) -> Self {
        let managed = enabled && registered_running_install().is_some();
        let state_path = state_path()
            .unwrap_or_else(|| std::env::temp_dir().join("Glide-Dock-update-state.json"));
        let mut initial = load_snapshot();
        if reconcile_loaded_snapshot(&mut initial, managed, env!("CARGO_PKG_VERSION")) {
            save_snapshot(&state_path, &initial);
        }
        initial.last_check_text = format_last_checked(initial.last_checked, unix_now());
        let snapshot = Arc::new(Mutex::new(initial));
        let (commands, receiver) = mpsc::channel();
        let worker_snapshot = Arc::clone(&snapshot);
        if let Err(error) = thread::Builder::new()
            .name("glide-update-worker".into())
            .spawn(move || update_worker(receiver, worker_snapshot, state_path, managed, owner))
        {
            // Updates are optional; the dock must keep running without them.
            tracing::error!(%error, "could not start the update worker");
        }
        Self { snapshot, commands }
    }

    pub(super) fn snapshot(&self) -> UpdateSnapshot {
        let mut state = self.snapshot.lock_recover().clone();
        state.last_check_text = format_last_checked(state.last_checked, unix_now());
        state
    }

    pub(super) fn check_now(&self) {
        if self.snapshot().managed {
            let _ = self.commands.send(WorkerCommand::CheckNow);
        }
    }

    pub(super) fn check_if_needed(&self) {
        let should_trigger = {
            let state = self.snapshot.lock_recover();
            if !state.managed
                || state.checking
                || state.downloading
                || state.launching
                || state.ready
            {
                false
            } else {
                let now = unix_now();
                let failed_before = state.status.contains("失败")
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
            let _ = self.commands.send(WorkerCommand::CheckNow);
        }
    }

    pub(super) fn launch_update(&self) {
        if self.snapshot().ready {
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
        let normalized_hours = normalize_interval_hours(check_interval_hours);
        {
            let mut state = self.snapshot.lock_recover();
            state.check_on_startup = check_on_startup;
            state.check_interval_hours = normalized_hours;
            state.notify_popup = notify_popup;
            state.route_mode = route_mode;
            if let Some(path) = state_path() {
                save_snapshot(&path, &state);
            }
        }
        let _ = self.commands.send(WorkerCommand::ReloadSchedule);
    }

    pub(super) fn take_pending_popup(&self) -> Option<UpdateSnapshot> {
        let mut state = self.snapshot.lock_recover();
        if !state.popup_pending || !state.ready || !state.notify_popup {
            state.popup_pending = false;
            return None;
        }
        state.popup_pending = false;
        state.notified_version = state.latest_version.clone();
        if let Some(path) = state_path() {
            save_snapshot(&path, &state);
        }
        let mut copy = state.clone();
        copy.last_check_text = format_last_checked(copy.last_checked, unix_now());
        Some(copy)
    }
}

fn update_worker(
    receiver: Receiver<WorkerCommand>,
    snapshot: Arc<Mutex<UpdateSnapshot>>,
    path: std::path::PathBuf,
    managed: bool,
    owner: isize,
) {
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
            check_and_download(&snapshot, &path, owner);
            notify_owner(owner);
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
            Ok(WorkerCommand::CheckNow) if managed => {
                check_and_download(&snapshot, &path, owner);
                notify_owner(owner);
            }
            Ok(WorkerCommand::LaunchUpdate) if managed => {
                launch_cached_update(&snapshot, owner);
            }
            Ok(WorkerCommand::ReloadSchedule) => {}
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) if managed => {
                let (last_checked, hours) = {
                    let state = snapshot.lock_recover();
                    (state.last_checked, state.check_interval_hours)
                };
                if should_check_for_interval(last_checked, unix_now(), hours) {
                    check_and_download(&snapshot, &path, owner);
                    notify_owner(owner);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn check_and_download(snapshot: &Arc<Mutex<UpdateSnapshot>>, state_file: &Path, owner: isize) {
    {
        let mut state = snapshot.lock_recover();
        if state.checking || state.downloading || state.launching {
            return;
        }
        state.checking = true;
        state.ready = false;
        state.progress = 0;
        state.status = "正在同时检查 CNB 与 GitHub…".into();
        state.latest_version.clear();
        state.release_notes.clear();
        state.source.clear();
    }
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
        return;
    };
    let newest = candidates
        .iter()
        .map(|candidate| candidate.version.clone())
        .max();
    let mut candidates = candidates_for_latest(candidates, &current);
    let latest = candidates
        .first()
        .map(|candidate| candidate.version.clone());

    {
        let mut state = snapshot.lock_recover();
        state.checking = false;
        state.last_checked = unix_now();
        state.last_check_text = "刚刚".into();
        state.cnb_status = source_status[0].clone();
        state.github_status = source_status[1].clone();
        if latest.is_none() {
            state.ready = false;
            state.downloading = false;
            state.status = if newest.is_some() {
                format!("当前已是最新版本 v{current}。")
            } else if both_sources_failed {
                "两个发布源暂时都不可用，请稍后重试。".into()
            } else {
                format!("未找到可用的稳定更新版本（当前 v{current}）。")
            };
            save_snapshot(state_file, &state);
            drop(state);
            notify_owner(owner);
            return;
        }
    }
    notify_owner(owner);

    let Some(latest) = latest else {
        return;
    };
    let tag = candidates[0].tag.clone();
    // Asset names are deterministic for a stable tag. Try the other release
    // origin even if its metadata endpoint is unavailable; the expected SHA-256
    // asset must still validate the downloaded installer before it is cached.
    add_origin_fallback(&mut candidates, latest.clone(), &tag);
    let route_mode = snapshot.lock_recover().route_mode;
    order_candidates_by_route(&mut candidates, route_mode);
    let chosen_primary = candidates[0].source;
    let chosen_latency = candidates[0].elapsed;

    {
        let mut state = snapshot.lock_recover();
        state.downloading = true;
        state.latest_version = latest.to_string();
        state.release_tag = tag.clone();
        let raw_notes = candidates
            .iter()
            .find(|candidate| !candidate.notes.trim().is_empty())
            .map_or_else(String::new, |candidate| candidate.notes.clone());
        state.release_notes = clean_release_notes(&raw_notes);
        state.source = if chosen_latency < Duration::MAX {
            format!(
                "{}（{} ms）",
                chosen_primary.label(),
                chosen_latency.as_millis().max(1)
            )
        } else {
            chosen_primary.label().into()
        };
        state.status = format!(
            "发现新版本 v{latest}，已优选 {} 线路下载并验证安装包…",
            chosen_primary.label()
        );
    }
    notify_owner(owner);

    let result = download_with_fallback(&candidates, |candidate| {
        set_source_status(snapshot, candidate.source, "正在下载…");
        notify_owner(owner);
        let mut last_progress = -1;
        let result = download_verified(candidate, snapshot, owner, &mut last_progress);
        if result.is_err() {
            set_source_status(snapshot, candidate.source, "下载或校验失败");
            notify_owner(owner);
        }
        result
    });
    match result {
        Ok((candidate, hash)) => {
            let mut state = snapshot.lock_recover();
            state.downloading = false;
            state.ready = true;
            state.progress = 100;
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
            if state.notify_popup && state.notified_version != state.latest_version {
                state.popup_pending = true;
            }
            save_snapshot(state_file, &state);
        }
        Err(failures) => {
            let mut state = snapshot.lock_recover();
            state.downloading = false;
            state.ready = false;
            state.status = format!(
                "新版 v{latest} 下载失败：{}。请重试或打开发布页手动下载。",
                failures.join("；")
            );
            save_snapshot(state_file, &state);
        }
    }
    notify_owner(owner);
}

fn launch_cached_update(snapshot: &Arc<Mutex<UpdateSnapshot>>, owner: isize) {
    let (path, expected_hash) = {
        let mut state = snapshot.lock_recover();
        if !state.ready || state.launching {
            return;
        }
        state.launching = true;
        state.status = "正在启动已校验的更新程序…".into();
        match verified_cached_setup(&state) {
            Ok(path) => (path, state.sha256.clone()),
            Err(error) => {
                state.launching = false;
                state.ready = false;
                state.status = format!("更新文件验证失败：{error}。请重新检查更新。");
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
        state.status = "更新文件发生变化，已阻止启动；请重新检查更新。".into();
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
        Err(error) => state.status = format!("无法启动更新程序：{error}。请重试。"),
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

fn set_source_status(snapshot: &Arc<Mutex<UpdateSnapshot>>, source: ReleaseSource, message: &str) {
    set_source_status_locked(&mut snapshot.lock_recover(), source, message);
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
    use dock_platform_windows::http::{HTTP_TIMEOUTS_MS, sha256_hex as sha256, split_https_url};

    use super::provider::{
        ReleaseCandidate, parse_candidate, parse_latest_candidates, parse_sha256,
        stable_release_version,
    };
    use super::storage::should_check_for_interval;
    use super::*;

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
        assert_eq!(HTTP_TIMEOUTS_MS, [10_000; 4]);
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
    fn public_cnb_release_page_selects_latest_published_stable_release() {
        let html = format!(
            r#"<html><script nonce="test" id="__NEXT_DATA__" type="application/json">{}</script></html>"#,
            serde_json::json!({"props": {"pageProps": {"initialState": {"releasesInfo": {"releases": [
                {"tag_ref": "refs/tags/v1.2.0", "is_draft": false, "is_prerelease": false,
                 "body": "old notes", "assets": []},
                {"tag_ref": "refs/tags/v1.3.0", "is_draft": false, "is_prerelease": false,
                 "body": "latest notes", "assets": [
                    {"name": "Glide-Dock-v1.3.0-Setup.exe"},
                    {"name": "Glide-Dock-v1.3.0-Setup.exe.sha256"}
                 ]},
                {"tag_ref": "refs/tags/v1.4.0-beta.1", "is_draft": false, "is_prerelease": true,
                 "body": "preview", "assets": []},
                {"tag_ref": "refs/tags/v1.5.0", "is_draft": true, "is_prerelease": false,
                 "body": "draft", "assets": []}
            ]}}}}})
        );
        let latest = parse_latest_candidates(ReleaseSource::Cnb, html.as_bytes(), Duration::ZERO)
            .unwrap()
            .unwrap();
        assert_eq!(latest.version, Version::new(1, 3, 0));
        assert_eq!(latest.tag, "v1.3.0");
        assert_eq!(latest.notes, "latest notes");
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
            last_checked: 1_000,
            release_tag: "v0.4.6".into(),
            sha256: "a".repeat(64),
            notified_version: "0.4.6".into(),
            popup_pending: false,
        };
        let changed = reconcile_loaded_snapshot(&mut stale, true, "0.4.6");
        assert!(changed);
        assert!(!stale.ready);
        assert_eq!(stale.progress, 0);
        assert!(stale.latest_version.is_empty());
        assert!(stale.release_tag.is_empty());
        assert!(stale.status.contains("当前已是最新版本 v0.4.6"));
    }

    #[test]
    fn source_urls_are_https_and_point_to_expected_release_paths() {
        assert_eq!(
            split_https_url(&ReleaseSource::Cnb.latest_url()).unwrap(),
            ("cnb.cool", "/won114514/Glide-Dock/-/releases")
        );
        assert_eq!(
            split_https_url(&ReleaseSource::Github.latest_url()).unwrap(),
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
}
