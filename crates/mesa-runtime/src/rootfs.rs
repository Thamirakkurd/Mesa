//! Idempotent, versioned extraction of the bundled Alpine minirootfs.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use tar::{Archive, Entry, EntryType};

/// Version marker file at the root of an installed rootfs.
pub const ROOTFS_MARKER: &str = ".mesa-rootfs";

/// True when `dest` exists and its marker contents equal `version` exactly.
pub fn rootfs_installed(dest: &Path, version: &str) -> bool {
    match fs::read_to_string(dest.join(ROOTFS_MARKER)) {
        Ok(marker) => marker == version,
        Err(_) => false,
    }
}

/// Unpack the bundled rootfs into `dest` once; `false` means it was current.
///
/// The tree is staged in `<dest>.partial` and renamed into place, so a crash
/// or a second launch can never observe a half-extracted rootfs. A present
/// marker over an invalid tree is dropped so the tree gets re-extracted.
pub fn extract_rootfs(archive: &Path, dest: &Path, version: &str) -> io::Result<bool> {
    extract_rootfs_with(archive, dest, version, validate_rootfs)
}

/// Extract a rootfs with a custom post-extraction validator.
///
/// The staged tree is renamed into place only after `validate` succeeds, so a
/// broken or interrupted download can never become the active rootfs.
pub fn extract_rootfs_with(
    archive: &Path,
    dest: &Path,
    version: &str,
    validate: fn(&Path) -> io::Result<()>,
) -> io::Result<bool> {
    if rootfs_installed(dest, version) {
        if validate(dest).is_ok() {
            return Ok(false);
        }
        fs::remove_file(dest.join(ROOTFS_MARKER))?;
    }
    let partial = dest.with_extension("partial");
    remove_if_present(&partial)?;
    fs::create_dir_all(&partial)?;
    if let Err(err) = stage_rootfs(archive, dest, &partial, version, validate) {
        let _ = remove_if_present(&partial);
        return Err(err);
    }
    Ok(true)
}

/// Fill and commit the staged tree; any failure leaves `dest` untouched.
fn stage_rootfs(
    archive: &Path,
    dest: &Path,
    partial: &Path,
    version: &str,
    validate: fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    unpack(archive, partial)?;
    validate(partial)?;
    fs::write(partial.join(ROOTFS_MARKER), version)?;
    remove_if_present(dest)?;
    fs::rename(partial, dest)
}

/// Check that the guest has an executable BusyBox and a `/bin/sh` entry.
///
/// `bin/sh` is inspected with `symlink_metadata`: on Alpine it is an absolute
/// symlink to `/bin/busybox`, which cannot be resolved from the host tree.
pub fn validate_rootfs(dest: &Path) -> io::Result<()> {
    let busybox = dest.join("bin/busybox");
    let meta = fs::metadata(&busybox).map_err(|_| missing(&busybox))?;
    if !meta.is_file() {
        return Err(missing(&busybox));
    }
    if meta.permissions().mode() & 0o111 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} not executable", busybox.display()),
        ));
    }
    let sh = dest.join("bin/sh");
    fs::symlink_metadata(&sh).map_err(|_| missing(&sh))?;
    Ok(())
}

fn missing(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} missing", path.display()),
    )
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

/// Sniff gzip magic bytes, then hand a reader at the tar start to `Archive`.
fn unpack(archive: &Path, dest: &Path) -> io::Result<()> {
    let mut tar = Archive::new(open_reader(archive)?);
    unpack_entries(&mut tar, dest)
}

fn open_reader(path: &Path) -> io::Result<Box<dyn Read>> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 2];
    let read = file.read(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    if read == 2 && magic == [0x1f, 0x8b] {
        Ok(Box::new(GzDecoder::new(file)))
    } else {
        Ok(Box::new(file))
    }
}

/// Unpack entries by hand so hard links can be copied under Android SELinux.
fn unpack_entries(archive: &mut Archive<Box<dyn Read>>, dest: &Path) -> io::Result<()> {
    archive.set_preserve_permissions(true);
    archive.set_preserve_mtime(false);
    archive.set_overwrite(true);
    let mut dirs = Vec::new();
    for entry in archive.entries()? {
        let entry = entry?;
        let rel = safe_relative(&entry.path()?)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let result = match entry.header().entry_type() {
            EntryType::Directory => unpack_dir(&entry, dest, &rel, &mut dirs),
            EntryType::Link => unpack_hard_link(&entry, dest, &rel),
            _ => unpack_other(entry, dest),
        };
        result.map_err(|err| path_error(&rel, err))?;
    }
    apply_dir_modes(dirs)
}

fn unpack_dir(
    entry: &Entry<'_, Box<dyn Read>>,
    dest: &Path,
    rel: &Path,
    dirs: &mut Vec<(PathBuf, u32)>,
) -> io::Result<()> {
    let path = dest.join(rel);
    fs::create_dir_all(&path)?;
    dirs.push((path, entry.header().mode()?));
    Ok(())
}

/// Android forbids `link(2)` for apps, so a hard link is copied instead.
fn unpack_hard_link(entry: &Entry<'_, Box<dyn Read>>, dest: &Path, rel: &Path) -> io::Result<()> {
    let Some(name) = entry.link_name()? else {
        let err = io::Error::new(io::ErrorKind::InvalidData, "hard link without target");
        return Err(err);
    };
    let target = safe_relative(&name)?;
    let src = dest.join(target);
    let dst = dest.join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    remove_if_present(&dst)?;
    fs::copy(&src, &dst).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("hard link {} -> {}: {err}", dst.display(), src.display()),
        )
    })?;
    Ok(())
}

fn unpack_other(mut entry: Entry<'_, Box<dyn Read>>, dest: &Path) -> io::Result<()> {
    entry.unpack_in(dest)?;
    Ok(())
}

/// Apply saved directory modes deepest-first so read-only dirs cannot block files.
fn apply_dir_modes(mut dirs: Vec<(PathBuf, u32)>) -> io::Result<()> {
    dirs.sort_by(|(a, _), (b, _)| b.components().count().cmp(&a.components().count()));
    for (path, mode) in dirs {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o7777))?;
    }
    Ok(())
}

/// Reject absolute, parent and prefix components; drop leading `./`.
fn safe_relative(path: &Path) -> io::Result<PathBuf> {
    let mut rel = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => rel.push(name),
            Component::CurDir => {}
            Component::RootDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unsafe tar path: {}", path.display()),
                ));
            }
        }
    }
    Ok(rel)
}

fn path_error(rel: &Path, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", rel.display()))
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

    use super::{
        extract_rootfs, extract_rootfs_with, rootfs_installed, validate_rootfs, ROOTFS_MARKER,
    };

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

    fn add_hard_link<W: Write>(builder: &mut Builder<W>, name: &str, target: &str) {
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Link);
        header.set_size(0);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_link(&mut header, name, target)
            .expect("append hard link");
    }

    /// Write a raw GNU header so the builder cannot sanitise `..` away.
    fn add_raw_path<W: Write>(builder: &mut Builder<W>, name: &[u8]) {
        let mut header = Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o644);
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.set_cksum();
        builder
            .append(&header, io::empty())
            .expect("append raw path");
    }

    fn rootfs_tar(os_release: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut builder = Builder::new(&mut bytes);
            add_file(&mut builder, "bin/busybox", b"#!/bin/sh\n", 0o755);
            add_symlink(&mut builder, "bin/sh", "busybox");
            add_file(&mut builder, "etc/os-release", os_release.as_bytes(), 0o644);
            builder.finish().expect("finish tar");
        }
        bytes
    }

    fn rootfs_archive(os_release: &str) -> Vec<u8> {
        rootfs_archive_with(&rootfs_tar(os_release))
    }

    fn rootfs_archive_with(tar: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(tar).expect("gzip write");
        encoder.finish().expect("finish gzip")
    }

    #[test]
    fn custom_validator_can_stage_a_non_alpine_tree() {
        fn accept(_root: &Path) -> io::Result<()> {
            Ok(())
        }
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("custom.tar.gz");
        fs::write(&archive, rootfs_archive("ID=ubuntu\n")).unwrap();
        let dest = dir.path().join("ubuntu");
        assert!(extract_rootfs_with(&archive, &dest, "24.04", accept).unwrap());
        assert!(dest.join("etc/os-release").exists());
        assert!(rootfs_installed(&dest, "24.04"));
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

    #[test]
    fn extracts_plain_tar_without_gzip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("rootfs.tar");
        let dest = tmp.path().join("rootfs");
        let release = "ID=alpine\nVERSION_ID=3.21\n";
        fs::write(&archive, rootfs_tar(release)).expect("plain archive");

        assert!(extract_rootfs(&archive, &dest, "alpine-3.21").expect("extract"));
        assert_eq!(
            fs::read_to_string(dest.join("etc/os-release")).expect("os-release"),
            release
        );
        assert!(validate_rootfs(&dest).is_ok());
    }

    #[test]
    fn copies_hard_links_as_regular_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("rootfs.tar.gz");
        let dest = tmp.path().join("rootfs");
        let mut bytes = Vec::new();
        {
            let mut builder = Builder::new(&mut bytes);
            add_file(&mut builder, "bin/busybox", b"#!/bin/sh\n", 0o755);
            add_symlink(&mut builder, "bin/sh", "busybox");
            add_hard_link(&mut builder, "bin/ln", "bin/busybox");
            builder.finish().expect("finish tar");
        }
        fs::write(&archive, rootfs_archive_with(&bytes)).expect("archive");

        assert!(extract_rootfs(&archive, &dest, "alpine").expect("extract"));
        assert_eq!(
            fs::read(dest.join("bin/ln")).expect("ln copy"),
            b"#!/bin/sh\n"
        );
        assert!(fs::symlink_metadata(dest.join("bin/ln"))
            .expect("ln metadata")
            .is_file());
    }

    #[test]
    fn rejects_archive_without_busybox() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("rootfs.tar");
        let dest = tmp.path().join("rootfs");
        let mut bytes = Vec::new();
        {
            let mut builder = Builder::new(&mut bytes);
            add_file(&mut builder, "etc/os-release", b"ID=alpine\n", 0o644);
            builder.finish().expect("finish tar");
        }
        fs::write(&archive, bytes).expect("archive");

        let err = extract_rootfs(&archive, &dest, "alpine").expect_err("must fail");
        assert!(err.to_string().contains("busybox"), "{err}");
        assert!(!dest.join(ROOTFS_MARKER).exists());
        assert!(!dest.with_extension("partial").exists());
    }

    #[test]
    fn rejects_parent_directory_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("rootfs.tar");
        let dest = tmp.path().join("rootfs");
        let mut bytes = Vec::new();
        {
            let mut builder = Builder::new(&mut bytes);
            add_file(&mut builder, "bin/busybox", b"#!/bin/sh\n", 0o755);
            add_symlink(&mut builder, "bin/sh", "busybox");
            add_raw_path(&mut builder, b"../escape");
            builder.finish().expect("finish tar");
        }
        fs::write(&archive, bytes).expect("archive");

        let err = extract_rootfs(&archive, &dest, "alpine").expect_err("must fail");
        assert!(err.to_string().contains("unsafe tar path"), "{err}");
        assert!(!dest.with_extension("partial").exists());
    }

    #[test]
    fn reextracts_when_installed_tree_is_invalid() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("rootfs.tar");
        let dest = tmp.path().join("rootfs");
        fs::write(&archive, rootfs_tar("ID=alpine\n")).expect("archive");

        assert!(extract_rootfs(&archive, &dest, "alpine").expect("first extract"));
        fs::remove_file(dest.join("bin/busybox")).expect("remove busybox");
        assert!(validate_rootfs(&dest).is_err());
        assert!(extract_rootfs(&archive, &dest, "alpine").expect("repair"));
        assert!(validate_rootfs(&dest).is_ok());
    }
}
