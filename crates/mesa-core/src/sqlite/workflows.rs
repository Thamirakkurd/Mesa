//! Synchronous SQLite CRUD for user-saved procedural Assistant workflows.
//!
//! Only non-secret semantic step definitions are stored; password inputs are
//! stripped before persistence in `assistant::workflow::distill_trace`.

use mesa_proto::{AssistantWorkflowInfo, AssistantWorkflowStep};
use rusqlite::params;

use crate::error::StoreError;

use super::SqliteStore;

impl SqliteStore {
    /// Insert or replace one saved workflow row.
    pub fn upsert_assistant_workflow(
        &self,
        workflow: &AssistantWorkflowInfo,
    ) -> Result<(), StoreError> {
        let steps_json = serde_json::to_string(&workflow.steps)?;
        self.conn.execute(
            "INSERT INTO assistant_workflows(
                id, name, trigger_text, steps_json, use_count, created_at_ms, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                trigger_text = excluded.trigger_text,
                steps_json = excluded.steps_json,
                use_count = excluded.use_count,
                updated_at_ms = excluded.updated_at_ms",
            params![
                workflow.id,
                workflow.name,
                workflow.trigger_text,
                steps_json,
                i64::from(workflow.use_count),
                workflow.created_at_ms,
                workflow.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    /// List all saved workflows, most recently updated first.
    pub fn list_assistant_workflows(&self) -> Result<Vec<AssistantWorkflowInfo>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, trigger_text, steps_json, use_count, created_at_ms, updated_at_ms
             FROM assistant_workflows
             ORDER BY updated_at_ms DESC, rowid DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let steps_json: String = row.get(3)?;
            let steps: Vec<AssistantWorkflowStep> =
                serde_json::from_str(&steps_json).unwrap_or_default();
            Ok(AssistantWorkflowInfo {
                id: row.get(0)?,
                name: row.get(1)?,
                trigger_text: row.get(2)?,
                steps,
                use_count: row.get::<_, i64>(4)?.max(0) as u32,
                created_at_ms: row.get(5)?,
                updated_at_ms: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Rename one workflow's display name (and update its timestamp).
    pub fn rename_assistant_workflow(
        &self,
        id: &str,
        name: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE assistant_workflows SET name = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![id, name, now_ms],
        )?;
        Ok(changed > 0)
    }

    /// Increment usage count after a workflow replay starts.
    pub fn bump_assistant_workflow_use(&self, id: &str, now_ms: i64) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE assistant_workflows
             SET use_count = use_count + 1, updated_at_ms = ?2
             WHERE id = ?1",
            params![id, now_ms],
        )?;
        Ok(())
    }

    /// Delete one saved workflow by id.
    pub fn delete_assistant_workflow(&self, id: &str) -> Result<bool, StoreError> {
        let changed = self
            .conn
            .execute("DELETE FROM assistant_workflows WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }
}
