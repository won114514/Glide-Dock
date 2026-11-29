//! Background release checks and verified installer downloads.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
use dock_platform_windows::http::{HTTP_TIMEOUTS_MS, split_https_url};
use dock_platform_windows::http::{
    file_sha256_hex as file_sha256, http_get, http_get_with_progress, sha256_hex as sha256,
    sha256_matches,
};
use dock_platform_windows::registry::Key;
use semver::Version;
use serde::{Deserialize, Serialize};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::WM_APP_SETTINGS_COMMAND;

const GITHUB_REPOSITORY: &str = "won114514/Glide-Dock";
const CNB_REPOSITORY: &str = "won114514/Glide-Dock";
const GITHUB_RELEASES: &str = "https://api.github.com/repos/won114514/Glide-Dock/releases";
const CNB_RELEASES_PAGE: &str = "https://cnb.cool/won114514/Glide-Dock/-/releases";
const DEFAULT_CHECK_INTERVAL_HOURS: u32 = 6;
const UI_AUTO_CHECK_COOLDOWN_SECS: u64 = 60;
const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 1024;
const MAX_INSTALLER_BYTES: usize = 128 * 1024 * 1024;
const INSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide-Dock";
const LEGACY_INSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C6F1D7A-4B23-4D8E-9C1A-6E2F0A7B3C51}_is1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Cnb,
    Github,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Cnb => "CNB",
            Self::Github => "GitHub",
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Cnb => Self::Github,
            Self::Github => Self::Cnb,
        }
    }

    fn latest_url(self) -> String {
        match self {
            Self::Cnb => CNB_RELEASES_PAGE.into(),
            Self::Github => format!("{GITHUB_RELEASES}/latest"),
        }
    }

    fn asset_url(self, tag: &str, name: &str) -> String {
        match self {
            Self::Cnb => {
                format!("https://cnb.cool/{CNB_REPOSITORY}/-/releases/download/{tag}/{name}")
            }
            Self::Github => {
                format!("https://github.com/{GITHUB_REPOSITORY}/releases/download/{tag}/{name}")
            }
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_interval_hours() -> u32 {
    DEFAULT_CHECK_INTERVAL_HOURS
}

fn default_route_mode() -> String {
    "smart".into()
}

pub(super) fn normalize_interval_hours(hours: u32) -> u32 {
    match hours {
        0 | 1 | 6 | 12 | 24 => hours,
        _ if hours < 3 => 1,
        _ if hours < 9 => 6,
        _ if hours < 18 => 12,
        _ => 24,
    }
}

pub(super) fn normalize_route_mode(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "cnb" => "cnb",
        "github" => "github",
        _ => "smart",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UpdateSnapshot {
    pub managed: bool,
    pub checking: bool,
    pub downloading: bool,
    pub ready: bool,
    pub launching: bool,
    pub progress: i32,
    pub status: String,
    pub current_version: String,
    pub latest_version: String,
    pub release_notes: String,
    pub source: String,
    pub cnb_status: String,
    pub github_status: String,
    pub last_check_text: String,
    #[serde(default = "default_true")]
    pub check_on_startup: bool,
    #[serde(default = "default_interval_hours")]
    pub check_interval_hours: u32,
    #[serde(default = "default_true")]
    pub notify_popup: bool,
    #[serde(default = "default_route_mode")]
    pub route_mode: String,
    last_checked: u64,
    release_tag: String,
    sha256: String,
    #[serde(default)]
    notified_version: String,
    #[serde(skip)]
    popup_pending: bool,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        Self {
            managed: false,
            checking: false,
            downloading: false,
            ready: false,
            launching: false,
            progress: 0,
            status: "可从 GitHub 或 CNB 发布页获取更新。".into(),
            current_version: env!("CARGO_PKG_VERSION").into(),
            latest_version: String::new(),
            release_notes: String::new(),
            source: String::new(),
            cnb_status: "尚未检查".into(),
            github_status: "尚未检查".into(),
            last_check_text: "尚未检查".into(),
            check_on_startup: true,
            check_interval_hours: DEFAULT_CHECK_INTERVAL_HOURS,
            notify_popup: true,
            route_mode: default_route_mode(),
            last_checked: 0,
            release_tag: String::new(),
            sha256: String::new(),
            notified_version: String::new(),
            popup_pending: false,
        }
    }
}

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
        thread::Builder::new()
            .name("glide-update-worker".into())
            .spawn(move || update_worker(receiver, worker_snapshot, state_path, managed, owner))
            .expect("could not start Glide-Dock update worker");
        Self { snapshot, commands }
    }

    pub(super) fn snapshot(&self) -> UpdateSnapshot {
        let mut state = self.snapshot.lock().unwrap().clone();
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
            let state = self.snapshot.lock().unwrap();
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
        route_mode: &str,
    ) {
        let normalized_hours = normalize_interval_hours(check_interval_hours);
        let normalized_route = normalize_route_mode(route_mode).to_string();
        {
            let mut state = self.snapshot.lock().unwrap();
            state.check_on_startup = check_on_startup;
            state.check_interval_hours = normalized_hours;
            state.notify_popup = notify_popup;
            state.route_mode = normalized_route;
            if let Some(path) = state_path() {
                save_snapshot(&path, &state);
            }
        }
        let _ = self.commands.send(WorkerCommand::ReloadSchedule);
    }

    pub(super) fn take_pending_popup(&self) -> Option<UpdateSnapshot> {
        let mut state = self.snapshot.lock().unwrap();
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

fn reconcile_loaded_snapshot(
    initial: &mut UpdateSnapshot,
    managed: bool,
    current_version_str: &str,
) -> bool {
    let mut dirty = false;
    let prev_current = initial.current_version.clone();
    initial.managed = managed;
    initial.current_version = current_version_str.to_string();
    let norm_hours = normalize_interval_hours(initial.check_interval_hours);
    if norm_hours != initial.check_interval_hours {
        initial.check_interval_hours = norm_hours;
        dirty = true;
    }
    let norm_route = normalize_route_mode(&initial.route_mode);
    if norm_route != initial.route_mode {
        initial.route_mode = norm_route.to_string();
        dirty = true;
    }

    if initial.checking || initial.downloading || initial.launching {
        initial.checking = false;
        initial.downloading = false;
        initial.launching = false;
        dirty = true;
    }

    let current_ver = Version::parse(current_version_str).ok();
    let latest_ver = Version::parse(initial.latest_version.trim_start_matches('v')).ok();
    let outdated_target = match (&current_ver, &latest_ver) {
        (Some(cur), Some(lat)) => lat <= cur,
        _ => prev_current != current_version_str,
    };

    if outdated_target {
        cleanup_cached_installer(&initial.release_tag);
        initial.ready = false;
        initial.progress = 0;
        initial.latest_version.clear();
        initial.release_tag.clear();
        initial.sha256.clear();
        initial.release_notes.clear();
        initial.source.clear();
        initial.notified_version.clear();
        initial.popup_pending = false;
        if initial.last_checked > 0 {
            initial.cnb_status = format!("CNB：v{current_version_str} 已是最新");
            initial.github_status = format!("GitHub：v{current_version_str} 已是最新");
            initial.status = format!("当前已是最新版本 v{current_version_str}。");
        }
        dirty = true;
    }

    if !managed {
        initial.ready = false;
        initial.checking = false;
        initial.downloading = false;
        initial.launching = false;
        initial.status = "便携运行模式不会覆盖更新；请从 GitHub 或 CNB 发布页下载新版。".into();
    } else if initial.ready && verified_cached_setup(initial).is_err() {
        initial.ready = false;
        initial.progress = 0;
        initial.status = "已缓存的更新文件不可用，正在准备重新检查更新…".into();
        dirty = true;
    } else if initial.ready
        && initial.notify_popup
        && !initial.latest_version.is_empty()
        && initial.notified_version != initial.latest_version
    {
        initial.popup_pending = true;
    } else if initial.last_checked == 0 {
        initial.status = "正在自动检查 CNB 与 GitHub 更新…".into();
    } else if !initial.ready
        && initial.latest_version.is_empty()
        && !initial.status.contains("已是最新版本")
    {
        initial.status = format!("当前已是最新版本 v{current_version_str}。");
        dirty = true;
    }
    dirty
}

fn cleanup_cached_installer(tag: &str) {
    if tag.is_empty() {
        return;
    }
    let Some(dir) = updates_directory() else {
        return;
    };
    let exe = dir.join(format!("Glide-Dock-{tag}-Setup.exe"));
    let sha = dir.join(format!("Glide-Dock-{tag}-Setup.exe.sha256"));
    let _ = fs::remove_file(exe);
    let _ = fs::remove_file(sha);
}

fn format_last_checked(last_checked: u64, now: u64) -> String {
    if last_checked == 0 {
        return "尚未检查".into();
    }
    let elapsed = now.saturating_sub(last_checked);
    if elapsed < 60 {
        "刚刚".into()
    } else if elapsed < 3600 {
        format!("{} 分钟前", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{} 小时前", elapsed / 3600)
    } else {
        format!("{} 天前", elapsed / 86_400)
    }
}

fn clean_release_notes(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let without_heading = trimmed.trim_start_matches('#').trim();
        let cleaned = without_heading.replace("**", "").replace('`', "");
        if cleaned.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(format!("【{cleaned}】"));
        } else if let Some(bullet) = cleaned.strip_prefix("- ") {
            lines.push(format!("• {}", bullet.trim()));
        } else {
            lines.push(cleaned);
        }
    }
    lines.join("\n")
}

#[derive(Debug, Clone)]
struct ReleaseCandidate {
    source: Source,
    version: Version,
    tag: String,
    notes: String,
    elapsed: Duration,
}

fn available_candidates(
    cnb: Result<Option<ReleaseCandidate>, (Source, String)>,
    github: Result<Option<ReleaseCandidate>, (Source, String)>,
) -> Vec<ReleaseCandidate> {
    [cnb.ok().flatten(), github.ok().flatten()]
        .into_iter()
        .flatten()
        .collect()
}

fn candidates_for_latest(
    mut candidates: Vec<ReleaseCandidate>,
    current: &Version,
) -> Vec<ReleaseCandidate> {
    let Some(latest) = candidates
        .iter()
        .map(|candidate| candidate.version.clone())
        .max()
    else {
        return Vec::new();
    };
    if latest <= *current {
        return Vec::new();
    }
    candidates.retain(|candidate| candidate.version == latest);
    candidates.sort_by_key(|candidate| candidate.elapsed);
    candidates
}

fn add_origin_fallback(candidates: &mut Vec<ReleaseCandidate>, version: Version, tag: &str) {
    let Some(preferred) = candidates.first() else {
        return;
    };
    let alternate = preferred.source.other();
    if !candidates
        .iter()
        .any(|candidate| candidate.source == alternate)
    {
        candidates.push(ReleaseCandidate {
            source: alternate,
            version,
            tag: tag.to_owned(),
            notes: String::new(),
            elapsed: Duration::MAX,
        });
    }
}

fn order_candidates_by_route(candidates: &mut [ReleaseCandidate], route_mode: &str) {
    let mode = normalize_route_mode(route_mode);
    candidates.sort_by_key(|candidate| match mode {
        "cnb" => (u8::from(candidate.source != Source::Cnb), candidate.elapsed),
        "github" => (
            u8::from(candidate.source != Source::Github),
            candidate.elapsed,
        ),
        _ => {
            // Smart route: give domestic CNB mirror a 350ms latency advantage because
            // CNB object CDN (`asset.cnb.cool`) has much higher domestic throughput
            // than `objects.githubusercontent.com`, while still picking GitHub if CNB
            // is unreachable or significantly slower.
            let adjusted = match candidate.source {
                Source::Cnb => candidate.elapsed.saturating_sub(Duration::from_millis(350)),
                Source::Github => candidate.elapsed,
            };
            (u8::from(candidate.elapsed == Duration::MAX), adjusted)
        }
    });
}

fn download_with_fallback(
    candidates: &[ReleaseCandidate],
    mut download: impl FnMut(&ReleaseCandidate) -> Result<String, String>,
) -> Result<(&ReleaseCandidate, String), Vec<String>> {
    let mut failures = Vec::new();
    for candidate in candidates {
        match download(candidate) {
            Ok(hash) => return Ok((candidate, hash)),
            Err(error) => failures.push(format!("{}：{error}", candidate.source.label())),
        }
    }
    Err(failures)
}

fn update_worker(
    receiver: Receiver<WorkerCommand>,
    snapshot: Arc<Mutex<UpdateSnapshot>>,
    path: PathBuf,
    managed: bool,
    owner: isize,
) {
    if managed {
        let (check_on_startup, last_checked, interval_hours) = {
            let state = snapshot.lock().unwrap();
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
            let hours = normalize_interval_hours(snapshot.lock().unwrap().check_interval_hours);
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
                    let state = snapshot.lock().unwrap();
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
        let mut state = snapshot.lock().unwrap();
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
    for (source, result) in [(Source::Cnb, &cnb), (Source::Github, &github)] {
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
    let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("package version is valid");
    let newest = candidates
        .iter()
        .map(|candidate| candidate.version.clone())
        .max();
    let mut candidates = candidates_for_latest(candidates, &current);
    let latest = candidates
        .first()
        .map(|candidate| candidate.version.clone());

    {
        let mut state = snapshot.lock().unwrap();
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

    let latest = latest.unwrap();
    let tag = candidates[0].tag.clone();
    // Asset names are deterministic for a stable tag. Try the other release
    // origin even if its metadata endpoint is unavailable; the expected SHA-256
    // asset must still validate the downloaded installer before it is cached.
    add_origin_fallback(&mut candidates, latest.clone(), &tag);
    let route_mode = snapshot.lock().unwrap().route_mode.clone();
    order_candidates_by_route(&mut candidates, &route_mode);
    let chosen_primary = candidates[0].source;
    let chosen_latency = candidates[0].elapsed;

    {
        let mut state = snapshot.lock().unwrap();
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
            let mut state = snapshot.lock().unwrap();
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
            let mut state = snapshot.lock().unwrap();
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

type ReleaseResult = Result<Option<ReleaseCandidate>, (Source, String)>;

fn check_latest_releases() -> (ReleaseResult, ReleaseResult) {
    thread::scope(|scope| {
        let cnb = scope.spawn(|| query_latest_release(Source::Cnb));
        let github = scope.spawn(|| query_latest_release(Source::Github));
        let cnb = cnb
            .join()
            .unwrap_or_else(|_| Err((Source::Cnb, "检查线程异常退出".into())));
        let github = github
            .join()
            .unwrap_or_else(|_| Err((Source::Github, "检查线程异常退出".into())));
        (cnb, github)
    })
}

fn query_latest_release(source: Source) -> Result<Option<ReleaseCandidate>, (Source, String)> {
    let started = Instant::now();
    let bytes =
        http_get(&source.latest_url(), MAX_METADATA_BYTES).map_err(|error| (source, error))?;
    parse_latest_candidates(source, &bytes, started.elapsed()).map_err(|error| (source, error))
}

fn parse_latest_candidates(
    source: Source,
    bytes: &[u8],
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    if source == Source::Cnb && bytes.windows(5).any(|window| window == b"<html") {
        return parse_cnb_releases_page(bytes, elapsed);
    }
    let root: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| format!("发布信息格式无效：{error}"))?;
    let data = root.get("data").unwrap_or(&root);
    let releases = root
        .as_array()
        .or_else(|| root.get("releases").and_then(serde_json::Value::as_array))
        .or_else(|| data.as_array())
        .or_else(|| data.get("releases").and_then(serde_json::Value::as_array));
    let Some(releases) = releases else {
        return parse_candidate(source, bytes, elapsed);
    };
    let mut candidates = releases
        .iter()
        .filter_map(|release| {
            serde_json::to_vec(release)
                .ok()
                .and_then(|bytes| parse_candidate(source, &bytes, elapsed).ok().flatten())
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| right.version.cmp(&left.version));
    Ok(candidates.into_iter().next())
}

fn parse_cnb_releases_page(
    bytes: &[u8],
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    let html =
        std::str::from_utf8(bytes).map_err(|error| format!("CNB 发布页面编码无效：{error}"))?;
    let marker = "id=\"__NEXT_DATA__\"";
    let start = html
        .find(marker)
        .and_then(|index| html[index..].find('>').map(|end| index + end + 1))
        .ok_or_else(|| "CNB 发布页面缺少版本数据".to_string())?;
    let end = html[start..]
        .find("</script>")
        .map(|index| start + index)
        .ok_or_else(|| "CNB 发布页面版本数据不完整".to_string())?;
    let root: serde_json::Value = serde_json::from_str(&html[start..end])
        .map_err(|error| format!("CNB 发布页面数据无效：{error}"))?;
    let releases =
        find_cnb_releases(&root).ok_or_else(|| "CNB 发布页面未包含 Release 列表".to_string())?;
    let mut candidates = releases
        .iter()
        .filter_map(|release| {
            let tag = release.get("tag_ref").and_then(serde_json::Value::as_str)?;
            if release.get("is_draft").and_then(serde_json::Value::as_bool) == Some(true)
                || release
                    .get("is_prerelease")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                || stable_release_version(tag.rsplit('/').next()?).is_none()
            {
                return None;
            }
            let normalized = serde_json::json!({
                "tag_name": tag.rsplit('/').next()?,
                "body": release.get("body").and_then(serde_json::Value::as_str).unwrap_or_default(),
                "assets": release.get("assets").and_then(serde_json::Value::as_array)
                    .map(|assets| assets.iter().map(|asset| serde_json::json!({
                        "name": asset.get("name")
                    })).collect::<Vec<_>>()).unwrap_or_default()
            });
            parse_candidate(Source::Cnb, normalized.to_string().as_bytes(), elapsed)
                .ok()
                .flatten()
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| right.version.cmp(&left.version));
    Ok(candidates.into_iter().next())
}

fn find_cnb_releases(value: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    match value {
        serde_json::Value::Object(object) => object.iter().find_map(|(key, value)| {
            if key == "releases" && value.is_array() {
                value.as_array()
            } else {
                find_cnb_releases(value)
            }
        }),
        serde_json::Value::Array(values) => values.iter().find_map(find_cnb_releases),
        _ => None,
    }
}

fn parse_candidate(
    source: Source,
    bytes: &[u8],
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    let root: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| format!("发布信息格式无效：{error}"))?;
    let release = root.get("data").unwrap_or(&root);
    let release = release.get("release").unwrap_or(release);
    let tag = release
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "发布信息缺少版本标签".to_string())?;
    if release
        .get("draft")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || release
            .get("prerelease")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    {
        return Ok(None);
    }
    let Some(version) = stable_release_version(tag) else {
        return Ok(None);
    };
    let expected_exe = format!("Glide-Dock-{tag}-Setup.exe");
    let expected_checksum = format!("{expected_exe}.sha256");
    let assets = release
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "发布信息缺少安装包附件".to_string())?;
    if !assets.iter().any(|asset| {
        asset.get("name").and_then(serde_json::Value::as_str) == Some(expected_exe.as_str())
    }) || !assets.iter().any(|asset| {
        asset.get("name").and_then(serde_json::Value::as_str) == Some(expected_checksum.as_str())
    }) {
        return Err("发布版缺少预期的安装包或 SHA-256 文件".into());
    }
    let notes = release
        .get("body")
        .or_else(|| release.get("description"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(6000)
        .collect();
    Ok(Some(ReleaseCandidate {
        source,
        version,
        tag: tag.to_string(),
        notes,
        elapsed,
    }))
}

fn stable_release_version(tag: &str) -> Option<Version> {
    let version = Version::parse(tag.strip_prefix('v')?).ok()?;
    if !version.pre.is_empty() || !version.build.is_empty() || tag != format!("v{version}") {
        return None;
    }
    Some(version)
}

fn download_verified(
    candidate: &ReleaseCandidate,
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    owner: isize,
    last_progress: &mut i32,
) -> Result<String, String> {
    let directory = updates_directory().ok_or_else(|| "无法确定本机更新缓存目录".to_string())?;
    fs::create_dir_all(&directory).map_err(|error| format!("无法创建更新缓存目录：{error}"))?;
    let installer_name = format!("Glide-Dock-{}-Setup.exe", candidate.tag);
    let checksum_name = format!("{installer_name}.sha256");
    let installer_path = directory.join(&installer_name);
    let partial_path = directory.join(format!("{installer_name}.download"));
    let checksum_path = directory.join(&checksum_name);

    let checksum = http_get(
        &candidate.source.asset_url(&candidate.tag, &checksum_name),
        MAX_CHECKSUM_BYTES,
    )?;
    let expected = parse_sha256(&checksum, &installer_name)
        .ok_or_else(|| "发布源提供的 SHA-256 文件格式错误或文件名不匹配".to_string())?;
    let mut bytes = http_get_with_progress(
        &candidate.source.asset_url(&candidate.tag, &installer_name),
        MAX_INSTALLER_BYTES,
        |received, total| {
            let progress = received
                .saturating_mul(100)
                .checked_div(total)
                .map_or(0, |percent| percent.min(99) as i32);
            if progress != *last_progress {
                *last_progress = progress;
                snapshot.lock().unwrap().progress = progress;
                notify_owner(owner);
            }
        },
    )?;
    let actual = sha256(&bytes);
    if !sha256_matches(&actual, &expected) {
        bytes.fill(0);
        let _ = fs::remove_file(&partial_path);
        return Err("安装包 SHA-256 校验失败".into());
    }

    {
        let mut file = fs::File::create(&partial_path)
            .map_err(|error| format!("无法保存已验证的更新：{error}"))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("无法写入更新文件：{error}"))?;
    }
    bytes.fill(0);
    fs::rename(&partial_path, &installer_path)
        .or_else(|_| {
            let _ = fs::remove_file(&installer_path);
            fs::rename(&partial_path, &installer_path)
        })
        .map_err(|error| format!("无法完成更新文件保存：{error}"))?;
    fs::write(&checksum_path, checksum).map_err(|error| format!("无法保存校验记录：{error}"))?;
    Ok(actual)
}

fn parse_sha256(content: &[u8], expected_name: &str) -> Option<String> {
    let text = std::str::from_utf8(content).ok()?.trim();
    let mut fields = text.split_whitespace();
    let hash = fields.next()?;
    let file_name = fields.next()?.trim_start_matches('*');
    if fields.next().is_some()
        || hash.len() != 64
        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        || file_name != expected_name
    {
        return None;
    }
    Some(hash.to_ascii_lowercase())
}

fn launch_cached_update(snapshot: &Arc<Mutex<UpdateSnapshot>>, owner: isize) {
    let (path, expected_hash) = {
        let mut state = snapshot.lock().unwrap();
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
                state.status = format!("更新文件验证失败：{error}。请重新检查更新。",);
                drop(state);
                notify_owner(owner);
                return;
            }
        }
    };
    notify_owner(owner);

    if !file_sha256(&path).is_ok_and(|hash| sha256_matches(&hash, &expected_hash)) {
        let mut state = snapshot.lock().unwrap();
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
    let mut state = snapshot.lock().unwrap();
    state.launching = false;
    match result {
        Ok(_) => state.status = "更新程序已启动；请完成可能出现的 Windows 管理员确认。".into(),
        Err(error) => state.status = format!("无法启动更新程序：{error}。请重试。"),
    }
    drop(state);
    notify_owner(owner);
}

fn verified_cached_setup(state: &UpdateSnapshot) -> Result<PathBuf, String> {
    let version =
        stable_release_version(&state.release_tag).ok_or_else(|| "更新版本标签无效".to_string())?;
    if version.to_string() != state.latest_version {
        return Err("缓存的更新版本信息不一致".into());
    }
    let directory = updates_directory().ok_or_else(|| "更新缓存目录不可用".to_string())?;
    let path = directory.join(format!("Glide-Dock-{}-Setup.exe", state.release_tag));
    if !path.is_file() {
        return Err("缓存中找不到安装程序".into());
    }
    Ok(path)
}

fn load_snapshot() -> UpdateSnapshot {
    let mut snapshot: UpdateSnapshot = state_path()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    snapshot.last_check_text = format_last_checked(snapshot.last_checked, unix_now());
    snapshot
}

fn save_snapshot(path: &Path, state: &UpdateSnapshot) {
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(state) else {
        return;
    };
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if fs::write(&temporary, bytes).is_ok() && fs::rename(&temporary, path).is_err() {
        let _ = fs::remove_file(path);
        let _ = fs::rename(&temporary, path);
    }
}

fn state_path() -> Option<PathBuf> {
    Some(updates_directory()?.join("state.json"))
}

fn updates_directory() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(PathBuf::from(local).join("Glide-Dock").join("Updates"))
}

fn registered_running_install() -> Option<String> {
    let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
    let roots = [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER];
    for root in roots {
        for key_path in [INSTALL_KEY, LEGACY_INSTALL_KEY] {
            let Ok(Some(key)) = Key::open(root, key_path, KEY_QUERY_VALUE) else {
                continue;
            };
            let Ok(Some(directory)) = key.text("InstallLocation") else {
                continue;
            };
            let installed_exe = PathBuf::from(&directory).join("glide-dock.exe");
            if installed_exe
                .canonicalize()
                .is_ok_and(|registered| registered == executable)
                && key.text("DisplayVersion").ok().flatten().is_some()
            {
                return Some(directory);
            }
        }
    }
    None
}

#[cfg(test)]
fn should_check(last_checked: u64, now: u64) -> bool {
    should_check_for_interval(last_checked, now, 24)
}

fn should_check_for_interval(last_checked: u64, now: u64, interval_hours: u32) -> bool {
    let hours = normalize_interval_hours(interval_hours);
    if hours == 0 {
        return false;
    }
    let interval_secs = u64::from(hours) * 3600;
    last_checked == 0 || now < last_checked || now - last_checked >= interval_secs
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn notify_owner(owner: isize) {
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

fn source_index(source: Source) -> usize {
    match source {
        Source::Cnb => 0,
        Source::Github => 1,
    }
}

fn set_source_status(snapshot: &Arc<Mutex<UpdateSnapshot>>, source: Source, message: &str) {
    set_source_status_locked(&mut snapshot.lock().unwrap(), source, message);
}

fn set_source_status_locked(snapshot: &mut UpdateSnapshot, source: Source, message: &str) {
    let status = format!("{}：{message}", source.label());
    match source {
        Source::Cnb => snapshot.cnb_status = status,
        Source::Github => snapshot.github_status = status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn candidate(source: Source, version: &str, elapsed_ms: u64) -> ReleaseCandidate {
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
            Err((Source::Cnb, "模拟请求超时".into())),
            Ok(Some(candidate(Source::Github, "1.3.0", 100))),
        );
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].source, Source::Github);
    }

    #[test]
    fn selects_newest_version_without_downgrading_and_prefers_faster_equal_source() {
        let candidates = vec![
            candidate(Source::Github, "1.2.0", 20),
            candidate(Source::Cnb, "1.3.0", 40),
            candidate(Source::Github, "1.3.0", 10),
        ];
        let selected = candidates_for_latest(candidates.clone(), &Version::new(1, 2, 9));
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].source, Source::Github);
        assert_eq!(selected[0].version, Version::new(1, 3, 0));
        assert!(candidates_for_latest(candidates, &Version::new(1, 3, 0)).is_empty());
    }

    #[test]
    fn download_failure_falls_back_to_other_source() {
        let mut candidates = vec![candidate(Source::Cnb, "1.3.0", 5)];
        add_origin_fallback(&mut candidates, Version::new(1, 3, 0), "v1.3.0");
        assert_eq!(candidates[1].source, Source::Github);
        let mut attempted = Vec::new();
        let result = download_with_fallback(&candidates, |item| {
            attempted.push(item.source);
            if item.source == Source::Cnb {
                Err("模拟下载超时".into())
            } else {
                Ok("verified".into())
            }
        })
        .unwrap();
        assert_eq!(attempted, [Source::Cnb, Source::Github]);
        assert_eq!(result.0.source, Source::Github);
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
            Source::Github,
            &release_json("v1.2.3", false, false),
            Duration::from_millis(10),
        )
        .unwrap()
        .unwrap();
        assert_eq!(candidate.version, Version::new(1, 2, 3));
        assert_eq!(candidate.notes, "release notes");
        assert!(
            parse_candidate(
                Source::Github,
                &release_json("v1.2.3-beta.1", false, true),
                Duration::ZERO
            )
            .unwrap()
            .is_none()
        );
        let missing_asset = serde_json::json!({"tag_name":"v1.2.3", "assets":[]}).to_string();
        assert!(parse_candidate(Source::Github, missing_asset.as_bytes(), Duration::ZERO).is_err());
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
        let latest =
            parse_latest_candidates(Source::Cnb, releases.to_string().as_bytes(), Duration::ZERO)
                .unwrap()
                .unwrap();
        assert_eq!(latest.version, Version::new(1, 3, 0));
    }

    #[test]
    fn cnb_release_list_can_be_read_from_data_wrapper() {
        let release: serde_json::Value =
            serde_json::from_slice(&release_json("v1.2.3", false, false)).unwrap();
        let wrapped = serde_json::json!({"data": {"releases": [release]}});
        let latest =
            parse_latest_candidates(Source::Cnb, wrapped.to_string().as_bytes(), Duration::ZERO)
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
        let latest = parse_latest_candidates(Source::Cnb, html.as_bytes(), Duration::ZERO)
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
            candidate(Source::Github, "1.3.0", 120),
            candidate(Source::Cnb, "1.3.0", 280),
        ];
        // Smart mode favors CNB when within the 350ms domestic advantage window.
        order_candidates_by_route(&mut candidates, "smart");
        assert_eq!(candidates[0].source, Source::Cnb);
        assert_eq!(candidates[1].source, Source::Github);

        // Explicit GitHub mode puts GitHub first and CNB as fallback.
        order_candidates_by_route(&mut candidates, "github");
        assert_eq!(candidates[0].source, Source::Github);
        assert_eq!(candidates[1].source, Source::Cnb);

        // Explicit CNB mode puts CNB first and GitHub as fallback.
        order_candidates_by_route(&mut candidates, "cnb");
        assert_eq!(candidates[0].source, Source::Cnb);
        assert_eq!(candidates[1].source, Source::Github);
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
            route_mode: "smart".into(),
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
            split_https_url(&Source::Cnb.latest_url()).unwrap(),
            ("cnb.cool", "/won114514/Glide-Dock/-/releases")
        );
        assert_eq!(
            split_https_url(&Source::Github.latest_url()).unwrap(),
            (
                "api.github.com",
                "/repos/won114514/Glide-Dock/releases/latest"
            )
        );
        assert_eq!(
            split_https_url(&Source::Cnb.asset_url("v1.2.3", "file.exe")).unwrap(),
            (
                "cnb.cool",
                "/won114514/Glide-Dock/-/releases/download/v1.2.3/file.exe"
            )
        );
        assert_eq!(
            split_https_url(&Source::Github.asset_url("v1.2.3", "file.exe")).unwrap(),
            (
                "github.com",
                "/won114514/Glide-Dock/releases/download/v1.2.3/file.exe"
            )
        );
        assert!(split_https_url("http://github.com/evil.exe").is_err());
        assert!(split_https_url("https://attacker.invalid/file.exe").is_err());
    }
}
