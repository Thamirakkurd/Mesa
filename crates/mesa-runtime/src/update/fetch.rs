//! GitHub Releases fetch, bounded APK download and checksum verification.
//!
//! The optional GitHub PAT (Device Login token or PAT from the vault) is sent
//! only to `api.github.com`, and never to a signed asset URL, an error string,
//! or a log line.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{redirect, Client, RequestBuilder};
use tokio::io::AsyncWriteExt;

use crate::resources::storage::check_room;
use crate::ubuntu::verify_sha256;

use super::release::{parse_release, parse_release_list_for, ReleaseInfo};

pub const REPO_API: &str = "https://api.github.com/repos/Thamirakkurd/Mesa";
const MAX_APK_BYTES: u64 = 200 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const UA: &str = "Mesa-Android";

/// Build the updater-only HTTP client.
///
/// GitHub asset downloads redirect from `api.github.com` to a signed
/// `objects.githubusercontent.com`/S3 URL. Forwarding the GitHub
/// `Authorization` header there makes the signer reject the request, so the
/// client uses a custom redirect policy: it follows at most
/// `MAX_REDIRECTS` hops and never follows an `https`→`http` downgrade.
/// reqwest itself removes sensitive headers (including `Authorization`) from
/// a request whose host or effective port changes before issuing the
/// redirected request, and `asset_get` additionally only ever attaches the
/// token to `api.github.com` URLs in the first place. The end-to-end
/// stripping behavior is pinned by `cross_origin_redirect_strips_authorization`.
pub fn build_update_client() -> Client {
    let policy = redirect::Policy::custom(|attempt| {
        let downgrade = attempt
            .previous()
            .last()
            .is_some_and(|previous| previous.scheme() == "https")
            && attempt.url().scheme() == "http";
        if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if downgrade {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .no_proxy()
        .redirect(policy)
        .build()
        .unwrap_or_else(|_| Client::new())
}

/// Result of a release lookup: a usable release, or no published releases.
#[derive(Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum ReleaseLookup {
    Found(ReleaseInfo),
    NoReleases,
}

/// Map a non-success status to a message that never contains the token.
fn status_error(code: u16, pat_present: bool) -> String {
    match code {
        401 | 403 => format!("HTTP {code} — GitHub PAT rejected or rate-limited"),
        404 if pat_present => {
            "HTTP 404 — check the GitHub PAT can read Thamirakkurd/Mesa".to_owned()
        }
        404 => "HTTP 404 — add a GitHub PAT in Git settings if repo is private".to_owned(),
        other => format!("HTTP {other}"),
    }
}

/// Metadata request used by both release endpoints; identical headers.
fn api_get(client: &Client, url: &str, pat: Option<&str>) -> RequestBuilder {
    let mut request = client
        .get(url)
        .header("user-agent", UA)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28");
    if let Some(token) = pat.filter(|value| !value.is_empty()) {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request
}

/// Asset request: the token is attached only for API-hosted assets, because
/// reqwest drops `Authorization` on a cross-host redirect to a signed URL.
fn asset_get(client: &Client, url: &str, pat: Option<&str>) -> RequestBuilder {
    let mut request = client
        .get(url)
        .header("user-agent", UA)
        .header("accept", "application/octet-stream");
    let api_asset = url.starts_with("https://api.github.com/");
    if let Some(token) = pat.filter(|value| api_asset && !value.is_empty()) {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request
}

/// Byte cap for the checksum manifest: a few dozen asset lines.
const MAX_SUMS_BYTES: usize = 256 * 1024;

/// Fetch the checksum manifest from a release asset URL, capped at
/// [`MAX_SUMS_BYTES`] so a hostile or mis-stated asset cannot exhaust
/// memory while parsing.
pub async fn fetch_sums(client: &Client, url: &str, pat: Option<&str>) -> Result<String, String> {
    let mut response = asset_get(client, url, pat)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if body.len() + chunk.len() > MAX_SUMS_BYTES {
            return Err("SHA256SUMS.txt is larger than 256 KiB".to_owned());
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| "SHA256SUMS.txt is not valid UTF-8".to_owned())
}

/// Look up the newest published release carrying this flavor's APK.
///
/// Falls back to the release list when `/releases/latest` returns 404
/// (prerelease-only or private repo edge cases) and when the latest release
/// has no APK for the running flavor.
pub async fn fetch_release(
    client: &Client,
    api_base: &str,
    pat: Option<&str>,
    dev_flavor: bool,
) -> Result<ReleaseLookup, String> {
    let pat_present = pat.is_some_and(|value| !value.is_empty());
    let latest = format!("{api_base}/releases/latest");
    let response = api_get(client, &latest, pat)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status().as_u16();
    if status == 404 {
        return fetch_release_list(client, api_base, pat, pat_present, dev_flavor).await;
    }
    if !response.status().is_success() {
        return Err(status_error(status, pat_present));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|err| err.without_url().to_string())?;
    match parse_release(&value) {
        Some(rel) if rel.has_apk(dev_flavor) => Ok(ReleaseLookup::Found(rel)),
        Some(_) => fetch_release_list(client, api_base, pat, pat_present, dev_flavor).await,
        None => Err("latest release has no usable metadata".to_owned()),
    }
}

/// Fallback for private or unpublished repos: scan the newest releases for
/// the first non-draft entry carrying this flavor's APK.
async fn fetch_release_list(
    client: &Client,
    api_base: &str,
    pat: Option<&str>,
    pat_present: bool,
    dev_flavor: bool,
) -> Result<ReleaseLookup, String> {
    let url = format!("{api_base}/releases?per_page=10");
    let response = api_get(client, &url, pat)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status().as_u16();
    if !response.status().is_success() {
        return Err(status_error(status, pat_present));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|err| err.without_url().to_string())?;
    match parse_release_list_for(&value, dev_flavor) {
        Some(rel) => Ok(ReleaseLookup::Found(rel)),
        None => Ok(ReleaseLookup::NoReleases),
    }
}

/// Stream an APK to `<dest>.part`, enforcing a size cap, then rename it.
///
/// `progress` receives `(bytes_done, bytes_total)`; the total may be zero when
/// the server omits `Content-Length`.
pub async fn download_apk<F>(
    client: &Client,
    url: &str,
    pat: Option<&str>,
    dest: &Path,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64) + Send,
{
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|err| err.to_string())?;
    }
    let mut response = asset_get(client, url, pat)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let total = response.content_length().unwrap_or(0);
    // The app is installed next to the file, and the old one is still there.
    check_room(dest.parent().unwrap_or(dest), total * 3)?;
    if total > MAX_APK_BYTES {
        return Err("APK exceeds the 200 MiB limit".to_owned());
    }
    let part = PathBuf::from(format!("{}.part", dest.to_string_lossy()));
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|err| err.to_string())?;
    let mut done = 0_u64;
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|err| err.without_url().to_string())?;
        let Some(chunk) = chunk else { break };
        done = done.saturating_add(chunk.len() as u64);
        if done > MAX_APK_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err("APK exceeds the 200 MiB limit".to_owned());
        }
        file.write_all(&chunk)
            .await
            .map_err(|err| err.to_string())?;
        progress(done, total);
    }
    file.flush().await.map_err(|err| err.to_string())?;
    drop(file);
    tokio::fs::rename(&part, dest)
        .await
        .map_err(|err| err.to_string())?;
    Ok(())
}

/// Verify the downloaded file, deleting it on a mismatch or read failure.
pub async fn verify(dest: &Path, expected: &str) -> Result<(), String> {
    let path = dest.to_path_buf();
    let expected = expected.to_owned();
    let result = tokio::task::spawn_blocking(move || verify_sha256(&path, &expected)).await;
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => {
            let _ = tokio::fs::remove_file(dest).await;
            Err(err)
        }
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use reqwest::Client;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::{api_get, asset_get, build_update_client, fetch_release, ReleaseLookup};

    const ONE_RELEASE: &str = r#"[{
        "tag_name": "v9.9.9",
        "draft": false,
        "body": "mesa-version-code: 9999",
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
    }]"#;

    const LIST_RELEASES: &str = r#"[
        {
            "tag_name": "v10.0.0",
            "draft": true,
            "body": "mesa-version-code: 10000",
            "assets": [
                {
                    "name": "mesa-dev-arm64.apk",
                    "browser_download_url": "https://x/mesa-dev-arm64.apk",
                    "url": "https://api.github.com/assets/9"
                }
            ]
        },
        {
            "tag_name": "v9.9.9",
            "draft": false,
            "body": "mesa-version-code: 9999",
            "assets": [
                {
                    "name": "mesa-arm64.apk",
                    "browser_download_url": "https://x/mesa-arm64.apk",
                    "url": "https://api.github.com/assets/1"
                }
            ]
        },
        {
            "tag_name": "v9.9.8",
            "draft": false,
            "body": "mesa-version-code: 9998",
            "assets": [
                {
                    "name": "mesa-dev-arm64.apk",
                    "browser_download_url": "https://x/mesa-dev-arm64.apk",
                    "url": "https://api.github.com/assets/3"
                }
            ]
        }
    ]"#;

    const LATEST_PROD_ONLY: &str = r#"{
        "tag_name": "v9.9.9",
        "draft": false,
        "body": "mesa-version-code: 9999",
        "assets": [
            {
                "name": "mesa-arm64.apk",
                "browser_download_url": "https://x/mesa-arm64.apk",
                "url": "https://api.github.com/assets/1"
            }
        ]
    }"#;

    /// Local HTTP stub: matching route, or 404 with an empty body.
    async fn stub(routes: Vec<(&'static str, u16, &'static str)>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let routes = routes.clone();
                tokio::spawn(async move { serve(&mut socket, &routes).await });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    /// Read one request and answer it without any external network.
    async fn serve(socket: &mut TcpStream, routes: &[(&'static str, u16, &'static str)]) {
        let mut buffer = Vec::new();
        let mut byte = [0_u8; 1];
        while !buffer.ends_with(b"\r\n\r\n") {
            if buffer.len() >= 16 * 1024 || socket.read(&mut byte).await.unwrap_or(0) == 0 {
                return;
            }
            buffer.push(byte[0]);
        }
        let path = String::from_utf8_lossy(&buffer)
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .to_owned();
        let (code, body) = routes
            .iter()
            .find(|(route, _, _)| *route == path)
            .map(|(_, code, body)| (*code, *body))
            .unwrap_or((404, ""));
        let header = format!(
            concat!(
                "HTTP/1.1 {} X\r\n",
                "Content-Type: application/json\r\n",
                "Content-Length: {}\r\n",
                "Connection: close\r\n\r\n",
            ),
            code,
            body.len(),
        );
        let _ = socket.write_all(header.as_bytes()).await;
        let _ = socket.write_all(body.as_bytes()).await;
        let _ = socket.shutdown().await;
    }

    #[tokio::test]
    async fn falls_back_to_release_list_on_404() {
        let base = stub(vec![
            ("/releases/latest", 404, ""),
            ("/releases?per_page=10", 200, ONE_RELEASE),
        ])
        .await;
        let result = fetch_release(&build_update_client(), &base, None, false)
            .await
            .expect("release found");
        match result {
            ReleaseLookup::Found(rel) => {
                assert_eq!(rel.tag, "v9.9.9");
                assert_eq!(rel.version_code, Some(9999));
                assert_eq!(rel.apk_api_url, "https://api.github.com/assets/1");
            }
            ReleaseLookup::NoReleases => panic!("expected a published release"),
        }
    }

    #[tokio::test]
    async fn double_404_without_pat_asks_for_one() {
        let base = stub(vec![
            ("/releases/latest", 404, ""),
            ("/releases?per_page=10", 404, ""),
        ])
        .await;
        let err = fetch_release(&build_update_client(), &base, None, false)
            .await
            .expect_err("404 is an error");
        assert!(err.contains("add a GitHub PAT"), "{err}");
    }

    #[tokio::test]
    async fn empty_release_list_is_no_releases() {
        let base = stub(vec![
            ("/releases/latest", 404, ""),
            ("/releases?per_page=10", 200, "[]"),
        ])
        .await;
        let result = fetch_release(&build_update_client(), &base, None, false)
            .await
            .expect("lookup completed");
        assert_eq!(result, ReleaseLookup::NoReleases);
    }

    #[tokio::test]
    async fn asset_get_only_sends_pat_to_api_host() {
        let signed = asset_get(
            &Client::new(),
            "https://objects.example.test/mesa-arm64.apk",
            Some("secret-pat"),
        )
        .build()
        .expect("build");
        assert!(signed.headers().get("authorization").is_none());
        assert_eq!(signed.headers()["user-agent"], "Mesa-Android");
        assert_eq!(signed.headers()["accept"], "application/octet-stream");

        let api = asset_get(
            &Client::new(),
            "https://api.github.com/repos/Thamirakkurd/Mesa/releases/assets/1",
            Some("secret-pat"),
        )
        .build()
        .expect("build");
        assert!(api.headers().get("authorization").is_some());
        assert_eq!(api.headers()["user-agent"], "Mesa-Android");
        assert_eq!(api.headers()["accept"], "application/octet-stream");

        let metadata = api_get(
            &Client::new(),
            "https://api.github.com/repos/Thamirakkurd/Mesa/releases/latest",
            Some("secret-pat"),
        )
        .build()
        .expect("build");
        assert_eq!(metadata.headers()["user-agent"], "Mesa-Android");
        assert_eq!(metadata.headers()["accept"], "application/vnd.github+json");
        assert_eq!(metadata.headers()["authorization"], "Bearer secret-pat");
    }

    #[tokio::test]
    async fn release_list_fallback_skips_drafts_and_picks_flavor_apk() {
        let base = stub(vec![
            ("/releases/latest", 404, ""),
            ("/releases?per_page=10", 200, LIST_RELEASES),
        ])
        .await;
        let prod = fetch_release(&build_update_client(), &base, None, false)
            .await
            .expect("prod release");
        match prod {
            ReleaseLookup::Found(rel) => {
                assert_eq!(rel.tag, "v9.9.9");
                assert_eq!(rel.apk_api_url, "https://api.github.com/assets/1");
            }
            ReleaseLookup::NoReleases => panic!("expected the prod release"),
        }
        let dev = fetch_release(&build_update_client(), &base, None, true)
            .await
            .expect("dev release");
        match dev {
            ReleaseLookup::Found(rel) => {
                assert_eq!(rel.tag, "v9.9.8");
                assert_eq!(rel.dev_apk_api_url, "https://api.github.com/assets/3");
            }
            ReleaseLookup::NoReleases => panic!("expected the dev release"),
        }
    }

    #[tokio::test]
    async fn latest_without_flavor_apk_falls_back_to_release_list() {
        let base = stub(vec![
            ("/releases/latest", 200, LATEST_PROD_ONLY),
            ("/releases?per_page=10", 200, LIST_RELEASES),
        ])
        .await;
        let dev = fetch_release(&build_update_client(), &base, None, true)
            .await
            .expect("dev fallback");
        match dev {
            ReleaseLookup::Found(rel) => assert_eq!(rel.tag, "v9.9.8"),
            ReleaseLookup::NoReleases => panic!("expected the dev release"),
        }
        let prod = fetch_release(&build_update_client(), &base, None, false)
            .await
            .expect("prod latest");
        match prod {
            ReleaseLookup::Found(rel) => assert_eq!(rel.tag, "v9.9.9"),
            ReleaseLookup::NoReleases => panic!("expected the prod release"),
        }
    }

    /// HTTP stub recording raw requests; `respond(path)` yields
    /// `(status, location, body)` with an empty location meaning no redirect.
    async fn heard_server<F>(respond: F) -> (String, Arc<Mutex<Vec<String>>>)
    where
        F: Fn(&str) -> (u16, String, String) + Send + Sync + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let respond = Arc::new(respond);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let recorded = Arc::clone(&recorded);
                let respond = Arc::clone(&respond);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut byte = [0_u8; 1];
                    while !buffer.ends_with(b"\r\n\r\n") {
                        if buffer.len() >= 16 * 1024
                            || socket.read(&mut byte).await.unwrap_or(0) == 0
                        {
                            return;
                        }
                        buffer.push(byte[0]);
                    }
                    let raw = String::from_utf8_lossy(&buffer).into_owned();
                    let path = raw.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    recorded.lock().expect("recorded").push(raw);
                    let (code, location, body) = respond(&path);
                    let location = if location.is_empty() {
                        String::new()
                    } else {
                        format!("Location: {location}\r\n")
                    };
                    let header = format!(
                        concat!(
                            "HTTP/1.1 {} X\r\n",
                            "{}Content-Length: {}\r\n",
                            "Connection: close\r\n\r\n",
                        ),
                        code,
                        location,
                        body.len(),
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(body.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://127.0.0.1:{port}"), seen)
    }

    #[tokio::test]
    async fn cross_origin_redirect_strips_authorization() {
        let (signed_base, signed_seen) =
            heard_server(|_| (200, String::new(), "signed-bytes".to_owned())).await;
        let (api_base, api_seen) = heard_server(move |path| {
            if path == "/asset" {
                (302, format!("{signed_base}/asset"), String::new())
            } else if path == "/same" {
                (302, "/final".to_owned(), String::new())
            } else {
                (200, String::new(), "same-bytes".to_owned())
            }
        })
        .await;
        let client = build_update_client();
        let cross = client
            .get(format!("{api_base}/asset"))
            .header("authorization", "Bearer secret-token")
            .header("accept", "application/octet-stream")
            .send()
            .await
            .expect("cross-origin redirect resolves");
        assert_eq!(cross.text().await.expect("signed body"), "signed-bytes");
        let same = client
            .get(format!("{api_base}/same"))
            .header("authorization", "Bearer secret-token")
            .send()
            .await
            .expect("same-origin redirect resolves");
        assert_eq!(same.text().await.expect("same body"), "same-bytes");

        let token = "authorization: bearer secret-token";
        let api_requests = api_seen.lock().expect("api requests");
        assert!(
            api_requests
                .iter()
                .any(|raw| raw.to_lowercase().contains(token)),
            "the token reaches the API host first"
        );
        let same_final = api_requests.last().expect("same-origin final request");
        assert!(
            same_final.to_lowercase().contains(token),
            "same-origin redirects keep the token"
        );
        let signed_requests = signed_seen.lock().expect("signed requests");
        let signed_raw = signed_requests
            .first()
            .expect("signed request")
            .to_lowercase();
        assert!(
            !signed_raw.contains("authorization"),
            "cross-origin redirects must not forward the token"
        );
        assert!(!signed_raw.contains("secret-token"));
    }

    #[tokio::test]
    async fn verify_deletes_mismatched_download() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("mesa-arm64.apk");
        std::fs::write(&dest, b"tampered").expect("seed");
        let result = super::verify(&dest, &"0".repeat(64)).await;
        assert!(result.is_err(), "checksum mismatch must fail");
        assert!(!dest.exists(), "mismatched download must be deleted");
    }

    #[tokio::test]
    async fn verify_accepts_matching_download() {
        use sha2::{Digest, Sha256};

        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("mesa-arm64.apk");
        std::fs::write(&dest, b"good-bytes").expect("seed");
        let expected = format!("{:x}", Sha256::digest(b"good-bytes"));
        super::verify(&dest, &expected)
            .await
            .expect("matching checksum verifies");
        assert!(dest.exists(), "matching download is kept");
    }
}
