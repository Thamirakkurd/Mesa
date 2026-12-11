//! Cached CLI model discovery plus the small `app_meta` string settings.
//!
//! Only non-secret model metadata is stored: a harness name, a model slug, its
//! display name and the CLI's own listing order. No credential, token or API
//! key value ever reaches these rows.

use mesa_proto::HarnessModelEntry;
use rusqlite::{params, OptionalExtension, TransactionBehavior};

use crate::error::StoreError;

use super::schema::{
    DELETE_HARNESS_MODELS, DELETE_META, INSERT_HARNESS_MODEL, SELECT_HARNESS_MODELS, SELECT_META,
    UPSERT_META,
};
use super::SqliteStore;

impl SqliteStore {
    /// Cached discovery rows for one harness, in the CLI's listing order.
    pub(crate) fn harness_models_impl(
        &self,
        harness: &str,
    ) -> Result<Vec<HarnessModelEntry>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_HARNESS_MODELS)?;
        let rows = stmt.query_map(params![harness], |row| {
            Ok(HarnessModelEntry {
                slug: row.get(0)?,
                display_name: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Replace the cached rows for one harness in a single transaction.
    ///
    /// Blank slugs are dropped so a malformed discovery line can never occupy
    /// the primary key or shadow a real model.
    pub(crate) fn replace_harness_models_impl(
        &mut self,
        harness: &str,
        models: &[HarnessModelEntry],
        at_ms: u64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(DELETE_HARNESS_MODELS, params![harness])?;
        {
            let mut stmt = tx.prepare(INSERT_HARNESS_MODEL)?;
            for (order, model) in models.iter().enumerate() {
                let slug = model.slug.trim();
                if slug.is_empty() {
                    continue;
                }
                stmt.execute(params![
                    harness,
                    slug,
                    model.display_name.trim(),
                    order as i64,
                    at_ms as i64,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Read one `app_meta` value, treating a missing key as unset.
    pub(crate) fn get_meta_impl(&self, key: &str) -> Result<Option<String>, StoreError> {
        let value: Option<String> = self
            .conn
            .query_row(SELECT_META, params![key], |row| row.get(0))
            .optional()?;
        Ok(value)
    }

    /// Single-row setting read; same `app_meta` storage as `get_meta_impl`.
    pub(crate) fn get_setting_impl(&self, key: &str) -> Result<Option<String>, StoreError> {
        self.get_meta_impl(key)
    }

    /// Upsert one `app_meta` value, or delete the key when `value` is `None`.
    pub(crate) fn set_meta_impl(
        &mut self,
        key: &str,
        value: Option<&str>,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match value {
            Some(text) => {
                tx.execute(UPSERT_META, params![key, text])?;
            }
            None => {
                tx.execute(DELETE_META, params![key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
