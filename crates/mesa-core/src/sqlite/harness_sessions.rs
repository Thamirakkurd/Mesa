//! CLI harness session ids used to resume hosted CLI chat turns.
//!
//! Only the opaque CLI session id is stored. No credential, token or API key
//! value ever reaches this table.

use rusqlite::{params, OptionalExtension, TransactionBehavior};

use crate::error::StoreError;

use super::schema::{SELECT_HARNESS_SESSION, UPSERT_HARNESS_SESSION};
use super::SqliteStore;

impl SqliteStore {
    /// Latest CLI session id for one harness in one chat session.
    pub(crate) fn harness_session_impl(
        &self,
        session_id: &str,
        harness: &str,
    ) -> Result<Option<String>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_HARNESS_SESSION)?;
        let found = stmt
            .query_row(params![session_id, harness], |row| row.get::<_, String>(0))
            .optional()?;
        Ok(found)
    }

    /// Upsert the CLI session id in an immediate transaction.
    pub(crate) fn set_harness_session_impl(
        &mut self,
        session_id: &str,
        harness: &str,
        cli_session_id: &str,
        at_ms: u64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_HARNESS_SESSION,
            params![session_id, harness, cli_session_id, at_ms as i64],
        )?;
        tx.commit()?;
        Ok(())
    }
}
