//! Ubuntu Base ARM64 bootstrap in the app-private data directory.
//!
//! Nothing here logs URLs with credentials or token material. Progress frames
//! carry byte counts, stage names and a version only.

mod download;
mod fixups;
mod guest_net;
pub mod links;
mod next;
mod state;

use std::path::{Path, PathBuf};
use std::time::Duration;

use mesa_proto::{RootfsProgress, RootfsStage};
use reqwest::Client;

use crate::rootfs::{extract_rootfs_with, rootfs_installed, ROOTFS_MARKER};
use download::download_ubuntu;
use fixups::UBUNTU_BASE_URL;

pub use download::{download_with_resume, forget_download, verify_sha256, PAUSES};
pub use fixups::{
    cstrings_to_args, ensure_guest_groups, missing_group_lines, run_guest_script,
    validate_ubuntu_rootfs, TOOLCHAIN_SCRIPT,
};
pub use guest_net::{ensure_guest_network, GuestJobs, APT_LOCK_OPT};
pub use next::{
    before as ubuntu_before, move_back, move_on, other_linux, other_linux_with_layer,
    remove_before, state as ubuntu_state,
};
pub use state::percent;

/// The folder of the Ubuntu that is in use.
pub fn ubuntu_rootfs_dir(data_dir: &Path) -> PathBuf {
    next::active(data_dir)
}

/// Put a fresh Ubuntu of the newest release into the empty folder `home`.
async fn prepare(data_dir: &Path, home: &Path, mut tell: impl FnMut(u8)) -> Result<(), String> {
    let client = Client::builder().timeout(Duration::from_secs(1200)).build();
    let client = client.map_err(|err| err.to_string())?;
    let archive = ubuntu_archive(data_dir);
    let version = fixups::UBUNTU_VERSION;
    let mut told = 0;
    let file = download_ubuntu(
        &client,
        UBUNTU_BASE_URL,
        &archive,
        version,
        |done, total| {
            let now = percent(done, total);
            if now != told {
                told = now;
                tell(now);
            }
        },
    )
    .await?;
    let (home, version) = (home.to_owned(), version_from_file(&file));
    let unpacked = tokio::task::spawn_blocking(move || {
        extract_rootfs_with(&archive, &home, &version, validate_ubuntu_rootfs)?;
        forget_download(&archive);
        ensure_guest_network(&home);
        ensure_guest_groups(&home)
    });
    let unpacked = unpacked.await.map_err(std::io::Error::other);
    unpacked
        .and_then(|done| done)
        .map_err(|err| format!("Ubuntu could not be unpacked: {err}"))
}

/// True only when a complete, versioned Ubuntu tree is ready for activation.
pub fn ubuntu_ready(data_dir: &Path) -> bool {
    let rootfs = ubuntu_rootfs_dir(data_dir);
    let version = fs_version(&rootfs).unwrap_or_default();
    !version.is_empty()
        && rootfs_installed(&rootfs, &version)
        && validate_ubuntu_rootfs(&rootfs).is_ok()
}

/// Final archive name; the real upstream filename is read from `SHA256SUMS`.
pub fn ubuntu_archive(data_dir: &Path) -> PathBuf {
    data_dir.join("ubuntu-base-arm64.tar.gz")
}

/// Version encoded in an upstream filename, e.g. `24.04.1`.
fn version_from_file(file: &str) -> String {
    file.strip_prefix("ubuntu-base-")
        .and_then(|rest| rest.split("-base-arm64").next())
        .filter(|value| !value.is_empty())
        .unwrap_or(fixups::UBUNTU_VERSION)
        .to_owned()
}

fn progress(
    stage: RootfsStage,
    version: &str,
    done: u64,
    total: u64,
    message: &str,
) -> RootfsProgress {
    RootfsProgress {
        stage,
        bytes_done: done,
        bytes_total: total,
        percent: percent(done, total),
        message: message.to_owned(),
        version: version.to_owned(),
    }
}

/// Ensure the Ubuntu tree is present, downloading and verifying it if needed.
pub async fn ensure_ubuntu<F>(
    data_dir: &Path,
    force: bool,
    mut report: F,
) -> Result<RootfsProgress, String>
where
    F: FnMut(RootfsProgress) + Send,
{
    let rootfs = ubuntu_rootfs_dir(data_dir);
    let archive = ubuntu_archive(data_dir);
    let current = fs_version(&rootfs).unwrap_or_default();
    if !force && rootfs_installed(&rootfs, &current) && validate_ubuntu_rootfs(&rootfs).is_ok() {
        ensure_guest_network(&rootfs);
        let done = progress(RootfsStage::Ready, &current, 1, 1, "Ubuntu is ready");
        report(done.clone());
        return Ok(done);
    }

    let client = Client::builder()
        .timeout(Duration::from_secs(1200))
        .build()
        .map_err(|err| err.to_string())?;
    report(progress(
        RootfsStage::Downloading,
        fixups::UBUNTU_VERSION,
        0,
        0,
        "resolving Ubuntu Base manifest",
    ));
    let mut last_percent = 0_u8;
    let file = download_ubuntu(
        &client,
        UBUNTU_BASE_URL,
        &archive,
        fixups::UBUNTU_VERSION,
        |done, total| {
            let next_percent = percent(done, total);
            if next_percent != last_percent {
                last_percent = next_percent;
                report(progress(
                    RootfsStage::Downloading,
                    fixups::UBUNTU_VERSION,
                    done,
                    total,
                    "downloading Ubuntu Base",
                ));
            }
        },
    )
    .await?;
    let version = version_from_file(&file);

    report(progress(
        RootfsStage::Verifying,
        &version,
        1,
        1,
        "SHA256 verified",
    ));
    report(progress(
        RootfsStage::Extracting,
        &version,
        0,
        0,
        "unpacking Ubuntu rootfs",
    ));
    // A forced reinstall must actually re-extract: the extractor's own
    // up-to-date check would otherwise return `false` and leave the old
    // tree (and its marker) exactly as it was.
    if force && rootfs_installed(&rootfs, &version) {
        if let Err(err) = std::fs::remove_file(rootfs.join(ROOTFS_MARKER)) {
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("cannot reset rootfs marker: {err}"));
            }
        }
    }
    let extracted = tokio::task::spawn_blocking({
        let archive = archive.clone();
        let rootfs = rootfs.clone();
        let version = version.clone();
        move || extract_rootfs_with(&archive, &rootfs, &version, validate_ubuntu_rootfs)
    })
    .await
    .map_err(|err| err.to_string())?
    .map_err(|err| err.to_string())?;
    ensure_guest_network(&rootfs);
    let done = progress(
        RootfsStage::Ready,
        &version,
        1,
        1,
        if extracted {
            "Ubuntu is ready"
        } else {
            "Ubuntu was already installed"
        },
    );
    report(done.clone());
    Ok(done)
}

/// Read the version marker written by the rootfs extractor.
fn fs_version(rootfs: &Path) -> Option<String> {
    std::fs::read_to_string(rootfs.join(ROOTFS_MARKER)).ok()
}

/// Report a bootstrap failure as a non-secret `Error` frame.
pub fn failed_progress(reason: &str) -> RootfsProgress {
    progress(RootfsStage::Error, fixups::UBUNTU_VERSION, 0, 0, reason)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{ubuntu_archive, ubuntu_rootfs_dir, version_from_file};

    #[test]
    fn paths_and_versions_are_stable() {
        let data = Path::new("/data/user/0/com.thamir.mesa/files");
        assert_eq!(ubuntu_rootfs_dir(data), data.join("ubuntu"));
        assert_eq!(
            ubuntu_archive(data).file_name().unwrap(),
            "ubuntu-base-arm64.tar.gz"
        );
        assert_eq!(
            version_from_file("ubuntu-base-24.04.1-base-arm64.tar.gz"),
            "24.04.1"
        );
        assert_eq!(
            version_from_file("ubuntu-base-24.04-base-arm64.tar.gz"),
            "24.04"
        );
        assert_eq!(version_from_file("unknown.tar.gz"), "26.04");
    }
}
