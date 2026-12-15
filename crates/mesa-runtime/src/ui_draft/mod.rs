//! Phase 5 Draft UI runtime: isolated workspace manager, mtime watcher,
//! loopback preview server, Dioxus live engine, Kotlin translator runner,
//! and Kotlin real-render Gradle/pilot runner.

pub mod dioxus;
pub mod git_apply;
pub mod gradle;
pub mod host;
pub mod page;
pub mod runner;
pub mod translator;
pub mod watcher;
pub mod workspace;

use serde::{Deserialize, Serialize};

/// Directories inside a draft that are never user sources: VCS data, build
/// outputs and Mesa's own revision snapshots. Shared by the copier, the mtime
/// watcher and the translator so Mesa's writes can never re-trigger a build.
pub const DRAFT_SKIP_DIRS: &[&str] = &[
    ".git",
    workspace::REVS_DIR_NAME,
    "target",
    "build",
    ".gradle",
    ".kotlin",
    ".idea",
    "node_modules",
];

/// Mesa-owned metadata files inside a draft (never user sources).
pub const DRAFT_META_FILES: &[&str] = &[workspace::HARNESS_MANIFEST, workspace::DRAFT_STATUS_FILE];

/// Whether a directory name inside a draft must be skipped.
pub fn is_skipped_dir(name: &str) -> bool {
    DRAFT_SKIP_DIRS.contains(&name)
}

/// Compact (~100 token) status snapshot returned by the `draft_status` tool.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DraftStatusSnapshot {
    pub project_id: String,
    pub framework: String,
    pub status: String,
    pub current_rev: u32,
    pub last_build_ok: bool,
    pub last_build_ms: u64,
    pub errors: Vec<String>,
}

impl DraftStatusSnapshot {
    /// Format a compact plain-text summary for the `draft_status` builtin tool.
    pub fn format_compact(&self) -> String {
        let state = if self.last_build_ok { "ok" } else { "failed" };
        let mut out = format!(
            "Draft UI ({}, {}): rev={}, build={} ({} ms)",
            self.framework, self.status, self.current_rev, state, self.last_build_ms
        );
        if !self.errors.is_empty() {
            out.push_str("\nErrors:\n");
            for err in self.errors.iter().take(6) {
                out.push_str("- ");
                out.push_str(err);
                out.push('\n');
            }
        }
        out
    }
}
