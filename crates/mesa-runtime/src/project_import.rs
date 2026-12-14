//! Safe Rust ZIP extraction for imported projects and the Shizuku APK.
//!
//! Entries are materialised as plain files only (symlinks are never created),
//! every target is proven to stay inside the destination, and absolute or
//! parent-escaping names reject the whole archive. Sizes are capped so a
//! hostile archive cannot fill the phone.

use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Component, Path, PathBuf};

use zip::ZipArchive;

/// entry count ceiling for one imported archive.
pub const MAX_ZIP_ENTRIES: usize = 10_000;
/// Decompressed size ceiling for one imported archive (512 MiB).
pub const MAX_ZIP_BYTES: u64 = 512 * 1024 * 1024;

/// Extract `assets/rish_shizuku.dex` from a downloaded Shizuku APK.
pub fn extract_dex_from_apk(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|err| format!("invalid APK zip: {err}"))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|err| format!("cannot read APK entry: {err}"))?;
        if entry.name() == "assets/rish_shizuku.dex" {
            let mut dex = Vec::new();
            entry
                .read_to_end(&mut dex)
                .map_err(|err| format!("cannot read rish_shizuku.dex: {err}"))?;
            if !dex.starts_with(b"dex\n") {
                return Err("extracted rish_shizuku.dex is not a DEX file".to_owned());
            }
            return Ok(dex);
        }
    }
    Err("APK does not contain assets/rish_shizuku.dex".to_owned())
}

/// Extract a project ZIP into `dest`, flattening a single top-level folder.
///
/// Returns the number of files written. Any unsafe name rejects the archive.
pub fn extract_zip_safely(zip_path: &Path, dest: &Path) -> Result<u32, String> {
    extract_zip_limited(zip_path, dest, MAX_ZIP_BYTES)
}

/// [`extract_zip_safely`] with an explicit decompressed-byte budget.
fn extract_zip_limited(zip_path: &Path, dest: &Path, max_bytes: u64) -> Result<u32, String> {
    let file = fs::File::open(zip_path)
        .map_err(|err| format!("cannot open {}: {err}", zip_path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|err| format!("invalid ZIP archive: {err}"))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!(
            "ZIP has {} entries (max {MAX_ZIP_ENTRIES})",
            archive.len()
        ));
    }
    fs::create_dir_all(dest).map_err(|err| format!("cannot create {}: {err}", dest.display()))?;
    let root = dest
        .canonicalize()
        .map_err(|err| format!("cannot resolve {}: {err}", dest.display()))?;
    let strip = single_top_level(&mut archive);
    let mut written = 0_u32;
    let mut total = 0_u64;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|err| format!("cannot read ZIP entry: {err}"))?;
        // The flattened top-level folder entry itself carries no file.
        if let Some(prefix) = strip.as_deref() {
            if entry.name() == prefix || entry.name().trim_end_matches('/') == prefix {
                continue;
            }
        }
        let Some(rel) = safe_relative(entry.name(), strip.as_deref()) else {
            return Err(format!("unsafe ZIP entry path: {}", entry.name()));
        };
        let target = root.join(&rel);
        if !target.starts_with(&root) {
            return Err(format!("ZIP entry escapes destination: {}", entry.name()));
        }
        if entry.name().ends_with('/') || entry.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|err| format!("cannot create directory for ZIP entry: {err}"))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create directory for ZIP entry: {err}"))?;
        }
        let mut out = fs::File::create(&target)
            .map_err(|err| format!("cannot write {}: {err}", target.display()))?;
        // Budget on bytes actually decompressed, not on the (forgeable)
        // declared size. Reading one byte past the remaining budget proves
        // the limit was exceeded.
        let budget = max_bytes.saturating_sub(total);
        let copied = io::copy(&mut entry.by_ref().take(budget.saturating_add(1)), &mut out)
            .map_err(|err| format!("cannot extract {}: {err}", entry.name()))?;
        total = total.saturating_add(copied);
        if total > max_bytes {
            return Err("ZIP decompresses beyond the 512 MiB import limit".to_owned());
        }
        written += 1;
    }
    Ok(written)
}

/// The shared first component of every entry, when there is exactly one and
/// at least one entry lives below it (the usual `folder/file` project ZIP).
fn single_top_level(archive: &mut ZipArchive<fs::File>) -> Option<String> {
    let mut top: Option<String> = None;
    let mut nested = false;
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index(index) else {
            return None;
        };
        let name = entry.name().to_owned();
        let mut parts = name.split('/');
        let first = parts.next().unwrap_or_default();
        if first.is_empty() || first == "." || first == ".." {
            return None;
        }
        if parts.next().is_some_and(|rest| !rest.is_empty()) {
            nested = true;
        }
        match &top {
            None => top = Some(first.to_owned()),
            Some(existing) if existing != first => return None,
            _ => {}
        }
    }
    if nested {
        top
    } else {
        None
    }
}

/// Normalise one entry name to a safe relative path, or reject it outright.
fn safe_relative(name: &str, strip: Option<&str>) -> Option<PathBuf> {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') {
        return None;
    }
    let stripped = match strip {
        Some(prefix) => name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('/'))?,
        None => name,
    };
    let mut rel = PathBuf::new();
    for part in stripped.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains('\\') || part.contains('\0') {
            return None;
        }
        rel.push(part);
    }
    if rel.as_os_str().is_empty() {
        return None;
    }
    // Defence in depth: the normalised path must stay purely relative.
    for component in rel.components() {
        if !matches!(component, Component::Normal(_)) {
            return None;
        }
    }
    Some(rel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            for (name, data) in entries {
                writer
                    .start_file(name, SimpleFileOptions::default())
                    .expect("start file");
                writer.write_all(data).expect("write file");
            }
            writer.finish().expect("finish zip");
        }
        buffer.into_inner()
    }

    fn write_zip(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, bytes).expect("write zip");
        path
    }

    #[test]
    fn extracts_nested_project_zip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let zip = build_zip(&[("src/main.rs", b"fn main() {}"), ("README.md", b"# Hi")]);
        let path = write_zip(dir.path(), "project.zip", &zip);
        let dest = dir.path().join("out");
        assert_eq!(extract_zip_safely(&path, &dest).expect("extract"), 2);
        assert_eq!(
            fs::read(dest.join("src/main.rs")).expect("read main"),
            b"fn main() {}"
        );
    }

    #[test]
    fn flattens_a_single_top_level_folder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let zip = build_zip(&[("my-app/index.html", b"<p>x</p>"), ("my-app/app.js", b"1")]);
        let path = write_zip(dir.path(), "project.zip", &zip);
        let dest = dir.path().join("out");
        extract_zip_safely(&path, &dest).expect("extract");
        assert!(dest.join("index.html").is_file());
        assert!(!dest.join("my-app").exists());
    }

    #[test]
    fn byte_budget_counts_decompressed_bytes_not_declared_sizes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let zip = build_zip(&[("a.bin", &[7_u8; 600]), ("b.bin", &[7_u8; 600])]);
        let path = write_zip(dir.path(), "big.zip", &zip);
        // 1200 bytes total against a 1000-byte budget must fail, even though
        // the first entry alone fits.
        let over = extract_zip_limited(&path, &dir.path().join("over"), 1000);
        assert!(over.is_err());
        assert_eq!(
            extract_zip_limited(&path, &dir.path().join("ok"), 1200).expect("fits"),
            2
        );
    }

    #[test]
    fn rejects_zip_slip_and_absolute_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        for evil in ["../evil.txt", "ok/../../evil.txt", "/tmp/evil.txt"] {
            let zip = build_zip(&[(evil, b"pwned")]);
            let path = write_zip(dir.path(), "evil.zip", &zip);
            let dest = dir.path().join("out");
            assert!(
                extract_zip_safely(&path, &dest).is_err(),
                "must reject {evil}"
            );
            assert!(!dir.path().join("evil.txt").exists());
        }
    }

    #[test]
    fn extracts_the_shizuku_dex_from_an_apk() {
        let apk = build_zip(&[
            ("assets/rish_shizuku.dex", b"dex\n035\x00payload"),
            ("classes.dex", b"dex\n035\x00other"),
        ]);
        let dex = extract_dex_from_apk(&apk).expect("dex");
        assert!(dex.starts_with(b"dex\n035"));
        assert!(extract_dex_from_apk(b"not a zip").is_err());
    }
}
