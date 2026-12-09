//! GitHub Releases fetch, bounded APK download and checksum verification.
//!
//! The optional GitHub PAT is used only on the metadata request, never on the
//! asset download, and never included in an error string or a log line.

use std::path::{Path, PathBuf};

use reqwest::Client;
use tokio::io::AsyncWriteExt;

use crate::ubuntu::verify_sha256;

use super::release::{parse_release, ReleaseInfo};

const API_URL: &str = "https://api.github.com/repos/Thamirakkurd/Mesa/releases/latest";
const MAX_APK_BYTES: u64 = 200 * 1024 * 1024;
const UA: &str = "mesa-android/0.1";

/// Fetch the checksum manifest from a release asset URL.
pub async fn fetch_sums(client: &Client, url: &str) -> Result<String, String> {
    let response = client
        .get(url)
        .header("user-agent", UA)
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

/// Fetch and parse the latest release. `pat` is added only when non-empty.
pub async fn fetch_latest(client: &Client, pat: Option<&str>) -> Result<ReleaseInfo, String> {
    let mut request = client
        .get(API_URL)
        .header("user-agent", UA)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28");
    if let Some(token) = pat.filter(|value| !value.is_empty()) {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = request
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|err| err.without_url().to_string())?;
    parse_release(&value).ok_or_else(|| "latest release has no usable metadata".to_owned())
}

/// Stream an APK to `<dest>.part`, enforcing a size cap, then rename it.
///
/// `progress` receives `(bytes_done, bytes_total)`; the total may be zero when
/// the server omits `Content-Length`.
pub async fn download_apk<F>(
    client: &Client,
    url: &str,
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
    let mut response = client
        .get(url)
        .header("user-agent", UA)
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
