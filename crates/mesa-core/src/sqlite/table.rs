//! Synchronous SQLite access for Table Mode runs and their seats.

use rusqlite::{params, TransactionBehavior};

use mesa_proto::{TableRunStatus, TableRunSummary, TableSeatRef, TableSeatSummary};

use super::schema::{
    FAIL_INTERRUPTED_RUN_SEATS, FAIL_INTERRUPTED_TABLE_RUNS, SELECT_RUN_SEATS, SELECT_TABLE_RUNS,
    UPSERT_TABLE_RUN, UPSERT_TABLE_SEAT,
};
use super::SqliteStore;
use crate::error::StoreError;

impl SqliteStore {
    /// Insert or update one table run row (status/synthesis refresh on replay).
    pub(crate) fn upsert_table_run_impl(
        &mut self,
        run: &TableRunSummary,
        created_at_ms: u64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_TABLE_RUN,
            params![
                run.id,
                run.session_id,
                run.prompt,
                run.chair.provider_id,
                run.chair.model_id,
                i64::from(run.read_only_ctx),
                i64::from(run.cross_critique),
                run.status.as_str(),
                run.synthesis,
                created_at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Insert or update one seat row.
    pub(crate) fn upsert_table_seat_impl(
        &mut self,
        seat: &TableSeatSummary,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_TABLE_SEAT,
            params![
                seat.id,
                seat.run_id,
                seat.session_id,
                seat.seat_index as i64,
                seat.label,
                seat.provider_id,
                seat.model_id,
                seat.round as i64,
                seat.content,
                seat.error,
                seat.status.as_str(),
                crate::now_ms() as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Recent table runs for one session, each with its seats.
    pub(crate) fn list_table_runs_impl(
        &self,
        session_id: &str,
    ) -> Result<Vec<TableRunSummary>, StoreError> {
        let mut statement = self.conn.prepare(SELECT_TABLE_RUNS)?;
        let rows = statement.query_map([session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, i64>(9)?,
            ))
        })?;
        let mut runs = Vec::new();
        for row in rows {
            let (id, sid, prompt, chair_p, chair_m, ro, cc, status, synthesis, created) = row?;
            let seats = self.seats_for_run_impl(&id)?;
            runs.push(TableRunSummary {
                id,
                session_id: sid,
                prompt,
                chair: TableSeatRef {
                    provider_id: chair_p,
                    model_id: chair_m,
                },
                read_only_ctx: ro != 0,
                cross_critique: cc != 0,
                status: TableRunStatus::parse(&status),
                seats,
                synthesis,
                created_at_ms: created.max(0) as u64,
            });
        }
        Ok(runs)
    }

    /// Fail every run a crashed daemon left mid-flight, plus its
    /// pending/running seats, in one transaction. Returns how many
    /// run rows were failed.
    pub(crate) fn fail_interrupted_table_runs_impl(&mut self) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            FAIL_INTERRUPTED_RUN_SEATS,
            params![
                mesa_proto::TableSeatStatus::Failed.as_str(),
                "Interrupted by restart",
            ],
        )?;
        let failed = tx.execute(
            FAIL_INTERRUPTED_TABLE_RUNS,
            [mesa_proto::TableRunStatus::Failed.as_str()],
        )?;
        tx.commit()?;
        Ok(failed)
    }

    /// Seats of one run in seat order.
    fn seats_for_run_impl(&self, run_id: &str) -> Result<Vec<TableSeatSummary>, StoreError> {
        let mut statement = self.conn.prepare(SELECT_RUN_SEATS)?;
        let rows = statement.query_map([run_id], |row| {
            Ok(TableSeatSummary {
                id: row.get(0)?,
                run_id: row.get(1)?,
                session_id: row.get(2)?,
                seat_index: row.get::<_, i64>(3)?.max(0) as u32,
                label: row.get(4)?,
                provider_id: row.get(5)?,
                model_id: row.get(6)?,
                round: row.get::<_, i64>(7)?.max(0) as u32,
                content: row.get(8)?,
                error: row.get(9)?,
                status: mesa_proto::TableSeatStatus::parse(&row.get::<_, String>(10)?),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }
}
