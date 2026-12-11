//! Pure data metadata types for Glide-Dock's cloud and installed optional fonts.

use serde::{Deserialize, Deserializer, Serialize};

/// Reserved font ID selecting the default Windows system font stack.
pub const SYSTEM_FONT_ID: &str = "system";

/// Default Chinese font ID (`"noto-sans-sc"`) preferred if locally installed.
pub const DEFAULT_BUNDLED_FONT_ID: &str = "noto-sans-sc";

/// Reserved English font ID indicating Latin glyphs should follow the selected Chinese font.
pub const FOLLOW_ZH_FONT_ID: &str = "follow-zh";

/// Script coverage classification for a catalog font entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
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

impl<'de> Deserialize<'de> for FontLanguage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::models::deserialize_str_or_default(deserializer, |value| {
            Some(match value.trim().to_ascii_lowercase().as_str() {
                "zh" => Self::Zh,
                "en" => Self::En,
                "both" => Self::Both,
                _ => return None,
            })
        })
    }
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

/// Metadata entry describing one font package under `assets/fonts/` or in cloud `catalog.json`.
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
    /// Whether this font directory is part of the lightweight recommended set.
    #[serde(default)]
    pub bundled: bool,
    /// Release zip archive filename (e.g. `"Glide-Dock-font-smiley-sans.zip"`).
    #[serde(default)]
    pub archive: String,
    /// Exact downloadable archive byte length (populated from cloud `catalog.json`).
    #[serde(default)]
    pub archive_bytes: u64,
    /// Lowercase hex SHA-256 checksum of the zip archive (populated from cloud `catalog.json`).
    #[serde(default)]
    pub sha256: String,
    /// Total disk byte size across the resolved installed font files (populated at runtime).
    #[serde(default)]
    pub total_bytes: u64,
    /// Whether the font files are currently present on disk under `assets/fonts/`.
    #[serde(default)]
    pub installed: bool,
    /// Whether this font package was imported locally rather than fetched from the cloud catalog.
    #[serde(default)]
    pub local: bool,
}

/// Cloud font catalog published in `won114514/fonts` Releases (`catalog.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudFontCatalog {
    /// Catalog schema version (`2` for release `catalog.json`, `0` when decoded from legacy array).
    #[serde(default)]
    pub version: u32,
    /// Release tag string (for example `"v1.0.0"`).
    #[serde(default)]
    pub tag: String,
    /// UTC ISO-8601 timestamp when the catalog was generated.
    #[serde(default)]
    pub generated_at: String,
    /// Font catalog entries available for download.
    #[serde(default)]
    pub fonts: Vec<FontCatalogEntry>,
}

/// Local per-directory metadata sidecar written to `assets/fonts/<dir>/font.json` upon installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledFontSidecar {
    /// Sidecar schema version (currently `1`).
    pub version: u32,
    /// Stable kebab-case font identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Exact DirectWrite typographic family name.
    pub family: String,
    /// Primary script coverage.
    #[serde(default)]
    pub language: FontLanguage,
    /// Subdirectory name relative to `assets/fonts/`.
    pub dir: String,
    /// Installed font filenames inside `dir`.
    pub files: Vec<String>,
    /// License summary string.
    pub license: String,
    /// Whether this font was flagged as recommended lightweight.
    #[serde(default)]
    pub bundled: bool,
    /// Compressed archive byte size when installed.
    #[serde(default)]
    pub archive_bytes: u64,
    /// Release tag from which this font package was installed.
    #[serde(default)]
    pub installed_tag: String,
    /// Whether this sidecar describes a locally imported font package.
    #[serde(default)]
    pub local: bool,
}

impl InstalledFontSidecar {
    /// Builds a persistent sidecar record from a catalog entry and release tag.
    #[must_use]
    pub fn from_entry(entry: &FontCatalogEntry, installed_tag: &str) -> Self {
        Self {
            version: 1,
            id: normalize_font_id(&entry.id),
            name: entry.name.clone(),
            family: entry.family.clone(),
            language: entry.language,
            dir: entry.dir.clone(),
            files: entry.files.clone(),
            license: entry.license.clone(),
            bundled: entry.bundled,
            archive_bytes: entry.archive_bytes,
            installed_tag: installed_tag.to_string(),
            local: entry.local,
        }
    }

    /// Converts this sidecar into a [`FontCatalogEntry`] (initially marked uninstalled until files are verified).
    #[must_use]
    pub fn into_catalog_entry(self) -> FontCatalogEntry {
        FontCatalogEntry {
            id: normalize_font_id(&self.id),
            name: self.name,
            family: self.family,
            language: self.language,
            dir: self.dir,
            files: self.files,
            license: self.license,
            bundled: self.bundled,
            archive: String::new(),
            archive_bytes: self.archive_bytes,
            sha256: String::new(),
            total_bytes: 0,
            installed: false,
            local: self.local,
        }
    }
}

impl CloudFontCatalog {
    /// Validates and normalizes every font entry inside a decoded cloud catalog.
    ///
    /// Identifiers and relative paths are checked here because this is the single
    /// entry point for both freshly downloaded and disk-cached catalogs; a
    /// tampered entry must not later be joined into a filesystem path.
    pub fn normalize(&mut self) -> Result<(), String> {
        if !matches!(self.version, 0..=2) {
            return Err(format!("不支持的字体目录版本：{}", self.version));
        }
        if self.fonts.is_empty() {
            return Err("字体目录为空".into());
        }
        for entry in &mut self.fonts {
            entry.id = normalize_font_id(&entry.id);
            if !is_safe_font_id(&entry.id) {
                return Err(format!("字体标识符无效：{}", entry.id));
            }
            if !is_safe_relative_dir(&entry.dir) {
                return Err(format!("字体目录名无效：{}", entry.dir));
            }
            if entry.files.is_empty()
                || entry
                    .files
                    .iter()
                    .any(|name| !is_font_binary_filename(name))
            {
                return Err(format!("字体文件列表无效：{}", entry.id));
            }
            if !entry.sha256.is_empty() && !is_valid_sha256_hex(&entry.sha256) {
                return Err(format!("字体校验和格式无效：{}", entry.id));
            }
            entry.installed = false;
            entry.local = false;
            entry.total_bytes = 0;
            if entry.archive.is_empty() {
                entry.archive = format!("Glide-Dock-font-{}.zip", entry.id);
            } else if !is_safe_archive_name(&entry.archive) {
                return Err(format!("字体压缩包名无效：{}", entry.archive));
            }
        }
        Ok(())
    }
}

/// A font identifier is lowercase kebab/snake case and never a path fragment.
fn is_safe_font_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// A single relative directory component with no separators or traversal.
fn is_safe_relative_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A font binary filename (`.ttf` / `.otf`) with no path components.
fn is_font_binary_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".ttf") || lower.ends_with(".otf"))
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

/// A downloadable archive filename with no path components.
fn is_safe_archive_name(name: &str) -> bool {
    name.ends_with(".zip") && !name.contains('/') && !name.contains('\\') && !name.contains("..")
}

/// Whether `value` is a 64-character lowercase-or-uppercase hex SHA-256 digest.
fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Formats a byte count into a compact human-readable label (for example `"8.2 MB"` or `"512 KB"`).
#[must_use]
pub fn format_byte_size(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let value = bytes as f64;
    if value < 1024.0 {
        format!("{bytes} B")
    } else if value < MB {
        format!("{:.0} KB", (value / KB).max(1.0))
    } else {
        format!("{:.1} MB", value / MB)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_cloud_catalog_entries_and_formats_sizes() {
        let mut cat = CloudFontCatalog {
            version: 2,
            tag: "v1.0.0".into(),
            generated_at: "2026-12-06T00:00:00Z".into(),
            fonts: vec![FontCatalogEntry {
                id: "Smiley-Sans".into(),
                name: "得意黑".into(),
                family: "Smiley Sans".into(),
                language: FontLanguage::Zh,
                dir: "SmileySans".into(),
                files: vec!["SmileySans-Oblique.ttf".into()],
                license: "SIL OFL 1.1".into(),
                bundled: true,
                archive: String::new(),
                archive_bytes: 1_632_802,
                sha256: "a".repeat(64),
                total_bytes: 99,
                installed: true,
                local: false,
            }],
        };
        cat.normalize().unwrap();
        assert_eq!(cat.fonts[0].id, "smiley-sans");
        assert_eq!(cat.fonts[0].archive, "Glide-Dock-font-smiley-sans.zip");
        assert!(!cat.fonts[0].installed);
        assert_eq!(cat.fonts[0].total_bytes, 0);

        assert_eq!(format_byte_size(0), "");
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(4096), "4 KB");
        assert_eq!(format_byte_size(8_600_000), "8.2 MB");
    }

    fn entry_with(dir: &str, files: Vec<String>, id: &str) -> CloudFontCatalog {
        CloudFontCatalog {
            version: 2,
            tag: "v1.0.0".into(),
            generated_at: String::new(),
            fonts: vec![FontCatalogEntry {
                id: id.into(),
                name: "Test".into(),
                family: "Test".into(),
                language: FontLanguage::Zh,
                dir: dir.into(),
                files,
                license: "OFL".into(),
                bundled: false,
                archive: String::new(),
                archive_bytes: 0,
                sha256: String::new(),
                total_bytes: 0,
                installed: false,
                local: false,
            }],
        }
    }

    #[test]
    fn normalize_rejects_path_traversal_in_dir_files_and_id() {
        assert!(
            entry_with("..\\evil", vec!["a.ttf".into()], "ok")
                .normalize()
                .is_err()
        );
        assert!(
            entry_with("a/b", vec!["a.ttf".into()], "ok")
                .normalize()
                .is_err()
        );
        assert!(
            entry_with("Ok", vec!["..\\evil.ttf".into()], "ok")
                .normalize()
                .is_err()
        );
        assert!(
            entry_with("Ok", vec!["a.txt".into()], "ok")
                .normalize()
                .is_err()
        );
        assert!(entry_with("Ok", vec![], "ok").normalize().is_err());
        assert!(
            entry_with("Ok", vec!["a.ttf".into()], "../evil")
                .normalize()
                .is_err()
        );
        assert!(
            entry_with("Ok", vec!["a.ttf".into()], "has space")
                .normalize()
                .is_err()
        );
    }

    #[test]
    fn normalize_rejects_bad_checksum_and_archive() {
        let mut cat = entry_with("Ok", vec!["a.ttf".into()], "ok");
        cat.fonts[0].sha256 = "not-a-hash".into();
        assert!(cat.normalize().is_err());

        let mut cat = entry_with("Ok", vec!["a.ttf".into()], "ok");
        cat.fonts[0].archive = "..\\evil.zip".into();
        assert!(cat.normalize().is_err());
    }

    #[test]
    fn normalize_accepts_mixed_case_dir_and_kebab_id() {
        let mut cat = entry_with(
            "SmileySans",
            vec!["SmileySans-Oblique.ttf".into()],
            "Smiley-Sans",
        );
        assert!(cat.normalize().is_ok());
        assert_eq!(cat.fonts[0].id, "smiley-sans");
        assert_eq!(cat.fonts[0].archive, "Glide-Dock-font-smiley-sans.zip");
    }
}
