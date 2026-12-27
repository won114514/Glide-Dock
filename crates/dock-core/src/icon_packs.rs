//! Pure domain models, validation, and multi-stage matching for custom icons
//! and local/cloud-extensible icon packs.
//!
//! This module contains no filesystem I/O and no platform-specific calls; the
//! platform layer is responsible for scanning directories, extracting archives,
//! and validating decoded image files.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Deserializer, Serialize};

use crate::models::{DockItem, ItemKind, LaunchType, file_stem, is_recycle_bin_target};

/// Supported bitmap and icon container extensions decoded via WIC.
pub const SUPPORTED_ICON_IMAGE_EXTENSIONS: [&str; 6] = ["png", "ico", "webp", "jpg", "jpeg", "bmp"];

/// Maximum allowed nesting depth for relative paths inside an icon pack.
const MAX_PACK_REL_DEPTH: usize = 4;

/// Maximum sanitized length for an automatically generated icon pack identifier.
const MAX_SANITIZED_PACK_ID_LEN: usize = 48;

/// Returns `true` when `ext` (without leading dot) is a supported icon image extension.
#[must_use]
pub fn is_supported_icon_image_extension(ext: &str) -> bool {
    let lower = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    SUPPORTED_ICON_IMAGE_EXTENSIONS.contains(&lower.as_str())
}

/// Returns the extension rank used to prefer higher-quality formats when multiple
/// files share a stem (`png > ico > webp > bmp > jpg > jpeg`). Smaller is better.
fn extension_rank(ext: &str) -> u8 {
    match ext {
        "png" => 0,
        "ico" => 1,
        "webp" => 2,
        "bmp" => 3,
        "jpg" => 4,
        "jpeg" => 5,
        _ => 255,
    }
}

/// Extracts the lowercase extension of a relative path or filename without the dot.
fn lowercase_ext(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    base.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Extracts the filename stem of a forward-slash relative path.
fn rel_file_stem(rel: &str) -> &str {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    match base.rfind('.') {
        Some(idx) if idx > 0 => &base[..idx],
        _ => base,
    }
}

/// Normalizes a persisted or UI icon pack identifier.
///
/// Empty strings represent "no icon pack" (use native application icons).
/// Unsafe identifiers are cleared to the empty string so untrusted config data
/// can never become a path traversal segment.
#[must_use]
pub fn normalize_icon_pack_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lowered = trimmed.to_ascii_lowercase().replace(' ', "-");
    if is_safe_icon_pack_id(&lowered) {
        lowered
    } else {
        String::new()
    }
}

/// Converts an arbitrary folder or archive display name into a safe pack identifier.
///
/// Falls back to `"pack"` when no ASCII alphanumeric characters remain.
#[must_use]
pub fn sanitize_icon_pack_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_SANITIZED_PACK_ID_LEN));
    let mut prev_dash = true;
    for ch in raw.trim().chars() {
        if out.len() >= MAX_SANITIZED_PACK_ID_LEN {
            break;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '_' {
            out.push(lower);
            prev_dash = false;
        } else if (lower == '-' || lower.is_whitespace() || lower == '.') && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') || out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() || !is_safe_icon_pack_id(&out) {
        "pack".to_string()
    } else {
        out
    }
}

/// Returns `true` when `id` is a safe single-segment icon pack directory name.
#[must_use]
pub fn is_safe_icon_pack_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Returns `true` when `name` is a safe managed custom icon filename.
#[must_use]
pub fn is_safe_custom_icon_filename(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 128
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.contains("..")
        || name.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return false;
    }
    is_supported_icon_image_extension(&lowercase_ext(name))
}

/// Returns `true` when `rel` is a safe forward-slash relative image path inside a pack.
#[must_use]
pub fn is_safe_pack_rel_path(rel: &str) -> bool {
    if rel.is_empty()
        || rel.len() > 260
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return false;
    }
    let mut depth = 0usize;
    for segment in rel.split('/') {
        depth += 1;
        if segment.is_empty() || segment == "." || segment == ".." || depth > MAX_PACK_REL_DEPTH {
            return false;
        }
    }
    is_supported_icon_image_extension(&lowercase_ext(rel))
}

/// Validated reference persisted in [`DockItem::custom_icon`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CustomIconRef {
    /// Content-addressed managed file under `%APPDATA%\Glide-Dock\icons\custom\<filename>`.
    Custom(String),
    /// Manually selected icon inside an installed pack (`icons\packs\<pack_id>\<rel_path>`).
    Pack {
        /// Safe pack identifier.
        pack_id: String,
        /// Safe forward-slash relative path inside the pack directory.
        rel_path: String,
    },
}

impl CustomIconRef {
    /// Parses and validates a persisted `custom_icon` string.
    ///
    /// Accepted formats:
    /// * `custom/<filename>`
    /// * `pack/<pack_id>/<rel_path>`
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().replace('\\', "/");
        if let Some(filename) = trimmed.strip_prefix("custom/") {
            if is_safe_custom_icon_filename(filename) {
                return Some(Self::Custom(filename.to_string()));
            }
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix("pack/") {
            let (pack_id, rel_path) = rest.split_once('/')?;
            let pack_id = pack_id.to_ascii_lowercase();
            if is_safe_icon_pack_id(&pack_id) && is_safe_pack_rel_path(rel_path) {
                return Some(Self::Pack {
                    pack_id,
                    rel_path: rel_path.to_string(),
                });
            }
            return None;
        }
        None
    }

    /// Formats this reference into its canonical persisted representation.
    #[must_use]
    pub fn to_storage_string(&self) -> String {
        match self {
            Self::Custom(filename) => format!("custom/{filename}"),
            Self::Pack { pack_id, rel_path } => format!("pack/{pack_id}/{rel_path}"),
        }
    }
}

/// Effective origin of the icon currently resolved for a dock item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconOrigin {
    /// Standalone custom image copied into `%APPDATA%\Glide-Dock\icons\custom\`.
    CustomFile,
    /// Icon manually picked by the user from an installed icon pack.
    PackManual,
    /// Icon automatically matched from the active icon pack.
    PackAuto,
    /// Native application / Shell / built-in widget icon.
    #[default]
    Default,
}

/// Origin channel of an icon pack manifest (extensible for future cloud packs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IconPackSource {
    /// Imported from a local folder or `.zip` archive.
    #[default]
    Local,
    /// Reserved for future downloadable cloud icon pack repositories.
    Cloud,
}

impl<'de> Deserialize<'de> for IconPackSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::models::deserialize_str_or_default(deserializer, |value| {
            Some(match value.trim().to_ascii_lowercase().as_str() {
                "local" => Self::Local,
                "cloud" => Self::Cloud,
                _ => return None,
            })
        })
    }
}

/// Optional explicit matching rules embedded in an icon pack's `pack.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IconPackMapping {
    /// Executable stem (lowercase, no `.exe`) -> relative image path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub executables: BTreeMap<String, String>,
    /// Packaged app AUMID or package family prefix -> relative image path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub packaged_apps: BTreeMap<String, String>,
    /// Display name (lowercase) -> relative image path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, String>,
    /// System keys (`start_menu`, `recycle_bin`, `recycle_bin_empty`, `recycle_bin_full`,
    /// `this_pc`, `control_panel`, `network`) -> relative image path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub system: BTreeMap<String, String>,
    /// Fallback icon for regular folders when no exact rule matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_fallback: Option<String>,
    /// Fallback icon for regular files when no exact rule matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_fallback: Option<String>,
    /// Fallback icon for HTTP(S) URL shortcuts when no exact rule matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url_fallback: Option<String>,
}

impl IconPackMapping {
    fn normalize(&mut self) {
        self.executables = normalize_mapping_table(&self.executables);
        self.packaged_apps = normalize_mapping_table(&self.packaged_apps);
        self.names = normalize_mapping_table(&self.names);
        self.system = normalize_mapping_table(&self.system);
        self.folder_fallback = sanitize_optional_rel(self.folder_fallback.take());
        self.file_fallback = sanitize_optional_rel(self.file_fallback.take());
        self.url_fallback = sanitize_optional_rel(self.url_fallback.take());
    }
}

fn normalize_mapping_table(raw: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().replace('\\', "/");
        if !key.is_empty() && is_safe_pack_rel_path(&val) {
            out.insert(key, val);
        }
    }
    out
}

fn sanitize_optional_rel(raw: Option<String>) -> Option<String> {
    let val = raw?.trim().replace('\\', "/");
    is_safe_pack_rel_path(&val).then_some(val)
}

/// Persistent manifest describing an icon pack (`pack.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IconPackManifest {
    /// Manifest schema version (currently `1`).
    pub version: u32,
    /// Safe kebab/snake-case pack identifier.
    pub id: String,
    /// User-facing pack name.
    pub name: String,
    /// Pack author credit.
    pub author: String,
    /// Concise pack description.
    pub description: String,
    /// Optional style tags (e.g. `["rounded", "minimal"]`).
    pub tags: Vec<String>,
    /// Semantic or display version of the pack itself.
    pub pack_version: String,
    /// License summary string.
    pub license: String,
    /// Whether this pack came from a local import or a future cloud catalog.
    pub source: IconPackSource,
    /// Reserved release archive filename for future cloud icon packs.
    pub archive: String,
    /// Reserved archive byte length for future cloud icon packs.
    pub archive_bytes: u64,
    /// Reserved lowercase SHA-256 hex digest for future cloud icon packs.
    pub sha256: String,
    /// Explicit per-app / system icon mappings.
    pub mapping: IconPackMapping,
}

impl Default for IconPackManifest {
    fn default() -> Self {
        Self {
            version: 1,
            id: String::new(),
            name: String::new(),
            author: String::new(),
            description: String::new(),
            tags: Vec::new(),
            pack_version: String::new(),
            license: "本地导入".to_string(),
            source: IconPackSource::Local,
            archive: String::new(),
            archive_bytes: 0,
            sha256: String::new(),
            mapping: IconPackMapping::default(),
        }
    }
}

impl IconPackManifest {
    /// Validates and normalizes manifest fields in place.
    ///
    /// Rejects unsupported schema versions, invalid identifiers, traversal
    /// archive names, or malformed SHA-256 checksums.
    pub fn normalize(&mut self) -> Result<(), String> {
        if !matches!(self.version, 0..=1) {
            return Err(format!("不支持的图标包清单版本：{}", self.version));
        }
        self.version = 1;
        let normalized_id = normalize_icon_pack_id(&self.id);
        if !is_safe_icon_pack_id(&normalized_id) {
            return Err(format!("图标包标识符无效：{}", self.id));
        }
        self.id = normalized_id;
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            self.name = self.id.clone();
        }
        self.author = self.author.trim().to_string();
        self.description = self.description.trim().to_string();
        self.pack_version = self.pack_version.trim().to_string();
        self.license = self.license.trim().to_string();
        if self.license.is_empty() {
            self.license = "本地导入".to_string();
        }
        self.tags
            .retain(|tag| !tag.trim().is_empty() && tag.trim().len() <= 32);
        for tag in &mut self.tags {
            *tag = tag.trim().to_string();
        }
        self.sha256 = self.sha256.trim().to_ascii_lowercase();
        if !self.sha256.is_empty()
            && (self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(format!("图标包校验和格式无效：{}", self.id));
        }
        self.archive = self.archive.trim().to_string();
        if !self.archive.is_empty()
            && (!self.archive.to_ascii_lowercase().ends_with(".zip")
                || self.archive.contains('/')
                || self.archive.contains('\\')
                || self.archive.contains(".."))
        {
            return Err(format!("图标包压缩包名无效：{}", self.archive));
        }
        self.mapping.normalize();
        Ok(())
    }
}

/// Reserved catalog schema for future downloadable cloud icon pack repositories.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudIconPackCatalog {
    /// Catalog schema version (currently `1`).
    pub version: u32,
    /// Release tag string (for example `"v1.0.0"`).
    pub tag: String,
    /// UTC ISO-8601 timestamp when the catalog was generated.
    pub generated_at: String,
    /// Available cloud icon pack manifests.
    pub packs: Vec<IconPackManifest>,
}

impl CloudIconPackCatalog {
    /// Validates and normalizes every entry inside a cloud icon pack catalog.
    pub fn normalize(&mut self) -> Result<(), String> {
        if !matches!(self.version, 0..=1) {
            return Err(format!("不支持的云端图标包目录版本：{}", self.version));
        }
        self.version = 1;
        for pack in &mut self.packs {
            pack.normalize()?;
            pack.source = IconPackSource::Cloud;
        }
        Ok(())
    }
}

/// Strips spaces, dashes, underscores, and dots for fuzzy stem matching.
fn compact_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_whitespace() || matches!(ch, '-' | '_' | '.') {
            continue;
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

/// Returns `true` if the path depth / extension rank tuple of `candidate` beats `existing`.
fn beats_existing(candidate: &str, existing: &str) -> bool {
    let c_rank = extension_rank(&lowercase_ext(candidate));
    let e_rank = extension_rank(&lowercase_ext(existing));
    if c_rank != e_rank {
        return c_rank < e_rank;
    }
    let c_depth = candidate.bytes().filter(|&b| b == b'/').count();
    let e_depth = existing.bytes().filter(|&b| b == b'/').count();
    if c_depth != e_depth {
        return c_depth < e_depth;
    }
    candidate < existing
}

fn insert_preferred(table: &mut HashMap<String, String>, key: String, rel: &str) {
    if key.is_empty() {
        return;
    }
    match table.get(&key) {
        Some(existing) if !beats_existing(rel, existing) => {}
        _ => {
            table.insert(key, rel.to_string());
        }
    }
}

/// In-memory lookup index for one installed icon pack.
#[derive(Debug, Clone)]
pub struct IconPackIndex {
    manifest: IconPackManifest,
    files: Vec<String>,
    lower_files: HashMap<String, String>,
    exact_stem: HashMap<String, String>,
    compact_stem: HashMap<String, String>,
}

impl IconPackIndex {
    /// Builds a deterministic matching index from a manifest and its relative image files.
    #[must_use]
    pub fn build(manifest: IconPackManifest, raw_files: Vec<String>) -> Self {
        let mut files: Vec<String> = raw_files
            .into_iter()
            .map(|p| p.replace('\\', "/"))
            .filter(|p| is_safe_pack_rel_path(p))
            .collect();
        files.sort();
        files.dedup();

        let mut lower_files = HashMap::with_capacity(files.len());
        let mut exact_stem = HashMap::with_capacity(files.len());
        let mut compact_stem = HashMap::with_capacity(files.len());
        for rel in &files {
            lower_files.insert(rel.to_ascii_lowercase(), rel.clone());
            let stem = rel_file_stem(rel).to_ascii_lowercase();
            // Skip common pack banner image names from auto-matching ordinary apps.
            if stem == "preview" || stem == "banner" || stem == "thumbnail" {
                continue;
            }
            insert_preferred(&mut exact_stem, stem.clone(), rel);
            insert_preferred(&mut compact_stem, compact_key(&stem), rel);
        }

        Self {
            manifest,
            files,
            lower_files,
            exact_stem,
            compact_stem,
        }
    }

    /// Returns the normalized manifest metadata for this pack.
    #[must_use]
    pub fn manifest(&self) -> &IconPackManifest {
        &self.manifest
    }

    /// Returns all validated relative image paths belonging to this pack.
    #[must_use]
    pub fn files(&self) -> &[String] {
        &self.files
    }

    /// Returns `true` when `rel_path` matches an image inside this pack.
    #[must_use]
    pub fn contains_file(&self, rel_path: &str) -> bool {
        let normalized = rel_path.replace('\\', "/").to_ascii_lowercase();
        self.lower_files.contains_key(&normalized)
    }

    fn resolve_mapped(&self, rel: &str) -> Option<&str> {
        let normalized = rel.replace('\\', "/").to_ascii_lowercase();
        self.lower_files.get(&normalized).map(String::as_str)
    }

    fn lookup_token(&self, token: &str) -> Option<&str> {
        let lower = token.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if let Some(hit) = self.exact_stem.get(&lower) {
            return Some(hit.as_str());
        }
        let compact = compact_key(&lower);
        if !compact.is_empty()
            && let Some(hit) = self.compact_stem.get(&compact)
        {
            return Some(hit.as_str());
        }
        None
    }

    fn lookup_tokens(&self, tokens: &[&str]) -> Option<&str> {
        for token in tokens {
            if let Some(hit) = self.lookup_token(token) {
                return Some(hit);
            }
        }
        None
    }

    fn lookup_with_aliases(&self, token: &str) -> Option<&str> {
        let lower = token.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if let Some(hit) = self.lookup_token(&lower) {
            return Some(hit);
        }
        let compact = compact_key(&lower);
        for &(group_key, aliases) in APP_ALIASES {
            if lower == group_key
                || compact == compact_key(group_key)
                || aliases
                    .iter()
                    .any(|&a| lower == a || (!compact.is_empty() && compact == compact_key(a)))
            {
                if let Some(hit) = self.lookup_token(group_key) {
                    return Some(hit);
                }
                if let Some(hit) = self.lookup_tokens(aliases) {
                    return Some(hit);
                }
            }
        }
        None
    }

    /// Matches a [`DockItem`] against explicit manifest mappings, system tokens,
    /// executable/package/display-name tokens with built-in aliases, and type fallbacks.
    ///
    /// Returns the relative image path inside this pack when matched.
    #[must_use]
    pub fn match_item(&self, item: &DockItem, recycle_bin_full: Option<bool>) -> Option<&str> {
        if item.kind == ItemKind::Separator {
            return None;
        }

        let mapping = &self.manifest.mapping;
        let system_key = system_item_key(item);

        // Step A: Explicit `pack.json` mapping rules.
        if let Some(key) = system_key {
            if key == "recycle_bin" {
                let state_key = match recycle_bin_full {
                    Some(true) => Some("recycle_bin_full"),
                    Some(false) => Some("recycle_bin_empty"),
                    None => None,
                };
                if let Some(sk) = state_key
                    && let Some(rel) = mapping.system.get(sk)
                    && let Some(found) = self.resolve_mapped(rel)
                {
                    return Some(found);
                }
            }
            if let Some(rel) = mapping.system.get(key)
                && let Some(found) = self.resolve_mapped(rel)
            {
                return Some(found);
            }
        }

        if item.launch_type == LaunchType::PackagedApp {
            let aumid = strip_apps_folder_prefix(item.target_path.trim()).to_ascii_lowercase();
            for key in packaged_app_keys(&aumid) {
                if let Some(rel) = mapping.packaged_apps.get(&key)
                    && let Some(found) = self.resolve_mapped(rel)
                {
                    return Some(found);
                }
            }
        } else if matches!(item.launch_type, LaunchType::Exe | LaunchType::Shortcut) {
            let stem = file_stem(&item.target_path).to_ascii_lowercase();
            if let Some(rel) = mapping.executables.get(&stem)
                && let Some(found) = self.resolve_mapped(rel)
            {
                return Some(found);
            }
        }

        let display_lower = item.display_name.trim().to_ascii_lowercase();
        if !display_lower.is_empty()
            && let Some(rel) = mapping.names.get(&display_lower)
            && let Some(found) = self.resolve_mapped(rel)
        {
            return Some(found);
        }

        // Step B: Automatic filename + built-in alias matching.
        if let Some(key) = system_key {
            let tokens: &[&str] = match key {
                "start_menu" => &[
                    "_start_menu",
                    "start_menu",
                    "startmenu",
                    "windows",
                    "start",
                    "开始菜单",
                ],
                "recycle_bin" => match recycle_bin_full {
                    Some(true) => &[
                        "_recycle_bin_full",
                        "_recycle_full",
                        "recycle_bin_full",
                        "trash_full",
                        "full_trash",
                        "bin_full",
                        "_recycle_bin",
                        "recycle_bin",
                        "recyclebin",
                        "trash",
                        "回收站",
                    ],
                    Some(false) => &[
                        "_recycle_bin_empty",
                        "_recycle_empty",
                        "recycle_bin_empty",
                        "trash_empty",
                        "empty_trash",
                        "bin_empty",
                        "_recycle_bin",
                        "recycle_bin",
                        "recyclebin",
                        "trash",
                        "回收站",
                    ],
                    None => &[
                        "_recycle_bin",
                        "recycle_bin",
                        "recyclebin",
                        "recycle_bin_empty",
                        "trash",
                        "trash_empty",
                        "回收站",
                    ],
                },
                "this_pc" => &[
                    "_this_pc",
                    "this_pc",
                    "thispc",
                    "computer",
                    "my_computer",
                    "pc",
                    "此电脑",
                ],
                "control_panel" => &[
                    "_control_panel",
                    "control_panel",
                    "controlpanel",
                    "settings",
                    "控制面板",
                ],
                "network" => &["_network", "network", "网络"],
                _ => &[],
            };
            if let Some(hit) = self.lookup_tokens(tokens) {
                return Some(hit);
            }
        }

        if matches!(item.launch_type, LaunchType::Exe | LaunchType::Shortcut) {
            let stem = file_stem(&item.target_path);
            if let Some(hit) = self.lookup_with_aliases(stem) {
                return Some(hit);
            }
        } else if item.launch_type == LaunchType::PackagedApp {
            let aumid = strip_apps_folder_prefix(item.target_path.trim()).to_ascii_lowercase();
            for key in packaged_app_keys(&aumid) {
                if let Some(hit) = self.lookup_with_aliases(&key) {
                    return Some(hit);
                }
            }
        }

        if !display_lower.is_empty()
            && let Some(hit) = self.lookup_with_aliases(&display_lower)
        {
            return Some(hit);
        }

        // For generic executable names (e.g. `launcher.exe`), inspect the parent directory.
        if item.launch_type == LaunchType::Exe {
            let stem_lower = file_stem(&item.target_path).to_ascii_lowercase();
            if is_generic_exe_stem(&stem_lower)
                && let Some(parent) = parent_dir_name(&item.target_path)
                && let Some(hit) = self.lookup_with_aliases(parent)
            {
                return Some(hit);
            }
        }

        // Step C: Type fallbacks.
        if item.kind == ItemKind::Folder && item.launch_type != LaunchType::ShellItem {
            if let Some(rel) = mapping.folder_fallback.as_deref()
                && let Some(found) = self.resolve_mapped(rel)
            {
                return Some(found);
            }
            if let Some(hit) = self.lookup_tokens(&["_folder", "folder", "文件夹"]) {
                return Some(hit);
            }
        } else if item.launch_type == LaunchType::Url {
            if let Some(rel) = mapping.url_fallback.as_deref()
                && let Some(found) = self.resolve_mapped(rel)
            {
                return Some(found);
            }
            if let Some(hit) = self.lookup_tokens(&["_url", "_link", "url", "globe", "web"]) {
                return Some(hit);
            }
        } else if item.kind == ItemKind::File {
            if let Some(rel) = mapping.file_fallback.as_deref()
                && let Some(found) = self.resolve_mapped(rel)
            {
                return Some(found);
            }
            if let Some(hit) = self.lookup_tokens(&["_file", "file", "document", "文件"]) {
                return Some(hit);
            }
        }

        None
    }
}

fn system_item_key(item: &DockItem) -> Option<&'static str> {
    if item.kind == ItemKind::Widget && item.target_path.trim() == "start_menu" {
        return Some("start_menu");
    }
    if is_recycle_bin_target(&item.target_path) {
        return Some("recycle_bin");
    }
    if item.launch_type == LaunchType::ShellItem {
        let upper = item.target_path.trim().to_ascii_uppercase();
        if upper.contains("{20D04FE0-3AEA-1069-A2D8-08002B30309D}") {
            return Some("this_pc");
        }
        if upper.contains("{26EE0668-A00A-44D7-9371-BEB064C98683}")
            || upper.contains("{5399E694-6CE5-4D6C-8FCE-1D8870FDCBA0}")
        {
            return Some("control_panel");
        }
        if upper.contains("{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}") {
            return Some("network");
        }
    }
    None
}

fn strip_apps_folder_prefix(target: &str) -> &str {
    if target.len() >= 17
        && target
            .get(..17)
            .is_some_and(|p| p.eq_ignore_ascii_case("shell:appsfolder\\"))
    {
        &target[17..]
    } else {
        target
    }
}

fn packaged_app_keys(aumid_lower: &str) -> Vec<String> {
    let mut keys = Vec::with_capacity(4);
    if aumid_lower.is_empty() {
        return keys;
    }
    keys.push(aumid_lower.to_string());
    let before_bang = aumid_lower.split('!').next().unwrap_or(aumid_lower);
    if before_bang != aumid_lower {
        keys.push(before_bang.to_string());
    }
    let family = before_bang.split('_').next().unwrap_or(before_bang);
    if family != before_bang {
        keys.push(family.to_string());
    }
    if let Some((_, tail)) = family.rsplit_once('.')
        && !tail.is_empty()
    {
        keys.push(tail.to_string());
        if let Some(stripped) = tail.strip_prefix("windows")
            && !stripped.is_empty()
        {
            keys.push(stripped.to_string());
        }
    }
    keys
}

fn is_generic_exe_stem(stem_lower: &str) -> bool {
    matches!(
        stem_lower,
        "app" | "launcher" | "client" | "main" | "update" | "run" | "bin" | "start" | "game"
    )
}

fn parent_dir_name(path: &str) -> Option<&str> {
    let mut parts = path.rsplit(['\\', '/']).filter(|s| !s.is_empty());
    let _file = parts.next()?;
    let parent = parts.next()?;
    (!parent.ends_with(':')).then_some(parent)
}

/// Built-in alias groups for widely used Windows applications so community icon
/// packs without an explicit `pack.json` still achieve high automatic hit rates.
const APP_ALIASES: &[(&str, &[&str])] = &[
    (
        "code",
        &[
            "vscode",
            "visualstudiocode",
            "visual studio code",
            "vs code",
        ],
    ),
    (
        "msedge",
        &["edge", "microsoftedge", "microsoft edge", "edge浏览器"],
    ),
    ("chrome", &["googlechrome", "google chrome", "谷歌浏览器"]),
    ("firefox", &["mozillafirefox", "火狐浏览器"]),
    ("wechat", &["weixin", "微信"]),
    ("qq", &["tencentqq", "tim"]),
    (
        "explorer",
        &["fileexplorer", "file explorer", "finder", "文件资源管理器"],
    ),
    (
        "windowsterminal",
        &["wt", "terminal", "windows terminal", "终端"],
    ),
    ("powershell", &["pwsh", "windows powershell"]),
    ("cmd", &["commandprompt", "command prompt", "命令提示符"]),
    ("notepad", &["记事本"]),
    ("notepad++", &["notepadplusplus", "npp"]),
    ("calc", &["calculator", "windowscalculator", "计算器"]),
    ("mspaint", &["paint", "画图"]),
    ("snippingtool", &["screensketch", "screenshot", "截图工具"]),
    ("mstsc", &["remotedesktop", "远程桌面"]),
    ("taskmgr", &["taskmanager", "任务管理器"]),
    ("regedit", &["registryeditor", "注册表编辑器"]),
    ("spotify", &["音乐"]),
    ("discord", &["discordcanary", "discordptb"]),
    ("telegram", &["tg", "telegramdesktop"]),
    ("steam", &["steamwebhelper"]),
    ("obs64", &["obs", "obsstudio", "obs studio"]),
    ("winword", &["word", "microsoftword"]),
    ("excel", &["microsoftexcel"]),
    ("powerpnt", &["powerpoint", "ppt", "microsoftpowerpoint"]),
    ("outlook", &["olk", "microsoftoutlook"]),
    ("onenote", &["microsoftonenote"]),
    ("devenv", &["visualstudio", "visual studio"]),
    ("idea64", &["idea", "intellij", "intellijidea"]),
    ("pycharm64", &["pycharm"]),
    ("clion64", &["clion"]),
    ("rustrover64", &["rustrover"]),
    ("webstorm64", &["webstorm"]),
    ("goland64", &["goland"]),
    ("rider64", &["rider"]),
    ("blender", &[]),
    ("photoshop", &["ps", "adobephotoshop"]),
    ("illustrator", &["ai", "adobeillustrator"]),
    ("afterfx", &["ae", "aftereffects", "adobeaftereffects"]),
    ("premiere", &["pr", "adobepremierepro"]),
    ("figma", &[]),
    ("notion", &[]),
    ("obsidian", &[]),
    ("vlc", &["vlcmediaplayer"]),
    ("potplayermini64", &["potplayer", "potplayermini"]),
    (
        "cloudmusic",
        &["neteasecloudmusic", "netease", "网易云音乐"],
    ),
    ("qqmusic", &["qq音乐"]),
    ("bilibili", &["哔哩哔哩"]),
    ("dingtalk", &["钉钉"]),
    ("feishu", &["lark", "飞书"]),
    ("wps", &["wpsoffice"]),
    ("7zfm", &["7zip", "7-zip"]),
    ("everything", &[]),
    ("clash-verge", &["clashverge", "clash", "clashvergerev"]),
    ("cursor", &[]),
    ("trae", &[]),
    ("zed", &[]),
    ("slack", &[]),
    ("zoom", &["zoomus"]),
    ("teams", &["msteams", "microsoftteams"]),
    ("postman", &[]),
    ("docker desktop", &["docker", "dockerdesktop"]),
    ("git-bash", &["gitbash", "git", "mintty"]),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::RECYCLE_BIN_TARGET;

    #[test]
    fn validators_reject_traversal_and_accept_safe_refs() {
        assert!(is_safe_icon_pack_id("macos-rounded_2"));
        assert!(!is_safe_icon_pack_id(""));
        assert!(!is_safe_icon_pack_id(".."));
        assert!(!is_safe_icon_pack_id("../evil"));
        assert!(!is_safe_icon_pack_id("Bad Case"));

        assert!(is_safe_custom_icon_filename("0123456789abcdef.png"));
        assert!(is_safe_custom_icon_filename("my-icon.webp"));
        assert!(!is_safe_custom_icon_filename("../evil.png"));
        assert!(!is_safe_custom_icon_filename("sub/icon.png"));
        assert!(!is_safe_custom_icon_filename("icon.svg"));
        assert!(!is_safe_custom_icon_filename(".hidden.png"));

        assert!(is_safe_pack_rel_path("apps/vscode.png"));
        assert!(!is_safe_pack_rel_path("/abs.png"));
        assert!(!is_safe_pack_rel_path("apps/../evil.png"));
        assert!(!is_safe_pack_rel_path("apps\\win.png"));
        assert!(!is_safe_pack_rel_path("a/b/c/d/e.png"));
        assert!(!is_safe_pack_rel_path("notes.txt"));

        assert_eq!(
            CustomIconRef::parse("custom/0123456789abcdef.png"),
            Some(CustomIconRef::Custom("0123456789abcdef.png".into()))
        );
        assert_eq!(
            CustomIconRef::parse("pack/macos/apps/chrome.png"),
            Some(CustomIconRef::Pack {
                pack_id: "macos".into(),
                rel_path: "apps/chrome.png".into()
            })
        );
        assert_eq!(CustomIconRef::parse("custom/../escape.png"), None);
        assert_eq!(CustomIconRef::parse("pack/../x/a.png"), None);
        assert_eq!(CustomIconRef::parse("pack/ok/../a.png"), None);
        assert_eq!(sanitize_icon_pack_id("My Cool Pack v2!"), "my-cool-pack-v2");
        assert_eq!(sanitize_icon_pack_id("中文图标包"), "pack");
    }

    #[test]
    fn manifest_and_cloud_catalog_normalize_and_validate() {
        let mut manifest = IconPackManifest {
            id: "Flat-Icons".into(),
            name: "  Flat Icons  ".into(),
            sha256: "A".repeat(64),
            archive: "flat-icons.zip".into(),
            mapping: IconPackMapping {
                executables: BTreeMap::from([
                    ("Code".into(), "apps\\vscode.png".into()),
                    ("bad".into(), "../escape.png".into()),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };
        manifest.normalize().expect("valid manifest");
        assert_eq!(manifest.id, "flat-icons");
        assert_eq!(manifest.name, "Flat Icons");
        assert_eq!(
            manifest.mapping.executables.get("code").map(String::as_str),
            Some("apps/vscode.png")
        );
        assert!(!manifest.mapping.executables.contains_key("bad"));

        let mut bad_sha = manifest.clone();
        bad_sha.sha256 = "xyz".into();
        assert!(bad_sha.normalize().is_err());

        let mut catalog = CloudIconPackCatalog {
            version: 1,
            tag: "v1.0.0".into(),
            generated_at: "2026-12-26T00:00:00Z".into(),
            packs: vec![manifest],
        };
        catalog.normalize().expect("valid catalog");
        assert_eq!(catalog.packs[0].source, IconPackSource::Cloud);
    }

    #[test]
    fn index_matches_manifest_aliases_system_states_and_fallbacks() {
        let mut manifest = IconPackManifest {
            id: "demo".into(),
            mapping: IconPackMapping {
                executables: BTreeMap::from([("customtool".into(), "special/tool.png".into())]),
                system: BTreeMap::from([
                    ("recycle_bin_empty".into(), "sys/bin-empty.png".into()),
                    ("recycle_bin_full".into(), "sys/bin-full.png".into()),
                ]),
                folder_fallback: Some("generic/folder.png".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        manifest.normalize().expect("manifest");
        let index = IconPackIndex::build(
            manifest,
            vec![
                "preview.png".into(),
                "special/tool.png".into(),
                "sys/bin-empty.png".into(),
                "sys/bin-full.png".into(),
                "apps/vscode.png".into(),
                "apps/vscode.ico".into(),
                "apps/edge.png".into(),
                "apps/start_menu.png".into(),
                "apps/calculator.png".into(),
                "generic/folder.png".into(),
            ],
        );

        let tool = DockItem::application(1, "My Tool", r"C:\Apps\customtool.exe");
        assert_eq!(index.match_item(&tool, None), Some("special/tool.png"));

        // Prefer png over ico for alias match.
        let code = DockItem::application(2, "VS Code", r"C:\VSCode\Code.exe");
        assert_eq!(index.match_item(&code, None), Some("apps/vscode.png"));

        // Generic launcher falls back to parent directory alias.
        let edge_launcher = DockItem::application(3, "浏览器", r"C:\Edge\launcher.exe");
        assert_eq!(
            index.match_item(&edge_launcher, None),
            Some("apps/edge.png")
        );

        // Packaged app matches AUMID tail.
        let calc =
            DockItem::packaged_app(4, "计算器", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(index.match_item(&calc, None), Some("apps/calculator.png"));

        // Start menu widget matches system token.
        let start = DockItem::widget(5, "开始菜单", "start_menu");
        assert_eq!(index.match_item(&start, None), Some("apps/start_menu.png"));

        // Recycle Bin switches between empty and full.
        let bin = DockItem {
            id: 6,
            kind: ItemKind::Folder,
            launch_type: LaunchType::ShellItem,
            display_name: "回收站".into(),
            target_path: RECYCLE_BIN_TARGET.into(),
            ..Default::default()
        };
        assert_eq!(
            index.match_item(&bin, Some(false)),
            Some("sys/bin-empty.png")
        );
        assert_eq!(index.match_item(&bin, Some(true)), Some("sys/bin-full.png"));

        // Regular folder uses fallback.
        let folder = DockItem {
            id: 7,
            kind: ItemKind::Folder,
            launch_type: LaunchType::Folder,
            display_name: "Downloads".into(),
            target_path: r"C:\Users\me\Downloads".into(),
            ..Default::default()
        };
        assert_eq!(index.match_item(&folder, None), Some("generic/folder.png"));

        // Preview image never matches an app literally named "Preview".
        let preview_app = DockItem::application(8, "Preview", r"C:\Apps\preview.exe");
        assert_eq!(index.match_item(&preview_app, None), None);
        assert_eq!(index.match_item(&DockItem::separator(9), None), None);
    }
}
