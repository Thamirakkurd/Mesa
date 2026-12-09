//! Non-secret per-harness CLI preferences.
//!
//! Only a harness name, a permission mode and a model override are stored. No
//! credential, token or API key value ever reaches this table.

use rusqlite::{params, TransactionBehavior};

use crate::conversation::HarnessPrefRow;
use crate::error::StoreError;

use super::schema::{SELECT_HARNESS_PREFS, UPSERT_HARNESS_PREF};
use super::SqliteStore;

impl SqliteStore {
    /// Every persisted harness preference row, ordered by harness name.
    pub(crate) fn harness_prefs_impl(&self) -> Result<Vec<HarnessPrefRow>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_HARNESS_PREFS)?;
        let rows = stmt.query_map([], |row| {
            Ok(HarnessPrefRow {
                harness: row.get(0)?,
                permission_mode: row.get(1)?,
                model_override: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Upsert one harness's preferences in an immediate transaction.
    pub(crate) fn set_harness_pref_impl(
        &mut self,
        pref: &HarnessPrefRow,
        at_ms: u64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_HARNESS_PREF,
            params![
                pref.harness,
                pref.permission_mode,
                pref.model_override,
                at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}
