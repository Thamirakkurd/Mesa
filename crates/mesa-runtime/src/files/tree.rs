//! Host-filesystem project tree: listings, reads and guarded writes.
//!
//! Everything here walks `<data_dir>/workspace/<project>` with `std::fs`
//! directly — never through vroot — so the Files tab stays fast even while a
//! guest command is running. Every user-supplied relative path goes through
//! [`safe_join`], which rejects absolute paths, `..` segments and symlinks
//! resolving outside the project root.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use mesa_proto::{FileContent, FileEntry, FilesListing};

use super::ignore::IgnoreSet;

/// Hard cap on entries in one listing (the rest is flagged truncated).
pub const MAX_LISTING_ENTRIES: usize = 2000;

/// Files larger than this (1 MiB) are reported binary/too-large, never sent.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;

/// Normalize a project-relative path for display (`""` at the project root).
pub fn clean_rel(rel: &str) -> String {
    rel.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Join `rel` onto `root`, rejecting anything that escapes `root`.
///
/// Absolute paths and `..` segments are refused textually. The result is then
/// canonicalized (for an existing target) or its nearest existing ancestor is
/// canonicalized (for a write target that does not exist yet) and must stay
/// under the canonical root, which also defeats symlink escapes.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim();
    if rel.contains('\0') {
        return Err("path contains a NUL byte".to_owned());
    }
    if rel.starts_with('/') || rel.starts_with('\\') {
        return Err(format!("absolute path '{rel}' is outside the project"));
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in rel.split('/') {
        match segment {
            "" | "." => {}
            ".." => return Err(format!("path '{rel}' escapes the project")),
            segment => segments.push(segment),
        }
    }
    let root_canon = root
        .canonicalize()
        .map_err(|err| format!("project folder is unavailable: {err}"))?;
    if segments.is_empty() {
        return Ok(root_canon);
    }
    let mut candidate = root_canon.clone();
    for segment in &segments {
        candidate.push(segment);
    }
    if fs::symlink_metadata(&candidate).is_ok() {
        let resolved = candidate
            .canonicalize()
            .map_err(|err| format!("cannot resolve '{rel}': {err}"))?;
        if resolved == root_canon || resolved.starts_with(&root_canon) {
            return Ok(resolved);
        }
        return Err(format!("path '{rel}' resolves outside the project"));
    }
    // Not yet created (Quick Edit may create parents): confine the nearest
    // existing ancestor, then re-append the uncreated remainder.
    let mut ancestor = candidate.parent();
    while let Some(dir) = ancestor {
        if fs::symlink_metadata(dir).is_ok() {
            let resolved = dir
                .canonicalize()
                .map_err(|err| format!("cannot resolve '{rel}': {err}"))?;
            if resolved != root_canon && !resolved.starts_with(&root_canon) {
                return Err(format!("path '{rel}' resolves outside the project"));
            }
            let remainder = candidate
                .strip_prefix(dir)
                .map_err(|_| format!("path '{rel}' is outside the project"))?;
            return Ok(resolved.join(remainder));
        }
        ancestor = dir.parent();
    }
    Err(format!("path '{rel}' is outside the project"))
}

/// Hex SHA-256 of `bytes` — the Quick Edit content fingerprint. Computed
/// over the raw bytes actually read (not the decoded text), so binary files
/// hash identically on both sides of the stale-write guard.
pub fn content_sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Nanoseconds since the Unix epoch for `path`'s mtime (0 when unavailable).
pub fn mtime_ns_of(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|dur| u64::try_from(dur.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Parse `git status --porcelain` (or `--short --branch`) output into
/// project-relative path → badge (`M`, `??`, `A`, …).
pub fn parse_porcelain(text: &str) -> HashMap<String, String> {
    let mut badges: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        if line.starts_with("## ") || line.len() < 3 {
            continue;
        }
        let Some(status) = line.get(..2) else {
            continue;
        };
        let Some(raw_path) = line.get(3..).map(|path| path.trim().trim_matches('"')) else {
            continue;
        };
        if raw_path.is_empty() || status.trim() == "!" {
            continue;
        }
        let path = raw_path.rsplit(" -> ").next().unwrap_or(raw_path);
        let badge = if status.trim() == "??" {
            "??"
        } else if status.contains('M') {
            "M"
        } else if status.contains('A') {
            "A"
        } else if status.contains('D') {
            "D"
        } else if status.contains('R') {
            "R"
        } else if status.contains('U') {
            "U"
        } else {
            status.trim()
        };
        badges.insert(path.to_owned(), badge.to_owned());
    }
    badges
}

/// Badge for one entry: its own porcelain row, or (for a directory) the badge
/// of the first changed path beneath it.
fn badge_for(path: &str, is_dir: bool, badges: &HashMap<String, String>) -> String {
    if let Some(badge) = badges.get(path) {
        return badge.clone();
    }
    if is_dir {
        let prefix = format!("{path}/");
        let mut keys: Vec<&String> = badges.keys().filter(|k| k.starts_with(&prefix)).collect();
        keys.sort();
        if let Some(first) = keys.first() {
            return badges[*first].clone();
        }
    }
    String::new()
}

/// List the immediate children of `rel` inside the project at `root`.
///
/// Directories sort first, then names case-insensitively. With
/// `show_hidden == false`, dotfiles (always including `.git/`) and
/// `.gitignore`d entries are hidden; git badges come from `badges` (computed
/// once per listing by the caller).
pub fn list_dir(
    project_id: &str,
    root: &Path,
    rel: &str,
    show_hidden: bool,
    badges: &HashMap<String, String>,
) -> Result<FilesListing, String> {
    let rel_clean = clean_rel(rel);
    let dir = safe_join(root, rel)?;
    let meta = fs::metadata(&dir).map_err(|err| format!("cannot list '{rel}': {err}"))?;
    if !meta.is_dir() {
        return Err(format!("'{rel}' is not a directory"));
    }
    let root_canon = root
        .canonicalize()
        .map_err(|err| format!("project folder is unavailable: {err}"))?;
    let ignore = if show_hidden {
        IgnoreSet::empty()
    } else {
        IgnoreSet::load_for(&root_canon, &rel_clean)
    };
    let read = fs::read_dir(&dir).map_err(|err| format!("cannot list '{rel}': {err}"))?;
    let mut entries: Vec<FileEntry> = Vec::new();
    for item in read {
        let item = item.map_err(|err| format!("cannot list '{rel}': {err}"))?;
        let name = item.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = if rel_clean.is_empty() {
            name.clone()
        } else {
            format!("{rel_clean}/{name}")
        };
        let full = item.path();
        let is_dir = full.is_dir();
        if !show_hidden && ignore.is_ignored(&path, is_dir) {
            continue;
        }
        let size_bytes = if is_dir {
            0
        } else {
            fs::metadata(&full).map(|meta| meta.len()).unwrap_or(0)
        };
        let badge = badge_for(&path, is_dir, badges);
        entries.push(FileEntry {
            name,
            path,
            is_dir,
            size_bytes,
            badge,
        });
    }
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    let truncated = entries.len() > MAX_LISTING_ENTRIES;
    entries.truncate(MAX_LISTING_ENTRIES);
    Ok(FilesListing {
        project_id: project_id.to_owned(),
        rel: rel_clean,
        entries,
        truncated,
    })
}

/// Read one project file for the viewer (≤ 1 MiB of valid UTF-8 text; anything
/// else returns `binary: true` with empty content).
pub fn read_file(project_id: &str, root: &Path, rel: &str) -> Result<FileContent, String> {
    let target = safe_join(root, rel)?;
    let meta = fs::metadata(&target).map_err(|err| format!("cannot read '{rel}': {err}"))?;
    if !meta.is_file() {
        return Err(format!("'{rel}' is not a file"));
    }
    let rel_clean = clean_rel(rel);
    let mtime_ns = mtime_ns_of(&target);
    let size_bytes = meta.len();
    let mut content = FileContent {
        project_id: project_id.to_owned(),
        rel: rel_clean,
        content: String::new(),
        size_bytes,
        mtime_ns,
        content_sha256: String::new(),
        binary: false,
    };
    if size_bytes > MAX_FILE_BYTES as u64 {
        content.binary = true;
        return Ok(content);
    }
    let bytes = fs::read(&target).map_err(|err| format!("cannot read '{rel}': {err}"))?;
    // Fingerprint the bytes actually read (binary-flagged files included),
    // so the save guard can detect an external edit even when it lands in
    // the same coarse timestamp tick as this read.
    content.content_sha256 = content_sha256_hex(&bytes);
    if bytes.contains(&0) {
        content.binary = true;
        return Ok(content);
    }
    match String::from_utf8(bytes) {
        Ok(text) => content.content = text,
        Err(_) => content.binary = true,
    }
    Ok(content)
}

/// Write `content` to a project file, refusing stale writes. An existing
/// file is left untouched when the on-disk fingerprint no longer matches
/// the open-time expectation: the SHA-256 of the current bytes compared
/// against `expected_content_sha256` whenever one is provided, and the
/// `(mtime_ns, size)` pair otherwise — so an external edit landing inside
/// the same coarse filesystem timestamp tick (identical `mtime_ns`) is
/// still refused by hash and length. `expected_mtime_ns == 0` with an
/// empty hash means "create new"; a nonzero mtime or a hash against a
/// missing file is a stale refusal. Returns the fresh [`FileContent`]
/// (carrying the new fingerprint) after the write.
#[allow(clippy::too_many_arguments)]
pub fn write_file(
    project_id: &str,
    root: &Path,
    rel: &str,
    content: &str,
    expected_mtime_ns: u64,
    expected_content_sha256: &str,
    expected_size_bytes: u64,
) -> Result<FileContent, String> {
    if content.len() > MAX_FILE_BYTES {
        return Err("content exceeds the 1 MiB limit".to_owned());
    }
    let rel_clean = clean_rel(rel);
    if rel_clean.is_empty() {
        return Err("path is a directory".to_owned());
    }
    let stale = |rel_clean: &str| {
        format!("'{rel_clean}' changed on disk since it was opened; reload before saving")
    };
    let target = safe_join(root, rel)?;
    if fs::symlink_metadata(&target).is_ok() {
        let meta = fs::metadata(&target).map_err(|err| format!("cannot write '{rel}': {err}"))?;
        if meta.is_dir() {
            return Err(format!("'{rel}' is a directory"));
        }
        if fingerprint_unchanged(
            &target,
            &meta,
            expected_mtime_ns,
            expected_content_sha256,
            expected_size_bytes,
        ) {
            // Fresh: fall through to the write below.
        } else {
            return Err(stale(&rel_clean));
        }
    } else {
        if expected_mtime_ns != 0 || !expected_content_sha256.is_empty() {
            return Err(stale(&rel_clean));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create folder for '{rel}': {err}"))?;
        }
        // Re-confine after creating parents so a pre-planted symlink in a
        // not-yet-created component can never redirect the write.
        let target = safe_join(root, &rel_clean)?;
        fs::write(&target, content).map_err(|err| format!("cannot write '{rel}': {err}"))?;
        return read_file(project_id, root, &rel_clean);
    }
    fs::write(&target, content).map_err(|err| format!("cannot write '{rel}': {err}"))?;
    read_file(project_id, root, &rel_clean)
}

/// Whether the bytes at `target` still match the open-time expectation.
/// With a hash: length must match first (cheap reject), then the SHA-256
/// of the current bytes must equal it exactly — this is what catches
/// same-tick edits whose `mtime_ns` is unchanged. Without a hash (legacy
/// callers) the `(mtime_ns, size)` pair decides, keeping the old guard.
fn fingerprint_unchanged(
    target: &Path,
    meta: &fs::Metadata,
    expected_mtime_ns: u64,
    expected_content_sha256: &str,
    expected_size_bytes: u64,
) -> bool {
    if expected_content_sha256.is_empty() {
        if expected_size_bytes != 0 && meta.len() != expected_size_bytes {
            return false;
        }
        return mtime_ns_of(target) == expected_mtime_ns;
    }
    if meta.len() != expected_size_bytes {
        return false;
    }
    match fs::read(target) {
        Ok(bytes) => content_sha256_hex(&bytes) == expected_content_sha256,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;

    use super::{content_sha256_hex, list_dir, parse_porcelain, read_file, safe_join, write_file};

    #[test]
    fn safe_join_rejects_escapes_and_absolute_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("proj");
        fs::create_dir_all(root.join("src")).expect("seed");
        assert_eq!(
            safe_join(&root, "src/main.rs").expect("inside"),
            root.canonicalize().expect("canon").join("src/main.rs")
        );
        assert!(safe_join(&root, "../outside").is_err());
        assert!(safe_join(&root, "src/../../outside").is_err());
        assert!(safe_join(&root, "/etc/passwd").is_err());
        assert!(safe_join(&root, "..").is_err());
        assert_eq!(
            safe_join(&root, "").expect("root"),
            root.canonicalize().expect("canon")
        );
    }

    #[cfg(unix)]
    #[test]
    fn safe_join_rejects_symlinks_resolving_outside() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("proj");
        let outside = dir.path().join("outside.txt");
        fs::create_dir_all(&root).expect("root");
        fs::write(&outside, "secret").expect("outside");
        std::os::unix::fs::symlink(&outside, root.join("link.txt")).expect("link");
        assert!(safe_join(&root, "link.txt").is_err());
        // A symlink staying inside the project still resolves.
        fs::write(root.join("real.txt"), "ok").expect("real");
        std::os::unix::fs::symlink(root.join("real.txt"), root.join("alias.txt")).expect("alias");
        assert!(safe_join(&root, "alias.txt").is_ok());
    }

    #[test]
    fn listing_hides_dotfiles_and_ignored_and_sorts_dirs_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("Zeta")).expect("dir");
        fs::create_dir_all(root.join(".git")).expect("git");
        fs::create_dir_all(root.join("build")).expect("build");
        fs::write(root.join(".gitignore"), "build/\n*.log\n").expect("ignore");
        fs::write(root.join("Beta.rs"), "b").expect("b");
        fs::write(root.join("alpha.rs"), "a").expect("a");
        fs::write(root.join("error.log"), "x").expect("log");
        fs::write(root.join(".hidden"), "h").expect("hidden");

        let listing = list_dir("p1", root, "", false, &HashMap::new()).expect("list");
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Zeta", "alpha.rs", "Beta.rs"],
            "dirs first, then a-z"
        );

        let shown = list_dir("p1", root, "", true, &HashMap::new()).expect("list shown");
        let shown_names: Vec<&str> = shown.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(shown_names.contains(&".git"), "{shown_names:?}");
        assert!(shown_names.contains(&"build"), "{shown_names:?}");
        assert!(shown_names.contains(&"error.log"), "{shown_names:?}");
    }

    #[test]
    fn porcelain_badges_cover_modified_and_untracked() {
        let badges = parse_porcelain(concat!(
            "## main...origin/main\n M src/main.rs\nA  staged.rs\n",
            "?? new.txt\nR  old.rs -> renamed.rs\n",
        ));
        assert_eq!(badges.get("src/main.rs").map(String::as_str), Some("M"));
        assert_eq!(badges.get("staged.rs").map(String::as_str), Some("A"));
        assert_eq!(badges.get("new.txt").map(String::as_str), Some("??"));
        assert_eq!(badges.get("renamed.rs").map(String::as_str), Some("R"));
        assert!(!badges.contains_key("old.rs"));
    }

    #[test]
    fn read_write_round_trip_and_stale_write_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("note.txt"), "first\n").expect("seed");
        let opened = read_file("p1", root, "note.txt").expect("read");
        assert_eq!(opened.content, "first\n");
        assert!(opened.mtime_ns > 0);
        assert!(!opened.binary);
        // Fingerprint is the hex SHA-256 of the exact bytes read.
        assert_eq!(opened.content_sha256, content_sha256_hex(b"first\n"));
        assert_eq!(opened.size_bytes, 6);

        let saved = write_file(
            "p1",
            root,
            "note.txt",
            "second\n",
            opened.mtime_ns,
            &opened.content_sha256,
            opened.size_bytes,
        )
        .expect("fresh write lands");
        assert_eq!(saved.content, "second\n");
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).expect("disk"),
            "second\n"
        );
        assert_eq!(saved.content_sha256, content_sha256_hex(b"second\n"));
        assert_ne!(saved.content_sha256, opened.content_sha256);

        // The pre-save expectation is now stale and must be refused,
        // leaving the on-disk bytes untouched.
        let stale = write_file(
            "p1",
            root,
            "note.txt",
            "third\n",
            opened.mtime_ns,
            &opened.content_sha256,
            opened.size_bytes,
        );
        let err = stale.expect_err("stale write rejected");
        assert!(err.contains("changed on disk"), "{err}");
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).expect("disk"),
            "second\n"
        );

        // Same-millisecond / identical-mtime external edit: force the
        // on-disk mtime back to the opened value, so only the fingerprint
        // (and length) can tell the writes apart.
        fs::write(root.join("note.txt"), "external!\n").expect("external edit");
        touch_mtime_ns(root.join("note.txt").as_path(), opened.mtime_ns);
        let opened_after = read_file("p1", root, "note.txt").expect("reread");
        assert_eq!(opened_after.mtime_ns, opened.mtime_ns);
        let stale = write_file(
            "p1",
            root,
            "note.txt",
            "third\n",
            opened.mtime_ns,
            &opened.content_sha256,
            opened.size_bytes,
        );
        let err = stale.expect_err("same-tick write rejected by fingerprint");
        assert!(err.contains("changed on disk"), "{err}");
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).expect("disk"),
            "external!\n"
        );

        // Reloading captures the external fingerprint; saving against it
        // succeeds even though the mtime never moved.
        let saved = write_file(
            "p1",
            root,
            "note.txt",
            "third\n",
            opened_after.mtime_ns,
            &opened_after.content_sha256,
            opened_after.size_bytes,
        )
        .expect("save after reload lands");
        assert_eq!(saved.content, "third\n");

        // Legacy callers without a hash still get the mtime guard. Bump
        // the on-disk mtime a second past the legacy save so the stale
        // attempt below is rejected deterministically — relying on the
        // write itself to move mtime flakes on coarse-clock systems
        // (the two writes land in the same coarse timestamp tick).
        let legacy_saved = write_file("p1", root, "note.txt", "legacy\n", saved.mtime_ns, "", 0)
            .expect("legacy mtime-matched write lands");
        assert_eq!(legacy_saved.content, "legacy\n");
        touch_mtime_ns(
            root.join("note.txt").as_path(),
            legacy_saved.mtime_ns + 1_000_000_000,
        );
        let stale = write_file("p1", root, "note.txt", "stale\n", saved.mtime_ns, "", 0);
        let err = stale.expect_err("legacy stale write rejected");
        assert!(err.contains("changed on disk"), "{err}");

        // Escape attempts never reach the disk.
        assert!(write_file("p1", root, "../escape.txt", "x", 0, "", 0).is_err());
        assert!(!dir.path().join("escape.txt").exists());
    }

    /// Set `path`'s mtime to `mtime_ns` (epoch nanoseconds) via utimensat,
    /// used to force two writes into the same coarse timestamp tick.
    #[cfg(unix)]
    fn touch_mtime_ns(path: &Path, mtime_ns: u64) {
        use std::os::unix::ffi::OsStrExt as _;
        // SAFETY: path is a scratch file under a tempdir we just wrote.
        unsafe {
            let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path");
            let ts = libc::timespec {
                tv_sec: (mtime_ns / 1_000_000_000) as libc::time_t,
                tv_nsec: (mtime_ns % 1_000_000_000) as libc::c_long,
            };
            let times = [libc::timespec::default(), ts];
            let rc = libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), 0);
            assert_eq!(
                rc,
                0,
                "utimensat failed: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    #[test]
    fn binary_and_large_files_are_flagged_not_sent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("blob.bin"), [0u8, 1, 2, 0]).expect("blob");
        let blob = read_file("p1", root, "blob.bin").expect("read blob");
        assert!(blob.binary);
        assert!(blob.content.is_empty());

        let big = vec![b'x'; 1024 * 1024 + 1];
        fs::write(root.join("big.txt"), big).expect("big");
        let text = read_file("p1", root, "big.txt").expect("read big");
        assert!(text.binary);
        assert!(text.content.is_empty());
        assert_eq!(text.size_bytes, (1024 * 1024 + 1) as u64);
    }
}
