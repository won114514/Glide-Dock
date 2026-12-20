//! Release discovery, metadata verification, resumable download, cache reuse, and handoff.

use std::fs;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use dock_core::ReleaseRouteMode;
use dock_platform_windows::http::{
    DownloadError, DownloadProgress, ResumableDownloadRequest, file_sha256_hex,
    http_download_resumable, http_get, sha256_matches,
};
use dock_platform_windows::release::{
    APP_RELEASE_REPO, ReleaseSource, RemoteRelease, fetch_latest_releases_for,
    fetch_release_list_for,
};
use semver::Version;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::WaitForInputIdle;

const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 1024;
const MAX_INSTALLER_BYTES: usize = 128 * 1024 * 1024;
const CNB_PRIORITY_GRACE: Duration = Duration::from_millis(400);
const LAUNCH_IDLE_TIMEOUT_MS: u32 = 10_000;

/// Validated command-line configuration for the bootstrapper.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BootstrapConfig {
    /// Optional pinned release tag (e.g. `"v0.6.7"`). `None` fetches the latest stable release.
    pub target_tag: Option<String>,
    /// Preferred release mirror strategy.
    pub route_mode: ReleaseRouteMode,
    /// Safe flags forwarded verbatim to the downloaded `Setup.exe`.
    pub passthrough_args: Vec<String>,
}

/// Resolved release metadata for one mirror source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseCandidate {
    pub source: ReleaseSource,
    pub version: Version,
    pub tag: String,
    pub installer_size: u64,
    pub installer_sha256: Option<String>,
}

/// Verified release plan returned by the metadata-check phase before downloading.
#[derive(Debug, Clone)]
pub struct PreparedRelease {
    pub candidates: Vec<ReleaseCandidate>,
    pub tag: String,
    pub primary_source: ReleaseSource,
    pub installer_size: u64,
    pub expected_sha256: String,
    pub checksum_bytes: Vec<u8>,
    pub final_path: PathBuf,
    pub partial_path: PathBuf,
    pub checksum_path: PathBuf,
    pub cached: bool,
    pub has_partial: bool,
}

/// Live UI events emitted by the background worker thread.
#[derive(Debug, Clone)]
pub enum WorkerEvent {
    Checking {
        mode: ReleaseRouteMode,
    },
    Prepared(Box<PreparedRelease>),
    Downloading {
        tag: String,
        source: ReleaseSource,
        received: u64,
        total: u64,
        bytes_per_sec: u64,
        resumed: bool,
    },
    Verifying {
        tag: String,
    },
    Downloaded {
        tag: String,
        path: PathBuf,
    },
    Launching {
        tag: String,
        cached: bool,
    },
    Launched,
    Cancelled {
        tag: Option<String>,
        has_partial: bool,
    },
    Failed {
        title: String,
        detail: String,
        tag: Option<String>,
        failed_source: Option<ReleaseSource>,
        has_partial: bool,
    },
}

/// Parses and validates command-line arguments.
pub fn parse_cli_args(args: &[String]) -> Result<BootstrapConfig, String> {
    let mut config = BootstrapConfig::default();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--tag" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| "参数 --tag 缺少版本号（例如 v0.6.7）。".to_string())?;
            if stable_release_version(value).is_none() {
                return Err(format!(
                    "无效的版本标签：{value}（需要形如 v0.6.7 的稳定版标签）。"
                ));
            }
            config.target_tag = Some(value.clone());
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--tag=") {
            if stable_release_version(value).is_none() {
                return Err(format!(
                    "无效的版本标签：{value}（需要形如 v0.6.7 的稳定版标签）。"
                ));
            }
            config.target_tag = Some(value.to_string());
            index += 1;
        } else if arg == "--source" {
            let value = args.get(index + 1).ok_or_else(|| {
                "参数 --source 缺少来源（可选 smart、cnb 或 github）。".to_string()
            })?;
            config.route_mode = parse_source_mode(value)?;
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--source=") {
            config.route_mode = parse_source_mode(value)?;
            index += 1;
        } else if matches!(arg, "--update" | "--auto-update") {
            if !config.passthrough_args.iter().any(|item| item == arg) {
                config.passthrough_args.push(arg.to_string());
            }
            index += 1;
        } else {
            index += 1;
        }
    }
    Ok(config)
}

fn parse_source_mode(raw: &str) -> Result<ReleaseRouteMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "smart" | "auto" => Ok(ReleaseRouteMode::Smart),
        "cnb" => Ok(ReleaseRouteMode::Cnb),
        "github" => Ok(ReleaseRouteMode::Github),
        _ => Err(format!(
            "不支持的下载源：{raw}（可选 smart、cnb 或 github）。"
        )),
    }
}

/// Returns the shared Glide-Dock update cache directory (`%LOCALAPPDATA%\Glide-Dock\Updates`).
pub fn updates_directory() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(PathBuf::from(local).join("Glide-Dock").join("Updates"))
}

/// Fixed official release webpage used for browser fallback.
pub fn browser_release_url(mode: ReleaseRouteMode, tag: Option<&str>) -> String {
    let prefer_github = mode == ReleaseRouteMode::Github;
    let safe_tag = tag.filter(|value| stable_release_version(value).is_some());
    match (prefer_github, safe_tag) {
        (true, Some(t)) => {
            format!(
                "https://github.com/{}/releases/tag/{t}",
                APP_RELEASE_REPO.github
            )
        }
        (true, None) => format!("https://github.com/{}/releases", APP_RELEASE_REPO.github),
        (false, Some(t)) => {
            format!(
                "https://cnb.cool/{}/-/releases/tag/{t}",
                APP_RELEASE_REPO.cnb
            )
        }
        (false, None) => format!("https://cnb.cool/{}/-/releases", APP_RELEASE_REPO.cnb),
    }
}

/// Formats byte counts concisely for status labels.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.0} KiB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Parses a `vX.Y.Z` tag into a stable semantic version.
pub fn stable_release_version(tag: &str) -> Option<Version> {
    let version = Version::parse(tag.strip_prefix('v')?).ok()?;
    if !version.pre.is_empty() || !version.build.is_empty() || tag != format!("v{version}") {
        return None;
    }
    Some(version)
}

/// Parses a standard `<64-hex>  <filename>` SHA-256 checksum file.
pub fn parse_sha256(content: &[u8], expected_name: &str) -> Option<String> {
    let text = std::str::from_utf8(content).ok()?.trim();
    let mut fields = text.split_whitespace();
    let hash = fields.next()?;
    let file_name = fields.next()?.trim_start_matches('*');
    (hash.len() == 64
        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        && file_name.eq_ignore_ascii_case(expected_name))
    .then(|| hash.to_ascii_lowercase())
}

fn candidate_from_release(
    source: ReleaseSource,
    release: RemoteRelease,
) -> Option<ReleaseCandidate> {
    let version = stable_release_version(&release.tag_name)?;
    let exe_name = format!("Glide-Dock-{}-Setup.exe", release.tag_name);
    let sha_name = format!("{exe_name}.sha256");
    let exe_asset = release.find_asset(&exe_name)?;
    let installer_size = exe_asset.size;
    let installer_sha256 = exe_asset.sha256.clone();
    if !release.has_asset(&sha_name) {
        return None;
    }
    Some(ReleaseCandidate {
        source,
        version,
        tag: release.tag_name,
        installer_size,
        installer_sha256,
    })
}

fn select_candidate(
    source: ReleaseSource,
    releases: Vec<RemoteRelease>,
    target_tag: Option<&str>,
) -> Result<ReleaseCandidate, String> {
    if let Some(tag) = target_tag {
        return releases
            .into_iter()
            .filter(|release| release.tag_name == tag)
            .find_map(|release| candidate_from_release(source, release))
            .ok_or_else(|| format!("{} 上未找到版本 {tag} 的完整安装包", source.label()));
    }
    let mut candidates: Vec<ReleaseCandidate> = releases
        .into_iter()
        .filter_map(|release| candidate_from_release(source, release))
        .collect();
    candidates.sort_by(|left, right| right.version.cmp(&left.version));
    candidates
        .into_iter()
        .next()
        .ok_or_else(|| format!("{} 暂未发布可用的稳定版安装包", source.label()))
}

fn query_source(
    source: ReleaseSource,
    target_tag: Option<&str>,
) -> Result<ReleaseCandidate, String> {
    let releases = if target_tag.is_some() {
        fetch_release_list_for(source, APP_RELEASE_REPO, MAX_METADATA_BYTES)?
    } else {
        fetch_latest_releases_for(source, APP_RELEASE_REPO, MAX_METADATA_BYTES)?
    };
    select_candidate(source, releases, target_tag)
}

fn order_candidates(
    mode: ReleaseRouteMode,
    cnb: Option<ReleaseCandidate>,
    github: Option<ReleaseCandidate>,
) -> Vec<ReleaseCandidate> {
    let mut ordered = match mode {
        ReleaseRouteMode::Cnb => vec![cnb, github],
        ReleaseRouteMode::Github => vec![github, cnb],
        ReleaseRouteMode::Smart => match (&cnb, &github) {
            (Some(c), Some(g)) if g.version > c.version => vec![github, cnb],
            _ => vec![cnb, github],
        },
    }
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    // Cross-origin resume must only mix mirrors pointing to the exact same release tag.
    if let Some(primary_tag) = ordered.first().map(|item| item.tag.clone()) {
        ordered.retain(|item| item.tag == primary_tag);
    }
    ordered
}

fn discover_candidates(
    mode: ReleaseRouteMode,
    target_tag: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Vec<ReleaseCandidate>, (Option<ReleaseSource>, String)> {
    match mode {
        ReleaseRouteMode::Cnb => {
            if let Ok(primary) = query_source(ReleaseSource::Cnb, target_tag) {
                if cancel.load(Ordering::Relaxed) {
                    return Err((Some(ReleaseSource::Cnb), "已取消检查".into()));
                }
                let fallback = query_source(ReleaseSource::Github, Some(&primary.tag)).ok();
                return Ok(order_candidates(mode, Some(primary), fallback));
            }
            if cancel.load(Ordering::Relaxed) {
                return Err((Some(ReleaseSource::Cnb), "已取消检查".into()));
            }
            match query_source(ReleaseSource::Github, target_tag) {
                Ok(fallback) => Ok(vec![fallback]),
                Err(gh_err) => Err((
                    Some(ReleaseSource::Cnb),
                    format!("CNB 与 GitHub 均无法获取版本信息（{gh_err}）"),
                )),
            }
        }
        ReleaseRouteMode::Github => {
            if let Ok(primary) = query_source(ReleaseSource::Github, target_tag) {
                if cancel.load(Ordering::Relaxed) {
                    return Err((Some(ReleaseSource::Github), "已取消检查".into()));
                }
                let fallback = query_source(ReleaseSource::Cnb, Some(&primary.tag)).ok();
                return Ok(order_candidates(mode, fallback, Some(primary)));
            }
            if cancel.load(Ordering::Relaxed) {
                return Err((Some(ReleaseSource::Github), "已取消检查".into()));
            }
            match query_source(ReleaseSource::Cnb, target_tag) {
                Ok(fallback) => Ok(vec![fallback]),
                Err(cnb_err) => Err((
                    Some(ReleaseSource::Github),
                    format!("GitHub 与 CNB 均无法获取版本信息（{cnb_err}）"),
                )),
            }
        }
        ReleaseRouteMode::Smart => {
            let tag_cnb = target_tag.map(str::to_string);
            let tag_gh = target_tag.map(str::to_string);
            let (tx, rx) = mpsc::channel();
            let tx_cnb = tx.clone();
            thread::spawn(move || {
                let _ = tx_cnb.send((
                    ReleaseSource::Cnb,
                    query_source(ReleaseSource::Cnb, tag_cnb.as_deref()),
                ));
            });
            thread::spawn(move || {
                let _ = tx.send((
                    ReleaseSource::Github,
                    query_source(ReleaseSource::Github, tag_gh.as_deref()),
                ));
            });

            let mut cnb = None;
            let mut github = None;
            let mut errors = Vec::new();
            let Ok((first_source, first_res)) = rx.recv() else {
                return Err((None, "无法连接任何发布源".into()));
            };
            match (first_source, first_res) {
                (ReleaseSource::Cnb, Ok(item)) => {
                    cnb = Some(item);
                    if let Ok((ReleaseSource::Github, Ok(other))) =
                        rx.recv_timeout(CNB_PRIORITY_GRACE)
                    {
                        github = Some(other);
                    }
                }
                (ReleaseSource::Github, Ok(item)) => {
                    github = Some(item);
                    if let Ok((ReleaseSource::Cnb, Ok(other))) = rx.recv_timeout(CNB_PRIORITY_GRACE)
                    {
                        cnb = Some(other);
                    }
                }
                (source, Err(error)) => {
                    errors.push(format!("{}：{error}", source.label()));
                    if let Ok((second_source, second_res)) = rx.recv() {
                        match (second_source, second_res) {
                            (ReleaseSource::Cnb, Ok(item)) => cnb = Some(item),
                            (ReleaseSource::Github, Ok(item)) => github = Some(item),
                            (src, Err(err)) => errors.push(format!("{}：{err}", src.label())),
                        }
                    }
                }
            }
            let ordered = order_candidates(mode, cnb, github);
            if ordered.is_empty() {
                Err((
                    None,
                    if errors.is_empty() {
                        "未找到可用的 Glide-Dock 安装包".into()
                    } else {
                        errors.join("；")
                    },
                ))
            } else {
                Ok(ordered)
            }
        }
    }
}

fn fetch_verified_checksum(
    candidates: &[ReleaseCandidate],
    installer_name: &str,
    checksum_name: &str,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, String), (Option<ReleaseSource>, String)> {
    let mut failures = Vec::new();
    for candidate in candidates {
        if cancel.load(Ordering::Relaxed) {
            return Err((Some(candidate.source), "已取消检查".into()));
        }
        let url = candidate.source.asset_url(&candidate.tag, checksum_name);
        if url.is_empty() {
            failures.push(format!("{}：校验文件地址无效", candidate.source.label()));
            continue;
        }
        match http_get(&url, MAX_CHECKSUM_BYTES) {
            Ok(bytes) => match parse_sha256(&bytes, installer_name) {
                Some(expected) => {
                    if let Some(api_hash) = candidate.installer_sha256.as_deref()
                        && !sha256_matches(&expected, api_hash)
                    {
                        failures.push(format!(
                            "{}：校验文件与 Release 摘要不一致",
                            candidate.source.label()
                        ));
                        continue;
                    }
                    return Ok((bytes, expected));
                }
                None => failures.push(format!(
                    "{}：SHA-256 文件格式无效",
                    candidate.source.label()
                )),
            },
            Err(error) => failures.push(format!("{}：{error}", candidate.source.label())),
        }
    }
    Err((
        candidates.first().map(|c| c.source),
        if failures.is_empty() {
            "无法获取安装包校验文件".into()
        } else {
            failures.join("；")
        },
    ))
}

fn partial_exists(partial_path: &Path) -> bool {
    fs::metadata(partial_path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn cache_matches_checksum(path: &Path, expected_sha256: &str) -> bool {
    path.is_file()
        && file_sha256_hex(path).is_ok_and(|actual| sha256_matches(&actual, expected_sha256))
}

fn promote_verified_file(partial: &Path, final_path: &Path) -> io::Result<()> {
    if fs::rename(partial, final_path).is_ok() {
        return Ok(());
    }
    let _ = fs::remove_file(final_path);
    fs::rename(partial, final_path)
}

fn launch_and_wait_idle(path: &Path, args: &[String]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "安装包路径无效。".to_string())?;
    let mut child: Child = Command::new(path)
        .current_dir(parent)
        .args(args)
        .spawn()
        .map_err(|error| format!("无法启动安装向导：{error}"))?;

    unsafe {
        let _ = WaitForInputIdle(HANDLE(child.as_raw_handle()), LAUNCH_IDLE_TIMEOUT_MS);
    }

    if let Ok(Some(status)) = child.try_wait()
        && !status.success()
    {
        return Err(format!("安装向导异常退出（退出码：{}）。", status));
    }
    Ok(())
}

/// Phase 1: Fetches release metadata and `.sha256`, checks local cache & resume state,
/// and stops for user confirmation without downloading the installer executable.
pub fn prepare_release(
    config: &BootstrapConfig,
    mode: ReleaseRouteMode,
    cancel: &AtomicBool,
    mut emit: impl FnMut(WorkerEvent),
) {
    emit(WorkerEvent::Checking { mode });

    let candidates = match discover_candidates(mode, config.target_tag.as_deref(), cancel) {
        Ok(items) => items,
        Err((source, detail)) => {
            if cancel.load(Ordering::Relaxed) {
                emit(WorkerEvent::Cancelled {
                    tag: config.target_tag.clone(),
                    has_partial: false,
                });
            } else {
                emit(WorkerEvent::Failed {
                    title: "无法获取版本信息".into(),
                    detail,
                    tag: config.target_tag.clone(),
                    failed_source: source,
                    has_partial: false,
                });
            }
            return;
        }
    };

    if cancel.load(Ordering::Relaxed) {
        emit(WorkerEvent::Cancelled {
            tag: candidates.first().map(|c| c.tag.clone()),
            has_partial: false,
        });
        return;
    }

    let primary = &candidates[0];
    let tag = primary.tag.clone();
    let primary_source = primary.source;
    let installer_name = format!("Glide-Dock-{tag}-Setup.exe");
    let checksum_name = format!("{installer_name}.sha256");

    let Some(directory) = updates_directory() else {
        emit(WorkerEvent::Failed {
            title: "缓存目录不可用".into(),
            detail: "未找到 LOCALAPPDATA 环境变量，无法保存安装包。".into(),
            tag: Some(tag),
            failed_source: None,
            has_partial: false,
        });
        return;
    };

    let final_path = directory.join(&installer_name);
    let partial_path = directory.join(format!("{installer_name}.download"));
    let checksum_path = directory.join(&checksum_name);

    let (checksum_bytes, expected_sha256) =
        match fetch_verified_checksum(&candidates, &installer_name, &checksum_name, cancel) {
            Ok(result) => result,
            Err((source, detail)) => {
                if cancel.load(Ordering::Relaxed) {
                    emit(WorkerEvent::Cancelled {
                        tag: Some(tag),
                        has_partial: partial_exists(&partial_path),
                    });
                } else {
                    emit(WorkerEvent::Failed {
                        title: "校验信息获取失败".into(),
                        detail,
                        tag: Some(tag),
                        failed_source: source,
                        has_partial: partial_exists(&partial_path),
                    });
                }
                return;
            }
        };

    if cancel.load(Ordering::Relaxed) {
        emit(WorkerEvent::Cancelled {
            tag: Some(tag),
            has_partial: partial_exists(&partial_path),
        });
        return;
    }

    let cached = cache_matches_checksum(&final_path, &expected_sha256);
    let has_partial = !cached && partial_exists(&partial_path);
    let installer_size = candidates
        .iter()
        .find_map(|c| (c.installer_size > 0).then_some(c.installer_size))
        .unwrap_or(0);

    emit(WorkerEvent::Prepared(Box::new(PreparedRelease {
        candidates,
        tag,
        primary_source,
        installer_size,
        expected_sha256,
        checksum_bytes,
        final_path,
        partial_path,
        checksum_path,
        cached,
        has_partial,
    })));
}

/// Phase 2: Downloads and verifies the confirmed installer without auto-launching it.
pub fn download_prepared(
    prepared: &PreparedRelease,
    cancel: &AtomicBool,
    mut emit: impl FnMut(WorkerEvent),
) {
    let tag = prepared.tag.clone();
    if let Some(parent) = prepared.final_path.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        emit(WorkerEvent::Failed {
            title: "无法创建下载目录".into(),
            detail: format!("{error}"),
            tag: Some(tag),
            failed_source: None,
            has_partial: partial_exists(&prepared.partial_path),
        });
        return;
    }

    let installer_name = format!("Glide-Dock-{tag}-Setup.exe");
    let urls: Vec<(ReleaseSource, String)> = prepared
        .candidates
        .iter()
        .filter_map(|candidate| {
            let url = candidate.source.asset_url(&candidate.tag, &installer_name);
            (!url.is_empty()).then_some((candidate.source, url))
        })
        .collect();

    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut last_source = None;
    let outcome = http_download_resumable(
        &ResumableDownloadRequest {
            urls: &urls,
            dest: &prepared.partial_path,
            maximum_bytes: MAX_INSTALLER_BYTES,
            expected_bytes: prepared.installer_size,
            expected_sha256: &prepared.expected_sha256,
            cancel: Some(cancel),
        },
        |progress: DownloadProgress| {
            let total = if progress.total > 0 {
                progress.total
            } else {
                prepared.installer_size
            };
            let now = Instant::now();
            let done = total > 0 && progress.received >= total;
            if done
                || last_source != Some(progress.source)
                || now.duration_since(last_emit) >= Duration::from_millis(60)
            {
                last_emit = now;
                last_source = Some(progress.source);
                emit(WorkerEvent::Downloading {
                    tag: tag.clone(),
                    source: progress.source,
                    received: progress.received,
                    total,
                    bytes_per_sec: progress.bytes_per_sec,
                    resumed: progress.resumed,
                });
            }
        },
    );

    match outcome {
        Ok(done) => {
            emit(WorkerEvent::Verifying { tag: tag.clone() });
            if !sha256_matches(&done.sha256, &prepared.expected_sha256) {
                emit(WorkerEvent::Failed {
                    title: "安装包校验失败".into(),
                    detail: "下载文件的 SHA-256 与官方发布记录不一致，请重试。".into(),
                    tag: Some(tag),
                    failed_source: Some(done.source),
                    has_partial: false,
                });
                return;
            }
            if let Err(error) = promote_verified_file(&prepared.partial_path, &prepared.final_path)
            {
                emit(WorkerEvent::Failed {
                    title: "保存安装包失败".into(),
                    detail: format!("无法写入 {}：{error}", prepared.final_path.display()),
                    tag: Some(tag),
                    failed_source: Some(done.source),
                    has_partial: partial_exists(&prepared.partial_path),
                });
                return;
            }
            let _ = fs::write(&prepared.checksum_path, &prepared.checksum_bytes);
            emit(WorkerEvent::Downloaded {
                tag,
                path: prepared.final_path.clone(),
            });
        }
        Err(DownloadError::Cancelled) => {
            emit(WorkerEvent::Cancelled {
                tag: Some(tag),
                has_partial: partial_exists(&prepared.partial_path),
            });
        }
        Err(err) => {
            emit(WorkerEvent::Failed {
                title: "下载安装包失败".into(),
                detail: err.into_message(),
                tag: Some(tag),
                failed_source: last_source.or(Some(prepared.primary_source)),
                has_partial: partial_exists(&prepared.partial_path),
            });
        }
    }
}

/// Phase 3: Re-verifies and launches a verified installer executable.
pub fn launch_verified_cache(
    tag: String,
    path: &Path,
    expected_sha256: &str,
    passthrough_args: &[String],
    cached: bool,
    mut emit: impl FnMut(WorkerEvent),
) {
    if !cache_matches_checksum(path, expected_sha256) {
        emit(WorkerEvent::Failed {
            title: "缓存文件校验未通过".into(),
            detail: "本地安装包已变动或损坏，请重新下载。".into(),
            tag: Some(tag),
            failed_source: None,
            has_partial: false,
        });
        return;
    }
    emit(WorkerEvent::Launching {
        tag: tag.clone(),
        cached,
    });
    match launch_and_wait_idle(path, passthrough_args) {
        Ok(()) => emit(WorkerEvent::Launched),
        Err(detail) => emit(WorkerEvent::Failed {
            title: "启动安装向导失败".into(),
            detail,
            tag: Some(tag),
            failed_source: None,
            has_partial: false,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_platform_windows::http::sha256_hex;
    use dock_platform_windows::release::RemoteReleaseAsset;

    fn sample_release(tag: &str, with_sha: bool) -> RemoteRelease {
        let exe = format!("Glide-Dock-{tag}-Setup.exe");
        let mut assets = vec![RemoteReleaseAsset {
            name: exe.clone(),
            size: 23_000_000,
            sha256: Some("a".repeat(64)),
        }];
        if with_sha {
            assets.push(RemoteReleaseAsset {
                name: format!("{exe}.sha256"),
                size: 96,
                sha256: None,
            });
        }
        RemoteRelease {
            tag_name: tag.into(),
            body: String::new(),
            assets,
        }
    }

    #[test]
    fn parse_cli_args_validates_tags_sources_and_passthrough_flags() {
        let parsed = parse_cli_args(&[
            "--tag".into(),
            "v0.6.7".into(),
            "--source=github".into(),
            "--auto-update".into(),
            "--ignored-flag".into(),
        ])
        .unwrap();
        assert_eq!(parsed.target_tag.as_deref(), Some("v0.6.7"));
        assert_eq!(parsed.route_mode, ReleaseRouteMode::Github);
        assert_eq!(parsed.passthrough_args, vec!["--auto-update"]);

        assert!(parse_cli_args(&["--tag".into(), "v0.6.7-rc.1".into()]).is_err());
        assert!(parse_cli_args(&["--tag=../evil".into()]).is_err());
        assert!(parse_cli_args(&["--source".into(), "unknown".into()]).is_err());
        assert!(parse_cli_args(&["--tag".into()]).is_err());
    }

    #[test]
    fn parse_sha256_requires_matching_filename_and_valid_digest() {
        let hash = "Ab".repeat(32);
        let line = format!("{hash}  *Glide-Dock-v0.6.7-Setup.exe\n");
        assert_eq!(
            parse_sha256(line.as_bytes(), "Glide-Dock-v0.6.7-Setup.exe"),
            Some("ab".repeat(32))
        );
        assert_eq!(
            parse_sha256(line.as_bytes(), "Glide-Dock-v0.6.8-Setup.exe"),
            None
        );
        assert_eq!(
            parse_sha256(
                b"not-a-hash  Glide-Dock-v0.6.7-Setup.exe",
                "Glide-Dock-v0.6.7-Setup.exe"
            ),
            None
        );
    }

    #[test]
    fn select_candidate_filters_prereleases_and_missing_checksums() {
        let releases = vec![
            sample_release("v0.7.0-beta.1", true),
            sample_release("v0.6.8", false),
            sample_release("v0.6.7", true),
            sample_release("v0.6.6", true),
        ];
        let picked = select_candidate(ReleaseSource::Cnb, releases.clone(), None).unwrap();
        assert_eq!(picked.tag, "v0.6.7");

        let pinned = select_candidate(ReleaseSource::Github, releases, Some("v0.6.6")).unwrap();
        assert_eq!(pinned.tag, "v0.6.6");
    }

    #[test]
    fn order_candidates_enforces_same_tag_and_source_preference() {
        let cnb_old =
            candidate_from_release(ReleaseSource::Cnb, sample_release("v0.6.6", true)).unwrap();
        let gh_new =
            candidate_from_release(ReleaseSource::Github, sample_release("v0.6.7", true)).unwrap();
        let ordered = order_candidates(ReleaseRouteMode::Smart, Some(cnb_old), Some(gh_new));
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].source, ReleaseSource::Github);
        assert_eq!(ordered[0].tag, "v0.6.7");

        let cnb =
            candidate_from_release(ReleaseSource::Cnb, sample_release("v0.6.7", true)).unwrap();
        let gh =
            candidate_from_release(ReleaseSource::Github, sample_release("v0.6.7", true)).unwrap();
        let gh_first = order_candidates(ReleaseRouteMode::Github, Some(cnb), Some(gh));
        assert_eq!(gh_first.len(), 2);
        assert_eq!(gh_first[0].source, ReleaseSource::Github);
        assert_eq!(gh_first[1].source, ReleaseSource::Cnb);
    }

    #[test]
    fn browser_release_url_sanitizes_tag() {
        assert_eq!(
            browser_release_url(ReleaseRouteMode::Smart, Some("v0.6.7")),
            "https://cnb.cool/won114514/Glide-Dock/-/releases/tag/v0.6.7"
        );
        assert_eq!(
            browser_release_url(ReleaseRouteMode::Github, Some("v0.6.7")),
            "https://github.com/won114514/Glide-Dock/releases/tag/v0.6.7"
        );
        assert_eq!(
            browser_release_url(ReleaseRouteMode::Github, Some("../evil")),
            "https://github.com/won114514/Glide-Dock/releases"
        );
    }

    #[test]
    fn cache_matches_checksum_detects_valid_and_corrupt_files() {
        let dir =
            std::env::temp_dir().join(format!("glide-bootstrap-cache-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Glide-Dock-v0.6.7-Setup.exe");
        let content = b"MZ-sample-installer-bytes";
        fs::write(&file, content).unwrap();
        let expected = sha256_hex(content);

        assert!(cache_matches_checksum(&file, &expected));
        assert!(!cache_matches_checksum(&file, &"0".repeat(64)));
        assert!(!cache_matches_checksum(&dir.join("missing.exe"), &expected));

        let _ = fs::remove_dir_all(&dir);
    }
}
