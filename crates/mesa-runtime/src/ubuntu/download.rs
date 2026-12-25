//! Resumable HTTPS download of the official Ubuntu Base ARM64 tarball.
//!
//! Only non-secret progress, checksums and filenames are handled here. Every
//! byte appended to the `.part` file is verified against the published SHA256
//! before the file is promoted to its final name.

use std::fs::{self, File};
use std::io::{Read, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::CONTENT_RANGE;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::state::{decide_staging, pick_ubuntu_entry, StagingPlan};

/// A server can be busy for a moment. A download begins anew after each of these.
pub const PAUSES: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(6),
    Duration::from_secs(12),
];

/// Small checkpoint written next to the `.part` file after every flush.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Checkpoint {
    version: String,
    sha256: String,
}

fn sibling(archive: &Path, suffix: &str) -> PathBuf {
    let mut name = archive.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn part_path(archive: &Path) -> PathBuf {
    sibling(archive, ".part")
}

fn meta_path(archive: &Path) -> PathBuf {
    sibling(archive, ".meta")
}

/// Delete an archive that is unpacked, and what was noted about it.
pub fn forget_download(archive: &Path) {
    for file in [archive.to_owned(), meta_path(archive)] {
        if let Err(err) = fs::remove_file(&file) {
            log::debug!("{} was not deleted: {err}", file.display());
        }
    }
}

/// Choose a restart/resume strategy for a partial download.
fn generate_range_plan(
    part_len: u64,
    meta: Option<&Checkpoint>,
    version: &str,
    expected_sha: &str,
    range_accepted: bool,
    total: u64,
) -> StagingPlan {
    let meta_sha = meta
        .filter(|checkpoint| checkpoint.version == version)
        .map(|checkpoint| checkpoint.sha256.as_str())
        .unwrap_or("");
    decide_staging(part_len, expected_sha, meta_sha, range_accepted, total)
}

/// Persist the expected checksum after a successful flush.
fn checkpoint_meta(path: &Path, version: &str, sha256: &str) -> Result<(), String> {
    let meta = Checkpoint {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
    };
    let json = serde_json::to_string(&meta).map_err(|err| err.to_string())?;
    fs::write(path, json).map_err(|err| err.to_string())
}

/// Read a checkpoint, ignoring a corrupt or outdated file.
fn load_meta(path: &Path, version: &str) -> Option<Checkpoint> {
    let text = fs::read_to_string(path).ok()?;
    let meta: Checkpoint = serde_json::from_str(&text).ok()?;
    (meta.version == version).then_some(meta)
}

/// Hash a file off the async runtime: a ~30 MB tarball read blocks for tens
/// of milliseconds and would stall every other task on the worker thread.
pub async fn verify_sha256_async(path: &Path, expected: &str) -> Result<(), String> {
    let path = path.to_path_buf();
    let expected = expected.to_owned();
    tokio::task::spawn_blocking(move || verify_sha256(&path, &expected))
        .await
        .map_err(|err| err.to_string())?
}

/// Stream a file through SHA-256 without loading it into memory.
pub fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
    let mut file = File::open(path).map_err(|err| err.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|err| err.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = format!("{:x}", hasher.finalize());
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "checksum mismatch: expected {expected}, got {actual}"
        ))
    }
}

/// Read the latest Ubuntu Base arm64 filename and checksum from `SHA256SUMS`.
pub(super) async fn ubuntu_manifest(
    client: &Client,
    base: &str,
) -> Result<(String, String), String> {
    let url = format!("{}/SHA256SUMS", base.trim_end_matches('/'));
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if !response.status().is_success() {
        return Err(format!("SHA256SUMS HTTP {}", response.status().as_u16()));
    }
    let text = response.text().await.map_err(|err| err.to_string())?;
    pick_ubuntu_entry(&text).ok_or_else(|| "no Ubuntu Base arm64 entry in SHA256SUMS".to_owned())
}

/// Best-effort total size; a zero means "use the GET content length".
async fn remote_size(client: &Client, url: &str) -> u64 {
    match client.head(url).send().await {
        Ok(response) if response.status().is_success() => response.content_length().unwrap_or(0),
        _ => 0,
    }
}

/// Download and verify a single URL, resuming a prior `.part` when possible.
pub async fn download_with_resume<F>(
    client: &Client,
    url: &str,
    archive: &Path,
    sha256: &str,
    version: &str,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    let part = part_path(archive);
    let meta = meta_path(archive);
    let remote_total = remote_size(client, url).await;
    let part_len = fs::metadata(&part).map(|info| info.len()).unwrap_or(0);
    let plan = generate_range_plan(
        part_len,
        load_meta(&meta, version).as_ref(),
        version,
        sha256,
        true,
        remote_total,
    );
    let mut from = match plan {
        StagingPlan::Restart => {
            let _ = fs::remove_file(&part);
            0
        }
        StagingPlan::Resume { from } => from,
        StagingPlan::VerifyOnly => part_len,
    };

    if plan != StagingPlan::VerifyOnly {
        fetch(
            client,
            url,
            &part,
            &meta,
            sha256,
            version,
            &mut from,
            remote_total,
            &mut progress,
        )
        .await?;
    }
    verify_sha256_async(&part, sha256).await?;
    let _ = checkpoint_meta(&meta, version, sha256);
    fs::rename(&part, archive).map_err(|err| err.to_string())
}

/// Stream the response into `.part`, tolerating a server that ignores Range.
#[allow(clippy::too_many_arguments)]
async fn fetch<F>(
    client: &Client,
    url: &str,
    part: &Path,
    meta: &Path,
    sha256: &str,
    version: &str,
    from: &mut u64,
    remote_total: u64,
    progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    let mut request = client.get(url);
    if *from > 0 {
        request = request.header("Range", format!("bytes={}-", *from));
    }
    let mut response = request.send().await.map_err(|err| err.to_string())?;
    if *from > 0 && response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = fs::remove_file(part);
        *from = 0;
        response = client
            .get(url)
            .send()
            .await
            .map_err(|err| err.to_string())?;
    }
    if !response.status().is_success() {
        return Err(format!("download HTTP {}", response.status().as_u16()));
    }
    if *from > 0 && response.status() == StatusCode::OK {
        let _ = fs::remove_file(part);
        *from = 0;
    }
    if *from > 0 {
        let range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| "server did not confirm the byte range".to_owned())?;
        let expected_range = format!("bytes {}-", *from);
        if !range.starts_with(&expected_range) {
            return Err("server returned a different byte range".to_owned());
        }
    }
    let total = if remote_total > 0 {
        remote_total
    } else {
        response.content_length().unwrap_or(0)
    };
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(*from == 0)
        .open(part)
        .await
        .map_err(|err| err.to_string())?;
    file.seek(SeekFrom::Start(*from))
        .await
        .map_err(|err| err.to_string())?;
    // Persist the resume checkpoint before streaming the first chunk: an
    // interrupted download must be able to continue from the partial bytes.
    let _ = checkpoint_meta(meta, version, sha256);
    let mut done = *from;
    while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
        file.write_all(&chunk)
            .await
            .map_err(|err| err.to_string())?;
        done = done.saturating_add(chunk.len() as u64);
        progress(done, total);
    }
    file.flush().await.map_err(|err| err.to_string())?;
    file.sync_all().await.map_err(|err| err.to_string())?;
    Ok(())
}

/// Resolve, download and verify the newest Ubuntu Base tarball.
pub(super) async fn download_ubuntu<F>(
    client: &Client,
    base: &str,
    archive: &Path,
    version: &str,
    mut progress: F,
) -> Result<String, String>
where
    F: FnMut(u64, u64),
{
    let mut pauses = PAUSES.into_iter();
    loop {
        match download_once(client, base, archive, version, &mut progress).await {
            Ok(file) => return Ok(file),
            Err(err) => log::warn!("Ubuntu's download: {err}"),
        }
        let pause = pauses.next();
        let pause = pause.ok_or("Ubuntu could not be downloaded. Is the phone online?")?;
        tokio::time::sleep(pause).await;
    }
}

async fn download_once<F>(
    client: &Client,
    base: &str,
    archive: &Path,
    version: &str,
    progress: F,
) -> Result<String, String>
where
    F: FnMut(u64, u64),
{
    let (sha256, file) = ubuntu_manifest(client, base).await?;
    if archive.exists() && verify_sha256_async(archive, &sha256).await.is_ok() {
        return Ok(file);
    }
    let url = format!("{}/{}", base.trim_end_matches('/'), file);
    download_with_resume(client, &url, archive, &sha256, version, progress).await?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use sha2::Digest;

    use super::{generate_range_plan, meta_path, part_path, verify_sha256, Checkpoint};
    use crate::ubuntu::state::StagingPlan;

    #[test]
    fn range_plan_tracks_metadata_and_range_support() {
        let checkpoint = Checkpoint {
            version: "24.04".to_owned(),
            sha256: "abc".to_owned(),
        };
        assert_eq!(
            generate_range_plan(10, Some(&checkpoint), "24.04", "abc", true, 100),
            StagingPlan::Resume { from: 10 }
        );
        assert_eq!(
            generate_range_plan(10, Some(&checkpoint), "22.04", "abc", true, 100),
            StagingPlan::Restart
        );
        assert_eq!(
            generate_range_plan(100, Some(&checkpoint), "24.04", "abc", true, 100),
            StagingPlan::VerifyOnly
        );
        let part = part_path(Path::new("/tmp/ubuntu.tar.gz"));
        let meta = meta_path(Path::new("/tmp/ubuntu.tar.gz"));
        assert_eq!(part.to_str().unwrap(), "/tmp/ubuntu.tar.gz.part");
        assert_eq!(meta.to_str().unwrap(), "/tmp/ubuntu.tar.gz.meta");
    }

    #[test]
    fn checksum_is_verified_over_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        std::fs::write(&path, b"hello").unwrap();
        let sha = format!("{:x}", sha2::Sha256::digest(b"hello"));
        assert!(verify_sha256(&path, &sha).is_ok());
        assert!(verify_sha256(&path, &"0".repeat(64)).is_err());
    }
}
