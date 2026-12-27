//! Dual-source HTTPS fetching for official Glide-Dock announcements (`CNB` + `GitHub`).

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use dock_core::{
    ANNOUNCEMENT_SCHEMA_VERSION, AnnouncementFeed, MAX_ANNOUNCEMENTS_BYTES, ReleaseRouteMode,
    normalize_feed,
};

use crate::http::http_get;
use crate::release::{APP_RELEASE_REPO, ReleaseSource};

/// Repository branch hosting the canonical announcement JSON feed.
pub const ANNOUNCEMENTS_BRANCH: &str = "main";

/// Repository-relative path of the canonical announcement JSON feed.
pub const ANNOUNCEMENTS_PATH: &str = "announcements/announcements.json";

const CNB_PRIORITY_GRACE: Duration = Duration::from_millis(400);
const EXPLICIT_ROUTE_GRACE: Duration = Duration::from_millis(1500);

/// Parsed and normalized announcement feed bound to its winning mirror source.
#[derive(Debug, Clone)]
pub struct RemoteAnnouncementFeed {
    /// Mirror source that supplied the feed.
    pub source: ReleaseSource,
    /// Normalized feed document.
    pub feed: AnnouncementFeed,
    /// Round-trip duration observed when querying the winning source.
    pub elapsed: Duration,
}

/// Fetches the latest `announcements/announcements.json` from CNB and GitHub,
/// obeying `route_mode` preference with automatic failover.
pub fn fetch_remote_announcements(
    route_mode: ReleaseRouteMode,
) -> Result<RemoteAnnouncementFeed, String> {
    race_announcement_sources(
        route_mode,
        || fetch_from_source(ReleaseSource::Cnb),
        || fetch_from_source(ReleaseSource::Github),
    )
}

fn fetch_from_source(source: ReleaseSource) -> Result<RemoteAnnouncementFeed, String> {
    let url = source.raw_file_url_for(APP_RELEASE_REPO, ANNOUNCEMENTS_BRANCH, ANNOUNCEMENTS_PATH);
    if url.is_empty() {
        return Err(format!("{} 公告地址无效", source.label()));
    }
    let started = Instant::now();
    let bytes = http_get(&url, MAX_ANNOUNCEMENTS_BYTES)?;
    let feed = parse_announcement_feed(&bytes)?;
    Ok(RemoteAnnouncementFeed {
        source,
        feed,
        elapsed: started.elapsed(),
    })
}

/// Parses, validates schema version, and normalizes raw announcement feed bytes.
pub fn parse_announcement_feed(bytes: &[u8]) -> Result<AnnouncementFeed, String> {
    let mut feed: AnnouncementFeed =
        serde_json::from_slice(bytes).map_err(|error| format!("公告格式无效：{error}"))?;
    if feed.schema_version != ANNOUNCEMENT_SCHEMA_VERSION {
        return Err(format!("不支持的公告格式版本：{}", feed.schema_version));
    }
    normalize_feed(&mut feed);
    Ok(feed)
}

fn race_announcement_sources<F1, F2>(
    route_mode: ReleaseRouteMode,
    cnb_task: F1,
    github_task: F2,
) -> Result<RemoteAnnouncementFeed, String>
where
    F1: FnOnce() -> Result<RemoteAnnouncementFeed, String> + Send + 'static,
    F2: FnOnce() -> Result<RemoteAnnouncementFeed, String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let tx_cnb = tx.clone();
    thread::Builder::new()
        .name("glide-announce-cnb".into())
        .spawn(move || {
            let _ = tx_cnb.send((ReleaseSource::Cnb, cnb_task()));
        })
        .map_err(|error| format!("无法启动 CNB 公告拉取线程：{error}"))?;
    thread::Builder::new()
        .name("glide-announce-gh".into())
        .spawn(move || {
            let _ = tx.send((ReleaseSource::Github, github_task()));
        })
        .map_err(|error| format!("无法启动 GitHub 公告拉取线程：{error}"))?;

    let mut errors = Vec::new();
    let Ok((first_source, first_result)) = rx.recv() else {
        return Err("无法连接任何公告发布源".into());
    };

    match (first_source, first_result) {
        (ReleaseSource::Cnb, Ok(cnb_feed)) => {
            if route_mode == ReleaseRouteMode::Github
                && let Ok((ReleaseSource::Github, Ok(gh_feed))) =
                    rx.recv_timeout(EXPLICIT_ROUTE_GRACE)
            {
                Ok(gh_feed)
            } else {
                Ok(cnb_feed)
            }
        }
        (ReleaseSource::Github, Ok(gh_feed)) => {
            let grace = match route_mode {
                ReleaseRouteMode::Cnb => EXPLICIT_ROUTE_GRACE,
                ReleaseRouteMode::Smart => CNB_PRIORITY_GRACE,
                ReleaseRouteMode::Github => Duration::ZERO,
            };
            if !grace.is_zero()
                && let Ok((ReleaseSource::Cnb, Ok(cnb_feed))) = rx.recv_timeout(grace)
            {
                Ok(cnb_feed)
            } else {
                Ok(gh_feed)
            }
        }
        (source, Err(error)) => {
            errors.push(format!("{}：{error}", source.label()));
            match rx.recv() {
                Ok((_, Ok(feed))) => Ok(feed),
                Ok((other_source, Err(other_err))) => {
                    errors.push(format!("{}：{other_err}", other_source.label()));
                    Err(format!("无法获取官方公告（{}）", errors.join("；")))
                }
                Err(_) => Err(format!("无法获取官方公告（{}）", errors.join("；"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_feed(source: ReleaseSource) -> RemoteAnnouncementFeed {
        RemoteAnnouncementFeed {
            source,
            feed: AnnouncementFeed {
                schema_version: ANNOUNCEMENT_SCHEMA_VERSION,
                updated_at: "2026-12-27T08:00:00Z".into(),
                announcements: Vec::new(),
            },
            elapsed: Duration::from_millis(10),
        }
    }

    #[test]
    fn parses_valid_feed_and_rejects_wrong_schema_version() {
        let valid =
            br#"{"schema_version":1,"updated_at":"2026-12-27T08:00:00Z","announcements":[]}"#;
        let parsed = parse_announcement_feed(valid).unwrap();
        assert_eq!(parsed.schema_version, 1);

        let wrong =
            br#"{"schema_version":99,"updated_at":"2026-12-27T08:00:00Z","announcements":[]}"#;
        assert!(parse_announcement_feed(wrong).is_err());
    }

    #[test]
    fn smart_race_prefers_cnb_within_grace_and_falls_back_on_error() {
        let preferred = race_announcement_sources(
            ReleaseRouteMode::Smart,
            || {
                thread::sleep(Duration::from_millis(40));
                Ok(ok_feed(ReleaseSource::Cnb))
            },
            || Ok(ok_feed(ReleaseSource::Github)),
        )
        .unwrap();
        assert_eq!(preferred.source, ReleaseSource::Cnb);

        let fallback = race_announcement_sources(
            ReleaseRouteMode::Cnb,
            || Err("timeout".into()),
            || Ok(ok_feed(ReleaseSource::Github)),
        )
        .unwrap();
        assert_eq!(fallback.source, ReleaseSource::Github);

        let both_fail = race_announcement_sources(
            ReleaseRouteMode::Smart,
            || Err("cnb down".into()),
            || Err("gh down".into()),
        );
        assert!(both_fail.is_err());
    }

    #[test]
    fn explicit_github_route_waits_for_github_when_available() {
        let chosen = race_announcement_sources(
            ReleaseRouteMode::Github,
            || Ok(ok_feed(ReleaseSource::Cnb)),
            || {
                thread::sleep(Duration::from_millis(40));
                Ok(ok_feed(ReleaseSource::Github))
            },
        )
        .unwrap();
        assert_eq!(chosen.source, ReleaseSource::Github);
    }
}
