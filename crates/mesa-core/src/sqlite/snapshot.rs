//! Authoritative snapshot reconstruction for attach and crash recovery.

use mesa_proto::{RunSnapshot, StateSnapshot};
use rusqlite::params;

use crate::error::StoreError;
use crate::run::{status_from_str, RunId};
use crate::store::{Store, SNAPSHOT_MAX_RUNS, SNAPSHOT_TEXT_TAIL_BYTES};

use super::schema::{SELECT_DELTAS, SELECT_RECENT_RUNS};
use super::SqliteStore;

/// Return the last `max` bytes of `s`, starting on a UTF-8 character boundary.
pub fn tail_on_char_boundary(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

impl Store for SqliteStore {
    fn load_snapshot(&self) -> Result<StateSnapshot, StoreError> {
        let runs = self.recent_runs()?;
        let mut snapshots = Vec::with_capacity(runs.len());
        for (run_id, raw_status) in runs {
            let status = status_from_str(&raw_status)
                .ok_or_else(|| StoreError::CorruptStatus(raw_status))?;
            let mut text = self.delta_text(run_id)?;
            self.append_pending(&mut text, run_id);
            let tail = tail_on_char_boundary(&text, SNAPSHOT_TEXT_TAIL_BYTES);
            snapshots.push(RunSnapshot {
                run_id,
                status,
                text: tail.to_owned(),
            });
        }
        Ok(StateSnapshot { runs: snapshots })
    }
}

impl SqliteStore {
    /// Most recent runs, oldest first so replay follows creation order.
    fn recent_runs(&self) -> Result<Vec<(RunId, String)>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_RECENT_RUNS)?;
        let mut runs = stmt
            .query_map(params![SNAPSHOT_MAX_RUNS as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)? as RunId,
                    row.get::<_, String>(1)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        runs.reverse();
        Ok(runs)
    }

    /// Persisted delta payloads for one run, concatenated in event-id order.
    fn delta_text(&self, run_id: RunId) -> Result<String, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_DELTAS)?;
        let parts = stmt
            .query_map(params![run_id as i64], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(parts.concat())
    }

    /// Add this store's unflushed deltas so the snapshot is current.
    fn append_pending(&self, out: &mut String, run_id: RunId) {
        for (pending_id, text) in &self.pending {
            if *pending_id == run_id {
                out.push_str(text);
            }
        }
    }
}
