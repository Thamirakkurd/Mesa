//! Session rows and the `app_meta` active-session pointer.

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use crate::conversation::{
    AppData, AppearanceMode, MessagePageData, SessionSummary, ThinkingLevel,
};
use crate::error::StoreError;

use super::schema::{
    CLEAR_ACTIVE_SESSION, DELETE_META, DELETE_SESSION, INSERT_SESSION, RENAME_SESSION, SELECT_META,
    SELECT_SESSION, SELECT_SESSIONS, UPDATE_SESSION_MODEL, UPSERT_META,
};
use super::SqliteStore;

const ACTIVE_SESSION_KEY: &str = "active_session_id";

/// `app_meta` key holding the persisted Dark/Light/System palette.
const APPEARANCE_KEY: &str = "appearance";

/// `app_meta` key holding the global auto-commit-after-turn flag.
const AUTO_COMMIT_GLOBAL_KEY: &str = "auto_commit_global";

/// Raw column tuple of one `sessions` row, decoded after reading.
type RawSession = (
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<String>,
);

/// Read the eight persisted columns without interpreting the thinking tier.
fn session_row(row: &Row<'_>) -> Result<RawSession, rusqlite::Error> {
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

/// Decode a raw row, rejecting an unknown thinking tier as corruption.
fn decode_session(raw: RawSession) -> Result<SessionSummary, StoreError> {
    let (id, title, provider_id, model_id, thinking, created, updated, project_id) = raw;
    let thinking_level = match ThinkingLevel::parse(&thinking) {
        Some(level) => level,
        None => return Err(StoreError::Corrupt(thinking)),
    };
    Ok(SessionSummary {
        id,
        title,
        provider_id,
        model_id,
        thinking_level,
        created_at_ms: created as u64,
        updated_at_ms: updated as u64,
        project_id,
    })
}

impl SqliteStore {
    /// Insert one session in an immediate transaction.
    pub(crate) fn create_session_impl(&mut self, s: &SessionSummary) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            INSERT_SESSION,
            params![
                s.id.as_str(),
                s.title.as_str(),
                s.provider_id.as_str(),
                s.model_id.as_str(),
                s.thinking_level.as_str(),
                s.created_at_ms as i64,
                s.updated_at_ms as i64,
                s.project_id.as_deref(),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Newest-updated sessions first, at most `limit` of them.
    pub(crate) fn list_sessions_impl(
        &self,
        limit: usize,
    ) -> Result<Vec<SessionSummary>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_SESSIONS)?;
        let rows = stmt
            .query_map(params![limit as i64], session_row)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(decode_session).collect()
    }

    /// Look up one session, or `None` when the id is unknown.
    pub(crate) fn get_session_impl(&self, id: &str) -> Result<Option<SessionSummary>, StoreError> {
        let raw: Option<RawSession> = self
            .conn
            .query_row(SELECT_SESSION, params![id], session_row)
            .optional()?;
        raw.map(decode_session).transpose()
    }

    /// Change a title and bump the session's update time.
    pub(crate) fn rename_session_impl(
        &mut self,
        id: &str,
        title: &str,
        at_ms: u64,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(RENAME_SESSION, params![id, title, at_ms as i64])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Change a session's provider, model and thinking tier atomically.
    pub(crate) fn update_session_model_impl(
        &mut self,
        id: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
        at_ms: u64,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            UPDATE_SESSION_MODEL,
            params![id, provider_id, model_id, thinking.as_str(), at_ms as i64],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Cascade-delete a session and clear a stale active pointer in one step.
    pub(crate) fn delete_session_impl(&mut self, id: &str) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(DELETE_SESSION, params![id])?;
        tx.execute(CLEAR_ACTIVE_SESSION, params![id])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Persist the active id, or delete the meta row for `None`/empty input.
    pub(crate) fn set_active_session_impl(&mut self, id: Option<&str>) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match id.filter(|value| !value.is_empty()) {
            Some(value) => {
                tx.execute(UPSERT_META, params![ACTIVE_SESSION_KEY, value])?;
            }
            None => {
                tx.execute(DELETE_META, params![ACTIVE_SESSION_KEY])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Read the active session id, treating an empty value as unset.
    pub(crate) fn active_session_id_impl(&self) -> Result<Option<String>, StoreError> {
        let value: Option<String> = self
            .conn
            .query_row(SELECT_META, params![ACTIVE_SESSION_KEY], |row| row.get(0))
            .optional()?;
        Ok(value.filter(|id| !id.is_empty()))
    }

    /// Assemble sessions, valid active replay and providers for attach.
    pub(crate) fn load_app_data_impl(
        &self,
        message_limit: usize,
        session_limit: usize,
    ) -> Result<AppData, StoreError> {
        let sessions = self.list_sessions_impl(session_limit)?;
        let providers = self.list_provider_configs_impl()?;
        let projects = self.list_projects_impl()?;
        let active_project_id = self.active_project_id_impl()?;
        let mcp_servers = self.list_mcp_servers_impl()?;
        let skills = self.list_skills_impl()?;
        let active = match self.active_session_id_impl()? {
            Some(id) if self.get_session_impl(&id)?.is_some() => Some(id),
            _ => None,
        };
        let checkpoints = match &active {
            Some(id) => self.list_session_checkpoints_impl(id)?,
            None => Vec::new(),
        };
        let auto_commit_global = self
            .get_meta_impl(AUTO_COMMIT_GLOBAL_KEY)?
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
        let sectioned_runs = match &active {
            Some(id) => self.list_sectioned_runs_impl(id)?,
            None => Vec::new(),
        };
        let table_runs = match &active {
            Some(id) => self.list_table_runs_impl(id)?,
            None => Vec::new(),
        };
        let page = match &active {
            Some(id) => self.latest_messages_impl(id, message_limit)?,
            None => MessagePageData::default(),
        };
        Ok(AppData {
            sessions,
            active_session_id: active,
            messages: page.messages,
            has_more_messages: page.has_more,
            providers,
            projects,
            active_project_id,
            mcp_servers,
            skills,
            checkpoints,
            auto_commit_global,
            sectioned_runs,
            table_runs,
        })
    }

    /// Persisted palette, defaulting to `Dark` for a missing or unknown value.
    pub(crate) fn appearance_impl(&self) -> Result<AppearanceMode, StoreError> {
        let raw = self.get_meta_impl(APPEARANCE_KEY)?;
        Ok(raw
            .as_deref()
            .and_then(AppearanceMode::parse)
            .unwrap_or_default())
    }

    /// Persist the palette selected in Settings.
    pub(crate) fn set_appearance_impl(&mut self, mode: AppearanceMode) -> Result<(), StoreError> {
        self.set_meta_impl(APPEARANCE_KEY, Some(mode.as_str()))
    }
}
