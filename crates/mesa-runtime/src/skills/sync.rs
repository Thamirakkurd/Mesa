//! Synchronization of installed skills into both CLI harness trees.
//!
//! Only folders carrying the [`MANAGED_MARKER`] file may be pruned; unmanaged
//! user skills in the same directories are never touched. Symlinks are skipped
//! in both directions, so a crafted skill folder cannot escape its root.

use std::fs;
use std::path::{Path, PathBuf};

use mesa_core::SkillRow;

use super::catalog::{builtin_skills, is_builtin};
use super::frontmatter::valid_slug;

/// Marker file written into every harness folder Mesa owns.
pub const MANAGED_MARKER: &str = ".mesa-managed";

/// Harness skill directories inside the Ubuntu rootfs, in sync order:
/// `agy`, `claude`, `dsh` (`DSH_HOME=/root/.dsh`), then `codex`.
pub fn harness_skill_dirs(rootfs: &Path) -> [PathBuf; 4] {
    [
        rootfs.join("root/.gemini/config/skills"),
        rootfs.join("root/.claude/skills"),
        rootfs.join("root/.dsh/skills"),
        rootfs.join("root/.codex/skills"),
    ]
}

/// Sync every enabled skill into the tree of each CLI (`dirs`), mirror
/// the built-in pilot workflow skill alongside them, then prune stale
/// Mesa-managed folders that are no longer enabled.
pub fn sync_all(skills_root: &Path, dirs: &[PathBuf], enabled: &[SkillRow]) -> Result<(), String> {
    for dest in dirs {
        fs::create_dir_all(dest).map_err(|e| io_err("create harness dir", dest, e))?;
        sync_enabled(skills_root, dest, enabled)?;
        sync_builtin(dest, enabled)?;
        remove_stale(dest, enabled)?;
    }
    Ok(())
}

/// Mirror the skills that come with Mesa into one harness tree.
///
/// One is skipped when the user installed their own skill under the same slug, when
/// the target is a symlink, or when an unmanaged user folder already owns
/// the slug (the same protections as imported-skill sync).
fn sync_builtin(dest: &Path, enabled: &[SkillRow]) -> Result<(), String> {
    for skill in builtin_skills() {
        let target = dest.join(&skill.slug);
        let is_theirs = enabled.iter().any(|row| row.slug == skill.slug)
            || is_symlink(&target)
            || (target.exists() && !is_managed(&target));
        if is_theirs {
            continue;
        }
        fs::create_dir_all(&target).map_err(|e| io_err("create builtin skill dir", &target, e))?;
        let skill_md = target.join("SKILL.md");
        fs::write(&skill_md, skill.markdown.as_bytes())
            .map_err(|e| io_err("write builtin SKILL.md", &skill_md, e))?;
        write_marker(&target)?;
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
        // What comes with Mesa is always active: never pruned.
        if is_builtin(&slug) || enabled.iter().any(|row| row.slug == slug) || !is_managed(&path) {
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
    use crate::skills::catalog::{BUILTIN_BOB_SLUG, BUILTIN_PILOT_SLUG, BUILTIN_PROGRAMS_SLUG};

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
        let dirs = [agy.clone(), claude.clone(), dsh];
        sync_all(&skills_root, &dirs, &enabled).expect("sync");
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
        let dirs = [dest.clone(), dest.join("claude")];
        sync_all(&skills_root, &dirs, &[skill_row("alpha")]).expect("sync");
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
        let dirs = harness_skill_dirs(&rootfs);
        let [agy, claude, dsh, codex] = &dirs;
        assert!(agy.ends_with("root/.gemini/config/skills"), "{agy:?}");
        assert!(claude.ends_with("root/.claude/skills"), "{claude:?}");
        assert!(dsh.ends_with("root/.dsh/skills"), "{dsh:?}");
        assert!(codex.ends_with("root/.codex/skills"), "{codex:?}");
        // No enabled rows at all: the built-in still syncs (the sync plan).
        sync_all(&skills_root, &dirs, &[]).expect("sync");
        for dest in &dirs {
            let builtin = dest.join(BUILTIN_PILOT_SLUG);
            let markdown = fs::read_to_string(builtin.join("SKILL.md")).expect("builtin SKILL.md");
            assert!(markdown.contains("ci_trigger_or_watch"), "{markdown}");
            assert!(builtin.join(MANAGED_MARKER).is_file());
            let programs = dest.join(BUILTIN_PROGRAMS_SLUG).join("SKILL.md");
            let programs = fs::read_to_string(programs).expect("programs SKILL.md");
            assert!(programs.contains("mesa-3d"), "{programs}");
            let bob = dest.join(BUILTIN_BOB_SLUG).join("SKILL.md");
            let bob = fs::read_to_string(bob).expect("bob SKILL.md");
            assert!(bob.contains("bob spec"), "{bob}");
        }
        // A second sync with an empty enabled set must not prune the builtin.
        sync_all(&skills_root, &dirs, &[]).expect("resync");
        for dest in &dirs {
            assert!(dest.join(BUILTIN_PILOT_SLUG).join("SKILL.md").is_file());
            assert!(dest.join(BUILTIN_BOB_SLUG).join("SKILL.md").is_file());
        }
        // An unmanaged user folder under the builtin slug is left alone.
        let user = agy.join(BUILTIN_PILOT_SLUG);
        fs::remove_dir_all(&user).expect("clear builtin");
        fs::create_dir_all(&user).expect("user folder");
        fs::write(user.join("SKILL.md"), "user builtin").expect("user SKILL.md");
        sync_all(&skills_root, &dirs, &[]).expect("resync");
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
        let error = sync_all(&base, &[dest], &[]).unwrap_err();
        assert!(error.contains("create"), "{error}");
        fs::remove_dir_all(&base).expect("clean up");
    }
}
