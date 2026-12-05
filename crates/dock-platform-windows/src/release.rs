//! Shared GitHub / CNB release endpoint resolution and typed payload parsing.

use serde::{Deserialize, Serialize};

use crate::http::http_get;

/// Canonical GitHub repository path (`owner/repo`).
pub const GITHUB_REPOSITORY: &str = "won114514/Glide-Dock";
/// Canonical CNB repository path (`owner/repo`).
pub const CNB_REPOSITORY: &str = "won114514/Glide-Dock";
/// GitHub REST endpoint returning published releases.
pub const GITHUB_RELEASES_API: &str = "https://api.github.com/repos/won114514/Glide-Dock/releases";
/// CNB web release list page containing embedded `__NEXT_DATA__`.
pub const CNB_RELEASES_PAGE: &str = "https://cnb.cool/won114514/Glide-Dock/-/releases";

/// Official Release mirror source providing installer and font assets.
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

    /// Endpoint used to inspect the latest published release.
    #[must_use]
    pub fn latest_url(self) -> String {
        match self {
            Self::Cnb => CNB_RELEASES_PAGE.into(),
            Self::Github => format!("{GITHUB_RELEASES_API}/latest"),
        }
    }

    /// Endpoint listing recent releases.
    #[must_use]
    pub const fn releases_list_url(self) -> &'static str {
        match self {
            Self::Cnb => CNB_RELEASES_PAGE,
            Self::Github => GITHUB_RELEASES_API,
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

/// Normalized release entry decoded from GitHub REST API or CNB release payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRelease {
    /// Tag name (for example `v0.4.8`).
    pub tag_name: String,
    /// Release notes markdown body.
    pub body: String,
    /// Exact asset filenames published under this release.
    pub asset_names: Vec<String>,
}

impl RemoteRelease {
    /// Returns `true` when `name` appears among the published release assets.
    #[must_use]
    pub fn has_asset(&self, name: &str) -> bool {
        self.asset_names.iter().any(|asset| asset == name)
    }
}

#[derive(Deserialize)]
struct RawReleaseAsset {
    #[serde(default)]
    name: Option<String>,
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
        .ok_or_else(|| "发布信息缺少安装包附件".to_string())?;
    let asset_names = assets.into_iter().filter_map(|asset| asset.name).collect();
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
        asset_names,
    }))
}

/// Fetches and parses published releases from `source` (`latest` endpoint for GitHub,
/// `__NEXT_DATA__` page or JSON wrapper for CNB).
pub fn fetch_latest_releases(
    source: ReleaseSource,
    max_bytes: usize,
) -> Result<Vec<RemoteRelease>, String> {
    let bytes = http_get(&source.latest_url(), max_bytes)?;
    parse_releases(source, &bytes)
}

/// Fetches and parses the release list from `source`.
pub fn fetch_release_list(
    source: ReleaseSource,
    max_bytes: usize,
) -> Result<Vec<RemoteRelease>, String> {
    let bytes = http_get(source.releases_list_url(), max_bytes)?;
    parse_releases(source, &bytes)
}

/// Decodes GitHub REST JSON or CNB HTML/JSON release payloads into normalized releases.
pub fn parse_releases(source: ReleaseSource, bytes: &[u8]) -> Result<Vec<RemoteRelease>, String> {
    if source == ReleaseSource::Cnb && bytes.windows(5).any(|window| window == b"<html") {
        return parse_cnb_html_releases(bytes);
    }
    let payload: RawPayload =
        serde_json::from_slice(bytes).map_err(|error| format!("发布信息格式无效：{error}"))?;
    payload.into_releases()
}

fn parse_cnb_html_releases(bytes: &[u8]) -> Result<Vec<RemoteRelease>, String> {
    let html = std::str::from_utf8(bytes).map_err(|error| format!("CNB 页面编码无效：{error}"))?;
    let marker = "id=\"__NEXT_DATA__\"";
    let start = html
        .find(marker)
        .and_then(|index| html[index..].find('>').map(|end| index + end + 1))
        .ok_or_else(|| "CNB 页面缺少发布数据".to_string())?;
    let end = html[start..]
        .find("</script>")
        .map(|index| start + index)
        .ok_or_else(|| "CNB 页面发布数据不完整".to_string())?;
    let mut root: serde_json::Value = serde_json::from_str(&html[start..end])
        .map_err(|error| format!("CNB 发布页面数据无效：{error}"))?;
    let releases_value =
        take_cnb_releases(&mut root).ok_or_else(|| "CNB 发布页未包含 Release 列表".to_string())?;
    let entries: Vec<RawReleaseEntry> = serde_json::from_value(releases_value)
        .map_err(|error| format!("CNB 发布列表格式无效：{error}"))?;
    convert_entries(entries)
}

fn take_cnb_releases(value: &mut serde_json::Value) -> Option<serde_json::Value> {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(releases) = object.get_mut("releases")
                && releases.is_array()
            {
                return Some(releases.take());
            }
            for val in object.values_mut() {
                if let Some(found) = take_cnb_releases(val) {
                    return Some(found);
                }
            }
            None
        }
        serde_json::Value::Array(items) => items.iter_mut().find_map(take_cnb_releases),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cnb_next_data_without_reserializing() {
        let html = format!(
            r#"<html><script id="__NEXT_DATA__" type="application/json" nonce="abc">{}</script></html>"#,
            serde_json::json!({
                "props": {
                    "pageProps": {
                        "initialState": {
                            "releasesInfo": {
                                "releases": [
                                    {
                                        "tag_ref": "refs/tags/v0.4.7",
                                        "is_draft": false,
                                        "is_prerelease": false,
                                        "body": "release notes",
                                        "assets": [
                                            { "name": "Glide-Dock-v0.4.7-Setup.exe" },
                                            { "name": "Glide-Dock-fonts-manifest.json" }
                                        ]
                                    },
                                    {
                                        "tag_ref": "refs/tags/v0.4.8-rc.1",
                                        "is_draft": false,
                                        "is_prerelease": true,
                                        "assets": []
                                    }
                                ]
                            }
                        }
                    }
                }
            })
        );
        let releases = parse_releases(ReleaseSource::Cnb, html.as_bytes()).unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag_name, "v0.4.7");
        assert_eq!(releases[0].body, "release notes");
        assert!(releases[0].has_asset("Glide-Dock-fonts-manifest.json"));
    }

    #[test]
    fn parses_github_wrapper_and_rejects_drafts() {
        let payload = serde_json::json!([
            {
                "tag_name": "v0.4.7",
                "draft": false,
                "prerelease": false,
                "body": "notes",
                "assets": [{ "name": "Glide-Dock-v0.4.7-Setup.exe" }]
            },
            {
                "tag_name": "v0.4.8",
                "draft": true,
                "prerelease": false,
                "assets": []
            }
        ]);
        let releases =
            parse_releases(ReleaseSource::Github, payload.to_string().as_bytes()).unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag_name, "v0.4.7");
    }
}
