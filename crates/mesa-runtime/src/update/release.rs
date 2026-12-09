//! Pure parsing helpers for GitHub Releases and `SHA256SUMS.txt`.
//!
//! No network access and no secret handling live here. A release is only
//! considered installable when it carries both expected assets and an explicit
//! `mesa-version-code:` marker in its notes.

use serde_json::Value;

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
    /// Optional side-by-side `mesa-dev-arm64.apk` browser URL.
    pub dev_apk_url: String,
    /// Optional side-by-side `mesa-dev-arm64.apk` API asset URL.
    pub dev_apk_api_url: String,
    pub draft: bool,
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

/// First non-draft entry of a release list, or `None` if there is none.
pub fn parse_release_list(json: &Value) -> Option<ReleaseInfo> {
    let entries = json.as_array()?;
    entries
        .iter()
        .filter(|entry| !entry.get("draft").and_then(Value::as_bool).unwrap_or(false))
        .find_map(parse_release)
}

/// True only for a release with a higher version code and both assets.
pub fn is_newer(current_code: u32, rel: &ReleaseInfo) -> bool {
    matches!(rel.version_code, Some(code) if code > current_code)
        && !rel.apk_url.is_empty()
        && !rel.sums_url.is_empty()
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

    use super::{is_newer, parse_release, parse_release_list, parse_sha256sums, ReleaseInfo};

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
        missing_assets.sums_url.clear();
        assert!(!is_newer(0, &missing_assets));
    }

    #[test]
    fn release_list_skips_empty_and_draft_entries() {
        assert_eq!(parse_release_list(&json!([])), None);
        let only_draft = json!([{
            "tag_name": "v9.9.9",
            "draft": true,
            "body": "mesa-version-code: 9999",
            "assets": []
        }]);
        assert_eq!(parse_release_list(&only_draft), None);
    }

    #[test]
    fn release_list_returns_the_first_published_entry() {
        let list = json!([{
            "tag_name": "v9.9.9",
            "draft": false,
            "body": "mesa-version-code: 9999",
            "assets": []
        }]);
        let info = parse_release_list(&list).expect("published release");
        assert_eq!(info.tag, "v9.9.9");
        assert_eq!(info.version_code, Some(9999));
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
