//! Release candidate discovery, route ranking, and resumable verified installer downloads.

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dock_core::{LockRecover, ReleaseRouteMode, format_byte_size};
use dock_platform_windows::http::{
    DownloadError, ResumableDownloadRequest, http_download_resumable, http_get, sha256_matches,
};
#[cfg(test)]
use dock_platform_windows::release::parse_releases;
use dock_platform_windows::release::{
    APP_RELEASE_REPO, ReleaseSource, RemoteRelease, fetch_latest_releases_for,
};
use semver::Version;

use super::notify_owner;
use super::storage::{UpdateSnapshot, updates_directory};

const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 1024;
const MAX_INSTALLER_BYTES: usize = 128 * 1024 * 1024;

pub(super) type ReleaseResult = Result<Option<ReleaseCandidate>, (ReleaseSource, String)>;

#[derive(Debug, Clone)]
pub(super) struct ReleaseCandidate {
    pub source: ReleaseSource,
    pub version: Version,
    pub tag: String,
    pub notes: String,
    pub elapsed: Duration,
    pub installer_size: u64,
    pub installer_sha256: Option<String>,
}

pub(super) fn available_candidates(
    cnb: ReleaseResult,
    github: ReleaseResult,
) -> Vec<ReleaseCandidate> {
    [cnb.ok().flatten(), github.ok().flatten()]
        .into_iter()
        .flatten()
        .collect()
}

pub(super) fn candidates_for_latest(
    mut candidates: Vec<ReleaseCandidate>,
    current: &Version,
) -> Vec<ReleaseCandidate> {
    let Some(latest) = candidates
        .iter()
        .map(|candidate| candidate.version.clone())
        .max()
    else {
        return Vec::new();
    };
    if latest <= *current {
        return Vec::new();
    }
    candidates.retain(|candidate| candidate.version == latest);
    candidates.sort_by_key(|candidate| candidate.elapsed);
    candidates
}

pub(super) fn add_origin_fallback(
    candidates: &mut Vec<ReleaseCandidate>,
    version: Version,
    tag: &str,
) {
    let Some(preferred) = candidates.first().cloned() else {
        return;
    };
    let alternate = preferred.source.other();
    if !candidates
        .iter()
        .any(|candidate| candidate.source == alternate)
    {
        candidates.push(ReleaseCandidate {
            source: alternate,
            version,
            tag: tag.to_owned(),
            notes: String::new(),
            elapsed: Duration::MAX,
            installer_size: preferred.installer_size,
            installer_sha256: preferred.installer_sha256,
        });
    }
}

pub(super) enum UpdateDownloadError {
    Cancelled,
    Failed(Vec<String>),
}

pub(super) fn candidates_from_snapshot_metadata(
    version: Version,
    tag: &str,
    installer_size: u64,
    route_mode: ReleaseRouteMode,
) -> Vec<ReleaseCandidate> {
    let mut candidates = vec![
        ReleaseCandidate {
            source: ReleaseSource::Cnb,
            version: version.clone(),
            tag: tag.to_owned(),
            notes: String::new(),
            elapsed: Duration::MAX,
            installer_size,
            installer_sha256: None,
        },
        ReleaseCandidate {
            source: ReleaseSource::Github,
            version,
            tag: tag.to_owned(),
            notes: String::new(),
            elapsed: Duration::MAX,
            installer_size,
            installer_sha256: None,
        },
    ];
    order_candidates_by_route(&mut candidates, route_mode);
    candidates
}

pub(super) fn order_candidates_by_route(
    candidates: &mut [ReleaseCandidate],
    route_mode: ReleaseRouteMode,
) {
    candidates.sort_by_key(|candidate| match route_mode {
        ReleaseRouteMode::Cnb => (
            u8::from(candidate.source != ReleaseSource::Cnb),
            candidate.elapsed,
        ),
        ReleaseRouteMode::Github => (
            u8::from(candidate.source != ReleaseSource::Github),
            candidate.elapsed,
        ),
        ReleaseRouteMode::Smart => {
            // Smart route: give domestic CNB mirror a 350ms latency advantage because
            // CNB object CDN (`asset.cnb.cool`) has much higher domestic throughput
            // than `objects.githubusercontent.com`, while still picking GitHub if CNB
            // is unreachable or significantly slower.
            let adjusted = match candidate.source {
                ReleaseSource::Cnb => candidate.elapsed.saturating_sub(Duration::from_millis(350)),
                ReleaseSource::Github => candidate.elapsed,
            };
            (u8::from(candidate.elapsed == Duration::MAX), adjusted)
        }
    });
}

#[cfg(test)]
pub(super) fn download_with_fallback(
    candidates: &[ReleaseCandidate],
    mut download: impl FnMut(&ReleaseCandidate) -> Result<String, String>,
) -> Result<(&ReleaseCandidate, String), Vec<String>> {
    let mut failures = Vec::new();
    for candidate in candidates {
        match download(candidate) {
            Ok(hash) => return Ok((candidate, hash)),
            Err(error) => failures.push(format!("{}：{error}", candidate.source.label())),
        }
    }
    Err(failures)
}

pub(super) fn check_latest_releases() -> (ReleaseResult, ReleaseResult) {
    thread::scope(|scope| {
        let cnb = scope.spawn(|| query_latest_release(ReleaseSource::Cnb));
        let github = scope.spawn(|| query_latest_release(ReleaseSource::Github));
        let cnb = cnb
            .join()
            .unwrap_or_else(|_| Err((ReleaseSource::Cnb, "检查线程异常退出".into())));
        let github = github
            .join()
            .unwrap_or_else(|_| Err((ReleaseSource::Github, "检查线程异常退出".into())));
        (cnb, github)
    })
}

fn query_latest_release(source: ReleaseSource) -> ReleaseResult {
    let started = Instant::now();
    let releases = fetch_latest_releases_for(source, APP_RELEASE_REPO, MAX_METADATA_BYTES)
        .map_err(|error| (source, error))?;
    select_latest_candidate_from_releases(source, releases, started.elapsed())
        .map_err(|error| (source, error))
}

#[cfg(test)]
pub(super) fn parse_latest_candidates(
    source: ReleaseSource,
    bytes: &[u8],
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    let releases = parse_releases(source, bytes)?;
    if releases.len() == 1 && bytes.first() == Some(&b'{') && !is_list_wrapper(bytes) {
        return candidate_from_release(source, releases.into_iter().next().unwrap(), elapsed);
    }
    select_latest_candidate_from_releases(source, releases, elapsed)
}

fn select_latest_candidate_from_releases(
    source: ReleaseSource,
    releases: Vec<RemoteRelease>,
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    let mut candidates = releases
        .into_iter()
        .filter_map(|release| {
            candidate_from_release(source, release, elapsed)
                .ok()
                .flatten()
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| right.version.cmp(&left.version));
    Ok(candidates.into_iter().next())
}

#[cfg(test)]
fn is_list_wrapper(bytes: &[u8]) -> bool {
    bytes.windows(10).any(|w| w == b"\"releases\"")
}

#[cfg(test)]
pub(super) fn parse_candidate(
    source: ReleaseSource,
    bytes: &[u8],
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    let releases = parse_releases(source, bytes)?;
    let Some(release) = releases.into_iter().next() else {
        return Ok(None);
    };
    candidate_from_release(source, release, elapsed)
}

fn candidate_from_release(
    source: ReleaseSource,
    release: RemoteRelease,
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    let Some(version) = stable_release_version(&release.tag_name) else {
        return Ok(None);
    };
    let expected_exe = format!("Glide-Dock-{}-Setup.exe", release.tag_name);
    let expected_checksum = format!("{expected_exe}.sha256");
    let Some(exe_asset) = release.find_asset(&expected_exe).cloned() else {
        return Err("发布版缺少预期的安装包或 SHA-256 文件".into());
    };
    if !release.has_asset(&expected_checksum) {
        return Err("发布版缺少预期的安装包或 SHA-256 文件".into());
    }
    Ok(Some(ReleaseCandidate {
        source,
        version,
        tag: release.tag_name,
        notes: release.body,
        elapsed,
        installer_size: exe_asset.size,
        installer_sha256: exe_asset.sha256,
    }))
}

pub(super) fn stable_release_version(tag: &str) -> Option<Version> {
    let version = Version::parse(tag.strip_prefix('v')?).ok()?;
    if !version.pre.is_empty() || !version.build.is_empty() || tag != format!("v{version}") {
        return None;
    }
    Some(version)
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

pub(super) fn download_verified_resumable<'a>(
    candidates: &'a [ReleaseCandidate],
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    owner: isize,
    cancel: Option<&AtomicBool>,
) -> Result<(&'a ReleaseCandidate, String), UpdateDownloadError> {
    if is_cancelled(cancel) {
        return Err(UpdateDownloadError::Cancelled);
    }
    let Some(primary) = candidates.first() else {
        return Err(UpdateDownloadError::Failed(vec!["没有可用的发布源".into()]));
    };
    let directory = match updates_directory() {
        Some(dir) => dir,
        None => {
            return Err(UpdateDownloadError::Failed(vec![
                "无法确定本机更新缓存目录".into(),
            ]));
        }
    };
    if let Err(error) = fs::create_dir_all(&directory) {
        return Err(UpdateDownloadError::Failed(vec![format!(
            "无法创建更新缓存目录：{error}"
        )]));
    }

    let installer_name = format!("Glide-Dock-{}-Setup.exe", primary.tag);
    let checksum_name = format!("{installer_name}.sha256");
    let installer_path = directory.join(&installer_name);
    let partial_path = directory.join(format!("{installer_name}.download"));
    let checksum_path = directory.join(&checksum_name);

    let mut checksum_failures = Vec::new();
    let mut fetched_checksum: Option<(Vec<u8>, String)> = None;
    for candidate in candidates {
        if is_cancelled(cancel) {
            return Err(UpdateDownloadError::Cancelled);
        }
        match http_get(
            &candidate.source.asset_url(&candidate.tag, &checksum_name),
            MAX_CHECKSUM_BYTES,
        ) {
            Ok(bytes) => match parse_sha256(&bytes, &installer_name) {
                Some(expected) => {
                    if let Some(api_hash) = candidate.installer_sha256.as_deref()
                        && !sha256_matches(&expected, api_hash)
                    {
                        checksum_failures.push(format!(
                            "{}：.sha256 与 API 记录不一致",
                            candidate.source.label()
                        ));
                        continue;
                    }
                    fetched_checksum = Some((bytes, expected));
                    break;
                }
                None => checksum_failures.push(format!(
                    "{}：SHA-256 文件格式错误或文件名不匹配",
                    candidate.source.label()
                )),
            },
            Err(error) => checksum_failures.push(format!("{}：{error}", candidate.source.label())),
        }
    }

    let Some((checksum_bytes, expected_sha256)) = fetched_checksum else {
        return Err(UpdateDownloadError::Failed(checksum_failures));
    };

    let expected_bytes = candidates
        .iter()
        .find_map(|c| (c.installer_size > 0).then_some(c.installer_size))
        .unwrap_or(0);

    let urls: Vec<(ReleaseSource, String)> = candidates
        .iter()
        .map(|candidate| {
            (
                candidate.source,
                candidate.source.asset_url(&candidate.tag, &installer_name),
            )
        })
        .collect();

    let mut last_progress = -1i32;
    let mut last_source = None;
    let outcome = http_download_resumable(
        &ResumableDownloadRequest {
            urls: &urls,
            dest: &partial_path,
            maximum_bytes: MAX_INSTALLER_BYTES,
            expected_bytes,
            expected_sha256: &expected_sha256,
            cancel,
        },
        |progress| {
            let total = if progress.total > 0 {
                progress.total
            } else {
                expected_bytes
            };
            let pct = progress
                .received
                .saturating_mul(100)
                .checked_div(total)
                .map_or(0, |percent| percent.min(99) as i32);
            if pct != last_progress || last_source != Some(progress.source) {
                last_progress = pct;
                last_source = Some(progress.source);
                let speed_text = if progress.bytes_per_sec > 0 {
                    format!(" · {}/s", format_byte_size(progress.bytes_per_sec))
                } else {
                    String::new()
                };
                let resume_note = if progress.resumed {
                    "（断点续传）"
                } else {
                    ""
                };
                let mut state = snapshot.lock_recover();
                state.progress = pct;
                state.status = format!(
                    "正在从 {} 下载{} v{}（{pct}%{speed_text}）…",
                    progress.source.label(),
                    resume_note,
                    primary.version
                );
                let msg = format!("正在下载（{pct}%{speed_text}）");
                match progress.source {
                    ReleaseSource::Cnb => state.cnb_status = format!("CNB：{msg}"),
                    ReleaseSource::Github => state.github_status = format!("GitHub：{msg}"),
                }
                drop(state);
                notify_owner(owner);
            }
        },
    )
    .map_err(|error| match error {
        DownloadError::Cancelled => UpdateDownloadError::Cancelled,
        DownloadError::Failed(message) => UpdateDownloadError::Failed(vec![message]),
    })?;

    if is_cancelled(cancel) {
        return Err(UpdateDownloadError::Cancelled);
    }

    if let Err(error) = fs::rename(&partial_path, &installer_path).or_else(|_| {
        let _ = fs::remove_file(&installer_path);
        fs::rename(&partial_path, &installer_path)
    }) {
        return Err(UpdateDownloadError::Failed(vec![format!(
            "无法完成更新文件保存：{error}"
        )]));
    }
    if let Err(error) = fs::write(&checksum_path, checksum_bytes) {
        return Err(UpdateDownloadError::Failed(vec![format!(
            "无法保存校验记录：{error}"
        )]));
    }

    let winner = candidates
        .iter()
        .find(|candidate| candidate.source == outcome.source)
        .unwrap_or(primary);
    Ok((winner, outcome.sha256))
}

pub(super) fn parse_sha256(content: &[u8], expected_name: &str) -> Option<String> {
    let text = std::str::from_utf8(content).ok()?.trim();
    let mut fields = text.split_whitespace();
    let hash = fields.next()?;
    let file_name = fields.next()?.trim_start_matches('*');
    (hash.len() == 64
        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        && file_name.eq_ignore_ascii_case(expected_name))
    .then(|| hash.to_ascii_lowercase())
}

pub(super) fn clean_release_notes(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let without_heading = trimmed.trim_start_matches('#').trim();
        let cleaned = without_heading.replace("**", "").replace('`', "");
        if cleaned.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(format!("【{cleaned}】"));
        } else if let Some(bullet) = cleaned.strip_prefix("- ") {
            lines.push(format!("• {}", bullet.trim()));
        } else {
            lines.push(cleaned);
        }
    }
    lines.join("\n")
}
