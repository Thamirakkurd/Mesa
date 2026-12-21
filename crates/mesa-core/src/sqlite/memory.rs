//! Synchronous SQLite CRUD for learned Assistant action edges (Schema V22).
//!
//! Only non-secret screen signatures, goal templates and semantic target
//! descriptors are stored; password/OTP inputs are rejected before persistence
//! in `assistant::memory::templatize_action`.

use rusqlite::params;

use crate::assistant::memory::ActionEdge;
use crate::error::StoreError;

use super::SqliteStore;

impl SqliteStore {
    /// Insert or reinforce one learned action edge.
    pub fn upsert_action_edge(&self, edge: &ActionEdge) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO assistant_action_edges(
                id, package, screen_sig, goal_template, action_template,
                target_sig, param_slots_json, success_count, last_used_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(id) DO UPDATE SET
                success_count = assistant_action_edges.success_count + 1,
                last_used_ms = MAX(assistant_action_edges.last_used_ms, excluded.last_used_ms)",
            params![
                edge.id,
                edge.package,
                edge.screen_sig,
                edge.goal_template,
                edge.action_template,
                edge.target_sig,
                edge.param_slots_json,
                i64::from(edge.success_count.max(1)),
                edge.last_used_ms,
            ],
        )?;
        Ok(())
    }

    /// Look up candidate learned edges for one `(package, screen_sig)` ordered
    /// by highest `success_count`, then most recent use.
    pub fn find_action_edges(
        &self,
        package: &str,
        screen_sig: &str,
    ) -> Result<Vec<ActionEdge>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, package, screen_sig, goal_template, action_template,
                    target_sig, param_slots_json, success_count, last_used_ms
             FROM assistant_action_edges
             WHERE package = ?1 AND screen_sig = ?2
             ORDER BY success_count DESC, last_used_ms DESC
             LIMIT 32",
        )?;
        let rows = stmt.query_map(params![package, screen_sig], |row| {
            Ok(ActionEdge {
                id: row.get(0)?,
                package: row.get(1)?,
                screen_sig: row.get(2)?,
                goal_template: row.get(3)?,
                action_template: row.get(4)?,
                target_sig: row.get(5)?,
                param_slots_json: row.get(6)?,
                success_count: row.get::<_, i64>(7)?.max(0) as u32,
                last_used_ms: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Reinforce an edge after a verified local replay succeeded.
    pub fn bump_action_edge(&self, id: &str, now_ms: i64) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE assistant_action_edges
             SET success_count = success_count + 1, last_used_ms = ?2
             WHERE id = ?1",
            params![id, now_ms],
        )?;
        Ok(())
    }

    /// Prune one stale or failing learned edge.
    pub fn delete_action_edge(&self, id: &str) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "DELETE FROM assistant_action_edges WHERE id = ?1",
            params![id],
        )?;
        Ok(changed > 0)
    }

    /// Clear all learned action edges.
    pub fn clear_action_edges(&self) -> Result<usize, StoreError> {
        let changed = self
            .conn
            .execute("DELETE FROM assistant_action_edges", [])?;
        Ok(changed)
    }

    /// Count how many learned action edges are currently stored.
    pub fn count_action_edges(&self) -> Result<u32, StoreError> {
        let count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM assistant_action_edges", [], |row| {
                    row.get(0)
                })?;
        Ok(count.max(0) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_edge(id: &str) -> ActionEdge {
        ActionEdge {
            id: id.to_owned(),
            package: "com.android.settings".to_owned(),
            screen_sig: "0123456789abcdef".to_owned(),
            goal_template: "open wifi settings".to_owned(),
            action_template: "tap_target".to_owned(),
            target_sig: "textview|network & internet".to_owned(),
            param_slots_json: "[]".to_owned(),
            success_count: 1,
            last_used_ms: 100,
        }
    }

    #[test]
    fn action_edges_crud_upsert_bump_delete_and_clear() {
        let store = SqliteStore::open_in_memory().expect("open");
        assert_eq!(store.count_action_edges().expect("count"), 0);

        let edge = sample_edge("edge-1");
        store.upsert_action_edge(&edge).expect("insert");
        store.upsert_action_edge(&edge).expect("reinforce");

        let found = store
            .find_action_edges("com.android.settings", "0123456789abcdef")
            .expect("find");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].success_count, 2);

        store.bump_action_edge("edge-1", 500).expect("bump");
        let found = store
            .find_action_edges("com.android.settings", "0123456789abcdef")
            .expect("find2");
        assert_eq!(found[0].success_count, 3);
        assert_eq!(found[0].last_used_ms, 500);

        assert!(store.delete_action_edge("edge-1").expect("delete"));
        assert_eq!(store.count_action_edges().expect("count"), 0);

        store
            .upsert_action_edge(&sample_edge("edge-2"))
            .expect("ins2");
        assert_eq!(store.clear_action_edges().expect("clear"), 1);
        assert_eq!(store.count_action_edges().expect("count"), 0);
    }
}
