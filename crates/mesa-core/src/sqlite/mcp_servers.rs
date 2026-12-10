//! Unified MCP server registry: non-secret metadata only.
//!
//! Secret env/header entries persist their `mcp_secret:` slot and an empty
//! value, so neither SQLite nor a snapshot ever carries a raw secret. The
//! built-in `mesa-pilot` row is seeded by migration V8 and cannot be deleted.

use mesa_proto::{McpEnvEntry, McpServerConfig, McpTransport};
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use crate::error::StoreError;

use super::schema::{
    DELETE_MCP_SERVER, SELECT_MCP_SERVERS, SELECT_MCP_SERVER_BUILTIN, TOGGLE_MCP_SERVER,
    UPSERT_MCP_SERVER,
};
use super::SqliteStore;

/// Raw column tuple of one `mcp_servers` row, decoded after reading.
type RawServer = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<String>,
);

/// Read the eleven persisted columns without interpreting the JSON blobs.
fn server_row(row: &Row<'_>) -> Result<RawServer, rusqlite::Error> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
    ))
}

/// Decode one raw row, rejecting an unknown transport as corruption.
fn decode_server(raw: RawServer) -> Result<McpServerConfig, StoreError> {
    let (
        id,
        name,
        transport,
        command,
        args_json,
        url,
        env_json,
        headers_json,
        enabled,
        builtin,
        project_id,
    ) = raw;
    let Some(kind) = McpTransport::parse(&transport) else {
        return Err(StoreError::Corrupt(transport));
    };
    Ok(McpServerConfig {
        id,
        name,
        transport: kind,
        command,
        args: serde_json::from_str(&args_json)?,
        url,
        env: sanitize_entries(&serde_json::from_str::<Vec<McpEnvEntry>>(&env_json)?),
        headers: sanitize_entries(&serde_json::from_str::<Vec<McpEnvEntry>>(&headers_json)?),
        enabled: enabled != 0,
        builtin: builtin != 0,
        project_id,
    })
}

/// Defense in depth: a non-empty value behind a secret slot is always dropped.
fn sanitize_entries(entries: &[McpEnvEntry]) -> Vec<McpEnvEntry> {
    let mut clean: Vec<McpEnvEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let key = entry.key.trim();
        if key.is_empty() || clean.iter().any(|existing| existing.key == key) {
            continue;
        }
        let secret_slot = entry
            .secret_slot
            .as_deref()
            .map(str::trim)
            .filter(|slot| !slot.is_empty());
        let is_secret = entry.secret_slot.is_some() || entry.has_secret;
        clean.push(McpEnvEntry {
            key: key.to_owned(),
            value: if is_secret {
                String::new()
            } else {
                entry.value.clone()
            },
            secret_slot: secret_slot.map(str::to_owned),
            has_secret: is_secret,
        });
    }
    clean
}

/// Serialize env/header entries after stripping every secret-backed value.
fn encode_entries(entries: &[McpEnvEntry]) -> Result<String, StoreError> {
    Ok(serde_json::to_string(&sanitize_entries(entries))?)
}

impl SqliteStore {
    /// Whether a row with this id is the protected built-in server.
    fn mcp_server_builtin(&self, id: &str) -> Result<Option<bool>, StoreError> {
        let raw: Option<i64> = self
            .conn
            .query_row(SELECT_MCP_SERVER_BUILTIN, params![id], |row| row.get(0))
            .optional()?;
        Ok(raw.map(|value| value != 0))
    }

    /// Every server row: the built-in row first, then case-insensitive name.
    pub(crate) fn list_mcp_servers_impl(&self) -> Result<Vec<McpServerConfig>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_MCP_SERVERS)?;
        let rows = stmt
            .query_map([], server_row)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(decode_server).collect()
    }

    /// Insert or update one server, preserving its built-in protection.
    pub(crate) fn save_mcp_server_impl(
        &mut self,
        server: &McpServerConfig,
        at_ms: u64,
    ) -> Result<(), StoreError> {
        let args_json = serde_json::to_string(&server.args)?;
        let env_json = encode_entries(&server.env)?;
        let headers_json = encode_entries(&server.headers)?;
        let builtin = self.mcp_server_builtin(&server.id)?.unwrap_or(false);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_MCP_SERVER,
            params![
                server.id.as_str(),
                server.name.as_str(),
                server.transport.as_str(),
                server.command.as_str(),
                args_json,
                server.url.as_str(),
                env_json,
                headers_json,
                server.enabled as i64,
                builtin as i64,
                server.project_id.as_deref(),
                at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Enable or disable one server; `false` means the id is unknown.
    pub(crate) fn toggle_mcp_server_impl(
        &mut self,
        id: &str,
        enabled: bool,
        at_ms: u64,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(TOGGLE_MCP_SERVER, params![id, enabled as i64, at_ms as i64])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Delete one non-builtin server; protected or unknown rows report `false`.
    pub(crate) fn delete_mcp_server_impl(&mut self, id: &str) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(DELETE_MCP_SERVER, params![id])?;
        tx.commit()?;
        Ok(changed > 0)
    }
}
