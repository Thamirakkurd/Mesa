//! Synchronous conversation commands handled by the SQLite writer thread.
//!
//! Every mutation runs on the single writer thread, FIFO-ordered with the
//! Spike 1/2 writer commands, so an `AppSnapshot` requested after a mutation
//! always observes the committed state.

use mesa_core::{
    now_ms, AppData, AppearanceMode, ChatMessage, ConversationStore, ExcerptLimits, ExportData,
    HarnessModelEntry, HarnessPrefRow, McpServerConfig, MessageFinal, MessagePageData,
    OlderContext, ProjectSummary, ProviderConfig, ReplayMessage, ReplayPage, SearchHit,
    SectionSummary, SectionedRunSummary, SectionedSettings, SessionSummary, SkillRow, StoreError,
    TableRunSummary, TableSeatSummary, ThinkingLevel, TurnCheckpointSummary, UsageEvent,
    UsageSummary,
};
use tokio::sync::oneshot;

use crate::config::{APP_MESSAGE_LIMIT, APP_SESSION_LIMIT, PAGE_LIMIT};
use crate::session::models_ops::commit_refresh;

/// What one model-catalog refresh did. It is decided and saved on the writer
/// thread, so the actor reports a save only after the write returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// The list was written and now replaces this provider's remote list.
    Saved { text: String },
    /// The response was an error, empty or unrecognised: nothing changed.
    Kept { text: String },
    /// The stored catalogs could not be read or decoded, or the write was
    /// rejected: nothing was saved.
    Unsaved { text: String },
}

/// Bounds for the excerpts of chat older than the replay window: at most six
/// earlier user messages, 400 bytes each and 2,000 bytes in total.
pub const OLDER_EXCERPT_LIMITS: ExcerptLimits = ExcerptLimits {
    max_recent_users: 6,
    per_field_bytes: 400,
    total_bytes: 2_000,
};

/// Which history read a generation context needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayMode {
    /// Flat rows only. CLI handoff, Table and Orchestrator use this path.
    Flat,
    /// Interactive Single API: rows with their stored tool iterations, plus
    /// bounded excerpts of anything older than the window.
    Stored,
}

/// The stored replay window of one interactive Single API turn.
pub struct StoredHistory {
    /// The same rows as [`GenerationContext::history`], with iteration
    /// boundaries, oldest first.
    pub rows: Vec<ReplayMessage>,
    /// Excerpts of this chat strictly older than `rows`. Empty when nothing
    /// is older or the excerpt read failed.
    pub older: OlderContext,
}

/// History and provider metadata needed to begin one generation turn.
///
/// Exactly one window is filled: `Flat` fills `history` and leaves `stored`
/// empty; `Stored` fills `stored.rows` and leaves `history` empty.
pub struct GenerationContext {
    /// Flat rows for [`ReplayMode::Flat`]. Empty for [`ReplayMode::Stored`].
    pub history: Vec<ChatMessage>,
    /// Present only for [`ReplayMode::Stored`].
    pub stored: Option<StoredHistory>,
    pub provider: Option<ProviderConfig>,
    pub skills: Vec<SkillRow>,
}

/// Exact `(pre_ref, post_ref, project_id)` tuple read for one checkpoint.
pub type CheckpointRefs = (String, String, String);

/// Commands drained by the writer thread for the Phase 1 app state.
/// Checkpoints and Table Mode runs of one session.
pub type SessionExtras = (Vec<TurnCheckpointSummary>, Vec<TableRunSummary>);

pub enum ConvCmd {
    CreateSession(SessionSummary),
    RenameSession {
        id: String,
        title: String,
        at_ms: u64,
    },
    UpdateSessionModel {
        id: String,
        provider_id: String,
        model_id: String,
        thinking: ThinkingLevel,
        at_ms: u64,
    },
    DeleteSession {
        id: String,
    },
    SetActiveSession(Option<String>),
    SetActiveProject(Option<String>),
    InsertMessage(ChatMessage),
    MessageProgress {
        id: String,
        content: String,
        thinking: String,
    },
    FinalizeMessage(MessageFinal),
    SaveProviderConfig(ProviderConfig),
    LoadApp {
        reply: oneshot::Sender<Result<AppData, StoreError>>,
    },
    LoadPage {
        session_id: String,
        before_message_id: String,
        reply: oneshot::Sender<Result<MessagePageData, StoreError>>,
    },
    GetSession {
        id: String,
        reply: oneshot::Sender<Result<Option<SessionSummary>, StoreError>>,
    },
    /// Single-row project lookup for targeted `AppPatch` replies.
    GetProject {
        id: String,
        reply: oneshot::Sender<Result<Option<ProjectSummary>, StoreError>>,
    },
    /// Single-row provider config lookup for targeted `AppPatch` replies.
    GetProviderConfig {
        id: String,
        reply: oneshot::Sender<Result<Option<ProviderConfig>, StoreError>>,
    },
    /// Single-row skill lookup for targeted `AppPatch` replies.
    GetSkill {
        slug: String,
        reply: oneshot::Sender<Result<Option<SkillRow>, StoreError>>,
    },
    /// Single-row `app_meta` setting lookup (`get_setting` spelling).
    GetSetting {
        key: String,
        reply: oneshot::Sender<Result<Option<String>, StoreError>>,
    },
    /// The persisted active session id, if one is set.
    GetActiveSession {
        reply: oneshot::Sender<Result<Option<String>, StoreError>>,
    },
    /// Newest replay page of one session, for `AppPatch::ActiveSession`.
    LoadSessionReplay {
        session_id: String,
        reply: oneshot::Sender<Result<MessagePageData, StoreError>>,
    },
    /// Recent Orchestrator runs of one session, for `AppPatch::ActiveSession`.
    LoadSessionRuns {
        session_id: String,
        reply: oneshot::Sender<Result<Vec<SectionedRunSummary>, StoreError>>,
    },
    /// Checkpoints and Table Mode runs of one session, for `AppPatch::ActiveSession`.
    LoadSessionExtras {
        session_id: String,
        reply: oneshot::Sender<Result<SessionExtras, StoreError>>,
    },
    /// Sessions of one project (`None` = General), newest first, for
    /// `AppPatch::ProjectSwitched`.
    LoadProjectSessions {
        project_id: Option<String>,
        reply: oneshot::Sender<Result<Vec<SessionSummary>, StoreError>>,
    },
    GetActiveProject {
        reply: oneshot::Sender<Result<Option<String>, StoreError>>,
    },
    CreateProject(ProjectSummary),
    SelectProject {
        id: String,
        at_ms: u64,
    },
    DeleteProject {
        id: String,
    },
    LoadGenerationContext {
        session_id: String,
        provider_id: String,
        history_limit: usize,
        replay: ReplayMode,
        reply: oneshot::Sender<Result<GenerationContext, StoreError>>,
    },
    SetHarnessSession {
        session_id: String,
        harness: String,
        cli_session_id: String,
    },
    GetHarnessSession {
        session_id: String,
        harness: String,
        reply: oneshot::Sender<Result<Option<String>, StoreError>>,
    },
    SetHarnessPref(HarnessPrefRow),
    LoadHarnessPrefs {
        reply: oneshot::Sender<Result<Vec<HarnessPrefRow>, StoreError>>,
    },
    /// Replace the cached `agy models` rows for one harness.
    ReplaceHarnessModels {
        harness: String,
        models: Vec<HarnessModelEntry>,
    },
    /// Cached discovery rows for one harness, in the CLI's listing order.
    LoadHarnessModels {
        harness: String,
        reply: oneshot::Sender<Result<Vec<HarnessModelEntry>, StoreError>>,
    },
    /// Persist the Dark/Light/System palette.
    SetAppearance(AppearanceMode),
    /// Persisted palette, defaulting to `Dark`.
    LoadAppearance {
        reply: oneshot::Sender<Result<AppearanceMode, StoreError>>,
    },
    /// Flip orphaned streaming rows to `interrupted` after a database restore.
    MarkStreamingInterrupted {
        reply: oneshot::Sender<Result<usize, StoreError>>,
    },
    /// Insert or update one MCP server row.
    SaveMcpServer(McpServerConfig),
    /// Enable or disable one MCP server.
    ToggleMcpServer {
        id: String,
        enabled: bool,
    },
    /// Delete one non-builtin MCP server.
    DeleteMcpServer {
        id: String,
    },
    /// Upsert one `app_meta` string setting, deleting it for `None`.
    SetMeta {
        key: String,
        value: Option<String>,
    },
    /// Read, fold and save one model-catalog refresh on this thread, then
    /// answer with what happened.
    CommitModelRefresh {
        provider_id: String,
        endpoint: String,
        result: Result<Vec<String>, String>,
        reply: oneshot::Sender<RefreshOutcome>,
    },
    /// Read one `app_meta` string setting.
    GetMeta {
        key: String,
        reply: oneshot::Sender<Result<Option<String>, StoreError>>,
    },
    /// Insert or update one installed skill row.
    SaveSkill(SkillRow),
    /// Enable or disable one installed skill.
    ToggleSkill {
        slug: String,
        enabled: bool,
    },
    /// Delete one installed skill row.
    DeleteSkill {
        slug: String,
    },
    /// Persist one completed turn's Git checkpoint.
    UpsertCheckpoint {
        checkpoint: TurnCheckpointSummary,
        session_id: String,
        project_id: String,
        pre_ref: String,
        post_ref: String,
    },
    /// Read the exact pre/post refs needed to revert or diff one turn.
    LoadCheckpointRefs {
        message_id: String,
        reply: oneshot::Sender<Result<Option<CheckpointRefs>, StoreError>>,
    },
    /// Mark one checkpoint reverted after a successful restore.
    MarkCheckpointReverted {
        message_id: String,
    },
    /// Persist the global auto-commit default.
    SetAutoCommitGlobal {
        enabled: bool,
    },
    /// Persist one project's auto-commit override.
    SetProjectAutoCommit {
        project_id: String,
        mode: Option<bool>,
    },
    /// Persist one sectioned turn row.
    UpsertSectionedRun {
        run: SectionedRunSummary,
    },
    /// Persist one section row.
    UpsertSection {
        section: SectionSummary,
    },
    /// Delete one section row (a superseded Planner stage row).
    DeleteSection {
        id: String,
    },
    /// Persist the sectioned-mode controls.
    SetSectionedSettings(SectionedSettings),
    /// Read the sectioned-mode controls.
    LoadSectionedSettings {
        reply: oneshot::Sender<Result<SectionedSettings, StoreError>>,
    },
    /// Cold-start recovery: fail sectioned runs left mid-flight.
    FailInterruptedSectionedRuns {
        reply: oneshot::Sender<Result<usize, StoreError>>,
    },
    /// Cold-start recovery: fail table runs left mid-flight.
    FailInterruptedTableRuns {
        reply: oneshot::Sender<Result<usize, StoreError>>,
    },
    /// Persist one table run row.
    UpsertTableRun {
        run: TableRunSummary,
    },
    /// Persist one table seat row.
    UpsertTableSeat {
        seat: TableSeatSummary,
    },
    /// Remember a project's git remote and default branch after a clone.
    UpdateProjectGit {
        id: String,
        remote: String,
        branch: String,
    },
    /// Append one usage-telemetry row at turn finalize.
    RecordUsage(UsageEvent),
    /// Full-text search over every message (FTS5 or `LIKE` fallback).
    SearchMessages {
        query: String,
        limit: usize,
        reply: oneshot::Sender<Result<(Vec<SearchHit>, bool), StoreError>>,
    },
    /// Fork the session owning `message_id` at that exact turn.
    ForkSession {
        message_id: String,
        reply: oneshot::Sender<Result<Option<String>, StoreError>>,
    },
    /// Load one session plus its runs for the Markdown exporter.
    LoadExport {
        session_id: String,
        reply: oneshot::Sender<Result<Option<ExportData>, StoreError>>,
    },
    /// Usage & Quota rollup as of `at_ms`.
    LoadUsageSummary {
        at_ms: u64,
        reply: oneshot::Sender<Result<UsageSummary, StoreError>>,
    },
    UpsertUiDraft(mesa_proto::UiDraftInfo),
    DeleteUiDraft {
        project_id: String,
    },
    /// Save one revision row. The reply says whether the row is durable.
    RecordUiDraftRevision {
        revision: mesa_proto::UiDraftRevision,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    LoadUiDrafts {
        reply: oneshot::Sender<Result<Vec<mesa_proto::UiDraftInfo>, StoreError>>,
    },
    LoadUiDraftRevisions {
        project_id: String,
        reply: oneshot::Sender<Result<Vec<mesa_proto::UiDraftRevision>, StoreError>>,
    },
}

/// Apply one conversation command. Errors are logged without message content.
pub(crate) fn handle_conv<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::CreateSession(session) => {
            log_err("create session", store.create_session(&session));
        }
        ConvCmd::RenameSession { id, title, at_ms } => {
            log_err("rename session", store.rename_session(&id, &title, at_ms));
        }
        ConvCmd::UpdateSessionModel {
            id,
            provider_id,
            model_id,
            thinking,
            at_ms,
        } => {
            log_err(
                "session model update",
                store.update_session_model(&id, &provider_id, &model_id, thinking, at_ms),
            );
        }
        ConvCmd::DeleteSession { id } => {
            log_err("delete session", store.delete_session(&id));
        }
        ConvCmd::SetActiveSession(id) => {
            log_err(
                "active session update",
                store.set_active_session(id.as_deref()),
            );
        }
        ConvCmd::SetActiveProject(id) => {
            log_err(
                "active project update",
                store.set_active_project(id.as_deref()),
            );
        }
        ConvCmd::InsertMessage(message) => {
            log_err("insert message", store.insert_message(&message));
        }
        ConvCmd::MessageProgress {
            id,
            content,
            thinking,
        } => {
            log_err(
                "message progress",
                store.update_message_progress(&id, &content, &thinking),
            );
        }
        ConvCmd::FinalizeMessage(final_message) => {
            log_err("message finalize", store.finalize_message(&final_message));
        }
        ConvCmd::CreateProject(project) => {
            log_err("create project", store.create_project(&project));
        }
        ConvCmd::SelectProject { id, at_ms } => {
            log_err("select project", store.set_active_project(Some(&id)));
            log_err("touch project", store.touch_project(&id, at_ms));
        }
        ConvCmd::DeleteProject { id } => {
            log_err("delete project", store.delete_project(&id));
        }
        other => handle_conv_settings(store, other),
    }
}

/// Provider config, harness preferences and cached model discovery.
fn handle_conv_settings<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::SaveProviderConfig(config) => {
            log_err("provider config save", store.save_provider_config(&config));
        }
        ConvCmd::SetHarnessSession {
            session_id,
            harness,
            cli_session_id,
        } => {
            log_err(
                "harness session save",
                store.set_harness_session(&session_id, &harness, &cli_session_id, now_ms()),
            );
        }
        ConvCmd::SetHarnessPref(pref) => {
            log_err("harness pref save", store.set_harness_pref(&pref, now_ms()));
        }
        ConvCmd::ReplaceHarnessModels { harness, models } => {
            log_err(
                "harness models save",
                store.replace_harness_models(&harness, &models, now_ms()),
            );
        }
        ConvCmd::SetAppearance(mode) => {
            log_err("appearance save", store.set_appearance(mode));
        }
        other => handle_conv_mcp(store, other),
    }
}

/// MCP registry mutations plus the small `app_meta` settings they need.
fn handle_conv_mcp<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::SaveMcpServer(server) => {
            log_err("mcp server save", store.save_mcp_server(&server, now_ms()));
        }
        ConvCmd::ToggleMcpServer { id, enabled } => {
            log_err(
                "mcp server toggle",
                store.toggle_mcp_server(&id, enabled, now_ms()),
            );
        }
        ConvCmd::DeleteMcpServer { id } => {
            log_err("mcp server delete", store.delete_mcp_server(&id));
        }
        ConvCmd::SetMeta { key, value } => {
            log_err("meta save", store.set_meta(&key, value.as_deref()));
        }
        ConvCmd::CommitModelRefresh {
            provider_id,
            endpoint,
            result,
            reply,
        } => {
            let outcome = commit_refresh(store, &provider_id, &endpoint, result);
            if reply.send(outcome).is_err() {
                log::debug!("model refresh receiver was dropped");
            }
        }
        other => handle_conv_checkpoints(store, other),
    }
}

/// Per-turn Git checkpoint and auto-commit setting mutations.
fn handle_conv_checkpoints<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::UpsertCheckpoint {
            checkpoint,
            session_id,
            project_id,
            pre_ref,
            post_ref,
        } => log_err(
            "checkpoint save",
            store.upsert_checkpoint(
                &checkpoint,
                &session_id,
                &project_id,
                &pre_ref,
                &post_ref,
                now_ms(),
            ),
        ),
        ConvCmd::LoadCheckpointRefs { message_id, reply } => {
            let result = store.checkpoint_refs(&message_id);
            if reply.send(result).is_err() {
                log::debug!("checkpoint ref receiver was dropped");
            }
        }
        ConvCmd::MarkCheckpointReverted { message_id } => {
            log_err(
                "checkpoint revert",
                store.mark_checkpoint_reverted(&message_id),
            );
        }
        ConvCmd::SetAutoCommitGlobal { enabled } => log_err(
            "auto commit setting",
            store.set_meta("auto_commit_global", Some(if enabled { "1" } else { "0" })),
        ),
        ConvCmd::SetProjectAutoCommit { project_id, mode } => log_err(
            "project auto commit setting",
            store.set_project_auto_commit(&project_id, mode),
        ),
        ConvCmd::UpsertSectionedRun { run } => {
            let created = run.created_at_ms;
            log_err(
                "sectioned run save",
                store.upsert_sectioned_run(&run, created),
            );
        }
        ConvCmd::UpsertSection { section } => {
            log_err("section save", store.upsert_section(&section));
        }
        ConvCmd::DeleteSection { id } => {
            log_err("section delete", store.delete_section(&id));
        }
        ConvCmd::SetSectionedSettings(settings) => {
            log_err(
                "sectioned settings save",
                store.set_sectioned_settings(&settings),
            );
        }
        ConvCmd::LoadSectionedSettings { reply } => {
            let result = store.sectioned_settings();
            if reply.send(result).is_err() {
                log::debug!("sectioned settings receiver was dropped");
            }
        }
        ConvCmd::FailInterruptedSectionedRuns { reply } => {
            let result = store.fail_interrupted_sectioned_runs();
            if reply.send(result).is_err() {
                log::debug!("sectioned recovery receiver was dropped");
            }
        }
        ConvCmd::FailInterruptedTableRuns { reply } => {
            let result = store.fail_interrupted_table_runs();
            if reply.send(result).is_err() {
                log::debug!("table recovery receiver was dropped");
            }
        }
        ConvCmd::UpsertTableRun { run } => {
            let created = run.created_at_ms;
            log_err("table run save", store.upsert_table_run(&run, created));
        }
        ConvCmd::UpsertTableSeat { seat } => {
            log_err("table seat save", store.upsert_table_seat(&seat));
        }
        ConvCmd::UpdateProjectGit { id, remote, branch } => {
            log_err(
                "project git update",
                store.update_project_git(&id, &remote, &branch),
            );
        }
        other => handle_conv_skills(store, other),
    }
}

/// Installed skill metadata mutations.
fn handle_conv_skills<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::SaveSkill(skill) => {
            log_err("skill save", store.save_skill(&skill, now_ms()));
        }
        ConvCmd::ToggleSkill { slug, enabled } => {
            log_err("skill toggle", store.toggle_skill(&slug, enabled, now_ms()));
        }
        ConvCmd::DeleteSkill { slug } => {
            log_err("skill delete", store.delete_skill(&slug));
        }
        other => handle_conv_history(store, other),
    }
}

/// Search, fork, export and usage-telemetry commands (Section 11).
fn handle_conv_history<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::RecordUsage(event) => {
            log_err("usage record", store.record_usage(&event));
        }
        ConvCmd::SearchMessages {
            query,
            limit,
            reply,
        } => {
            let result = (|| {
                let hits = store.search_messages(&query, limit)?;
                let available = store.fts_available()?;
                Ok((hits, available))
            })();
            if reply.send(result).is_err() {
                log::debug!("search receiver was dropped");
            }
        }
        ConvCmd::ForkSession { message_id, reply } => {
            let result = store.fork_session(&message_id);
            if reply.send(result).is_err() {
                log::debug!("fork receiver was dropped");
            }
        }
        ConvCmd::LoadExport { session_id, reply } => {
            let result = store.export_data(&session_id);
            if reply.send(result).is_err() {
                log::debug!("export receiver was dropped");
            }
        }
        ConvCmd::LoadUsageSummary { at_ms, reply } => {
            let result = store.usage_summary(at_ms);
            if reply.send(result).is_err() {
                log::debug!("usage summary receiver was dropped");
            }
        }
        other => handle_conv_load(store, other),
    }
}

/// Read-only commands that answer through a oneshot reply channel.
fn handle_conv_load<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::LoadApp { reply } => load_app(store, reply),
        ConvCmd::LoadPage {
            session_id,
            before_message_id,
            reply,
        } => load_page(store, &session_id, &before_message_id, reply),
        ConvCmd::GetSession { id, reply } => get_session(store, &id, reply),
        ConvCmd::GetActiveProject { reply } => {
            let result = store.active_project_id();
            if reply.send(result).is_err() {
                log::debug!("active project receiver was dropped");
            }
        }
        ConvCmd::LoadGenerationContext {
            session_id,
            provider_id,
            history_limit,
            replay,
            reply,
        } => load_generation(
            store,
            &session_id,
            &provider_id,
            history_limit,
            replay,
            reply,
        ),
        ConvCmd::GetHarnessSession {
            session_id,
            harness,
            reply,
        } => {
            let result = store.harness_session(&session_id, &harness);
            if reply.send(result).is_err() {
                log::debug!("harness session receiver was dropped");
            }
        }
        ConvCmd::LoadHarnessPrefs { reply } => {
            let result = store.harness_prefs();
            if reply.send(result).is_err() {
                log::debug!("harness prefs receiver was dropped");
            }
        }
        ConvCmd::LoadHarnessModels { harness, reply } => {
            let result = store.harness_models(&harness);
            if reply.send(result).is_err() {
                log::debug!("harness models receiver was dropped");
            }
        }
        ConvCmd::LoadAppearance { reply } => {
            let result = store.appearance();
            if reply.send(result).is_err() {
                log::debug!("appearance receiver was dropped");
            }
        }
        ConvCmd::MarkStreamingInterrupted { reply } => {
            let result = store.mark_streaming_messages_interrupted();
            if reply.send(result).is_err() {
                log::debug!("interrupt receiver was dropped");
            }
        }
        ConvCmd::GetMeta { key, reply } => {
            let result = store.get_meta(&key);
            if reply.send(result).is_err() {
                log::debug!("meta receiver was dropped");
            }
        }
        ConvCmd::GetSetting { key, reply } => {
            reply_with("setting lookup", store.get_setting(&key), reply);
        }
        ConvCmd::GetProject { id, reply } => {
            reply_with("project lookup", store.get_project(&id), reply);
        }
        ConvCmd::GetProviderConfig { id, reply } => {
            reply_with("provider lookup", store.get_provider_config(&id), reply);
        }
        ConvCmd::GetSkill { slug, reply } => {
            reply_with("skill lookup", store.get_skill(&slug), reply);
        }
        ConvCmd::GetActiveSession { reply } => {
            reply_with("active session lookup", store.active_session_id(), reply);
        }
        ConvCmd::LoadSessionReplay { session_id, reply } => {
            let result = store.latest_messages(&session_id, APP_MESSAGE_LIMIT);
            reply_with("session replay load", result, reply);
        }
        ConvCmd::LoadSessionRuns { session_id, reply } => {
            let result = store.list_sectioned_runs(&session_id);
            reply_with("session runs load", result, reply);
        }
        ConvCmd::LoadSessionExtras { session_id, reply } => {
            let result = match store.list_session_checkpoints(&session_id) {
                Ok(checkpoints) => store
                    .list_table_runs(&session_id)
                    .map(|runs| (checkpoints, runs)),
                Err(err) => Err(err),
            };
            reply_with("session extras load", result, reply);
        }
        ConvCmd::LoadProjectSessions { project_id, reply } => {
            let result = store
                .list_sessions(APP_SESSION_LIMIT)
                .map(|rows| filter_project_sessions(rows, project_id.as_deref()));
            reply_with("project sessions load", result, reply);
        }
        other => handle_conv_ui_draft(store, other),
    }
}

fn handle_conv_ui_draft<S: ConversationStore>(store: &S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::UpsertUiDraft(info) => log_err("upsert ui draft", store.upsert_ui_draft(&info)),
        ConvCmd::DeleteUiDraft { project_id } => {
            log_err("delete ui draft", store.delete_ui_draft(&project_id));
        }
        ConvCmd::RecordUiDraftRevision { revision, reply } => {
            reply_with(
                "record ui draft revision",
                store.record_ui_draft_revision(&revision),
                reply,
            );
        }
        ConvCmd::LoadUiDrafts { reply } => {
            reply_with("ui drafts load", store.list_ui_drafts(), reply);
        }
        ConvCmd::LoadUiDraftRevisions { project_id, reply } => {
            reply_with(
                "ui draft revisions load",
                store.list_ui_draft_revisions(&project_id),
                reply,
            );
        }
        _ => log::warn!("read handler received a mutating conversation command"),
    }
}

fn log_err<T>(op: &str, result: Result<T, StoreError>) {
    if let Err(err) = result {
        log::error!("conv {op} failed: {err}");
    }
}

fn load_app<S: ConversationStore>(store: &S, reply: oneshot::Sender<Result<AppData, StoreError>>) {
    let result = store.load_app_data(APP_MESSAGE_LIMIT, APP_SESSION_LIMIT);
    if let Err(err) = &result {
        log::error!("conv app data load failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("app data receiver was dropped");
    }
}

fn load_page<S: ConversationStore>(
    store: &S,
    session_id: &str,
    before_message_id: &str,
    reply: oneshot::Sender<Result<MessagePageData, StoreError>>,
) {
    let result = store.messages_before(session_id, before_message_id, PAGE_LIMIT);
    if let Err(err) = &result {
        log::error!("conv message page load failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("message page receiver was dropped");
    }
}

/// Send one targeted-read result, logging a dropped receiver at debug.
fn reply_with<T>(
    what: &str,
    result: Result<T, StoreError>,
    reply: oneshot::Sender<Result<T, StoreError>>,
) {
    if reply.send(result).is_err() {
        log::debug!("{what} receiver was dropped");
    }
}

/// Sessions belonging to one project (`None` matches General rows).
fn filter_project_sessions(
    rows: Vec<SessionSummary>,
    project_id: Option<&str>,
) -> Vec<SessionSummary> {
    rows.into_iter()
        .filter(|row| row.project_id.as_deref() == project_id)
        .collect()
}

fn get_session<S: ConversationStore>(
    store: &S,
    id: &str,
    reply: oneshot::Sender<Result<Option<SessionSummary>, StoreError>>,
) {
    let result = store.get_session(id);
    if let Err(err) = &result {
        log::error!("conv session lookup failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("session lookup receiver was dropped");
    }
}

/// Read the generation window for one turn. `Flat` keeps the unchanged rows;
/// `Stored` also reads each row's iteration boundaries and the excerpts of
/// anything older than the window.
pub(crate) fn load_generation<S: ConversationStore>(
    store: &S,
    session_id: &str,
    provider_id: &str,
    history_limit: usize,
    replay: ReplayMode,
    reply: oneshot::Sender<Result<GenerationContext, StoreError>>,
) {
    let result: Result<GenerationContext, StoreError> = (|| {
        let (history, stored): (Vec<ChatMessage>, Option<StoredHistory>) = match replay {
            ReplayMode::Flat => {
                let page = store.latest_messages(session_id, history_limit)?;
                (page.messages, None)
            }
            ReplayMode::Stored => {
                // The window is owned once, by `rows`. `history` stays empty
                // so no second flat copy of the same messages is built.
                let page = store.latest_replay_messages(session_id, history_limit)?;
                let older = older_excerpts(store, session_id, &page);
                (
                    Vec::new(),
                    Some(StoredHistory {
                        rows: page.messages,
                        older,
                    }),
                )
            }
        };
        let provider = store.get_provider_config(provider_id)?;
        Ok(GenerationContext {
            history,
            stored,
            provider,
            skills: store.list_skills()?,
        })
    })();
    if let Err(err) = &result {
        log::error!("conv generation context load failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("generation context receiver was dropped");
    }
}

/// Bounded excerpts of the chat older than a stored window, anchored to its
/// oldest row. The recent page is still used when this read fails.
fn older_excerpts<S: ConversationStore>(
    store: &S,
    session_id: &str,
    page: &ReplayPage,
) -> OlderContext {
    if !page.has_more {
        return OlderContext::default();
    }
    let Some(oldest) = page.messages.first() else {
        return OlderContext::default();
    };
    match store.older_context(session_id, &oldest.message.id, &OLDER_EXCERPT_LIMITS) {
        Ok(older) => older,
        Err(err) => {
            log::warn!("older chat excerpts unavailable: {err}");
            OlderContext::default()
        }
    }
}
