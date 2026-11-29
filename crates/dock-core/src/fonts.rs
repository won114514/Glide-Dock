//! Pure data metadata types for Glide-Dock's bundled and optional fonts.

use serde::{Deserialize, Serialize};

/// Embedded canonical catalog JSON shipped inside the workspace.
pub const BUILTIN_FONT_CATALOG_JSON: &str = include_str!("../../../assets/fonts/catalog.json");

/// Reserved font ID selecting the default Windows system font stack.
pub const SYSTEM_FONT_ID: &str = "system";

/// Default bundled Chinese font ID (`assets/fonts/NotoSansSC/`).
pub const DEFAULT_BUNDLED_FONT_ID: &str = "noto-sans-sc";

/// Reserved English font ID indicating Latin glyphs should follow the selected Chinese font.
pub const FOLLOW_ZH_FONT_ID: &str = "follow-zh";

/// Script coverage classification for a catalog font entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontLanguage {
    /// Chinese / CJK typeface (usually also covers basic Latin glyphs).
    #[default]
    Zh,
    /// Latin / English typeface.
    En,
    /// Explicitly marketed for both Chinese and English UI usage.
    Both,
}

impl FontLanguage {
    /// Short localized script label shown in font pickers.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Zh => "中文",
            Self::En => "英文",
            Self::Both => "中英",
        }
    }

    /// Whether the font includes Chinese/CJK glyphs.
    #[must_use]
    pub const fn supports_chinese(self) -> bool {
        matches!(self, Self::Zh | Self::Both)
    }

    /// Whether the font is suitable as a primary Latin/English font.
    #[must_use]
    pub const fn supports_english(self) -> bool {
        matches!(self, Self::En | Self::Both)
    }
}

/// Metadata entry describing one font directory under `assets/fonts/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontCatalogEntry {
    /// Stable kebab-case identifier persisted in configuration files.
    pub id: String,
    /// Human-readable display name shown in UI pickers and diagnostics.
    pub name: String,
    /// Exact OpenType/DirectWrite typographic family name inside the font files.
    pub family: String,
    /// Primary script coverage (`zh`, `en`, or `both`).
    #[serde(default)]
    pub language: FontLanguage,
    /// Subdirectory name relative to `assets/fonts/`.
    pub dir: String,
    /// Font filenames inside `dir` (`.ttf` / `.otf`).
    pub files: Vec<String>,
    /// License summary string (for example `"SIL OFL 1.1"`).
    pub license: String,
    /// Whether this font directory is part of the lightweight default set.
    #[serde(default)]
    pub bundled: bool,
    /// Total disk byte size across the resolved font files (populated at runtime).
    #[serde(default)]
    pub total_bytes: u64,
    /// Whether the font files are currently present on disk under `assets/fonts/`.
    #[serde(default)]
    pub installed: bool,
}

/// Download metadata for one archived font package attached to a Release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontReleaseAsset {
    /// Catalog font identifier (matches [`FontCatalogEntry::id`]).
    pub id: String,
    /// Subdirectory name relative to `assets/fonts/`.
    pub dir: String,
    /// Release zip archive filename (e.g. `"Glide-Dock-font-smiley-sans.zip"`).
    pub archive: String,
    /// Exact archive byte length.
    pub archive_bytes: u64,
    /// Lowercase hex SHA-256 checksum of the zip archive.
    pub sha256: String,
}

/// Release font manifest (`Glide-Dock-fonts-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontReleaseManifest {
    /// Manifest schema version (currently `1`).
    pub version: u32,
    /// Release tag string (for example `"v0.4.5"`).
    pub tag: String,
    /// Archived font packages attached to the release.
    pub fonts: Vec<FontReleaseAsset>,
}

impl FontCatalogEntry {
    /// Formats a combo-box display label including name and script tag.
    #[must_use]
    pub fn picker_label(&self) -> String {
        format!("{}（{}）", self.name, self.language.badge())
    }
}

/// Normalizes a font identifier into canonical lowercase kebab-case (`"system"` fallback).
#[must_use]
pub fn normalize_font_id(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(SYSTEM_FONT_ID) {
        return SYSTEM_FONT_ID.to_string();
    }
    trimmed.to_ascii_lowercase()
}

/// Resolves the UI-facing English font ID, preserving `"follow-zh"` alongside `"system"` and catalog IDs.
#[must_use]
pub fn normalize_en_font_id(value: &str) -> String {
    let normalized = normalize_font_id(value);
    if normalized == FOLLOW_ZH_FONT_ID {
        return FOLLOW_ZH_FONT_ID.to_string();
    }
    normalized
}
