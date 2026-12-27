//! Reads GitHub's latest release of Ditto Rust and tells whether it is
//! newer than the running version.

use serde::Deserialize;

/// GitHub's API for the newest published, non-prerelease release.
pub const LATEST_RELEASE_API: &str = "https://api.github.com/repos/ara-hwang/ditto/releases/latest";
/// Only release pages under this address are offered to the user.
pub const RELEASES_PAGE: &str = "https://github.com/ara-hwang/ditto/releases/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// The version without its leading `v`, such as `0.0.2`.
    pub version: String,
    /// The release's page on GitHub.
    pub url: String,
}

#[derive(Deserialize)]
struct LatestRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// `MAJOR.MINOR.PATCH`, with an optional leading `v`. A prerelease or
/// build suffix makes it unusable here.
fn parse_version(text: &str) -> Option<[u64; 3]> {
    let text = text.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    let mut parts = text.split('.');
    let version = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(version)
}

/// The release in GitHub's `releases/latest` answer, when it is a newer,
/// final version than `current` with a page on the Ditto repository.
pub fn newer_release(json: &str, current: &str) -> Option<Release> {
    let latest: LatestRelease = serde_json::from_str(json).ok()?;
    if latest.draft || latest.prerelease || !latest.html_url.starts_with(RELEASES_PAGE) {
        return None;
    }
    let version = parse_version(&latest.tag_name)?;
    (version > parse_version(current)?).then(|| Release {
        version: version.map(|part| part.to_string()).join("."),
        url: latest.html_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(tag: &str, url: &str) -> String {
        format!(r#"{{"tag_name":"{tag}","html_url":"{url}","draft":false,"prerelease":false}}"#)
    }

    #[test]
    fn versions_parse_with_or_without_a_v() {
        assert_eq!(parse_version("v0.0.1"), Some([0, 0, 1]));
        assert_eq!(parse_version("1.20.3"), Some([1, 20, 3]));
        assert_eq!(parse_version("v1.2"), None);
        assert_eq!(parse_version("v1.2.3-beta"), None);
        assert_eq!(parse_version("v1.2.3.4"), None);
    }

    #[test]
    fn offers_only_a_newer_release() {
        let url = "https://github.com/ara-hwang/ditto/releases/tag/v0.0.2";
        assert_eq!(
            newer_release(&answer("v0.0.2", url), "0.0.1"),
            Some(Release {
                version: "0.0.2".into(),
                url: url.into(),
            })
        );
        assert_eq!(newer_release(&answer("v0.0.2", url), "0.0.2"), None);
        assert_eq!(newer_release(&answer("v0.0.1", url), "0.0.2"), None);
        assert!(newer_release(&answer("v0.1.0", url), "0.0.9").is_some());
    }

    /// Dated versions (`YY.MMDD.R`, docs/releasing.md) follow the old numbers
    /// and then the calendar.
    #[test]
    fn dated_releases_follow_old_numbers_and_the_calendar() {
        let offered = |tag: &str, current: &str| {
            let url = format!("{RELEASES_PAGE}tag/{tag}");
            newer_release(&answer(tag, &url), current).map(|release| release.version)
        };
        // From the old numbers.
        assert_eq!(offered("v26.1227.1", "0.0.2"), Some("26.1227.1".into()));
        assert_eq!(offered("v0.0.3", "26.1227.1"), None);
        // Another release on the same day.
        assert!(offered("v26.1227.2", "26.1227.1").is_some());
        assert!(offered("v26.1227.10", "26.1227.9").is_some());
        assert_eq!(offered("v26.1227.1", "26.1227.1"), None);
        // A new year, and months without a leading zero.
        assert!(offered("v27.105.1", "26.1231.3").is_some());
        assert!(offered("v27.1001.1", "27.930.1").is_some());
        assert_eq!(offered("v27.930.1", "27.1001.1"), None);
    }

    #[test]
    fn ignores_other_pages_drafts_and_broken_answers() {
        assert_eq!(
            newer_release(&answer("v9.0.0", "https://example.com/ditto"), "0.0.1"),
            None
        );
        let prerelease = r#"{"tag_name":"v9.0.0","html_url":"https://github.com/ara-hwang/ditto/releases/tag/v9.0.0","prerelease":true}"#;
        assert_eq!(newer_release(prerelease, "0.0.1"), None);
        assert_eq!(newer_release("not json", "0.0.1"), None);
        assert_eq!(newer_release(r#"{"message":"Not Found"}"#, "0.0.1"), None);
    }
}
