//! Skills hub: parsing, curated catalog, harness sync and import helpers.
//!
//! SQLite metadata lives in `mesa-core`; this module owns only the on-disk
//! skill folders: `SKILL.md` plus optional `scripts/` and `references/` trees.
//! Paths are always guarded by slug validation before any filesystem write.

pub mod catalog;
pub mod frontmatter;
pub mod import;
pub mod sync;

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use mesa_core::SkillRow;
use mesa_proto::{SkillDetail, SkillSummary};

pub use catalog::{catalog_detail, catalog_entries, CatalogEntry};
pub use frontmatter::{parse_skill_md, render_skill_md, valid_slug, ParsedSkill};
pub use import::{
    api_skill_bytes, expand_invoked_skills, import_request, is_api_github_url, normalize_url,
    pick_listing_entry, ApiSkillBody, ImportRequest, ImportTarget, InvokableSkill, ListingEntry,
};
pub use sync::{sync_all, MANAGED_MARKER};

/// Keep inspections bounded so a hostile skill folder cannot flood the UI.
const MAX_LISTED_FILES: usize = 256;
const MAX_RELATIVE_BYTES: usize = 512;

/// Owns one root directory holding one folder per installed skill slug.
#[derive(Debug, Clone)]
pub struct SkillStore {
    root: PathBuf,
}

impl SkillStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path of one skill folder. Callers validate the slug before writing.
    pub fn skill_dir(&self, slug: &str) -> PathBuf {
        self.root.join(slug)
    }

    /// Install one skill by writing a rendered `SKILL.md` into a fresh folder.
    ///
    /// `source_url` is metadata owned by the SQLite row; it is only used here
    /// for a diagnostic log line and is never persisted or returned to the UI.
    pub fn install(
        &self,
        slug: &str,
        parsed: &ParsedSkill,
        source_url: &str,
    ) -> Result<(), String> {
        if !valid_slug(slug) {
            return Err(format!("invalid skill slug: {slug}"));
        }
        let dir = self.skill_dir(slug);
        fs::create_dir_all(&dir).map_err(|e| io_err("create skill dir", &dir, e))?;
        let rendered = render_skill_md(parsed);
        let skill_md = dir.join("SKILL.md");
        fs::write(&skill_md, rendered.as_bytes())
            .map_err(|e| io_err("write SKILL.md", &skill_md, e))?;
        log::debug!(
            "installed skill {slug} with_source={}",
            !source_url.is_empty()
        );
        Ok(())
    }

    /// Read the raw `SKILL.md` plus bounded, sorted optional file lists.
    pub fn detail(&self, slug: &str) -> Result<SkillDetail, String> {
        if !valid_slug(slug) {
            return Err(format!("invalid skill slug: {slug}"));
        }
        let dir = self.skill_dir(slug);
        let skill_md = dir.join("SKILL.md");
        let raw_markdown =
            fs::read_to_string(&skill_md).map_err(|e| io_err("read SKILL.md", &skill_md, e))?;
        Ok(SkillDetail {
            slug: slug.to_string(),
            raw_markdown,
            scripts: list_files(&dir, "scripts")?,
            references: list_files(&dir, "references")?,
        })
    }

    /// Map a SQLite row to a summary, deriving folder flags from disk.
    pub fn summary(&self, row: &SkillRow) -> SkillSummary {
        let dir = self.skill_dir(&row.slug);
        SkillSummary {
            slug: row.slug.clone(),
            name: row.name.clone(),
            description: row.description.clone(),
            category: row.category.clone(),
            source_url: row.source_url.clone(),
            enabled: row.enabled,
            has_scripts: dir.join("scripts").is_dir(),
            has_references: dir.join("references").is_dir(),
        }
    }

    /// Delete one installed skill folder; removing a missing folder is a no-op.
    pub fn remove(&self, slug: &str) -> Result<(), String> {
        if !valid_slug(slug) {
            return Err(format!("invalid skill slug: {slug}"));
        }
        let dir = self.skill_dir(slug);
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_err("remove skill dir", &dir, e)),
        }
    }

    /// Write one auxiliary file under a skill, rejecting traversal in `relative`.
    pub fn write_extra(&self, slug: &str, relative: &str, bytes: &[u8]) -> Result<(), String> {
        if !valid_slug(slug) {
            return Err(format!("invalid skill slug: {slug}"));
        }
        let Some(relative) = safe_relative(relative) else {
            return Err(format!("unsafe relative path: {relative}"));
        };
        let target = self.skill_dir(slug).join(relative);
        let Some(parent) = target.parent() else {
            return Err(format!("unsafe relative path: {}", relative.display()));
        };
        fs::create_dir_all(parent).map_err(|e| io_err("create extra dir", parent, e))?;
        fs::write(&target, bytes).map_err(|e| io_err("write extra file", &target, e))
    }
}

/// Accept only normal components; no absolute paths, `..`, or backslashes.
fn safe_relative(relative: &str) -> Option<&Path> {
    if relative.is_empty() || relative.contains('\\') || relative.contains("..") {
        return None;
    }
    let path = Path::new(relative);
    if path.is_absolute()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(path)
}

fn list_files(dir: &Path, folder: &str) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    collect_files(dir, &dir.join(folder), &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_files(base: &Path, dir: &Path, files: &mut Vec<String>) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err("read skill folder", dir, e)),
    };
    for entry in entries {
        if files.len() >= MAX_LISTED_FILES {
            break;
        }
        let entry = entry.map_err(|e| io_err("read skill file", dir, e))?;
        let file_type = entry
            .file_type()
            .map_err(|e| io_err("inspect skill file", &entry.path(), e))?;
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            collect_files(base, &path, files)?;
        } else if file_type.is_file() {
            push_relative(base, &path, files);
        }
    }
    Ok(())
}

fn push_relative(base: &Path, path: &Path, files: &mut Vec<String>) {
    let Ok(relative) = path.strip_prefix(base) else {
        return;
    };
    let name = relative.to_string_lossy().into_owned();
    if name.len() <= MAX_RELATIVE_BYTES {
        files.push(name);
    }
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

    use super::{parse_skill_md, SkillStore};
    use crate::skills::ParsedSkill;

    fn temp_root() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mesa-skills-store-{}-{nanos}", process::id()));
        fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    #[test]
    fn install_detail_summary_and_remove() {
        let base = temp_root();
        let store = SkillStore::new(base.clone());
        let skill = ParsedSkill {
            name: "Demo".to_string(),
            description: "A demo skill.".to_string(),
            category: "Rust".to_string(),
            version: "1.0".to_string(),
            author: "Mesa".to_string(),
            tags: vec!["rust".to_string()],
            body: "# Demo\n\n- Step one\n".to_string(),
        };
        store.install("demo", &skill, "").expect("install");
        let detail = store.detail("demo").expect("detail");
        assert_eq!(detail.slug, "demo");
        assert_eq!(detail.raw_markdown, super::render_skill_md(&skill));
        assert!(detail.scripts.is_empty() && detail.references.is_empty());
        store
            .write_extra("demo", "scripts/run.sh", b"echo hi")
            .expect("script");
        store
            .write_extra("demo", "references/a.md", b"ref")
            .expect("reference");
        let detail = store.detail("demo").expect("detail after extras");
        assert_eq!(detail.scripts, vec!["scripts/run.sh"]);
        assert_eq!(detail.references, vec!["references/a.md"]);
        let row = SkillRow {
            slug: "demo".to_string(),
            name: "Demo".to_string(),
            description: "A demo skill.".to_string(),
            category: "Rust".to_string(),
            source_url: String::new(),
            enabled: true,
        };
        let summary = store.summary(&row);
        assert!(summary.has_scripts && summary.has_references);
        assert!(summary.enabled);
        assert_eq!(parse_skill_md(&detail.raw_markdown).unwrap(), skill);
        assert!(store.write_extra("demo", "../evil", b"x").is_err());
        assert!(store.install("../evil", &skill, "").is_err());
        store.remove("demo").expect("remove");
        assert!(!store.skill_dir("demo").exists());
        fs::remove_dir_all(&base).expect("clean up");
    }
}
