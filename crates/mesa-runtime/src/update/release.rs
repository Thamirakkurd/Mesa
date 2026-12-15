//! Pure parsing helpers for GitHub Releases and `SHA256SUMS.txt`.
//!
//! No network access and no secret handling live here. A release is only
//! considered installable when it carries the running flavor's APK asset and
//! an explicit `mesa-version-code:` marker in its notes.

use serde_json::Value;

/// APK asset for the stable flavor (`com.thamir.mesa`).
pub const PROD_APK_NAME: &str = "mesa-arm64.apk";
/// Legacy APK asset of the retired side-by-side flavor (`com.thamir.mesa.dev`).
/// New releases publish only [`PROD_APK_NAME`]; this name is still read so an
/// old `.dev` install can recognise historical releases and is never offered
/// the production package.
pub const DEV_APK_NAME: &str = "mesa-dev-arm64.apk";
/// Checksum manifest asset published alongside the APKs.
pub const SUMS_NAME: &str = "SHA256SUMS.txt";

/// Asset name of the APK matching the running flavor.
pub fn apk_name_for(dev_flavor: bool) -> &'static str {
    if dev_flavor {
        DEV_APK_NAME
    } else {
        PROD_APK_NAME
    }
}

/// Non-secret metadata extracted from a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version_code: Option<u32>,
    pub body: String,
    /// Browser-download URL, safe to use without a token.
    pub apk_url: String,
    pub sums_url: String,
    /// API asset URLs; only these are used when a PAT is available.
    pub apk_api_url: String,
    pub sums_api_url: String,
    /// Legacy `mesa-dev-arm64.apk` browser URL (historical releases only).
    pub dev_apk_url: String,
    /// Legacy `mesa-dev-arm64.apk` API asset URL (historical releases only).
    pub dev_apk_api_url: String,
    pub draft: bool,
}

impl ReleaseInfo {
    /// Name of this flavor's APK: its [`SUMS_NAME`] entry and on-disk file.
    pub fn apk_name(&self, dev_flavor: bool) -> &'static str {
        apk_name_for(dev_flavor)
    }

    /// Browser-download URL for the flavor's APK (`""` when absent).
    pub fn apk_browser_url(&self, dev_flavor: bool) -> &str {
        if dev_flavor {
            &self.dev_apk_url
        } else {
            &self.apk_url
        }
    }

    /// API asset URL for the flavor's APK (`asset.url`, never the browser URL).
    pub fn apk_api_url_for(&self, dev_flavor: bool) -> &str {
        if dev_flavor {
            &self.dev_apk_api_url
        } else {
            &self.apk_api_url
        }
    }

    /// True when either URL form of this flavor's APK is present.
    pub fn has_apk(&self, dev_flavor: bool) -> bool {
        let browser = self.apk_browser_url(dev_flavor);
        let api = self.apk_api_url_for(dev_flavor);
        !browser.is_empty() || !api.is_empty()
    }

    /// True when a checksum manifest asset carries either URL form.
    pub fn has_sums(&self) -> bool {
        !self.sums_url.is_empty() || !self.sums_api_url.is_empty()
    }
}

/// Parse the JSON shape returned by the GitHub releases API.
pub fn parse_release(json: &Value) -> Option<ReleaseInfo> {
    let tag = json.get("tag_name")?.as_str()?.to_owned();
    let body = json
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let version_code = body.lines().find_map(|line| {
        line.trim()
            .strip_prefix("mesa-version-code:")
            .and_then(|value| value.trim().parse::<u32>().ok())
    });
    let mut apk_url = String::new();
    let mut sums_url = String::new();
    let mut apk_api_url = String::new();
    let mut sums_api_url = String::new();
    let mut dev_apk_url = String::new();
    let mut dev_apk_api_url = String::new();
    if let Some(assets) = json.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
            let url = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let api_url = asset.get("url").and_then(Value::as_str).unwrap_or("");
            match name {
                "mesa-arm64.apk" => {
                    apk_url = url.to_owned();
                    apk_api_url = api_url.to_owned();
                }
                "SHA256SUMS.txt" => {
                    sums_url = url.to_owned();
                    sums_api_url = api_url.to_owned();
                }
                "mesa-dev-arm64.apk" => {
                    dev_apk_url = url.to_owned();
                    dev_apk_api_url = api_url.to_owned();
                }
                _ => {}
            }
        }
    }
    Some(ReleaseInfo {
        tag,
        version_code,
        body,
        apk_url,
        sums_url,
        apk_api_url,
        sums_api_url,
        dev_apk_url,
        dev_apk_api_url,
        draft: json.get("draft").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Newest non-draft list entry carrying this flavor's APK, or `None`.
///
/// Entries without the flavor's APK are skipped: they cannot install here
/// even when newer. Drafts never install.
pub fn parse_release_list_for(json: &Value, dev_flavor: bool) -> Option<ReleaseInfo> {
    let entries = json.as_array()?;
    entries
        .iter()
        .filter(|entry| !entry.get("draft").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(parse_release)
        .find(|rel| rel.has_apk(dev_flavor))
}

/// True only for a release with a higher version code and this flavor's APK.
///
/// Checksums are verified when the release publishes them, so their absence
/// no longer disqualifies an otherwise usable release.
pub fn is_newer_for(current_code: u32, rel: &ReleaseInfo, dev_flavor: bool) -> bool {
    matches!(rel.version_code, Some(code) if code > current_code) && rel.has_apk(dev_flavor)
}

/// Stable-flavor convenience wrapper around [`is_newer_for`].
pub fn is_newer(current_code: u32, rel: &ReleaseInfo) -> bool {
    is_newer_for(current_code, rel, false)
}

/// Read the lowercase SHA-256 for `name` from a checksum manifest.
///
/// Accepts both GNU (`hash  name`) and BSD (`hash *name`) separators.
pub fn parse_sha256sums(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        let (hash, file) = if let Some((hash, file)) = line.split_once("  ") {
            (hash, file.trim_start())
        } else if let Some((hash, file)) = line.split_once(" *") {
            (hash, file)
        } else {
            continue;
        };
        if file != name || hash.len() != 64 {
            continue;
        }
        if hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Some(hash.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        apk_name_for, is_newer, is_newer_for, parse_release, parse_release_list_for,
        parse_sha256sums, ReleaseInfo, DEV_APK_NAME, PROD_APK_NAME,
    };

    fn current() -> ReleaseInfo {
        ReleaseInfo {
            tag: "v5.0.0".to_owned(),
            version_code: Some(1010),
            body: "mesa-version-code: 1010\nnotes".to_owned(),
            apk_url: "https://example.test/mesa-arm64.apk".to_owned(),
            sums_url: "https://example.test/SHA256SUMS.txt".to_owned(),
            apk_api_url: "https://api.github.com/repos/Thamirakkurd/Mesa/releases/assets/1"
                .to_owned(),
            sums_api_url: "https://api.github.com/repos/Thamirakkurd/Mesa/releases/assets/2"
                .to_owned(),
            dev_apk_url: "https://example.test/mesa-dev-arm64.apk".to_owned(),
            dev_apk_api_url: "https://api.github.com/assets/3".to_owned(),
            draft: false,
        }
    }

    #[test]
    fn parses_a_marked_release_and_its_assets() {
        let value = json!({
            "tag_name": "v5.0.0",
            "draft": false,
            "body": "mesa-version-code: 1010\nnew updater",
            "assets": [
                {
                    "name": "mesa-arm64.apk",
                    "browser_download_url": "https://x/mesa-arm64.apk",
                    "url": "https://api.github.com/assets/1"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://x/SHA256SUMS.txt",
                    "url": "https://api.github.com/assets/2"
                },
                {
                    "name": "mesa-dev-arm64.apk",
                    "browser_download_url": "https://x/mesa-dev-arm64.apk",
                    "url": "https://api.github.com/assets/3"
                },
                {"name": "other.txt", "browser_download_url": "https://x/other.txt"}
            ]
        });
        let info = parse_release(&value).expect("release");
        assert_eq!(info.tag, "v5.0.0");
        assert_eq!(info.version_code, Some(1010));
        assert_eq!(info.apk_url, "https://x/mesa-arm64.apk");
        assert_eq!(info.sums_url, "https://x/SHA256SUMS.txt");
        assert_eq!(info.apk_api_url, "https://api.github.com/assets/1");
        assert_eq!(info.sums_api_url, "https://api.github.com/assets/2");
        assert_eq!(info.dev_apk_url, "https://x/mesa-dev-arm64.apk");
        assert_eq!(info.dev_apk_api_url, "https://api.github.com/assets/3");
        assert!(!info.draft);
        assert!(is_newer(1009, &info));
        assert!(!is_newer(1010, &info));
        assert!(!is_newer(1011, &info));
        assert_eq!(apk_name_for(false), PROD_APK_NAME);
        assert_eq!(apk_name_for(true), DEV_APK_NAME);
        assert_eq!(info.apk_name(true), DEV_APK_NAME);
        assert!(info.has_sums());
    }

    #[test]
    fn legacy_releases_without_markers_are_never_newer() {
        let value = json!({
            "tag_name": "v4.0.0",
            "draft": false,
            "body": "Phase 2",
            "assets": [
                {
                    "name": "mesa-phase2-v4.0.0-arm64-v8a.apk",
                    "browser_download_url": "https://x/mesa-phase2-v4.0.0-arm64-v8a.apk"
                }
            ]
        });
        let info = parse_release(&value).expect("release");
        assert_eq!(info.version_code, None);
        assert!(info.apk_url.is_empty());
        assert!(info.apk_api_url.is_empty());
        assert!(info.dev_apk_url.is_empty());
        assert!(info.dev_apk_api_url.is_empty());
        assert!(!is_newer(4, &info));
        assert!(!is_newer(0, &info));
        let mut missing_assets = current();
        missing_assets.apk_url.clear();
        missing_assets.apk_api_url.clear();
        assert!(!is_newer(0, &missing_assets));
        // Checksums are verified when published but never gate usability.
        let mut no_sums = current();
        no_sums.sums_url.clear();
        no_sums.sums_api_url.clear();
        assert!(!no_sums.has_sums());
        assert!(is_newer(0, &no_sums));
    }

    #[test]
    fn release_list_skips_empty_draft_and_apk_less_entries() {
        assert_eq!(parse_release_list_for(&json!([]), false), None);
        let only_draft = json!([{
            "tag_name": "v9.9.9",
            "draft": true,
            "body": "mesa-version-code: 9999",
            "assets": [{"name": "mesa-arm64.apk", "url": "https://api.github.com/assets/1"}]
        }]);
        assert_eq!(parse_release_list_for(&only_draft, false), None);
        let apk_less = json!([{
            "tag_name": "v9.9.9",
            "draft": false,
            "body": "mesa-version-code: 9999",
            "assets": []
        }]);
        assert_eq!(parse_release_list_for(&apk_less, false), None);
    }

    #[test]
    fn release_list_returns_first_published_entry_with_flavor_apk() {
        let list = json!([
            {
                "tag_name": "v9.9.9",
                "draft": true,
                "body": "mesa-version-code: 9999",
                "assets": [{"name": "mesa-arm64.apk", "url": "https://api.github.com/assets/1"}]
            },
            {
                "tag_name": "v9.9.8",
                "draft": false,
                "body": "mesa-version-code: 9998",
                "assets": []
            },
            {
                "tag_name": "v9.9.7",
                "draft": false,
                "body": "mesa-version-code: 9997",
                "assets": [{"name": "mesa-arm64.apk", "url": "https://api.github.com/assets/2"}]
            }
        ]);
        let info = parse_release_list_for(&list, false).expect("published release");
        assert_eq!(info.tag, "v9.9.7");
        assert_eq!(info.version_code, Some(9997));
    }

    #[test]
    fn flavor_selection_picks_the_dev_apk_for_dev_installs() {
        let value = json!({
            "tag_name": "v5.0.0",
            "draft": false,
            "body": "mesa-version-code: 1010",
            "assets": [
                {
                    "name": "mesa-arm64.apk",
                    "browser_download_url": "https://x/mesa-arm64.apk",
                    "url": "https://api.github.com/assets/1"
                },
                {
                    "name": "mesa-dev-arm64.apk",
                    "browser_download_url": "https://x/mesa-dev-arm64.apk",
                    "url": "https://api.github.com/assets/3"
                }
            ]
        });
        let info = parse_release(&value).expect("release");
        assert_eq!(info.apk_browser_url(false), "https://x/mesa-arm64.apk");
        assert_eq!(
            info.apk_api_url_for(false),
            "https://api.github.com/assets/1"
        );
        assert_eq!(info.apk_browser_url(true), "https://x/mesa-dev-arm64.apk");
        assert_eq!(
            info.apk_api_url_for(true),
            "https://api.github.com/assets/3"
        );
        assert!(is_newer_for(1009, &info, true));
        let mut prod_only = info;
        prod_only.dev_apk_url.clear();
        prod_only.dev_apk_api_url.clear();
        assert!(!prod_only.has_apk(true));
        assert!(prod_only.has_apk(false));
        assert!(!is_newer_for(0, &prod_only, true));
        assert!(is_newer_for(0, &prod_only, false));
    }

    #[test]
    fn a_prod_only_release_is_never_offered_to_a_legacy_dev_install() {
        // Releases now carry only mesa-arm64.apk. A legacy `.dev` install must
        // not be moved onto the production package by the updater.
        let value = json!({
            "tag_name": "v6.0.0",
            "draft": false,
            "body": "mesa-version-code: 2000",
            "assets": [
                {
                    "name": "mesa-arm64.apk",
                    "browser_download_url": "https://x/mesa-arm64.apk",
                    "url": "https://api.github.com/assets/1"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://x/SHA256SUMS.txt",
                    "url": "https://api.github.com/assets/2"
                }
            ]
        });
        let info = parse_release(&value).expect("release");
        assert!(info.has_apk(false));
        assert!(!info.has_apk(true));
        assert!(is_newer_for(1, &info, false));
        assert!(!is_newer_for(1, &info, true));
        assert!(info.apk_browser_url(true).is_empty());
        assert!(parse_release_list_for(&json!([value]), true).is_none());
    }

    #[test]
    fn reads_checksums_with_both_separators() {
        let gnu = format!("{}  mesa-arm64.apk\n", "a".repeat(64));
        let bsd = format!("{} *mesa-arm64.apk\n", "b".repeat(64));
        assert_eq!(
            parse_sha256sums(&gnu, "mesa-arm64.apk"),
            Some("a".repeat(64))
        );
        assert_eq!(
            parse_sha256sums(&bsd, "mesa-arm64.apk"),
            Some("b".repeat(64))
        );
        assert_eq!(parse_sha256sums(&gnu, "other.apk"), None);
        assert_eq!(
            parse_sha256sums("deadbeef  mesa-arm64.apk", "mesa-arm64.apk"),
            None
        );
    }
}
