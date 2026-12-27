//! Shared GitHub / CNB release endpoint resolution and OpenAPI payload parsing.

use serde::{Deserialize, Serialize};

use crate::http::http_get;

/// Canonical GitHub and CNB repository coordinates for a release stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseRepo {
    /// GitHub `owner/repo` slug.
    pub github: &'static str,
    /// CNB `org/repo` slug.
    pub cnb: &'static str,
}

/// Official Glide-Dock application repository pair (installer releases).
pub const APP_RELEASE_REPO: ReleaseRepo = ReleaseRepo {
    github: "won114514/Glide-Dock",
    cnb: "won114514/Glide-Dock",
};

/// Official Glide-Dock standalone font repository pair (`catalog.json` + zip packs).
pub const FONTS_RELEASE_REPO: ReleaseRepo = ReleaseRepo {
    github: "won114514/fonts",
    cnb: "won114514/fonts",
};

/// Public read-only CNB OpenAPI token used exclusively when querying `https://api.cnb.cool`.
pub const CNB_CLIENT_READ_TOKEN: &str = "5M4p2Z19735ghGZ9BdToHbQdaQA";

/// Official Release mirror source providing installer and font assets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseSource {
    /// CNB mirror (`cnb.cool` / `api.cnb.cool`).
    Cnb,
    /// GitHub Releases (`github.com` / `api.github.com`).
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

    /// Endpoint used to inspect the latest published release for `repo`.
    #[must_use]
    pub fn latest_url_for(self, repo: ReleaseRepo) -> String {
        match self {
            Self::Cnb => {
                format!(
                    "https://api.cnb.cool/{}/-/releases?page=1&page_size=20",
                    repo.cnb
                )
            }
            Self::Github => format!(
                "https://api.github.com/repos/{}/releases/latest",
                repo.github
            ),
        }
    }

    /// Endpoint listing recent releases for `repo`.
    #[must_use]
    pub fn releases_list_url_for(self, repo: ReleaseRepo) -> String {
        match self {
            Self::Cnb => {
                format!(
                    "https://api.cnb.cool/{}/-/releases?page=1&page_size=20",
                    repo.cnb
                )
            }
            Self::Github => format!(
                "https://api.github.com/repos/{}/releases?per_page=15",
                repo.github
            ),
        }
    }

    /// Direct download URL for asset `name` under `tag` in `repo`.
    ///
    /// Returns an empty string when `tag` or `name` contains characters that could
    /// inject path/query segments into the allowed host; callers fail closed on an
    /// empty URL rather than fetching a manipulated address.
    #[must_use]
    pub fn asset_url_for(self, repo: ReleaseRepo, tag: &str, name: &str) -> String {
        if !is_safe_url_segment(tag) || !is_safe_url_segment(name) {
            tracing::warn!(tag, name, "rejecting release asset URL with unsafe segment");
            return String::new();
        }
        match self {
            Self::Cnb => {
                format!(
                    "https://cnb.cool/{}/-/releases/download/{tag}/{name}",
                    repo.cnb
                )
            }
            Self::Github => {
                format!(
                    "https://github.com/{}/releases/download/{tag}/{name}",
                    repo.github
                )
            }
        }
    }

    /// Direct raw file URL for `rel_path` under `branch` in `repo`.
    ///
    /// Returns an empty string when `branch` or any segment of `rel_path` fails
    /// safety validation; callers must fail closed on an empty URL.
    #[must_use]
    pub fn raw_file_url_for(self, repo: ReleaseRepo, branch: &str, rel_path: &str) -> String {
        if !is_safe_url_segment(branch) || rel_path.is_empty() || rel_path.contains('\\') {
            tracing::warn!(branch, rel_path, "rejecting raw file URL with unsafe path");
            return String::new();
        }
        let mut segments = rel_path.split('/');
        if !segments.all(is_safe_url_segment) {
            tracing::warn!(
                branch,
                rel_path,
                "rejecting raw file URL with unsafe segment"
            );
            return String::new();
        }
        match self {
            Self::Cnb => format!(
                "https://cnb.cool/{}/-/git/raw/{branch}/{rel_path}",
                repo.cnb
            ),
            Self::Github => format!(
                "https://raw.githubusercontent.com/{}/{branch}/{rel_path}",
                repo.github
            ),
        }
    }

    /// Direct download URL for Glide-Dock application asset `name` under `tag`.
    #[must_use]
    pub fn asset_url(self, tag: &str, name: &str) -> String {
        self.asset_url_for(APP_RELEASE_REPO, tag, name)
    }
}

/// A release tag or asset filename is restricted to URL-safe characters so it
/// cannot smuggle additional path segments, queries, or credentials into the
/// download URL. `..` is rejected to prevent path traversal.
fn is_safe_url_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.contains("..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

/// Normalized release attachment metadata decoded from CNB OpenAPI or GitHub REST payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteReleaseAsset {
    /// Exact asset filename published in the release.
    pub name: String,
    /// Declared byte size from the API payload (`0` if omitted).
    pub size: u64,
    /// Optional lowercase hex SHA-256 digest supplied by CNB `hash_value` or GitHub `digest`.
    pub sha256: Option<String>,
}

/// Normalized release entry decoded from CNB OpenAPI `ListReleases` or GitHub REST payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRelease {
    /// Tag name (for example `v0.5.0` or `v1.0.0`).
    pub tag_name: String,
    /// Release notes markdown body.
    pub body: String,
    /// Exact asset entries published under this release.
    pub assets: Vec<RemoteReleaseAsset>,
}

impl RemoteRelease {
    /// Returns `true` when `name` appears among the published release assets.
    #[must_use]
    pub fn has_asset(&self, name: &str) -> bool {
        self.find_asset(name).is_some()
    }

    /// Finds an asset entry by exact filename.
    #[must_use]
    pub fn find_asset(&self, name: &str) -> Option<&RemoteReleaseAsset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

#[derive(Deserialize)]
struct RawReleaseAsset {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    hash_algo: Option<String>,
    #[serde(default)]
    hash_value: Option<String>,
    #[serde(default)]
    digest: Option<String>,
}

impl RawReleaseAsset {
    fn into_asset(self) -> Option<RemoteReleaseAsset> {
        let name = self.name?;
        let sha256 = if self
            .hash_algo
            .as_deref()
            .is_some_and(|algo| algo.eq_ignore_ascii_case("sha256"))
        {
            normalize_hex_sha256(self.hash_value.as_deref())
        } else {
            self.digest
                .as_deref()
                .and_then(|digest| digest.strip_prefix("sha256:"))
                .and_then(|hex| normalize_hex_sha256(Some(hex)))
        };
        Some(RemoteReleaseAsset {
            name,
            size: self.size.unwrap_or(0),
            sha256,
        })
    }
}

fn normalize_hex_sha256(raw: Option<&str>) -> Option<String> {
    let hex = raw?.trim();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

#[derive(Deserialize)]
struct RawReleaseEntry {
    #[serde(default)]
    tag_name: Option<String>,
    #[serde(default)]
    tag_ref: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    is_prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    assets: Option<Vec<RawReleaseAsset>>,
    #[serde(default)]
    release: Option<Box<RawReleaseEntry>>,
    #[serde(default)]
    releases: Option<Vec<RawReleaseEntry>>,
    #[serde(default)]
    data: Option<Box<RawPayload>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPayload {
    List(Vec<RawReleaseEntry>),
    Entry(RawReleaseEntry),
}

impl RawReleaseEntry {
    fn into_releases(self) -> Result<Vec<RemoteRelease>, String> {
        if let Some(data) = self.data {
            return data.into_releases();
        }
        if let Some(releases) = self.releases {
            return convert_entries(releases);
        }
        if let Some(release) = self.release {
            return release.into_releases();
        }
        Ok(match convert_entry(self)? {
            Some(release) => vec![release],
            None => Vec::new(),
        })
    }
}

impl RawPayload {
    fn into_releases(self) -> Result<Vec<RemoteRelease>, String> {
        match self {
            Self::List(entries) => convert_entries(entries),
            Self::Entry(entry) => entry.into_releases(),
        }
    }
}

fn convert_entries(entries: Vec<RawReleaseEntry>) -> Result<Vec<RemoteRelease>, String> {
    let mut releases = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Ok(Some(release)) = convert_entry(entry) {
            releases.push(release);
        }
    }
    Ok(releases)
}

fn convert_entry(entry: RawReleaseEntry) -> Result<Option<RemoteRelease>, String> {
    if entry.draft || entry.is_draft || entry.prerelease || entry.is_prerelease {
        return Ok(None);
    }
    let tag = entry
        .tag_name
        .or_else(|| {
            entry
                .tag_ref
                .and_then(|tag_ref| tag_ref.rsplit('/').next().map(str::to_string))
        })
        .ok_or_else(|| "发布信息缺少版本标签".to_string())?;
    let assets = entry
        .assets
        .ok_or_else(|| "发布信息缺少附件列表".to_string())?
        .into_iter()
        .filter_map(RawReleaseAsset::into_asset)
        .collect();
    let body = entry
        .body
        .or(entry.description)
        .unwrap_or_default()
        .chars()
        .take(6000)
        .collect();
    Ok(Some(RemoteRelease {
        tag_name: tag,
        body,
        assets,
    }))
}

/// Fetches and parses published releases for `repo` from `source`.
pub fn fetch_latest_releases_for(
    source: ReleaseSource,
    repo: ReleaseRepo,
    max_bytes: usize,
) -> Result<Vec<RemoteRelease>, String> {
    let bytes = http_get(&source.latest_url_for(repo), max_bytes)?;
    parse_releases(source, &bytes)
}

/// Fetches and parses the release list for `repo` from `source`.
pub fn fetch_release_list_for(
    source: ReleaseSource,
    repo: ReleaseRepo,
    max_bytes: usize,
) -> Result<Vec<RemoteRelease>, String> {
    let bytes = http_get(&source.releases_list_url_for(repo), max_bytes)?;
    parse_releases(source, &bytes)
}

/// Decodes CNB OpenAPI JSON or GitHub REST JSON release payloads into normalized releases.
pub fn parse_releases(_source: ReleaseSource, bytes: &[u8]) -> Result<Vec<RemoteRelease>, String> {
    let payload: RawPayload =
        serde_json::from_slice(bytes).map_err(|error| format!("发布信息格式无效：{error}"))?;
    payload.into_releases()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cnb_openapi_list_releases_payload_and_extracts_hashes() {
        let payload = serde_json::json!([
            {
                "id": "2129376135733903360",
                "tag_name": "v0.5.0",
                "tag_commitish": "refs/tags/v0.5.0",
                "name": "Glide-Dock v0.5.0",
                "body": "release notes",
                "draft": false,
                "prerelease": false,
                "is_latest": true,
                "assets": [
                    {
                        "name": "Glide-Dock-v0.5.0-Setup.exe",
                        "size": 31482880,
                        "hash_algo": "sha256",
                        "hash_value": "5be00449f3b84076edd6f5d6793d281584e2ab24c91432d1decf3cabb819ed9d"
                    },
                    {
                        "name": "Glide-Dock-v0.5.0-Setup.exe.sha256",
                        "size": 95,
                        "hash_algo": "sha256",
                        "hash_value": "53ff88cee13ae50557da9311c609138d1d23e3adb9db2e580c84fc0693d805f7"
                    }
                ]
            },
            {
                "id": "2129376135733903361",
                "tag_name": "v0.5.1-rc.1",
                "draft": false,
                "prerelease": true,
                "assets": []
            },
            {
                "id": "2129376135733903362",
                "tag_name": "v0.5.1",
                "draft": true,
                "prerelease": false,
                "assets": []
            }
        ]);
        let releases = parse_releases(ReleaseSource::Cnb, payload.to_string().as_bytes()).unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag_name, "v0.5.0");
        assert_eq!(releases[0].body, "release notes");
        let exe = releases[0]
            .find_asset("Glide-Dock-v0.5.0-Setup.exe")
            .unwrap();
        assert_eq!(exe.size, 31_482_880);
        assert_eq!(
            exe.sha256.as_deref(),
            Some("5be00449f3b84076edd6f5d6793d281584e2ab24c91432d1decf3cabb819ed9d")
        );
    }

    #[test]
    fn parses_empty_cnb_release_array_without_error() {
        let releases = parse_releases(ReleaseSource::Cnb, b"[]").unwrap();
        assert!(releases.is_empty());
    }

    #[test]
    fn parses_github_wrapper_and_extracts_digest() {
        let digest = "a".repeat(64);
        let payload = serde_json::json!([
            {
                "tag_name": "v1.0.0",
                "draft": false,
                "prerelease": false,
                "body": "fonts notes",
                "assets": [{
                    "name": "catalog.json",
                    "size": 4200,
                    "digest": format!("sha256:{digest}")
                }]
            },
            {
                "tag_name": "v1.0.1",
                "draft": true,
                "prerelease": false,
                "assets": []
            }
        ]);
        let releases =
            parse_releases(ReleaseSource::Github, payload.to_string().as_bytes()).unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag_name, "v1.0.0");
        let cat = releases[0].find_asset("catalog.json").unwrap();
        assert_eq!(cat.size, 4200);
        assert_eq!(cat.sha256.as_deref(), Some(digest.as_str()));
    }

    #[test]
    fn repo_urls_resolve_for_both_app_and_fonts() {
        assert_eq!(
            ReleaseSource::Cnb.latest_url_for(APP_RELEASE_REPO),
            "https://api.cnb.cool/won114514/Glide-Dock/-/releases?page=1&page_size=20"
        );
        assert_eq!(
            ReleaseSource::Cnb.latest_url_for(FONTS_RELEASE_REPO),
            "https://api.cnb.cool/won114514/fonts/-/releases?page=1&page_size=20"
        );
        assert_eq!(
            ReleaseSource::Github.asset_url_for(FONTS_RELEASE_REPO, "v1.0.0", "catalog.json"),
            "https://github.com/won114514/fonts/releases/download/v1.0.0/catalog.json"
        );
    }

    #[test]
    fn asset_url_rejects_unsafe_segments() {
        for bad in ["../evil", "a/b", "x?y=1", "x#frag", "user@host", "a b", ""] {
            assert!(
                ReleaseSource::Github
                    .asset_url_for(APP_RELEASE_REPO, bad, "ok.exe")
                    .is_empty(),
                "tag {bad:?} must be rejected"
            );
            assert!(
                ReleaseSource::Cnb
                    .asset_url_for(FONTS_RELEASE_REPO, "v1.0.0", bad)
                    .is_empty(),
                "name {bad:?} must be rejected"
            );
        }
        assert!(
            !ReleaseSource::Github
                .asset_url_for(FONTS_RELEASE_REPO, "v1.0.0", "Glide-Dock-font-x.zip")
                .is_empty()
        );
    }

    #[test]
    fn raw_file_url_resolves_safely_and_rejects_traversal() {
        assert_eq!(
            ReleaseSource::Cnb.raw_file_url_for(
                APP_RELEASE_REPO,
                "main",
                "announcements/announcements.json"
            ),
            "https://cnb.cool/won114514/Glide-Dock/-/git/raw/main/announcements/announcements.json"
        );
        assert_eq!(
            ReleaseSource::Github.raw_file_url_for(
                APP_RELEASE_REPO,
                "main",
                "announcements/announcements.json"
            ),
            "https://raw.githubusercontent.com/won114514/Glide-Dock/main/announcements/announcements.json"
        );
        for bad_path in [
            "",
            "/leading",
            "a//b",
            "announcements/../secret",
            "announcements\\a.json",
            "a?b=c",
            "a#frag",
        ] {
            assert!(
                ReleaseSource::Cnb
                    .raw_file_url_for(APP_RELEASE_REPO, "main", bad_path)
                    .is_empty(),
                "path {bad_path:?} must be rejected"
            );
        }
        assert!(
            ReleaseSource::Github
                .raw_file_url_for(APP_RELEASE_REPO, "../main", "announcements.json")
                .is_empty()
        );
    }
}
