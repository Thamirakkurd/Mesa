//! The speech model file: where it lives, whether it is whole, and whether the
//! phone has room for it.
//!
//! A file is `Valid` only when it has the exact pinned size and the ggml magic.
//! A checksum is verified once, when the download finishes, so a good file is
//! never re-hashed on every probe. A damaged file is set aside, never deleted,
//! and a good file is never touched.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::{WHISPER_MODEL_BYTES, WHISPER_MODEL_FILE};
use crate::devtools;

/// The first four bytes of every ggml model file, as stored (`"ggml"` read as
/// little-endian `u32` 0x67676d6c).
const GGML_MAGIC: [u8; 4] = [0x6c, 0x6d, 0x67, 0x67];

/// Free space kept after the model is written, so the phone never runs out
/// during or right after the install.
pub const SPACE_MARGIN_BYTES: u64 = 64 * 1024 * 1024;

const MEGABYTE: u64 = 1024 * 1024;

/// What the file at a model path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelState {
    /// No file at the path.
    Missing,
    /// A file exists but is the wrong size or format.
    Invalid,
    /// The pinned size and the ggml magic.
    Valid,
}

/// Inspect the model at `path` against the pinned size.
pub fn inspect(path: &Path) -> ModelState {
    inspect_expecting(path, WHISPER_MODEL_BYTES)
}

/// Inspect `path` against an explicit size. Tests use small files this way.
pub fn inspect_expecting(path: &Path, expected_len: u64) -> ModelState {
    let Ok(meta) = fs::metadata(path) else {
        return ModelState::Missing;
    };
    if !meta.is_file() || meta.len() != expected_len {
        return ModelState::Invalid;
    }
    let mut magic = [0_u8; 4];
    match File::open(path).and_then(|mut file| file.read_exact(&mut magic)) {
        Ok(()) if magic == GGML_MAGIC => ModelState::Valid,
        _ => ModelState::Invalid,
    }
}

/// The directory for the native engine's model: app-private storage.
pub fn native_store_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("speech")
}

/// The model file the native engine reads.
pub fn native_model_path(data_dir: &Path) -> PathBuf {
    native_store_dir(data_dir).join(WHISPER_MODEL_FILE)
}

/// The model file the guest engine reads, as seen from the host. It is the
/// same path the guest uses, under the rootfs.
pub fn guest_model_host_path(rootfs: &Path) -> PathBuf {
    rootfs.join(devtools::WHISPER_MODEL_PATH.trim_start_matches('/'))
}

/// Move a damaged file out of the way (`<name>.invalid`), so the install can
/// write the model. A file that is not damaged is never passed here.
pub fn set_aside_invalid(path: &Path) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".invalid");
    fs::rename(path, PathBuf::from(name))
}

/// Bytes still to fetch when `have` of `expected` are already on disk.
pub fn bytes_still_needed(expected: u64, have: u64) -> u64 {
    expected.saturating_sub(have)
}

/// Fail closed when the free space is unknown or too small for the download
/// plus the margin. The message names the size in megabytes.
pub fn check_space(needed: u64, available: Option<u64>) -> Result<(), String> {
    let required = needed.saturating_add(SPACE_MARGIN_BYTES);
    match available {
        Some(bytes) if bytes >= required => Ok(()),
        Some(_) => Err(format!(
            "Not enough free storage. The speech model needs about {} MB free.",
            required.div_ceil(MEGABYTE)
        )),
        None => Err("Could not check free storage. Free some space and try again.".to_owned()),
    }
}

/// Free bytes available to unprivileged writers on the filesystem holding `dir`.
#[allow(clippy::unnecessary_cast)] // statvfs field widths differ across targets.
pub fn available_bytes(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` is NUL-terminated and lives across the call. `stat` is a
    // zeroed, writable `statvfs` that is read only when the call reports success.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        bytes_still_needed, check_space, guest_model_host_path, inspect_expecting,
        native_model_path, set_aside_invalid, ModelState, GGML_MAGIC, SPACE_MARGIN_BYTES,
    };

    fn write_model(path: &std::path::Path, len: usize, magic: [u8; 4]) {
        let mut bytes = vec![0_u8; len];
        bytes[..4].copy_from_slice(&magic);
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_missing_file_is_missing_and_a_directory_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ggml-base.bin");
        assert_eq!(inspect_expecting(&path, 16), ModelState::Missing);
        fs::create_dir(&path).unwrap();
        assert_eq!(inspect_expecting(&path, 16), ModelState::Invalid);
    }

    #[test]
    fn size_and_magic_both_have_to_match() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.bin");
        write_model(&path, 16, GGML_MAGIC);
        assert_eq!(inspect_expecting(&path, 16), ModelState::Valid);
        // A truncated partial, a longer file and a non-ggml header are all damaged.
        assert_eq!(inspect_expecting(&path, 17), ModelState::Invalid);
        write_model(&path, 16, *b"RIFF");
        assert_eq!(inspect_expecting(&path, 16), ModelState::Invalid);
        fs::write(&path, b"").unwrap();
        assert_eq!(inspect_expecting(&path, 16), ModelState::Invalid);
    }

    #[test]
    fn damaged_files_are_set_aside_and_good_files_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ggml-base.bin");
        write_model(&path, 8, GGML_MAGIC);
        // A good file is never passed to set-aside, so it stays where it is.
        assert_eq!(inspect_expecting(&path, 8), ModelState::Valid);
        set_aside_invalid(&path).unwrap();
        assert!(!path.exists());
        assert!(dir.path().join("ggml-base.bin.invalid").exists());
    }

    #[test]
    fn install_targets_are_fixed_paths() {
        let data = std::path::Path::new("/data/user/0/com.thamir.mesa/files");
        assert_eq!(
            native_model_path(data),
            std::path::Path::new(
                "/data/user/0/com.thamir.mesa/files/speech/ggml-base.bin"
            )
        );
        let rootfs = std::path::Path::new("/data/ubuntu");
        assert_eq!(
            guest_model_host_path(rootfs),
            std::path::Path::new("/data/ubuntu/root/.local/share/whisper/ggml-base.bin")
        );
    }

    #[test]
    fn a_partial_download_only_needs_the_rest() {
        assert_eq!(bytes_still_needed(100, 0), 100);
        assert_eq!(bytes_still_needed(100, 40), 60);
        assert_eq!(bytes_still_needed(100, 140), 0);
    }

    #[test]
    fn limited_storage_fails_closed_and_names_the_need() {
        let needed = 147_951_465;
        assert!(check_space(needed, Some(needed + SPACE_MARGIN_BYTES)).is_ok());
        let short = check_space(needed, Some(needed)).unwrap_err();
        assert!(short.contains("MB free"), "{short}");
        let unknown = check_space(needed, None).unwrap_err();
        assert!(unknown.contains("Could not check"), "{unknown}");
    }
}
