//! SQLite-backed synchronous store with an in-memory delta buffer.

mod backup;
mod checkpoints;
mod harness_models;
mod harness_prefs;
mod harness_sessions;
mod mcp_servers;
mod memory;
mod message_files;
mod messages;
mod migrate;
mod proc_events;
mod projects;
mod providers;
mod schema;
pub mod search;
mod sectioned;
mod sessions;
mod skills;
mod snapshot;
mod table;
mod ui_drafts;
pub mod usage;
mod workflows;

use std::path::Path;

use mesa_proto::StateSnapshot;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::clock::now_ms;
use crate::conversation::{
    AppData, AppearanceMode, ChatMessage, ConversationStore, ExportData, HarnessModelEntry,
    HarnessPrefRow, McpServerConfig, MessageFinal, MessagePageData, MessageUsage, ProjectSummary,
    ProviderConfig, SearchHit, SectionSummary, SectionedRunSummary, SectionedSettings,
    SessionSummary, SkillRow, TableRunSummary, TableSeatSummary, ThinkingLevel,
    TurnCheckpointSummary, UsageEvent, UsageSummary,
};
use crate::error::StoreError;
use crate::proc_event::{ProcEvent, ProcEventKind};
use crate::run::{can_transition, status_as_str, status_from_str, RunId, RunStatus, Transition};
use crate::store::Store;

pub use backup::verify_sqlite_file;
pub use migrate::SCHEMA_VERSION;
pub use snapshot::tail_on_char_boundary;

/// A synchronous append-only store backed by SQLite in WAL mode.
pub struct SqliteStore {
    conn: Connection,
    pending: Vec<(RunId, String)>,
}

impl SqliteStore {
    /// Open a file-backed store, creating the schema when the file is new.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        Ok(Self {
            conn: init(conn)?,
            pending: Vec::new(),
        })
    }

    /// Open a store whose database lives entirely in memory.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        Ok(Self {
            conn: init(conn)?,
            pending: Vec::new(),
        })
    }

    /// Whether any Spike 1 delta is buffered in memory awaiting a flush.
    ///
    /// The writer thread checks this each iteration: with nothing pending
    /// it blocks on the channel with no timeout (zero idle wake-ups),
    /// and only arms the flush-interval timeout while deltas are pending.
    pub fn has_pending_deltas(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Diagnostic helper: event kinds for `run_id`, ordered by event id.
    ///
    /// Deliberately not gated behind `cfg(test)` so downstream harnesses can
    /// assert the exact durable order of deltas and transitions.
    pub fn debug_event_kinds(&self, run_id: RunId) -> Result<Vec<String>, StoreError> {
        let mut stmt = self.conn.prepare(schema::SELECT_EVENT_KINDS)?;
        let rows = stmt.query_map(params![run_id as i64], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}

/// Apply pragmas and the idempotent migration to a fresh connection.
fn init(conn: Connection) -> Result<Connection, StoreError> {
    // An in-memory database reports "memory" instead of "wal". The returned
    // value is informational only, so the checked result is discarded.
    let _ =
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0));
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    migrate::migrate(&conn)?;
    Ok(conn)
}

/// Read and validate the persisted status of a run.
fn current_status(tx: &Transaction<'_>, run_id: RunId) -> Result<Option<RunStatus>, StoreError> {
    let raw: Option<String> = tx
        .query_row(schema::SELECT_STATUS, params![run_id as i64], |row| {
            row.get::<_, String>(0)
        })
        .optional()?;
    match raw {
        Some(value) => match status_from_str(&value) {
            Some(status) => Ok(Some(status)),
            None => Err(StoreError::CorruptStatus(value)),
        },
        None => Ok(None),
    }
}

/// Insert or update the run row that owns the transition.
fn upsert_run(tx: &Transaction<'_>, t: &Transition) -> Result<(), StoreError> {
    tx.execute(
        schema::UPSERT_RUN,
        params![t.run_id as i64, status_as_str(t.to), t.at_ms as i64],
    )?;
    Ok(())
}

/// Append one lifecycle transition event.
fn insert_transition(tx: &Transaction<'_>, t: &Transition) -> Result<(), StoreError> {
    tx.execute(
        schema::INSERT_TRANSITION,
        params![t.run_id as i64, status_as_str(t.to), t.at_ms as i64],
    )?;
    Ok(())
}

/// Append all buffered deltas in their original order.
fn insert_deltas(
    tx: &Transaction<'_>,
    pending: &[(RunId, String)],
    at_ms: u64,
) -> Result<(), StoreError> {
    let mut stmt = tx.prepare(schema::INSERT_DELTA)?;
    for (run_id, text) in pending {
        stmt.execute(params![*run_id as i64, text, at_ms as i64])?;
    }
    Ok(())
}

/// Select every run that is still marked as running on daemon boot.
fn stale_run_ids(tx: &Transaction<'_>) -> Result<Vec<RunId>, StoreError> {
    let mut stmt = tx.prepare(schema::SELECT_STALE_RUNS)?;
    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
    Ok(rows
        .map(|row| row.map(|id| id as RunId))
        .collect::<Result<Vec<_>, _>>()?)
}

/// Flip stale runs to interrupted and append a transition event for each one.
fn mark_interrupted(tx: &Transaction<'_>, ids: &[RunId], now: i64) -> Result<(), StoreError> {
    {
        let mut stmt = tx.prepare(schema::INTERRUPT_RUN)?;
        for id in ids {
            stmt.execute(params![now, *id as i64])?;
        }
    }
    {
        let mut stmt = tx.prepare(schema::INSERT_INTERRUPT_EVENT)?;
        for id in ids {
            stmt.execute(params![*id as i64, now])?;
        }
    }
    Ok(())
}

impl Store for SqliteStore {
    fn push_delta(&mut self, run_id: RunId, text: &str) {
        self.pending.push((run_id, text.to_owned()));
    }

    fn pending_len(&self) -> usize {
        self.pending.len()
    }

    fn flush_deltas(&mut self) -> Result<usize, StoreError> {
        if self.pending.is_empty() {
            return Ok(0);
        }
        let count = self.pending.len();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_deltas(&tx, &self.pending, now_ms())?;
        tx.commit()?;
        self.pending.clear();
        Ok(count)
    }

    fn commit_transition(&mut self, t: &Transition) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let from = current_status(&tx, t.run_id)?;
        if !can_transition(from, t.to) {
            return Err(StoreError::InvalidTransition {
                run_id: t.run_id,
                from,
                to: t.to,
            });
        }
        upsert_run(&tx, t)?;
        if t.to == RunStatus::Running {
            insert_transition(&tx, t)?;
            insert_deltas(&tx, &self.pending, t.at_ms)?;
        } else {
            insert_deltas(&tx, &self.pending, t.at_ms)?;
            insert_transition(&tx, t)?;
        }
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }

    fn mark_stale_running_interrupted(&mut self) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids = stale_run_ids(&tx)?;
        let now = now_ms() as i64;
        mark_interrupted(&tx, &ids, now)?;
        let count = ids.len();
        tx.commit()?;
        Ok(count)
    }

    fn load_snapshot(&self) -> Result<StateSnapshot, StoreError> {
        self.load_snapshot_impl()
    }

    fn record_proc_event(&mut self, ev: &ProcEvent) -> Result<(), StoreError> {
        self.record_proc_event_impl(ev)
    }

    fn recent_proc_events(&self, limit: usize) -> Result<Vec<ProcEvent>, StoreError> {
        self.recent_proc_events_impl(limit)
    }

    fn latest_proc_event(&self, kind: ProcEventKind) -> Result<Option<ProcEvent>, StoreError> {
        self.latest_proc_event_impl(kind)
    }
}

/// Phase 1 conversation contract: thin delegation to the topic sub-modules.
impl ConversationStore for SqliteStore {
    fn create_session(&mut self, s: &SessionSummary) -> Result<(), StoreError> {
        self.create_session_impl(s)
    }

    fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>, StoreError> {
        self.list_sessions_impl(limit)
    }

    fn get_session(&self, id: &str) -> Result<Option<SessionSummary>, StoreError> {
        self.get_session_impl(id)
    }

    fn rename_session(&mut self, id: &str, title: &str, at_ms: u64) -> Result<bool, StoreError> {
        self.rename_session_impl(id, title, at_ms)
    }

    fn update_session_model(
        &mut self,
        id: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
        at_ms: u64,
    ) -> Result<bool, StoreError> {
        self.update_session_model_impl(id, provider_id, model_id, thinking, at_ms)
    }

    fn delete_session(&mut self, id: &str) -> Result<bool, StoreError> {
        self.delete_session_impl(id)
    }

    fn set_active_session(&mut self, id: Option<&str>) -> Result<(), StoreError> {
        self.set_active_session_impl(id)
    }

    fn active_session_id(&self) -> Result<Option<String>, StoreError> {
        self.active_session_id_impl()
    }

    fn insert_message(&mut self, m: &ChatMessage) -> Result<(), StoreError> {
        self.insert_message_impl(m)
    }

    fn update_message_progress(
        &mut self,
        id: &str,
        content: &str,
        thinking: &str,
    ) -> Result<(), StoreError> {
        self.update_message_progress_impl(id, content, thinking)
    }

    fn finalize_message(&mut self, f: &MessageFinal) -> Result<(), StoreError> {
        self.finalize_message_impl(f)
    }

    fn latest_messages(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<MessagePageData, StoreError> {
        self.latest_messages_impl(session_id, limit)
    }

    fn messages_before(
        &self,
        session_id: &str,
        before_message_id: &str,
        limit: usize,
    ) -> Result<MessagePageData, StoreError> {
        self.messages_before_impl(session_id, before_message_id, limit)
    }

    fn mark_streaming_messages_interrupted(&mut self) -> Result<usize, StoreError> {
        self.mark_streaming_messages_interrupted_impl()
    }

    fn list_provider_configs(&self) -> Result<Vec<ProviderConfig>, StoreError> {
        self.list_provider_configs_impl()
    }

    fn get_provider_config(&self, id: &str) -> Result<Option<ProviderConfig>, StoreError> {
        self.get_provider_config_impl(id)
    }

    fn save_provider_config(&mut self, c: &ProviderConfig) -> Result<(), StoreError> {
        self.save_provider_config_impl(c)
    }

    fn load_app_data(
        &self,
        message_limit: usize,
        session_limit: usize,
    ) -> Result<AppData, StoreError> {
        self.load_app_data_impl(message_limit, session_limit)
    }

    fn create_project(&mut self, project: &ProjectSummary) -> Result<(), StoreError> {
        self.create_project_impl(project)
    }

    fn list_projects(&self) -> Result<Vec<ProjectSummary>, StoreError> {
        self.list_projects_impl()
    }

    fn get_project(&self, id: &str) -> Result<Option<ProjectSummary>, StoreError> {
        self.get_project_impl(id)
    }

    fn delete_project(&mut self, id: &str) -> Result<bool, StoreError> {
        self.delete_project_impl(id)
    }

    fn touch_project(&mut self, id: &str, at_ms: u64) -> Result<(), StoreError> {
        self.touch_project_impl(id, at_ms)
    }

    fn update_project_git(
        &mut self,
        id: &str,
        remote: &str,
        branch: &str,
    ) -> Result<(), StoreError> {
        self.update_project_git_impl(id, remote, branch)
    }

    fn set_active_project(&mut self, id: Option<&str>) -> Result<(), StoreError> {
        self.set_active_project_impl(id)
    }

    fn active_project_id(&self) -> Result<Option<String>, StoreError> {
        self.active_project_id_impl()
    }

    fn harness_session(
        &self,
        session_id: &str,
        harness: &str,
    ) -> Result<Option<String>, StoreError> {
        self.harness_session_impl(session_id, harness)
    }

    fn set_harness_session(
        &mut self,
        session_id: &str,
        harness: &str,
        cli_session_id: &str,
        at_ms: u64,
    ) -> Result<(), StoreError> {
        self.set_harness_session_impl(session_id, harness, cli_session_id, at_ms)
    }

    fn set_message_files(&mut self, message_id: &str, files: &str) -> Result<(), StoreError> {
        self.set_message_files_impl(message_id, files)
    }

    fn message_files(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.message_files_impl(session_id, limit)
    }

    fn harness_prefs(&self) -> Result<Vec<HarnessPrefRow>, StoreError> {
        self.harness_prefs_impl()
    }

    fn set_harness_pref(&mut self, pref: &HarnessPrefRow, at_ms: u64) -> Result<(), StoreError> {
        self.set_harness_pref_impl(pref, at_ms)
    }

    fn harness_models(&self, harness: &str) -> Result<Vec<HarnessModelEntry>, StoreError> {
        self.harness_models_impl(harness)
    }

    fn replace_harness_models(
        &mut self,
        harness: &str,
        models: &[HarnessModelEntry],
        at_ms: u64,
    ) -> Result<(), StoreError> {
        self.replace_harness_models_impl(harness, models, at_ms)
    }

    fn get_meta(&self, key: &str) -> Result<Option<String>, StoreError> {
        self.get_meta_impl(key)
    }

    fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        self.get_setting_impl(key)
    }

    fn set_meta(&mut self, key: &str, value: Option<&str>) -> Result<(), StoreError> {
        self.set_meta_impl(key, value)
    }

    fn appearance(&self) -> Result<AppearanceMode, StoreError> {
        self.appearance_impl()
    }

    fn set_appearance(&mut self, mode: AppearanceMode) -> Result<(), StoreError> {
        self.set_appearance_impl(mode)
    }

    fn list_mcp_servers(&self) -> Result<Vec<McpServerConfig>, StoreError> {
        self.list_mcp_servers_impl()
    }

    fn save_mcp_server(&mut self, server: &McpServerConfig, at_ms: u64) -> Result<(), StoreError> {
        self.save_mcp_server_impl(server, at_ms)
    }

    fn toggle_mcp_server(
        &mut self,
        id: &str,
        enabled: bool,
        at_ms: u64,
    ) -> Result<bool, StoreError> {
        self.toggle_mcp_server_impl(id, enabled, at_ms)
    }

    fn delete_mcp_server(&mut self, id: &str) -> Result<bool, StoreError> {
        self.delete_mcp_server_impl(id)
    }

    fn list_skills(&self) -> Result<Vec<SkillRow>, StoreError> {
        self.list_skills_impl()
    }

    fn get_skill(&self, slug: &str) -> Result<Option<SkillRow>, StoreError> {
        self.get_skill_impl(slug)
    }

    fn save_skill(&mut self, skill: &SkillRow, at_ms: u64) -> Result<(), StoreError> {
        self.save_skill_impl(skill, at_ms)
    }

    fn toggle_skill(&mut self, slug: &str, enabled: bool, at_ms: u64) -> Result<bool, StoreError> {
        self.toggle_skill_impl(slug, enabled, at_ms)
    }

    fn delete_skill(&mut self, slug: &str) -> Result<bool, StoreError> {
        self.delete_skill_impl(slug)
    }

    fn vacuum_into(&self, dest: &Path) -> Result<(), StoreError> {
        self.vacuum_into_impl(dest)
    }

    fn upsert_checkpoint(
        &mut self,
        checkpoint: &TurnCheckpointSummary,
        session_id: &str,
        project_id: &str,
        pre_ref: &str,
        post_ref: &str,
        created_at_ms: u64,
    ) -> Result<(), StoreError> {
        self.upsert_checkpoint_impl(
            checkpoint,
            session_id,
            project_id,
            pre_ref,
            post_ref,
            created_at_ms,
        )
    }

    fn get_checkpoint(
        &self,
        message_id: &str,
    ) -> Result<Option<TurnCheckpointSummary>, StoreError> {
        self.get_checkpoint_impl(message_id)
    }

    fn checkpoint_refs(
        &self,
        message_id: &str,
    ) -> Result<Option<(String, String, String)>, StoreError> {
        self.checkpoint_refs_impl(message_id)
    }

    fn list_session_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<TurnCheckpointSummary>, StoreError> {
        self.list_session_checkpoints_impl(session_id)
    }

    fn mark_checkpoint_reverted(&mut self, message_id: &str) -> Result<(), StoreError> {
        self.mark_checkpoint_reverted_impl(message_id)
    }

    fn set_project_auto_commit(
        &mut self,
        project_id: &str,
        mode: Option<bool>,
    ) -> Result<(), StoreError> {
        self.set_project_auto_commit_impl(project_id, mode)
    }

    fn upsert_sectioned_run(
        &mut self,
        run: &SectionedRunSummary,
        created_at_ms: u64,
    ) -> Result<(), StoreError> {
        self.upsert_sectioned_run_impl(run, created_at_ms)
    }

    fn upsert_section(&mut self, section: &SectionSummary) -> Result<(), StoreError> {
        self.upsert_section_impl(section)
    }

    fn delete_section(&mut self, section_id: &str) -> Result<(), StoreError> {
        self.delete_section_impl(section_id)
    }

    fn list_sectioned_runs(
        &self,
        session_id: &str,
    ) -> Result<Vec<SectionedRunSummary>, StoreError> {
        self.list_sectioned_runs_impl(session_id)
    }

    fn fail_interrupted_sectioned_runs(&mut self) -> Result<usize, StoreError> {
        self.fail_interrupted_sectioned_runs_impl()
    }

    fn sectioned_settings(&self) -> Result<SectionedSettings, StoreError> {
        self.sectioned_settings_impl()
    }

    fn set_sectioned_settings(&mut self, settings: &SectionedSettings) -> Result<(), StoreError> {
        self.set_sectioned_settings_impl(settings)
    }

    fn upsert_table_run(
        &mut self,
        run: &TableRunSummary,
        created_at_ms: u64,
    ) -> Result<(), StoreError> {
        self.upsert_table_run_impl(run, created_at_ms)
    }

    fn upsert_table_seat(&mut self, seat: &TableSeatSummary) -> Result<(), StoreError> {
        self.upsert_table_seat_impl(seat)
    }

    fn list_table_runs(&self, session_id: &str) -> Result<Vec<TableRunSummary>, StoreError> {
        self.list_table_runs_impl(session_id)
    }

    fn fail_interrupted_table_runs(&mut self) -> Result<usize, StoreError> {
        self.fail_interrupted_table_runs_impl()
    }

    fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, StoreError> {
        self.search_messages_impl(query, limit)
    }

    fn fts_available(&self) -> Result<bool, StoreError> {
        self.fts_available_impl()
    }

    fn fork_session(&mut self, message_id: &str) -> Result<Option<String>, StoreError> {
        self.fork_session_impl(message_id)
    }

    fn all_messages(&self, session_id: &str) -> Result<Vec<ChatMessage>, StoreError> {
        self.all_messages_impl(session_id)
    }

    fn export_data(&self, session_id: &str) -> Result<Option<ExportData>, StoreError> {
        self.export_data_impl(session_id)
    }

    fn record_usage(&mut self, event: &UsageEvent) -> Result<(), StoreError> {
        self.record_usage_impl(event)
    }

    fn message_usage(&self, message_id: &str) -> Result<Option<MessageUsage>, StoreError> {
        self.message_usage_impl(message_id)
    }

    fn usage_summary(&self, now_ms: u64) -> Result<UsageSummary, StoreError> {
        self.usage_summary_impl(now_ms)
    }

    fn upsert_ui_draft(&self, info: &mesa_proto::UiDraftInfo) -> Result<(), StoreError> {
        SqliteStore::upsert_ui_draft(self, info)
    }

    fn list_ui_drafts(&self) -> Result<Vec<mesa_proto::UiDraftInfo>, StoreError> {
        SqliteStore::list_ui_drafts(self)
    }

    fn delete_ui_draft(&self, project_id: &str) -> Result<(), StoreError> {
        SqliteStore::delete_ui_draft(self, project_id)
    }

    fn record_ui_draft_revision(
        &self,
        rev: &mesa_proto::UiDraftRevision,
    ) -> Result<(), StoreError> {
        SqliteStore::record_ui_draft_revision(self, rev)
    }

    fn list_ui_draft_revisions(
        &self,
        project_id: &str,
    ) -> Result<Vec<mesa_proto::UiDraftRevision>, StoreError> {
        SqliteStore::list_ui_draft_revisions(self, project_id)
    }

    fn upsert_assistant_workflow(
        &self,
        workflow: &mesa_proto::AssistantWorkflowInfo,
    ) -> Result<(), StoreError> {
        SqliteStore::upsert_assistant_workflow(self, workflow)
    }

    fn list_assistant_workflows(
        &self,
    ) -> Result<Vec<mesa_proto::AssistantWorkflowInfo>, StoreError> {
        SqliteStore::list_assistant_workflows(self)
    }

    fn rename_assistant_workflow(
        &self,
        id: &str,
        name: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        SqliteStore::rename_assistant_workflow(self, id, name, now_ms)
    }

    fn bump_assistant_workflow_use(&self, id: &str, now_ms: i64) -> Result<(), StoreError> {
        SqliteStore::bump_assistant_workflow_use(self, id, now_ms)
    }

    fn delete_assistant_workflow(&self, id: &str) -> Result<bool, StoreError> {
        SqliteStore::delete_assistant_workflow(self, id)
    }

    fn upsert_action_edge(
        &self,
        edge: &crate::assistant::memory::ActionEdge,
    ) -> Result<(), StoreError> {
        SqliteStore::upsert_action_edge(self, edge)
    }

    fn find_action_edges(
        &self,
        package: &str,
        screen_sig: &str,
    ) -> Result<Vec<crate::assistant::memory::ActionEdge>, StoreError> {
        SqliteStore::find_action_edges(self, package, screen_sig)
    }

    fn bump_action_edge(&self, id: &str, now_ms: i64) -> Result<(), StoreError> {
        SqliteStore::bump_action_edge(self, id, now_ms)
    }

    fn delete_action_edge(&self, id: &str) -> Result<bool, StoreError> {
        SqliteStore::delete_action_edge(self, id)
    }

    fn clear_action_edges(&self) -> Result<usize, StoreError> {
        SqliteStore::clear_action_edges(self)
    }
}
