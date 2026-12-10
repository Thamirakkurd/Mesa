//! Synchronous SQLite access for sectioned turns and their parallel sections.

use rusqlite::{params, TransactionBehavior};

use mesa_proto::{SectionSummary, SectionedRunSummary};

use super::schema::{
    SELECT_RUN_SECTIONS, SELECT_SECTIONED_RUNS, UPSERT_SECTION, UPSERT_SECTIONED_RUN,
};
use super::SqliteStore;
use crate::error::StoreError;

impl SqliteStore {
    /// Insert or update one sectioned turn row.
    pub(crate) fn upsert_sectioned_run_impl(
        &mut self,
        run: &SectionedRunSummary,
        created_at_ms: u64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_SECTIONED_RUN,
            params![
                run.id,
                run.session_id,
                run.prompt,
                run.status.as_str(),
                run.merged_output,
                created_at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Insert or update one section row.
    pub(crate) fn upsert_section_impl(
        &mut self,
        section: &SectionSummary,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_SECTION,
            params![
                section.id,
                section.run_id,
                section.session_id,
                section.title,
                section.status.as_str(),
                section.output,
                section.error,
                section.provider_id,
                section.model_id,
                crate::now_ms() as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Recent sectioned turns for one session, each with its sections.
    pub(crate) fn list_sectioned_runs_impl(
        &self,
        session_id: &str,
    ) -> Result<Vec<SectionedRunSummary>, StoreError> {
        let mut statement = self.conn.prepare(SELECT_SECTIONED_RUNS)?;
        let rows = statement.query_map([session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut runs = Vec::new();
        for row in rows {
            let (id, sid, prompt, status, merged, created) = row?;
            let sections = self.sections_for_run_impl(&id)?;
            runs.push(SectionedRunSummary {
                id,
                session_id: sid,
                prompt,
                status: mesa_proto::SectionedRunStatus::parse(&status),
                sections,
                merged_output: merged,
                created_at_ms: created.max(0) as u64,
            });
        }
        Ok(runs)
    }

    /// Sections of one run in creation order.
    fn sections_for_run_impl(&self, run_id: &str) -> Result<Vec<SectionSummary>, StoreError> {
        let mut statement = self.conn.prepare(SELECT_RUN_SECTIONS)?;
        let rows = statement.query_map([run_id], |row| {
            Ok(SectionSummary {
                id: row.get(0)?,
                run_id: row.get(1)?,
                session_id: row.get(2)?,
                title: row.get(3)?,
                status: mesa_proto::SectionStatus::parse(&row.get::<_, String>(4)?),
                output: row.get(5)?,
                error: row.get(6)?,
                provider_id: row.get(7)?,
                model_id: row.get(8)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }
}
