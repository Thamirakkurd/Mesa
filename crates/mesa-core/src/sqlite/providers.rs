//! Non-secret provider metadata persistence. API keys never reach this module.

use std::collections::HashMap;

use mesa_proto::PROVIDER_IDS;
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use crate::conversation::ProviderConfig;
use crate::error::StoreError;

use super::schema::{SELECT_PROVIDER_CONFIG, SELECT_PROVIDER_CONFIGS, UPSERT_PROVIDER_CONFIG};
use super::SqliteStore;

/// Raw column tuple of one `provider_configs` row, decoded after reading.
type RawProvider = (String, String, String, i64, String, String);

/// Read the six persisted columns without interpreting the JSON blob.
fn provider_row(row: &Row<'_>) -> Result<RawProvider, rusqlite::Error> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

/// Decode a raw row, expanding `custom_models_json` into a string vector.
fn decode_provider(raw: RawProvider) -> Result<ProviderConfig, StoreError> {
    let (provider_id, display_name, base_url, enabled, default_model, custom_models_json) = raw;
    let custom_models = serde_json::from_str(&custom_models_json)?;
    Ok(ProviderConfig {
        provider_id,
        display_name,
        base_url,
        enabled: enabled != 0,
        default_model,
        custom_models,
    })
}

impl SqliteStore {
    /// All provider rows ordered by the stable [`PROVIDER_IDS`] sequence.
    pub(crate) fn list_provider_configs_impl(&self) -> Result<Vec<ProviderConfig>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_PROVIDER_CONFIGS)?;
        let rows = stmt
            .query_map([], provider_row)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut by_id = HashMap::with_capacity(rows.len());
        for raw in rows {
            let config = decode_provider(raw)?;
            by_id.insert(config.provider_id.clone(), config);
        }
        let mut out = Vec::with_capacity(PROVIDER_IDS.len());
        for id in PROVIDER_IDS {
            if let Some(config) = by_id.remove(id) {
                out.push(config);
            }
        }
        Ok(out)
    }

    /// Look up one provider by id, or `None` if it is unknown.
    pub(crate) fn get_provider_config_impl(
        &self,
        id: &str,
    ) -> Result<Option<ProviderConfig>, StoreError> {
        let raw: Option<RawProvider> = self
            .conn
            .query_row(SELECT_PROVIDER_CONFIG, params![id], provider_row)
            .optional()?;
        raw.map(decode_provider).transpose()
    }

    /// Upsert all non-secret columns, serializing custom models to JSON.
    pub(crate) fn save_provider_config_impl(
        &mut self,
        c: &ProviderConfig,
    ) -> Result<(), StoreError> {
        let custom_models_json = serde_json::to_string(&c.custom_models)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_PROVIDER_CONFIG,
            params![
                c.provider_id.as_str(),
                c.display_name.as_str(),
                c.base_url.as_str(),
                c.enabled as i64,
                c.default_model.as_str(),
                custom_models_json,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}
