//! Persistent domain model: items, appearance, behavior and the top level
//! [`DockConfig`].
//!
//! Everything here is OS agnostic. Paths are opaque strings; the platform layer
//! decides how they are resolved.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::theme::{AccentColor, ThemeMode};

/// Current configuration schema version.
pub const CONFIG_VERSION: u32 = 7;

/// Largest supported hover magnification.
pub const MAX_HOVER_SCALE: f32 = 3.5;

/// Deserializes a persisted enum from its string identifier, falling back to
/// the type's default for unknown values instead of failing the whole config.
///
/// A single mistyped or version-residual identifier must not discard every
/// other setting; non-string values still error and are handled by the storage
/// layer's structural recovery.
pub(crate) fn deserialize_str_or_default<'de, D, T>(
    deserializer: D,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default,
{
    let value = String::deserialize(deserializer)?;
    Ok(parse(&value).unwrap_or_default())
}

/// How a dock entry should be started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchType {
    /// Resolve from the target and shortcut on load; never persisted after
    /// normalization.
    #[default]
    Auto,
    /// A regular Win32 executable, started with `CreateProcessW`.
    Exe,
    /// An unresolved `.lnk`: `target_path` is the shortcut file itself and is
    /// handed to the shell so its native semantics survive.
    #[serde(alias = "lnk")]
    Shortcut,
    /// A shell namespace item (`shell:::{GUID}`) such as This PC or the Recycle
    /// Bin, which has no filesystem path at all.
    #[serde(alias = "shell", alias = "virtual")]
    ShellItem,
    /// A file opened through `ShellExecuteExW`.
    File,
    /// A folder opened through `ShellExecuteExW`.
    Folder,
    /// A URL opened through `ShellExecuteExW`.
    Url,
    /// A packaged / Store app activated through its AppUserModelID.
    #[serde(alias = "packaged", alias = "uwp", alias = "store")]
    PackagedApp,
}

impl LaunchType {
    fn from_id(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Self::Auto,
            "exe" => Self::Exe,
            "shortcut" | "lnk" => Self::Shortcut,
            "shell_item" | "shell" | "virtual" => Self::ShellItem,
            "file" => Self::File,
            "folder" => Self::Folder,
            "url" => Self::Url,
            "packaged_app" | "packaged" | "uwp" | "store" => Self::PackagedApp,
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for LaunchType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_str_or_default(deserializer, Self::from_id)
    }
}

/// The kind of a dock entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// An executable, shortcut or packaged application.
    #[default]
    Application,
    /// A regular file opened through the shell.
    File,
    /// A directory opened in Explorer.
    Folder,
    /// A built-in action button such as the Windows Start menu.
    Widget,
    /// A visual separator.
    Separator,
}

impl ItemKind {
    fn from_id(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "application" => Self::Application,
            "file" => Self::File,
            "folder" => Self::Folder,
            "widget" => Self::Widget,
            "separator" => Self::Separator,
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for ItemKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_str_or_default(deserializer, Self::from_id)
    }
}

/// A single dock entry.
///
/// `target_path` is the single source of truth for launching: shortcuts are
/// fully resolved into it (plus `arguments` / `working_directory`) when the
/// entry is added, so a persisted config never depends on the original `.lnk`
/// still existing on disk.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockItem {
    /// Stable identifier. Never changes when items are reordered.
    pub id: u32,
    /// Entry kind.
    pub kind: ItemKind,
    /// How the entry should be started.
    #[serde(default)]
    pub launch_type: LaunchType,
    /// Label rendered in tooltips and menus.
    pub display_name: String,
    /// Resolved launch target: `.exe`, file, folder, URL, bare AUMID,
    /// `shell:::{GUID}` namespace name, or an unresolved `.lnk` path.
    pub target_path: String,
    /// Custom icon carried by the original shortcut, as `path,index`.
    ///
    /// The index may be negative (a resource ID, e.g. `shell32.dll,-21764`) and
    /// is always written explicitly, including `,0`. `None` means "use the
    /// target's own icon".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_location: Option<String>,
    /// User-assigned custom icon override (`custom/<file>` or `pack/<pack_id>/<rel_path>`).
    ///
    /// Takes precedence over the active icon pack and the item's native icon.
    /// `None` falls back to the active icon pack (if any), then the item's own icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_icon: Option<String>,
    /// Arguments carried by the original shortcut.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    /// Working directory carried by the original shortcut.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
}

impl DockItem {
    /// Creates an application item from a path.
    #[must_use]
    pub fn application(id: u32, name: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            id,
            kind: ItemKind::Application,
            launch_type: LaunchType::Exe,
            display_name: name.into(),
            target_path: path.into(),
            ..Self::default()
        }
    }

    /// Creates a packaged / Store application entry from its AppUserModelID.
    #[must_use]
    pub fn packaged_app(id: u32, name: impl Into<String>, aumid: impl Into<String>) -> Self {
        Self {
            id,
            kind: ItemKind::Application,
            launch_type: LaunchType::PackagedApp,
            display_name: name.into(),
            target_path: aumid.into(),
            ..Self::default()
        }
    }

    /// Creates a built-in widget action.
    #[must_use]
    pub fn widget(id: u32, name: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            id,
            kind: ItemKind::Widget,
            launch_type: LaunchType::File,
            display_name: name.into(),
            target_path: action.into(),
            ..Self::default()
        }
    }

    /// Creates a visual separator.
    #[must_use]
    pub fn separator(id: u32) -> Self {
        Self {
            id,
            kind: ItemKind::Separator,
            launch_type: LaunchType::File,
            display_name: "分隔线".to_string(),
            ..Self::default()
        }
    }

    /// Resolves an [`LaunchType::Auto`] entry from its target.
    #[must_use]
    pub fn infer_launch_type(&self) -> LaunchType {
        if self.launch_type != LaunchType::Auto {
            return self.launch_type;
        }
        if self.kind == ItemKind::Separator || self.kind == ItemKind::Widget {
            return LaunchType::File;
        }
        infer_launch_type(&self.target_path, self.kind)
    }

    /// Normalizes fields that can be inferred.
    pub fn normalize(&mut self) {
        self.target_path = canonical_shell_target(&self.target_path);
        self.launch_type = self.infer_launch_type();
        if self.kind == ItemKind::Separator {
            self.icon_location = None;
            self.custom_icon = None;
        } else {
            if self.kind == ItemKind::Widget {
                self.icon_location = None;
            } else if let Some(location) = &self.icon_location {
                let trimmed = location.trim();
                self.icon_location = (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
            if let Some(custom) = &self.custom_icon {
                self.custom_icon =
                    crate::icon_packs::CustomIconRef::parse(custom).map(|r| r.to_storage_string());
            }
        }
    }

    /// Case-insensitive identity used to de-duplicate entries.
    ///
    /// Returns `None` for separators and for entries without a target path,
    /// which must never be merged into one another. Entries sharing a target but
    /// differing in arguments or working directory are distinct and both kept.
    /// `icon_location` is deliberately excluded: identity is *what gets
    /// launched*, not which icon it wears.
    #[must_use]
    pub fn dedup_key(&self) -> Option<String> {
        if self.kind == ItemKind::Separator {
            return None;
        }
        let target = self.target_path.trim();
        if target.is_empty() {
            return None;
        }
        let arguments = self.arguments.as_deref().unwrap_or("").trim();
        let workdir = self.working_directory.as_deref().unwrap_or("").trim();
        let mut key = String::with_capacity(target.len() + arguments.len() + workdir.len() + 2);
        push_ascii_lowercase(&mut key, target);
        key.push('\u{0}');
        key.push_str(arguments);
        key.push('\u{0}');
        push_ascii_lowercase(&mut key, workdir);
        Some(key)
    }

    /// Returns `true` when this item has a usable path.
    #[must_use]
    pub fn has_path(&self) -> bool {
        self.kind == ItemKind::Separator || !self.target_path.trim().is_empty()
    }

    /// Human readable name, falling back to the file name.
    #[must_use]
    pub fn label(&self) -> &str {
        if self.display_name.trim().is_empty() {
            file_stem(&self.target_path)
        } else {
            &self.display_name
        }
    }
}

/// Dock placement. Only [`DockPosition::Bottom`] is implemented in v0.1 but the
/// field is persisted so future versions can migrate without data loss.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    /// Dock along the bottom edge of the work area.
    #[default]
    Bottom,
    /// Dock along the top edge.
    Top,
    /// Dock along the left edge.
    Left,
    /// Dock along the right edge.
    Right,
}

impl DockPosition {
    fn from_id(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "bottom" => Self::Bottom,
            "top" => Self::Top,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for DockPosition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_str_or_default(deserializer, Self::from_id)
    }
}

/// Z-order behavior of the dock window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DockLayer {
    /// Just above the wallpaper/desktop, below normal application windows.
    #[default]
    Desktop,
    /// Normal application Z-order: stays in the normal window band and rises to foreground on click.
    Dynamic,
    /// Always above normal windows.
    Topmost,
}

impl DockLayer {
    fn from_id(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "desktop" => Self::Desktop,
            "dynamic" => Self::Dynamic,
            "topmost" => Self::Topmost,
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for DockLayer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_str_or_default(deserializer, Self::from_id)
    }
}

/// Font identifier for text rendered inside the Dock itself.
///
/// Defaults to `"system"` (Windows DirectWrite shared OS font cache, keeping
/// resident memory minimal), and accepts `"follow-zh"` (for English slot pairing)
/// or any catalog ID distributed by the standalone `won114514/fonts` repository
/// (including `"noto-sans-sc"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockFont(String);

impl Default for DockFont {
    fn default() -> Self {
        Self::system()
    }
}

impl DockFont {
    /// Reserved identifier selecting the Windows system font stack (`Segoe UI` / Microsoft YaHei).
    pub const SYSTEM_ID: &'static str = crate::fonts::SYSTEM_FONT_ID;

    /// Default bundled Chinese font identifier (`assets/fonts/NotoSansSC/`).
    pub const DEFAULT_BUNDLED_ID: &'static str = crate::fonts::DEFAULT_BUNDLED_FONT_ID;

    /// Reserved English-slot identifier indicating English text follows the selected Chinese font.
    pub const FOLLOW_ZH_ID: &'static str = crate::fonts::FOLLOW_ZH_FONT_ID;

    /// Creates the default system font selector.
    #[must_use]
    pub fn system() -> Self {
        Self(Self::SYSTEM_ID.to_string())
    }

    /// Creates the bundled Noto Sans SC font selector.
    #[cfg(test)]
    #[must_use]
    pub fn noto_sans_sc() -> Self {
        Self(Self::DEFAULT_BUNDLED_ID.to_string())
    }

    /// Creates the `"follow-zh"` selector for English text pairing.
    #[must_use]
    pub fn follow_zh() -> Self {
        Self(Self::FOLLOW_ZH_ID.to_string())
    }

    /// Returns the normalized identifier persisted in `config.json`.
    #[must_use]
    pub fn as_id(&self) -> &str {
        &self.0
    }

    /// Parses a UI or configuration identifier, falling back to `"system"` when empty.
    #[must_use]
    pub fn from_id(value: &str) -> Self {
        Self(crate::fonts::normalize_font_id(value))
    }

    /// Parses an English font slot identifier (`"system"`, `"follow-zh"`, or catalog ID).
    #[must_use]
    pub fn from_en_id(value: &str) -> Self {
        Self(crate::fonts::normalize_en_font_id(value))
    }

    /// Returns `true` when this selector points to the OS system font stack.
    #[must_use]
    pub fn is_system(&self) -> bool {
        self.0 == Self::SYSTEM_ID
    }

    /// Returns `true` when this selector follows the active Chinese font.
    #[must_use]
    pub fn is_follow_zh(&self) -> bool {
        self.0 == Self::FOLLOW_ZH_ID
    }
}

impl Serialize for DockFont {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_id())
    }
}

impl<'de> Deserialize<'de> for DockFont {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_id(&value))
    }
}

/// Requested rendering policy. A runtime fallback never changes this preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    /// Render with the software backend.
    Cpu,
    /// Prefer the hardware backend when available.
    Gpu,
    /// Select a backend automatically.
    #[default]
    #[serde(other)]
    Auto,
}

impl RenderMode {
    /// Choices in display order, shared between settings and tray menus.
    pub const ALL: [Self; 3] = [Self::Auto, Self::Cpu, Self::Gpu];

    /// Localized backend preference, independent of the active backend.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "智能选择",
            Self::Cpu => "CPU 软件渲染",
            Self::Gpu => "GPU 硬件加速",
        }
    }
}

/// Visual material style of the dock background capsule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BackgroundStyle {
    /// Live DWM `HostBackdropBrush` acrylic blur (`r = 18 * scale`) with theme tint.
    #[default]
    Frosted,
    /// Live system backdrop with optional curved refraction.
    LiquidGlass,
    /// Lightweight lens drawn without sampling desktop content.
    LiquidLite,
    /// Minimal glass painted directly onto the Dock surface.
    ModernGlass,
    /// Multicolour gradient drawn without native backdrop effects.
    Aurora,
    /// Live DWM `HostBackdropBrush` light crystal blur (`r = 6 * scale`) with sheer tint.
    Crystal,
    /// Borderless, shadowless sheer transparent glass without backdrop blur.
    ClearGlass,
    /// Borderless, shadowless translucent tinted glass without backdrop blur.
    Translucent,
    /// Completely transparent background (no fill, no blur); preserves invisible hit zone.
    Transparent,
}

impl BackgroundStyle {
    /// All presets in settings and tray menu order.
    pub const ALL: [Self; 9] = [
        Self::Frosted,
        Self::LiquidGlass,
        Self::LiquidLite,
        Self::ModernGlass,
        Self::Aurora,
        Self::Crystal,
        Self::ClearGlass,
        Self::Translucent,
        Self::Transparent,
    ];

    /// Stable snake_case identifier persisted in `config.json` and IPC payloads.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Frosted => "frosted",
            Self::LiquidGlass => "liquid_glass",
            Self::LiquidLite => "liquid_lite",
            Self::ModernGlass => "modern_glass",
            Self::Aurora => "aurora",
            Self::Crystal => "crystal",
            Self::ClearGlass => "clear_glass",
            Self::Translucent => "translucent",
            Self::Transparent => "transparent",
        }
    }

    /// Concise localized label shown in tray quick-pick menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Frosted => "毛玻璃",
            Self::LiquidGlass => "液态玻璃",
            Self::LiquidLite => "轻量液态玻璃",
            Self::ModernGlass => "极简现代玻璃",
            Self::Aurora => "极光",
            Self::Crystal => "晶透玻璃",
            Self::ClearGlass => "清透玻璃",
            Self::Translucent => "极简半透",
            Self::Transparent => "纯透明",
        }
    }

    /// Parses a persisted or UI identifier.
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|style| style.id() == value)
    }

    /// Returns `true` when this style uses a live `Windows.UI.Composition`
    /// `HostBackdropBrush` below the foreground.
    #[must_use]
    pub const fn uses_native_backdrop(self) -> bool {
        matches!(self, Self::Frosted | Self::LiquidGlass | Self::Crystal)
    }

    /// Nominal backdrop blur radius in DIP before DPI scaling.
    #[must_use]
    pub const fn blur_radius_dip(self) -> f32 {
        match self {
            Self::Frosted => 18.0,
            Self::LiquidGlass => 5.0,
            Self::Crystal => 6.0,
            Self::LiquidLite
            | Self::ModernGlass
            | Self::Aurora
            | Self::ClearGlass
            | Self::Translucent
            | Self::Transparent => 0.0,
        }
    }

    /// Direct2D `Saturation` factor applied after host-backdrop blur.
    #[must_use]
    pub const fn saturation(self) -> f32 {
        match self {
            Self::Frosted => 1.06,
            Self::LiquidGlass => 1.15,
            Self::Crystal => 1.12,
            Self::LiquidLite
            | Self::ModernGlass
            | Self::Aurora
            | Self::ClearGlass
            | Self::Translucent
            | Self::Transparent => 1.0,
        }
    }

    /// Effective style when native `HostBackdropBrush` is unavailable.
    #[must_use]
    pub const fn fallback_without_native_backdrop(self) -> Self {
        match self {
            Self::Frosted => Self::Translucent,
            Self::Crystal => Self::ClearGlass,
            Self::LiquidGlass => Self::LiquidLite,
            other => other,
        }
    }
}

impl Serialize for BackgroundStyle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for BackgroundStyle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_id(&value).unwrap_or_default())
    }
}

/// Visual appearance, expressed in device independent pixels.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Appearance {
    /// Icon edge length in DIP.
    pub icon_size: f32,
    /// Gap between two icon slots in DIP.
    pub spacing: f32,
    /// Inner padding of the dock background in DIP.
    pub padding: f32,
    /// Dock background corner radius in DIP.
    pub corner_radius: f32,
    /// Background opacity, `0.0..=1.0`.
    pub opacity: f32,
    /// Color theme selection.
    pub theme: ThemeMode,
    /// Accent color used for indicators and selection.
    pub accent: AccentColor,
    /// Dock position.
    pub position: DockPosition,
    /// Z-order behavior.
    pub layer: DockLayer,
    /// Distance from the work-area edge in DIP.
    pub edge_margin: f32,
    /// Background material used for the Dock surface.
    pub background_style: BackgroundStyle,
    /// Apply curved refraction to the compositor backdrop. Off keeps uniform diffusion.
    #[serde(default)]
    pub liquid_window_refraction: bool,
    /// Strengthen edge refraction in the compositor when live refraction is enabled.
    pub precise_liquid_refraction: bool,
    /// Rendering policy for the main Dock window.
    pub render_mode: RenderMode,
    /// Chinese/CJK font used globally across the Dock, settings, update, and notice windows.
    pub dock_font: DockFont,
    /// Independent Latin/English font used globally (`"system"`, `"follow-zh"`, or catalog ID).
    pub dock_font_en: DockFont,
    /// Active icon pack identifier; empty string uses native application icons.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon_pack: String,
}

impl<'de> Deserialize<'de> for Appearance {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(default)]
        struct AppearanceWire {
            icon_size: f32,
            spacing: f32,
            padding: f32,
            corner_radius: f32,
            opacity: f32,
            theme: ThemeMode,
            accent: AccentColor,
            position: DockPosition,
            layer: DockLayer,
            edge_margin: f32,
            background_style: Option<BackgroundStyle>,
            frosted_glass: Option<bool>,
            liquid_window_refraction: bool,
            precise_liquid_refraction: bool,
            render_mode: Option<RenderMode>,
            gpu_acceleration: Option<bool>,
            dock_font: DockFont,
            dock_font_en: DockFont,
            icon_pack: String,
        }

        impl Default for AppearanceWire {
            fn default() -> Self {
                let defaults = Appearance::default();
                Self {
                    icon_size: defaults.icon_size,
                    spacing: defaults.spacing,
                    padding: defaults.padding,
                    corner_radius: defaults.corner_radius,
                    opacity: defaults.opacity,
                    theme: defaults.theme,
                    accent: defaults.accent,
                    position: defaults.position,
                    layer: defaults.layer,
                    edge_margin: defaults.edge_margin,
                    background_style: None,
                    frosted_glass: None,
                    liquid_window_refraction: defaults.liquid_window_refraction,
                    precise_liquid_refraction: defaults.precise_liquid_refraction,
                    render_mode: None,
                    gpu_acceleration: None,
                    dock_font: defaults.dock_font,
                    dock_font_en: defaults.dock_font_en,
                    icon_pack: defaults.icon_pack,
                }
            }
        }

        let wire = AppearanceWire::deserialize(deserializer)?;
        let background_style = match wire.background_style {
            Some(style) => style,
            None => match wire.frosted_glass {
                Some(false) => BackgroundStyle::Translucent,
                Some(true) | None => BackgroundStyle::Frosted,
            },
        };
        Ok(Self {
            icon_size: wire.icon_size,
            spacing: wire.spacing,
            padding: wire.padding,
            corner_radius: wire.corner_radius,
            opacity: wire.opacity,
            theme: wire.theme,
            accent: wire.accent,
            position: wire.position,
            layer: wire.layer,
            edge_margin: wire.edge_margin,
            background_style,
            liquid_window_refraction: wire.liquid_window_refraction,
            precise_liquid_refraction: wire.precise_liquid_refraction,
            render_mode: wire.render_mode.unwrap_or(match wire.gpu_acceleration {
                Some(true) => RenderMode::Gpu,
                Some(false) => RenderMode::Cpu,
                None => RenderMode::Auto,
            }),
            dock_font: wire.dock_font,
            dock_font_en: wire.dock_font_en,
            icon_pack: wire.icon_pack,
        })
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            icon_size: 48.0,
            spacing: 18.0,
            padding: 14.0,
            corner_radius: 20.0,
            opacity: 0.78,
            theme: ThemeMode::System,
            accent: AccentColor::Blue,
            position: DockPosition::Bottom,
            layer: DockLayer::Desktop,
            edge_margin: 10.0,
            background_style: BackgroundStyle::Frosted,
            liquid_window_refraction: true,
            precise_liquid_refraction: false,
            render_mode: RenderMode::Auto,
            dock_font: DockFont::system(),
            dock_font_en: DockFont::system(),
            icon_pack: String::new(),
        }
    }
}

impl Appearance {
    /// Clamps every field into its supported range.
    pub fn normalize(&mut self) {
        self.icon_size = clamp_finite(self.icon_size, 24.0, 128.0, 48.0);
        self.spacing = clamp_finite(self.spacing, 0.0, 48.0, 18.0);
        self.padding = clamp_finite(self.padding, 4.0, 48.0, 14.0);
        self.corner_radius = clamp_finite(self.corner_radius, 0.0, 64.0, 20.0);
        self.opacity = clamp_finite(self.opacity, 0.0, 1.0, 0.78);
        self.edge_margin = clamp_finite(self.edge_margin, 0.0, 200.0, 10.0);
        self.dock_font = DockFont::from_id(self.dock_font.as_id());
        self.dock_font_en = DockFont::from_en_id(self.dock_font_en.as_id());
        self.icon_pack = crate::icon_packs::normalize_icon_pack_id(&self.icon_pack);
    }
}

/// One of the six hover animation presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HoverPreset {
    /// Apple-style distance falloff magnification (default).
    #[default]
    GlideZoom,
    /// Gentle vertical hop on hover.
    Bounce,
    /// Staggered wave travelling from the hovered icon outwards.
    Wave,
    /// Press-led interaction with a subtle hover cue.
    FluidPress,
    /// Soft accent halo with a breathing pulse.
    Glow,
    /// Small 3D-looking tilt that follows the pointer.
    Perspective,
}

impl HoverPreset {
    /// All presets in settings order.
    pub const ALL: [Self; 6] = [
        Self::GlideZoom,
        Self::Bounce,
        Self::Wave,
        Self::FluidPress,
        Self::Glow,
        Self::Perspective,
    ];

    /// Stable identifier used by the configuration file and the settings app.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::GlideZoom => "glide_zoom",
            Self::Bounce => "bounce",
            Self::Wave => "wave",
            Self::FluidPress => "fluid_press",
            Self::Glow => "glow",
            Self::Perspective => "perspective",
        }
    }

    /// Short human readable label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::GlideZoom => "Glide Zoom",
            Self::Bounce => "Bounce",
            Self::Wave => "Wave",
            Self::FluidPress => "Fluid Press",
            Self::Glow => "Glow",
            Self::Perspective => "Perspective",
        }
    }

    /// Parses a persisted identifier. Unknown values are rejected so the caller
    /// can fall back to the default instead of failing the whole configuration.
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.id() == value)
    }

    /// Suggested launch preset shown as a hint in the settings app.
    #[cfg(test)]
    #[must_use]
    pub fn recommended_launch(self) -> LaunchPreset {
        match self {
            Self::Bounce => LaunchPreset::TripleBounce,
            Self::Wave | Self::Glow => LaunchPreset::RippleLaunch,
            Self::GlideZoom | Self::FluidPress | Self::Perspective => LaunchPreset::GlideLaunch,
        }
    }
}

impl Serialize for HoverPreset {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for HoverPreset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_id(&value).unwrap_or_default())
    }
}

/// One of the four application launch animation presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LaunchPreset {
    /// Quick grow, lift and settle (default).
    #[default]
    GlideLaunch,
    /// Three decreasing bounces.
    TripleBounce,
    /// Expanding accent ring with a small icon scale.
    RippleLaunch,
    /// Stronger halo and scale pulse.
    PulseLaunch,
}

impl LaunchPreset {
    /// All presets in settings order.
    pub const ALL: [Self; 4] = [
        Self::GlideLaunch,
        Self::TripleBounce,
        Self::RippleLaunch,
        Self::PulseLaunch,
    ];

    /// Stable identifier used by the configuration file and the settings app.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::GlideLaunch => "glide_launch",
            Self::TripleBounce => "triple_bounce",
            Self::RippleLaunch => "ripple_launch",
            Self::PulseLaunch => "pulse_launch",
        }
    }

    /// Short human readable label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::GlideLaunch => "Glide Launch",
            Self::TripleBounce => "Triple Bounce",
            Self::RippleLaunch => "Ripple Launch",
            Self::PulseLaunch => "Pulse Launch",
        }
    }

    /// Parses a persisted identifier.
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.id() == value)
    }
}

impl Serialize for LaunchPreset {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for LaunchPreset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_id(&value).unwrap_or_default())
    }
}

/// All persisted motion settings.
///
/// The UI writes this section; the runtime derives spring constants and
/// preset-specific timelines from it inside `dock_core::motion`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionConfig {
    /// Master switch for every visual animation.
    pub enabled: bool,
    /// Honour the Windows "animation effects" accessibility setting.
    pub respect_reduced_motion: bool,
    /// Hover animation preset.
    pub hover_preset: HoverPreset,
    /// Launch animation preset.
    pub launch_preset: LaunchPreset,
    /// Maximum icon scale under the pointer.
    pub max_scale: f32,
    /// Magnification attenuation radius in icon slots.
    pub range_slots: f32,
    /// Baseline hover transition duration in milliseconds (180 ms = 1.0×).
    pub hover_ms: u32,
    /// Spring elasticity in `0..=1`; higher means more bounce.
    pub elasticity: f32,
}

impl Default for MotionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            respect_reduced_motion: true,
            hover_preset: HoverPreset::GlideZoom,
            launch_preset: LaunchPreset::GlideLaunch,
            max_scale: 1.65,
            range_slots: 2.5,
            hover_ms: 180,
            elasticity: 0.75,
        }
    }
}

impl MotionConfig {
    /// Clamps every field into its supported range.
    pub fn normalize(&mut self) {
        self.max_scale = clamp_finite(self.max_scale, 1.05, MAX_HOVER_SCALE, 1.65);
        self.range_slots = clamp_finite(self.range_slots, 0.5, 8.0, 2.5);
        self.hover_ms = clamp_u32(self.hover_ms, 80, 400, 180);
        self.elasticity = clamp_finite(self.elasticity, 0.0, 1.0, 0.75);
    }
}

/// Auto-hide activation strategy when [`Behavior::auto_hide`] is enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoHideMode {
    /// Hide whenever the dock is idle and not hovered.
    #[default]
    Always,
    /// Hide only when a visible application window overlaps the dock area.
    Smart,
}

impl AutoHideMode {
    fn from_id(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "always" => Self::Always,
            "smart" => Self::Smart,
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for AutoHideMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_str_or_default(deserializer, Self::from_id)
    }
}

/// Modifier keys for a global Win32 hotkey chord.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyModifiers {
    /// Control modifier (`MOD_CONTROL`).
    pub ctrl: bool,
    /// Alt modifier (`MOD_ALT`).
    pub alt: bool,
    /// Shift modifier (`MOD_SHIFT`).
    pub shift: bool,
    /// Windows key modifier (`MOD_WIN`).
    pub win: bool,
}

impl HotkeyModifiers {
    /// Returns `true` when at least one modifier key is active.
    #[must_use]
    pub const fn any(self) -> bool {
        self.ctrl || self.alt || self.shift || self.win
    }
}

/// Configurable global hotkey binding (`modifiers` + Windows virtual-key code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyBinding {
    /// Whether this hotkey should be registered with Windows.
    pub enabled: bool,
    /// Modifier chord.
    pub modifiers: HotkeyModifiers,
    /// Windows Virtual-Key code (e.g. `0x44` for `D`, `0x20` for `Space`).
    pub key: u32,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self::default_toggle()
    }
}

impl HotkeyBinding {
    /// Default global shortcut (`Ctrl + Alt + D`) to summon/hide the dock.
    #[must_use]
    pub const fn default_toggle() -> Self {
        Self {
            enabled: true,
            modifiers: HotkeyModifiers {
                ctrl: true,
                alt: true,
                shift: false,
                win: false,
            },
            key: 0x44, // 'D'
        }
    }

    /// Returns `true` when `key` is a supported non-modifier Windows virtual key.
    #[must_use]
    pub const fn is_valid_key(key: u32) -> bool {
        matches!(
            key,
            0x20
                | 0x21..=0x28
                | 0x2D..=0x2E
                | 0x30..=0x39
                | 0x41..=0x5A
                | 0x70..=0x7B
                | 0xBA..=0xC0
                | 0xDB..=0xDF
        )
    }

    /// Returns `true` when this binding can be registered via `RegisterHotKey`.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        Self::is_valid_key(self.key) && (self.modifiers.any() || matches!(self.key, 0x70..=0x7B))
    }

    /// Repairs invalid fields back to `fallback`.
    pub fn normalize_with(&mut self, fallback: Self) {
        if !self.is_valid() {
            let enabled = self.enabled;
            *self = fallback;
            self.enabled = enabled && self.is_valid();
        }
    }

    /// Human-readable display label (for example `"Ctrl + Alt + D"`).
    #[must_use]
    pub fn format_label(&self) -> String {
        if !self.is_valid() {
            return "未设置".to_string();
        }
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.modifiers.ctrl {
            parts.push("Ctrl");
        }
        if self.modifiers.alt {
            parts.push("Alt");
        }
        if self.modifiers.shift {
            parts.push("Shift");
        }
        if self.modifiers.win {
            parts.push("Win");
        }
        let key_name = virtual_key_label(self.key);
        let mut label = parts.join(" + ");
        if !label.is_empty() {
            label.push_str(" + ");
        }
        label.push_str(&key_name);
        label
    }
}

fn virtual_key_label(key: u32) -> String {
    match key {
        0x20 => "Space".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        0x23 => "End".to_string(),
        0x24 => "Home".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x30..=0x39 => char::from_u32(key).unwrap_or('0').to_string(),
        0x41..=0x5A => char::from_u32(key).unwrap_or('A').to_string(),
        0x70..=0x7B => format!("F{}", key - 0x6F),
        0xBA => ";".to_string(),
        0xBB => "=".to_string(),
        0xBC => ",".to_string(),
        0xBD => "-".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xC0 => "`".to_string(),
        0xDB => "[".to_string(),
        0xDC => "\\".to_string(),
        0xDD => "]".to_string(),
        0xDE => "'".to_string(),
        _ => format!("0x{key:02X}"),
    }
}

/// Interaction and animation behavior toggles.
///
/// Numeric motion parameters live in [`MotionConfig`]; this struct only keeps
/// user-facing behaviour switches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Behavior {
    /// Enables the cursor driven hover layer.
    pub magnification: bool,
    /// Automatically hide the dock when idle or covered.
    pub auto_hide: bool,
    /// Auto-hide activation rule (`Always` or `Smart`).
    pub auto_hide_mode: AutoHideMode,
    /// Delay before hiding, in milliseconds.
    pub auto_hide_delay_ms: u32,
    /// Reveal the dock when the pointer dwells along the screen edge.
    #[serde(default = "default_true")]
    pub edge_reveal: bool,
    /// Pause always-on-top while a true fullscreen application is active.
    #[serde(default = "default_true")]
    pub yield_to_fullscreen: bool,
    /// Prevent accidental drag-reorder, drag-removal, and file-drop edits.
    pub locked: bool,
    /// Focus/restore or minimize an already-running application on click.
    #[serde(default = "default_true")]
    pub focus_running_window: bool,
    /// Play the selected launch animation when an item starts.
    pub launch_animation: bool,
    /// Show the hovered item's name above the dock.
    pub show_tooltips: bool,
    /// Show a dot below running applications.
    pub show_running_indicator: bool,
    /// Global shortcut to summon/hide the dock to the frontmost layer.
    #[serde(default = "HotkeyBinding::default_toggle")]
    pub toggle_hotkey: HotkeyBinding,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            magnification: true,
            auto_hide: false,
            auto_hide_mode: AutoHideMode::Always,
            auto_hide_delay_ms: 450,
            edge_reveal: true,
            yield_to_fullscreen: true,
            locked: false,
            focus_running_window: true,
            launch_animation: true,
            show_tooltips: true,
            show_running_indicator: true,
            toggle_hotkey: HotkeyBinding::default_toggle(),
        }
    }
}

impl Behavior {
    /// Clamps every field into its supported range.
    pub fn normalize(&mut self) {
        self.auto_hide_delay_ms = self.auto_hide_delay_ms.clamp(100, 10_000);
        self.toggle_hotkey
            .normalize_with(HotkeyBinding::default_toggle());
    }
}

/// Monitor selection and offset. Consumed by the multi-monitor milestone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorConfig {
    /// Display device id; empty selects the primary monitor.
    pub display_id: String,
    /// Horizontal offset from the centered position, in DIP.
    pub offset: f32,
}

impl MonitorConfig {
    /// Clamps every field into its supported range.
    pub fn normalize(&mut self) {
        self.offset = clamp_finite(self.offset, -500.0, 500.0, 0.0);
    }
}

/// The complete persisted configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockConfig {
    /// Schema version.
    pub version: u32,
    /// Visual appearance.
    pub appearance: Appearance,
    /// Behavior.
    pub behavior: Behavior,
    /// Motion presets and timing parameters.
    pub motion: MotionConfig,
    /// Monitor selection.
    pub monitor: MonitorConfig,
    /// Ordered dock entries.
    pub items: Vec<DockItem>,
    /// Next id to hand out.
    pub next_item_id: u32,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            appearance: Appearance::default(),
            behavior: Behavior::default(),
            motion: MotionConfig::default(),
            monitor: MonitorConfig::default(),
            items: Vec::new(),
            next_item_id: 1,
        }
    }
}

impl DockConfig {
    /// Repairs the configuration in place: clamped ranges, unique ids, unique
    /// target paths, trimmed labels and a consistent `next_item_id`.
    ///
    /// The repair is intentionally conservative: entries are never dropped
    /// because their target is missing, only entries without any path at all.
    pub fn normalize(&mut self) {
        if self.version == 0 {
            self.version = CONFIG_VERSION;
        }
        self.appearance.normalize();
        self.behavior.normalize();
        self.motion.normalize();
        self.monitor.normalize();
        for item in &mut self.items {
            item.normalize();
        }

        self.items.retain(|item| item.has_path());
        for item in &mut self.items {
            if item.kind == ItemKind::Separator {
                if item.display_name != "分隔线" {
                    item.display_name = "分隔线".to_string();
                }
                item.target_path.clear();
                item.icon_location = None;
                item.custom_icon = None;
                item.arguments = None;
                item.working_directory = None;
                continue;
            }
            let trimmed_len = item.display_name.trim().len();
            if trimmed_len != item.display_name.len() {
                item.display_name = item.display_name.trim().to_string();
            }
            if item.display_name.is_empty() {
                // A packaged app's target is an AUMID (`Package_Family!App`), not a
                // path; `file_stem` would truncate it at the first dot.
                item.display_name = if item.launch_type == LaunchType::PackagedApp {
                    item.target_path.trim().to_string()
                } else {
                    file_stem(&item.target_path).to_string()
                };
            }
            if item.display_name.is_empty() {
                item.display_name = "Untitled".to_string();
            }
            if let Some(arguments) = &item.arguments
                && arguments.trim().is_empty()
            {
                item.arguments = None;
            }
            if let Some(dir) = &item.working_directory
                && dir.trim().is_empty()
            {
                item.working_directory = None;
            }
        }

        // De-duplicate on the full entry identity (target + shortcut + arguments
        // + working directory), case-insensitively, keeping the first occurrence
        // so the user's ordering wins. Separators and target-less shell shortcuts
        // are never merged.
        let mut seen: std::collections::HashSet<String> =
            std::collections::HashSet::with_capacity(self.items.len());
        self.items.retain(|item| match item.dedup_key() {
            None => true,
            Some(key) => seen.insert(key),
        });

        // Make sure every item owns a unique, non-zero id. The first occurrence
        // of a duplicated id keeps it; every other entry gets the smallest free
        // value that is not reserved by a uniquely identified item.
        let mut reserved: std::collections::HashSet<u32> =
            std::collections::HashSet::with_capacity(self.items.len());
        for item in &self.items {
            if item.id != 0 {
                reserved.insert(item.id);
            }
        }
        let mut assigned: std::collections::HashSet<u32> =
            std::collections::HashSet::with_capacity(self.items.len());
        let mut next_free = 1u32;
        for item in &mut self.items {
            if item.id != 0 && assigned.insert(item.id) {
                continue;
            }
            while reserved.contains(&next_free) || assigned.contains(&next_free) {
                match next_free.checked_add(1) {
                    Some(next) => next_free = next,
                    None => break,
                }
            }
            item.id = next_free;
            assigned.insert(next_free);
            next_free = next_free.saturating_add(1);
        }

        let max_id = self.items.iter().map(|item| item.id).max().unwrap_or(0);
        self.next_item_id = self.next_item_id.max(max_id.saturating_add(1)).max(1);
    }

    /// Allocates the next unused id.
    pub fn allocate_id(&mut self) -> u32 {
        let mut id = self.next_item_id.max(1);
        while self.items.iter().any(|item| item.id == id) {
            match id.checked_add(1) {
                Some(next) => id = next,
                None => break,
            }
        }
        self.next_item_id = id.saturating_add(1);
        id
    }

    /// Appends an item unless its identity is already present.
    ///
    /// Returns the index of the inserted (or existing) entry.
    #[cfg(test)]
    pub fn upsert_item(&mut self, item: DockItem) -> usize {
        if let Some(key) = item.dedup_key()
            && let Some(index) = self
                .items
                .iter()
                .position(|existing| existing.dedup_key().as_deref() == Some(key.as_str()))
        {
            return index;
        }
        self.items.push(item);
        self.items.len() - 1
    }
}

/// Extracts the file stem from a Windows or POSIX style path.
#[must_use]
pub fn file_stem(path: &str) -> &str {
    let name = path
        .rsplit(['\\', '/'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(path);
    match name.rfind('.') {
        Some(index) if index > 0 => &name[..index],
        _ => name,
    }
}

/// Lowercase extension of a path or URL, without the dot.
#[must_use]
pub fn file_extension(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Returns `true` when the target is a package AUMID or an AppsFolder path.
#[must_use]
pub fn is_packaged_target(target: &str) -> bool {
    let target = target.trim();
    if target
        .to_ascii_lowercase()
        .starts_with("shell:appsfolder\\")
    {
        return true;
    }
    // AUMIDs look like `PackageFamilyName!AppId`: no slash, backslash or colon.
    target.contains('!') && !target.contains('\\') && !target.contains('/') && !target.contains(':')
}

/// Returns `true` when the string is an http(s) URL.
#[must_use]
pub fn is_url(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Returns `true` when the target is a shell namespace parsing name such as
/// `shell:::{GUID}` (This PC, Recycle Bin, Control Panel) rather than a
/// filesystem path. `shell:AppsFolder\…` is a packaged app, not a namespace item.
#[must_use]
pub fn is_shell_item_target(target: &str) -> bool {
    let trimmed = target.trim();
    trimmed.to_ascii_lowercase().starts_with("shell:::") || trimmed.starts_with("::{")
}

/// Canonical parsing name of the Recycle Bin namespace folder.
pub const RECYCLE_BIN_TARGET: &str = "shell:::{645FF040-5081-101B-9F08-00AA002F954E}";

/// Returns `true` when the target is the Recycle Bin namespace folder.
#[must_use]
pub fn is_recycle_bin_target(target: &str) -> bool {
    target.trim().eq_ignore_ascii_case(RECYCLE_BIN_TARGET)
}

/// Rewrites a bare `::{GUID}` namespace name into the canonical `shell:::{GUID}`
/// form the shell accepts. Every other target is returned unchanged.
#[must_use]
pub fn canonical_shell_target(target: &str) -> String {
    let trimmed = target.trim();
    if trimmed.starts_with("::{") {
        format!("shell:{trimmed}")
    } else {
        target.to_string()
    }
}

/// Maps a launch target onto its native strategy.
///
/// This is the single source of truth shared by [`DockItem::infer_launch_type`]
/// and the platform resolver, so the two can never drift apart.
#[must_use]
pub fn infer_launch_type(target: &str, kind: ItemKind) -> LaunchType {
    let target = target.trim();
    if is_shell_item_target(target) {
        return LaunchType::ShellItem;
    }
    if is_packaged_target(target) {
        return LaunchType::PackagedApp;
    }
    if is_url(target) {
        return LaunchType::Url;
    }
    let extension = file_extension(target);
    if extension == "lnk" {
        return LaunchType::Shortcut;
    }
    if extension == "exe" || extension == "com" {
        return LaunchType::Exe;
    }
    if kind == ItemKind::Folder {
        return LaunchType::Folder;
    }
    if kind == ItemKind::Application && extension.is_empty() {
        return LaunchType::Shortcut;
    }
    LaunchType::File
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn clamp_u32(value: u32, min: u32, max: u32, fallback: u32) -> u32 {
    if value == 0 {
        fallback
    } else {
        value.clamp(min, max)
    }
}

fn default_true() -> bool {
    true
}

fn push_ascii_lowercase(out: &mut String, text: &str) {
    for ch in text.chars() {
        out.push(ch.to_ascii_lowercase());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(id: u32, name: &str, path: &str) -> DockItem {
        DockItem {
            id,
            kind: ItemKind::Application,
            display_name: name.to_string(),
            target_path: path.to_string(),
            ..DockItem::default()
        }
    }

    #[test]
    fn separators_survive_normalization_and_are_not_deduplicated() {
        let mut config = DockConfig::default();
        config.items.push(DockItem::separator(2));
        config.items.push(DockItem::separator(3));
        config.normalize();
        assert_eq!(config.items.len(), 2);
        assert!(
            config
                .items
                .iter()
                .all(|item| item.kind == ItemKind::Separator && item.display_name == "分隔线")
        );
    }

    #[test]
    fn start_widget_is_stable_and_deduplicated_by_action() {
        let mut config = DockConfig::default();
        config
            .items
            .push(DockItem::widget(1, "开始菜单", "start_menu"));
        config
            .items
            .push(DockItem::widget(2, "开始菜单", "start_menu"));
        config.normalize();
        assert_eq!(config.items.len(), 1);
        assert_eq!(config.items[0].kind, ItemKind::Widget);
        assert_eq!(config.items[0].target_path, "start_menu");
    }

    #[test]
    fn dock_layer_defaults_to_desktop_and_parses_snake_case() {
        assert_eq!(Appearance::default().layer, DockLayer::Desktop);
        let appearance: Appearance =
            serde_json::from_str(r#"{ "layer": "dynamic" }"#).expect("layer");
        assert_eq!(appearance.layer, DockLayer::Dynamic);
    }

    #[test]
    fn launch_types_are_inferred_from_targets() {
        let exe = sample_item(1, "Notepad", "C:\\Windows\\notepad.exe");
        assert_eq!(exe.infer_launch_type(), LaunchType::Exe);

        let folder = DockItem {
            kind: ItemKind::Folder,
            target_path: "D:\\Projects".into(),
            ..DockItem::default()
        };
        assert_eq!(folder.infer_launch_type(), LaunchType::Folder);

        let shortcut = DockItem {
            target_path: "C:\\Users\\me\\Desktop\\App.lnk".into(),
            ..DockItem::default()
        };
        assert_eq!(shortcut.infer_launch_type(), LaunchType::Shortcut);

        let shell_item = DockItem {
            kind: ItemKind::Folder,
            target_path: "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".into(),
            ..DockItem::default()
        };
        assert_eq!(shell_item.infer_launch_type(), LaunchType::ShellItem);

        let packaged = DockItem::packaged_app(
            2,
            "Calculator",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        );
        assert_eq!(packaged.infer_launch_type(), LaunchType::PackagedApp);

        let mut explicit = exe;
        explicit.launch_type = LaunchType::File;
        assert_eq!(explicit.infer_launch_type(), LaunchType::File);
    }

    #[test]
    fn recycle_bin_target_is_recognized_case_insensitively() {
        assert!(is_recycle_bin_target(RECYCLE_BIN_TARGET));
        assert!(is_recycle_bin_target(
            "shell:::{645ff040-5081-101b-9f08-00aa002f954e}"
        ));
        assert!(is_recycle_bin_target(&format!("  {RECYCLE_BIN_TARGET}  ")));
        assert!(!is_recycle_bin_target(
            "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
        ));
        assert!(!is_recycle_bin_target("C:\\Windows\\notepad.exe"));
    }

    #[test]
    fn default_config_is_empty_and_versioned() {
        let config = DockConfig::default();
        assert_eq!(config.version, CONFIG_VERSION);
        assert!(config.items.is_empty());
        assert_eq!(config.next_item_id, 1);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let json = r#"{ "items": [ { "id": 7, "display_name": "Notepad", "target_path": "C:\\Windows\\notepad.exe" } ] }"#;
        let mut config: DockConfig = serde_json::from_str(json).expect("valid json");
        config.normalize();
        assert_eq!(config.version, CONFIG_VERSION);
        assert_eq!(config.appearance.icon_size, 48.0);
        assert_eq!(config.items.len(), 1);
        assert_eq!(config.items[0].kind, ItemKind::Application);
        assert_eq!(config.items[0].launch_type, LaunchType::Exe);
    }

    #[test]
    fn round_trip_preserves_items() {
        let mut config = DockConfig::default();
        config.items.push(DockItem {
            id: 3,
            kind: ItemKind::Folder,
            launch_type: LaunchType::Folder,
            display_name: "Projects".into(),
            target_path: "D:\\Projects".into(),
            icon_location: Some("C:\\Icons\\projects.ico,0".into()),
            custom_icon: Some("custom/0123456789abcdef.png".into()),
            arguments: Some("--flag".into()),
            working_directory: Some("D:\\Projects".into()),
        });
        config.appearance.icon_pack = "macos-rounded".into();
        config.normalize();
        let json = serde_json::to_string(&config).expect("serialize");
        let restored: DockConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored, config);
    }

    #[test]
    fn deduplicates_case_insensitively() {
        let mut config = DockConfig::default();
        config.items.push(sample_item(1, "A", "C:\\Apps\\Tool.exe"));
        config.items.push(sample_item(2, "B", "c:\\apps\\tool.EXE"));
        config.normalize();
        assert_eq!(config.items.len(), 1);
        assert_eq!(config.items[0].display_name, "A");
    }

    #[test]
    fn fixes_duplicate_and_zero_ids() {
        let mut config = DockConfig::default();
        config.items.push(sample_item(4, "A", "C:\\a.exe"));
        config.items.push(sample_item(4, "B", "C:\\b.exe"));
        config.items.push(sample_item(0, "C", "C:\\c.exe"));
        config.normalize();
        let mut ids: Vec<u32> = config.items.iter().map(|item| item.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2, 4]);
        assert_eq!(config.next_item_id, 5);
    }

    #[test]
    fn clamps_invalid_ranges() {
        let mut appearance = Appearance {
            icon_size: f32::NAN,
            spacing: -4.0,
            padding: 999.0,
            opacity: 4.0,
            ..Appearance::default()
        };
        appearance.normalize();
        assert_eq!(appearance.icon_size, 48.0);
        assert_eq!(appearance.spacing, 0.0);
        assert_eq!(appearance.padding, 48.0);
        assert_eq!(appearance.opacity, 1.0);

        appearance.opacity = -0.5;
        appearance.normalize();
        assert_eq!(appearance.opacity, 0.0);

        appearance.opacity = 0.0;
        appearance.normalize();
        assert_eq!(appearance.opacity, 0.0);
    }

    #[test]
    fn background_style_round_trips_and_migrates_legacy_frosted_flag() {
        for style in BackgroundStyle::ALL {
            let json = serde_json::to_string(&style).expect("serialize");
            let restored: BackgroundStyle = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(restored, style);
            assert!(!style.label().is_empty());
        }
        let unknown: BackgroundStyle =
            serde_json::from_str("\"unknown_material\"").expect("fallback");
        assert_eq!(unknown, BackgroundStyle::Frosted);

        let legacy_off: DockConfig =
            serde_json::from_str(r#"{"appearance":{"frosted_glass":false}}"#)
                .expect("load legacy frosted_glass=false");
        assert_eq!(
            legacy_off.appearance.background_style,
            BackgroundStyle::Translucent
        );
        assert_eq!(legacy_off.appearance.render_mode, RenderMode::Auto);

        let legacy_on: DockConfig =
            serde_json::from_str(r#"{"appearance":{"frosted_glass":true}}"#)
                .expect("load legacy frosted_glass=true");
        assert_eq!(
            legacy_on.appearance.background_style,
            BackgroundStyle::Frosted
        );

        let mut config = legacy_off;
        config.appearance.render_mode = RenderMode::Gpu;
        config.appearance.background_style = BackgroundStyle::Crystal;
        let saved = serde_json::to_string(&config).expect("save the updated preference");
        let reloaded: DockConfig = serde_json::from_str(&saved).expect("reload the preference");
        assert_eq!(reloaded.appearance.render_mode, RenderMode::Gpu);
        assert_eq!(
            reloaded.appearance.background_style,
            BackgroundStyle::Crystal
        );
    }

    #[test]
    fn render_mode_migrates_boolean_and_only_writes_explicit_policy() {
        assert_eq!(Appearance::default().render_mode, RenderMode::Auto);
        for (json, expected) in [
            (r#"{}"#, RenderMode::Auto),
            (r#"{"gpu_acceleration":false}"#, RenderMode::Cpu),
            (r#"{"gpu_acceleration":true}"#, RenderMode::Gpu),
            (
                r#"{"render_mode":"auto","gpu_acceleration":false}"#,
                RenderMode::Auto,
            ),
            (r#"{"render_mode":"future"}"#, RenderMode::Auto),
        ] {
            let value: Appearance = serde_json::from_str(json).unwrap();
            assert_eq!(value.render_mode, expected);
            let saved = serde_json::to_value(value).unwrap();
            assert!(saved.get("gpu_acceleration").is_none());
            assert_eq!(
                saved["render_mode"],
                serde_json::to_value(expected).unwrap()
            );
        }
    }

    #[test]
    fn local_materials_require_no_backdrop() {
        assert_eq!(BackgroundStyle::ALL.len(), 9);
        for style in [
            BackgroundStyle::LiquidLite,
            BackgroundStyle::ModernGlass,
            BackgroundStyle::Aurora,
        ] {
            assert!(!style.uses_native_backdrop());
            assert_eq!(style.fallback_without_native_backdrop(), style);
            assert_eq!(style.blur_radius_dip(), 0.0);
        }
    }

    #[test]
    fn liquid_glass_preference_deserializes_and_unknown_falls_back_to_frosted() {
        let config: DockConfig =
            serde_json::from_str(r#"{"appearance":{"background_style":"liquid_glass"}}"#)
                .expect("load liquid_glass");
        assert_eq!(
            config.appearance.background_style,
            BackgroundStyle::LiquidGlass
        );
        let fallback: DockConfig =
            serde_json::from_str(r#"{"appearance":{"background_style":"future_material"}}"#)
                .expect("load future_material");
        assert_eq!(
            fallback.appearance.background_style,
            BackgroundStyle::Frosted
        );
    }

    #[test]
    fn liquid_window_refraction_defaults_on_and_round_trips() {
        let legacy: DockConfig =
            serde_json::from_str(r#"{"appearance":{"background_style":"liquid_glass"}}"#)
                .expect("load legacy liquid_glass");
        assert!(legacy.appearance.liquid_window_refraction);

        let mut config = legacy;
        config.appearance.liquid_window_refraction = true;
        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: DockConfig = serde_json::from_str(&saved).expect("deserialize");
        assert!(reloaded.appearance.liquid_window_refraction);

        let values = crate::settings_ipc::SettingsValues::from_config(&reloaded);
        let values_json = serde_json::to_string(&values).expect("serialize values");
        let values_back: crate::settings_ipc::SettingsValues =
            serde_json::from_str(&values_json).expect("deserialize values");
        assert!(values_back.appearance.liquid_window_refraction);

        let mut off = config;
        off.appearance.liquid_window_refraction = false;
        let off_json = serde_json::to_string(&off).expect("serialize off");
        let off_back: DockConfig = serde_json::from_str(&off_json).expect("deserialize off");
        assert!(!off_back.appearance.liquid_window_refraction);
    }

    #[test]
    fn precise_liquid_refraction_defaults_off_and_keeps_the_choice_while_disabled() {
        assert!(!Appearance::default().precise_liquid_refraction);
        let mut config: DockConfig = serde_json::from_str(
            r#"{"appearance":{"background_style":"liquid_glass","liquid_window_refraction":true}}"#,
        )
        .unwrap();
        assert!(!config.appearance.precise_liquid_refraction);
        config.appearance.precise_liquid_refraction = true;
        config.appearance.liquid_window_refraction = false;
        config.normalize();
        let saved = serde_json::to_string(&config).unwrap();
        let reloaded: DockConfig = serde_json::from_str(&saved).unwrap();
        assert!(reloaded.appearance.precise_liquid_refraction);
        assert!(!reloaded.appearance.liquid_window_refraction);

        use crate::settings_ipc::SettingsValues;
        let values = SettingsValues::from_config(&reloaded);
        let wire = serde_json::to_string(&values).unwrap();
        let decoded: SettingsValues = serde_json::from_str(&wire).unwrap();
        assert!(decoded.appearance.precise_liquid_refraction);
        assert!(!decoded.appearance.liquid_window_refraction);
    }

    #[test]
    fn label_falls_back_to_file_stem() {
        let item = sample_item(1, "", "C:\\Program Files\\My App\\my app.exe");
        assert_eq!(item.label(), "my app");
    }

    #[test]
    fn upsert_keeps_existing_entry() {
        let mut config = DockConfig::default();
        config.upsert_item(sample_item(1, "A", "C:\\a.exe"));
        let index = config.upsert_item(sample_item(2, "A again", "c:\\A.exe"));
        assert_eq!(index, 0);
        assert_eq!(config.items.len(), 1);
    }

    #[test]
    fn allocate_id_skips_used_values() {
        let mut config = DockConfig::default();
        config.items.push(sample_item(1, "A", "C:\\a.exe"));
        config.next_item_id = 1;
        assert_eq!(config.allocate_id(), 2);
        assert_eq!(config.next_item_id, 3);
    }

    #[test]
    fn motion_defaults_match_the_spec() {
        let motion = MotionConfig::default();
        assert_eq!(motion.hover_preset, HoverPreset::GlideZoom);
        assert_eq!(motion.launch_preset, LaunchPreset::GlideLaunch);
        assert!((motion.max_scale - 1.65).abs() < f32::EPSILON);
        assert!((motion.range_slots - 2.5).abs() < f32::EPSILON);
        assert_eq!(motion.hover_ms, 180);
        assert!((motion.elasticity - 0.75).abs() < f32::EPSILON);
        assert!(motion.enabled);
        assert!(motion.respect_reduced_motion);
    }

    #[test]
    fn motion_normalizes_invalid_values() {
        let mut motion = MotionConfig {
            max_scale: f32::NAN,
            range_slots: -1.0,
            hover_ms: 0,
            elasticity: 4.0,
            ..MotionConfig::default()
        };
        motion.normalize();
        assert!((motion.max_scale - 1.65).abs() < f32::EPSILON);
        assert!((motion.range_slots - 0.5).abs() < f32::EPSILON);
        assert_eq!(motion.hover_ms, 180);
        assert!((motion.elasticity - 1.0).abs() < f32::EPSILON);

        motion.max_scale = 10.0;
        motion.normalize();
        assert!((motion.max_scale - MAX_HOVER_SCALE).abs() < f32::EPSILON);
    }

    #[test]
    fn preset_ids_round_trip_and_unknowns_fall_back() {
        for preset in HoverPreset::ALL {
            let json = serde_json::to_string(&preset).expect("serialize");
            let restored: HoverPreset = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(restored, preset);
        }
        for preset in LaunchPreset::ALL {
            let json = serde_json::to_string(&preset).expect("serialize");
            let restored: LaunchPreset = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(restored, preset);
        }
        let unknown: HoverPreset = serde_json::from_str("\"disco\"").expect("fallback");
        assert_eq!(unknown, HoverPreset::GlideZoom);
        let unknown: LaunchPreset = serde_json::from_str("\"moon\"").expect("fallback");
        assert_eq!(unknown, LaunchPreset::GlideLaunch);
    }

    #[test]
    fn recommendations_cover_every_hover_preset() {
        for preset in HoverPreset::ALL {
            let _ = preset.recommended_launch();
            assert!(!preset.label().is_empty());
        }
        for preset in LaunchPreset::ALL {
            assert!(!preset.label().is_empty());
        }
    }

    #[test]
    fn dock_font_defaults_to_system_and_unknowns_fall_back() {
        assert_eq!(Appearance::default().dock_font, DockFont::system());
        assert_eq!(Appearance::default().dock_font_en, DockFont::system());

        let legacy: Appearance = serde_json::from_str("{}").expect("legacy appearance");
        assert_eq!(legacy.dock_font, DockFont::system());
        assert_eq!(legacy.dock_font_en, DockFont::system());

        let mut config = DockConfig::default();
        config.appearance.dock_font = DockFont::from_id("LXGW-WenKai");
        config.appearance.dock_font_en = DockFont::from_en_id("open-runde");
        let saved = serde_json::to_string(&config).expect("serialize dock fonts");
        let reloaded: DockConfig = serde_json::from_str(&saved).expect("deserialize dock fonts");
        assert_eq!(reloaded.appearance.dock_font.as_id(), "lxgw-wenkai");
        assert_eq!(reloaded.appearance.dock_font_en.as_id(), "open-runde");

        assert_eq!(DockFont::from_id(""), DockFont::system());
        assert_eq!(DockFont::from_id("System"), DockFont::system());
        assert_eq!(DockFont::from_id("noto-sans-sc"), DockFont::noto_sans_sc());
        assert_eq!(DockFont::from_en_id("follow-zh"), DockFont::follow_zh());
    }

    #[test]
    fn hotkey_binding_formats_and_validates_modifiers() {
        let toggle = HotkeyBinding::default_toggle();
        assert!(toggle.enabled);
        assert!(toggle.is_valid());
        assert_eq!(toggle.format_label(), "Ctrl + Alt + D");

        let bare_alpha = HotkeyBinding {
            enabled: true,
            modifiers: HotkeyModifiers::default(),
            key: 0x41,
        };
        assert!(!bare_alpha.is_valid());

        let bare_f12 = HotkeyBinding {
            enabled: true,
            modifiers: HotkeyModifiers::default(),
            key: 0x7B,
        };
        assert!(bare_f12.is_valid());
        assert_eq!(bare_f12.format_label(), "F12");
    }

    #[test]
    fn legacy_behavior_defaults_new_practical_fields_and_ignores_pin_hotkey() {
        let mut config: DockConfig = serde_json::from_str(
            r#"{
                "version": 3,
                "behavior": {
                    "auto_hide": true,
                    "auto_hide_delay_ms": 0,
                    "pin_hotkey": { "enabled": true, "modifiers": { "ctrl": true, "alt": true }, "key": 84 }
                }
            }"#,
        )
        .expect("legacy behavior");
        config.normalize();
        assert!(config.behavior.auto_hide);
        assert_eq!(config.behavior.auto_hide_mode, AutoHideMode::Always);
        assert_eq!(config.behavior.auto_hide_delay_ms, 100);
        assert!(config.behavior.edge_reveal);
        assert!(config.behavior.yield_to_fullscreen);
        assert!(!config.behavior.locked);
        assert!(config.behavior.focus_running_window);
        assert_eq!(
            config.behavior.toggle_hotkey,
            HotkeyBinding::default_toggle()
        );
    }

    #[test]
    fn unknown_persisted_enum_values_fall_back_to_defaults() {
        let config: DockConfig = serde_json::from_str(
            r#"{
                "version": 4,
                "appearance": { "theme": "sepia", "accent": "chartreuse", "position": "middle", "layer": "orbit" },
                "behavior": { "auto_hide_mode": "sometimes" },
                "items": [ { "id": 1, "kind": "hologram", "launch_type": "teleport", "target_path": "C:\\a.exe" } ]
            }"#,
        )
        .expect("unknown enums must not fail the whole config");
        assert_eq!(config.appearance.theme, ThemeMode::System);
        assert_eq!(config.appearance.accent, AccentColor::Blue);
        assert_eq!(config.appearance.position, DockPosition::Bottom);
        assert_eq!(config.appearance.layer, DockLayer::Desktop);
        assert_eq!(config.behavior.auto_hide_mode, AutoHideMode::Always);
        assert_eq!(config.items[0].kind, ItemKind::Application);
        assert_eq!(config.items[0].launch_type, LaunchType::Auto);
    }

    #[test]
    fn launch_type_aliases_still_deserialize() {
        let item: DockItem = serde_json::from_str(
            r#"{ "id": 1, "launch_type": "lnk", "target_path": "C:\\a.lnk" }"#,
        )
        .expect("lnk alias");
        assert_eq!(item.launch_type, LaunchType::Shortcut);
        let store: DockItem =
            serde_json::from_str(r#"{ "id": 2, "launch_type": "uwp", "target_path": "App!App" }"#)
                .expect("uwp alias");
        assert_eq!(store.launch_type, LaunchType::PackagedApp);
    }

    #[test]
    fn dedup_keeps_distinct_arguments_and_drops_targetless_entries() {
        let mut config = DockConfig::default();
        let mut a = sample_item(1, "A", "C:\\App\\tool.exe");
        a.arguments = Some("--profile one".into());
        let mut b = sample_item(2, "B", "C:\\App\\tool.exe");
        b.arguments = Some("--profile two".into());
        config.items.push(a);
        config.items.push(b);
        // Without `shortcut_path` there is no second path to fall back on, so an
        // entry with no target at all is unusable and must be dropped.
        config.items.push(sample_item(3, "S1", ""));
        config.items.push(sample_item(4, "S2", "   "));
        config.normalize();
        assert_eq!(config.items.len(), 2, "distinct arguments survive");
        assert!(config.items.iter().all(|item| item.has_path()));
    }

    #[test]
    fn dedup_ignores_icon_location() {
        let mut config = DockConfig::default();
        let mut a = sample_item(1, "A", "C:\\App\\tool.exe");
        a.icon_location = Some("C:\\Icons\\one.ico,0".into());
        let mut b = sample_item(2, "B", "C:\\App\\tool.exe");
        b.icon_location = Some("C:\\Icons\\two.ico,3".into());
        config.items.push(a);
        config.items.push(b);
        config.normalize();
        assert_eq!(config.items.len(), 1, "identity is the launch target");
        assert_eq!(
            config.items[0].icon_location.as_deref(),
            Some("C:\\Icons\\one.ico,0"),
            "the first occurrence wins"
        );
    }

    #[test]
    fn normalize_canonicalizes_shell_namespace_targets() {
        let mut item = DockItem {
            kind: ItemKind::Folder,
            target_path: "::{645FF040-5081-101B-9F08-00AA002F954E}".into(),
            icon_location: Some("   ".into()),
            ..DockItem::default()
        };
        item.normalize();
        assert_eq!(
            item.target_path,
            "shell:::{645FF040-5081-101B-9F08-00AA002F954E}"
        );
        assert_eq!(item.launch_type, LaunchType::ShellItem);
        assert_eq!(item.icon_location, None, "blank icon location clears");
    }

    #[test]
    fn allocate_id_near_u32_max_does_not_panic() {
        let mut config = DockConfig::default();
        config.items.push(sample_item(u32::MAX, "A", "C:\\a.exe"));
        config.next_item_id = u32::MAX;
        config.normalize();
        let _ = config.allocate_id();
    }

    #[test]
    fn packaged_app_empty_name_keeps_aumid() {
        let mut config = DockConfig::default();
        config.items.push(DockItem::packaged_app(
            1,
            "",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        ));
        config.normalize();
        assert_eq!(
            config.items[0].display_name,
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        );
    }

    #[test]
    fn normalize_assigns_smallest_free_unique_ids_for_large_batches() {
        let mut config = DockConfig::default();
        // Mix uniquely reserved IDs, duplicates, and zeroes across 200 items.
        config.items.push(sample_item(2, "Two", "C:\\app_two.exe"));
        config
            .items
            .push(sample_item(5, "Five", "C:\\app_five.exe"));
        config
            .items
            .push(sample_item(5, "FiveDupId", "C:\\app_five_b.exe"));
        config
            .items
            .push(sample_item(0, "Zero", "C:\\app_zero.exe"));
        for i in 0..196u32 {
            let id = if i % 3 == 0 { 2 } else { 0 };
            config.items.push(sample_item(
                id,
                &format!("App {i}"),
                &format!("C:\\batch\\app_{i}.exe"),
            ));
        }
        config.normalize();
        assert_eq!(config.items.len(), 200);
        // First occurrence of reserved IDs 2 and 5 are kept; colliding items
        // receive the smallest free IDs (1, 3, 4, 6, ...).
        assert_eq!(config.items[0].id, 2);
        assert_eq!(config.items[1].id, 5);
        assert_eq!(config.items[2].id, 1);
        assert_eq!(config.items[3].id, 3);
        assert_eq!(config.items[4].id, 4);
        assert_eq!(config.items[5].id, 6);
        let unique: std::collections::HashSet<u32> = config.items.iter().map(|i| i.id).collect();
        assert_eq!(unique.len(), 200);
        assert!(!unique.contains(&0));
        assert!(config.next_item_id > 200);
    }
}
