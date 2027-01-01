//! The files that were sent with a message: where they are and a small preview of each.
//!
//! The rows are JSON that only the daemon writes and reads.

use rusqlite::params;

use crate::error::StoreError;

use super::schema::{SELECT_MESSAGE_FILES, UPSERT_MESSAGE_FILES};
use super::SqliteStore;

impl SqliteStore {
    // Older General chats shared Ubuntu's /workspace. A path alone is
    // ambiguous. Require an answer naming the file and one unambiguous
    // chat running when it changed. The usage row records the turn end.
    pub(crate) fn owns_guest_output_impl(
        &self,
        session_id: &str,
        name: &str,
        changed_ms: u64,
    ) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(DISTINCT u.session_id) = 1 AND MIN(u.session_id) = ?1
             AND EXISTS (SELECT 1 FROM messages
                         WHERE session_id = ?1 AND role = 'assistant' AND instr(content, ?2) > 0)
             FROM usage_events u JOIN messages m ON m.id = u.message_id
             WHERE u.created_at_ms >= ?3 AND m.created_at_ms <= ?3 AND m.role = 'assistant'",
            params![session_id, name, changed_ms],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn set_message_files_impl(
        &mut self,
        message_id: &str,
        files: &str,
    ) -> Result<(), StoreError> {
        self.conn
            .execute(UPSERT_MESSAGE_FILES, params![message_id, files])?;
        Ok(())
    }

    pub(crate) fn message_files_impl(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_MESSAGE_FILES)?;
        let rows = stmt.query_map(params![session_id, limit as i64], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
