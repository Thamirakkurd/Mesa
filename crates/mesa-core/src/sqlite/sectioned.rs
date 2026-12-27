//! Synchronous SQLite access for sectioned turns and their parallel sections.

use rusqlite::{params, TransactionBehavior};

use mesa_proto::{OrchestratorPipeline, SectionSummary, SectionedRunSummary, SectionedSettings};

use super::schema::{
    FAIL_INTERRUPTED_RUN_SECTIONS, FAIL_INTERRUPTED_SECTIONED_RUNS, SELECT_RUN_SECTIONS,
    SELECT_SECTIONED_RUNS, SELECT_SECTIONED_SETTINGS, UPSERT_SECTION, UPSERT_SECTIONED_RUN,
    UPSERT_SECTIONED_SETTINGS,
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

    /// Delete one section row; a missing id is not an error.
    pub(crate) fn delete_section_impl(&mut self, section_id: &str) -> Result<(), StoreError> {
        self.conn
            .execute("DELETE FROM sections WHERE id=?1", [section_id])?;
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

    /// Fail every run a crashed daemon left mid-flight, plus its
    /// pending/running sections, in one transaction. Returns how many
    /// run rows were failed.
    pub(crate) fn fail_interrupted_sectioned_runs_impl(&mut self) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            FAIL_INTERRUPTED_RUN_SECTIONS,
            params![
                mesa_proto::SectionStatus::Failed.as_str(),
                "Interrupted by restart",
            ],
        )?;
        let failed = tx.execute(
            FAIL_INTERRUPTED_SECTIONED_RUNS,
            [mesa_proto::SectionedRunStatus::Failed.as_str()],
        )?;
        tx.commit()?;
        Ok(failed)
    }

    /// Read the singleton settings row, defaulting when absent (pre-V12 rows).
    pub(crate) fn sectioned_settings_impl(&self) -> Result<SectionedSettings, StoreError> {
        use rusqlite::OptionalExtension;
        let row: Option<SectionedSettings> = self
            .conn
            .query_row(SELECT_SECTIONED_SETTINGS, [], |row| {
                Ok(SectionedSettings {
                    enabled: row.get::<_, i64>(0)? != 0,
                    concurrency: row.get::<_, i64>(1)?.max(0) as u32,
                    auto_run: row.get::<_, i64>(2)? != 0,
                    role_routing: row.get::<_, i64>(3)? != 0,
                    planner_model: row.get(4)?,
                    executor_model: row.get(5)?,
                    reviewer_model: row.get(6)?,
                    fallback_model: row.get(7)?,
                    pipeline: OrchestratorPipeline::parse(&row.get::<_, String>(8)?),
                    auto_fix: row.get::<_, i64>(9)? != 0,
                    max_fix_cycles: row.get::<_, i64>(10)?.max(0) as u32,
                    read_only: row.get::<_, i64>(11)? != 0,
                    parallel_concurrency: row.get::<_, i64>(12)?.max(0) as u32,
                    planner: row.get(13)?,
                    executor: row.get(14)?,
                    reviewer: row.get(15)?,
                    fixer: row.get(16)?,
                    quota_fallback: row.get(17)?,
                    research_mode: row.get::<_, i64>(18)? != 0,
                    approval_mode: row.get(19)?,
                })
            })
            .optional()?;
        Ok(row.map_or_else(SectionedSettings::default, SectionedSettings::normalized))
    }

    /// Write the singleton settings row in one immediate transaction.
    ///
    /// Legacy columns are derived from the canonical fields (after
    /// `normalized`) rather than read from the serde-skipped mirror fields,
    /// so downgrade-era columns stay consistent without any mirror reads.
    pub(crate) fn set_sectioned_settings_impl(
        &mut self,
        settings: &SectionedSettings,
    ) -> Result<(), StoreError> {
        let settings = settings.clone().normalized();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_SECTIONED_SETTINGS,
            params![
                i64::from(settings.enabled),
                i64::from(settings.parallel_concurrency),
                i64::from(settings.auto_run),
                i64::from(settings.role_routing),
                settings.planner.as_deref().unwrap_or_default(),
                settings.executor.as_deref().unwrap_or_default(),
                settings.reviewer.as_deref().unwrap_or_default(),
                settings.quota_fallback.as_deref().unwrap_or_default(),
                settings.pipeline.as_str(),
                i64::from(settings.auto_fix),
                i64::from(settings.max_fix_cycles),
                i64::from(settings.read_only),
                i64::from(settings.parallel_concurrency),
                settings.planner.as_deref(),
                settings.executor.as_deref(),
                settings.reviewer.as_deref(),
                settings.fixer.as_deref(),
                settings.quota_fallback.as_deref(),
                i64::from(settings.research_mode),
                settings.approval_mode.as_str(),
                crate::now_ms() as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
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
