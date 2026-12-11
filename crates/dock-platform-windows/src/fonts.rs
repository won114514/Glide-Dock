//! Local discovery, cloud catalog caching, and validation of `assets/fonts/` packages.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use dock_core::{
    CloudFontCatalog, FontCatalogEntry, FontLanguage, InstalledFontSidecar, normalize_font_id,
};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FileOpenDialog,
    IFileOpenDialog, SIGDN_FILESYSPATH,
};
use windows::core::{PCWSTR, w};

use crate::release::ReleaseSource;
use crate::window::wide;

/// Persistent cache of the latest fetched cloud `catalog.json` stored under `%LOCALAPPDATA%\Glide-Dock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedCloudFontCatalog {
    /// Mirror source that delivered the catalog.
    pub source: ReleaseSource,
    /// Release tag string (for example `"v1.0.0"`).
    pub tag: String,
    /// Unix timestamp (seconds) when the cache entry was written.
    pub fetched_at: u64,
    /// Normalized cloud font catalog payload.
    pub catalog: CloudFontCatalog,
}

/// Decodes cloud `catalog.json` (schema v2 object or bare array of entries) into [`CloudFontCatalog`].
pub fn parse_cloud_font_catalog(bytes: &[u8]) -> Result<CloudFontCatalog, String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RawCatalog {
        V2(CloudFontCatalog),
        Array(Vec<FontCatalogEntry>),
    }

    let parsed: RawCatalog =
        serde_json::from_slice(bytes).map_err(|error| format!("字体目录 JSON 无效：{error}"))?;
    let mut catalog = match parsed {
        RawCatalog::V2(cat) => cat,
        RawCatalog::Array(fonts) => CloudFontCatalog {
            version: 0,
            tag: String::new(),
            generated_at: String::new(),
            fonts,
        },
    };
    catalog.normalize()?;
    Ok(catalog)
}

/// Returns `%LOCALAPPDATA%\Glide-Dock\fonts-catalog-cache.json`.
#[must_use]
pub fn font_catalog_cache_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(local)
            .join("Glide-Dock")
            .join("fonts-catalog-cache.json"),
    )
}

/// Returns `%LOCALAPPDATA%\Glide-Dock\FontCache\downloads` for resumable font archive checkpoints.
#[must_use]
pub fn font_download_cache_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(local)
            .join("Glide-Dock")
            .join("FontCache")
            .join("downloads"),
    )
}

/// Atomically persists the cloud font catalog cache to `%LOCALAPPDATA%\Glide-Dock\fonts-catalog-cache.json`.
pub fn save_cached_cloud_catalog(cached: &CachedCloudFontCatalog) {
    let Some(path) = font_catalog_cache_path() else {
        return;
    };
    save_cached_cloud_catalog_to(&path, cached);
}

fn save_cached_cloud_catalog_to(path: &Path, cached: &CachedCloudFontCatalog) {
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(cached) else {
        return;
    };
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        let _ = fs::rename(&tmp, path);
    }
}

/// Reads and normalizes the cached cloud font catalog if present on disk.
#[must_use]
pub fn load_cached_cloud_catalog() -> Option<CachedCloudFontCatalog> {
    let path = font_catalog_cache_path()?;
    load_cached_cloud_catalog_from(&path)
}

fn load_cached_cloud_catalog_from(path: &Path) -> Option<CachedCloudFontCatalog> {
    let bytes = fs::read(path).ok()?;
    let mut cached: CachedCloudFontCatalog = serde_json::from_slice(&bytes).ok()?;
    cached.catalog.normalize().ok()?;
    Some(cached)
}

/// Locates `<exe_dir>/assets/fonts` next to the running executable.
#[must_use]
pub fn fonts_root() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("assets").join("fonts")))
}

/// Checks whether the caller can create and delete files under `root` without UAC.
#[must_use]
pub fn fonts_dir_writable(root: &Path) -> bool {
    let probe_dir = if root.is_dir() {
        root.to_path_buf()
    } else {
        let Some(existing) = root.ancestors().find(|ancestor| ancestor.is_dir()) else {
            return false;
        };
        existing.to_path_buf()
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let probe = probe_dir.join(format!(".glide-write-probe-{}-{nanos}", std::process::id()));
    let created = OpenOptions::new().write(true).create_new(true).open(&probe);
    if let Ok(file) = created {
        drop(file);
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

/// Opens a native Windows multi-select dialog to pick local `.ttf` / `.otf` font files.
pub fn pick_local_font_files(owner: HWND) -> Result<Vec<PathBuf>, String> {
    let filters = [COMDLG_FILTERSPEC {
        pszName: w!("字体文件 (*.ttf; *.otf)"),
        pszSpec: w!("*.ttf;*.otf"),
    }];
    pick_files_with_filters(owner, "选择本地字体文件", &filters)
}

fn pick_files_with_filters(
    owner: HWND,
    title_text: &str,
    filters: &[COMDLG_FILTERSPEC],
) -> Result<Vec<PathBuf>, String> {
    const ERROR_CANCELLED_HRESULT: i32 = 0x8007_04C7u32 as i32;
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("无法打开系统文件选择对话框：{error}"))?;
    let title = wide(title_text);
    unsafe { dialog.SetTitle(PCWSTR(title.as_ptr())) }
        .map_err(|error| format!("设置文件对话框标题失败：{error}"))?;

    unsafe { dialog.SetFileTypes(filters) }
        .map_err(|error| format!("设置文件筛选器失败：{error}"))?;

    let options = unsafe { dialog.GetOptions() }
        .map_err(|error| format!("读取文件对话框选项失败：{error}"))?;
    unsafe {
        dialog.SetOptions(
            options
                | FOS_ALLOWMULTISELECT
                | FOS_FILEMUSTEXIST
                | FOS_FORCEFILESYSTEM
                | FOS_NOCHANGEDIR,
        )
    }
    .map_err(|error| format!("配置文件对话框选项失败：{error}"))?;

    let show_owner = (!owner.0.is_null()).then_some(owner);
    if let Err(error) = unsafe { dialog.Show(show_owner) } {
        if error.code().0 == ERROR_CANCELLED_HRESULT {
            return Ok(Vec::new());
        }
        return Err(format!("文件选择失败：{error}"));
    }

    let results =
        unsafe { dialog.GetResults() }.map_err(|error| format!("读取选中文件列表失败：{error}"))?;
    let count =
        unsafe { results.GetCount() }.map_err(|error| format!("读取选中文件数量失败：{error}"))?;
    let mut picked = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let item = unsafe { results.GetItemAt(idx) }
            .map_err(|error| format!("读取选中文件路径失败：{error}"))?;
        let raw_ptr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
            .map_err(|error| format!("解析文件路径失败：{error}"))?;
        let path_string = unsafe { raw_ptr.to_string() }.unwrap_or_default();
        unsafe {
            CoTaskMemFree(Some(raw_ptr.0.cast()));
        }
        if !path_string.is_empty() {
            picked.push(PathBuf::from(path_string));
        }
    }
    Ok(picked)
}

/// Loads local installed fonts merged with cached cloud metadata without blocking on network.
#[must_use]
pub fn load_font_catalog() -> Vec<FontCatalogEntry> {
    let cached = load_cached_cloud_catalog()
        .map(|item| item.catalog.fonts)
        .unwrap_or_default();
    match fonts_root() {
        Some(root) => merge_catalog_with_installed(&root, &cached),
        None => cached,
    }
}

/// Merges `cloud_fonts` with actual installed font subdirectories inside `root`.
///
/// Recognizes `<dir>/font.json` sidecars first, falls back to legacy `<root>/catalog.json`
/// (preserving v0.5.0 upgrades), then `cloud_fonts`, and finally synthesizes entries for
/// standalone directories containing `.ttf` / `.otf` files.
#[must_use]
pub fn merge_catalog_with_installed(
    root: &Path,
    cloud_fonts: &[FontCatalogEntry],
) -> Vec<FontCatalogEntry> {
    let legacy_entries: HashMap<String, FontCatalogEntry> = fs::read(root.join("catalog.json"))
        .ok()
        .and_then(|bytes| parse_cloud_font_catalog(&bytes).ok())
        .map(|cat| {
            cat.fonts
                .into_iter()
                .map(|entry| (entry.dir.to_ascii_lowercase(), entry))
                .collect()
        })
        .unwrap_or_default();

    let cloud_by_dir: HashMap<String, &FontCatalogEntry> = cloud_fonts
        .iter()
        .map(|entry| (entry.dir.to_ascii_lowercase(), entry))
        .collect();

    let mut installed_by_dir: HashMap<String, FontCatalogEntry> = HashMap::new();
    let mut extra_installed: Vec<FontCatalogEntry> = Vec::new();

    if let Ok(entries) = fs::read_dir(root) {
        let mut subdirs: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|item| {
                let name = item.file_name();
                let name_str = name.to_str()?;
                if name_str.starts_with('.') {
                    return None;
                }
                item.file_type()
                    .ok()
                    .filter(|ft| ft.is_dir())
                    .map(|_| item.path())
            })
            .collect();
        subdirs.sort();

        for dir_path in subdirs {
            let Some(dir_name) = dir_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let dir_key = dir_name.to_ascii_lowercase();
            let mut candidate = read_installed_sidecar(&dir_path.join("font.json"))
                .or_else(|| legacy_entries.get(&dir_key).cloned())
                .or_else(|| cloud_by_dir.get(&dir_key).cloned().cloned())
                .unwrap_or_else(|| synthesize_dir_entry(&dir_path, dir_name));

            candidate.id = normalize_font_id(&candidate.id);
            candidate.dir = dir_name.to_string();

            let (existing_files, total_bytes) = scan_dir_font_files(&dir_path, &candidate.files);
            if existing_files.is_empty() {
                continue;
            }
            candidate.files = existing_files;
            candidate.total_bytes = total_bytes;
            candidate.installed = true;

            if cloud_by_dir.contains_key(&dir_key) {
                installed_by_dir.insert(dir_key, candidate);
            } else {
                extra_installed.push(candidate);
            }
        }
    }

    let mut merged = Vec::with_capacity(cloud_fonts.len() + extra_installed.len());
    let mut seen_ids = HashSet::new();
    for cloud in cloud_fonts {
        let mut entry = cloud.clone();
        entry.id = normalize_font_id(&entry.id);
        let dir_key = entry.dir.to_ascii_lowercase();
        if let Some(disk) = installed_by_dir.remove(&dir_key) {
            entry.installed = true;
            entry.total_bytes = disk.total_bytes;
            if !disk.files.is_empty() {
                entry.files = disk.files;
            }
        } else {
            entry.installed = false;
            entry.total_bytes = 0;
        }
        if seen_ids.insert(entry.id.clone()) {
            merged.push(entry);
        }
    }
    for extra in extra_installed {
        if seen_ids.insert(extra.id.clone()) {
            merged.push(extra);
        }
    }
    merged
}

fn read_installed_sidecar(path: &Path) -> Option<FontCatalogEntry> {
    let bytes = fs::read(path).ok()?;
    let sidecar: InstalledFontSidecar = serde_json::from_slice(&bytes).ok()?;
    if sidecar.version != 1 || sidecar.dir.is_empty() || sidecar.files.is_empty() {
        return None;
    }
    Some(sidecar.into_catalog_entry())
}

fn synthesize_dir_entry(dir_path: &Path, dir_name: &str) -> FontCatalogEntry {
    let files = list_all_font_filenames(dir_path);
    FontCatalogEntry {
        id: normalize_font_id(dir_name),
        name: dir_name.to_string(),
        family: dir_name.to_string(),
        language: FontLanguage::Both,
        dir: dir_name.to_string(),
        files,
        license: "本地字体".to_string(),
        bundled: false,
        archive: String::new(),
        archive_bytes: 0,
        sha256: String::new(),
        total_bytes: 0,
        installed: false,
        local: true,
    }
}

fn scan_dir_font_files(dir_path: &Path, expected: &[String]) -> (Vec<String>, u64) {
    let mut existing = Vec::new();
    let mut total_bytes = 0u64;
    for name in expected {
        let full = dir_path.join(name);
        if let Ok(meta) = fs::metadata(&full)
            && meta.is_file()
        {
            total_bytes = total_bytes.saturating_add(meta.len());
            existing.push(name.clone());
        }
    }
    if existing.is_empty() {
        for name in list_all_font_filenames(dir_path) {
            let full = dir_path.join(&name);
            if let Ok(meta) = fs::metadata(&full)
                && meta.is_file()
            {
                total_bytes = total_bytes.saturating_add(meta.len());
                existing.push(name);
            }
        }
    }
    (existing, total_bytes)
}

fn list_all_font_filenames(dir_path: &Path) -> Vec<String> {
    let Ok(items) = fs::read_dir(dir_path) else {
        return Vec::new();
    };
    let mut names: Vec<String> = items
        .flatten()
        .filter_map(|item| {
            let ok = item.file_type().ok().is_some_and(|ft| ft.is_file());
            if !ok {
                return None;
            }
            let name = item.file_name().into_string().ok()?;
            let lower = name.to_ascii_lowercase();
            (lower.ends_with(".ttf") || lower.ends_with(".otf")).then_some(name)
        })
        .collect();
    names.sort();
    names
}

/// Resolves all existing `.ttf` / `.otf` file paths for a catalog entry.
#[must_use]
pub fn resolve_font_files(entry: &FontCatalogEntry) -> Vec<PathBuf> {
    let Some(root) = fonts_root() else {
        return Vec::new();
    };
    resolve_font_files_from(&root, entry)
}

/// Resolves font file paths for `entry` relative to `root`.
#[must_use]
pub fn resolve_font_files_from(root: &Path, entry: &FontCatalogEntry) -> Vec<PathBuf> {
    // Defense in depth: sidecar-derived entries bypass cloud-catalog normalize, so
    // re-check the relative dir/files before joining them into a filesystem path.
    if !safe_font_dir(&entry.dir) {
        return Vec::new();
    }
    let dir = root.join(&entry.dir);
    entry
        .files
        .iter()
        .filter(|name| safe_font_file(name))
        .map(|name| dir.join(name))
        .filter(|path| path.is_file())
        .collect()
}

/// A single relative font directory component with no separators or traversal.
fn safe_font_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A font binary filename (`.ttf` / `.otf`) with no path components.
fn safe_font_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".ttf") || lower.ends_with(".otf"))
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

/// Looks up an installed catalog entry by normalized ID.
#[must_use]
pub fn find_font_by_id<'a>(
    catalog: &'a [FontCatalogEntry],
    id: &str,
) -> Option<&'a FontCatalogEntry> {
    find_catalog_entry(catalog, id).filter(|entry| entry.installed)
}

/// Looks up any catalog entry by normalized ID regardless of local installation status.
#[must_use]
pub fn find_catalog_entry<'a>(
    catalog: &'a [FontCatalogEntry],
    id: &str,
) -> Option<&'a FontCatalogEntry> {
    let normalized = normalize_font_id(id);
    catalog.iter().find(|entry| entry.id == normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(id: &str, dir: &str, file: &str) -> FontCatalogEntry {
        FontCatalogEntry {
            id: id.into(),
            name: id.into(),
            family: dir.into(),
            language: FontLanguage::Zh,
            dir: dir.into(),
            files: vec![file.into()],
            license: "SIL OFL 1.1".into(),
            bundled: true,
            archive: format!("Glide-Dock-font-{id}.zip"),
            archive_bytes: 2048,
            sha256: "a".repeat(64),
            total_bytes: 0,
            installed: false,
            local: false,
        }
    }

    #[test]
    fn merges_sidecars_legacy_catalog_and_cloud_entries_without_builtin_list() {
        let temp = crate::test_data_dir().join("glide-font-catalog-merge-test");
        let _ = fs::remove_dir_all(&temp);
        let fonts_dir = temp.join("assets/fonts");
        fs::create_dir_all(fonts_dir.join("SmileySans")).unwrap();
        fs::create_dir_all(fonts_dir.join("LegacyFont")).unwrap();

        // 1. Modern sidecar font directory (`font.json`).
        let smiley_entry = sample_entry("smiley-sans", "SmileySans", "SmileySans-Oblique.ttf");
        let sidecar = InstalledFontSidecar::from_entry(&smiley_entry, "v1.0.0");
        fs::write(
            fonts_dir.join("SmileySans/font.json"),
            serde_json::to_vec_pretty(&sidecar).unwrap(),
        )
        .unwrap();
        fs::write(
            fonts_dir.join("SmileySans/SmileySans-Oblique.ttf"),
            b"ttf-bytes",
        )
        .unwrap();

        // 2. Legacy v0.5.0 font directory recognized via root `catalog.json`.
        let legacy_entry = sample_entry("legacy-font", "LegacyFont", "Legacy.ttf");
        fs::write(
            fonts_dir.join("catalog.json"),
            serde_json::to_vec(&[&legacy_entry]).unwrap(),
        )
        .unwrap();
        fs::write(fonts_dir.join("LegacyFont/Legacy.ttf"), b"legacy-ttf").unwrap();

        let cloud = vec![
            smiley_entry,
            sample_entry("open-runde", "OpenRunde", "OpenRunde-Regular.otf"),
        ];
        let merged = merge_catalog_with_installed(&fonts_dir, &cloud);

        let smiley = find_font_by_id(&merged, "smiley-sans").expect("installed sidecar detected");
        assert_eq!(smiley.total_bytes, 9);
        assert_eq!(smiley.archive_bytes, 2048);

        assert!(find_catalog_entry(&merged, "open-runde").is_some());
        assert!(find_font_by_id(&merged, "open-runde").is_none());

        let legacy = find_font_by_id(&merged, "legacy-font").expect("legacy catalog entry kept");
        assert_eq!(legacy.total_bytes, 10);

        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn saves_and_reloads_cloud_catalog_cache() {
        let temp = crate::test_data_dir().join("glide-cloud-catalog-cache-test");
        let _ = fs::remove_dir_all(&temp);
        let path = temp.join("fonts-catalog-cache.json");
        let mut catalog = CloudFontCatalog {
            version: 2,
            tag: "v1.0.0".into(),
            generated_at: "2026-12-06T00:00:00Z".into(),
            fonts: vec![sample_entry(
                "Smiley-Sans",
                "SmileySans",
                "SmileySans-Oblique.ttf",
            )],
        };
        catalog.normalize().unwrap();

        save_cached_cloud_catalog_to(
            &path,
            &CachedCloudFontCatalog {
                source: ReleaseSource::Cnb,
                tag: "v1.0.0".into(),
                fetched_at: 1_700_000_000,
                catalog,
            },
        );
        let loaded = load_cached_cloud_catalog_from(&path).expect("cache should load");
        assert_eq!(loaded.source, ReleaseSource::Cnb);
        assert_eq!(loaded.catalog.fonts[0].id, "smiley-sans");
        let _ = fs::remove_dir_all(&temp);
    }
}
