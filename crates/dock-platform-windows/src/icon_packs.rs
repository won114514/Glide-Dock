//! Filesystem storage, safe archive/folder import, and lookup helpers for
//! managed custom icons (`%APPDATA%\Glide-Dock\icons\custom\`) and locally
//! installed icon packs (`%APPDATA%\Glide-Dock\icons\packs\`).

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use dock_core::{
    CustomIconRef, IconPackIndex, IconPackManifest, IconPackSource, is_safe_icon_pack_id,
    is_safe_pack_rel_path, is_supported_icon_image_extension, normalize_icon_pack_id,
    sanitize_icon_pack_id,
};
use sha2::{Digest, Sha256};

use crate::com::ComGuard;
use crate::icons::{decode_image_file, encode_straight_png, extract_icon};

/// Maximum single image file size accepted for import (16 MiB).
pub const MAX_ICON_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of image entries accepted inside one icon pack.
pub const MAX_PACK_FILES: usize = 4096;
/// Maximum total uncompressed image bytes accepted inside one icon pack (256 MiB).
pub const MAX_PACK_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum directory depth inside an icon pack.
const MAX_PACK_DEPTH: usize = 4;
/// Maximum `pack.json` manifest byte size (2 MiB).
const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
/// Monotonic sequence counter distinguishing concurrent staging directories/temp files.
static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// A scanned icon pack directory paired with its lookup index and card previews.
#[derive(Debug, Clone)]
pub struct InstalledIconPack {
    /// Absolute directory path (`%APPDATA%\Glide-Dock\icons\packs\<pack_id>`).
    pub root_dir: PathBuf,
    /// Pre-built deterministic matching index and manifest metadata.
    pub index: IconPackIndex,
    /// Up to four local image paths used to render preview thumbnails in settings.
    pub preview_paths: Vec<PathBuf>,
}

impl InstalledIconPack {
    /// Safely resolves a pack-relative forward-slash image path to an existing file on disk.
    #[must_use]
    pub fn resolve_rel_path(&self, rel: &str) -> Option<PathBuf> {
        let normalized = rel.replace('\\', "/");
        if !is_safe_pack_rel_path(&normalized) {
            return None;
        }
        let mut path = self.root_dir.clone();
        for segment in normalized.split('/') {
            path.push(segment);
        }
        path.is_file().then_some(path)
    }
}

/// Validates and copies a single local image (`.png`/`.ico`/`.webp`/`.jpg`/`.jpeg`/`.bmp`)
/// or extracts the primary 256 px icon from `.exe`/`.dll` into `custom_dir`.
///
/// Files are content-addressed (`<sha256_16>.<ext>`) so identical uploads share
/// one managed file and moving or deleting the original source never breaks the Dock.
/// Returns the canonical persisted reference (`"custom/<filename>"`).
pub fn import_custom_icon_file(source: &Path, custom_dir: &Path) -> Result<String, String> {
    let meta = fs::metadata(source).map_err(|error| format!("无法读取所选文件：{error}"))?;
    if !meta.is_file() {
        return Err("请选择有效的图片或程序文件".to_string());
    }
    if meta.len() == 0 || meta.len() > MAX_ICON_FILE_BYTES {
        return Err("图标文件大小超出限制（最大 16 MiB）".to_string());
    }
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    let _com = ComGuard::sta();
    let (final_ext, bytes) = if is_supported_icon_image_extension(&ext) {
        decode_image_file(source, 64)
            .map_err(|error| format!("无法解析所选图片（可能已损坏或格式不受支持）：{error}"))?;
        let data = read_bounded(source, MAX_ICON_FILE_BYTES)?;
        (ext, data)
    } else if ext == "exe" || ext == "dll" {
        let path_str = source.to_string_lossy();
        let image =
            extract_icon(&path_str, 256).map_err(|error| format!("无法从文件提取图标：{error}"))?;
        let png = encode_straight_png(&image.rgba, image.width, image.height);
        ("png".to_string(), png)
    } else {
        return Err(
            "不支持的图标格式，请选择 .png / .ico / .webp / .jpg / .bmp / .exe / .dll".to_string(),
        );
    };

    let hash_prefix = sha256_prefix16(&bytes);
    let filename = format!("{hash_prefix}.{final_ext}");
    fs::create_dir_all(custom_dir).map_err(|error| format!("无法创建自定义图标目录：{error}"))?;
    let dest = custom_dir.join(&filename);
    let already_present = fs::metadata(&dest)
        .is_ok_and(|existing| existing.is_file() && existing.len() == bytes.len() as u64);
    if !already_present {
        atomic_write_file(&dest, &bytes)?;
    }
    Ok(CustomIconRef::Custom(filename).to_storage_string())
}

/// Resolves a persisted `custom_icon` string (`custom/...` or `pack/...`) to an
/// existing absolute file path beneath `icons_dir`.
#[must_use]
pub fn resolve_custom_icon_path(icons_dir: &Path, raw: &str) -> Option<PathBuf> {
    let parsed = CustomIconRef::parse(raw)?;
    let path = match parsed {
        CustomIconRef::Custom(filename) => icons_dir.join("custom").join(filename),
        CustomIconRef::Pack { pack_id, rel_path } => {
            let mut base = icons_dir.join("packs").join(pack_id);
            for segment in rel_path.split('/') {
                base.push(segment);
            }
            base
        }
    };
    path.is_file().then_some(path)
}

/// Best-effort deletion of a managed custom icon file once no dock item references it.
pub fn remove_unreferenced_custom_icon(custom_dir: &Path, raw: &str, still_referenced: bool) {
    if still_referenced {
        return;
    }
    if let Some(CustomIconRef::Custom(filename)) = CustomIconRef::parse(raw) {
        let _ = fs::remove_file(custom_dir.join(filename));
    }
}

/// Scans `packs_dir` for valid installed icon pack subdirectories.
///
/// Supports both packs imported through the UI and folders copied manually into
/// `%APPDATA%\Glide-Dock\icons\packs\`.
#[must_use]
pub fn scan_installed_icon_packs(packs_dir: &Path) -> Vec<InstalledIconPack> {
    let Ok(entries) = fs::read_dir(packs_dir) else {
        return Vec::new();
    };
    let mut packs = Vec::new();
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') || !is_safe_icon_pack_id(name) {
            continue;
        }
        let path = entry.path();
        if is_reparse_or_symlink(&path) || !path.is_dir() {
            continue;
        }
        if let Some(pack) = load_icon_pack_dir(&path, name) {
            packs.push(pack);
        }
    }
    packs.sort_by(|a, b| {
        a.index
            .manifest()
            .name
            .to_lowercase()
            .cmp(&b.index.manifest().name.to_lowercase())
            .then_with(|| a.index.manifest().id.cmp(&b.index.manifest().id))
    });
    packs
}

/// Lists all valid `(rel_path, abs_path)` icon files inside a specific installed pack.
#[must_use]
pub fn list_pack_icon_entries(packs_dir: &Path, pack_id: &str) -> Vec<(String, PathBuf)> {
    let normalized = normalize_icon_pack_id(pack_id);
    if !is_safe_icon_pack_id(&normalized) {
        return Vec::new();
    }
    let root = packs_dir.join(&normalized);
    if is_reparse_or_symlink(&root) || !root.is_dir() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    collect_dir_image_entries(&root, &root, 0, &mut entries);
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|a, b| a.0 == b.0);
    entries
}

/// Deletes an installed icon pack directory after verifying its safe identifier.
pub fn delete_icon_pack(packs_dir: &Path, pack_id: &str) -> Result<(), String> {
    let normalized = normalize_icon_pack_id(pack_id);
    if !is_safe_icon_pack_id(&normalized) {
        return Err("无效的图标包标识符".to_string());
    }
    let target = packs_dir.join(&normalized);
    if !target.exists() {
        return Ok(());
    }
    if is_reparse_or_symlink(&target) {
        return Err("拒绝删除符号链接目录".to_string());
    }
    fs::remove_dir_all(&target).map_err(|error| format!("无法删除图标包目录：{error}"))
}

/// Imports a local folder containing icon images (and optional `pack.json`) into `packs_dir`.
pub fn import_icon_pack_from_folder(
    source_dir: &Path,
    packs_dir: &Path,
) -> Result<InstalledIconPack, String> {
    if is_reparse_or_symlink(source_dir) {
        return Err("不支持直接导入符号链接或重解析点目录".to_string());
    }
    if !source_dir.is_dir() {
        return Err("请选择有效的图标包文件夹".to_string());
    }
    fs::create_dir_all(packs_dir).map_err(|error| format!("无法创建图标包目录：{error}"))?;

    let folder_name = source_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pack")
        .to_string();
    let mut manifest = read_optional_manifest(&source_dir.join("pack.json"), &folder_name);

    let mut items = Vec::new();
    let mut total_bytes = 0u64;
    collect_importable_folder_files(source_dir, source_dir, 0, &mut items, &mut total_bytes)?;
    if items.is_empty() {
        return Err(
            "所选文件夹中未找到受支持的图标文件（.png / .ico / .webp / .jpg / .bmp）".to_string(),
        );
    }

    let pack_id = allocate_unique_pack_id(packs_dir, &manifest.id);
    manifest.id = pack_id.clone();
    manifest.source = IconPackSource::Local;
    manifest.normalize()?;

    let stage_dir = create_staging_dir(packs_dir)?;
    let copy_result = (|| -> Result<(), String> {
        for (rel, src_path) in &items {
            let dest = join_rel_path(&stage_dir, rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|error| format!("无法创建子目录：{error}"))?;
            }
            fs::copy(src_path, &dest)
                .map_err(|error| format!("复制图标文件失败（{rel}）：{error}"))?;
        }
        write_manifest(&stage_dir.join("pack.json"), &manifest)
    })();

    if let Err(error) = copy_result {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(error);
    }

    let final_dir = packs_dir.join(&pack_id);
    if let Err(error) = fs::rename(&stage_dir, &final_dir) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("提交图标包目录失败：{error}"));
    }

    load_icon_pack_dir(&final_dir, &pack_id).ok_or_else(|| "图标包导入后读取失败".to_string())
}

/// Imports a local `.zip` icon pack archive into `packs_dir`.
///
/// Validates every entry with `enclosed_name()`, rejects symlinks, skips
/// `__MACOSX/` and hidden files, automatically unwraps a single shared root
/// folder (common in community packs), and commits atomically via a staging directory.
pub fn import_icon_pack_from_zip(
    zip_path: &Path,
    packs_dir: &Path,
) -> Result<InstalledIconPack, String> {
    let meta = fs::metadata(zip_path).map_err(|error| format!("无法读取压缩包：{error}"))?;
    if !meta.is_file() {
        return Err("请选择有效的 .zip 图标包文件".to_string());
    }
    if meta.len() == 0 || meta.len() > MAX_PACK_TOTAL_BYTES {
        return Err("压缩包大小超出限制（最大 256 MiB）".to_string());
    }
    fs::create_dir_all(packs_dir).map_err(|error| format!("无法创建图标包目录：{error}"))?;

    let file = File::open(zip_path).map_err(|error| format!("无法打开压缩包：{error}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("压缩包格式无效：{error}"))?;

    struct CandidateEntry {
        index: usize,
        raw_rel: String,
        size: u64,
        is_manifest: bool,
    }

    let mut raw_entries = Vec::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| format!("读取压缩包条目失败：{error}"))?;
        if entry.is_dir() {
            continue;
        }
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err("压缩包包含不安全的符号链接条目，已拒绝导入".to_string());
        }
        let Some(enclosed) = entry.enclosed_name() else {
            return Err("压缩包包含不安全的路径穿越条目，已拒绝导入".to_string());
        };
        let parts: Vec<String> = enclosed
            .components()
            .filter_map(|comp| match comp {
                std::path::Component::Normal(s) => s.to_str().map(str::to_string),
                _ => None,
            })
            .collect();
        if parts.is_empty()
            || parts
                .iter()
                .any(|seg| seg.eq_ignore_ascii_case("__MACOSX") || seg.starts_with('.'))
        {
            continue;
        }
        let raw_rel = parts.join("/");
        let filename = parts.last().map(String::as_str).unwrap_or("");
        let is_manifest = filename.eq_ignore_ascii_case("pack.json");
        let ext = filename
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !is_manifest && !is_supported_icon_image_extension(&ext) {
            continue;
        }
        raw_entries.push(CandidateEntry {
            index,
            raw_rel,
            size: entry.size(),
            is_manifest,
        });
    }

    // Strip a single common top-level folder (e.g. `MyPack/apps/code.png`).
    let common_root = find_single_root_prefix(raw_entries.iter().map(|e| e.raw_rel.as_str()));

    let mut image_entries = Vec::new();
    let mut manifest_index = None;
    let mut total_bytes = 0u64;
    for entry in raw_entries {
        let stripped = match &common_root {
            Some(prefix) => entry.raw_rel.strip_prefix(prefix).unwrap_or(&entry.raw_rel),
            None => entry.raw_rel.as_str(),
        };
        if entry.is_manifest {
            if stripped.eq_ignore_ascii_case("pack.json") {
                if entry.size > MAX_MANIFEST_BYTES {
                    return Err("图标包 pack.json 清单过大".to_string());
                }
                manifest_index = Some(entry.index);
            }
            continue;
        }
        if !is_safe_pack_rel_path(stripped) {
            continue;
        }
        if entry.size > MAX_ICON_FILE_BYTES {
            return Err(format!("图标文件超出 16 MiB 限制：{stripped}"));
        }
        total_bytes = total_bytes.saturating_add(entry.size);
        if total_bytes > MAX_PACK_TOTAL_BYTES {
            return Err("图标包解压后总体积超过 256 MiB 限制".to_string());
        }
        image_entries.push((entry.index, stripped.to_string()));
        if image_entries.len() > MAX_PACK_FILES {
            return Err(format!("图标包文件数量超过上限（{MAX_PACK_FILES} 个）"));
        }
    }

    if image_entries.is_empty() {
        return Err(
            "压缩包中未找到受支持的图标文件（.png / .ico / .webp / .jpg / .bmp）".to_string(),
        );
    }

    let archive_stem = zip_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pack")
        .to_string();
    let fallback_name = common_root
        .as_deref()
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(&archive_stem);

    let mut manifest = if let Some(idx) = manifest_index {
        let mut entry = archive
            .by_index(idx)
            .map_err(|error| format!("读取 pack.json 失败：{error}"))?;
        let mut bytes = Vec::new();
        entry
            .by_ref()
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("读取 pack.json 失败：{error}"))?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err("图标包 pack.json 清单过大".to_string());
        }
        parse_or_synthesize_manifest(&bytes, fallback_name)
    } else {
        synthesize_manifest(fallback_name)
    };

    let pack_id = allocate_unique_pack_id(packs_dir, &manifest.id);
    manifest.id = pack_id.clone();
    manifest.source = IconPackSource::Local;
    manifest.normalize()?;

    let stage_dir = create_staging_dir(packs_dir)?;
    let extract_result = (|| -> Result<(), String> {
        let mut actual_total = 0u64;
        for (idx, rel) in &image_entries {
            let mut entry = archive
                .by_index(*idx)
                .map_err(|error| format!("读取图标条目失败（{rel}）：{error}"))?;
            let mut data = Vec::new();
            entry
                .by_ref()
                .take(MAX_ICON_FILE_BYTES + 1)
                .read_to_end(&mut data)
                .map_err(|error| format!("解压图标失败（{rel}）：{error}"))?;
            if data.len() as u64 > MAX_ICON_FILE_BYTES {
                return Err(format!("图标文件超出 16 MiB 限制：{rel}"));
            }
            actual_total = actual_total.saturating_add(data.len() as u64);
            if actual_total > MAX_PACK_TOTAL_BYTES {
                return Err("图标包解压后总体积超过 256 MiB 限制".to_string());
            }
            let dest = join_rel_path(&stage_dir, rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|error| format!("无法创建子目录：{error}"))?;
            }
            fs::write(&dest, data)
                .map_err(|error| format!("写入图标文件失败（{rel}）：{error}"))?;
        }
        write_manifest(&stage_dir.join("pack.json"), &manifest)
    })();

    if let Err(error) = extract_result {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(error);
    }

    let final_dir = packs_dir.join(&pack_id);
    if let Err(error) = fs::rename(&stage_dir, &final_dir) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("提交图标包目录失败：{error}"));
    }

    load_icon_pack_dir(&final_dir, &pack_id).ok_or_else(|| "图标包导入后读取失败".to_string())
}

fn load_icon_pack_dir(dir: &Path, dir_name: &str) -> Option<InstalledIconPack> {
    let mut files = Vec::new();
    collect_dir_images(dir, dir, 0, &mut files);
    if files.is_empty() {
        return None;
    }
    let mut manifest = read_optional_manifest(&dir.join("pack.json"), dir_name);
    manifest.id = dir_name.to_string();
    if manifest.name.trim().is_empty() {
        manifest.name = dir_name.to_string();
    }
    if manifest.normalize().is_err() {
        manifest = synthesize_manifest(dir_name);
        manifest.id = dir_name.to_string();
    }
    let index = IconPackIndex::build(manifest, files);
    let preview_paths = select_preview_paths(dir, index.files());
    Some(InstalledIconPack {
        root_dir: dir.to_path_buf(),
        index,
        preview_paths,
    })
}

fn select_preview_paths(root: &Path, files: &[String]) -> Vec<PathBuf> {
    let mut previews = Vec::with_capacity(4);
    // Prefer icons that are not banners, falling back to banners if a pack has nothing else.
    for rel in files {
        let stem = rel
            .rsplit('/')
            .next()
            .unwrap_or(rel)
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(rel)
            .to_ascii_lowercase();
        if matches!(stem.as_str(), "preview" | "banner" | "thumbnail") {
            continue;
        }
        let abs = join_rel_path(root, rel);
        if abs.is_file() {
            previews.push(abs);
            if previews.len() >= 4 {
                return previews;
            }
        }
    }
    if previews.is_empty() {
        for rel in files.iter().take(4) {
            let abs = join_rel_path(root, rel);
            if abs.is_file() {
                previews.push(abs);
            }
        }
    }
    previews
}

fn collect_dir_image_entries(
    root: &Path,
    current: &Path,
    depth: usize,
    out: &mut Vec<(String, PathBuf)>,
) {
    if depth >= MAX_PACK_DEPTH || out.len() >= MAX_PACK_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_PACK_FILES {
            break;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') || name.eq_ignore_ascii_case("__MACOSX") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if is_reparse_or_symlink(&path) {
            continue;
        }
        if file_type.is_dir() {
            collect_dir_image_entries(root, &path, depth + 1, out);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel
            .components()
            .filter_map(|comp| match comp {
                std::path::Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        if is_safe_pack_rel_path(&rel_str) {
            out.push((rel_str, path));
        }
    }
}

fn collect_dir_images(root: &Path, current: &Path, depth: usize, out: &mut Vec<String>) {
    let mut entries = Vec::new();
    collect_dir_image_entries(root, current, depth, &mut entries);
    out.extend(entries.into_iter().map(|(rel, _)| rel));
}

fn collect_importable_folder_files(
    root: &Path,
    current: &Path,
    depth: usize,
    out: &mut Vec<(String, PathBuf)>,
    total_bytes: &mut u64,
) -> Result<(), String> {
    if depth >= MAX_PACK_DEPTH {
        return Ok(());
    }
    let entries = fs::read_dir(current).map_err(|error| format!("无法读取文件夹内容：{error}"))?;
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') || name.eq_ignore_ascii_case("__MACOSX") {
            continue;
        }
        let path = entry.path();
        if is_reparse_or_symlink(&path) {
            continue;
        }
        if path.is_dir() {
            collect_importable_folder_files(root, &path, depth + 1, out, total_bytes)?;
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel
            .components()
            .filter_map(|comp| match comp {
                std::path::Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        if !is_safe_pack_rel_path(&rel_str) {
            continue;
        }
        let meta = fs::metadata(&path).map_err(|error| format!("无法读取文件信息：{error}"))?;
        if meta.len() > MAX_ICON_FILE_BYTES {
            return Err(format!("图标文件超出 16 MiB 限制：{rel_str}"));
        }
        *total_bytes = total_bytes.saturating_add(meta.len());
        if *total_bytes > MAX_PACK_TOTAL_BYTES {
            return Err("图标包总体积超过 256 MiB 限制".to_string());
        }
        out.push((rel_str, path));
        if out.len() > MAX_PACK_FILES {
            return Err(format!("图标包文件数量超过上限（{MAX_PACK_FILES} 个）"));
        }
    }
    Ok(())
}

fn read_optional_manifest(path: &Path, fallback_name: &str) -> IconPackManifest {
    if let Ok(bytes) = read_bounded(path, MAX_MANIFEST_BYTES) {
        return parse_or_synthesize_manifest(&bytes, fallback_name);
    }
    synthesize_manifest(fallback_name)
}

fn parse_or_synthesize_manifest(bytes: &[u8], fallback_name: &str) -> IconPackManifest {
    if let Ok(mut manifest) = serde_json::from_slice::<IconPackManifest>(bytes) {
        if manifest.id.trim().is_empty() {
            manifest.id = sanitize_icon_pack_id(fallback_name);
        }
        if manifest.name.trim().is_empty() {
            manifest.name = fallback_name.trim().to_string();
        }
        if manifest.normalize().is_ok() {
            return manifest;
        }
    }
    synthesize_manifest(fallback_name)
}

fn synthesize_manifest(fallback_name: &str) -> IconPackManifest {
    let trimmed = fallback_name.trim();
    let display = if trimmed.is_empty() {
        "未命名图标包"
    } else {
        trimmed
    };
    IconPackManifest {
        id: sanitize_icon_pack_id(display),
        name: display.to_string(),
        ..IconPackManifest::default()
    }
}

fn write_manifest(path: &Path, manifest: &IconPackManifest) -> Result<(), String> {
    let bytes =
        serde_json::to_vec_pretty(manifest).map_err(|error| format!("序列化清单失败：{error}"))?;
    atomic_write_file(path, &bytes)
}

fn allocate_unique_pack_id(packs_dir: &Path, desired: &str) -> String {
    let base = sanitize_icon_pack_id(desired);
    if !packs_dir.join(&base).exists() {
        return base;
    }
    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if is_safe_icon_pack_id(&candidate) && !packs_dir.join(&candidate).exists() {
            return candidate;
        }
    }
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{base}-{seq}")
}

fn create_staging_dir(packs_dir: &Path) -> Result<PathBuf, String> {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage = packs_dir.join(format!(".import-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|error| format!("无法创建临时导入目录：{error}"))?;
    Ok(stage)
}

fn find_single_root_prefix<'a>(mut iter: impl Iterator<Item = &'a str>) -> Option<String> {
    let first = iter.next()?;
    let (root, _) = first.split_once('/')?;
    if root.is_empty() {
        return None;
    }
    let prefix = format!("{root}/");
    let mut all_match = true;
    for path in iter {
        if !path.starts_with(&prefix) {
            all_match = false;
            break;
        }
    }
    all_match.then_some(prefix)
}

fn join_rel_path(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in rel.split('/') {
        path.push(segment);
    }
    path
}

fn read_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|error| format!("无法打开文件：{error}"))?;
    if let Ok(meta) = file.metadata()
        && meta.len() > max_bytes
    {
        return Err("文件大小超出限制".to_string());
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取文件失败：{error}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err("文件大小超出限制".to_string());
    }
    Ok(bytes)
}

fn atomic_write_file(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| format!("无法创建目录：{error}"))?;
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dest.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("写入文件失败：{error}"));
    }
    if fs::rename(&tmp, dest).is_err() {
        let _ = fs::remove_file(dest);
        if let Err(error) = fs::rename(&tmp, dest) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("保存文件失败：{error}"));
        }
    }
    Ok(())
}

fn sha256_prefix16(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Counts unique custom icon references currently persisted across dock items.
#[must_use]
pub fn collect_referenced_custom_icons<'a>(
    items: impl Iterator<Item = &'a dock_core::DockItem>,
) -> HashSet<String> {
    items.filter_map(|item| item.custom_icon.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            crate::test_data_dir().join(format!("icon-packs-{label}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn sample_png() -> Vec<u8> {
        let rgba = [255u8, 80, 40, 255].repeat(16 * 16);
        encode_straight_png(&rgba, 16, 16)
    }

    #[test]
    fn imports_and_deduplicates_custom_icon_file() {
        let dir = make_temp_dir("custom");
        let src = dir.join("my_icon.png");
        fs::write(&src, sample_png()).expect("write src");
        let custom_dir = dir.join("custom");

        let ref1 = import_custom_icon_file(&src, &custom_dir).expect("import 1");
        let ref2 = import_custom_icon_file(&src, &custom_dir).expect("import 2");
        assert_eq!(ref1, ref2);
        assert!(ref1.starts_with("custom/") && ref1.ends_with(".png"));
        let resolved = resolve_custom_icon_path(&dir, &ref1).expect("resolve");
        assert!(resolved.is_file());

        // Source removal must not break managed icon.
        fs::remove_file(&src).expect("remove src");
        assert!(resolve_custom_icon_path(&dir, &ref1).is_some());

        remove_unreferenced_custom_icon(&custom_dir, &ref1, true);
        assert!(resolve_custom_icon_path(&dir, &ref1).is_some());
        remove_unreferenced_custom_icon(&custom_dir, &ref1, false);
        assert!(resolve_custom_icon_path(&dir, &ref1).is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn imports_folder_pack_without_manifest_and_scans_and_deletes() {
        let dir = make_temp_dir("folder");
        let src = dir.join("Minimal Rounded");
        fs::create_dir_all(src.join("apps")).expect("mkdir apps");
        fs::write(src.join("apps/vscode.png"), sample_png()).expect("write vscode");
        fs::write(src.join("chrome.png"), sample_png()).expect("write chrome");
        fs::write(src.join("readme.txt"), b"ignore me").expect("write txt");

        let packs_dir = dir.join("packs");
        let imported = import_icon_pack_from_folder(&src, &packs_dir).expect("import folder");
        assert_eq!(imported.index.manifest().id, "minimal-rounded");
        assert_eq!(imported.index.files().len(), 2);
        assert_eq!(imported.preview_paths.len(), 2);

        let scanned = scan_installed_icon_packs(&packs_dir);
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].index.manifest().name, "Minimal Rounded");

        // Re-importing allocates a unique id instead of overwriting.
        let second = import_icon_pack_from_folder(&src, &packs_dir).expect("import second");
        assert_eq!(second.index.manifest().id, "minimal-rounded-2");

        delete_icon_pack(&packs_dir, "minimal-rounded").expect("delete");
        assert_eq!(scan_installed_icon_packs(&packs_dir).len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn imports_zip_pack_unwrapping_root_and_rejects_traversal_and_empty() {
        let dir = make_temp_dir("zip");
        let packs_dir = dir.join("packs");

        // 1. Valid zip with single root directory and manifest.
        let valid_zip = dir.join("demo.zip");
        {
            let file = File::create(&valid_zip).expect("create zip");
            let mut writer = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            writer
                .start_file("DemoRoot/pack.json", opts)
                .expect("manifest");
            writer
                .write_all(br#"{"id":"demo-zip","name":"Demo Zip","author":"Test"}"#)
                .expect("write manifest");
            writer
                .start_file("DemoRoot/apps/edge.png", opts)
                .expect("edge");
            writer.write_all(&sample_png()).expect("write edge");
            writer
                .start_file("__MACOSX/DemoRoot/._edge.png", opts)
                .expect("junk");
            writer.write_all(b"junk").expect("write junk");
            writer.finish().expect("finish");
        }
        let imported = import_icon_pack_from_zip(&valid_zip, &packs_dir).expect("import zip");
        assert_eq!(imported.index.manifest().id, "demo-zip");
        assert_eq!(imported.index.manifest().name, "Demo Zip");
        assert_eq!(imported.index.files(), &["apps/edge.png".to_string()]);
        assert_eq!(list_pack_icon_entries(&packs_dir, "demo-zip").len(), 1);

        // 2. Zip with path traversal must fail.
        let evil_zip = dir.join("evil.zip");
        {
            let file = File::create(&evil_zip).expect("create evil");
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("../escape.png", SimpleFileOptions::default())
                .expect("evil entry");
            writer.write_all(&sample_png()).expect("write evil");
            writer.finish().expect("finish");
        }
        assert!(import_icon_pack_from_zip(&evil_zip, &packs_dir).is_err());

        // 3. Zip without supported images must fail.
        let empty_zip = dir.join("empty.zip");
        {
            let file = File::create(&empty_zip).expect("create empty");
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("readme.txt", SimpleFileOptions::default())
                .expect("txt");
            writer.write_all(b"hi").expect("write txt");
            writer.finish().expect("finish");
        }
        assert!(import_icon_pack_from_zip(&empty_zip, &packs_dir).is_err());

        let _ = fs::remove_dir_all(dir);
    }
}
