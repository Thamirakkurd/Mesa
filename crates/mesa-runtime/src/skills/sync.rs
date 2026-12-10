//! Synchronization of installed skills into both CLI harness trees.
//!
//! Only folders carrying the [`MANAGED_MARKER`] file may be pruned; unmanaged
//! user skills in the same directories are never touched. Symlinks are skipped
//! in both directions, so a crafted skill folder cannot escape its root.

use std::fs;
use std::path::Path;

use mesa_core::SkillRow;

use super::catalog::{builtin_pilot_workflow, BUILTIN_PILOT_SLUG};
use super::frontmatter::valid_slug;

/// Marker file written into every harness folder Mesa owns.
pub const MANAGED_MARKER: &str = ".mesa-managed";

/// Harness skill directories inside the Ubuntu rootfs, in sync order:
/// `agy`, `claude`, then `dsh` (`DSH_HOME=/root/.dsh`).
pub fn harness_skill_dirs(rootfs: &Path) -> [std::path::PathBuf; 3] {
    [
        rootfs.join("root/.gemini/config/skills"),
        rootfs.join("root/.claude/skills"),
        rootfs.join("root/.dsh/skills"),
    ]
}

/// Sync every enabled skill into the `agy`, `claude` and `dsh` trees, mirror
/// the built-in pilot workflow skill alongside them, then prune stale
/// Mesa-managed folders that are no longer enabled.
pub fn sync_all(
    skills_root: &Path,
    agy_dir: &Path,
    claude_dir: &Path,
    dsh_dir: &Path,
    enabled: &[SkillRow],
) -> Result<(), String> {
    for dest in [agy_dir, claude_dir, dsh_dir] {
        fs::create_dir_all(dest).map_err(|e| io_err("create harness dir", dest, e))?;
        sync_enabled(skills_root, dest, enabled)?;
        sync_builtin(dest, enabled)?;
        remove_stale(dest, enabled)?;
    }
    Ok(())
}

/// Mirror the built-in pilot workflow `SKILL.md` into one harness tree.
///
/// Skipped when the user installed their own skill under the same slug, when
/// the target is a symlink, or when an unmanaged user folder already owns
/// the slug (the same protections as imported-skill sync).
fn sync_builtin(dest: &Path, enabled: &[SkillRow]) -> Result<(), String> {
    if enabled.iter().any(|row| row.slug == BUILTIN_PILOT_SLUG) {
        return Ok(());
    }
    let target = dest.join(BUILTIN_PILOT_SLUG);
    if is_symlink(&target) {
        return Ok(());
    }
    if target.exists() && !is_managed(&target) {
        return Ok(());
    }
    fs::create_dir_all(&target).map_err(|e| io_err("create builtin skill dir", &target, e))?;
    let skill_md = target.join("SKILL.md");
    let markdown = builtin_pilot_workflow().markdown;
    fs::write(&skill_md, markdown.as_bytes())
        .map_err(|e| io_err("write builtin SKILL.md", &skill_md, e))?;
    write_marker(&target)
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
        // The built-in pilot workflow is always active: never pruned.
        if slug == BUILTIN_PILOT_SLUG
            || enabled.iter().any(|row| row.slug == slug)
            || !is_managed(&path)
        {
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

    use super::{harness_skill_dirs, sync_all, MANAGED_MARKER};
    use crate::skills::catalog::BUILTIN_PILOT_SLUG;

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
        let dsh = base.join("dsh");
        for dest in [&agy, &claude] {
            let stale = dest.join("beta");
            fs::create_dir_all(&stale).expect("create stale skill");
            fs::write(stale.join(MANAGED_MARKER), "").expect("write marker");
            let user = dest.join("user-skill");
            fs::create_dir_all(&user).expect("create user skill");
            fs::write(user.join("SKILL.md"), "user").expect("write user SKILL.md");
        }
        let enabled = vec![skill_row("alpha")];
        sync_all(&skills_root, &agy, &claude, &dsh, &enabled).expect("sync");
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
            &dest.join("dsh"),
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
    fn builtin_pilot_skill_lands_in_every_harness_tree_and_survives_pruning() {
        let base = temp_root("builtin");
        let skills_root = base.join("skills");
        fs::create_dir_all(&skills_root).expect("skills root");
        let rootfs = base.join("rootfs");
        let [agy, claude, dsh] = harness_skill_dirs(&rootfs);
        assert!(agy.ends_with("root/.gemini/config/skills"), "{agy:?}");
        assert!(claude.ends_with("root/.claude/skills"), "{claude:?}");
        assert!(dsh.ends_with("root/.dsh/skills"), "{dsh:?}");
        // No enabled rows at all: the built-in still syncs (the sync plan).
        sync_all(&skills_root, &agy, &claude, &dsh, &[]).expect("sync");
        for dest in [&agy, &claude, &dsh] {
            let builtin = dest.join(BUILTIN_PILOT_SLUG);
            let markdown = fs::read_to_string(builtin.join("SKILL.md")).expect("builtin SKILL.md");
            assert!(markdown.contains("ci_trigger_or_watch"), "{markdown}");
            assert!(builtin.join(MANAGED_MARKER).is_file());
        }
        // A second sync with an empty enabled set must not prune the builtin.
        sync_all(&skills_root, &agy, &claude, &dsh, &[]).expect("resync");
        for dest in [&agy, &claude, &dsh] {
            assert!(dest.join(BUILTIN_PILOT_SLUG).join("SKILL.md").is_file());
        }
        // An unmanaged user folder under the builtin slug is left alone.
        let user = agy.join(BUILTIN_PILOT_SLUG);
        fs::remove_dir_all(&user).expect("clear builtin");
        fs::create_dir_all(&user).expect("user folder");
        fs::write(user.join("SKILL.md"), "user builtin").expect("user SKILL.md");
        sync_all(&skills_root, &agy, &claude, &dsh, &[]).expect("resync");
        assert_eq!(
            fs::read_to_string(user.join("SKILL.md")).unwrap(),
            "user builtin"
        );
        fs::remove_dir_all(&base).expect("clean up");
    }

    #[test]
    fn reports_io_failures_clearly() {
        let base = temp_root("failure");
        let dest = base.join("dest");
        fs::write(&dest, "not a directory").expect("create blocking file");
        let error = sync_all(&base, &dest, &dest, &dest, &[]).unwrap_err();
        assert!(error.contains("create"), "{error}");
        fs::remove_dir_all(&base).expect("clean up");
    }
}
