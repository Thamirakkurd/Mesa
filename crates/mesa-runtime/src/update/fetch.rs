//! GitHub Releases fetch, bounded APK download and checksum verification.
//!
//! The optional GitHub PAT is sent only to `api.github.com`, and never to a
//! signed asset URL, an error string, or a log line.

use std::path::{Path, PathBuf};

use reqwest::{Client, RequestBuilder};
use tokio::io::AsyncWriteExt;

use crate::ubuntu::verify_sha256;

use super::release::{parse_release, parse_release_list, ReleaseInfo};

pub const REPO_API: &str = "https://api.github.com/repos/Thamirakkurd/Mesa";
const MAX_APK_BYTES: u64 = 200 * 1024 * 1024;
const UA: &str = "mesa-android/0.1";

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

/// Fetch the checksum manifest from a release asset URL.
pub async fn fetch_sums(client: &Client, url: &str, pat: Option<&str>) -> Result<String, String> {
    let response = asset_get(client, url, pat)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    response
        .text()
        .await
        .map_err(|err| err.without_url().to_string())
}

/// Look up the newest published release, falling back to the release list when
/// `/releases/latest` is unavailable (unpublished repo, no default release).
pub async fn fetch_release(
    client: &Client,
    api_base: &str,
    pat: Option<&str>,
) -> Result<ReleaseLookup, String> {
    let pat_present = pat.is_some_and(|value| !value.is_empty());
    let latest = format!("{api_base}/releases/latest");
    let response = api_get(client, &latest, pat)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status().as_u16();
    if status == 404 {
        return fetch_release_list(client, api_base, pat, pat_present).await;
    }
    if !response.status().is_success() {
        return Err(status_error(status, pat_present));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|err| err.without_url().to_string())?;
    parse_release(&value)
        .map(ReleaseLookup::Found)
        .ok_or_else(|| "latest release has no usable metadata".to_owned())
}

/// Fallback for private or unpublished repos: list the newest release.
async fn fetch_release_list(
    client: &Client,
    api_base: &str,
    pat: Option<&str>,
    pat_present: bool,
) -> Result<ReleaseLookup, String> {
    let url = format!("{api_base}/releases?per_page=1");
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
    match parse_release_list(&value) {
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
    use reqwest::Client;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::{asset_get, fetch_release, ReleaseLookup};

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
            ("/releases?per_page=1", 200, ONE_RELEASE),
        ])
        .await;
        let result = fetch_release(&Client::new(), &base, None)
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
            ("/releases?per_page=1", 404, ""),
        ])
        .await;
        let err = fetch_release(&Client::new(), &base, None)
            .await
            .expect_err("404 is an error");
        assert!(err.contains("add a GitHub PAT"), "{err}");
    }

    #[tokio::test]
    async fn empty_release_list_is_no_releases() {
        let base = stub(vec![
            ("/releases/latest", 404, ""),
            ("/releases?per_page=1", 200, "[]"),
        ])
        .await;
        let result = fetch_release(&Client::new(), &base, None)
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

        let api = asset_get(
            &Client::new(),
            "https://api.github.com/repos/Thamirakkurd/Mesa/releases/assets/1",
            Some("secret-pat"),
        )
        .build()
        .expect("build");
        assert!(api.headers().get("authorization").is_some());
    }
}
