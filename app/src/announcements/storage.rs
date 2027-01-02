//! Persisted announcement state, local cache, read/dismiss tracking, and formatting helpers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use dock_core::{AnnouncementFeed, DistributionChannel, ReleaseRouteMode};
use dock_platform_windows::registry::Key;
use serde::{Deserialize, Serialize};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE};

/// Maximum number of read or dismissed announcement IDs persisted locally.
pub(super) const MAX_TRACKED_IDS: usize = 200;

const INSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide-Dock";
const LEGACY_INSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C6F1D7A-4B23-4D8E-9C1A-6E2F0A7B3C51}_is1";

/// Persisted local state for official announcements (zero telemetry, local only).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct AnnouncementState {
    pub enabled: bool,
    pub popup_enabled: bool,
    pub route_mode: ReleaseRouteMode,
    pub last_checked: u64,
    pub source: String,
    pub error: String,
    pub cached_feed: Option<AnnouncementFeed>,
    pub read_ids: Vec<String>,
    pub dismissed_ids: Vec<String>,
    pub snoozed_until: BTreeMap<String, u64>,
}

impl Default for AnnouncementState {
    fn default() -> Self {
        Self {
            enabled: true,
            popup_enabled: true,
            route_mode: ReleaseRouteMode::default(),
            last_checked: 0,
            source: String::new(),
            error: String::new(),
            cached_feed: None,
            read_ids: Vec::new(),
            dismissed_ids: Vec::new(),
            snoozed_until: BTreeMap::new(),
        }
    }
}

impl AnnouncementState {
    /// Returns a fresh state honoring the caller's initial route mode.
    pub(super) fn with_route(route_mode: ReleaseRouteMode) -> Self {
        Self {
            route_mode,
            ..Self::default()
        }
    }
}

/// Resolves `%LOCALAPPDATA%\Glide-Dock\announcements-state.json`.
pub(super) fn state_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(local)
            .join("Glide-Dock")
            .join("announcements-state.json"),
    )
}

pub(super) fn load_state(path: &Path) -> AnnouncementState {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AnnouncementState>(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn save_state(path: &Path, state: &AnnouncementState) {
    let Some(parent) = path.parent() else {
        return;
    };
    if !parent.as_os_str().is_empty() && fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(state) else {
        return;
    };
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        let _ = fs::rename(&tmp, path);
    }
}

/// Appends `id` while keeping the tracked list bounded to [`MAX_TRACKED_IDS`].
pub(super) fn push_bounded_id(list: &mut Vec<String>, id: &str) -> bool {
    if id.is_empty() || list.iter().any(|existing| existing == id) {
        return false;
    }
    list.push(id.to_string());
    if list.len() > MAX_TRACKED_IDS {
        let overflow = list.len() - MAX_TRACKED_IDS;
        list.drain(..overflow);
    }
    true
}

/// Removes expired snooze timestamps from `snoozed_until`.
pub(super) fn prune_expired_snoozes(snoozed: &mut BTreeMap<String, u64>, now: u64) -> bool {
    let before = snoozed.len();
    snoozed.retain(|_, &mut until| until > now);
    snoozed.len() != before
}

/// Detects the active desktop distribution channel for announcement targeting.
pub(super) fn detect_distribution_channel() -> DistributionChannel {
    if cfg!(feature = "store") {
        return DistributionChannel::Store;
    }
    if registered_running_install() {
        DistributionChannel::Installer
    } else {
        DistributionChannel::Portable
    }
}

fn registered_running_install() -> bool {
    let Ok(executable) = std::env::current_exe().and_then(|p| p.canonicalize()) else {
        return false;
    };
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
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
                return true;
            }
        }
    }
    false
}

/// Formats UTC Unix seconds as `YYYY-MM-DD`.
pub(super) fn format_utc_date(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant's proleptic Gregorian `civil_from_days` relative to 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("target")
            .join("test-data")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_announcement_preferences_use_state_defaults() {
        let state: AnnouncementState = serde_json::from_str("{}").unwrap();
        assert!(state.enabled && state.popup_enabled);
    }

    #[test]
    fn saves_loads_and_bounds_tracked_ids() {
        let dir = test_dir("glide-announcements-storage");
        let path = dir.join("announcements-state.json");

        let mut state = AnnouncementState::default();
        for idx in 0..(MAX_TRACKED_IDS + 5) {
            assert!(push_bounded_id(&mut state.read_ids, &format!("id-{idx}")));
        }
        assert_eq!(state.read_ids.len(), MAX_TRACKED_IDS);
        assert!(!push_bounded_id(&mut state.read_ids, "id-204"));
        assert_eq!(state.read_ids[0], "id-5");

        state.snoozed_until.insert("old".into(), 10);
        state.snoozed_until.insert("future".into(), 200);
        assert!(prune_expired_snoozes(&mut state.snoozed_until, 100));
        assert!(!state.snoozed_until.contains_key("old"));
        assert!(state.snoozed_until.contains_key("future"));

        save_state(&path, &state);
        let loaded = load_state(&path);
        assert_eq!(loaded.read_ids.len(), MAX_TRACKED_IDS);
        assert!(loaded.enabled);
        assert!(loaded.popup_enabled);
        assert_eq!(loaded.snoozed_until.get("future"), Some(&200));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_utc_dates_accurately() {
        assert_eq!(format_utc_date(0), "1970-01-01");
        assert_eq!(format_utc_date(1_709_209_800), "2024-02-29");
    }
}
