//! Cloud font catalog discovery (`won114514/fonts`), resumable verified zip staging,
//! and single-UAC batch installation/removal worker.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::FromRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dock_core::{
    CloudFontCatalog, FontCatalogEntry, FontLanguage, InstalledFontSidecar, ReleaseRouteMode,
    normalize_font_id,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
    GetFileInformationByHandle, OPEN_EXISTING,
};
use windows::core::PCWSTR;
use zip::ZipArchive;

use crate::fonts::{
    CachedCloudFontCatalog, font_download_cache_dir, fonts_dir_writable, parse_cloud_font_catalog,
    save_cached_cloud_catalog,
};
use crate::http::{
    DownloadError, DownloadProgress, ResumableDownloadRequest, http_download_resumable, http_get,
    sha256_hex, sha256_matches,
};
use crate::process::{elevation_canceled, quote_argument, run_elevated};
use crate::release::{FONTS_RELEASE_REPO, ReleaseSource, fetch_release_list_for};
use crate::system::is_elevated;
use crate::text::inspect_font_file;

/// Command-line flag invoking `glide-dock.exe` as an elevated batch font worker.
pub const FONT_WORKER_FLAG: &str = "--glide-font-worker";

/// Primary cloud catalog asset filename attached to `won114514/fonts` Releases.
pub const FONT_CATALOG_ASSET: &str = "catalog.json";

const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;
const MAX_FONT_ARCHIVE_BYTES: usize = 160 * 1024 * 1024;
const MAX_FONT_ENTRY_BYTES: u64 = 80 * 1024 * 1024;
const MAX_WORKER_CLI_BYTES: usize = 24 * 1024;
/// Upper bound for the `@<temp_file>` batch payload read by the elevated worker.
const MAX_WORKER_TASK_BYTES: usize = 1024 * 1024;
const MAX_BATCH_OPS: usize = 128;
const CNB_PRIORITY_GRACE: Duration = Duration::from_millis(400);
const EXPLICIT_ROUTE_GRACE: Duration = Duration::from_millis(1500);

/// Discovered cloud font catalog bound to its winning release mirror.
#[derive(Debug, Clone)]
pub struct RemoteFontCatalog {
    /// Mirror source that supplied the verified `catalog.json`.
    pub source: ReleaseSource,
    /// Release tag hosting the font catalog and archives (for example `"v1.0.0"`).
    pub tag: String,
    /// Parsed normalized catalog entries with download sizes and SHA-256 checksums.
    pub catalog: CloudFontCatalog,
    /// Round-trip duration observed when querying the source.
    pub elapsed: Duration,
}

impl RemoteFontCatalog {
    /// Finds a catalog entry by normalized ID.
    #[must_use]
    pub fn find_entry(&self, font_id: &str) -> Option<&FontCatalogEntry> {
        let normalized = normalize_font_id(font_id);
        self.catalog
            .fonts
            .iter()
            .find(|entry| entry.id.eq_ignore_ascii_case(&normalized))
    }
}

/// Fetches the latest cloud `catalog.json` from `won114514/fonts` on CNB and GitHub,
/// obeying `route_mode` preference and updating the local catalog cache.
pub fn fetch_cloud_font_catalog(route_mode: ReleaseRouteMode) -> Result<RemoteFontCatalog, String> {
    let remote = race_font_catalog_sources(
        route_mode,
        || fetch_catalog_from_source(ReleaseSource::Cnb),
        || fetch_catalog_from_source(ReleaseSource::Github),
    )?;
    let fetched_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    save_cached_cloud_catalog(&CachedCloudFontCatalog {
        source: remote.source,
        tag: remote.tag.clone(),
        fetched_at,
        catalog: remote.catalog.clone(),
    });
    Ok(remote)
}

fn race_font_catalog_sources<F1, F2>(
    route_mode: ReleaseRouteMode,
    cnb_task: F1,
    github_task: F2,
) -> Result<RemoteFontCatalog, String>
where
    F1: FnOnce() -> Result<RemoteFontCatalog, String> + Send + 'static,
    F2: FnOnce() -> Result<RemoteFontCatalog, String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let tx_cnb = tx.clone();
    thread::spawn(move || {
        let _ = tx_cnb.send((ReleaseSource::Cnb, cnb_task()));
    });
    thread::spawn(move || {
        let _ = tx.send((ReleaseSource::Github, github_task()));
    });

    let mut errors = Vec::new();
    let Ok((first_source, first_result)) = rx.recv() else {
        return Err("无法连接任何字体仓库发布源".into());
    };

    match (first_source, first_result) {
        (ReleaseSource::Cnb, Ok(cnb_catalog)) => {
            if route_mode == ReleaseRouteMode::Github
                && let Ok((ReleaseSource::Github, Ok(gh_catalog))) =
                    rx.recv_timeout(EXPLICIT_ROUTE_GRACE)
            {
                Ok(gh_catalog)
            } else {
                Ok(cnb_catalog)
            }
        }
        (ReleaseSource::Github, Ok(gh_catalog)) => {
            let grace = match route_mode {
                ReleaseRouteMode::Cnb => EXPLICIT_ROUTE_GRACE,
                ReleaseRouteMode::Smart => CNB_PRIORITY_GRACE,
                ReleaseRouteMode::Github => Duration::ZERO,
            };
            if !grace.is_zero()
                && let Ok((ReleaseSource::Cnb, Ok(cnb_catalog))) = rx.recv_timeout(grace)
            {
                Ok(cnb_catalog)
            } else {
                Ok(gh_catalog)
            }
        }
        (source, Err(error)) => {
            errors.push(format!("{}：{error}", source.label()));
            match rx.recv() {
                Ok((_, Ok(catalog))) => Ok(catalog),
                Ok((other_source, Err(other_err))) => {
                    errors.push(format!("{}：{other_err}", other_source.label()));
                    Err(format!("无法获取云端字体目录（{}）", errors.join("；")))
                }
                Err(_) => Err(format!("无法获取云端字体目录（{}）", errors.join("；"))),
            }
        }
    }
}

fn fetch_catalog_from_source(source: ReleaseSource) -> Result<RemoteFontCatalog, String> {
    let started = Instant::now();
    let releases = fetch_release_list_for(source, FONTS_RELEASE_REPO, MAX_CATALOG_BYTES)?;
    let Some(release) = releases
        .into_iter()
        .find(|item| item.has_asset(FONT_CATALOG_ASSET))
    else {
        return Err(format!(
            "{} won114514/fonts 尚未发布包含 {FONT_CATALOG_ASSET} 的正式版本",
            source.label()
        ));
    };

    let catalog_asset = release.find_asset(FONT_CATALOG_ASSET);
    let bytes = http_get(
        &source.asset_url_for(FONTS_RELEASE_REPO, &release.tag_name, FONT_CATALOG_ASSET),
        MAX_CATALOG_BYTES,
    )?;
    if let Some(expected_hash) = catalog_asset.and_then(|asset| asset.sha256.as_deref()) {
        let actual = sha256_hex(&bytes);
        if !sha256_matches(&actual, expected_hash) {
            return Err(format!(
                "{} {FONT_CATALOG_ASSET} SHA-256 与 Release 记录不一致",
                source.label()
            ));
        }
    }

    let mut catalog = parse_cloud_font_catalog(&bytes)?;
    if catalog.tag.is_empty() {
        catalog.tag = release.tag_name.clone();
    }
    Ok(RemoteFontCatalog {
        source,
        tag: release.tag_name,
        catalog,
        elapsed: started.elapsed(),
    })
}

/// Downloads with Range resume + failover, verifies SHA-256, extracts to `staging_fonts_root/<dir>`,
/// and writes a persistent `font.json` sidecar inside the staged directory.
pub fn download_and_stage_font(
    remote_tag: &str,
    preferred_source: ReleaseSource,
    entry: &FontCatalogEntry,
    staging_fonts_root: &Path,
    route_mode: ReleaseRouteMode,
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf, DownloadError> {
    let archive_name = if entry.archive.is_empty() {
        format!("Glide-Dock-font-{}.zip", normalize_font_id(&entry.id))
    } else {
        entry.archive.clone()
    };
    if !safe_archive_name(&archive_name) || !safe_relative_dir(&entry.dir) {
        return Err(DownloadError::Failed("字体资源名称或目录无效".into()));
    }
    if !sha256_matches(&entry.sha256, &entry.sha256) {
        return Err(DownloadError::Failed(format!(
            "云端目录缺少字体 {} 的有效 SHA-256 校验值，请刷新字体列表后重试。",
            entry.name
        )));
    }

    let primary_source = match route_mode {
        ReleaseRouteMode::Cnb => ReleaseSource::Cnb,
        ReleaseRouteMode::Github => ReleaseSource::Github,
        ReleaseRouteMode::Smart => preferred_source,
    };
    let fallback_source = primary_source.other();
    let urls = [
        (
            primary_source,
            primary_source.asset_url_for(FONTS_RELEASE_REPO, remote_tag, &archive_name),
        ),
        (
            fallback_source,
            fallback_source.asset_url_for(FONTS_RELEASE_REPO, remote_tag, &archive_name),
        ),
    ];

    let cache_dir = font_download_cache_dir().unwrap_or_else(|| staging_fonts_root.to_path_buf());
    let archive_path = cache_dir.join(format!("{}.zip.download", normalize_font_id(&entry.id)));

    http_download_resumable(
        &ResumableDownloadRequest {
            urls: &urls,
            dest: &archive_path,
            maximum_bytes: MAX_FONT_ARCHIVE_BYTES,
            expected_bytes: entry.archive_bytes,
            expected_sha256: &entry.sha256,
            cancel,
        },
        on_progress,
    )?;

    let staged_dir = staging_fonts_root.join(&entry.dir);
    let extract_res = File::open(&archive_path)
        .map_err(|error| format!("读取字体压缩包失败：{error}"))
        .and_then(|file| {
            extract_verified_font_zip_reader(BufReader::new(file), &staged_dir, entry, remote_tag)
        });
    if extract_res.is_ok() {
        let _ = fs::remove_file(&archive_path);
    }
    extract_res
        .map(|()| staged_dir)
        .map_err(DownloadError::Failed)
}

#[cfg(test)]
fn extract_verified_font_zip(
    bytes: &[u8],
    destination_dir: &Path,
    entry: &FontCatalogEntry,
    tag: &str,
) -> Result<(), String> {
    extract_verified_font_zip_reader(io::Cursor::new(bytes), destination_dir, entry, tag)
}

fn extract_verified_font_zip_reader<R: io::Read + io::Seek>(
    reader: R,
    destination_dir: &Path,
    entry: &FontCatalogEntry,
    tag: &str,
) -> Result<(), String> {
    if destination_dir.exists() {
        let _ = fs::remove_dir_all(destination_dir);
    }
    fs::create_dir_all(destination_dir)
        .map_err(|error| format!("创建临时字体目录失败：{error}"))?;

    let mut archive =
        ZipArchive::new(reader).map_err(|error| format!("字体压缩包格式无效：{error}"))?;
    let mut extracted_files = 0usize;
    for index in 0..archive.len() {
        let mut item = archive
            .by_index(index)
            .map_err(|error| format!("读取字体压缩包条目失败：{error}"))?;
        if item.is_dir() {
            continue;
        }
        let Some(enclosed) = item.enclosed_name() else {
            return Err("字体压缩包包含不安全路径".into());
        };
        let file_name = enclosed
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|name| safe_zip_font_filename(name) && enclosed.components().count() == 1)
            .ok_or_else(|| format!("字体压缩包包含非预期文件：{}", enclosed.display()))?;
        if item.size() > MAX_FONT_ENTRY_BYTES {
            return Err("字体压缩包单文件体积超出限制".into());
        }
        let target = destination_dir.join(file_name);
        let mut out =
            File::create(&target).map_err(|error| format!("写入字体文件失败：{error}"))?;
        let mut buffer = [0_u8; 64 * 1024];
        let mut copied = 0u64;
        loop {
            let n = io::Read::read(&mut item, &mut buffer)
                .map_err(|error| format!("解压字体文件失败：{error}"))?;
            if n == 0 {
                break;
            }
            copied = copied.saturating_add(n as u64);
            if copied > MAX_FONT_ENTRY_BYTES {
                return Err("字体解压内容超出体积上限".into());
            }
            out.write_all(&buffer[..n])
                .map_err(|error| format!("写入字体文件失败：{error}"))?;
        }
        out.flush()
            .map_err(|error| format!("写入字体文件失败：{error}"))?;
        extracted_files += 1;
    }

    if extracted_files == 0
        || !entry
            .files
            .iter()
            .any(|expected| destination_dir.join(expected).is_file())
    {
        return Err("解压结果缺少预期的字体文件".into());
    }

    let sidecar = InstalledFontSidecar::from_entry(entry, tag);
    let sidecar_bytes = serde_json::to_vec_pretty(&sidecar)
        .map_err(|error| format!("序列化字体信息失败：{error}"))?;
    fs::write(destination_dir.join("font.json"), sidecar_bytes)
        .map_err(|error| format!("写入 font.json 失败：{error}"))?;
    Ok(())
}

/// Validates and stages user-selected local `.ttf` / `.otf` files grouped by font family,
/// returning `(catalog_entry, staged_dir)` pairs ready for installation.
pub fn stage_local_font_files(
    paths: &[PathBuf],
    staging_fonts_root: &Path,
) -> Result<Vec<(FontCatalogEntry, PathBuf)>, String> {
    if paths.is_empty() {
        return Err("未选择任何字体文件".into());
    }

    struct FamilyGroup {
        family: String,
        display_name: String,
        language: FontLanguage,
        files: Vec<PathBuf>,
    }

    let mut groups: BTreeMap<String, FamilyGroup> = BTreeMap::new();
    for path in paths {
        let meta = inspect_font_file(path).map_err(|err| {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("选中文件");
            format!("{name}：{err}")
        })?;
        let key = meta.family.to_ascii_lowercase();
        let entry = groups.entry(key).or_insert_with(|| FamilyGroup {
            family: meta.family.clone(),
            display_name: meta.display_name.clone(),
            language: meta.language,
            files: Vec::new(),
        });
        entry.language = match (entry.language, meta.language) {
            (a, b) if a == b => a,
            _ => FontLanguage::Both,
        };
        if !entry.files.iter().any(|existing| existing == path) {
            entry.files.push(path.clone());
        }
    }

    let mut staged = Vec::with_capacity(groups.len());
    for group in groups.into_values() {
        let slug = local_family_slug(&group.family);
        let dir = format!("Local_{}", slug.replace('-', "_"));
        let id = format!("local-{slug}");
        let dest_dir = staging_fonts_root.join(&dir);
        if dest_dir.exists() {
            let _ = fs::remove_dir_all(&dest_dir);
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|error| format!("创建临时本地字体目录失败：{error}"))?;

        let mut filenames = Vec::with_capacity(group.files.len());
        let mut total_bytes = 0u64;
        for (idx, src) in group.files.iter().enumerate() {
            let raw_name = src
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| is_font_binary_filename(n))
                .ok_or_else(|| format!("字体文件名不支持：{}", src.display()))?;
            let filename = if filenames
                .iter()
                .any(|n: &String| n.eq_ignore_ascii_case(raw_name))
            {
                format!("{idx}-{raw_name}")
            } else {
                raw_name.to_string()
            };
            let dest_file = dest_dir.join(&filename);
            let bytes = fs::copy(src, &dest_file)
                .map_err(|error| format!("复制字体文件 {raw_name} 失败：{error}"))?;
            total_bytes = total_bytes.saturating_add(bytes);
            filenames.push(filename);
        }

        let entry = FontCatalogEntry {
            id,
            name: group.display_name,
            family: group.family,
            language: group.language,
            dir: dir.clone(),
            files: filenames,
            license: "本地导入".into(),
            bundled: false,
            archive: String::new(),
            archive_bytes: 0,
            sha256: String::new(),
            total_bytes,
            installed: true,
            local: true,
        };
        let sidecar = InstalledFontSidecar::from_entry(&entry, "local");
        let sidecar_bytes = serde_json::to_vec_pretty(&sidecar)
            .map_err(|error| format!("序列化本地字体元数据失败：{error}"))?;
        fs::write(dest_dir.join("font.json"), sidecar_bytes)
            .map_err(|error| format!("写入 font.json 失败：{error}"))?;
        staged.push((entry, dest_dir));
    }

    Ok(staged)
}

fn local_family_slug(family: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in family.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if !trimmed.is_empty() {
        return trimmed.chars().take(40).collect();
    }
    let mut hasher = Sha256::new();
    hasher.update(family.as_bytes());
    let digest = hasher.finalize();
    hex_encode(&digest[..6])
}

/// Atomically replaces `target_fonts_root/<dir>` with validated staged files (including `font.json`).
pub fn install_staged_font_dir(
    target_fonts_root: &Path,
    dir: &str,
    staged_dir: &Path,
) -> io::Result<()> {
    if !safe_relative_dir(dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid font dir",
        ));
    }
    fs::create_dir_all(target_fonts_root)?;
    let destination = target_fonts_root.join(dir);
    let token = unique_token();
    let backup = target_fonts_root.join(format!(".{dir}.bak.{token}"));
    let temp_dest = target_fonts_root.join(format!(".{dir}.tmp.{token}"));

    if temp_dest.exists() {
        let _ = fs::remove_dir_all(&temp_dest);
    }
    copy_dir_files(staged_dir, &temp_dest)?;

    let had_existing = destination.exists();
    if had_existing {
        fs::rename(&destination, &backup)?;
    }
    if let Err(error) = fs::rename(&temp_dest, &destination) {
        if had_existing && backup.exists() {
            let _ = fs::rename(&backup, &destination);
        }
        let _ = fs::remove_dir_all(&temp_dest);
        return Err(error);
    }
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(())
}

/// Removes an installed font directory `target_fonts_root/<dir>` safely.
pub fn remove_installed_font_dir(target_fonts_root: &Path, dir: &str) -> io::Result<()> {
    if !safe_relative_dir(dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid font dir",
        ));
    }
    let target = target_fonts_root.join(dir);
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    Ok(())
}

fn copy_dir_files(source: &Path, dest: &Path) -> io::Result<()> {
    // Re-check at copy time: the staging directory lives in user-writable %TEMP%,
    // so a same-user process could swap it for a junction after validation.
    let dir_meta = fs::symlink_metadata(source)?;
    if !dir_meta.is_dir() || (dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staged font directory is not a regular directory",
        ));
    }
    fs::create_dir_all(dest)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        if !item.file_type()?.is_file() {
            continue;
        }
        let name = item.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !safe_staged_filename(name_str) {
            continue;
        }
        copy_file_no_reparse(&item.path(), &dest.join(name))?;
    }
    Ok(())
}

/// Copies one staged file by handle, opening with `FILE_FLAG_OPEN_REPARSE_POINT`
/// so a junction/symlink swapped in after validation is rejected rather than
/// followed, and verifying via the open handle that it is a regular file. This
/// closes the validate-then-copy path race for elevated font installation.
fn copy_file_no_reparse(source: &Path, dest: &Path) -> io::Result<()> {
    let wide_source = crate::window::wide(&source.to_string_lossy());
    let handle = unsafe {
        CreateFileW(
            PCWSTR::from_raw(wide_source.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(io::Error::other)?;
    // SAFETY: `handle` is a valid owned file handle; `File` closes it on drop.
    let mut source_file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.map_err(io::Error::other)?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staged font file is not a regular file",
        ));
    }
    let mut dest_file = File::create(dest)?;
    io::copy(&mut source_file, &mut dest_file)?;
    dest_file.sync_all()?;
    Ok(())
}

/// Single operation inside an elevated `--glide-font-worker` batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FontWorkerOp {
    /// Installs validated `staged_dir` into `target_root/<dir>`.
    Install {
        /// Safe relative directory name under `assets/fonts/`.
        dir: String,
        /// Pre-verified temporary directory containing font files and `font.json`.
        staged_dir: PathBuf,
    },
    /// Removes `target_root/<dir>`.
    Remove {
        /// Safe relative directory name under `assets/fonts/`.
        dir: String,
    },
}

/// Batched font installation/removal payload executed in one direct pass or one UAC elevation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontWorkerBatch {
    /// Target `<exe_dir>/assets/fonts` directory.
    pub target_root: PathBuf,
    /// Ordered install/remove operations to execute inside one privilege boundary.
    pub operations: Vec<FontWorkerOp>,
}

/// Applies `batch` directly when `target_root` is writable, or requests a single Windows UAC
/// elevation via `glide-dock.exe --glide-font-worker` for all operations in the batch.
pub fn apply_batch_with_optional_elevation(batch: FontWorkerBatch) -> Result<(), String> {
    if batch.operations.is_empty() {
        return Ok(());
    }
    validate_worker_batch_ops(&batch.operations)?;
    if is_elevated() || fonts_dir_writable(&batch.target_root) {
        return apply_batch_direct(&batch).map_err(|error| format!("写入字体目录失败：{error}"));
    }

    let current_exe =
        std::env::current_exe().map_err(|error| format!("无法获取当前程序路径：{error}"))?;
    let json_bytes = serde_json::to_vec(&batch).map_err(|error| error.to_string())?;
    let mut temp_task_file: Option<PathBuf> = None;

    let arg_payload = if json_bytes.len() * 2 <= MAX_WORKER_CLI_BYTES {
        hex_encode(&json_bytes)
    } else {
        let task_path =
            std::env::temp_dir().join(format!("glide-font-batch-{}.json", unique_token()));
        fs::write(&task_path, &json_bytes)
            .map_err(|error| format!("创建提权字体任务文件失败：{error}"))?;
        let arg = format!("@{}", task_path.display());
        temp_task_file = Some(task_path);
        arg
    };

    let args = format!("{FONT_WORKER_FLAG} {}", quote_argument(&arg_payload));
    let elevated_res = run_elevated(&current_exe, &args);
    if let Some(path) = temp_task_file {
        let _ = fs::remove_file(path);
    }

    let exit_code = elevated_res.map_err(|error| {
        if elevation_canceled(&error) {
            "已取消管理员 UAC 授权，未修改安装目录中的字体。".to_string()
        } else {
            format!("无法请求管理员权限：{error}")
        }
    })?;
    match exit_code {
        0 => Ok(()),
        code => Err(format!("提权处理字体失败（退出码 {code}）")),
    }
}

fn apply_batch_direct(batch: &FontWorkerBatch) -> io::Result<()> {
    for op in &batch.operations {
        match op {
            FontWorkerOp::Install { dir, staged_dir } => {
                install_staged_font_dir(&batch.target_root, dir, staged_dir)?;
            }
            FontWorkerOp::Remove { dir } => {
                remove_installed_font_dir(&batch.target_root, dir)?;
            }
        }
    }
    Ok(())
}

/// Runs inside the elevated `glide-dock.exe --glide-font-worker` child process.
#[must_use]
pub fn run_font_worker(args: &[String]) -> i32 {
    let Ok(batch) = parse_worker_batch(args) else {
        return 2;
    };
    if !is_elevated() {
        return 5;
    }
    let Some(expected_root) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("assets").join("fonts")))
    else {
        return 3;
    };
    if !same_path_insensitive(&batch.target_root, &expected_root) {
        return 6;
    }
    if validate_worker_batch_ops(&batch.operations).is_err() {
        return 4;
    }
    match apply_batch_direct(&batch) {
        Ok(()) => 0,
        Err(error) => {
            tracing::error!(%error, "elevated font worker failed to apply batch");
            1
        }
    }
}

fn validate_worker_batch_ops(ops: &[FontWorkerOp]) -> Result<(), String> {
    if ops.is_empty() || ops.len() > MAX_BATCH_OPS {
        return Err("字体批量操作数量超出允许范围".into());
    }
    for op in ops {
        match op {
            FontWorkerOp::Install { dir, staged_dir } => {
                if !safe_relative_dir(dir) {
                    return Err(format!("字体目录名无效：{dir}"));
                }
                validate_staged_dir_for_install(staged_dir)?;
            }
            FontWorkerOp::Remove { dir } => {
                if !safe_relative_dir(dir) {
                    return Err(format!("字体目录名无效：{dir}"));
                }
            }
        }
    }
    Ok(())
}

fn validate_staged_dir_for_install(staged_dir: &Path) -> Result<(), String> {
    let dir_meta =
        fs::symlink_metadata(staged_dir).map_err(|error| format!("找不到暂存字体目录：{error}"))?;
    if !dir_meta.is_dir() || (dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err("暂存字体目录类型无效".into());
    }

    let mut total_bytes = 0u64;
    let mut font_files = 0usize;
    let items =
        fs::read_dir(staged_dir).map_err(|error| format!("读取暂存字体目录失败：{error}"))?;
    for item in items {
        let item = item.map_err(|error| format!("读取暂存文件失败：{error}"))?;
        let item_meta = fs::symlink_metadata(item.path())
            .map_err(|error| format!("读取文件属性失败：{error}"))?;
        if !item_meta.is_file()
            || (item_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        {
            return Err("暂存目录只能包含常规文件".into());
        }
        let name = item.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("暂存目录包含非 UTF-8 文件名".into());
        };
        if !safe_staged_filename(name_str) {
            return Err(format!("暂存目录包含不允许的文件：{name_str}"));
        }
        if is_font_binary_filename(name_str) {
            font_files += 1;
        }
        total_bytes = total_bytes.saturating_add(item_meta.len());
        if total_bytes > MAX_FONT_ARCHIVE_BYTES as u64 {
            return Err("暂存字体目录总大小超出上限".into());
        }
    }
    if font_files == 0 {
        return Err("暂存字体目录缺少字体文件".into());
    }
    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    hex
}

fn parse_worker_batch(args: &[String]) -> Result<FontWorkerBatch, ()> {
    if args.len() != 2 || args[0] != FONT_WORKER_FLAG {
        return Err(());
    }
    let payload = &args[1];
    if let Some(file_arg) = payload.strip_prefix('@') {
        let task_path = Path::new(file_arg);
        let temp_dir = std::env::temp_dir();
        let canonical_task = task_path.canonicalize().map_err(|_| ())?;
        let canonical_temp = temp_dir.canonicalize().map_err(|_| ())?;
        let name = canonical_task
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or(())?;
        if !canonical_task.starts_with(&canonical_temp)
            || !name.starts_with("glide-font-batch-")
            || !name.ends_with(".json")
        {
            return Err(());
        }
        // Bound the task file so a pre-planted giant payload cannot OOM the
        // elevated worker, and reject reparse points swapped in after staging.
        let meta = fs::symlink_metadata(&canonical_task).map_err(|_| ())?;
        if !meta.is_file()
            || meta.len() > MAX_WORKER_TASK_BYTES as u64
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        {
            return Err(());
        }
        let bytes = fs::read(&canonical_task).map_err(|_| ())?;
        let _ = fs::remove_file(&canonical_task);
        return serde_json::from_slice(&bytes).map_err(|_| ());
    }

    if payload.len() > MAX_WORKER_CLI_BYTES * 2 || !payload.len().is_multiple_of(2) {
        return Err(());
    }
    let mut bytes = Vec::with_capacity(payload.len() / 2);
    for pair in payload.as_bytes().as_chunks::<2>().0 {
        let text = std::str::from_utf8(pair).map_err(|_| ())?;
        bytes.push(u8::from_str_radix(text, 16).map_err(|_| ())?);
    }
    serde_json::from_slice(&bytes).map_err(|_| ())
}

fn same_path_insensitive(left: &Path, right: &Path) -> bool {
    let l = left.canonicalize().unwrap_or_else(|_| left.to_path_buf());
    let r = right.canonicalize().unwrap_or_else(|_| right.to_path_buf());
    l.to_string_lossy()
        .eq_ignore_ascii_case(&r.to_string_lossy())
}

fn safe_archive_name(name: &str) -> bool {
    name.starts_with("Glide-Dock-font-")
        && name.ends_with(".zip")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

fn safe_relative_dir(dir: &str) -> bool {
    !dir.is_empty()
        && Path::new(dir)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && dir
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_font_binary_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".ttf") || lower.ends_with(".otf"))
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

fn safe_zip_font_filename(name: &str) -> bool {
    name.eq_ignore_ascii_case("LICENSE.txt") || is_font_binary_filename(name)
}

fn safe_staged_filename(name: &str) -> bool {
    name.eq_ignore_ascii_case("font.json") || safe_zip_font_filename(name)
}

fn unique_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{}-{nanos}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::FontLanguage;

    fn sample_smiley() -> FontCatalogEntry {
        FontCatalogEntry {
            id: "smiley-sans".into(),
            name: "得意黑".into(),
            family: "Smiley Sans".into(),
            language: FontLanguage::Zh,
            dir: "SmileySans".into(),
            files: vec!["SmileySans-Oblique.ttf".into()],
            license: "SIL OFL 1.1".into(),
            bundled: true,
            archive: "Glide-Dock-font-smiley-sans.zip".into(),
            archive_bytes: 1024,
            sha256: "a".repeat(64),
            total_bytes: 0,
            installed: false,
            local: false,
        }
    }

    #[test]
    fn cloud_catalog_race_returns_cnb_immediately_without_waiting_for_slow_github() {
        let cat = CloudFontCatalog {
            version: 2,
            tag: "v1.0.0".into(),
            generated_at: String::new(),
            fonts: vec![sample_smiley()],
        };
        let started = Instant::now();
        let picked = race_font_catalog_sources(
            ReleaseRouteMode::Smart,
            move || {
                Ok(RemoteFontCatalog {
                    source: ReleaseSource::Cnb,
                    tag: "v1.0.0".into(),
                    catalog: cat,
                    elapsed: Duration::from_millis(5),
                })
            },
            || {
                thread::sleep(Duration::from_secs(2));
                Err("GitHub 超时".into())
            },
        )
        .unwrap();
        assert_eq!(picked.source, ReleaseSource::Cnb);
        assert_eq!(picked.find_entry("SMILEY-SANS").unwrap().dir, "SmileySans");
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn worker_batch_round_trip_and_staged_validation() {
        let temp = crate::test_data_dir().join(format!("glide-font-batch-test-{}", unique_token()));
        let _ = fs::remove_dir_all(&temp);
        let staged = temp.join("staged-smiley");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("SmileySans-Oblique.ttf"), b"OTTO-test").unwrap();

        let batch = FontWorkerBatch {
            target_root: PathBuf::from(r"C:\Program Files\Glide-Dock\assets\fonts"),
            operations: vec![
                FontWorkerOp::Install {
                    dir: "SmileySans".into(),
                    staged_dir: staged.clone(),
                },
                FontWorkerOp::Remove {
                    dir: "OpenRunde".into(),
                },
            ],
        };
        assert!(validate_worker_batch_ops(&batch.operations).is_ok());

        let json_bytes = serde_json::to_vec(&batch).unwrap();
        let parsed =
            parse_worker_batch(&[FONT_WORKER_FLAG.into(), hex_encode(&json_bytes)]).unwrap();
        assert_eq!(parsed.operations.len(), 2);

        // Reject unexpected .exe in staged dir.
        fs::write(staged.join("bad.exe"), b"MZ").unwrap();
        assert!(validate_worker_batch_ops(&batch.operations).is_err());
        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn zip_extraction_writes_sidecar_and_installs_without_root_catalog() {
        let temp = crate::test_data_dir().join(format!("glide-font-zip-test-{}", unique_token()));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();

        let smiley = sample_smiley();

        // Build a zip containing a bogus .exe file -> must be rejected.
        let mut cursor = io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            zip.start_file("unexpected.bin", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"test").unwrap();
            zip.finish().unwrap();
        }
        let err =
            extract_verified_font_zip(&cursor.into_inner(), &temp.join("bad"), &smiley, "v1.0.0")
                .expect_err("must reject non-font file");
        assert!(err.contains("非预期文件"));

        // Valid font zip + install into target root.
        let mut valid_cursor = io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut valid_cursor);
            zip.start_file(
                "SmileySans-Oblique.ttf",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(b"OTTO-test").unwrap();
            zip.finish().unwrap();
        }
        let staged = temp.join("staged");
        extract_verified_font_zip(&valid_cursor.into_inner(), &staged, &smiley, "v1.0.0").unwrap();
        assert!(staged.join("font.json").is_file());

        let install_root = temp.join("installed_fonts");
        install_staged_font_dir(&install_root, &smiley.dir, &staged).unwrap();
        assert!(
            install_root
                .join("SmileySans/SmileySans-Oblique.ttf")
                .is_file()
        );
        assert!(install_root.join("SmileySans/font.json").is_file());
        assert!(!install_root.join("catalog.json").exists());

        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn rejects_invalid_local_font_and_stages_valid_windows_font() {
        let temp = crate::test_data_dir().join(format!("glide-local-font-test-{}", unique_token()));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();

        let bad_font = temp.join("broken.ttf");
        fs::write(&bad_font, b"not-a-real-font").unwrap();
        let err = stage_local_font_files(&[bad_font], &temp.join("stage"))
            .expect_err("bogus font bytes should be rejected");
        assert!(err.contains("broken.ttf"));

        let segoe =
            PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()))
                .join("Fonts")
                .join("segoeui.ttf");
        if segoe.is_file() {
            let staged_root = temp.join("stage");
            let staged = stage_local_font_files(&[segoe], &staged_root)
                .expect("Segoe UI system font should stage cleanly");
            assert_eq!(staged.len(), 1);
            let (entry, staged_dir) = &staged[0];
            assert!(entry.local);
            assert!(entry.family.eq_ignore_ascii_case("Segoe UI"));
            assert!(staged_dir.join("font.json").is_file());

            let install_root = temp.join("installed");
            install_staged_font_dir(&install_root, &entry.dir, staged_dir).unwrap();
            let merged = crate::fonts::merge_catalog_with_installed(&install_root, &[]);
            assert_eq!(merged.len(), 1);
            assert!(merged[0].local);
            assert!(merged[0].installed);
            assert_eq!(merged[0].id, entry.id);
        }

        let _ = fs::remove_dir_all(&temp);
    }
}
