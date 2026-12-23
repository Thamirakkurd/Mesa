//! The files that were sent with a message: where they are and a small preview of each.
//!
//! The rows are JSON that only the daemon writes and reads.

use rusqlite::params;

use crate::error::StoreError;

use super::schema::{SELECT_MESSAGE_FILES, UPSERT_MESSAGE_FILES};
use super::SqliteStore;

impl SqliteStore {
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
