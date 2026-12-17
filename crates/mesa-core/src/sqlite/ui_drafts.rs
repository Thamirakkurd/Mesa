//! Synchronous SQLite CRUD for Phase 5 Draft UI state and revision history.
//!
//! All persisted fields are non-secret metadata.

use mesa_proto::{UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStatus, UiFramework};
use rusqlite::{params, OptionalExtension};

use crate::error::StoreError;

use super::SqliteStore;

fn engine_from_str(raw: &str) -> UiDraftEngine {
    match raw {
        "translator" => UiDraftEngine::Translator,
        "real" => UiDraftEngine::RealRender,
        _ => UiDraftEngine::DioxusLive,
    }
}

impl SqliteStore {
    /// Insert or update a project's Draft UI state row.
    pub fn upsert_ui_draft(&self, info: &UiDraftInfo) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO ui_drafts(
                project_id, framework, status, active_engine, current_rev,
                last_build_ok, last_build_ms, last_error, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(project_id) DO UPDATE SET
                framework = excluded.framework,
                status = excluded.status,
                active_engine = excluded.active_engine,
                current_rev = excluded.current_rev,
                last_build_ok = excluded.last_build_ok,
                last_build_ms = excluded.last_build_ms,
                last_error = excluded.last_error,
                updated_at_ms = excluded.updated_at_ms",
            params![
                info.project_id,
                info.framework.as_str(),
                info.status.as_str(),
                info.active_engine.as_str(),
                i64::from(info.current_rev),
                i64::from(info.last_build_ok),
                info.last_build_ms as i64,
                info.last_error,
                info.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    /// Fetch the Draft UI state row for a single project, if any.
    pub fn get_ui_draft(&self, project_id: &str) -> Result<Option<UiDraftInfo>, StoreError> {
        self.conn
            .query_row(
                "SELECT project_id, framework, status, active_engine, current_rev,
                        last_build_ok, last_build_ms, last_error, updated_at_ms
                 FROM ui_drafts WHERE project_id = ?1",
                params![project_id],
                row_to_draft_info,
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// List all saved Draft UI rows ordered by most recently updated.
    pub fn list_ui_drafts(&self) -> Result<Vec<UiDraftInfo>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT project_id, framework, status, active_engine, current_rev,
                    last_build_ok, last_build_ms, last_error, updated_at_ms
             FROM ui_drafts ORDER BY updated_at_ms DESC",
        )?;
        let rows = stmt.query_map([], row_to_draft_info)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Delete a project's Draft UI row and all of its revision rows.
    pub fn delete_ui_draft(&self, project_id: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "DELETE FROM ui_draft_revisions WHERE project_id = ?1",
            params![project_id],
        )?;
        self.conn.execute(
            "DELETE FROM ui_drafts WHERE project_id = ?1",
            params![project_id],
        )?;
        Ok(())
    }

    /// Save one Draft UI revision row. An existing row at the same number is
    /// never replaced: a retry of the identical row succeeds, and a different
    /// row at that number is an error.
    pub fn record_ui_draft_revision(&self, rev: &UiDraftRevision) -> Result<(), StoreError> {
        let inserted = self.conn.execute(
            "INSERT INTO ui_draft_revisions(
                project_id, rev, summary, session_id, message_id,
                files_changed, insertions, deletions, screenshot_path, created_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(project_id, rev) DO NOTHING",
            params![
                rev.project_id,
                i64::from(rev.rev),
                rev.summary,
                rev.session_id,
                rev.message_id,
                i64::from(rev.files_changed),
                i64::from(rev.insertions),
                i64::from(rev.deletions),
                rev.screenshot_path,
                rev.created_at_ms,
            ],
        )?;
        if inserted == 1 {
            return Ok(());
        }
        let saved = self.conn.query_row(
            "SELECT project_id, rev, summary, session_id, message_id,
                    files_changed, insertions, deletions, screenshot_path, created_at_ms
             FROM ui_draft_revisions WHERE project_id = ?1 AND rev = ?2",
            params![rev.project_id, i64::from(rev.rev)],
            row_to_revision,
        )?;
        if saved == *rev {
            return Ok(());
        }
        Err(StoreError::Corrupt(format!(
            "draft revision {} already holds a different row",
            rev.rev
        )))
    }

    /// List revisions for a project, newest first.
    pub fn list_ui_draft_revisions(
        &self,
        project_id: &str,
    ) -> Result<Vec<UiDraftRevision>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT project_id, rev, summary, session_id, message_id,
                    files_changed, insertions, deletions, screenshot_path, created_at_ms
             FROM ui_draft_revisions
             WHERE project_id = ?1
             ORDER BY rev DESC",
        )?;
        let rows = stmt.query_map(params![project_id], row_to_revision)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}

fn row_to_revision(row: &rusqlite::Row<'_>) -> rusqlite::Result<UiDraftRevision> {
    Ok(UiDraftRevision {
        project_id: row.get(0)?,
        rev: row.get::<_, i64>(1)?.max(0) as u32,
        summary: row.get(2)?,
        session_id: row.get(3)?,
        message_id: row.get(4)?,
        files_changed: row.get::<_, i64>(5)?.max(0) as u32,
        insertions: row.get::<_, i64>(6)?.max(0) as u32,
        deletions: row.get::<_, i64>(7)?.max(0) as u32,
        screenshot_path: row.get(8)?,
        created_at_ms: row.get(9)?,
    })
}

fn row_to_draft_info(row: &rusqlite::Row<'_>) -> rusqlite::Result<UiDraftInfo> {
    let fw: String = row.get(1)?;
    let status: String = row.get(2)?;
    let engine: String = row.get(3)?;
    Ok(UiDraftInfo {
        project_id: row.get(0)?,
        framework: UiFramework::parse(&fw),
        status: UiDraftStatus::parse(&status),
        active_engine: engine_from_str(&engine),
        current_rev: row.get::<_, i64>(4)?.max(0) as u32,
        last_build_ok: row.get::<_, i64>(5)? != 0,
        last_build_ms: row.get::<_, i64>(6)?.max(0) as u64,
        last_error: row.get(7)?,
        preview_port: None,
        updated_at_ms: row.get(8)?,
        version_hint: String::new(),
        toolchain_installed: None,
        toolchain_detail: String::new(),
    })
}
