//! Serializable IPC payloads exchanged between `glide-dock.exe` and the
//! on-demand `glide-settings.exe` UI process via stdin bootstrap and
//! `WM_COPYDATA`.

use serde::{Deserialize, Serialize};

use crate::{
    AccentColor, Appearance, Behavior, ConfigExportKind, DockConfig, FontCatalogEntry,
    MonitorConfig, MotionConfig, ThemeMode,
};

/// Magic `COPYDATASTRUCT.dwData` tag identifying Glide-Dock UI JSON frames.
pub const COPYDATA_UI_MAGIC: usize = 0x4744_5549;

/// Maximum accepted `WM_COPYDATA` payload length in bytes (1 MiB).
pub const MAX_COPYDATA_BYTES: usize = 1024 * 1024;

/// Mirror selection strategy for self-updates and downloadable catalog fonts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ReleaseRouteMode {
    /// Automatically race mirrors with domestic CNB preference.
    #[default]
    Smart,
    /// Prefer the CNB mirror (`cnb.cool`) and fall back to GitHub.
    Cnb,
    /// Prefer GitHub Releases and fall back to CNB.
    Github,
}

impl ReleaseRouteMode {
    /// Parses a persisted or UI route identifier, defaulting unknown values to [`Self::Smart`].
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cnb" => Self::Cnb,
            "github" => Self::Github,
            _ => Self::Smart,
        }
    }

    /// Stable lowercase identifier used in JSON payloads and Slint UI bindings.
    #[must_use]
    pub const fn as_id(self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Cnb => "cnb",
            Self::Github => "github",
        }
    }
}

impl From<&str> for ReleaseRouteMode {
    fn from(value: &str) -> Self {
        Self::parse(value)
    }
}

impl Serialize for ReleaseRouteMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_id())
    }
}

impl<'de> Deserialize<'de> for ReleaseRouteMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RouteVisitor;
        impl serde::de::Visitor<'_> for RouteVisitor {
            type Value = ReleaseRouteMode;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a release route mode string")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(ReleaseRouteMode::parse(value))
            }
        }
        deserializer.deserialize_str(RouteVisitor)
    }
}

/// Persisted startup mechanism selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartupChoice {
    /// Task Scheduler logon task.
    Task,
    /// Current-user Run registry value.
    Run,
}

impl StartupChoice {
    /// Returns the Slint combo/button identifier (`"task"` or `"run"`).
    #[must_use]
    pub const fn as_id(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Run => "run",
        }
    }

    /// Parses `"run"` or `"task"`.
    #[must_use]
    pub fn from_id(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("run") {
            Self::Run
        } else {
            Self::Task
        }
    }
}

/// Startup privilege warning notice variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoticeKind {
    /// Built-in Administrator running without Admin Approval Mode.
    BuiltinAdminApproval,
    /// Non-built-in process running elevated.
    ElevatedWarning,
}

impl NoticeKind {
    /// Returns the UI variant identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::BuiltinAdminApproval => "builtin-admin",
            Self::ElevatedWarning => "elevated",
        }
    }

    /// Parses a CLI / UI notice identifier.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "builtin-admin" => Some(Self::BuiltinAdminApproval),
            "elevated" => Some(Self::ElevatedWarning),
            _ => None,
        }
    }
}

/// Mode requested when spawning `glide-settings.exe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiLaunchMode {
    /// Open the main settings window.
    Settings,
    /// Open the standalone software update window.
    Update,
    /// Open a startup privilege notice dialog.
    Notice(NoticeKind),
}

/// Normalized editable settings slice shared between Dock and Settings UI.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsValues {
    /// Appearance configuration.
    pub appearance: Appearance,
    /// Interaction behavior configuration.
    pub behavior: Behavior,
    /// Spring motion parameters.
    pub motion: MotionConfig,
    /// Monitor selection configuration.
    pub monitor: MonitorConfig,
}

impl SettingsValues {
    /// Extracts settings fields from a full [`DockConfig`].
    #[must_use]
    pub fn from_config(config: &DockConfig) -> Self {
        Self {
            appearance: config.appearance.clone(),
            behavior: config.behavior.clone(),
            motion: config.motion.clone(),
            monitor: config.monitor.clone(),
        }
    }

    /// Clamps and repairs all nested configuration subsections.
    pub fn normalize(&mut self) {
        self.appearance.normalize();
        self.behavior.normalize();
        self.motion.normalize();
        self.monitor.normalize();
    }
}

/// Serializable summary of `UpdateService` status for the About/Updates tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsUpdateView {
    /// Whether update checking/installing is supported by the installation mode.
    pub managed: bool,
    /// Whether this is a Microsoft Store build (updates delivered by the Store).
    #[serde(default)]
    pub store: bool,
    /// Whether a manifest check is currently running.
    pub checking: bool,
    /// Whether an installer download is in progress.
    pub downloading: bool,
    /// Whether an installer package has finished downloading.
    pub ready: bool,
    /// Whether the installer is launching.
    pub launching: bool,
    /// Download progress in `0..=100`.
    pub progress: i32,
    /// Localized status text.
    pub status: String,
    /// Installed application version string.
    pub current_version: String,
    /// Latest available version string (empty when none/unknown).
    pub latest_version: String,
    /// Release notes text.
    pub release_notes: String,
    /// Active source name (CNB / GitHub).
    pub source: String,
    /// CNB mirror check status line.
    pub cnb_status: String,
    /// GitHub check status line.
    pub github_status: String,
    /// Human-readable timestamp of the last check.
    pub last_check_text: String,
    /// Automatically check for updates every time Glide-Dock starts.
    #[serde(default)]
    pub check_on_startup: bool,
    /// Fixed periodic check interval in hours (`0` = off, `1`, `6`, `12`, `24`).
    #[serde(default)]
    pub check_interval_hours: u32,
    /// Show a popup notification dialog when a new update is ready.
    #[serde(default)]
    pub notify_popup: bool,
    /// Route selection policy (`Smart`, `Cnb`, `Github`).
    #[serde(default)]
    pub route_mode: ReleaseRouteMode,
    /// Declared installer archive byte size (`0` if unknown).
    #[serde(default)]
    pub installer_size: u64,
    /// Whether the active download can currently be canceled.
    #[serde(default)]
    pub can_cancel: bool,
    /// Whether a resumable `.download` partial file exists for the discovered release.
    #[serde(default)]
    pub has_partial: bool,
    /// Non-empty when the last download, verification, or launch attempt failed.
    #[serde(default)]
    pub error: String,
}

/// Structured runtime diagnostics snapshot for the Diagnostics & Maintenance page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsDiagnosticsView {
    /// Application version string.
    pub version: String,
    /// Current process ID.
    pub pid: String,
    /// Working set memory usage string (e.g. `"12.4 MiB"`).
    pub memory: String,
    /// Process privilege level description.
    pub privilege: String,
    /// Windows UAC configuration status.
    pub uac: String,
    /// Crash guard process state (`"运行中"` / `"未运行"`).
    pub guard: String,
    /// Explorer shell process ID.
    pub explorer_pid: String,
    /// Autostart status and target description.
    pub startup: String,
    /// Active Dock Chinese font description.
    pub dock_zh_font: String,
    /// Active Dock English font description.
    pub dock_en_font: String,
    /// AppCompat registry layer flag status.
    pub compatibility: String,
    /// Start menu shortcut path or status.
    pub shortcut: String,
    /// Current executable path.
    pub exe_path: String,
    /// Configuration file path.
    pub config_path: String,
    /// Log directory path.
    pub log_dir: String,
    /// Full plain-text report formatted for clipboard copy.
    pub report: String,
    /// Hardware manufacturer and model name.
    #[serde(default)]
    pub device_model: String,
    /// Windows OS version and build string.
    #[serde(default)]
    pub os_version: String,
    /// CPU brand + logical cores + installed physical RAM summary.
    #[serde(default)]
    pub cpu_memory: String,
    /// Primary GPU adapter and VRAM summary.
    #[serde(default)]
    pub gpu_name: String,
    /// Connected monitors summary.
    #[serde(default)]
    pub displays: String,
    /// Active renderer backend (`CPU` or `Direct2D GPU`).
    #[serde(default)]
    pub renderer_mode: String,
}

/// Summary of online font catalog download/removal state for Settings UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsFontManageView {
    /// Whether a font download or elevated install/removal is currently active.
    pub busy: bool,
    /// Font catalog ID currently being downloaded or removed (empty or `"batch"` when idle/batch).
    pub active_id: String,
    /// Download/install progress percentage in `0..=100`.
    pub progress: i32,
    /// Localized status banner shown inside the font manager card.
    pub status: String,
    /// Whether modifying `<install_dir>/assets/fonts` currently requires UAC elevation.
    pub requires_uac: bool,
    /// Whether the active download task can currently be canceled.
    #[serde(default)]
    pub can_cancel: bool,
    /// Whether the cloud font catalog is currently being fetched.
    #[serde(default)]
    pub catalog_loading: bool,
    /// Tag of the loaded cloud font catalog (for example `"v1.0.0"`).
    #[serde(default)]
    pub catalog_tag: String,
    /// Mirror source label that supplied the cloud catalog (`"CNB"` / `"GitHub"` / `"本地缓存"`).
    #[serde(default)]
    pub catalog_source: String,
    /// Non-empty when the last cloud catalog fetch failed.
    #[serde(default)]
    pub catalog_error: String,
    /// Non-empty when the last font download, local import, or removal failed.
    #[serde(default)]
    pub error: String,
}

/// Live registration state of a global hotkey shown in the Settings UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyStatusView {
    /// Whether the hotkey is currently registered and active.
    pub active: bool,
    /// Localized status text (for example `"已生效：Ctrl + Alt + D"` or conflict details).
    pub status: String,
}

/// Incremental update pushed from `glide-dock.exe` to the open settings window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsUpdate {
    /// Optional error/warning message surfaced as a transient toast in the settings UI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Toast tone for `error`: `"success"` for positive confirmations, anything
    /// else (or absent) renders as an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    /// Optional structured diagnostics view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics_view: Option<SettingsDiagnosticsView>,
    /// Updated configuration values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<SettingsValues>,
    /// Startup toggle + mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<(bool, StartupChoice)>,
    /// Refreshed catalog entries after installing or removing a font package.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_fonts: Option<Vec<FontCatalogEntry>>,
    /// Updated font download/UAC progress snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_manage: Option<SettingsFontManageView>,
    /// Whether Windows apps/system theme is dark.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_dark: Option<bool>,
    /// Latest updater snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_view: Option<SettingsUpdateView>,
    /// Updated global summon hotkey status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toggle_hotkey_status: Option<HotkeyStatusView>,
    /// Whether the settings window should be shown/focused.
    pub show: bool,
}

/// Incremental update pushed from `glide-dock.exe` to the standalone update window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateWindowUpdate {
    /// Latest updater snapshot to display.
    pub view: Option<SettingsUpdateView>,
    /// Active theme mode preference.
    pub theme: Option<ThemeMode>,
    /// Active accent color preference.
    pub accent: Option<AccentColor>,
    /// Whether Windows apps/system theme is dark.
    pub system_dark: Option<bool>,
    /// Whether the update window should be shown/focused.
    pub show: bool,
}

/// Incremental update pushed from `glide-dock.exe` to the notice dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeUpdate {
    /// Optional notice variant change.
    pub kind: Option<NoticeKind>,
    /// Theme preference.
    pub theme: Option<ThemeMode>,
    /// Whether Windows theme is dark.
    pub system_dark: Option<bool>,
    /// Status feedback text (e.g. copy confirmation).
    pub feedback: Option<String>,
    /// Whether the notice dialog should be shown/focused.
    pub show: bool,
}

/// Initial state piped via `stdin` when spawning `glide-settings.exe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiBootstrap {
    /// Initial window mode to display.
    pub mode: UiLaunchMode,
    /// Owner Dock HWND as a signed pointer-sized integer.
    pub dock_hwnd: isize,
    /// Application semantic version shown in Settings -> About.
    pub app_version: String,
    /// Discovered fonts available under `assets/fonts/`.
    #[serde(default)]
    pub available_fonts: Vec<FontCatalogEntry>,
    /// Initial settings values.
    pub values: SettingsValues,
    /// Whether logon startup is enabled.
    pub startup_enabled: bool,
    /// Preferred startup mode.
    pub startup_mode: StartupChoice,
    /// Whether this is a Microsoft Store build (StartupTask autostart, Store updates).
    #[serde(default)]
    pub store: bool,
    /// Current Windows dark theme flag.
    pub system_dark: bool,
    /// Initial updater status snapshot.
    pub update_view: SettingsUpdateView,
    /// Initial online font manager state and UAC hint.
    #[serde(default)]
    pub font_manage: SettingsFontManageView,
    /// Initial structured diagnostics snapshot so the page renders immediately without manual refresh.
    #[serde(default)]
    pub diagnostics_view: SettingsDiagnosticsView,
    /// Initial status of the global summon hotkey registration.
    #[serde(default)]
    pub toggle_hotkey_status: HotkeyStatusView,
    /// Random per-session token authenticating subsequent `WM_COPYDATA` frames.
    ///
    /// Delivered only over the private stdin pipe; every command/event frame must
    /// echo it so a foreign local process cannot impersonate either peer just by
    /// naming a valid HWND in `wparam`.
    #[serde(default)]
    pub session_token: String,
    /// Configuration directory, used as the initial folder for export/import dialogs.
    #[serde(default)]
    pub config_dir: String,
}

/// Authenticating envelope for `glide-settings.exe` -> `glide-dock.exe` frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsCommandFrame {
    /// Session token issued in [`UiBootstrap`]; empty frames are rejected.
    #[serde(default)]
    pub token: String,
    /// The command payload.
    pub command: SettingsCommand,
}

/// Authenticating envelope for `glide-dock.exe` -> `glide-settings.exe` frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockToUiEventFrame {
    /// Session token issued in [`UiBootstrap`]; empty frames are rejected.
    #[serde(default)]
    pub token: String,
    /// The event payload.
    pub event: DockToUiEvent,
}

/// Messages sent from `glide-settings.exe` -> `glide-dock.exe` via `WM_COPYDATA`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SettingsCommand {
    /// Registers the settings process's IPC HWND with `glide-dock.exe`.
    RegisterUiWindow(isize),
    /// Applies live appearance/behavior/motion/monitor values.
    Apply(Box<SettingsValues>),
    /// Opens the configuration directory in Explorer.
    OpenConfigDirectory,
    /// Opens the log directory in Explorer.
    OpenLogDirectory,
    /// Resets settings to defaults.
    Reset,
    /// Reloads `config.json` from disk.
    Reload,
    /// Changes logon autostart enabled state and mode.
    SetStartup {
        /// Whether autostart is enabled.
        enabled: bool,
        /// Requested startup mechanism.
        mode: StartupChoice,
    },
    /// Changes logon autostart mode without altering enablement.
    SetStartupMode(StartupChoice),
    /// Downloads and installs a font package by catalog ID (using UAC if needed).
    DownloadFont(String),
    /// Removes a downloaded font package directory by catalog ID (using UAC if needed).
    RemoveFont(String),
    /// Refreshes the cloud font catalog from `won114514/fonts`.
    RefreshFontCatalog,
    /// Downloads and installs multiple font packages in a batch with merged UAC elevation.
    DownloadFonts(Vec<String>),
    /// Removes multiple installed font packages in a batch with merged UAC elevation.
    RemoveFonts(Vec<String>),
    /// Cancels an active font download while preserving resumable `.download` checkpoints.
    CancelFontManage,
    /// Imports one or more local `.ttf` / `.otf` font files into `assets/fonts/`.
    ImportLocalFonts(Vec<String>),
    /// Writes a full or settings-only export to a path the user already picked.
    ///
    /// The file dialog runs in the settings process: a modal dialog on the Dock
    /// thread would outlive the 1500 ms `WM_COPYDATA` send timeout.
    ExportConfig {
        /// Destination file chosen in the save dialog.
        path: String,
        /// Which scope to write.
        scope: ConfigExportKind,
    },
    /// Imports a configuration file the user already picked. The file's own
    /// `kind` decides whether dock entries are replaced.
    ImportConfig {
        /// Source file chosen in the open dialog.
        path: String,
    },
    /// Opens `<exe_dir>/assets/fonts` in Windows Explorer.
    OpenFontsDirectory,
    /// Requests a fresh runtime diagnostics report.
    RefreshDiagnostics,
    /// Copies runtime diagnostics to the clipboard.
    CopyDiagnostics,
    /// Copies current motion tuning JSON to the clipboard.
    CopyMotionConfig,
    /// Triggers a manual update check.
    CheckForUpdates,
    /// Triggers an automatic update check if not recently checked or if a prior check failed.
    CheckForUpdatesIfNeeded,
    /// Starts or resumes downloading the discovered update installer.
    DownloadUpdate,
    /// Cancels the active update download while preserving resumable checkpoints.
    CancelUpdateDownload,
    /// Updates automatic update detection, popup notification, and smart route settings.
    SetUpdateConfig {
        /// Check for updates every time Glide-Dock launches.
        check_on_startup: bool,
        /// Periodic background check interval in hours (`0`, `1`, `6`, `12`, `24`).
        check_interval_hours: u32,
        /// Show an update notification popup when a new release is ready.
        notify_popup: bool,
        /// Route preference (`Smart`, `Cnb`, `Github`).
        #[serde(default)]
        route_mode: ReleaseRouteMode,
    },
    /// Downloads/launches the downloaded update installer.
    InstallUpdate,
    /// Opens CNB releases page.
    OpenCnbReleases,
    /// Opens GitHub releases page.
    OpenGithubReleases,
    /// Opens GitHub Issues page for feedback and bug reports.
    OpenGithubIssues,
    /// Opens the Microsoft Store product page (sponsor channel).
    OpenMicrosoftStore,
    /// Launches `secpol.msc` for the built-in admin notice dialog.
    OpenLocalSecurityPolicy,
    /// Copies the built-in admin registry command to the clipboard.
    CopyNoticeCommand,
    /// Requests `glide-dock.exe` to exit cleanly.
    QuitDock,
    /// Temporarily suspends or resumes global hotkeys while recording a shortcut.
    SuspendHotkeys(bool),
    /// Notifies `glide-dock.exe` that the settings UI process is closing.
    UiClosed,
}

/// Messages pushed from `glide-dock.exe` -> `glide-settings.exe` via `WM_COPYDATA`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DockToUiEvent {
    /// Updates settings window state (and optionally shows/focuses it).
    UpdateSettings(Box<SettingsUpdate>),
    /// Updates standalone update window state (and optionally shows/focuses it).
    UpdateWindow(Box<UpdateWindowUpdate>),
    /// Updates notice dialog state (and optionally shows/focuses it).
    UpdateNotice(NoticeUpdate),
    /// Requests `glide-settings.exe` to close cleanly.
    CloseUi,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_kind_excludes_legacy_update_ready() {
        assert_eq!(
            NoticeKind::parse("builtin-admin"),
            Some(NoticeKind::BuiltinAdminApproval)
        );
        assert_eq!(
            NoticeKind::parse("elevated"),
            Some(NoticeKind::ElevatedWarning)
        );
        assert_eq!(NoticeKind::parse("update-ready"), None);
    }

    #[test]
    fn roundtrips_update_window_ipc_messages() {
        let mode: UiLaunchMode =
            serde_json::from_str(&serde_json::to_string(&UiLaunchMode::Update).unwrap()).unwrap();
        assert_eq!(mode, UiLaunchMode::Update);

        let cmd_dl: SettingsCommand =
            serde_json::from_str(&serde_json::to_string(&SettingsCommand::DownloadUpdate).unwrap())
                .unwrap();
        assert!(matches!(cmd_dl, SettingsCommand::DownloadUpdate));

        let cmd_cancel: SettingsCommand = serde_json::from_str(
            &serde_json::to_string(&SettingsCommand::CancelUpdateDownload).unwrap(),
        )
        .unwrap();
        assert!(matches!(cmd_cancel, SettingsCommand::CancelUpdateDownload));

        let legacy_json = serde_json::json!({
            "managed": true,
            "checking": false,
            "downloading": false,
            "ready": false,
            "launching": false,
            "progress": 0,
            "status": "",
            "current_version": "0.5.2",
            "latest_version": "0.5.3",
            "release_notes": "",
            "source": "CNB",
            "cnb_status": "",
            "github_status": "",
            "last_check_text": ""
        });
        let view: SettingsUpdateView = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(view.installer_size, 0);
        assert!(!view.can_cancel);
        assert!(!view.has_partial);
        assert!(view.error.is_empty());

        let event = DockToUiEvent::UpdateWindow(Box::new(UpdateWindowUpdate {
            view: Some(SettingsUpdateView {
                latest_version: "0.5.3".into(),
                installer_size: 12_345_678,
                can_cancel: true,
                has_partial: true,
                error: String::new(),
                ..Default::default()
            }),
            theme: Some(ThemeMode::Dark),
            accent: Some(AccentColor::Teal),
            system_dark: Some(true),
            show: true,
        }));
        let decoded: DockToUiEvent =
            serde_json::from_slice(&serde_json::to_vec(&event).unwrap()).unwrap();
        match decoded {
            DockToUiEvent::UpdateWindow(update) => {
                assert!(update.show);
                assert_eq!(update.theme, Some(ThemeMode::Dark));
                assert_eq!(update.accent, Some(AccentColor::Teal));
                let v = update.view.expect("view");
                assert_eq!(v.installer_size, 12_345_678);
                assert!(v.can_cancel);
                assert!(v.has_partial);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn command_and_event_frames_roundtrip_with_token() {
        let frame = SettingsCommandFrame {
            token: "abc123".into(),
            command: SettingsCommand::SetStartup {
                enabled: true,
                mode: StartupChoice::Run,
            },
        };
        let decoded: SettingsCommandFrame =
            serde_json::from_slice(&serde_json::to_vec(&frame).unwrap()).unwrap();
        assert_eq!(decoded.token, "abc123");
        assert!(matches!(
            decoded.command,
            SettingsCommand::SetStartup {
                enabled: true,
                mode: StartupChoice::Run
            }
        ));

        let event = DockToUiEventFrame {
            token: "abc123".into(),
            event: DockToUiEvent::CloseUi,
        };
        let decoded: DockToUiEventFrame =
            serde_json::from_slice(&serde_json::to_vec(&event).unwrap()).unwrap();
        assert_eq!(decoded.token, "abc123");
        assert!(matches!(decoded.event, DockToUiEvent::CloseUi));
    }

    #[test]
    fn settings_update_omits_none_fields_and_roundtrips() {
        let update = SettingsUpdate {
            system_dark: Some(true),
            show: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&update).unwrap();
        assert!(!json.contains("available_fonts"));
        assert!(!json.contains("diagnostics_view"));
        assert!(!json.contains("update_view"));
        assert!(!json.contains("values"));
        let decoded: SettingsUpdate = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, update);
    }

    #[test]
    fn settings_values_and_bootstrap_token_default_when_missing() {
        let values: SettingsValues = serde_json::from_str("{}").unwrap();
        assert_eq!(values, SettingsValues::default());

        let frame: SettingsCommandFrame =
            serde_json::from_str(r#"{ "command": "Reload" }"#).unwrap();
        assert!(frame.token.is_empty());
        assert!(matches!(frame.command, SettingsCommand::Reload));
    }
}
