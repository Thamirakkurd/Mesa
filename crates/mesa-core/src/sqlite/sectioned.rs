//! Synchronous SQLite access for sectioned turns and their parallel sections.

use rusqlite::{params, TransactionBehavior};

use mesa_proto::{SectionSummary, SectionedRunSummary, SectionedSettings};

use super::schema::{
    SELECT_RUN_SECTIONS, SELECT_SECTIONED_RUNS, SELECT_SECTIONED_SETTINGS, UPSERT_SECTION,
    UPSERT_SECTIONED_RUN, UPSERT_SECTIONED_SETTINGS,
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

    /// Read the singleton settings row, defaulting when absent (pre-V12 rows).
    pub(crate) fn sectioned_settings_impl(&self) -> Result<SectionedSettings, StoreError> {
        use rusqlite::OptionalExtension;
        type SettingsRow = (i64, i64, i64, i64, String, String, String, String);
        let row: Option<SettingsRow> = self
            .conn
            .query_row(SELECT_SECTIONED_SETTINGS, [], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })
            .optional()?;
        Ok(match row {
            Some((enabled, concurrency, auto_run, routing, planner, executor, reviewer, fb)) => {
                SectionedSettings {
                    enabled: enabled != 0,
                    concurrency: concurrency.max(0) as u32,
                    auto_run: auto_run != 0,
                    role_routing: routing != 0,
                    planner_model: planner,
                    executor_model: executor,
                    reviewer_model: reviewer,
                    fallback_model: fb,
                }
                .normalized()
            }
            None => SectionedSettings::default(),
        })
    }

    /// Write the singleton settings row in one immediate transaction.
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
                i64::from(settings.concurrency),
                i64::from(settings.auto_run),
                i64::from(settings.role_routing),
                settings.planner_model.as_str(),
                settings.executor_model.as_str(),
                settings.reviewer_model.as_str(),
                settings.fallback_model.as_str(),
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
