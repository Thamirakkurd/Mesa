//! Phase 1 conversation domain: plain data plus the synchronous store contract.
//!
//! The wire-facing row types live in `mesa-proto`; they are re-exported here so
//! callers of [`ConversationStore`] never need to reach past `mesa-core`.
//! No API key value appears in any of these types — only non-secret metadata is
//! persisted or sent to the UI.

use std::path::Path;

pub use mesa_proto::{
    AppearanceMode, ChatMessage, HarnessModelEntry, McpEnvEntry, McpServerConfig, McpTestResult,
    McpTransport, MessageRole, MessageStatus, MessageUsage, ProjectSummary, ProviderConfig,
    SearchHit, SectionSummary, SectionedRunSummary, SectionedSettings, SessionSummary,
    TableRunStatus, TableRunSummary, TableSeatRef, TableSeatStatus, TableSeatSummary,
    ThinkingLevel, ThinkingStep, ToolCallDelta, ToolTraceIteration, TurnCheckpointSummary,
    UsageBucket, UsageSummary,
};

use crate::error::StoreError;

/// Text persisted for a reply whose stream was cut short by a daemon restart.
pub const INTERRUPTED_TEXT: &str = "Interrupted: the runtime restarted before this reply finished.";

/// Terminal state applied to a streaming assistant turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageFinal {
    pub id: String,
    pub content: String,
    pub thinking: String,
    pub status: MessageStatus,
    pub error_text: Option<String>,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    /// Compact JSON list of tool-loop iterations (`ToolTraceIteration`); empty
    /// when the turn issued no API tool calls. Written only here, at
    /// finalization — streaming progress never touches the column.
    pub tool_trace: String,
    /// Prompt-cache read tokens (subset of the total input count).
    pub cached_input_tokens: u32,
    /// Reasoning/thinking tokens reported beside the output count.
    pub thinking_tokens: u32,
    /// Inline vision images consumed by this turn.
    pub vision_images: u32,
    /// Estimated metered cost in micro-USD; `0` unless billed metered.
    pub usage_cost_micro_usd: u64,
    /// Billing class (`metered`, `free`, `local`, `subscription`).
    pub usage_billing: String,
    pub at_ms: u64,
}

/// One page of replay messages, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessagePageData {
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
}

/// One stored tool-trace iteration kept for generation replay: the batch
/// boundary the flattened UI projection ([`ChatMessage::tool_trace`]) loses.
///
/// Deliberately has no `thinking` field: private reasoning is never replayed,
/// so it is not even carried into the replay path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayIteration {
    /// Narration the model streamed before this iteration's calls.
    pub text: String,
    pub calls: Vec<mesa_proto::ToolTraceCall>,
    pub results: Vec<mesa_proto::ToolTraceResult>,
}

/// One replay row: the unchanged flattened message plus its stored
/// iteration boundaries. `iterations` is empty for rows without a trace,
/// legacy rows and damaged traces, which replay through the flat fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayMessage {
    pub message: ChatMessage,
    pub iterations: Vec<ReplayIteration>,
}

/// One replay page, oldest first, with the same `has_more` meaning as
/// [`MessagePageData`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayPage {
    pub messages: Vec<ReplayMessage>,
    pub has_more: bool,
}

/// Byte and row bounds for [`ConversationStore::older_context`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExcerptLimits {
    /// Recent earlier user messages to return besides the first one.
    pub max_recent_users: usize,
    /// Per-message byte limit (cut on a character boundary).
    pub per_field_bytes: usize,
    /// Total byte limit over every returned excerpt.
    pub total_bytes: usize,
}

impl Default for ExcerptLimits {
    fn default() -> Self {
        Self {
            max_recent_users: 6,
            per_field_bytes: 1200,
            total_bytes: 4000,
        }
    }
}

/// Bounded same-chat excerpts of messages older than a replay window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OlderContext {
    /// Messages of the chat strictly older than the window.
    pub older_rows: usize,
    /// The chat's first user message (the original objective), if older
    /// than the window and non-blank.
    pub first_user: Option<String>,
    /// Recent earlier user messages before the window, oldest first.
    pub recent_users: Vec<String>,
    /// True when `first_user` is the same stored row as `recent_users[0]`.
    /// It is listed once there, so a caller can skip that entry instead of
    /// repeating the goal. Distinct rows with equal text are never merged.
    pub first_user_in_recent: bool,
}

/// Cut `text` to at most `limit` bytes on a character boundary.
pub fn truncate_excerpt(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Collect one bounded excerpt: trim, drop blanks, cut on a character
/// boundary and charge the cut bytes to `budget`. Returns false when the
/// text is blank or nothing fit.
pub fn push_excerpt(
    out: &mut Vec<String>,
    text: &str,
    per_field_bytes: usize,
    budget: &mut usize,
) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return false;
    }
    let cut = truncate_excerpt(text, per_field_bytes.min(*budget));
    if cut.is_empty() {
        return false;
    }
    *budget -= cut.len();
    out.push(cut);
    true
}

/// Everything the UI needs for a cold-start or renderer-reattach.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppData {
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub has_more_messages: bool,
    pub providers: Vec<ProviderConfig>,
    pub projects: Vec<ProjectSummary>,
    pub active_project_id: Option<String>,
    /// MCP registry rows; secret entries carry only their vault slot.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Non-secret installed skill metadata rows.
    pub skills: Vec<SkillRow>,
    /// Per-message Git checkpoint summaries for the active session.
    pub checkpoints: Vec<TurnCheckpointSummary>,
    /// Global auto-commit-after-turn default.
    pub auto_commit_global: bool,
    /// Recent sectioned turns for the active session.
    pub sectioned_runs: Vec<SectionedRunSummary>,
    /// Recent Table Mode runs for the active session.
    pub table_runs: Vec<TableRunSummary>,
}

/// Non-secret per-harness CLI preferences (no token or key is ever stored).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessPrefRow {
    pub harness: String,
    pub permission_mode: String,
    pub model_override: String,
}

/// SQLite row for one installed `SKILL.md` skill; optional folders live on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillRow {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub source_url: String,
    pub enabled: bool,
}

/// One persisted usage-telemetry row (`usage_events`): token counts, the
/// estimated USD cost in micro-USD and the billing class for one turn.
/// Pure numbers and non-secret ids — never message content or credentials.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageEvent {
    pub message_id: String,
    pub session_id: String,
    pub provider_id: String,
    pub model_id: String,
    /// `api`, or the CLI harness name (`agy`/`claude`/`deepseek`).
    pub harness: String,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub vision_images: u64,
    pub cost_micro_usd: u64,
    pub billing: crate::pricing::Billing,
    pub created_at_ms: u64,
}

/// Everything the Markdown exporter needs for one session, in replay order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportData {
    pub session: SessionSummary,
    pub messages: Vec<ChatMessage>,
    pub sectioned_runs: Vec<SectionedRunSummary>,
    pub table_runs: Vec<TableRunSummary>,
}

/// Synchronous, FFI-free CRUD for sessions, messages and provider metadata.
///
/// Every mutation writes in a single `Immediate` transaction so a crash can
/// never leave a half-applied turn or a dangling active-session pointer.
pub trait ConversationStore {
    /// Insert a new session row verbatim.
    fn create_session(&mut self, s: &SessionSummary) -> Result<(), StoreError>;

    /// Newest-updated sessions first, at most `limit` of them.
    fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>, StoreError>;

    /// Look up one session, or `None` when the id is unknown.
    fn get_session(&self, id: &str) -> Result<Option<SessionSummary>, StoreError>;

    /// Change a session title and touch its update time.
    fn rename_session(&mut self, id: &str, title: &str, at_ms: u64) -> Result<bool, StoreError>;

    /// Change the provider/model/thinking tier for a session.
    fn update_session_model(
        &mut self,
        id: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
        at_ms: u64,
    ) -> Result<bool, StoreError>;

    /// Delete a session, cascading its messages and clearing a stale active id.
    fn delete_session(&mut self, id: &str) -> Result<bool, StoreError>;

    /// Persist the active session id, removing the row for `None` or `""`.
    fn set_active_session(&mut self, id: Option<&str>) -> Result<(), StoreError>;

    /// Read the active session id, if one is set.
    fn active_session_id(&self) -> Result<Option<String>, StoreError>;

    /// Insert a message and advance its session's update time.
    fn insert_message(&mut self, m: &ChatMessage) -> Result<(), StoreError>;

    /// Overwrite content/thinking while the turn is still streaming.
    fn update_message_progress(
        &mut self,
        id: &str,
        content: &str,
        thinking: &str,
    ) -> Result<(), StoreError>;

    /// Apply the terminal state, token counts and error text to one turn.
    fn finalize_message(&mut self, f: &MessageFinal) -> Result<(), StoreError>;

    /// The newest `limit` messages of a session, oldest first.
    fn latest_messages(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<MessagePageData, StoreError>;

    /// The `limit` messages strictly older than an anchor, oldest first.
    fn messages_before(
        &self,
        session_id: &str,
        before_message_id: &str,
        limit: usize,
    ) -> Result<MessagePageData, StoreError>;

    /// The newest `limit` messages for generation replay: the same rows as
    /// [`Self::latest_messages`] plus each row's stored trace iterations.
    ///
    /// The default wraps `latest_messages` with no iterations, so a store
    /// that cannot expose boundaries replays through the flat fallback.
    fn latest_replay_messages(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<ReplayPage, StoreError> {
        let page = self.latest_messages(session_id, limit)?;
        Ok(ReplayPage {
            messages: page
                .messages
                .into_iter()
                .map(|message| ReplayMessage {
                    message,
                    iterations: Vec::new(),
                })
                .collect(),
            has_more: page.has_more,
        })
    }

    /// Bounded excerpts of this chat's messages strictly older than
    /// `before_message_id` (the oldest replayed row). Only user text is
    /// projected, with per-field and total byte limits, from this session
    /// alone. The default reports nothing older.
    fn older_context(
        &self,
        _session_id: &str,
        _before_message_id: &str,
        _limits: &ExcerptLimits,
    ) -> Result<OlderContext, StoreError> {
        Ok(OlderContext::default())
    }

    /// Mark every still-streaming turn errored after a daemon restart.
    fn mark_streaming_messages_interrupted(&mut self) -> Result<usize, StoreError>;

    /// All provider rows in [`mesa_proto::PROVIDER_IDS`] order.
    fn list_provider_configs(&self) -> Result<Vec<ProviderConfig>, StoreError>;

    /// Look up one provider's non-secret metadata.
    fn get_provider_config(&self, id: &str) -> Result<Option<ProviderConfig>, StoreError>;

    /// Upsert a provider's non-secret metadata.
    fn save_provider_config(&mut self, c: &ProviderConfig) -> Result<(), StoreError>;

    /// Assemble sessions, active replay, and providers in one read pass.
    fn load_app_data(
        &self,
        message_limit: usize,
        session_limit: usize,
    ) -> Result<AppData, StoreError>;

    /// Insert a project row verbatim.
    fn create_project(&mut self, project: &ProjectSummary) -> Result<(), StoreError>;

    /// Most recently opened projects first.
    fn list_projects(&self) -> Result<Vec<ProjectSummary>, StoreError>;

    /// Look up one project, or `None` when the id is unknown.
    fn get_project(&self, id: &str) -> Result<Option<ProjectSummary>, StoreError>;

    /// Delete a project, nulling its sessions' links and clearing the pointer.
    fn delete_project(&mut self, id: &str) -> Result<bool, StoreError>;

    /// Bump a project's last-opened timestamp.
    fn touch_project(&mut self, id: &str, at_ms: u64) -> Result<(), StoreError>;

    /// Update a project's git remote and default branch.
    fn update_project_git(
        &mut self,
        id: &str,
        remote: &str,
        branch: &str,
    ) -> Result<(), StoreError>;

    /// Persist the active project id, removing the row for `None` or `""`.
    fn set_active_project(&mut self, id: Option<&str>) -> Result<(), StoreError>;

    /// Read the active project id, if one is set.
    fn active_project_id(&self) -> Result<Option<String>, StoreError>;

    /// Latest CLI session id for one harness in one chat session.
    fn harness_session(
        &self,
        session_id: &str,
        harness: &str,
    ) -> Result<Option<String>, StoreError>;

    /// Upsert the CLI session id used to resume a harness chat turn.
    fn set_harness_session(
        &mut self,
        session_id: &str,
        harness: &str,
        cli_session_id: &str,
        at_ms: u64,
    ) -> Result<(), StoreError>;

    /// Every persisted harness preference row, ordered by harness name.
    fn harness_prefs(&self) -> Result<Vec<HarnessPrefRow>, StoreError>;

    /// Upsert one harness's non-secret CLI preferences.
    fn set_harness_pref(&mut self, pref: &HarnessPrefRow, at_ms: u64) -> Result<(), StoreError>;

    /// Cached CLI model discovery for one harness, in the CLI's order.
    fn harness_models(&self, harness: &str) -> Result<Vec<HarnessModelEntry>, StoreError>;

    /// Replace the cached model rows for one harness atomically.
    fn replace_harness_models(
        &mut self,
        harness: &str,
        models: &[HarnessModelEntry],
        at_ms: u64,
    ) -> Result<(), StoreError>;

    /// Read one `app_meta` string setting.
    fn get_meta(&self, key: &str) -> Result<Option<String>, StoreError>;

    /// Read one `app_meta` string setting (spelled like the other
    /// single-row `get_*` getters; identical storage to [`Self::get_meta`]).
    fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError>;

    /// Upsert one `app_meta` string setting, or delete it for `None`.
    fn set_meta(&mut self, key: &str, value: Option<&str>) -> Result<(), StoreError>;

    /// Persisted palette, defaulting to `Dark` when the key is absent.
    fn appearance(&self) -> Result<AppearanceMode, StoreError>;

    /// Persist the selected palette.
    fn set_appearance(&mut self, mode: AppearanceMode) -> Result<(), StoreError>;

    /// Every MCP server row, built-in first then name order.
    fn list_mcp_servers(&self) -> Result<Vec<McpServerConfig>, StoreError>;

    /// Insert or update one MCP server, stripping any value behind a secret
    /// slot before it reaches `env_json`/`headers_json`.
    fn save_mcp_server(&mut self, server: &McpServerConfig, at_ms: u64) -> Result<(), StoreError>;

    /// Enable or disable one server; returns false for an unknown id.
    fn toggle_mcp_server(
        &mut self,
        id: &str,
        enabled: bool,
        at_ms: u64,
    ) -> Result<bool, StoreError>;

    /// Delete one server; built-in rows are protected and report `false`.
    fn delete_mcp_server(&mut self, id: &str) -> Result<bool, StoreError>;

    /// Every installed skill row, slug order.
    fn list_skills(&self) -> Result<Vec<SkillRow>, StoreError>;

    /// Look up one installed skill row, or `None` when the slug is unknown.
    fn get_skill(&self, slug: &str) -> Result<Option<SkillRow>, StoreError>;

    /// Insert or update one skill row.
    fn save_skill(&mut self, row: &SkillRow, at_ms: u64) -> Result<(), StoreError>;

    /// Enable or disable one skill; returns false for an unknown slug.
    fn toggle_skill(&mut self, slug: &str, enabled: bool, at_ms: u64) -> Result<bool, StoreError>;

    /// Delete one skill row; returns false for an unknown slug.
    fn delete_skill(&mut self, slug: &str) -> Result<bool, StoreError>;

    /// Write a self-contained, WAL-checkpointed copy of this database.
    fn vacuum_into(&self, dest: &Path) -> Result<(), StoreError>;

    /// Insert or update one turn checkpoint row.
    fn upsert_checkpoint(
        &mut self,
        checkpoint: &TurnCheckpointSummary,
        session_id: &str,
        project_id: &str,
        pre_ref: &str,
        post_ref: &str,
        created_at_ms: u64,
    ) -> Result<(), StoreError>;

    /// Look up one checkpoint by message id.
    fn get_checkpoint(&self, message_id: &str)
        -> Result<Option<TurnCheckpointSummary>, StoreError>;

    /// The exact Git refs and owning project needed to revert one turn:
    /// `(pre_ref, post_ref, project_id)`.
    fn checkpoint_refs(
        &self,
        message_id: &str,
    ) -> Result<Option<(String, String, String)>, StoreError>;

    /// Every checkpoint of one session, oldest first.
    fn list_session_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<TurnCheckpointSummary>, StoreError>;

    /// Mark one checkpoint as reverted.
    fn mark_checkpoint_reverted(&mut self, message_id: &str) -> Result<(), StoreError>;

    /// Set a project's auto-commit override (`None` inherits the global).
    fn set_project_auto_commit(
        &mut self,
        project_id: &str,
        mode: Option<bool>,
    ) -> Result<(), StoreError>;

    /// Insert or update one sectioned turn row.
    fn upsert_sectioned_run(
        &mut self,
        run: &SectionedRunSummary,
        created_at_ms: u64,
    ) -> Result<(), StoreError>;

    /// Insert or update one section row.
    fn upsert_section(&mut self, section: &SectionSummary) -> Result<(), StoreError>;

    /// Delete one section row (for example a superseded Planner stage row).
    fn delete_section(&mut self, section_id: &str) -> Result<(), StoreError>;

    /// Recent sectioned turns for one session, newest first.
    fn list_sectioned_runs(&self, session_id: &str)
        -> Result<Vec<SectionedRunSummary>, StoreError>;

    /// Fail runs (and their pending/running sections) a crashed daemon
    /// left mid-flight; returns how many runs were failed.
    fn fail_interrupted_sectioned_runs(&mut self) -> Result<usize, StoreError>;

    /// Persisted sectioned-mode controls (defaults when never written).
    fn sectioned_settings(&self) -> Result<SectionedSettings, StoreError>;

    /// Persist sectioned-mode controls, clamping concurrency to `1..=6`.
    fn set_sectioned_settings(&mut self, settings: &SectionedSettings) -> Result<(), StoreError>;

    /// Insert or update one table run row.
    fn upsert_table_run(
        &mut self,
        run: &TableRunSummary,
        created_at_ms: u64,
    ) -> Result<(), StoreError>;

    /// Insert or update one seat row.
    fn upsert_table_seat(&mut self, seat: &TableSeatSummary) -> Result<(), StoreError>;

    /// Recent table runs for one session, newest first.
    fn list_table_runs(&self, session_id: &str) -> Result<Vec<TableRunSummary>, StoreError>;

    /// Fail runs (and their pending/running seats) a crashed daemon
    /// left mid-flight; returns how many runs were failed.
    fn fail_interrupted_table_runs(&mut self) -> Result<usize, StoreError>;

    /// Full-text search over every message (FTS5 when available, `LIKE`
    /// fallback otherwise), newest matches first, at most `limit` hits.
    fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, StoreError>;

    /// Whether the FTS5 virtual table was created by the V17 migration.
    fn fts_available(&self) -> Result<bool, StoreError>;

    /// Clone the session owning `message_id` up to and including that exact
    /// turn into a new branch session (`"<title> (fork)"`, same project),
    /// copying checkpoint rows for the copied messages. Returns the new
    /// session id, or `None` when the message is unknown.
    fn fork_session(&mut self, message_id: &str) -> Result<Option<String>, StoreError>;

    /// All messages of one session, oldest first (Markdown export source).
    fn all_messages(&self, session_id: &str) -> Result<Vec<ChatMessage>, StoreError>;

    /// Everything [`crate::export_markdown`] needs for one session.
    fn export_data(&self, session_id: &str) -> Result<Option<ExportData>, StoreError>;

    /// Append one usage-telemetry row (finalize-time accounting).
    fn record_usage(&mut self, event: &UsageEvent) -> Result<(), StoreError>;

    /// Per-turn usage as persisted on the message row (footer replay).
    fn message_usage(&self, message_id: &str) -> Result<Option<MessageUsage>, StoreError>;

    /// Today / 7-day / total rollup plus per-provider and per-harness USD
    /// breakdowns as of `now_ms` (UTC day windows).
    fn usage_summary(&self, now_ms: u64) -> Result<UsageSummary, StoreError>;

    /// Persist a Draft UI state row (Schema V18).
    fn upsert_ui_draft(&self, _info: &mesa_proto::UiDraftInfo) -> Result<(), StoreError> {
        Ok(())
    }

    /// List persisted Draft UI rows ordered by most recently updated.
    fn list_ui_drafts(&self) -> Result<Vec<mesa_proto::UiDraftInfo>, StoreError> {
        Ok(Vec::new())
    }

    /// Delete a project's Draft UI row and all of its revision rows.
    fn delete_ui_draft(&self, _project_id: &str) -> Result<(), StoreError> {
        Ok(())
    }

    /// Persist one Draft UI revision row.
    fn record_ui_draft_revision(
        &self,
        _rev: &mesa_proto::UiDraftRevision,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    /// List persisted Draft UI revisions for a project, newest first.
    fn list_ui_draft_revisions(
        &self,
        _project_id: &str,
    ) -> Result<Vec<mesa_proto::UiDraftRevision>, StoreError> {
        Ok(Vec::new())
    }
}
