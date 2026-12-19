//! Export envelope for configuration backups.
//!
//! Two scopes exist: a full backup (including the dock entries) and a
//! settings-only slice. The envelope carries an explicit `kind` so importing a
//! settings file can never silently wipe the user's dock entries.

use serde::{Deserialize, Serialize};

use crate::models::DockConfig;
use crate::settings_ipc::SettingsValues;

/// `format` value identifying a Glide-Dock export file.
pub const EXPORT_FORMAT: &str = "glide-dock-config";

/// What an export file contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigExportKind {
    /// The whole configuration, including dock entries.
    Full,
    /// Only appearance, behavior, motion and monitor selection.
    Settings,
}

/// A configuration export file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigExport {
    /// Must equal [`EXPORT_FORMAT`].
    pub format: String,
    /// Which payload is present.
    pub kind: ConfigExportKind,
    /// Configuration schema version at export time.
    pub schema_version: u32,
    /// Application version that produced the file.
    pub app_version: String,
    /// Unix seconds when the file was written.
    pub exported_at_unix: u64,
    /// Present for [`ConfigExportKind::Full`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<DockConfig>,
    /// Present for [`ConfigExportKind::Settings`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsValues>,
}

/// Borrowing view of [`ConfigExport`] used when serializing without cloning [`DockConfig`].
#[derive(Debug, Serialize)]
pub struct ConfigExportRef<'a> {
    /// Must equal [`EXPORT_FORMAT`].
    pub format: &'a str,
    /// Which payload is present.
    pub kind: ConfigExportKind,
    /// Configuration schema version at export time.
    pub schema_version: u32,
    /// Application version that produced the file.
    pub app_version: &'a str,
    /// Unix seconds when the file was written.
    pub exported_at_unix: u64,
    /// Present for [`ConfigExportKind::Full`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<&'a DockConfig>,
    /// Present for [`ConfigExportKind::Settings`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsValues>,
}

impl ConfigExport {
    /// Checks the envelope is self-consistent before its payload is trusted.
    ///
    /// A mismatched `kind`/payload pair is rejected rather than guessed at: an
    /// empty `config` imported as a full backup would erase every dock entry.
    pub fn validate(&self) -> Result<(), String> {
        if self.format != EXPORT_FORMAT {
            return Err("不是 Glide-Dock 配置文件".to_string());
        }
        match self.kind {
            ConfigExportKind::Full if self.config.is_none() => {
                Err("完整备份文件缺少配置内容".to_string())
            }
            ConfigExportKind::Settings if self.settings.is_none() => {
                Err("设置导出文件缺少设置内容".to_string())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(kind: ConfigExportKind) -> ConfigExport {
        ConfigExport {
            format: EXPORT_FORMAT.to_string(),
            kind,
            schema_version: crate::models::CONFIG_VERSION,
            app_version: "0.6.3".to_string(),
            exported_at_unix: 0,
            config: None,
            settings: None,
        }
    }

    #[test]
    fn round_trips_both_scopes() {
        let mut full = envelope(ConfigExportKind::Full);
        full.config = Some(DockConfig::default());
        let json = serde_json::to_string(&full).expect("serialize");
        let restored: ConfigExport = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored, full);
        assert!(restored.validate().is_ok());
        assert!(!json.contains("\"settings\""), "unused payload is omitted");

        let mut settings = envelope(ConfigExportKind::Settings);
        settings.settings = Some(SettingsValues::default());
        let json = serde_json::to_string(&settings).expect("serialize");
        let restored: ConfigExport = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored, settings);
        assert!(restored.validate().is_ok());
        assert!(!json.contains("\"config\""));
        assert!(
            !json.contains("\"items\""),
            "settings export carries no dock"
        );
    }

    #[test]
    fn rejects_foreign_format_and_mismatched_payload() {
        let mut foreign = envelope(ConfigExportKind::Full);
        foreign.format = "something-else".to_string();
        assert!(foreign.validate().is_err());

        assert!(envelope(ConfigExportKind::Full).validate().is_err());
        assert!(envelope(ConfigExportKind::Settings).validate().is_err());
    }
}
