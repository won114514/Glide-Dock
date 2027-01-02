//! Persisted update state, cached installer validation, and install registry checks.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use dock_core::ReleaseRouteMode;
use dock_platform_windows::registry::Key;
use semver::Version;
use serde::{Deserialize, Serialize};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE};

use super::provider::stable_release_version;

pub(super) const DEFAULT_CHECK_INTERVAL_HOURS: u32 = 6;
const INSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide-Dock";
const LEGACY_INSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C6F1D7A-4B23-4D8E-9C1A-6E2F0A7B3C51}_is1";

fn default_true() -> bool {
    true
}

fn default_interval_hours() -> u32 {
    DEFAULT_CHECK_INTERVAL_HOURS
}

pub(crate) fn normalize_interval_hours(hours: u32) -> u32 {
    match hours {
        0 | 1 | 6 | 12 | 24 => hours,
        _ if hours < 3 => 1,
        _ if hours < 9 => 6,
        _ if hours < 18 => 12,
        _ => 24,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct UpdateSnapshot {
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
    #[serde(default)]
    pub route_mode: ReleaseRouteMode,
    #[serde(default)]
    pub installer_size: u64,
    #[serde(default)]
    pub has_partial: bool,
    #[serde(default)]
    pub error: String,
    pub(super) last_checked: u64,
    pub(super) release_tag: String,
    pub(super) sha256: String,
    #[serde(default)]
    pub(super) notified_version: String,
    #[serde(skip)]
    pub can_cancel: bool,
    #[serde(skip)]
    pub(super) popup_pending: bool,
    #[serde(skip)]
    pub(super) manual_popup_pending: bool,
    #[serde(skip)]
    pub(super) open_after_inflight_check: bool,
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
            route_mode: ReleaseRouteMode::default(),
            installer_size: 0,
            has_partial: false,
            error: String::new(),
            last_checked: 0,
            release_tag: String::new(),
            sha256: String::new(),
            notified_version: String::new(),
            can_cancel: false,
            popup_pending: false,
            manual_popup_pending: false,
            open_after_inflight_check: false,
        }
    }
}

pub(super) fn reconcile_loaded_snapshot(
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

    initial.can_cancel = false;
    initial.manual_popup_pending = false;
    initial.open_after_inflight_check = false;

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
        initial.installer_size = 0;
        initial.has_partial = false;
        initial.error.clear();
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
        initial.has_partial = false;
        initial.error.clear();
        initial.status = "便携运行模式不会覆盖更新；请从 GitHub 或 CNB 发布页下载新版。".into();
    } else if initial.ready && verified_cached_setup(initial).is_err() {
        initial.ready = false;
        initial.progress = 0;
        initial.has_partial = has_partial_download(&initial.release_tag);
        initial.status = "已缓存的更新文件不可用，可在更新窗口重新下载或检查更新。".into();
        dirty = true;
    } else if initial.ready
        && initial.notify_popup
        && !initial.latest_version.is_empty()
        && initial.notified_version != initial.latest_version
    {
        initial.popup_pending = true;
    } else if !initial.ready && !initial.latest_version.is_empty() {
        let partial_now = has_partial_download(&initial.release_tag);
        if initial.has_partial != partial_now {
            initial.has_partial = partial_now;
            dirty = true;
        }
        if initial.status.is_empty()
            || initial.status.contains("正在从")
            || initial.status.contains("正在同时检查")
            || initial.status.contains("下载并验证安装包")
        {
            initial.status = if partial_now {
                format!(
                    "发现新版本 v{}（已保留断点，可在更新窗口继续下载）。",
                    initial.latest_version
                )
            } else {
                format!(
                    "发现新版本 v{}，可在更新窗口中下载安装。",
                    initial.latest_version
                )
            };
            dirty = true;
        }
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

pub(super) fn has_partial_download(tag: &str) -> bool {
    if tag.is_empty() {
        return false;
    }
    let Some(dir) = updates_directory() else {
        return false;
    };
    let partial = dir.join(format!("Glide-Dock-{tag}-Setup.exe.download"));
    fs::metadata(partial).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

pub(super) fn cleanup_cached_installer(tag: &str) {
    if tag.is_empty() {
        return;
    }
    let Some(dir) = updates_directory() else {
        return;
    };
    let exe = dir.join(format!("Glide-Dock-{tag}-Setup.exe"));
    let sha = dir.join(format!("Glide-Dock-{tag}-Setup.exe.sha256"));
    let partial = dir.join(format!("Glide-Dock-{tag}-Setup.exe.download"));
    let partial_meta = dir.join(format!("Glide-Dock-{tag}-Setup.exe.download.meta.json"));
    let _ = fs::remove_file(exe);
    let _ = fs::remove_file(sha);
    let _ = fs::remove_file(partial);
    let _ = fs::remove_file(partial_meta);
}

pub(super) fn verified_cached_setup(state: &UpdateSnapshot) -> Result<PathBuf, String> {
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

pub(super) fn load_snapshot() -> UpdateSnapshot {
    let mut snapshot: UpdateSnapshot = state_path()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    snapshot.last_check_text = format_last_checked(snapshot.last_checked, unix_now());
    snapshot
}

pub(super) fn save_snapshot(path: &Path, state: &UpdateSnapshot) {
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

pub(super) fn state_path() -> Option<PathBuf> {
    Some(updates_directory()?.join("state.json"))
}

// Even a synthetic UpdateService can persist notification state and clean up
// downloaded installers. Keep every unit-test path outside the user's cache.
#[cfg(test)]
pub(super) fn updates_directory() -> Option<PathBuf> {
    Some(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()?
            .join("target")
            .join("test-data")
            .join(format!("update-service-{}", std::process::id())),
    )
}

#[cfg(not(test))]
pub(super) fn updates_directory() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(PathBuf::from(local).join("Glide-Dock").join("Updates"))
}

pub(super) fn registered_running_install() -> Option<String> {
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

pub(super) fn should_check_for_interval(last_checked: u64, now: u64, interval_hours: u32) -> bool {
    let hours = normalize_interval_hours(interval_hours);
    if hours == 0 {
        return false;
    }
    let interval_secs = u64::from(hours) * 3600;
    last_checked == 0 || now < last_checked || now - last_checked >= interval_secs
}

pub(super) fn format_last_checked(last_checked: u64, now: u64) -> String {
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

pub(super) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
