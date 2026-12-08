//! Process-event persistence implemented on the synchronous SQLite store.

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use crate::error::StoreError;
use crate::proc_event::{proc_kind_as_str, proc_kind_from_str, ProcEvent, ProcEventKind};

use super::schema::{INSERT_PROC_EVENT, SELECT_LATEST_PROC_EVENT, SELECT_RECENT_PROC_EVENTS};
use super::SqliteStore;

/// Raw column tuple of one `proc_events` row, decoded after reading.
type RawProcEvent = (String, i64, i64, String, i64);

/// Read the five persisted columns without interpreting their kind string.
fn raw_row(row: &Row<'_>) -> Result<RawProcEvent, rusqlite::Error> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

/// Decode a raw row, rejecting an unrecognised kind as corruption.
fn decode_raw(raw: RawProcEvent) -> Result<ProcEvent, StoreError> {
    let (raw_kind, pid, code, detail, at_ms) = raw;
    let kind = match proc_kind_from_str(&raw_kind) {
        Some(kind) => kind,
        None => return Err(StoreError::CorruptStatus(raw_kind)),
    };
    Ok(ProcEvent {
        kind,
        pid: pid as u32,
        code,
        detail,
        at_ms: at_ms as u64,
    })
}

impl SqliteStore {
    /// Append one process event in a single immediate transaction.
    ///
    /// The buffered run deltas are deliberately left untouched.
    pub(crate) fn record_proc_event_impl(&mut self, ev: &ProcEvent) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            INSERT_PROC_EVENT,
            params![
                proc_kind_as_str(ev.kind),
                ev.pid as i64,
                ev.code,
                ev.detail.as_str(),
                ev.at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Return the newest process events first, at most `limit` of them.
    pub(crate) fn recent_proc_events_impl(
        &self,
        limit: usize,
    ) -> Result<Vec<ProcEvent>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_RECENT_PROC_EVENTS)?;
        let rows = stmt
            .query_map(params![limit as i64], raw_row)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(decode_raw).collect()
    }

    /// Return the newest process event of one kind, if any exists.
    pub(crate) fn latest_proc_event_impl(
        &self,
        kind: ProcEventKind,
    ) -> Result<Option<ProcEvent>, StoreError> {
        let raw: Option<RawProcEvent> = self
            .conn
            .query_row(
                SELECT_LATEST_PROC_EVENT,
                params![proc_kind_as_str(kind)],
                raw_row,
            )
            .optional()?;
        raw.map(decode_raw).transpose()
    }
}
