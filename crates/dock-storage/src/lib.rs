//! Glide-Dock configuration persistence.
//!
//! Responsibilities:
//! * locate `%APPDATA%\Glide-Dock\config.json`
//! * load with recovery from corrupted JSON (backup + defaults)
//! * migrate old schema versions by editing `serde_json::Value` only
//! * save atomically (temp file + flush + replace)

#![warn(missing_docs)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dock_core::settings_ipc::SettingsValues;
use dock_core::{CONFIG_VERSION, ConfigExportKind, ConfigExportRef, DockConfig, EXPORT_FORMAT};
use serde_json::Value;

/// Distinguishes concurrent/temporal save temp files within one process.
static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Maximum number of `config.json.corrupt-*.json` recovery backups retained.
const MAX_CORRUPT_BACKUPS: usize = 3;

/// Maximum number of `config.json.import-*.json` pre-import backups retained.
const MAX_IMPORT_BACKUPS: usize = 3;

/// Hard maximum configuration or import file size (4 MiB).
pub const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Reads a file up to `max_bytes`, failing cleanly if it exceeds the limit.
fn read_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, std::io::Error> {
    let file = fs::File::open(path)?;
    if let Ok(meta) = file.metadata()
        && meta.len() > max_bytes
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds maximum size of {max_bytes} bytes"),
        ));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds maximum size of {max_bytes} bytes"),
        ));
    }
    Ok(bytes)
}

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
    /// An export file is not a recognizable Glide-Dock configuration.
    #[error("invalid export file: {0}")]
    InvalidExport(String),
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

        let bytes =
            read_bounded(&self.path, MAX_CONFIG_FILE_BYTES).map_err(|error| StorageError::Io {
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
                    let config = parse_ignoring_version(value);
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
                let config = parse_ignoring_version(value);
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
            let mut config: DockConfig = match serde_json::from_value(value) {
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
        let bytes = bounded_json(config)?;
        self.save_bytes(config, bytes)
    }

    fn save_bytes(&self, config: &DockConfig, bytes: Vec<u8>) -> Result<(), StorageError> {
        if self.path.is_file() {
            let unchanged = fs::metadata(&self.path)
                .is_ok_and(|meta| meta.len() == bytes.len() as u64)
                && read_bounded(&self.path, MAX_CONFIG_FILE_BYTES)
                    .is_ok_and(|existing| existing == bytes);
            if unchanged {
                tracing::debug!(
                    path = %self.path.display(),
                    bytes = bytes.len(),
                    "configuration unchanged; skipped write"
                );
                return Ok(());
            }
            // Keep a single rolling backup of the last good config for manual rollback.
            let _ = fs::copy(&self.path, self.path.with_extension("json.bak"));
        }

        atomic_write(&self.path, &bytes)?;

        tracing::info!(
            path = %self.path.display(),
            bytes = bytes.len(),
            items = config.items.len(),
            version = config.version,
            "configuration saved"
        );
        Ok(())
    }

    /// Validates the normalized import before saving pending edits, taking a
    /// recovery copy, and atomically publishing the replacement.
    pub fn commit_import(
        &self,
        current: &DockConfig,
        replacement: &DockConfig,
    ) -> Result<(), StorageError> {
        let bytes = bounded_json(replacement)?;
        self.save(current)?;
        self.backup_for_import()?;
        self.save_bytes(replacement, bytes)
    }

    /// Copies the current file to `config.json.import-<unix_ms>.json` before an
    /// import overwrites it, pruning beyond [`MAX_IMPORT_BACKUPS`].
    ///
    /// The rolling `.bak` written by [`Self::save`] is deliberately not reused:
    /// the next debounced save would overwrite it and destroy the pre-import
    /// state. Returns `Ok(None)` when there is no file to back up yet.
    pub fn backup_for_import(&self) -> Result<Option<PathBuf>, StorageError> {
        if !self.path.is_file() {
            return Ok(None);
        }
        let backup = self.directory().join(format!(
            "{}.import-{}.json",
            self.file_name(),
            unix_millis()
        ));
        fs::copy(&self.path, &backup).map_err(|error| StorageError::Io {
            path: backup.clone(),
            source: error,
        })?;
        prune_backups(
            &self.directory(),
            &self.file_name(),
            "import-",
            MAX_IMPORT_BACKUPS,
        );
        Ok(Some(backup))
    }

    /// File name of the configured path, falling back to `config.json`.
    fn file_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config.json")
            .to_string()
    }

    /// Copies the current file to `config.json.corrupt-<unix_ms>.json` and prunes
    /// older recovery backups beyond [`MAX_CORRUPT_BACKUPS`].
    fn backup_corrupt(&self) -> Result<PathBuf, StorageError> {
        let file_name = self.file_name();
        let directory = self.directory();
        let backup = directory.join(format!("{file_name}.corrupt-{}.json", unix_millis()));
        fs::copy(&self.path, &backup).map_err(|error| StorageError::Io {
            path: backup.clone(),
            source: error,
        })?;
        prune_backups(&directory, &file_name, "corrupt-", MAX_CORRUPT_BACKUPS);
        Ok(backup)
    }
}

/// Serializes a configuration the way `config.json` is written on disk.
// Prefer editable JSON, but don't let indentation turn a valid config into
// a file the next launch cannot read. Validate before rotating backups.
fn bounded_json(value: &impl serde::Serialize) -> Result<Vec<u8>, StorageError> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| StorageError::Serialize(error.to_string()))?;
    if bytes.len() as u64 >= MAX_CONFIG_FILE_BYTES {
        drop(bytes);
        bytes = serde_json::to_vec(value)
            .map_err(|error| StorageError::Serialize(error.to_string()))?;
    }
    if bytes.len() as u64 > MAX_CONFIG_FILE_BYTES {
        return Err(StorageError::Serialize(
            "配置内容超过 4 MiB 大小限制，原文件已保留".into(),
        ));
    }
    if (bytes.len() as u64) < MAX_CONFIG_FILE_BYTES {
        bytes.push(b'\n');
    }
    Ok(bytes)
}

/// Writes `bytes` to `path` via a same-directory temp file, `sync_all` and an
/// atomic rename, retrying transient Windows rename failures.
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let directory = path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    fs::create_dir_all(&directory).map_err(|error| StorageError::Io {
        path: directory.clone(),
        source: error,
    })?;

    let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = path.with_extension(format!("json.{}-{seq}.tmp", std::process::id()));
    {
        let mut file = fs::File::create(&temp_path).map_err(|error| StorageError::Io {
            path: temp_path.clone(),
            source: error,
        })?;
        file.write_all(bytes).map_err(|error| StorageError::Io {
            path: temp_path.clone(),
            source: error,
        })?;
        file.sync_all().map_err(|error| StorageError::Io {
            path: temp_path.clone(),
            source: error,
        })?;
    }

    // Windows rename can transiently fail while AV/editors/OneDrive hold the
    // target; retry briefly. On final failure keep the temp file so the bytes
    // already written stay recoverable instead of being deleted.
    let mut last_error = None;
    for attempt in 0..3u64 {
        match fs::rename(&temp_path, path) {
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
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

/// Keeps only the newest `limit` backups matching `<file_name>.<infix>*.json`.
fn prune_backups(directory: &Path, file_name: &str, infix: &str, limit: usize) {
    let prefix = format!("{file_name}.{infix}");
    let mut backups: Vec<PathBuf> = fs::read_dir(directory)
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
    for old in backups.iter().take(backups.len().saturating_sub(limit)) {
        let _ = fs::remove_file(old);
    }
}

/// A validated import payload.
#[derive(Debug, Clone)]
pub struct ImportedConfig {
    /// Which scope the file covers.
    pub kind: ConfigExportKind,
    /// Parsed and normalized configuration. For a settings import only the four
    /// editable sections are meaningful; `items` is empty and must be ignored.
    pub config: DockConfig,
    /// Editable sections, present only for a settings import.
    pub values: Option<SettingsValues>,
}

impl ImportedConfig {
    /// Keep the local compositor preference for either kind of import.
    #[must_use]
    pub fn with_local_preferences(mut self, current: &DockConfig) -> Self {
        let opted_in = current.appearance.precise_liquid_refraction;
        self.config.appearance.precise_liquid_refraction = opted_in;
        if let Some(values) = &mut self.values {
            values.appearance.precise_liquid_refraction = opted_in;
        }
        self
    }
}

/// Writes a full or settings-only export file to `path`.
///
/// The envelope carries an explicit `kind` so a settings file can never be
/// mistaken for a full backup on import.
pub fn export_config(
    config: &DockConfig,
    kind: ConfigExportKind,
    app_version: &str,
    path: &Path,
) -> Result<(), StorageError> {
    let envelope = ConfigExportRef {
        format: EXPORT_FORMAT,
        kind,
        schema_version: CONFIG_VERSION,
        app_version,
        exported_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
        config: (kind == ConfigExportKind::Full).then_some(config),
        settings: (kind == ConfigExportKind::Settings).then(|| SettingsValues::from_config(config)),
    };
    let bytes = bounded_json(&envelope)?;
    atomic_write(path, &bytes)?;
    tracing::info!(path = %path.display(), ?kind, "configuration exported");
    Ok(())
}

/// Reads and validates an export file without touching `config.json`.
///
/// Unlike [`ConfigStore::load`], a bad file is rejected outright instead of being
/// replaced by defaults: a failed import must never cost the user their current
/// configuration. A bare `config.json` (or its `.bak`) is accepted as a full
/// backup, but only when it actually carries an `items` array.
/// Ignore the exporting machine's compositor preference. Call [`ImportedConfig::with_local_preferences`]
/// with the current configuration before applying the import.
pub fn read_import(path: &Path) -> Result<ImportedConfig, StorageError> {
    let bytes = read_bounded(path, MAX_CONFIG_FILE_BYTES).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidData {
            StorageError::InvalidExport("配置文件超过 4 MiB 大小限制".to_string())
        } else {
            StorageError::Io {
                path: path.to_path_buf(),
                source: error,
            }
        }
    })?;
    let mut root: Value = serde_json::from_slice(&bytes)
        .map_err(|error| StorageError::InvalidExport(format!("不是有效的 JSON：{error}")))?;
    let Some(root_obj) = root.as_object_mut() else {
        return Err(StorageError::InvalidExport(
            "配置根节点必须是 JSON 对象".to_string(),
        ));
    };

    let (kind, payload, version) = if root_obj.contains_key("format") {
        let format = root_obj
            .get("format")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                StorageError::InvalidExport("导出文件结构无效：format 必须是字符串".to_string())
            })?;
        if format != EXPORT_FORMAT {
            return Err(StorageError::InvalidExport(
                "不是 Glide-Dock 配置文件".to_string(),
            ));
        }
        let kind_value = root_obj.remove("kind").ok_or_else(|| {
            StorageError::InvalidExport("导出文件结构无效：缺少 kind".to_string())
        })?;
        let kind: ConfigExportKind = serde_json::from_value(kind_value)
            .map_err(|error| StorageError::InvalidExport(format!("导出文件结构无效：{error}")))?;
        let schema_version = root_obj
            .get("schema_version")
            .and_then(Value::as_u64)
            .filter(|v| *v <= u64::from(u32::MAX))
            .map(|v| v as u32)
            .ok_or_else(|| {
                StorageError::InvalidExport(
                    "导出文件结构无效：缺少有效的 schema_version".to_string(),
                )
            })?;
        if schema_version > CONFIG_VERSION {
            return Err(StorageError::UnsupportedVersion(schema_version));
        }
        match kind {
            ConfigExportKind::Full => {
                let Some(config_value) = root_obj.remove("config") else {
                    return Err(StorageError::InvalidExport(
                        "完整备份文件缺少配置内容".to_string(),
                    ));
                };
                if !config_value.is_object() {
                    return Err(StorageError::InvalidExport(
                        "导出文件结构无效：config 必须是 JSON 对象".to_string(),
                    ));
                }
                if !config_value.get("items").is_some_and(Value::is_array) {
                    return Err(StorageError::InvalidExport(
                        "完整备份必须包含 items 数组".into(),
                    ));
                }
                let version = match config_value.get("version") {
                    None => 0,
                    Some(v) => v
                        .as_u64()
                        .filter(|ver| *ver <= u64::from(u32::MAX))
                        .map(|ver| ver as u32)
                        .ok_or_else(|| {
                            StorageError::InvalidExport(
                                "导出文件结构无效：config.version 无效".to_string(),
                            )
                        })?,
                };
                (ConfigExportKind::Full, config_value, version)
            }
            ConfigExportKind::Settings => {
                let Some(mut settings_value) = root_obj.remove("settings") else {
                    return Err(StorageError::InvalidExport(
                        "设置导出文件缺少设置内容".to_string(),
                    ));
                };
                let Some(object) = settings_value.as_object_mut() else {
                    return Err(StorageError::InvalidExport(
                        "导出文件结构无效：settings 必须是 JSON 对象".to_string(),
                    ));
                };
                // Present the four sections in DockConfig shape so the entire
                // historical migration chain applies without being rewritten.
                object.insert("version".to_string(), Value::from(schema_version));
                (ConfigExportKind::Settings, settings_value, schema_version)
            }
        }
    } else {
        if !root_obj.get("items").is_some_and(Value::is_array) {
            return Err(StorageError::InvalidExport(
                "不是 Glide-Dock 配置文件（既无导出标记也无 items）".to_string(),
            ));
        }
        let version = match root_obj.get("version") {
            None => 0,
            Some(v) => v
                .as_u64()
                .filter(|ver| *ver <= u64::from(u32::MAX))
                .map(|ver| ver as u32)
                .ok_or_else(|| StorageError::InvalidExport("配置版本字段无效".to_string()))?,
        };
        (ConfigExportKind::Full, root, version)
    };

    if version > CONFIG_VERSION {
        return Err(StorageError::UnsupportedVersion(version));
    }
    let payload = if version < CONFIG_VERSION {
        migrate_value(payload, version)?
    } else {
        payload
    };
    let mut config: DockConfig = serde_json::from_value(payload)
        .map_err(|error| StorageError::InvalidExport(format!("配置结构无效：{error}")))?;
    config.appearance.precise_liquid_refraction = false;
    config.normalize();
    let values = (kind == ConfigExportKind::Settings).then(|| SettingsValues::from_config(&config));
    Ok(ImportedConfig {
        kind,
        config,
        values,
    })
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

/// Returns `%APPDATA%\Glide-Dock\icons`, the root directory for user-managed
/// custom icons and locally installed icon packs.
#[must_use]
pub fn icons_dir() -> PathBuf {
    config_dir().join("icons")
}

/// Returns `%APPDATA%\Glide-Dock\icons\custom` for standalone custom icons.
#[must_use]
pub fn custom_icons_dir() -> PathBuf {
    icons_dir().join("custom")
}

/// Returns `%APPDATA%\Glide-Dock\icons\packs` for installed icon packs.
#[must_use]
pub fn icon_packs_dir() -> PathBuf {
    icons_dir().join("packs")
}

/// Parses a configuration whose `version` field is unusable, preserving every
/// other field. The in-memory version is normalized to the current schema; the
/// file itself is never written because the load is read-only.
fn parse_ignoring_version(mut value: Value) -> DockConfig {
    if let Some(object) = value.as_object_mut() {
        object.remove("version");
    }
    let mut config: DockConfig = serde_json::from_value(value).unwrap_or_default();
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
            4 => migrate_v4_to_v5(object),
            5 => migrate_v5_to_v6(object),
            6 => migrate_v6_to_v7(object),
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

/// v4 → v5 drops `items[].shortcut_path` so a persisted config no longer depends
/// on the original `.lnk` still existing.
///
/// Resolution needs COM, which this crate must never touch, so the migration
/// only rearranges what is already on disk: an entry whose target was resolved
/// when it was added keeps that target, and an entry that only ever had a
/// shortcut path promotes it to `target_path`. The app re-resolves leftover
/// `.lnk` targets in the background afterwards.
fn migrate_v4_to_v5(object: &mut serde_json::Map<String, Value>) {
    let Some(items) = object.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        let Some(entry) = item.as_object_mut() else {
            continue;
        };
        let Some(shortcut) = entry.remove("shortcut_path") else {
            continue;
        };
        let shortcut = shortcut.as_str().unwrap_or("").trim().to_string();
        let target = entry
            .get("target_path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if shortcut.is_empty() {
            continue;
        }
        if target.is_empty() || target.eq_ignore_ascii_case(&shortcut) {
            entry.insert("target_path".to_string(), Value::from(shortcut));
            // Let `normalize` re-derive the strategy from the promoted target.
            entry.insert("launch_type".to_string(), Value::from("auto"));
            continue;
        }
        let stale_shortcut_type = matches!(
            entry.get("launch_type").and_then(Value::as_str),
            Some("shortcut" | "lnk")
        );
        if stale_shortcut_type && !target.to_ascii_lowercase().ends_with(".lnk") {
            entry.insert("launch_type".to_string(), Value::from("auto"));
        }
    }
}

/// v5 → v6 introduces `appearance.icon_pack` and `items[].custom_icon`.
/// Both fields default cleanly on deserialize while preserving unknown fields.
fn migrate_v5_to_v6(_object: &mut serde_json::Map<String, Value>) {}

/// v6 → v7 stores the requested backend separately from runtime fallback.
/// Appearance also accepts the old flag directly for unversioned IPC payloads.
fn migrate_v6_to_v7(object: &mut serde_json::Map<String, Value>) {
    let Some(appearance) = object.get_mut("appearance").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(gpu) = appearance.get("gpu_acceleration").and_then(Value::as_bool) {
        appearance.remove("gpu_acceleration");
        appearance
            .entry("render_mode")
            .or_insert_with(|| Value::from(if gpu { "gpu" } else { "cpu" }));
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
    fn import_requires_explicit_items_even_for_empty_full_backups() {
        let (store, dir) = temp_store("full-items");
        fs::create_dir_all(&dir).unwrap();
        for (config, valid) in [
            (serde_json::json!({}), false),
            (serde_json::json!({"items":[]}), true),
        ] {
            let envelope = serde_json::json!({"format":EXPORT_FORMAT,"kind":"full","schema_version":CONFIG_VERSION,"config":config});
            fs::write(store.path(), envelope.to_string()).unwrap();
            assert_eq!(read_import(store.path()).is_ok(), valid);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oversized_writes_preserve_original_and_import_backups() {
        let (store, dir) = temp_store("oversize-writes");
        let current = DockConfig::default();
        store.save(&current).unwrap();
        let original = fs::read(store.path()).unwrap();
        let mut huge = current.clone();
        huge.items.push(DockItem::application(
            1,
            "x".repeat(MAX_CONFIG_FILE_BYTES as usize),
            "app.exe",
        ));
        assert!(store.save(&huge).is_err());
        assert!(store.commit_import(&current, &huge).is_err());
        assert!(export_config(&huge, ConfigExportKind::Full, "0.6.7", store.path()).is_err());
        assert_eq!(fs::read(store.path()).unwrap(), original);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compact_config_near_limit_round_trips_after_import() {
        let (store, dir) = temp_store("compact");
        let mut config = DockConfig::default();
        config.items.push(DockItem::application(1, "x", "app.exe"));
        let len = serde_json::to_vec(&config).unwrap().len();
        config.items[0].display_name = "x".repeat(MAX_CONFIG_FILE_BYTES as usize - len);
        assert!(serde_json::to_vec_pretty(&config).unwrap().len() as u64 > MAX_CONFIG_FILE_BYTES);
        store
            .commit_import(&DockConfig::default(), &config)
            .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.config.items[0].display_name.len(),
            config.items[0].display_name.len()
        );
        fs::remove_dir_all(dir).unwrap();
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
        assert!(text.contains(&format!("\"version\": {CONFIG_VERSION}")));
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
        assert_eq!(migrated["version"], CONFIG_VERSION);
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
    fn v4_resolved_shortcut_drops_shortcut_path() {
        let migrated = migrate_value(
            serde_json::json!({
                "version": 4,
                "items": [{
                    "id": 1,
                    "kind": "application",
                    "launch_type": "shortcut",
                    "display_name": "Notepad",
                    "target_path": "C:\\Windows\\notepad.exe",
                    "shortcut_path": "C:\\Users\\me\\Desktop\\Notepad.lnk",
                    "arguments": "--flag",
                    "custom_field": 7
                }]
            }),
            4,
        )
        .expect("migrate");
        let item = &migrated["items"][0];
        assert!(item.get("shortcut_path").is_none());
        assert_eq!(item["target_path"], "C:\\Windows\\notepad.exe");
        assert_eq!(item["arguments"], "--flag");
        assert_eq!(item["custom_field"], 7, "unknown fields survive");
        assert_eq!(
            item["launch_type"], "auto",
            "stale shortcut type is re-derived"
        );

        let mut config: DockConfig = serde_json::from_value(migrated).expect("parse");
        config.normalize();
        assert_eq!(config.items[0].launch_type, LaunchType::Exe);
    }

    #[test]
    fn v4_targetless_shortcut_promotes_lnk_to_target() {
        for target in ["", "C:\\Links\\This PC.lnk"] {
            let migrated = migrate_value(
                serde_json::json!({
                    "version": 4,
                    "items": [{
                        "id": 1,
                        "kind": "application",
                        "display_name": "This PC",
                        "target_path": target,
                        "shortcut_path": "C:\\Links\\This PC.lnk"
                    }]
                }),
                4,
            )
            .expect("migrate");
            let item = &migrated["items"][0];
            assert!(item.get("shortcut_path").is_none());
            assert_eq!(item["target_path"], "C:\\Links\\This PC.lnk");

            let mut config: DockConfig = serde_json::from_value(migrated).expect("parse");
            config.normalize();
            assert_eq!(config.items.len(), 1, "the entry must not be dropped");
            assert_eq!(config.items[0].launch_type, LaunchType::Shortcut);
        }
    }

    #[test]
    fn v4_keeps_explicit_exe_launch_type() {
        let migrated = migrate_value(
            serde_json::json!({
                "version": 4,
                "items": [{
                    "id": 1,
                    "launch_type": "exe",
                    "target_path": "C:\\Windows\\notepad.exe",
                    "shortcut_path": "C:\\Links\\Notepad.lnk"
                }]
            }),
            4,
        )
        .expect("migrate");
        assert_eq!(migrated["items"][0]["launch_type"], "exe");
    }

    #[test]
    fn version_zero_migrates_through_v5() {
        let (store, dir) = temp_store("migrate-v0-v5");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "items": [{
                    "id": 1,
                    "KIND": "Application",
                    "display_name": "Notepad",
                    "target_path": "C:\\Windows\\notepad.exe",
                    "shortcut_path": "C:\\Links\\Notepad.lnk"
                }]
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert_eq!(outcome.config.version, CONFIG_VERSION);
        assert_eq!(outcome.config.items.len(), 1);
        assert_eq!(outcome.config.items[0].launch_type, LaunchType::Exe);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn full_export_round_trips_through_read_import() {
        let (_store, dir) = temp_store("export-full");
        let mut config = DockConfig::default();
        config.items.push(DockItem::application(
            1,
            "Notepad",
            "C:\\Windows\\notepad.exe",
        ));
        config.appearance.icon_size = 64.0;
        let path = dir.join("glide-dock-full.json");
        export_config(&config, ConfigExportKind::Full, "0.6.3", &path).expect("export");

        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("\"kind\": \"full\""));
        assert!(text.contains("\"items\""));
        assert!(text.ends_with('\n'));

        let imported = read_import(&path).expect("import");
        assert_eq!(imported.kind, ConfigExportKind::Full);
        assert!(imported.values.is_none());
        assert_eq!(imported.config.items.len(), 1);
        assert_eq!(imported.config.appearance.icon_size, 64.0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_export_carries_no_dock_items() {
        let (_store, dir) = temp_store("export-settings");
        let mut config = DockConfig::default();
        config.items.push(DockItem::application(
            1,
            "Notepad",
            "C:\\Windows\\notepad.exe",
        ));
        config.behavior.auto_hide = true;
        let path = dir.join("glide-dock-settings.json");
        export_config(&config, ConfigExportKind::Settings, "0.6.3", &path).expect("export");

        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("\"kind\": \"settings\""));
        assert!(!text.contains("\"items\""));
        assert!(!text.contains("notepad"));

        let imported = read_import(&path).expect("import");
        assert_eq!(imported.kind, ConfigExportKind::Settings);
        let values = imported.values.expect("settings payload");
        assert!(values.behavior.auto_hide);
        assert!(imported.config.items.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn read_import_accepts_bare_config_json() {
        let (store, dir) = temp_store("import-bare");
        let mut config = DockConfig::default();
        config.items.push(DockItem::application(
            1,
            "Notepad",
            "C:\\Windows\\notepad.exe",
        ));
        store.save(&config).expect("save");
        let imported = read_import(store.path()).expect("import bare config");
        assert_eq!(imported.kind, ConfigExportKind::Full);
        assert_eq!(imported.config.items.len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn read_import_rejects_bad_files_without_touching_them() {
        let (_store, dir) = temp_store("import-reject");
        fs::create_dir_all(&dir).expect("mkdir");
        let cases: [(&str, &[u8]); 5] = [
            ("foreign.json", br#"{ "hello": "world" }"#),
            ("broken.json", b"{ not json"),
            ("array.json", b"[1, 2, 3]"),
            (
                "future.json",
                br#"{ "format": "glide-dock-config", "kind": "full", "schema_version": 99,
                      "app_version": "9.0.0", "exported_at_unix": 0,
                      "config": { "version": 99, "items": [] } }"#,
            ),
            (
                "mismatch.json",
                br#"{ "format": "glide-dock-config", "kind": "full", "schema_version": 5,
                      "app_version": "0.6.3", "exported_at_unix": 0 }"#,
            ),
        ];
        for (name, bytes) in cases {
            let path = dir.join(name);
            fs::write(&path, bytes).expect("write");
            assert!(read_import(&path).is_err(), "{name} must be rejected");
            assert_eq!(
                fs::read(&path).expect("read"),
                bytes,
                "{name} must be untouched"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn backup_for_import_prunes_to_three() {
        let (store, dir) = temp_store("import-backup");
        store.save(&DockConfig::default()).expect("save");
        for _ in 0..4 {
            store.backup_for_import().expect("backup");
            // Millisecond stamps must differ for the pruning order to be meaningful.
            std::thread::sleep(Duration::from_millis(2));
        }
        let backups: Vec<PathBuf> = fs::read_dir(&dir)
            .expect("read dir")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("config.json.import-"))
            })
            .collect();
        assert_eq!(backups.len(), MAX_IMPORT_BACKUPS);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn backup_for_import_is_none_without_a_config_file() {
        let (store, dir) = temp_store("import-backup-empty");
        assert!(store.backup_for_import().expect("backup").is_none());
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

    #[test]
    fn save_skips_write_when_bytes_match_and_preserves_bak() {
        let (store, dir) = temp_store("skip-noop-save");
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
        let bak_before = fs::read(&bak).expect("read bak");
        let modified_before = fs::metadata(store.path())
            .and_then(|m| m.modified())
            .expect("mtime");
        std::thread::sleep(Duration::from_millis(20));
        store.save(&config).expect("identical save");
        let modified_after = fs::metadata(store.path())
            .and_then(|m| m.modified())
            .expect("mtime after");
        assert_eq!(
            modified_before, modified_after,
            "unchanged config skips write"
        );
        assert_eq!(fs::read(&bak).expect("read bak after"), bak_before);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn read_bounded_and_read_import_reject_oversized_files() {
        let (_, dir) = temp_store("oversized");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("huge.json");
        let file = fs::File::create(&path).expect("create");
        file.set_len(MAX_CONFIG_FILE_BYTES + 1).expect("grow");
        drop(file);
        let err = read_import(&path).expect_err("must reject oversized import");
        assert!(matches!(err, StorageError::InvalidExport(_)));
        let load_err = ConfigStore::new(&path)
            .load()
            .expect_err("must reject oversized config");
        assert!(matches!(load_err, StorageError::Io { .. }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v5_migrates_to_v6_and_preserves_custom_icon_and_icon_pack() {
        let (store, dir) = temp_store("v5-v6");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "version": 5,
                "appearance": { "icon_size": 52.0 },
                "items": [
                    { "id": 1, "kind": "application", "launch_type": "exe",
                      "display_name": "Notepad", "target_path": "C:\\Windows\\notepad.exe" }
                ],
                "unknown_field": "keep"
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert_eq!(outcome.config.version, CONFIG_VERSION);
        assert_eq!(outcome.config.appearance.icon_pack, "");
        assert_eq!(outcome.config.items[0].custom_icon, None);

        let mut updated = outcome.config;
        updated.appearance.icon_pack = "macos-rounded".into();
        updated.items[0].custom_icon = Some("custom/0123456789abcdef.png".into());
        store.save(&updated).expect("save v6");

        let reloaded = store.load().expect("reload v6");
        assert!(!reloaded.migrated);
        assert_eq!(reloaded.config.appearance.icon_pack, "macos-rounded");
        assert_eq!(
            reloaded.config.items[0].custom_icon.as_deref(),
            Some("custom/0123456789abcdef.png")
        );

        let full_export = dir.join("full.json");
        export_config(&updated, ConfigExportKind::Full, "0.6.9", &full_export).expect("export");
        let imported = read_import(&full_export).expect("import full");
        assert_eq!(imported.config.appearance.icon_pack, "macos-rounded");
        assert_eq!(
            imported.config.items[0].custom_icon.as_deref(),
            Some("custom/0123456789abcdef.png")
        );

        let settings_export = dir.join("settings.json");
        export_config(
            &updated,
            ConfigExportKind::Settings,
            "0.6.9",
            &settings_export,
        )
        .expect("export settings");
        let imported_settings = read_import(&settings_export).expect("import settings");
        assert_eq!(
            imported_settings
                .values
                .expect("values")
                .appearance
                .icon_pack,
            "macos-rounded"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v6_renderer_choice_survives_migration_and_both_export_formats() {
        use dock_core::models::RenderMode;
        let (store, dir) = temp_store("v6-render-mode");
        fs::create_dir_all(&dir).unwrap();
        for (legacy, mode) in [(false, RenderMode::Cpu), (true, RenderMode::Gpu)] {
            let appearance = serde_json::json!({
                "gpu_acceleration": legacy, "background_style": "liquid_glass",
                "liquid_window_refraction": false, "icon_pack": "test-pack"
            });
            let v6 = serde_json::json!({"version":6,"appearance":appearance,"items":[]});
            fs::write(store.path(), v6.to_string()).unwrap();
            let loaded = store.load().unwrap();
            assert!(loaded.migrated);
            assert_eq!(loaded.config.appearance.render_mode, mode);
            assert_eq!(
                loaded.config.appearance.background_style,
                BackgroundStyle::LiquidGlass
            );
            assert!(!loaded.config.appearance.liquid_window_refraction);
            assert_eq!(loaded.config.appearance.icon_pack, "test-pack");
            store.save(&loaded.config).unwrap();
            assert!(!store.load().unwrap().migrated);
            assert!(
                !fs::read_to_string(store.path())
                    .unwrap()
                    .contains("gpu_acceleration")
            );
            let path = dir.join("legacy.json");
            let backup = serde_json::json!({
                "format": EXPORT_FORMAT, "kind":"settings", "schema_version":6,
                "settings":{"appearance":appearance}
            });
            fs::write(&path, backup.to_string()).unwrap();
            assert_eq!(
                read_import(&path)
                    .unwrap()
                    .values
                    .unwrap()
                    .appearance
                    .render_mode,
                mode
            );
        }
        let mut config = DockConfig::default();
        for (mode, style) in [
            (RenderMode::Auto, BackgroundStyle::Aurora),
            (RenderMode::Cpu, BackgroundStyle::LiquidLite),
            (RenderMode::Gpu, BackgroundStyle::ModernGlass),
        ] {
            config.appearance.render_mode = mode;
            config.appearance.background_style = style;
            for kind in [ConfigExportKind::Full, ConfigExportKind::Settings] {
                let path = dir.join("backup.json");
                export_config(&config, kind, "test", &path).unwrap();
                let imported = read_import(&path).unwrap();
                assert_eq!(imported.config.appearance, config.appearance);
                if kind == ConfigExportKind::Settings {
                    assert_eq!(imported.values.unwrap().appearance, config.appearance);
                }
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn precise_liquid_refraction_preference_is_local_to_this_installation() {
        let (store, dir) = temp_store("precise-refraction");
        fs::create_dir_all(&dir).unwrap();
        let mut local = DockConfig::default();
        let mut external = DockConfig::default();
        for opted_in in [false, true] {
            local.appearance.precise_liquid_refraction = opted_in;
            external.appearance.precise_liquid_refraction = !opted_in;
            store.save(&external).unwrap();
            assert_eq!(
                store
                    .load()
                    .unwrap()
                    .config
                    .appearance
                    .precise_liquid_refraction,
                !opted_in
            );
            let full = dir.join("full.json");
            let settings = dir.join("settings.json");
            export_config(&external, ConfigExportKind::Full, "test", &full).unwrap();
            export_config(&external, ConfigExportKind::Settings, "test", &settings).unwrap();
            for path in [store.path(), full.as_path(), settings.as_path()] {
                let parsed = read_import(path).unwrap();
                assert!(!parsed.config.appearance.precise_liquid_refraction);
                let imported = parsed.with_local_preferences(&local);
                assert_eq!(
                    imported.config.appearance.precise_liquid_refraction,
                    opted_in
                );
                if imported.kind == ConfigExportKind::Settings {
                    let values = imported.values.unwrap();
                    assert_eq!(values.appearance.precise_liquid_refraction, opted_in);
                }
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn liquid_window_refraction_defaults_on_and_survives_export_import() {
        let (store, dir) = temp_store("liquid-window-refraction");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            store.path(),
            br#"{
                "version": 6,
                "appearance": { "background_style": "liquid_glass" },
                "items": []
            }"#,
        )
        .expect("write");
        let outcome = store.load().expect("load");
        assert!(outcome.migrated);
        assert!(outcome.config.appearance.liquid_window_refraction);

        let mut enabled = outcome.config;
        enabled.appearance.liquid_window_refraction = false;
        store.save(&enabled).expect("save disabled");
        assert!(
            !store
                .load()
                .expect("reload disabled")
                .config
                .appearance
                .liquid_window_refraction
        );
        enabled.appearance.liquid_window_refraction = true;
        store.save(&enabled).expect("save");
        let reloaded = store.load().expect("reload");
        assert!(reloaded.config.appearance.liquid_window_refraction);

        let full_export = dir.join("full.json");
        export_config(&enabled, ConfigExportKind::Full, "0.6.9", &full_export)
            .expect("export full");
        let imported_full = read_import(&full_export).expect("import full");
        assert!(imported_full.config.appearance.liquid_window_refraction);

        let settings_export = dir.join("settings.json");
        export_config(
            &enabled,
            ConfigExportKind::Settings,
            "0.6.9",
            &settings_export,
        )
        .expect("export settings");
        let imported_settings = read_import(&settings_export).expect("import settings");
        assert!(
            imported_settings
                .values
                .expect("values")
                .appearance
                .liquid_window_refraction
        );
        let _ = fs::remove_dir_all(dir);
    }
}
