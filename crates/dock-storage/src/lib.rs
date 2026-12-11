//! Glide-Dock configuration persistence.
//!
//! Responsibilities:
//! * locate `%APPDATA%\Glide-Dock\config.json`
//! * load with recovery from corrupted JSON (backup + defaults)
//! * migrate old schema versions by editing `serde_json::Value` only
//! * save atomically (temp file + flush + replace)

#![warn(missing_docs)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dock_core::{CONFIG_VERSION, DockConfig};
use serde_json::Value;

/// Distinguishes concurrent/temporal save temp files within one process.
static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Maximum number of `config.json.corrupt-*.json` recovery backups retained.
const MAX_CORRUPT_BACKUPS: usize = 3;

/// Whether a failed rename is worth another attempt rather than a guaranteed repeat.
///
/// `ERROR_ACCESS_DENIED` (5), `ERROR_SHARING_VIOLATION` (32) and `ERROR_LOCK_VIOLATION`
/// (33) clear once the other handle closes; anything else (missing parent, read-only
/// volume) will not change within the backoff window.
fn is_transient_rename_failure(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::PermissionDenied)
        || matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Errors that can escape a load/save operation.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// Filesystem operation failed.
    #[error("I/O error on {path}: {source}")]
    Io {
        /// Path involved in the failure.
        path: PathBuf,
        /// Underlying OS error, preserved so callers can branch on [`std::io::ErrorKind`].
        #[source]
        source: std::io::Error,
    },
    /// The configuration root was not a JSON object.
    #[error("configuration root must be a JSON object")]
    NotAnObject,
    /// Serialization failed.
    #[error("failed to serialize configuration: {0}")]
    Serialize(String),
    /// A newer version cannot be migrated.
    #[error("configuration version {0} is newer than this build")]
    UnsupportedVersion(u32),
}

/// Result of loading the configuration.
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    /// Loaded (and normalized) configuration.
    pub config: DockConfig,
    /// Non fatal problems, already logged.
    pub warnings: Vec<String>,
    /// Backup created for a corrupt file.
    pub backup: Option<PathBuf>,
    /// `true` when the file came from a newer build and must not be written.
    pub read_only: bool,
    /// `true` when a migration was applied in memory.
    pub migrated: bool,
}

/// A configuration file handle.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    /// Creates a store for an explicit file path.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Creates a store at `%APPDATA%\Glide-Dock\config.json`.
    #[must_use]
    pub fn default_location() -> Self {
        Self::new(config_dir().join("config.json"))
    }

    /// Path of the configuration file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Directory containing the configuration file.
    #[must_use]
    pub fn directory(&self) -> PathBuf {
        self.path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    }

    /// Loads the configuration, repairing and backing up as needed.
    ///
    /// Missing files yield the default configuration. Corrupt files are copied
    /// to `config.corrupt-<unix>.json` and replaced in memory by defaults.
    pub fn load(&self) -> Result<LoadOutcome, StorageError> {
        let mut warnings = Vec::new();
        if !self.path.exists() {
            return Ok(LoadOutcome {
                config: DockConfig::default(),
                warnings,
                backup: None,
                read_only: false,
                migrated: false,
            });
        }

        let bytes = fs::read(&self.path).map_err(|error| StorageError::Io {
            path: self.path.clone(),
            source: error,
        })?;

        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                let message = format!("config.json is not valid JSON: {error}");
                tracing::error!(path = %self.path.display(), %error, "configuration is corrupt");
                warnings.push(message);
                let backup = self.backup_corrupt().ok();
                if let Some(path) = &backup {
                    warnings.push(format!("corrupt file backed up to {}", path.display()));
                }
                return Ok(LoadOutcome {
                    config: DockConfig::default(),
                    warnings,
                    backup,
                    read_only: false,
                    migrated: false,
                });
            }
        };

        let version = match value.get("version") {
            None => 0,
            Some(Value::Number(number)) => match number.as_u64() {
                Some(version) if version <= u64::from(u32::MAX) => version as u32,
                _ => {
                    // A non-integer or absurd version is not safe to migrate;
                    // treat the file like a future version and keep it intact.
                    let message =
                        "config.json has a non-integer version; opening read-only".to_string();
                    tracing::warn!(path = %self.path.display(), "configuration version is invalid");
                    warnings.push(message);
                    let config = parse_ignoring_version(&value);
                    return Ok(LoadOutcome {
                        config,
                        warnings,
                        backup: None,
                        read_only: true,
                        migrated: false,
                    });
                }
            },
            Some(_) => {
                let message =
                    "config.json has a non-integer version; opening read-only".to_string();
                tracing::warn!(path = %self.path.display(), "configuration version is invalid");
                warnings.push(message);
                let config = parse_ignoring_version(&value);
                return Ok(LoadOutcome {
                    config,
                    warnings,
                    backup: None,
                    read_only: true,
                    migrated: false,
                });
            }
        };

        if !value.is_object() {
            let message = "config.json root is not a JSON object".to_string();
            tracing::error!(path = %self.path.display(), "configuration is invalid");
            warnings.push(message);
            let backup = self.backup_corrupt().ok();
            if let Some(path) = &backup {
                warnings.push(format!("invalid file backed up to {}", path.display()));
            }
            return Ok(LoadOutcome {
                config: DockConfig::default(),
                warnings,
                backup,
                read_only: false,
                migrated: false,
            });
        }

        if version > CONFIG_VERSION {
            let mut config: DockConfig = match serde_json::from_value(value.clone()) {
                Ok(config) => config,
                Err(error) => {
                    warnings.push(format!(
                        "configuration from a newer build also has an invalid structure: {error}"
                    ));
                    DockConfig::default()
                }
            };
            config.normalize();
            tracing::warn!(version, "configuration is from a newer build; read-only");
            warnings.push(format!(
                "configuration version {version} is newer than supported version \
                 {CONFIG_VERSION}; changes will not be saved"
            ));
            return Ok(LoadOutcome {
                config,
                warnings,
                backup: None,
                read_only: true,
                migrated: false,
            });
        }

        let migrated = version < CONFIG_VERSION;
        let migrated_value = if migrated {
            migrate_value(value, version)?
        } else {
            value
        };

        let mut config: DockConfig = match serde_json::from_value(migrated_value) {
            Ok(config) => config,
            Err(error) => {
                // A structurally broken but syntactically valid file is backed up
                // and opened READ-ONLY: writing defaults back would permanently
                // erase the user's recoverable items and settings.
                let message = format!(
                    "config.json has an invalid structure: {error}; opened read-only to protect the original file"
                );
                tracing::error!(path = %self.path.display(), %error, "configuration is invalid");
                warnings.push(message);
                let backup = self.backup_corrupt().ok();
                if let Some(path) = &backup {
                    warnings.push(format!("invalid file backed up to {}", path.display()));
                }
                return Ok(LoadOutcome {
                    config: DockConfig::default(),
                    warnings,
                    backup,
                    read_only: true,
                    migrated: false,
                });
            }
        };
        config.normalize();

        Ok(LoadOutcome {
            config,
            warnings,
            backup: None,
            read_only: false,
            migrated,
        })
    }

    /// Writes the configuration atomically.
    ///
    /// The temporary file lives in the same directory as the target so the
    /// rename stays on one volume and is atomic.
    pub fn save(&self, config: &DockConfig) -> Result<(), StorageError> {
        let directory = self.directory();
        fs::create_dir_all(&directory).map_err(|error| StorageError::Io {
            path: directory.clone(),
            source: error,
        })?;

        let mut bytes = serde_json::to_vec_pretty(config)
            .map_err(|error| StorageError::Serialize(error.to_string()))?;
        bytes.push(b'\n');

        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_path = self
            .path
            .with_extension(format!("json.{}-{seq}.tmp", std::process::id()));
        {
            let mut file = fs::File::create(&temp_path).map_err(|error| StorageError::Io {
                path: temp_path.clone(),
                source: error,
            })?;
            file.write_all(&bytes).map_err(|error| StorageError::Io {
                path: temp_path.clone(),
                source: error,
            })?;
            file.sync_all().map_err(|error| StorageError::Io {
                path: temp_path.clone(),
                source: error,
            })?;
        }

        // Keep a single rolling backup of the last good config for manual rollback.
        if self.path.is_file() {
            let _ = fs::copy(&self.path, self.path.with_extension("json.bak"));
        }

        // Windows rename can transiently fail while AV/editors/OneDrive hold the
        // target; retry briefly. On final failure keep the temp file so the bytes
        // already written stay recoverable instead of being deleted.
        let mut last_error = None;
        for attempt in 0..3u64 {
            match fs::rename(&temp_path, &self.path) {
                Ok(()) => {
                    last_error = None;
                    break;
                }
                Err(error) => {
                    let retryable = is_transient_rename_failure(&error);
                    last_error = Some(error);
                    if !retryable {
                        break;
                    }
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(20 * (attempt + 1)));
                    }
                }
            }
        }
        if let Some(source) = last_error {
            return Err(StorageError::Io {
                path: self.path.clone(),
                source,
            });
        }

        tracing::info!(
            path = %self.path.display(),
            bytes = bytes.len(),
            items = config.items.len(),
            version = config.version,
            "configuration saved"
        );
        Ok(())
    }

    /// Copies the current file to `config.json.corrupt-<unix_ms>.json` and prunes
    /// older recovery backups beyond [`MAX_CORRUPT_BACKUPS`].
    fn backup_corrupt(&self) -> Result<PathBuf, StorageError> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config.json");
        let directory = self.directory();
        let backup = directory.join(format!("{file_name}.corrupt-{stamp}.json"));
        fs::copy(&self.path, &backup).map_err(|error| StorageError::Io {
            path: backup.clone(),
            source: error,
        })?;

        let prefix = format!("{file_name}.corrupt-");
        let mut backups: Vec<PathBuf> = fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".json"))
            })
            .collect();
        // Names embed a millisecond stamp, so lexical order is chronological.
        backups.sort();
        for old in backups
            .iter()
            .take(backups.len().saturating_sub(MAX_CORRUPT_BACKUPS))
        {
            let _ = fs::remove_file(old);
        }
        Ok(backup)
    }
}

/// Returns `%APPDATA%\Glide-Dock`, falling back to the current directory.
#[must_use]
pub fn config_dir() -> PathBuf {
    if let Ok(app_data) = std::env::var("APPDATA")
        && !app_data.trim().is_empty()
    {
        return PathBuf::from(app_data).join("Glide-Dock");
    }
    PathBuf::from("Glide-Dock")
}

fn local_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("Glide-Dock");
    }
    config_dir()
}

/// Maximum number of per-session log files retained under `%LOCALAPPDATA%\Glide-Dock\logs`.
pub const MAX_RETAINED_LOG_SESSIONS: usize = 5;

/// Hard maximum byte size per per-session log file (2 MiB).
pub const MAX_LOG_SESSION_BYTES: usize = 2 * 1024 * 1024;

/// Returns `%LOCALAPPDATA%\Glide-Dock\logs`, falling back to the config dir.
#[must_use]
pub fn log_dir() -> PathBuf {
    local_data_dir().join("logs")
}

/// Returns `true` when `path` matches a rotated session log filename (`glide-dock-*.log`).
#[must_use]
pub fn is_session_log_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with("glide-dock-") && name.ends_with(".log")
}

/// Lists rotated session log files in `dir` ordered newest-first.
#[must_use]
pub fn list_session_log_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, String, PathBuf)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_session_log_file(path))
        .map(|path| {
            let modified = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            (modified, name, path)
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    files.into_iter().map(|(_, _, path)| path).collect()
}

/// Keeps at most `keep` most recent session logs in `dir` and removes older files.
///
/// Also cleans up legacy unbounded `glide-dock.log` once session-rotated logs exist.
pub fn prune_session_logs(dir: &Path, keep: usize) {
    let files = list_session_log_files(dir);
    for old in files.iter().skip(keep) {
        let _ = fs::remove_file(old);
    }
    let legacy = dir.join("glide-dock.log");
    if legacy.is_file() {
        let too_big = fs::metadata(&legacy).is_ok_and(|m| m.len() > MAX_LOG_SESSION_BYTES as u64);
        if too_big || !files.is_empty() {
            let _ = fs::remove_file(legacy);
        }
    }
}

/// Returns `%LOCALAPPDATA%\Glide-Dock\icon-cache`, falling back to the config dir.
#[must_use]
pub fn icon_cache_dir() -> PathBuf {
    local_data_dir().join("icon-cache")
}

/// Parses a configuration whose `version` field is unusable, preserving every
/// other field. The in-memory version is normalized to the current schema; the
/// file itself is never written because the load is read-only.
fn parse_ignoring_version(value: &Value) -> DockConfig {
    let mut sanitized = value.clone();
    if let Some(object) = sanitized.as_object_mut() {
        object.remove("version");
    }
    let mut config: DockConfig = serde_json::from_value(sanitized).unwrap_or_default();
    config.version = CONFIG_VERSION;
    config.normalize();
    config
}

/// Applies the migration chain to a JSON value.
///
/// Migrations never deserialize into the strongly typed model, so unknown
/// fields written by other builds survive the round trip.
fn migrate_value(mut value: Value, from: u32) -> Result<Value, StorageError> {
    let Some(object) = value.as_object_mut() else {
        return Err(StorageError::NotAnObject);
    };

    let mut version = from;
    while version < CONFIG_VERSION {
        match version {
            0 => migrate_v0_to_v1(object),
            1 => migrate_v1_to_v2(object),
            2 => migrate_v2_to_v3(object),
            3 => migrate_v3_to_v4(object),
            other => return Err(StorageError::UnsupportedVersion(other)),
        }
        version += 1;
        object.insert("version".to_string(), Value::from(version));
    }
    Ok(value)
}

fn migrate_v0_to_v1(object: &mut serde_json::Map<String, Value>) {
    object
        .entry("monitor".to_string())
        .or_insert_with(|| serde_json::json!({ "display_id": "", "offset": 0.0 }));

    if !object.contains_key("next_item_id") {
        let max_id = object
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("id").and_then(Value::as_u64))
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        object.insert(
            "next_item_id".to_string(),
            Value::from(max_id.min(u64::from(u32::MAX)).saturating_add(1)),
        );
    }

    if let Some(items) = object.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(kind) = item.get_mut("kind")
                && let Some(text) = kind.as_str()
            {
                let lowered = text.to_ascii_lowercase();
                *kind = Value::from(lowered);
            }
        }
    }
}

/// Moves the v1 spring/magnification numbers into the v2 `motion` section.
///
/// Unknown fields are preserved. If a `motion` object already exists (for
/// example a hand-edited file) it wins over the derived defaults.
fn migrate_v1_to_v2(object: &mut serde_json::Map<String, Value>) {
    let mut factor = 1.35_f64;
    let mut range = 2.6_f64;
    let mut stiffness = 560.0_f64;
    let mut damping = 0.72_f64;

    if let Some(behavior) = object.get_mut("behavior").and_then(Value::as_object_mut) {
        if let Some(value) = behavior.remove("magnification_factor") {
            factor = value.as_f64().unwrap_or(factor);
        }
        if let Some(value) = behavior.remove("magnification_range") {
            range = value.as_f64().unwrap_or(range);
        }
        if let Some(value) = behavior.remove("stiffness") {
            stiffness = value.as_f64().unwrap_or(stiffness);
        }
        if let Some(value) = behavior.remove("damping") {
            damping = value.as_f64().unwrap_or(damping);
        }
    }

    let zeta = damping.clamp(0.35, 1.0);
    let omega = stiffness.max(1.0).sqrt();
    let hover_s = (3.912 / (zeta * omega)).clamp(0.08, 0.4);
    let hover_ms = (hover_s * 1000.0).round().clamp(80.0, 400.0) as u64;
    let elasticity = ((1.0 - zeta) / 0.4).clamp(0.0, 1.0);
    let elasticity = (elasticity * 100.0).round() / 100.0;

    object.entry("motion".to_string()).or_insert_with(|| {
        serde_json::json!({
            "enabled": true,
            "respect_reduced_motion": true,
            "hover_preset": "glide_zoom",
            "launch_preset": "glide_launch",
            "max_scale": factor.clamp(1.05, 3.5),
            "range_slots": range.clamp(0.5, 8.0),
            "hover_ms": hover_ms,
            "elasticity": elasticity,
        })
    });
}

/// v2 → v3 adds explicit launch types. Items without `launch_type` default to
/// `auto`; `DockConfig::normalize` resolves them from their target/shortcut.
fn migrate_v2_to_v3(_object: &mut serde_json::Map<String, Value>) {}

/// v3 → v4 replaces boolean `appearance.frosted_glass` with enum
/// `appearance.background_style` while preserving unknown fields.
fn migrate_v3_to_v4(object: &mut serde_json::Map<String, Value>) {
    let Some(appearance) = object.get_mut("appearance").and_then(Value::as_object_mut) else {
        return;
    };
    let legacy_frosted = appearance.remove("frosted_glass");
    if !appearance.contains_key("background_style") {
        let style = match legacy_frosted.as_ref().and_then(Value::as_bool) {
            Some(false) => "translucent",
            Some(true) | None => "frosted",
        };
        appearance.insert("background_style".to_string(), Value::from(style));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::{BackgroundStyle, DockItem, ItemKind, LaunchType};

    fn temp_store(name: &str) -> (ConfigStore, PathBuf) {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        // Keep test files inside the workspace so restrictive build sandboxes
        // (which deny writes to %TEMP%) can still run the suite.
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-data");
        let dir = base.join(format!("glide-dock-test-{name}-{unique}"));
        let _ = fs::remove_dir_all(&dir);
        let store = ConfigStore::new(dir.join("config.json"));
        (store, dir)
    }

    #[test]
    fn missing_file_yields_defaults() {
        let (store, dir) = temp_store("missing");
        let outcome = store.load().expect("load");
        assert!(outcome.config.items.is_empty());
        assert!(!outcome.read_only);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_and_load_round_trip() {
        let (store, dir) = temp_store("roundtrip");
        let mut config = DockConfig::default();
        let id = config.allocate_id();
        config.items.push(DockItem {
            id,
            kind: ItemKind::Application,
            display_name: "Editor".into(),
            target_path: "C:\\Tools\\editor.exe".into(),
            ..DockItem::default()
        });
        store.save(&config).expect("save");

        let outcome = store.load().expect("load");
        assert_eq!(outcome.config.items.len(), 1);
        assert_eq!(outcome.config.items[0].display_name, "Editor");
        assert!(!outcome.migrated);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_json_is_backed_up() {
        let (store, dir) = temp_store("corrupt");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(store.path(), b"{ not json").expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.config.items.is_empty());
        assert!(outcome.backup.is_some());
        assert!(outcome.backup.as_ref().expect("backup").exists());
        assert!(
            fs::read_dir(&dir)
                .expect("dir")
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().contains("corrupt"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn future_version_is_read_only() {
        let (store, dir) = temp_store("future");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{ "version": 99, "items": [], "appearance": { "icon_size": 64.0 } }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.read_only);
        assert_eq!(outcome.config.appearance.icon_size, 64.0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn non_integer_version_is_read_only() {
        let (store, dir) = temp_store("bad-version");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{ "version": "2", "items": [], "appearance": { "icon_size": 64.0 } }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.read_only);
        assert_eq!(outcome.config.appearance.icon_size, 64.0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v2_items_get_launch_types_on_load() {
        let (store, dir) = temp_store("launch-types");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "version": 2,
                "items": [
                    { "id": 1, "kind": "application", "display_name": "Notepad",
                      "target_path": "C:\\Windows\\notepad.exe" },
                    { "id": 2, "kind": "application", "display_name": "Calculator",
                      "target_path": "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App" }
                ]
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert_eq!(outcome.config.version, CONFIG_VERSION);
        assert_eq!(outcome.config.items[0].launch_type, LaunchType::Exe);
        assert_eq!(outcome.config.items[1].launch_type, LaunchType::PackagedApp);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn version_zero_migrates() {
        let (store, dir) = temp_store("migrate");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "items": [
                    { "id": 7, "kind": "Application", "display_name": "App",
                      "target_path": "C:\\app.exe" }
                ]
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert_eq!(outcome.config.version, CONFIG_VERSION);
        assert_eq!(outcome.config.items.len(), 1);
        assert_eq!(outcome.config.items[0].kind, ItemKind::Application);
        assert_eq!(outcome.config.next_item_id, 8);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn partial_fields_do_not_fail() {
        let (store, dir) = temp_store("partial");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{ "version": 1, "items": [ { "id": 1 } ] }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(
            outcome.config.items.is_empty(),
            "pathless items are dropped"
        );
        assert!(!outcome.read_only);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn non_object_root_is_recovered() {
        let (store, dir) = temp_store("array-root");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(store.path(), br#"[1, 2, 3]"#).expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.config.items.is_empty());
        assert!(outcome.backup.is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn config_file_is_pretty_printed() {
        let (store, dir) = temp_store("pretty");
        store.save(&DockConfig::default()).expect("save");
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(text.contains("\"version\": 4"));
        assert!(text.ends_with('\n'));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v1_motion_fields_move_into_motion_section() {
        let (store, dir) = temp_store("migrate-motion");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "version": 1,
                "behavior": {
                    "magnification": true,
                    "magnification_factor": 1.60,
                    "magnification_range": 3.2,
                    "stiffness": 760.0,
                    "damping": 0.58,
                    "launch_animation": true,
                    "show_tooltips": true,
                    "custom_flag": 7
                },
                "items": []
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert_eq!(outcome.config.version, CONFIG_VERSION);
        assert!((outcome.config.motion.max_scale - 1.60).abs() < 0.001);
        assert!((outcome.config.motion.range_slots - 3.2).abs() < 0.001);
        assert_eq!(outcome.config.motion.hover_preset.id(), "glide_zoom");
        assert_eq!(outcome.config.motion.launch_preset.id(), "glide_launch");
        assert!(outcome.config.motion.hover_ms >= 80);
        assert!(outcome.config.motion.elasticity > 0.9);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v1_unknown_behavior_and_motion_fields_survive_migration() {
        let (store, dir) = temp_store("migrate-unknown");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "version": 1,
                "behavior": { "custom_flag": 7 },
                "motion": { "hover_preset": "bounce", "future_field": "keep" },
                "items": []
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert_eq!(outcome.config.motion.hover_preset.id(), "bounce");
        assert_eq!(outcome.config.motion.launch_preset.id(), "glide_launch");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unknown_motion_preset_falls_back_to_default() {
        let (store, dir) = temp_store("unknown-preset");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{ "version": 2, "motion": { "hover_preset": "disco", "launch_preset": "moon" }, "items": [] }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert_eq!(outcome.config.motion.hover_preset.id(), "glide_zoom");
        assert_eq!(outcome.config.motion.launch_preset.id(), "glide_launch");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v3_frosted_glass_migrates_to_v4_background_style() {
        let (store, dir) = temp_store("migrate-v3-v4");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "version": 3,
                "appearance": { "frosted_glass": false, "custom_appearance": 42 },
                "items": []
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert_eq!(outcome.config.version, CONFIG_VERSION);
        assert_eq!(
            outcome.config.appearance.background_style,
            BackgroundStyle::Translucent
        );

        let migrated = migrate_value(
            serde_json::json!({
                "version": 3,
                "appearance": { "frosted_glass": false, "custom_appearance": 42 },
                "items": []
            }),
            3,
        )
        .expect("migrate_value");
        assert_eq!(migrated["version"], 4);
        assert_eq!(migrated["appearance"]["background_style"], "translucent");
        assert!(migrated["appearance"].get("frosted_glass").is_none());
        assert_eq!(migrated["appearance"]["custom_appearance"], 42);

        let kept_explicit = migrate_value(
            serde_json::json!({
                "version": 3,
                "appearance": { "frosted_glass": false, "background_style": "crystal" },
                "items": []
            }),
            3,
        )
        .expect("migrate_value with explicit background_style");
        assert_eq!(kept_explicit["appearance"]["background_style"], "crystal");
        assert!(kept_explicit["appearance"].get("frosted_glass").is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn icon_cache_dir_targets_glide_dock_icon_cache() {
        let dir = icon_cache_dir();
        assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some("icon-cache"));
        assert_eq!(
            dir.parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str()),
            Some("Glide-Dock")
        );
    }

    #[test]
    fn prune_session_logs_keeps_only_newest_files() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-data/glide-dock-prune-logs");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        for idx in 1..=7 {
            let name = format!("glide-dock-20261210-12000{idx}-100{idx}.log");
            fs::write(dir.join(name), b"line").expect("write");
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        fs::write(dir.join("glide-dock.log"), b"legacy").expect("legacy");

        prune_session_logs(&dir, MAX_RETAINED_LOG_SESSIONS);
        let kept = list_session_log_files(&dir);
        assert_eq!(kept.len(), MAX_RETAINED_LOG_SESSIONS);
        assert!(!dir.join("glide-dock.log").exists());
        assert!(
            kept[0]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("120007")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn structural_failure_is_read_only_and_backed_up() {
        let (store, dir) = temp_store("structural");
        fs::create_dir_all(&dir).expect("mkdir");
        // Valid JSON object, but `icon_size` is a string instead of a number.
        fs::write(
            store.path(),
            br#"{ "version": 4, "appearance": { "icon_size": "48" }, "items": [ { "id": 1, "target_path": "C:\\a.exe" } ] }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.read_only, "must not overwrite a recoverable config");
        assert!(outcome.backup.is_some());
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("invalid structure"))
        );
        // The original file is preserved untouched for manual recovery.
        let original = fs::read_to_string(store.path()).expect("read");
        assert!(original.contains("\"48\""));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_keeps_rolling_bak_of_previous_config() {
        let (store, dir) = temp_store("bak");
        fs::create_dir_all(&dir).expect("mkdir");
        let mut config = DockConfig::default();
        config
            .items
            .push(dock_core::DockItem::application(1, "A", "C:\\a.exe"));
        store.save(&config).expect("first save");
        config
            .items
            .push(dock_core::DockItem::application(2, "B", "C:\\b.exe"));
        store.save(&config).expect("second save");
        let bak = store.path().with_extension("json.bak");
        assert!(bak.is_file(), "rolling backup exists");
        let bak_text = fs::read_to_string(bak).expect("read bak");
        assert!(bak_text.contains("C:\\\\a.exe"));
        assert!(
            !bak_text.contains("C:\\\\b.exe"),
            "bak holds the previous good config"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_backups_are_capped() {
        let (store, dir) = temp_store("corrupt-cap");
        fs::create_dir_all(&dir).expect("mkdir");
        for stamp in 1..=6u64 {
            fs::write(
                dir.join(format!("config.json.corrupt-{stamp}.json")),
                b"old",
            )
            .expect("seed");
        }
        fs::write(store.path(), b"{ broken").expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.backup.is_some());
        let count = fs::read_dir(&dir)
            .expect("dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .count();
        assert!(count <= MAX_CORRUPT_BACKUPS, "got {count} corrupt backups");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn io_error_keeps_its_os_source() {
        let (_, dir) = temp_store("io-source");
        fs::create_dir_all(&dir).expect("mkdir");
        // A regular file standing where the config directory should be, so the
        // failing operation is deterministic instead of environment dependent.
        let blocker = dir.join("config.json");
        fs::write(&blocker, b"not a directory").expect("write blocker");
        let store = ConfigStore::new(blocker.join("nested.json"));

        let error = store
            .save(&DockConfig::default())
            .expect_err("save must fail below a file");
        let StorageError::Io { path, source } = &error else {
            panic!("unexpected variant: {error:?}");
        };
        assert_eq!(path, &blocker, "reports the path that could not be created");
        assert_ne!(
            source.kind(),
            std::io::ErrorKind::Other,
            "callers branch on a meaningful kind"
        );
        assert!(
            std::error::Error::source(&error)
                .and_then(|src| src.downcast_ref::<std::io::Error>())
                .is_some(),
            "the chain stays walkable"
        );
        assert!(error.to_string().starts_with("I/O error on "));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_transient_rename_failures_are_retryable() {
        assert!(is_transient_rename_failure(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));
        for sharing in [5, 32, 33] {
            assert!(
                is_transient_rename_failure(&std::io::Error::from_raw_os_error(sharing)),
                "os error {sharing} clears once the other handle closes"
            );
        }
        for permanent in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::InvalidInput,
            std::io::ErrorKind::StorageFull,
        ] {
            assert!(
                !is_transient_rename_failure(&std::io::Error::from(permanent)),
                "{permanent:?} will not change within the backoff window"
            );
        }
    }
}
