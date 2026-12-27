//! Pure domain model, validation, targeting, and formatting for Glide-Dock announcements.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Supported schema version for `announcements/announcements.json`.
pub const ANNOUNCEMENT_SCHEMA_VERSION: u32 = 1;

/// Hard upper bound on announcement entries retained after normalization.
pub const MAX_ANNOUNCEMENTS: usize = 100;

/// Hard upper bound on raw announcement feed payload size (256 KiB).
pub const MAX_ANNOUNCEMENTS_BYTES: usize = 256 * 1024;

const MAX_TITLE_CHARS: usize = 120;
const MAX_SUMMARY_CHARS: usize = 240;
const MAX_BODY_CHARS: usize = 8_000;
const MAX_ACTION_LABEL_CHARS: usize = 40;
const STORE_PDP_URL: &str = "ms-windows-store://pdp/?PFN=won114514.Glide-Dock_myk48m89yn5ta";

/// Top-level announcement feed document synced via GitHub / CNB and the homepage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnouncementFeed {
    /// Document schema version; clients require [`ANNOUNCEMENT_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// RFC 3339 UTC timestamp describing the most recent feed update.
    pub updated_at: String,
    /// Ordered or unordered list of published announcements.
    pub announcements: Vec<Announcement>,
}

/// Visual severity and popup priority of an announcement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnnouncementLevel {
    /// Informational notice without mandatory interruption.
    #[default]
    Info,
    /// Important notice or upgrade advisory.
    Warning,
    /// Urgent security, outage, or breaking compatibility notice.
    Critical,
}

impl AnnouncementLevel {
    /// Numeric priority used for deterministic sorting (`Critical` highest).
    #[must_use]
    pub const fn severity_rank(self) -> u8 {
        match self {
            Self::Critical => 3,
            Self::Warning => 2,
            Self::Info => 1,
        }
    }

    /// Stable lowercase identifier used in IPC payloads and Slint UI bindings.
    #[must_use]
    pub const fn as_id(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }

    /// Localized badge label shown to users.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "官方公告",
            Self::Warning => "重要提醒",
            Self::Critical => "紧急公告",
        }
    }

    /// Parses a level identifier string, defaulting unknown values to [`Self::Info`].
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" => Self::Critical,
            "warning" => Self::Warning,
            _ => Self::Info,
        }
    }
}

/// Thematic classification for an announcement entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnnouncementCategory {
    /// Version release notes or upgrade guidance.
    Release,
    /// Mirror, infrastructure, or service maintenance notice.
    Maintenance,
    /// Security advisory or vulnerability warning.
    Security,
    /// Community news, milestones, or roadmap updates.
    Community,
    /// General project notice.
    #[default]
    General,
}

impl AnnouncementCategory {
    /// Stable lowercase identifier.
    #[must_use]
    pub const fn as_id(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Maintenance => "maintenance",
            Self::Security => "security",
            Self::Community => "community",
            Self::General => "general",
        }
    }

    /// Localized category label shown in metadata rows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Release => "版本发布",
            Self::Maintenance => "服务维护",
            Self::Security => "安全提醒",
            Self::Community => "社区动态",
            Self::General => "综合公告",
        }
    }
}

/// Client surface eligible to display an announcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnnouncementSurface {
    /// Windows desktop application (`glide-dock` / `glide-settings`).
    Desktop,
    /// Pure static official homepage.
    Web,
}

/// Packaging/distribution channel for desktop targeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DistributionChannel {
    /// Registered offline/bootstrap installer build.
    Installer,
    /// Unregistered portable build.
    Portable,
    /// Microsoft Store MSIX build.
    Store,
}

/// Built-in desktop action triggered when the user clicks an announcement CTA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnouncementAppAction {
    /// Trigger update check / open update window (Store builds check Store updates).
    OpenUpdate,
    /// Focus the Settings window.
    OpenSettings,
    /// Open the Font Manager window.
    OpenFonts,
}

/// Audience and version-range targeting criteria for an announcement.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnouncementTarget {
    /// Target client surfaces. Empty means both desktop and web.
    pub surfaces: Vec<AnnouncementSurface>,
    /// Target desktop distribution channels. Empty means all channels.
    pub channels: Vec<DistributionChannel>,
    /// Inclusive lower SemVer bound applied on desktop builds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    /// Inclusive upper SemVer bound applied on desktop builds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_version: Option<String>,
}

/// Optional call-to-action attached to an announcement.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnouncementAction {
    /// Short localized button text.
    pub label: String,
    /// Optional built-in desktop action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_action: Option<AnnouncementAppAction>,
    /// Optional internal route path for the homepage (for example `/download`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_path: Option<String>,
    /// Optional allowlisted external HTTPS or official Store URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Single normalized announcement entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Announcement {
    /// Unique stable identifier matching `[a-z0-9][a-z0-9_-]{1,63}`.
    pub id: String,
    /// Concise title displayed in cards and popup headers.
    pub title: String,
    /// Short summary text used in banners and previews.
    pub summary: String,
    /// Full body text (limited Markdown subset: paragraphs, bullet lists, inline emphasis/links).
    pub body: String,
    /// Severity level driving badge tone and sorting priority.
    pub level: AnnouncementLevel,
    /// Thematic category.
    pub category: AnnouncementCategory,
    /// When `true`, sorted ahead of non-pinned items and eligible for homepage banners.
    pub pinned: bool,
    /// When `true`, eligible for one-time desktop popup notification.
    pub popup: bool,
    /// RFC 3339 publication timestamp.
    pub published_at: String,
    /// Optional inclusive RFC 3339 start timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<String>,
    /// Optional exclusive RFC 3339 expiration timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// When `true`, immediately hidden on both desktop and web clients.
    pub revoked: bool,
    /// Audience targeting rules.
    pub target: AnnouncementTarget,
    /// Optional call-to-action button configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<AnnouncementAction>,
}

/// Runtime context used to evaluate announcement visibility and ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnouncementContext<'a> {
    /// Current wall-clock time as Unix epoch seconds (UTC).
    pub now_unix: u64,
    /// Running application semantic version string (for example `"0.6.9"`).
    pub app_version: &'a str,
    /// Client surface evaluating the feed.
    pub surface: AnnouncementSurface,
    /// Active desktop distribution channel (ignored for web surface).
    pub channel: DistributionChannel,
}

/// Returns `true` when `id` matches `[a-z0-9][a-z0-9_-]{1,63}`.
#[must_use]
pub fn is_valid_announcement_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if !(2..=64).contains(&bytes.len()) {
        return false;
    }
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    first_ok
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

/// Parses an RFC 3339 timestamp into UTC Unix seconds without external date crates.
///
/// Accepts `YYYY-MM-DDTHH:MM:SS(.frac)?(Z|z|[+-]HH:MM)`. Rejects malformed strings,
/// out-of-range calendar dates (including non-leap Feb 29), and pre-1970 timestamps.
#[must_use]
pub fn parse_rfc3339_utc(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year = parse_fixed_u32(s, 0, 4)? as i64;
    let month = parse_fixed_u32(s, 5, 2)?;
    let day = parse_fixed_u32(s, 8, 2)?;
    let hour = parse_fixed_u32(s, 11, 2)?;
    let minute = parse_fixed_u32(s, 14, 2)?;
    let second = parse_fixed_u32(s, 17, 2)?;

    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let max_day = days_in_month(year, month)?;
    if day < 1 || day > max_day {
        return None;
    }

    let mut idx = 19usize;
    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        let frac_start = idx;
        while bytes.get(idx).is_some_and(u8::is_ascii_digit) {
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
    }

    let tz_offset_secs: i64 = match bytes.get(idx)? {
        b'Z' | b'z' => {
            if idx + 1 != bytes.len() {
                return None;
            }
            0
        }
        sign @ (b'+' | b'-') => {
            if idx + 6 != bytes.len() || bytes[idx + 3] != b':' {
                return None;
            }
            let tz_h = parse_fixed_u32(s, idx + 1, 2)? as i64;
            let tz_m = parse_fixed_u32(s, idx + 4, 2)? as i64;
            if tz_h > 23 || tz_m > 59 {
                return None;
            }
            let total = tz_h * 3600 + tz_m * 60;
            if *sign == b'+' { total } else { -total }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let local_secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?;
    let utc_secs = local_secs.checked_sub(tz_offset_secs)?;
    u64::try_from(utc_secs).ok()
}

fn parse_fixed_u32(s: &str, start: usize, len: usize) -> Option<u32> {
    let slice = s.get(start..start + len)?;
    if !slice.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    slice.parse::<u32>().ok()
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 if is_leap_year(year) => Some(29),
        2 => Some(28),
        _ => None,
    }
}

/// Howard Hinnant's proleptic Gregorian `days_from_civil` relative to 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Parses the `MAJOR.MINOR.PATCH` core tuple of a SemVer string (optional leading `v`).
#[must_use]
pub fn parse_semver_core(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = without_v.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parse_non_empty_digits(parts.next()?)?;
    let minor = parse_non_empty_digits(parts.next()?)?;
    let patch = parse_non_empty_digits(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_non_empty_digits(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// Returns `true` when `url` is safe for the desktop client to open via the shell.
///
/// Only official `github.com/won114514/...`, `cnb.cool/won114514/...`, and the
/// exact Microsoft Store PDP URI are accepted. When `store_build` is `true`,
/// direct installer download links are rejected so Store builds remain compliant.
#[must_use]
pub fn is_allowed_announcement_url(url: &str, store_build: bool) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return false;
    }
    if trimmed == STORE_PDP_URL {
        return true;
    }
    let Some(remainder) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let (authority, path_and_query) = match remainder.split_once('/') {
        Some((auth, rest)) => (auth, format!("/{rest}")),
        None => (remainder, String::new()),
    };
    if authority.contains('@') || authority.contains(':') {
        return false;
    }
    let host = authority.to_ascii_lowercase();
    if !matches!(host.as_str(), "github.com" | "cnb.cool") {
        return false;
    }
    let path_only = path_and_query.split(['?', '#']).next().unwrap_or_default();
    if path_only.contains('\\') || path_only.split('/').any(|seg| seg == "..") {
        return false;
    }
    let lower_path = path_only.to_ascii_lowercase();
    if !(lower_path == "/won114514" || lower_path.starts_with("/won114514/")) {
        return false;
    }
    if store_build
        && (lower_path.ends_with(".exe")
            || lower_path.ends_with(".msi")
            || lower_path.ends_with(".msix")
            || lower_path.contains("/releases/download/"))
    {
        return false;
    }
    true
}

/// Returns `true` when `path` is a safe root-relative route for the homepage SPA.
#[must_use]
pub fn is_safe_web_path(path: &str) -> bool {
    let trimmed = path.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 256
        && trimmed.starts_with('/')
        && !trimmed.starts_with("//")
        && !trimmed.contains('\\')
        && !trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_multiline(raw: &str, max_chars: usize) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|ch| *ch == '\n' || !ch.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Sanitizes and deduplicates a parsed announcement feed in place.
///
/// Drops invalid or duplicate IDs, enforces character limits, strips control
/// characters, and removes disallowed action URLs or empty actions.
pub fn normalize_feed(feed: &mut AnnouncementFeed) {
    feed.updated_at = sanitize_single_line(&feed.updated_at, 64);
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::with_capacity(feed.announcements.len().min(MAX_ANNOUNCEMENTS));
    for mut item in std::mem::take(&mut feed.announcements) {
        if normalized.len() >= MAX_ANNOUNCEMENTS {
            break;
        }
        item.id = item.id.trim().to_ascii_lowercase();
        if !is_valid_announcement_id(&item.id) || !seen.insert(item.id.clone()) {
            continue;
        }
        item.title = sanitize_single_line(&item.title, MAX_TITLE_CHARS);
        if item.title.is_empty() {
            continue;
        }
        item.summary = sanitize_single_line(&item.summary, MAX_SUMMARY_CHARS);
        item.body = sanitize_multiline(&item.body, MAX_BODY_CHARS);
        item.published_at = sanitize_single_line(&item.published_at, 64);
        item.starts_at = item
            .starts_at
            .take()
            .map(|v| sanitize_single_line(&v, 64))
            .filter(|v| !v.is_empty());
        item.expires_at = item
            .expires_at
            .take()
            .map(|v| sanitize_single_line(&v, 64))
            .filter(|v| !v.is_empty());
        item.target.min_version = item
            .target
            .min_version
            .take()
            .map(|v| sanitize_single_line(&v, 32))
            .filter(|v| parse_semver_core(v).is_some());
        item.target.max_version = item
            .target
            .max_version
            .take()
            .map(|v| sanitize_single_line(&v, 32))
            .filter(|v| parse_semver_core(v).is_some());
        item.action = item.action.take().and_then(|mut action| {
            action.label = sanitize_single_line(&action.label, MAX_ACTION_LABEL_CHARS);
            action.web_path = action
                .web_path
                .take()
                .map(|p| p.trim().to_string())
                .filter(|p| is_safe_web_path(p));
            action.url = action
                .url
                .take()
                .map(|u| u.trim().to_string())
                .filter(|u| is_allowed_announcement_url(u, false));
            if action.label.is_empty()
                || (action.app_action.is_none()
                    && action.web_path.is_none()
                    && action.url.is_none())
            {
                None
            } else {
                Some(action)
            }
        });
        normalized.push(item);
    }
    feed.announcements = normalized;
}

/// Filters active announcements matching `ctx` and sorts them deterministically.
///
/// Sort order: `pinned` first, then severity (`Critical` > `Warning` > `Info`),
/// then `published_at` descending, then `id` ascending.
#[must_use]
pub fn filter_and_sort_announcements(
    feed: &AnnouncementFeed,
    ctx: &AnnouncementContext<'_>,
) -> Vec<Announcement> {
    let app_ver = parse_semver_core(ctx.app_version);
    let mut active = feed
        .announcements
        .iter()
        .filter(|item| !item.revoked && matches_context(item, ctx, app_ver))
        .cloned()
        .collect::<Vec<_>>();
    active.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.level.severity_rank().cmp(&a.level.severity_rank()))
            .then_with(|| {
                let pa = parse_rfc3339_utc(&a.published_at).unwrap_or(0);
                let pb = parse_rfc3339_utc(&b.published_at).unwrap_or(0);
                pb.cmp(&pa)
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    active
}

fn matches_context(
    item: &Announcement,
    ctx: &AnnouncementContext<'_>,
    app_ver: Option<(u64, u64, u64)>,
) -> bool {
    if !item.target.surfaces.is_empty() && !item.target.surfaces.contains(&ctx.surface) {
        return false;
    }
    if ctx.surface == AnnouncementSurface::Desktop {
        if !item.target.channels.is_empty() && !item.target.channels.contains(&ctx.channel) {
            return false;
        }
        if let Some(min_raw) = item.target.min_version.as_deref() {
            let Some(min_ver) = parse_semver_core(min_raw) else {
                return false;
            };
            let Some(cur) = app_ver else {
                return false;
            };
            if cur < min_ver {
                return false;
            }
        }
        if let Some(max_raw) = item.target.max_version.as_deref() {
            let Some(max_ver) = parse_semver_core(max_raw) else {
                return false;
            };
            let Some(cur) = app_ver else {
                return false;
            };
            if cur > max_ver {
                return false;
            }
        }
    }
    if let Some(starts_raw) = item.starts_at.as_deref() {
        let Some(starts_unix) = parse_rfc3339_utc(starts_raw) else {
            return false;
        };
        if ctx.now_unix < starts_unix {
            return false;
        }
    }
    if let Some(expires_raw) = item.expires_at.as_deref() {
        let Some(expires_unix) = parse_rfc3339_utc(expires_raw) else {
            return false;
        };
        if ctx.now_unix >= expires_unix {
            return false;
        }
    }
    true
}

/// Picks the highest-priority announcement eligible for a desktop popup window.
#[must_use]
pub fn select_popup_announcement<'a>(
    active: &'a [Announcement],
    dismissed: &[String],
    snoozed_until: &BTreeMap<String, u64>,
    now_unix: u64,
) -> Option<&'a Announcement> {
    active.iter().find(|item| {
        if !item.popup && item.level != AnnouncementLevel::Critical {
            return false;
        }
        if dismissed.iter().any(|id| id == &item.id) {
            return false;
        }
        snoozed_until.get(&item.id).copied().unwrap_or(0) <= now_unix
    })
}

/// Converts a restricted Markdown body into clean plain text suitable for Slint `Text`.
///
/// Strips `**bold**` markers, backtick code delimiters, and `[label](url)` syntax
/// (keeping `label`), and converts `- ` list prefixes to `• `.
#[must_use]
pub fn markdown_to_plain_text(md: &str) -> String {
    let mut lines = Vec::new();
    for raw_line in md.replace("\r\n", "\n").split('\n') {
        let trimmed = raw_line.trim_end();
        let converted = if let Some(rest) = trimmed.trim_start().strip_prefix("- ") {
            let indent = trimmed.len() - trimmed.trim_start().len();
            format!("{}• {}", " ".repeat(indent), strip_inline_markdown(rest))
        } else {
            strip_inline_markdown(trimmed)
        };
        lines.push(converted);
    }
    lines.join("\n")
}

fn strip_inline_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '['
            && let Some((label, end_idx)) = parse_markdown_link(&chars, i)
        {
            out.push_str(&label);
            i = end_idx;
            continue;
        }
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            i += 2;
            continue;
        }
        if chars[i] == '`' {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn parse_markdown_link(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut close_bracket = start + 1;
    while close_bracket < chars.len() && chars[close_bracket] != ']' {
        close_bracket += 1;
    }
    if close_bracket + 2 >= chars.len() || chars[close_bracket + 1] != '(' {
        return None;
    }
    let mut close_paren = close_bracket + 2;
    while close_paren < chars.len() && chars[close_paren] != ')' {
        close_paren += 1;
    }
    if close_paren >= chars.len() {
        return None;
    }
    let label: String = chars[start + 1..close_bracket].iter().collect();
    Some((label, close_paren + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(id: &str) -> Announcement {
        Announcement {
            id: id.into(),
            title: format!("Title {id}"),
            summary: "Summary".into(),
            body: "Line one\n- Item **bold** with `code` and [Repo](https://github.com/won114514/Glide-Dock)".into(),
            level: AnnouncementLevel::Info,
            category: AnnouncementCategory::General,
            pinned: false,
            popup: false,
            published_at: "2026-12-27T08:00:00Z".into(),
            starts_at: None,
            expires_at: None,
            revoked: false,
            target: AnnouncementTarget::default(),
            action: None,
        }
    }

    #[test]
    fn validates_ids_and_parses_rfc3339_timestamps() {
        assert!(is_valid_announcement_id("2026-12_ok"));
        assert!(!is_valid_announcement_id("a"));
        assert!(!is_valid_announcement_id("-bad"));
        assert!(!is_valid_announcement_id("BadCase"));
        assert!(!is_valid_announcement_id("../evil"));

        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_utc("1970-01-01T08:00:00+08:00"), Some(0));
        assert_eq!(
            parse_rfc3339_utc("2024-02-29T12:30:00Z"),
            Some(1_709_209_800)
        );
        assert_eq!(
            parse_rfc3339_utc("2024-02-29T12:30:00.123Z"),
            Some(1_709_209_800)
        );
        assert_eq!(parse_rfc3339_utc("2025-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_utc("1969-12-31T23:59:59Z"), None);
        assert_eq!(parse_rfc3339_utc("2026-12-27 08:00:00Z"), None);
    }

    #[test]
    fn parses_semver_core_and_checks_url_allowlist() {
        assert_eq!(parse_semver_core("v0.6.9"), Some((0, 6, 9)));
        assert_eq!(parse_semver_core("1.2.3-rc.1+build.4"), Some((1, 2, 3)));
        assert_eq!(parse_semver_core("0.6"), None);
        assert_eq!(parse_semver_core("bad"), None);

        assert!(is_allowed_announcement_url(
            "https://github.com/won114514/Glide-Dock/releases",
            false
        ));
        assert!(is_allowed_announcement_url(
            "https://cnb.cool/won114514/Glide-Dock",
            true
        ));
        assert!(is_allowed_announcement_url(STORE_PDP_URL, true));
        assert!(!is_allowed_announcement_url(
            "https://github.com/won114514/Glide-Dock/releases/download/v0.6.9/Glide-Dock-v0.6.9-Setup.exe",
            true
        ));
        for bad in [
            "http://github.com/won114514/Glide-Dock",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/cmd.exe",
            "https://github.com/other/repo",
            "https://github.com:443/won114514/Glide-Dock",
            "https://user@github.com/won114514/Glide-Dock",
            "https://github.com/won114514/../evil",
            "https://evil.example/won114514/Glide-Dock",
        ] {
            assert!(
                !is_allowed_announcement_url(bad, false),
                "must reject {bad}"
            );
        }
    }

    #[test]
    fn normalizes_feed_deduping_and_sanitizing_fields() {
        let mut bad_url = sample_item("bad-url");
        bad_url.action = Some(AnnouncementAction {
            label: "Open".into(),
            app_action: None,
            web_path: Some("//evil.example".into()),
            url: Some("https://evil.example".into()),
        });
        let mut dup = sample_item("dup-1");
        dup.title = "First\u{7}".into();
        let dup2 = sample_item("DUP-1");
        let invalid = sample_item("../oops");

        let mut feed = AnnouncementFeed {
            schema_version: ANNOUNCEMENT_SCHEMA_VERSION,
            updated_at: "2026-12-27T08:00:00Z".into(),
            announcements: vec![bad_url, dup, dup2, invalid],
        };
        normalize_feed(&mut feed);
        assert_eq!(feed.announcements.len(), 2);
        assert!(feed.announcements[0].action.is_none());
        assert_eq!(feed.announcements[1].title, "First");
    }

    #[test]
    fn filters_by_surface_channel_version_time_and_sorts_deterministically() {
        let now = parse_rfc3339_utc("2026-12-27T10:00:00Z").unwrap();
        let mut critical = sample_item("sec-1");
        critical.level = AnnouncementLevel::Critical;
        critical.published_at = "2026-12-26T00:00:00Z".into();

        let mut pinned_info = sample_item("pin-1");
        pinned_info.pinned = true;
        pinned_info.published_at = "2026-12-20T00:00:00Z".into();

        let mut revoked = sample_item("rev-1");
        revoked.revoked = true;

        let mut future = sample_item("fut-1");
        future.starts_at = Some("2026-12-28T00:00:00Z".into());

        let mut expired = sample_item("exp-1");
        expired.expires_at = Some("2026-12-27T10:00:00Z".into());

        let mut store_only = sample_item("store-1");
        store_only.target.channels = vec![DistributionChannel::Store];

        let mut old_ver = sample_item("old-1");
        old_ver.target.min_version = Some("0.5.0".into());
        old_ver.target.max_version = Some("0.6.5".into());

        let mut web_only = sample_item("web-1");
        web_only.target.surfaces = vec![AnnouncementSurface::Web];

        let mut bad_expiry = sample_item("bad-exp");
        bad_expiry.expires_at = Some("not-a-date".into());

        let feed = AnnouncementFeed {
            schema_version: 1,
            updated_at: "2026-12-27T10:00:00Z".into(),
            announcements: vec![
                critical,
                pinned_info,
                revoked,
                future,
                expired,
                store_only,
                old_ver,
                web_only,
                bad_expiry,
            ],
        };

        let ctx = AnnouncementContext {
            now_unix: now,
            app_version: "0.6.9",
            surface: AnnouncementSurface::Desktop,
            channel: DistributionChannel::Installer,
        };
        let active = filter_and_sort_announcements(&feed, &ctx);
        let ids: Vec<&str> = active.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["pin-1", "sec-1"]);

        let web_ctx = AnnouncementContext {
            now_unix: now,
            app_version: "0.0.0",
            surface: AnnouncementSurface::Web,
            channel: DistributionChannel::Portable,
        };
        let web_active = filter_and_sort_announcements(&feed, &web_ctx);
        assert!(web_active.iter().any(|i| i.id == "web-1"));
        assert!(web_active.iter().any(|i| i.id == "old-1"));
    }

    #[test]
    fn selects_popup_respecting_dismiss_and_snooze() {
        let now = 1_000;
        let mut a = sample_item("a-crit");
        a.level = AnnouncementLevel::Critical;
        let mut b = sample_item("b-pop");
        b.popup = true;
        let c = sample_item("c-plain");
        let active = vec![a, b, c];

        assert_eq!(
            select_popup_announcement(&active, &[], &BTreeMap::new(), now).map(|i| i.id.as_str()),
            Some("a-crit")
        );
        let mut snoozed = BTreeMap::new();
        snoozed.insert("a-crit".to_string(), 2_000);
        assert_eq!(
            select_popup_announcement(&active, &[], &snoozed, now).map(|i| i.id.as_str()),
            Some("b-pop")
        );
        let dismissed = vec!["b-pop".to_string()];
        assert_eq!(
            select_popup_announcement(&active, &dismissed, &snoozed, now),
            None
        );
        assert_eq!(
            select_popup_announcement(&active, &dismissed, &snoozed, 2_000).map(|i| i.id.as_str()),
            Some("a-crit")
        );
    }

    #[test]
    fn converts_limited_markdown_to_plain_text() {
        let item = sample_item("md");
        assert_eq!(
            markdown_to_plain_text(&item.body),
            "Line one\n• Item bold with code and Repo"
        );
    }
}
