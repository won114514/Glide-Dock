//! Shared Release font manifest lookup, verified archive extraction, and UAC install worker.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Cursor, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dock_core::{
    BUILTIN_FONT_CATALOG_JSON, FontCatalogEntry, FontReleaseAsset, FontReleaseManifest,
    normalize_font_id,
};
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::fonts::{builtin_font_catalog, fonts_dir_writable};
use crate::http::{http_get, http_get_with_progress, sha256_hex, sha256_matches};
use crate::process::{elevation_canceled, quote_argument, run_elevated};
use crate::system::is_elevated;

/// Command-line flag invoking `glide-dock.exe` as an elevated font install/removal worker.
pub const FONT_WORKER_FLAG: &str = "--glide-font-worker";

/// Release manifest asset filename published alongside `Glide-Dock-v*-Setup.exe`.
pub const FONT_MANIFEST_ASSET: &str = "Glide-Dock-fonts-manifest.json";

const GITHUB_REPOSITORY: &str = "won114514/Glide-Dock";
const CNB_REPOSITORY: &str = "won114514/Glide-Dock";
const GITHUB_RELEASES_API: &str = "https://api.github.com/repos/won114514/Glide-Dock/releases";
const CNB_RELEASES_PAGE: &str = "https://cnb.cool/won114514/Glide-Dock/-/releases";
const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_FONT_ARCHIVE_BYTES: usize = 160 * 1024 * 1024;
const MAX_FONT_ENTRY_BYTES: u64 = 80 * 1024 * 1024;
const MAX_WORKER_PAYLOAD_BYTES: usize = 16 * 1024;
const CNB_PRIORITY_GRACE: Duration = Duration::from_millis(400);

/// Official Release mirror source providing font manifest and archive assets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseSource {
    /// CNB mirror (`cnb.cool`).
    Cnb,
    /// GitHub Releases (`github.com`).
    Github,
}

impl ReleaseSource {
    /// Display name for status banners.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cnb => "CNB",
            Self::Github => "GitHub",
        }
    }

    /// Fallback source if the primary download fails.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Cnb => Self::Github,
            Self::Github => Self::Cnb,
        }
    }

    /// Direct download URL for asset `name` under `tag`.
    #[must_use]
    pub fn asset_url(self, tag: &str, name: &str) -> String {
        match self {
            Self::Cnb => {
                format!("https://cnb.cool/{CNB_REPOSITORY}/-/releases/download/{tag}/{name}")
            }
            Self::Github => {
                format!("https://github.com/{GITHUB_REPOSITORY}/releases/download/{tag}/{name}")
            }
        }
    }
}

/// Discovered Release font manifest bound to its fastest responding source.
#[derive(Debug, Clone)]
pub struct RemoteFontManifest {
    /// Source that supplied the verified manifest.
    pub source: ReleaseSource,
    /// Release tag hosting the font assets (`vX.Y.Z`).
    pub tag: String,
    /// Parsed manifest entries.
    pub manifest: FontReleaseManifest,
    /// Round-trip duration observed when probing the source.
    pub elapsed: Duration,
}

impl RemoteFontManifest {
    /// Finds the downloadable archive specification for `font_id`.
    #[must_use]
    pub fn find_asset(&self, font_id: &str) -> Option<&FontReleaseAsset> {
        let normalized = normalize_font_id(font_id);
        self.manifest
            .fonts
            .iter()
            .find(|asset| asset.id.eq_ignore_ascii_case(&normalized))
    }
}

/// Fetches `Glide-Dock-fonts-manifest.json` from CNB and GitHub in parallel,
/// preferring a matching `tag_hint` release (for example `"v0.4.5"`) and falling back
/// to the latest release that carries the font manifest.
pub fn fetch_remote_font_manifest(tag_hint: &str) -> Result<RemoteFontManifest, String> {
    fetch_remote_font_manifest_with_route(tag_hint, "smart")
}

/// Fetches the font manifest using `"smart"`, `"cnb"`, or `"github"` route preference.
pub fn fetch_remote_font_manifest_with_route(
    tag_hint: &str,
    route_mode: &str,
) -> Result<RemoteFontManifest, String> {
    let hint = normalize_tag(tag_hint);
    let hint_cnb = hint.clone();
    let hint_gh = hint;

    race_font_manifest_sources(
        route_mode,
        move || fetch_manifest_from_source(ReleaseSource::Cnb, &hint_cnb),
        move || fetch_manifest_from_source(ReleaseSource::Github, &hint_gh),
    )
}

fn race_font_manifest_sources<F1, F2>(
    route_mode: &str,
    cnb_task: F1,
    github_task: F2,
) -> Result<RemoteFontManifest, String>
where
    F1: FnOnce() -> Result<RemoteFontManifest, String> + Send + 'static,
    F2: FnOnce() -> Result<RemoteFontManifest, String> + Send + 'static,
{
    let prefer_github = route_mode.trim().eq_ignore_ascii_case("github");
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
        return Err("无法连接任何字体发布源".into());
    };

    match (first_source, first_result) {
        (ReleaseSource::Cnb, Ok(cnb_manifest)) => {
            if prefer_github
                && let Ok((ReleaseSource::Github, Ok(gh_manifest))) =
                    rx.recv_timeout(CNB_PRIORITY_GRACE)
            {
                Ok(gh_manifest)
            } else {
                Ok(cnb_manifest)
            }
        }
        (ReleaseSource::Github, Ok(gh_manifest)) => {
            if !prefer_github
                && let Ok((ReleaseSource::Cnb, Ok(cnb_manifest))) =
                    rx.recv_timeout(CNB_PRIORITY_GRACE)
            {
                Ok(cnb_manifest)
            } else {
                Ok(gh_manifest)
            }
        }
        (source, Err(error)) => {
            errors.push(format!("{}：{error}", source.label()));
            match rx.recv() {
                Ok((_, Ok(manifest))) => Ok(manifest),
                Ok((other_source, Err(other_err))) => {
                    errors.push(format!("{}：{other_err}", other_source.label()));
                    Err(format!(
                        "无法获取 Release 字体清单（{}）",
                        errors.join("；")
                    ))
                }
                Err(_) => Err(format!(
                    "无法获取 Release 字体清单（{}）",
                    errors.join("；")
                )),
            }
        }
    }
}

fn normalize_tag(tag: &str) -> String {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    } else if trimmed.starts_with('v') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

fn fetch_manifest_from_source(
    source: ReleaseSource,
    tag_hint: &str,
) -> Result<RemoteFontManifest, String> {
    let started = Instant::now();
    // Try exact version tag manifest directly first (fast single request).
    if let Ok(bytes) = http_get(
        &source.asset_url(tag_hint, FONT_MANIFEST_ASSET),
        MAX_MANIFEST_BYTES,
    ) && let Ok(manifest) = parse_font_manifest(&bytes)
    {
        return Ok(RemoteFontManifest {
            source,
            tag: tag_hint.to_string(),
            manifest,
            elapsed: started.elapsed(),
        });
    }

    // Fall back to the latest release that carries `Glide-Dock-fonts-manifest.json`.
    let latest_tag = find_latest_tag_with_manifest(source)?;
    let bytes = http_get(
        &source.asset_url(&latest_tag, FONT_MANIFEST_ASSET),
        MAX_MANIFEST_BYTES,
    )?;
    let manifest = parse_font_manifest(&bytes)?;
    Ok(RemoteFontManifest {
        source,
        tag: latest_tag,
        manifest,
        elapsed: started.elapsed(),
    })
}

fn parse_font_manifest(bytes: &[u8]) -> Result<FontReleaseManifest, String> {
    let manifest: FontReleaseManifest =
        serde_json::from_slice(bytes).map_err(|error| format!("字体清单 JSON 无效：{error}"))?;
    if manifest.version != 1 || manifest.fonts.is_empty() {
        return Err("字体清单版本或内容无效".into());
    }
    Ok(manifest)
}

fn find_latest_tag_with_manifest(source: ReleaseSource) -> Result<String, String> {
    match source {
        ReleaseSource::Github => {
            let bytes = http_get(GITHUB_RELEASES_API, MAX_MANIFEST_BYTES)?;
            let releases: Vec<serde_json::Value> =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            for release in releases {
                if release
                    .get("draft")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
                    || release
                        .get("prerelease")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                {
                    continue;
                }
                let Some(tag) = release.get("tag_name").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let has_manifest = release
                    .get("assets")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|assets| {
                        assets.iter().any(|asset| {
                            asset.get("name").and_then(serde_json::Value::as_str)
                                == Some(FONT_MANIFEST_ASSET)
                        })
                    });
                if has_manifest {
                    return Ok(tag.to_string());
                }
            }
            Err("GitHub Release 中尚未上传字体清单".into())
        }
        ReleaseSource::Cnb => {
            let html = http_get(CNB_RELEASES_PAGE, MAX_MANIFEST_BYTES)?;
            parse_latest_cnb_tag_with_manifest(&html)
        }
    }
}

fn parse_latest_cnb_tag_with_manifest(html: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(html).map_err(|error| format!("CNB 页面编码无效：{error}"))?;
    let marker = "id=\"__NEXT_DATA__\"";
    let start = text
        .find(marker)
        .and_then(|index| text[index..].find('>').map(|end| index + end + 1))
        .ok_or_else(|| "CNB 页面缺少发布数据".to_string())?;
    let end = text[start..]
        .find("</script>")
        .map(|index| start + index)
        .ok_or_else(|| "CNB 页面发布数据不完整".to_string())?;
    let root: serde_json::Value =
        serde_json::from_str(&text[start..end]).map_err(|error| error.to_string())?;
    let releases =
        find_cnb_releases(&root).ok_or_else(|| "CNB 发布页未包含 Release 列表".to_string())?;
    for release in releases {
        if release.get("is_draft").and_then(serde_json::Value::as_bool) == Some(true)
            || release
                .get("is_prerelease")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            continue;
        }
        let Some(tag_ref) = release.get("tag_ref").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(tag) = tag_ref.rsplit('/').next() else {
            continue;
        };
        let has_manifest = release
            .get("assets")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|assets| {
                assets.iter().any(|asset| {
                    asset.get("name").and_then(serde_json::Value::as_str)
                        == Some(FONT_MANIFEST_ASSET)
                })
            });
        if has_manifest {
            return Ok(tag.to_string());
        }
    }
    Err("CNB Release 中尚未上传字体清单".into())
}

fn find_cnb_releases(value: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    match value {
        serde_json::Value::Object(object) => object.iter().find_map(|(key, val)| {
            if key == "releases" && val.is_array() {
                val.as_array()
            } else {
                find_cnb_releases(val)
            }
        }),
        serde_json::Value::Array(items) => items.iter().find_map(find_cnb_releases),
        _ => None,
    }
}

/// Downloads, SHA-256 verifies, and extracts a font archive into `staging_fonts_root/<dir>`.
pub fn download_and_extract_font(
    remote: &RemoteFontManifest,
    entry: &FontCatalogEntry,
    staging_fonts_root: &Path,
    on_progress: impl FnMut(ReleaseSource, u8),
) -> Result<PathBuf, String> {
    download_and_extract_font_with_route(remote, entry, staging_fonts_root, "smart", on_progress)
}

/// Downloads and verifies a font archive with an explicit `"smart"`, `"cnb"`, or `"github"` route.
pub fn download_and_extract_font_with_route(
    remote: &RemoteFontManifest,
    entry: &FontCatalogEntry,
    staging_fonts_root: &Path,
    route_mode: &str,
    mut on_progress: impl FnMut(ReleaseSource, u8),
) -> Result<PathBuf, String> {
    let asset = remote
        .find_asset(&entry.id)
        .ok_or_else(|| format!("Release 清单中未找到字体 {}（{}）", entry.name, entry.id))?;
    if !safe_archive_name(&asset.archive) || !safe_relative_dir(&entry.dir) {
        return Err("字体资源名称无效".into());
    }
    let primary_source = match route_mode.trim().to_ascii_lowercase().as_str() {
        "cnb" => ReleaseSource::Cnb,
        "github" => ReleaseSource::Github,
        _ => remote.source,
    };
    let fallback_source = primary_source.other();
    let primary_url = primary_source.asset_url(&remote.tag, &asset.archive);
    let fallback_url = fallback_source.asset_url(&remote.tag, &asset.archive);

    let archive_bytes = match download_verified_archive(
        &primary_url,
        asset.archive_bytes,
        &asset.sha256,
        &mut |pct| on_progress(primary_source, pct),
    ) {
        Ok(bytes) => bytes,
        Err(primary_err) => download_verified_archive(
            &fallback_url,
            asset.archive_bytes,
            &asset.sha256,
            &mut |pct| on_progress(fallback_source, pct),
        )
        .map_err(|fallback_err| format!("{primary_err}；备用源：{fallback_err}"))?,
    };

    let staged_dir = staging_fonts_root.join(&entry.dir);
    extract_verified_font_zip(&archive_bytes, &staged_dir, entry)?;
    Ok(staged_dir)
}

fn download_verified_archive(
    url: &str,
    expected_bytes: u64,
    expected_sha256: &str,
    on_progress: &mut impl FnMut(u8),
) -> Result<Vec<u8>, String> {
    let mut last_percent = 0u8;
    let bytes = http_get_with_progress(url, MAX_FONT_ARCHIVE_BYTES, |received, total| {
        let total = if total > 0 { total } else { expected_bytes };
        let pct = received
            .saturating_mul(100)
            .checked_div(total)
            .map_or(0, |value| value.min(99) as u8);
        if pct != last_percent {
            last_percent = pct;
            on_progress(pct);
        }
    })?;
    if expected_bytes > 0 && bytes.len() as u64 != expected_bytes {
        return Err(format!(
            "字体压缩包大小不一致（实际 {} 字节，预期 {} 字节）",
            bytes.len(),
            expected_bytes
        ));
    }
    let actual_hash = sha256_hex(&bytes);
    if !sha256_matches(&actual_hash, expected_sha256) {
        return Err("字体压缩包 SHA-256 校验不匹配".into());
    }
    on_progress(100);
    Ok(bytes)
}

fn extract_verified_font_zip(
    bytes: &[u8],
    destination_dir: &Path,
    entry: &FontCatalogEntry,
) -> Result<(), String> {
    if destination_dir.exists() {
        let _ = fs::remove_dir_all(destination_dir);
    }
    fs::create_dir_all(destination_dir)
        .map_err(|error| format!("创建临时字体目录失败：{error}"))?;

    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("字体压缩包格式无效：{error}"))?;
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
            .filter(|name| safe_font_filename(name) && enclosed.components().count() == 1)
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
    Ok(())
}

/// Ensures `target_fonts_root/catalog.json` exists and atomically replaces `target_fonts_root/<dir>`
/// with the files from `staged_dir`.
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
    let catalog_path = target_fonts_root.join("catalog.json");
    if !catalog_path.is_file() {
        fs::write(&catalog_path, BUILTIN_FONT_CATALOG_JSON.as_bytes())?;
    }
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
        if !safe_font_filename(name_str) {
            continue;
        }
        fs::copy(item.path(), dest.join(name))?;
    }
    Ok(())
}

/// Action executed directly or via elevated `--glide-font-worker` UAC helper.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FontWorkerAction {
    /// Installs `staged_dir` into `target_root/<dir>`.
    Install {
        /// Installed `<exe_dir>/assets/fonts` directory.
        target_root: PathBuf,
        /// Safe font subdirectory name matching `catalog.json`.
        dir: String,
        /// Pre-verified staging directory containing extracted font files.
        staged_dir: PathBuf,
    },
    /// Deletes `target_root/<dir>`.
    Remove {
        /// Installed `<exe_dir>/assets/fonts` directory.
        target_root: PathBuf,
        /// Safe font subdirectory name matching `catalog.json`.
        dir: String,
    },
}

/// Applies `action` directly when `target_root` is writable, or requests Windows UAC elevation
/// via `glide-dock.exe --glide-font-worker` when Administrator permission is required.
pub fn apply_with_optional_elevation(action: FontWorkerAction) -> Result<(), String> {
    let target_root = match &action {
        FontWorkerAction::Install { target_root, .. }
        | FontWorkerAction::Remove { target_root, .. } => target_root,
    };
    if is_elevated() || fonts_dir_writable(target_root) {
        return apply_action_direct(&action).map_err(|error| format!("写入字体目录失败：{error}"));
    }

    let current_exe =
        std::env::current_exe().map_err(|error| format!("无法获取当前程序路径：{error}"))?;
    let payload = encode_worker_action(&action)?;
    let args = format!("{FONT_WORKER_FLAG} {}", quote_argument(&payload));
    let exit_code = run_elevated(&current_exe, &args).map_err(|error| {
        if elevation_canceled(&error) {
            "已取消管理员 UAC 授权，未修改安装目录中的字体。".to_string()
        } else {
            format!("无法请求管理员权限：{error}")
        }
    })?;
    match exit_code {
        0 => Ok(()),
        code => Err(format!("提权安装字体失败（退出码 {code}）")),
    }
}

fn apply_action_direct(action: &FontWorkerAction) -> io::Result<()> {
    match action {
        FontWorkerAction::Install {
            target_root,
            dir,
            staged_dir,
        } => install_staged_font_dir(target_root, dir, staged_dir),
        FontWorkerAction::Remove { target_root, dir } => {
            remove_installed_font_dir(target_root, dir)
        }
    }
}

/// Runs inside the elevated `glide-dock.exe --glide-font-worker` child process.
#[must_use]
pub fn run_font_worker(args: &[String]) -> i32 {
    let Ok(action) = parse_worker_action(args) else {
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
    let (target_root, dir) = match &action {
        FontWorkerAction::Install {
            target_root,
            dir,
            staged_dir,
        } => {
            if !staged_dir.is_dir() {
                return 4;
            }
            (target_root, dir)
        }
        FontWorkerAction::Remove { target_root, dir } => (target_root, dir),
    };
    if !same_path_insensitive(target_root, &expected_root) {
        return 6;
    }
    if !builtin_font_catalog().iter().any(|entry| entry.dir == *dir) {
        return 7;
    }
    match apply_action_direct(&action) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn encode_worker_action(action: &FontWorkerAction) -> Result<String, String> {
    let bytes = serde_json::to_vec(action).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_WORKER_PAYLOAD_BYTES {
        return Err("字体工作进程参数过长".into());
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Ok(hex)
}

fn parse_worker_action(args: &[String]) -> Result<FontWorkerAction, ()> {
    if args.len() != 2 || args[0] != FONT_WORKER_FLAG {
        return Err(());
    }
    let payload = &args[1];
    if payload.len() > MAX_WORKER_PAYLOAD_BYTES * 2 || !payload.len().is_multiple_of(2) {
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

fn safe_font_filename(name: &str) -> bool {
    if name.eq_ignore_ascii_case("LICENSE.txt") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".ttf") || lower.ends_with(".otf"))
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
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

    #[test]
    fn parses_font_manifest_and_finds_asset() {
        let json = serde_json::json!({
            "version": 1,
            "tag": "v0.4.5",
            "fonts": [{
                "id": "smiley-sans",
                "dir": "SmileySans",
                "archive": "Glide-Dock-font-smiley-sans.zip",
                "archive_bytes": 1024,
                "sha256": "a".repeat(64)
            }]
        });
        let manifest = parse_font_manifest(json.to_string().as_bytes()).expect("valid manifest");
        let remote = RemoteFontManifest {
            source: ReleaseSource::Cnb,
            tag: "v0.4.5".into(),
            manifest,
            elapsed: Duration::from_millis(10),
        };
        assert_eq!(
            remote.find_asset("SMILEY-SANS").unwrap().archive,
            "Glide-Dock-font-smiley-sans.zip"
        );
    }

    #[test]
    fn cnb_html_parser_handles_nonce_and_crossorigin_attributes() {
        let html = format!(
            r#"<html><script id="__NEXT_DATA__" type="application/json" nonce="abc" crossorigin="anonymous">{}</script></html>"#,
            serde_json::json!({
                "props": {
                    "pageProps": {
                        "initialState": {
                            "releases": [
                                {
                                    "tag_ref": "refs/tags/v0.4.6",
                                    "is_draft": false,
                                    "is_prerelease": false,
                                    "assets": [
                                        { "name": FONT_MANIFEST_ASSET }
                                    ]
                                }
                            ]
                        }
                    }
                }
            })
        );
        let tag = parse_latest_cnb_tag_with_manifest(html.as_bytes()).unwrap();
        assert_eq!(tag, "v0.4.6");
    }

    #[test]
    fn manifest_race_returns_cnb_immediately_without_waiting_for_slow_github() {
        let json = serde_json::json!({
            "version": 1,
            "tag": "v0.4.6",
            "fonts": [{
                "id": "smiley-sans",
                "dir": "SmileySans",
                "archive": "Glide-Dock-font-smiley-sans.zip",
                "archive_bytes": 1024,
                "sha256": "a".repeat(64)
            }]
        });
        let manifest = parse_font_manifest(json.to_string().as_bytes()).unwrap();
        let started = Instant::now();
        let picked = race_font_manifest_sources(
            "smart",
            move || {
                Ok(RemoteFontManifest {
                    source: ReleaseSource::Cnb,
                    tag: "v0.4.6".into(),
                    manifest,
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
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn worker_action_round_trip_validates_payload() {
        let action = FontWorkerAction::Remove {
            target_root: PathBuf::from(r"C:\Program Files\Glide-Dock\assets\fonts"),
            dir: "SmileySans".into(),
        };
        let encoded = encode_worker_action(&action).unwrap();
        let parsed = parse_worker_action(&[FONT_WORKER_FLAG.into(), encoded]).unwrap();
        assert!(matches!(parsed, FontWorkerAction::Remove { .. }));
    }

    #[test]
    fn zip_extraction_and_install_rejects_unexpected_files() {
        let temp = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-data")
            .join(format!("glide-font-zip-test-{}", unique_token()));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();

        // Build a zip containing a bogus .exe file -> must be rejected.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            zip.start_file("unexpected.bin", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"test").unwrap();
            zip.finish().unwrap();
        }
        let catalog = builtin_font_catalog();
        let smiley = catalog.iter().find(|e| e.id == "smiley-sans").unwrap();
        let err = extract_verified_font_zip(&cursor.into_inner(), &temp.join("bad"), smiley)
            .expect_err("must reject non-font file");
        assert!(err.contains("非预期文件"));

        // Valid font zip + install into target root.
        let mut valid_cursor = Cursor::new(Vec::new());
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
        extract_verified_font_zip(&valid_cursor.into_inner(), &staged, smiley).unwrap();
        let install_root = temp.join("installed_fonts");
        install_staged_font_dir(&install_root, &smiley.dir, &staged).unwrap();
        assert!(install_root.join("catalog.json").is_file());
        assert!(
            install_root
                .join("SmileySans/SmileySans-Oblique.ttf")
                .is_file()
        );
        remove_installed_font_dir(&install_root, &smiley.dir).unwrap();
        assert!(!install_root.join("SmileySans").exists());
        let _ = fs::remove_dir_all(&temp);
    }
}
