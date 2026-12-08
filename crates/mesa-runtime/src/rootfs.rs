//! Idempotent, versioned extraction of the bundled Alpine minirootfs.

use std::fs::{self, File};
use std::io;
use std::path::Path;

use flate2::read::GzDecoder;
use tar::Archive;

/// Version marker file at the root of an installed rootfs.
pub const ROOTFS_MARKER: &str = ".mesa-rootfs";

/// True when `dest` exists and its marker contents equal `version` exactly.
pub fn rootfs_installed(dest: &Path, version: &str) -> bool {
    match fs::read_to_string(dest.join(ROOTFS_MARKER)) {
        Ok(marker) => marker == version,
        Err(_) => false,
    }
}

/// Unpack `tar_gz` into `dest` once; `false` means it was already current.
///
/// The tree is staged in `<dest>.partial` and renamed into place, so a crash
/// or a second launch can never observe a half-extracted rootfs.
pub fn extract_rootfs(tar_gz: &Path, dest: &Path, version: &str) -> io::Result<bool> {
    if rootfs_installed(dest, version) {
        return Ok(false);
    }
    let partial = dest.with_extension("partial");
    remove_if_present(&partial)?;
    fs::create_dir_all(&partial)?;
    unpack(tar_gz, &partial)?;
    fs::write(partial.join(ROOTFS_MARKER), version)?;
    remove_if_present(dest)?;
    fs::rename(&partial, dest)?;
    Ok(true)
}

/// Remove a stale directory, file or symlink without following symlinks.
fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Unpack through `Archive::unpack`, which rejects absolute paths and `..`
/// traversal and restores symlinks and hard links from the tar headers.
fn unpack(tar_gz: &Path, dest: &Path) -> io::Result<()> {
    let mut archive = Archive::new(GzDecoder::new(File::open(tar_gz)?));
    archive.set_preserve_permissions(true);
    archive.set_preserve_mtime(false);
    archive.set_overwrite(true);
    archive.unpack(dest)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tar::{Builder, EntryType, Header};

    use super::{extract_rootfs, rootfs_installed, ROOTFS_MARKER};

    fn add_file<W: Write>(builder: &mut Builder<W>, name: &str, body: &[u8], mode: u32) {
        let mut header = Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        builder
            .append_data(&mut header, name, body)
            .expect("append file");
    }

    fn add_symlink<W: Write>(builder: &mut Builder<W>, name: &str, target: &str) {
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name(target).expect("link name");
        header.set_cksum();
        builder
            .append_data(&mut header, name, io::empty())
            .expect("append symlink");
    }

    fn rootfs_archive(os_release: &str) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = Builder::new(&mut encoder);
            add_file(&mut builder, "bin/busybox", b"#!/bin/sh\n", 0o755);
            add_symlink(&mut builder, "bin/sh", "busybox");
            add_file(&mut builder, "etc/os-release", os_release.as_bytes(), 0o644);
            builder.finish().expect("finish tar");
        }
        encoder.finish().expect("finish gzip")
    }

    #[test]
    fn extracts_once_then_reextracts_on_version_change() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("rootfs.tar.gz");
        let dest = tmp.path().join("files").join("rootfs");
        let first = "ID=alpine\nVERSION_ID=3.21\n";
        fs::write(&archive, rootfs_archive(first)).expect("first archive");

        assert!(!rootfs_installed(&dest, "alpine-3.21"));
        assert!(extract_rootfs(&archive, &dest, "alpine-3.21").expect("extract"));
        assert!(rootfs_installed(&dest, "alpine-3.21"));
        assert_eq!(
            fs::read_link(dest.join("bin/sh")).expect("sh symlink"),
            Path::new("busybox")
        );
        let mode = fs::metadata(dest.join("bin/busybox"))
            .expect("busybox")
            .permissions()
            .mode()
            & 0o111;
        assert_eq!(mode, 0o111);
        assert_eq!(
            fs::read_to_string(dest.join(ROOTFS_MARKER)).expect("marker"),
            "alpine-3.21"
        );
        assert!(!extract_rootfs(&archive, &dest, "alpine-3.21").expect("cached"));

        let second = "ID=alpine\nVERSION_ID=3.22\n";
        fs::write(&archive, rootfs_archive(second)).expect("second archive");
        assert!(extract_rootfs(&archive, &dest, "alpine-3.22").expect("re-extract"));
        assert!(rootfs_installed(&dest, "alpine-3.22"));
        assert_eq!(
            fs::read_to_string(dest.join("etc/os-release")).expect("os-release"),
            second
        );
        assert!(!dest.with_extension("partial").exists());
    }
}
