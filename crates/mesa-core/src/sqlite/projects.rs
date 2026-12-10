//! Project rows and the `app_meta` active-project pointer.

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use mesa_proto::ProjectSummary;

use crate::error::StoreError;

use super::schema::{
    CLEAR_ACTIVE_PROJECT, DELETE_META, DELETE_PROJECT, INSERT_PROJECT, SELECT_META, SELECT_PROJECT,
    SELECT_PROJECTS, TOUCH_PROJECT, UPDATE_PROJECT_GIT, UPSERT_META,
};
use super::SqliteStore;

const ACTIVE_PROJECT_KEY: &str = "active_project_id";

/// Raw column tuple of one `projects` row.
type RawProject = (
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
);

fn project_row(row: &Row<'_>) -> Result<RawProject, rusqlite::Error> {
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
}

fn decode_project(raw: RawProject) -> ProjectSummary {
    let (id, name, root_path, git_remote, default_branch, created, opened, auto_commit) = raw;
    ProjectSummary {
        id,
        name,
        root_path,
        git_remote,
        default_branch,
        created_at_ms: created as u64,
        last_opened_at_ms: opened as u64,
        auto_commit: auto_commit.map(|value| value != 0),
    }
}

impl SqliteStore {
    /// Insert a project row in an immediate transaction.
    pub(crate) fn create_project_impl(
        &mut self,
        project: &ProjectSummary,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            INSERT_PROJECT,
            params![
                project.id.as_str(),
                project.name.as_str(),
                project.root_path.as_str(),
                project.git_remote.as_str(),
                project.default_branch.as_str(),
                project.created_at_ms as i64,
                project.last_opened_at_ms as i64,
                project.auto_commit.map(i64::from),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Most recently opened projects first.
    pub(crate) fn list_projects_impl(&self) -> Result<Vec<ProjectSummary>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_PROJECTS)?;
        let rows = stmt
            .query_map([], project_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().map(decode_project).collect())
    }

    /// Look up one project, or `None` when the id is unknown.
    pub(crate) fn get_project_impl(&self, id: &str) -> Result<Option<ProjectSummary>, StoreError> {
        let raw: Option<RawProject> = self
            .conn
            .query_row(SELECT_PROJECT, params![id], project_row)
            .optional()?;
        Ok(raw.map(decode_project))
    }

    /// Delete a project, clear a stale active pointer and null session links.
    pub(crate) fn delete_project_impl(&mut self, id: &str) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(DELETE_PROJECT, params![id])?;
        tx.execute(CLEAR_ACTIVE_PROJECT, params![id])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Bump a project's last-opened timestamp.
    pub(crate) fn touch_project_impl(&mut self, id: &str, at_ms: u64) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(TOUCH_PROJECT, params![id, at_ms as i64])?;
        tx.commit()?;
        Ok(())
    }

    /// Remember a project's git remote and default branch.
    pub(crate) fn update_project_git_impl(
        &mut self,
        id: &str,
        remote: &str,
        branch: &str,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(UPDATE_PROJECT_GIT, params![id, remote, branch])?;
        tx.commit()?;
        Ok(())
    }

    /// Persist the active project id, removing the meta row for `None`/empty.
    pub(crate) fn set_active_project_impl(&mut self, id: Option<&str>) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match id.filter(|value| !value.is_empty()) {
            Some(value) => {
                tx.execute(UPSERT_META, params![ACTIVE_PROJECT_KEY, value])?;
            }
            None => {
                tx.execute(DELETE_META, params![ACTIVE_PROJECT_KEY])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Read the active project id, treating an empty value as unset.
    pub(crate) fn active_project_id_impl(&self) -> Result<Option<String>, StoreError> {
        let value: Option<String> = self
            .conn
            .query_row(SELECT_META, params![ACTIVE_PROJECT_KEY], |row| row.get(0))
            .optional()?;
        Ok(value.filter(|id| !id.is_empty()))
    }
}
