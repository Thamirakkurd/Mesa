//! Synchronization of installed skills into both CLI harness trees.
//!
//! Only folders carrying the [`MANAGED_MARKER`] file may be pruned; unmanaged
//! user skills in the same directories are never touched. Symlinks are skipped
//! in both directions, so a crafted skill folder cannot escape its root.

use std::fs;
use std::path::Path;

use mesa_core::SkillRow;

use super::frontmatter::valid_slug;

/// Marker file written into every harness folder Mesa owns.
pub const MANAGED_MARKER: &str = ".mesa-managed";

/// Sync every enabled skill into `agy_dir` and `claude_dir`, then prune stale
/// Mesa-managed folders that are no longer enabled.
pub fn sync_all(
    skills_root: &Path,
    agy_dir: &Path,
    claude_dir: &Path,
    enabled: &[SkillRow],
) -> Result<(), String> {
    for dest in [agy_dir, claude_dir] {
        fs::create_dir_all(dest).map_err(|e| io_err("create harness dir", dest, e))?;
        sync_enabled(skills_root, dest, enabled)?;
        remove_stale(dest, enabled)?;
    }
    Ok(())
}

fn sync_enabled(skills_root: &Path, dest: &Path, enabled: &[SkillRow]) -> Result<(), String> {
    for row in enabled {
        if !valid_slug(&row.slug) {
            continue;
        }
        let source = skills_root.join(&row.slug);
        if !is_real_dir(&source) {
            continue;
        }
        let target = dest.join(&row.slug);
        if is_symlink(&target) {
            continue;
        }
        // An unmanaged folder with the same slug belongs to the user. Never
        // copy into it: the marker we would write makes later pruning delete
        // the user's whole folder.
        if target.exists() && !is_managed(&target) {
            continue;
        }
        copy_tree(&source, &target)?;
        write_marker(&target)?;
    }
    Ok(())
}

fn write_marker(target: &Path) -> Result<(), String> {
    let marker = target.join(MANAGED_MARKER);
    fs::write(&marker, b"mesa-managed\n").map_err(|e| io_err("write marker", &marker, e))
}

/// Copy all regular files below `source`, preserving the relative layout.
fn copy_tree(source: &Path, target: &Path) -> Result<(), String> {
    fs::create_dir_all(target).map_err(|e| io_err("create skill dir", target, e))?;
    let entries = fs::read_dir(source).map_err(|e| io_err("read skill dir", source, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_err("read skill entry", source, e))?;
        let file_type = entry
            .file_type()
            .map_err(|e| io_err("inspect skill entry", &entry.path(), e))?;
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&path, &destination)?;
        } else if file_type.is_file() {
            fs::copy(&path, &destination).map_err(|e| io_err("copy skill file", &path, e))?;
        }
    }
    Ok(())
}

fn remove_stale(dest: &Path, enabled: &[SkillRow]) -> Result<(), String> {
    let entries = fs::read_dir(dest).map_err(|e| io_err("read harness dir", dest, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_err("read harness entry", dest, e))?;
        let file_type = entry
            .file_type()
            .map_err(|e| io_err("inspect harness entry", &entry.path(), e))?;
        if !file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        let slug = entry.file_name().to_string_lossy().into_owned();
        if enabled.iter().any(|row| row.slug == slug) || !is_managed(&path) {
            continue;
        }
        fs::remove_dir_all(&path).map_err(|e| io_err("remove stale skill", &path, e))?;
    }
    Ok(())
}

/// A real marker file, not a symlink, is required before deleting anything.
fn is_managed(dir: &Path) -> bool {
    match fs::symlink_metadata(dir.join(MANAGED_MARKER)) {
        Ok(meta) => meta.file_type().is_file(),
        Err(_) => false,
    }
}

fn is_real_dir(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_dir(),
        Err(_) => false,
    }
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn io_err(action: &str, path: &Path, err: std::io::Error) -> String {
    format!("failed to {action} {}: {err}", path.display())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process;
    use std::time::{SystemTime, UNIX_EPOCH};

    use mesa_core::SkillRow;

    use super::{sync_all, MANAGED_MARKER};

    fn temp_root(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mesa-sync-{label}-{}-{nanos}", process::id()));
        fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    fn skill_row(slug: &str) -> SkillRow {
        SkillRow {
            slug: slug.to_string(),
            name: slug.to_string(),
            description: "test skill".to_string(),
            category: "General".to_string(),
            source_url: String::new(),
            enabled: true,
        }
    }

    #[test]
    fn syncs_enabled_and_prunes_only_managed_disabled_skills() {
        let base = temp_root("prune");
        let skills_root = base.join("skills");
        for slug in ["alpha", "beta"] {
            let scripts = skills_root.join(slug).join("scripts");
            fs::create_dir_all(&scripts).expect("create source skill");
            fs::write(skills_root.join(slug).join("SKILL.md"), slug).expect("write SKILL.md");
            fs::write(scripts.join("run.sh"), "#!/bin/sh\n").expect("write script");
        }
        let agy = base.join("agy");
        let claude = base.join("claude");
        for dest in [&agy, &claude] {
            let stale = dest.join("beta");
            fs::create_dir_all(&stale).expect("create stale skill");
            fs::write(stale.join(MANAGED_MARKER), "").expect("write marker");
            let user = dest.join("user-skill");
            fs::create_dir_all(&user).expect("create user skill");
            fs::write(user.join("SKILL.md"), "user").expect("write user SKILL.md");
        }
        let enabled = vec![skill_row("alpha")];
        sync_all(&skills_root, &agy, &claude, &enabled).expect("sync");
        for dest in [&agy, &claude] {
            let alpha = dest.join("alpha");
            assert_eq!(fs::read_to_string(alpha.join("SKILL.md")).unwrap(), "alpha");
            assert!(alpha.join("scripts").join("run.sh").is_file());
            assert!(alpha.join(MANAGED_MARKER).is_file());
            assert!(!dest.join("beta").exists(), "disabled skill was not pruned");
            assert!(dest.join("user-skill").join("SKILL.md").is_file());
        }
        fs::remove_dir_all(&base).expect("clean up");
    }

    #[test]
    fn leaves_an_unmanaged_folder_with_the_same_slug_untouched() {
        let base = temp_root("unmanaged");
        let skills_root = base.join("skills");
        let source = skills_root.join("alpha");
        fs::create_dir_all(&source).expect("create source skill");
        fs::write(source.join("SKILL.md"), "mesa").expect("write SKILL.md");
        let dest = base.join("agy");
        let user = dest.join("alpha");
        fs::create_dir_all(&user).expect("create user folder");
        fs::write(user.join("SKILL.md"), "user").expect("write user SKILL.md");
        sync_all(
            &skills_root,
            &dest,
            &dest.join("claude"),
            &[skill_row("alpha")],
        )
        .expect("sync");
        assert_eq!(fs::read_to_string(user.join("SKILL.md")).unwrap(), "user");
        assert!(
            !user.join(MANAGED_MARKER).exists(),
            "user folder was marked"
        );
        fs::remove_dir_all(&base).expect("clean up");
    }

    #[test]
    fn reports_io_failures_clearly() {
        let base = temp_root("failure");
        let dest = base.join("dest");
        fs::write(&dest, "not a directory").expect("create blocking file");
        let error = sync_all(&base, &dest, &dest, &[]).unwrap_err();
        assert!(error.contains("create"), "{error}");
        fs::remove_dir_all(&base).expect("clean up");
    }
}
