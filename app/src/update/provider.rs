//! Release candidate discovery, route ranking, and verified streaming installer downloads.

use std::fs;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dock_core::{LockRecover, ReleaseRouteMode};
use dock_platform_windows::http::{http_download_to_file_with_progress, http_get, sha256_matches};
use dock_platform_windows::release::{ReleaseSource, RemoteRelease, parse_releases};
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
    let Some(preferred) = candidates.first() else {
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
        });
    }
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
    let bytes =
        http_get(&source.latest_url(), MAX_METADATA_BYTES).map_err(|error| (source, error))?;
    parse_latest_candidates(source, &bytes, started.elapsed()).map_err(|error| (source, error))
}

pub(super) fn parse_latest_candidates(
    source: ReleaseSource,
    bytes: &[u8],
    elapsed: Duration,
) -> Result<Option<ReleaseCandidate>, String> {
    let releases = parse_releases(source, bytes)?;
    if releases.len() == 1
        && bytes.windows(5).all(|w| w != b"<html")
        && bytes.first() == Some(&b'{')
    {
        return match candidate_from_release(source, releases.into_iter().next().unwrap(), elapsed) {
            Ok(candidate) => Ok(candidate),
            Err(err) => {
                // Single JSON release object (e.g. GitHub `/releases/latest`) reports asset errors.
                if is_list_wrapper(bytes) {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        };
    }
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
    if !release.has_asset(&expected_exe) || !release.has_asset(&expected_checksum) {
        return Err("发布版缺少预期的安装包或 SHA-256 文件".into());
    }
    Ok(Some(ReleaseCandidate {
        source,
        version,
        tag: release.tag_name,
        notes: release.body,
        elapsed,
    }))
}

pub(super) fn stable_release_version(tag: &str) -> Option<Version> {
    let version = Version::parse(tag.strip_prefix('v')?).ok()?;
    if !version.pre.is_empty() || !version.build.is_empty() || tag != format!("v{version}") {
        return None;
    }
    Some(version)
}

pub(super) fn download_verified(
    candidate: &ReleaseCandidate,
    snapshot: &Arc<Mutex<UpdateSnapshot>>,
    owner: isize,
    last_progress: &mut i32,
) -> Result<String, String> {
    let directory = updates_directory().ok_or_else(|| "无法确定本机更新缓存目录".to_string())?;
    fs::create_dir_all(&directory).map_err(|error| format!("无法创建更新缓存目录：{error}"))?;
    let installer_name = format!("Glide-Dock-{}-Setup.exe", candidate.tag);
    let checksum_name = format!("{installer_name}.sha256");
    let installer_path = directory.join(&installer_name);
    let partial_path = directory.join(format!("{installer_name}.download"));
    let checksum_path = directory.join(&checksum_name);

    let checksum = http_get(
        &candidate.source.asset_url(&candidate.tag, &checksum_name),
        MAX_CHECKSUM_BYTES,
    )?;
    let expected = parse_sha256(&checksum, &installer_name)
        .ok_or_else(|| "发布源提供的 SHA-256 文件格式错误或文件名不匹配".to_string())?;
    let _ = fs::remove_file(&partial_path);
    let (_, actual) = http_download_to_file_with_progress(
        &candidate.source.asset_url(&candidate.tag, &installer_name),
        &partial_path,
        MAX_INSTALLER_BYTES,
        |received, total| {
            let progress = received
                .saturating_mul(100)
                .checked_div(total)
                .map_or(0, |percent| percent.min(99) as i32);
            if progress != *last_progress {
                *last_progress = progress;
                snapshot.lock_recover().progress = progress;
                notify_owner(owner);
            }
        },
    )?;
    if !sha256_matches(&actual, &expected) {
        let _ = fs::remove_file(&partial_path);
        return Err("安装包 SHA-256 校验失败".into());
    }

    fs::rename(&partial_path, &installer_path)
        .or_else(|_| {
            let _ = fs::remove_file(&installer_path);
            fs::rename(&partial_path, &installer_path)
        })
        .map_err(|error| format!("无法完成更新文件保存：{error}"))?;
    fs::write(&checksum_path, checksum).map_err(|error| format!("无法保存校验记录：{error}"))?;
    Ok(actual)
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
