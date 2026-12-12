//! UI-side conversation model rebuilt from daemon snapshots and live deltas.
//!
//! This crate never opens SQLite itself: `mesa-runtime` owns the store and sends
//! authoritative snapshots plus deltas over the control lane. Every method here
//! is synchronous and cheap enough to run inside the 30 Hz coalescing loop.

use std::collections::{HashMap, HashSet};

use mesa_proto::{
    format_harness_model_label, group_harness_models, AppPatch, AppSnapshot, AppearanceMode,
    AttachmentSummary, BackupFile, CatalogSkill, ChatMessage, CiStatus, ClientBody, DevToolInfo,
    DeviceSelfTestReport, DeviceSelfTestStatus, DeviceSelfTestStep, FileContent, FilesListing,
    GitHubDeviceFlow, GitHubRepo, GitResult, GroupedHarnessModel, HarnessId, HarnessInfo,
    HarnessLog, LocalLlmStatus, McpServerConfig, McpTestResult, MessagePage, MessageStatus,
    MessageUsage, Notice, PermissionDecision, PermissionPrompt, PilotSelfTestReport, PilotStatus,
    ProjectSummary, ProviderInfo, QueuedItemSummary, QuotaSettings, RestoreReport, RootfsProgress,
    SearchHit, SectionedRunSummary, SectionedSettings, SessionSummary, ShizukuStatus, SkillDetail,
    SkillSummary, StreamDelta, StreamFinished, TableRunStatus, TableRunSummary, TableSeatDelta,
    TableSeatRef, TableStart, TableSynthesis, ThinkingLevel, ToolCallDelta, TurnCheckpointSummary,
    TurnDiff, UpdateStatus, UsageBucket, UsageSummary,
};

use crate::bridge;
use crate::chat::StreamingDoc;

/// localStorage keys; only non-secret preferences live here.
pub const MODEL_PREF_KEY: &str = "mesa.model";
pub const THINKING_PREF_KEY: &str = "mesa.thinking";
pub const APPEARANCE_PREF_KEY: &str = "mesa.appearance";

const DEFAULT_PROVIDER: &str = "anthropic";
const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageView {
    pub msg: ChatMessage,
    pub doc: StreamingDoc,
    /// True when the API tool loop stopped at its cap on this turn.
    pub tool_capped: bool,
    /// Completed-block count at which each live tool call first appeared,
    /// keyed by call id. Replayed messages carry no marks, so their pills
    /// render after the settled text instead of between blocks.
    pub tool_marks: Vec<(usize, String)>,
}

/// Live tail of one in-flight assistant turn, kept outside `AppModel` so a
/// coalesced delta never re-renders settled rows or chrome (`Header`,
/// `Drawer`, `Composer`). Only the streaming row subscribes to the owning
/// signal; `StreamFinished` folds these fields back into the static
/// `MessageView` and drops the entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamingMessage {
    pub session_id: String,
    pub content: String,
    pub thinking: String,
    pub tool_trace: Vec<ToolCallDelta>,
    pub status: MessageStatus,
    pub doc: StreamingDoc,
    pub tool_marks: Vec<(usize, String)>,
}

impl StreamingMessage {
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            content: String::new(),
            thinking: String::new(),
            tool_trace: Vec::new(),
            status: MessageStatus::Streaming,
            doc: StreamingDoc::default(),
            tool_marks: Vec::new(),
        }
    }

    /// Seed from a replayed streaming row (snapshot/reattach mid-turn) so
    /// later deltas append after the already-flushed prefix with the
    /// correct Markdown block state.
    fn seed_from(view: &MessageView) -> Self {
        Self {
            session_id: view.msg.session_id.clone(),
            content: view.msg.content.clone(),
            thinking: view.msg.thinking.clone(),
            tool_trace: view.msg.tool_trace.clone(),
            status: MessageStatus::Streaming,
            doc: view.doc.clone(),
            tool_marks: view.tool_marks.clone(),
        }
    }

    fn push_delta(&mut self, delta: &StreamDelta) {
        self.doc.push(&delta.text_delta);
        self.content.push_str(&delta.text_delta);
        self.thinking.push_str(&delta.thinking_delta);
        if let Some(call) = &delta.tool_call {
            // Live tool activity renders as an inline pill from the trace,
            // never as thinking text. Flush the markdown tail first so the
            // pill lands between the completed block before it and the
            // next text chunk.
            self.doc.finish();
            upsert_tool_call(&self.doc, &mut self.tool_trace, &mut self.tool_marks, call);
        }
    }
}

/// Every in-flight assistant turn, keyed by message id. Lives in its own
/// Dioxus signal (see `components/app.rs`); deltas write only here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveStreamState {
    pub by_id: HashMap<String, StreamingMessage>,
}

impl ActiveStreamState {
    /// Append one coalesced delta, seeding a fresh entry from the static
    /// view when the turn was replayed mid-stream.
    pub fn apply_delta(&mut self, delta: StreamDelta, seed: Option<&MessageView>) {
        let entry = self
            .by_id
            .entry(delta.message_id.clone())
            .or_insert_with(|| match seed {
                Some(view) => StreamingMessage::seed_from(view),
                None => StreamingMessage::new(delta.session_id.clone()),
            });
        entry.push_delta(&delta);
    }

    /// Live session ids with at least one streaming turn in progress.
    pub fn running_session_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for message in self.by_id.values() {
            if !message.session_id.is_empty() && !ids.contains(&message.session_id) {
                ids.push(message.session_id.clone());
            }
        }
        ids.sort();
        ids
    }

    /// Remove and return one finished turn's live tail for merging.
    pub fn take(&mut self, message_id: &str) -> Option<StreamingMessage> {
        self.by_id.remove(message_id)
    }

    pub fn contains(&self, message_id: &str) -> bool {
        self.by_id.contains_key(message_id)
    }

    pub fn clear(&mut self) {
        self.by_id.clear();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSelection {
    pub provider_id: String,
    pub model_id: String,
}

/// One titled group in the top model/harness picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelGroup {
    pub provider_id: String,
    pub label: String,
    pub models: Vec<String>,
    /// Subtle qualifier (for example `unverified`) shown next to the label.
    pub tag: Option<String>,
}

/// Composer run mode, cycled by the mode pill: Single Agent (plain chat),
/// Orchestrator Mode (persisted pipeline settings), or Table Mode (مێزە
/// roundtable). Orchestrator and Table are mutually exclusive: entering one
/// leaves the other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ComposerMode {
    #[default]
    Single,
    Orchestrator,
    Table,
}

impl ComposerMode {
    /// Every mode, in segmented-menu order: Single · Orchestrator · Table.
    pub const ALL: [ComposerMode; 3] = [Self::Single, Self::Orchestrator, Self::Table];

    /// Segment caption in the shared [`ModMenu`](crate::components::mod_menu::ModMenu).
    pub fn segment(self) -> &'static str {
        match self {
            Self::Single => "Single",
            Self::Orchestrator => "Orchestrator",
            Self::Table => "Table",
        }
    }

    /// Next mode in the pill cycle (Single → Orchestrator → Table → Single).
    pub fn next(self) -> Self {
        match self {
            Self::Single => Self::Orchestrator,
            Self::Orchestrator => Self::Table,
            Self::Table => Self::Single,
        }
    }

    /// Compact pill label for the composer.
    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "Single",
            Self::Orchestrator => "Orchestrator Mode",
            Self::Table => "Table · مێزە",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AppModel {
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub messages: Vec<MessageView>,
    pub has_more: bool,
    pub providers: Vec<ProviderInfo>,
    pub daemon_sha: String,
    pub selection: ModelSelection,
    pub thinking: ThinkingLevel,
    /// Latest transient non-secret notice (models, rootfs, git).
    pub notice: Option<Notice>,
    pub projects: Vec<ProjectSummary>,
    pub active_project_id: Option<String>,
    pub rootfs: RootfsProgress,
    pub has_git_pat: bool,
    pub git: Option<GitResult>,
    /// Non-secret updater state; never contains a path, URL or token.
    pub update: UpdateStatus,
    /// Non-secret harness status keyed by CLI id.
    pub harnesses: HashMap<HarnessId, HarnessInfo>,
    /// Bounded tail of sanitised harness console lines.
    pub harness_log: Vec<HarnessLog>,
    /// Palette mirrored from SQLite; applied before the first paint.
    pub appearance: AppearanceMode,
    /// Non-secret Shizuku/`mesa-pilot` bridge status.
    pub shizuku: ShizukuStatus,
    /// Whether a `mesa-pilot` MCP tool call is running right now.
    pub pilot_active: bool,
    /// Optional floating pilot-progress pill overlay toggle.
    pub pilot_overlay: bool,
    /// Latest zero-token background pilot self-test report, if one ran.
    pub pilot_selftest: Option<PilotSelfTestReport>,
    /// Whether a background pilot self-test is currently running.
    pub pilot_selftest_running: bool,
    /// Live Full Device Self-Test step rows (Diagnostics timeline), in
    /// first-report order; upserted by step name as verdicts land.
    pub device_selftest_steps: Vec<DeviceSelfTestStep>,
    /// Whether a Full Device Self-Test is currently running.
    pub device_selftest_running: bool,
    /// Markdown of the last completed Full Device Self-Test (Copy report).
    pub device_selftest_markdown: Option<String>,
    /// True for the `com.thamir.mesa.dev` debug flavor.
    pub is_dev_flavor: bool,
    /// Non-secret MCP registry rows; secret entries keep only their slot.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Latest transient probe result per MCP server id.
    pub mcp_tests: HashMap<String, McpTestResult>,
    /// Non-secret installed skill metadata.
    pub skills: Vec<SkillSummary>,
    /// Curated Discover catalog.
    pub skill_catalog: Vec<CatalogSkill>,
    /// Last inspected skill (full SKILL.md body), populated on demand.
    pub skill_detail: Option<SkillDetail>,
    /// Live non-secret status of the seven guest developer tools.
    pub dev_tools: Vec<DevToolInfo>,
    /// Locally stored backup archives.
    pub backups: Vec<BackupFile>,
    /// Non-secret report of the last completed restore.
    pub restore_report: Option<RestoreReport>,
    /// Global auto-commit-after-turn default.
    pub auto_commit_global: bool,
    /// Quota Saver controls mirrored from the daemon snapshot.
    pub quota_settings: QuotaSettings,
    /// Local GGUF (`llama-server`) status mirrored from the snapshot and
    /// live `LocalLlmStatus` frames.
    pub local_llm: LocalLlmStatus,
    /// Checkpoint summaries of the current session, keyed by message id.
    pub checkpoints: Vec<TurnCheckpointSummary>,
    /// Last loaded unified diff for the diff sheet.
    pub turn_diff: Option<TurnDiff>,
    /// Visible composer queue for the active session.
    pub queue: Vec<QueuedItemSummary>,
    /// Staged attachment chip strip.
    pub attachments: Vec<AttachmentSummary>,
    /// Unsent composer text. Kept on the model (not in the Composer
    /// component) so a stream finish, a snapshot replay or a view switch
    /// can never wipe it; only an explicit send clears it — see
    /// [`AppModel::clear_draft`]. Local UI state only, never serialised.
    pub draft: String,
    /// Sessions whose stream finished while another session was active.
    pub unread_session_ids: HashSet<String>,
    /// Non-secret GitHub Actions watcher state.
    pub ci: CiStatus,
    /// Recent orchestrator runs.
    pub sectioned_runs: Vec<SectionedRunSummary>,
    /// Recent Table Mode runs for the current session.
    pub table_runs: Vec<TableRunSummary>,
    /// Live streamed text per table seat/Chair, keyed run⇢seat⇢round.
    /// `TableRunUpdated` rows carry only settled seat content, so the live
    /// cards render this until the seat persists its final answer.
    pub table_live: HashMap<String, String>,
    /// Whether the composer is in Table Mode (mutually exclusive with the
    /// persisted Orchestrator Mode switch; see [`AppModel::composer_mode`]).
    pub table_mode: bool,
    /// Seats configured in the Table sheet (`2..=5` to start a run).
    pub table_seats: Vec<TableSeatRef>,
    /// Chair designated in the Table sheet; `None` falls back to seat one.
    pub table_chair: Option<TableSeatRef>,
    /// Give every seat the read-only workspace block and read-only tools.
    /// Defaults on inside a project until the user flips it explicitly.
    pub table_read_only_ctx: bool,
    /// Whether flipping `table_read_only_ctx` was an explicit user choice.
    pub table_read_only_touched: bool,
    /// Run the optional anonymized Round 2 cross-critique before synthesis.
    pub table_cross_critique: bool,
    /// Persisted Orchestrator Mode controls (sheet + composer pill).
    pub sectioned_settings: SectionedSettings,
    /// Connected GitHub login, or empty when disconnected.
    pub github_username: String,
    /// Whether this build can offer the GitHub device-flow button.
    pub github_device_flow_available: bool,
    /// Latest fetched GitHub repositories for the clone picker.
    pub github_repos: Vec<GitHubRepo>,
    /// Last GitHub fetch error shown inside the connect modal.
    pub github_error: String,
    /// Pending device-flow prompt (user code + verification URL).
    pub github_device_flow: Option<GitHubDeviceFlow>,
    pub ready: bool,
    /// Latest Files-tab listing (`None` until the first `ListDir` answers).
    pub files_listing: Option<FilesListing>,
    /// Project-relative directory the Files tab is browsing (`""` = root).
    pub files_rel: String,
    /// Whether dotfiles and `.gitignore`d entries are shown.
    pub files_show_hidden: bool,
    /// File open in the code viewer, if any.
    pub files_file: Option<FileContent>,
    /// Quick Edit draft; kept separate from `files_file.content` so a stale
    /// re-emit never clobbers an in-progress edit.
    pub files_draft: String,
    /// Whether the code viewer is in Quick Edit mode.
    pub files_editing: bool,
    /// Listening loopback ports from the latest `LocalPorts` answer.
    pub local_ports: Vec<u16>,
    /// Preview console lines received so far (bounded to the last 500).
    pub preview_console: Vec<String>,
    /// Voice-to-prompt engine selection (`speech` default, `whisper`).
    pub voice_engine: String,
    /// True when `whisper-cli` was detected in the guest (toggle visible).
    pub voice_whisper_available: bool,
    /// Whether voice capture is currently running (mic pulses).
    pub voice_listening: bool,
    /// Latest interim transcript shown as the composer ghost line.
    pub voice_partial: String,
    /// Drawer full-text search hits for the latest query (newest first).
    pub search_hits: Vec<SearchHit>,
    /// Query that produced `search_hits`.
    pub search_query: String,
    /// Whether the daemon answered search with FTS5 (vs the LIKE fallback).
    pub search_fts_available: bool,
    /// Usage & Quota rollup from the last `UsageSummary` frame.
    pub usage_summary: Option<UsageSummary>,
    /// Per-turn token/cost footer visibility (snapshot-mirrored toggle).
    pub usage_footer_enabled: bool,
    /// Markdown of the last session export, kept for clipboard copy.
    pub last_export_markdown: Option<String>,
    /// Pending interactive permission prompts in arrival order.
    pub permission_queue: Vec<PermissionPrompt>,
    /// True after the user minimized the pop-up to its floating pill.
    pub permission_minimized: bool,
    /// Selected `AskUserQuestion` labels per question text (draft state).
    pub permission_answers: std::collections::HashMap<String, Vec<String>>,
    /// Deny-note draft for the front prompt.
    pub permission_note: String,
    /// Pending jump-to-message target `(session_id, message_id)`; the chat
    /// pane scrolls (paging older messages in) until the row exists.
    pub scroll_target: Option<(String, String)>,
}

/// Preview console lines kept in the UI model.
const MAX_PREVIEW_CONSOLE_LINES: usize = 500;

impl AppModel {
    /// Restore the local, non-secret UI preferences before the first snapshot.
    pub fn from_prefs() -> Self {
        let mut model = Self::default();
        let pref = bridge::pref(MODEL_PREF_KEY);
        // Model ids may contain '/', so split on the first one only.
        let saved = pref
            .as_deref()
            .and_then(|value| value.split_once('/'))
            .filter(|(provider, model)| !provider.is_empty() && !model.is_empty());
        if let Some((provider_id, model_id)) = saved {
            model.selection = ModelSelection {
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
            };
        }
        if let Some(level) =
            bridge::pref(THINKING_PREF_KEY).and_then(|value| ThinkingLevel::parse(&value))
        {
            model.thinking = level;
        }
        model.appearance = bridge::pref(APPEARANCE_PREF_KEY)
            .and_then(|value| AppearanceMode::parse(&value))
            .unwrap_or_default();
        bridge::apply_appearance(model.appearance);
        model
    }

    /// Replace all state from an authoritative snapshot (attach or reattach).
    pub fn apply_snapshot(&mut self, snapshot: AppSnapshot) {
        let changed = self.active_session_id != snapshot.active_session_id;
        let prev_project = self.active_project_id.clone();
        self.sessions = snapshot.sessions;
        self.usage_footer_enabled = snapshot.usage_footer;
        self.permission_queue = snapshot.pending_permissions;
        if self.permission_queue.is_empty() {
            self.permission_minimized = false;
            self.permission_answers.clear();
            self.permission_note.clear();
        }
        self.active_session_id = snapshot.active_session_id;
        self.messages = snapshot.messages.into_iter().map(message_view).collect();
        self.has_more = snapshot.has_more_messages;
        self.providers = snapshot.providers;
        self.daemon_sha = snapshot.daemon_sha;
        self.projects = snapshot.projects;
        self.active_project_id = snapshot.active_project_id;
        if prev_project != self.active_project_id {
            // Files/preview state is keyed to the project; never show the
            // previous project's tree or open file after a switch.
            self.files_listing = None;
            self.files_rel.clear();
            self.files_file = None;
            self.files_draft.clear();
            self.files_editing = false;
        }
        self.rootfs = snapshot.rootfs;
        self.has_git_pat = snapshot.has_git_pat;
        self.update = snapshot.update;
        self.harnesses = snapshot
            .harnesses
            .into_iter()
            .map(|info| (info.id, info))
            .collect();
        if changed {
            // The queue is keyed to a session; never let a previous session's
            // pending turns bleed into the newly active one.
            self.queue.clear();
            self.attachments.clear();
            if let Some(session) = self.active_session() {
                let provider_id = session.provider_id.clone();
                let model_id = session.model_id.clone();
                let thinking = session.thinking_level;
                self.selection = ModelSelection {
                    provider_id,
                    model_id,
                };
                self.thinking = thinking;
            }
        }
        // The daemon's SQLite row is authoritative; mirror it into the local
        // pref so the next frame-0 paint already uses the right palette.
        if self.appearance != snapshot.appearance {
            self.appearance = snapshot.appearance;
            bridge::set_pref(APPEARANCE_PREF_KEY, self.appearance.as_str());
            bridge::apply_appearance(self.appearance);
        }
        self.shizuku = snapshot.shizuku;
        self.pilot_active = snapshot.pilot_active;
        self.pilot_overlay = snapshot.pilot_overlay;
        self.is_dev_flavor = snapshot.is_dev_flavor;
        // Drop stale probe badges for servers that no longer exist.
        let live: HashSet<String> = snapshot
            .mcp_servers
            .iter()
            .map(|server| server.id.clone())
            .collect();
        self.mcp_tests.retain(|id, _| live.contains(id));
        self.mcp_servers = snapshot.mcp_servers;
        self.skills = snapshot.skills;
        self.skill_catalog = snapshot.skill_catalog;
        self.dev_tools = snapshot.dev_tools;
        self.auto_commit_global = snapshot.auto_commit_global;
        self.checkpoints = snapshot.checkpoints;
        self.sectioned_runs = snapshot.sectioned_runs;
        self.table_runs = snapshot.table_runs;
        // Read-only workspace context follows the project (on inside a
        // project, off in General) until the user flips it explicitly.
        if !self.table_read_only_touched {
            self.table_read_only_ctx = self.active_project_id.is_some();
        }
        self.sectioned_settings = snapshot.sectioned_settings;
        self.github_username = snapshot.github_username;
        self.github_device_flow_available = snapshot.github_device_flow_available;
        self.quota_settings = snapshot.quota_settings.normalized();
        self.voice_engine = mesa_proto::normalize_voice_engine(&snapshot.voice_engine);
        self.voice_whisper_available = snapshot.voice_whisper_available;
        self.local_llm = snapshot.local_llm;
        // Keep a still-valid local selection on an unchanged session; on a
        // switch we adopt the session row first, then validate the choice.
        self.ensure_selection();
        self.ready = true;
    }

    /// Apply one live `LocalLlmStatus` frame (install/download progress).
    pub fn apply_local_llm(&mut self, status: LocalLlmStatus) {
        self.local_llm = status;
    }

    /// Apply one live `PilotStatus` frame without a full snapshot.
    pub fn apply_pilot_status(&mut self, status: PilotStatus) {
        self.shizuku = status.shizuku;
        self.pilot_active = status.active;
    }

    /// Store one background pilot self-test report and clear the running
    /// flag the Test button set when the run started.
    pub fn apply_pilot_selftest(&mut self, report: PilotSelfTestReport) {
        self.pilot_selftest = Some(report);
        self.pilot_selftest_running = false;
    }

    /// Upsert one live Full Device Self-Test step (Running, then its
    /// verdict) and mark the run active while steps stream in.
    pub fn apply_device_selftest_step(&mut self, step: DeviceSelfTestStep) {
        if step.status == DeviceSelfTestStatus::Running {
            self.device_selftest_running = true;
        }
        match self
            .device_selftest_steps
            .iter_mut()
            .find(|row| row.step == step.step)
        {
            Some(existing) => *existing = step,
            None => self.device_selftest_steps.push(step),
        }
    }

    /// Store the final Full Device Self-Test Markdown and clear the
    /// running flag the Run button set when the run started.
    pub fn apply_device_selftest_report(&mut self, report: DeviceSelfTestReport) {
        self.device_selftest_markdown = Some(report.markdown);
        self.device_selftest_running = false;
    }

    /// Replace the GitHub repository list after a fetch.
    pub fn apply_github_repos(&mut self, username: String, repos: Vec<GitHubRepo>, error: String) {
        if !username.is_empty() {
            self.github_username = username;
        }
        self.github_repos = repos;
        self.github_error = error;
        self.github_device_flow = None;
    }

    /// Show the device-flow prompt in the GitHub connect modal.
    pub fn apply_github_device_flow(&mut self, flow: GitHubDeviceFlow) {
        self.github_device_flow = Some(flow);
    }

    /// Drop submitted attachment chips locally the moment a turn is sent.
    pub fn clear_submitted_attachments(&mut self, ids: &[String]) {
        self.attachments.retain(|row| !ids.contains(&row.id));
    }

    /// Clear the composer draft. Called only by the explicit
    /// submit/queue/steer handlers after the daemon body is sent — never
    /// from `apply_finished` or `apply_snapshot`, so text typed mid-stream
    /// survives the turn completing and any snapshot replay.
    pub fn clear_draft(&mut self) {
        self.draft = String::new();
    }

    /// Store the newest probe result for one MCP server.
    pub fn apply_mcp_test(&mut self, result: McpTestResult) {
        self.mcp_tests.insert(result.server_id.clone(), result);
    }

    /// Show the inspected `SKILL.md` body in the Skills Hub.
    pub fn apply_skill_detail(&mut self, detail: SkillDetail) {
        self.skill_detail = Some(detail);
    }

    /// Update the live guest developer-tool status from a daemon frame.
    pub fn apply_dev_tools(&mut self, tools: Vec<DevToolInfo>) {
        self.dev_tools = tools;
    }

    /// Replace the locally stored backup list.
    pub fn apply_backup_list(&mut self, files: Vec<BackupFile>) {
        self.backups = files;
    }

    /// Insert or refresh one exported archive without dropping the others.
    pub fn apply_backup_file(&mut self, file: BackupFile) {
        if let Some(existing) = self.backups.iter_mut().find(|row| row.path == file.path) {
            *existing = file;
        } else {
            self.backups.push(file);
        }
    }

    /// Remember the non-secret report of a completed restore.
    pub fn apply_restore_report(&mut self, report: RestoreReport) {
        self.restore_report = Some(report);
    }

    /// Apply one changed checkpoint row without a full snapshot.
    pub fn apply_checkpoint(&mut self, checkpoint: TurnCheckpointSummary) {
        self.checkpoints
            .retain(|row| row.message_id != checkpoint.message_id);
        self.checkpoints.push(checkpoint);
    }

    /// Show the bounded unified diff of one turn.
    pub fn apply_turn_diff(&mut self, diff: TurnDiff) {
        self.turn_diff = Some(diff);
    }

    /// Replace the visible composer queue.
    /// Store the latest Files listing and remember its directory.
    pub fn apply_files_listing(&mut self, listing: FilesListing) {
        self.files_rel = listing.rel.clone();
        self.files_listing = Some(listing);
    }

    /// Store viewer content. While editing the same file, a re-emit whose
    /// text differs from the draft (the stale-write guard re-sends the fresh
    /// on-disk copy) updates the viewed file/mtime but keeps the draft; a
    /// re-emit matching the draft is our own save landing, which exits edit
    /// mode. Any other file replaces the draft and exits edit mode.
    pub fn apply_file_content(&mut self, content: FileContent) {
        let same_file = self
            .files_file
            .as_ref()
            .is_some_and(|file| file.rel == content.rel && file.project_id == content.project_id);
        if self.files_editing && same_file {
            if content.content == self.files_draft {
                self.files_editing = false;
                self.files_draft = content.content.clone();
            }
            self.files_file = Some(content);
            return;
        }
        self.files_editing = false;
        self.files_draft = content.content.clone();
        self.files_file = Some(content);
    }

    /// Listening loopback ports for the preview sheet.
    pub fn apply_local_ports(&mut self, ports: Vec<u16>) {
        self.local_ports = ports;
    }

    /// Append preview console lines, keeping only the most recent 500.
    pub fn apply_preview_console(&mut self, lines: Vec<String>) {
        self.preview_console.extend(lines);
        if self.preview_console.len() > MAX_PREVIEW_CONSOLE_LINES {
            let excess = self.preview_console.len() - MAX_PREVIEW_CONSOLE_LINES;
            self.preview_console.drain(..excess);
        }
    }

    /// Apply one voice-to-prompt relay frame. Partials only feed the
    /// ghost line; a final appends to the draft (existing text kept)
    /// via the shared pure `append_transcript`.
    pub fn apply_voice_transcript(&mut self, partial: bool, text: String, error: String) {
        if !error.is_empty() {
            self.voice_listening = false;
            self.voice_partial.clear();
            self.notice = Some(Notice {
                scope: "voice".to_owned(),
                ok: false,
                text: error,
            });
            return;
        }
        if partial {
            self.voice_partial = text;
            return;
        }
        self.voice_listening = false;
        self.voice_partial.clear();
        if !text.trim().is_empty() {
            self.draft = mesa_proto::append_transcript(&self.draft, &text);
        }
    }

    /// Whether the selected voice engine is local Whisper.
    pub fn voice_engine_is_whisper(&self) -> bool {
        mesa_proto::normalize_voice_engine(&self.voice_engine) == mesa_proto::VOICE_ENGINE_WHISPER
    }

    /// Adopt and persist a voice engine selection (`speech` | `whisper`).
    pub fn set_voice_engine(&mut self, engine: &str) {
        let normalized = mesa_proto::normalize_voice_engine(engine);
        self.voice_engine = normalized.clone();
        bridge::send_body(ClientBody::SetVoiceEngine { engine: normalized });
    }

    /// Ask the daemon to list `rel` in the active project.
    pub fn list_dir(&self, rel: &str) {
        bridge::send_body(ClientBody::ListDir {
            project_id: self.active_project_id.clone().unwrap_or_default(),
            rel: rel.to_owned(),
            show_hidden: self.files_show_hidden,
        });
    }

    /// Open a file in the viewer (leaves Quick Edit first).
    pub fn open_file(&mut self, rel: &str) {
        self.files_editing = false;
        bridge::send_body(ClientBody::ReadFile {
            project_id: self.active_project_id.clone().unwrap_or_default(),
            rel: rel.to_owned(),
        });
    }

    /// Re-read the open file from disk, discarding the Quick Edit draft.
    pub fn reload_file(&mut self) {
        let rel = self.files_file.as_ref().map(|file| file.rel.clone());
        if let Some(rel) = rel {
            self.open_file(&rel);
        }
    }

    /// Close the viewer file and return to the listing.
    pub fn close_file(&mut self) {
        self.files_file = None;
        self.files_draft.clear();
        self.files_editing = false;
    }

    /// Send the Quick Edit draft with the fingerprint it was read at
    /// (`content_sha256` + size, plus `mtime_ns` fallback); the daemon
    /// rejects the write when the file changed underneath us — even when
    /// the external edit landed in the same coarse timestamp tick. The
    /// daemon's returned [`FileContent`] carries the fresh fingerprint,
    /// which [`Self::apply_file_content`] stores for the next save.
    pub fn save_file(&self) {
        if let Some(file) = &self.files_file {
            bridge::send_body(ClientBody::WriteFile {
                project_id: file.project_id.clone(),
                rel: file.rel.clone(),
                content: self.files_draft.clone(),
                expected_mtime_ns: file.mtime_ns,
                expected_content_sha256: file.content_sha256.clone(),
                expected_size_bytes: file.size_bytes,
            });
        }
    }

    pub fn apply_queue(&mut self, session_id: &str, items: Vec<QueuedItemSummary>) {
        if self.active_session_id.as_deref() == Some(session_id) {
            self.queue = items;
        }
    }

    /// Replace the staged attachment chip strip.
    pub fn apply_attachments(&mut self, items: Vec<AttachmentSummary>) {
        self.attachments = items;
    }

    /// Apply one CI watcher snapshot.
    pub fn apply_ci(&mut self, status: CiStatus) {
        self.ci = status;
    }

    /// Apply one changed orchestrator run without a full snapshot.
    pub fn apply_sectioned_run(&mut self, run: SectionedRunSummary) {
        self.sectioned_runs.retain(|row| row.id != run.id);
        self.sectioned_runs.insert(0, run);
    }

    /// Apply one changed section to its run.
    pub fn apply_section_update(&mut self, run_id: &str, section: mesa_proto::SectionSummary) {
        if let Some(run) = self.sectioned_runs.iter_mut().find(|row| row.id == run_id) {
            run.sections.retain(|row| row.id != section.id);
            run.sections.push(section);
        }
    }

    /// Apply one changed table run without a full snapshot.
    pub fn apply_table_run(&mut self, run: TableRunSummary) {
        let terminal = matches!(
            run.status,
            TableRunStatus::Completed | TableRunStatus::Failed | TableRunStatus::Cancelled
        );
        let run_id = run.id.clone();
        self.table_runs.retain(|row| row.id != run.id);
        self.table_runs.insert(0, run);
        if terminal {
            // Settled rows carry the final seat/synthesis text; drop the
            // streamed copies so the map stays bounded to live runs.
            let prefix = format!("{run_id}\u{1f}");
            self.table_live.retain(|key, _| !key.starts_with(&prefix));
        }
    }

    /// Append one streamed chunk to its seat (or Chair) live card.
    pub fn apply_table_delta(&mut self, delta: TableSeatDelta) {
        if delta.text_delta.is_empty() {
            return;
        }
        let key = table_live_key(&delta.run_id, &delta.seat_id, delta.round);
        self.table_live
            .entry(key)
            .or_default()
            .push_str(&delta.text_delta);
    }

    /// Apply the terminal Chair synthesis onto its run card.
    pub fn apply_table_synthesis(&mut self, synthesis: TableSynthesis) {
        if let Some(run) = self
            .table_runs
            .iter_mut()
            .find(|row| row.id == synthesis.run_id)
        {
            run.synthesis = synthesis.content;
        }
    }

    /// Live streamed text of one seat in one round, empty when not streaming.
    pub fn table_live_text(&self, run_id: &str, seat_id: &str, round: u32) -> String {
        self.table_live
            .get(&table_live_key(run_id, seat_id, round))
            .cloned()
            .unwrap_or_default()
    }

    /// Live streamed Chair text (round 3) of one run, if any.
    pub fn table_chair_live(&self, run_id: &str) -> String {
        let prefix = format!("{run_id}\u{1f}");
        for (key, text) in &self.table_live {
            if key.starts_with(&prefix) && key.ends_with("\u{1f}3") {
                return text.clone();
            }
        }
        String::new()
    }

    /// Whether a table run is live in the current session.
    pub fn table_running(&self) -> bool {
        self.table_runs.iter().any(|run| {
            matches!(
                run.status,
                TableRunStatus::Running
                    | TableRunStatus::CrossCritique
                    | TableRunStatus::Synthesizing
            )
        })
    }

    /// Seat/Chair options: the Section 7 role list without the Default row,
    /// since a seat must name a concrete provider and model.
    pub fn table_seat_options(&self) -> Vec<(String, String)> {
        self.role_model_options()
            .into_iter()
            .filter(|(value, _)| !value.is_empty())
            .collect()
    }

    /// Toggle one seat in the picker, enforcing the 2..=5 seat bounds.
    pub fn toggle_table_seat(&mut self, seat: TableSeatRef) {
        if let Some(index) = self.table_seats.iter().position(|row| row == &seat) {
            self.table_seats.remove(index);
        } else if self.table_seats.len() < mesa_proto::TABLE_MAX_SEATS {
            self.table_seats.push(seat);
        }
    }

    /// Designated Chair model, falling back to the first seat, then to the
    /// active chat selection, so a start payload is always complete.
    pub fn table_chair_ref(&self) -> TableSeatRef {
        if let Some(chair) = self
            .table_chair
            .iter()
            .find(|chair| !chair.provider_id.trim().is_empty())
        {
            return chair.clone();
        }
        if let Some(seat) = self.table_seats.first() {
            return seat.clone();
        }
        TableSeatRef {
            provider_id: self.selection.provider_id.clone(),
            model_id: self.selection.model_id.clone(),
        }
    }

    /// Build the start payload for the configured seats/Chair/toggles.
    pub fn table_start(&self, prompt: String) -> TableStart {
        TableStart {
            seats: self.table_seats.clone(),
            chair: self.table_chair_ref(),
            prompt,
            read_only_ctx: self.table_read_only_ctx,
            cross_critique: self.table_cross_critique,
        }
    }

    /// Current composer mode derived from the persisted Orchestrator switch
    /// and the local Table flag (they are kept mutually exclusive).
    pub fn composer_mode(&self) -> ComposerMode {
        if self.table_mode {
            ComposerMode::Table
        } else if self.sectioned_settings.enabled {
            ComposerMode::Orchestrator
        } else {
            ComposerMode::Single
        }
    }

    /// Set the run mode directly (the shared segmented menu); equivalent to
    /// cycling to `mode`, keeping Orchestrator/Table mutually exclusive and
    /// persisting the Orchestrator switch whenever it flips.
    pub fn set_composer_mode(&mut self, mode: ComposerMode) {
        match mode {
            ComposerMode::Single => {
                self.table_mode = false;
                if self.sectioned_settings.enabled {
                    self.sectioned_settings.enabled = false;
                    self.send_sectioned_settings();
                }
            }
            ComposerMode::Orchestrator => {
                self.sectioned_settings.enabled = true;
                self.table_mode = false;
                self.send_sectioned_settings();
            }
            ComposerMode::Table => {
                self.sectioned_settings.enabled = false;
                self.table_mode = true;
                self.send_sectioned_settings();
            }
        }
    }

    /// Cycle Single → Orchestrator → Table → Single, persisting the
    /// Orchestrator switch whenever it flips so the sheet and pill agree.
    pub fn cycle_composer_mode(&mut self) {
        self.set_composer_mode(self.composer_mode().next());
    }

    /// Persist the Orchestrator settings exactly as the mode pill sends them.
    fn send_sectioned_settings(&self) {
        bridge::send_body(ClientBody::SetSectionedSettings {
            settings: self.sectioned_settings.clone().normalized(),
        });
    }

    /// Look up the checkpoint of one assistant message.
    pub fn checkpoint_for(&self, message_id: &str) -> Option<&TurnCheckpointSummary> {
        self.checkpoints
            .iter()
            .find(|row| row.message_id == message_id)
    }

    /// Enabled installed skills, slug order.
    pub fn enabled_skills(&self) -> Vec<SkillSummary> {
        self.skills
            .iter()
            .filter(|skill| skill.enabled)
            .cloned()
            .collect()
    }

    /// Number of enabled MCP servers (the Settings entry row count).
    pub fn enabled_mcp_count(&self) -> usize {
        self.mcp_servers
            .iter()
            .filter(|server| server.enabled)
            .count()
    }

    /// Append a bounded, sanitised harness console line (last 200 lines).
    /// A screen frame replaces earlier frames for that harness so a full-screen
    /// redraw shows one clean frame instead of stacking duplicate screens.
    pub fn push_harness_log(&mut self, log: HarnessLog) {
        if log.screen {
            let id = log.id;
            self.harness_log.retain(|e| e.id != id || !e.screen);
        }
        self.harness_log.push(log);
        if self.harness_log.len() > 200 {
            let excess = self.harness_log.len() - 200;
            self.harness_log.drain(..excess);
        }
    }

    /// Sessions belonging to the active project, or general chats when none.
    pub fn visible_sessions(&self) -> Vec<SessionSummary> {
        self.sessions
            .iter()
            .filter(|session| session.project_id.as_deref() == self.active_project_id.as_deref())
            .cloned()
            .collect()
    }

    /// Display name of the selected project, or "General".
    pub fn active_project_name(&self) -> String {
        self.projects
            .iter()
            .find(|project| Some(project.id.as_str()) == self.active_project_id.as_deref())
            .map(|project| project.name.clone())
            .unwrap_or_else(|| "General".to_owned())
    }

    /// Add a freshly persisted turn, ignoring duplicates and inactive sessions.
    pub fn apply_created(&mut self, msg: ChatMessage) {
        if self.active_session_id.as_deref() != Some(msg.session_id.as_str()) {
            return;
        }
        if self.messages.iter().any(|view| view.msg.id == msg.id) {
            return;
        }
        self.messages.push(message_view(msg));
    }

    /// Apply the final lifecycle event and flush any partial markdown
    /// tail. The finished turn's live stream entry (already removed from
    /// `ActiveStreamState` by the caller) is folded into the static view
    /// first, so deltas that only ever touched the stream signal land
    /// here exactly once.
    pub fn apply_finished(&mut self, finished: StreamFinished, stream: Option<&StreamingMessage>) {
        for view in &mut self.messages {
            if view.msg.id == finished.message_id && view.msg.session_id == finished.session_id {
                let live = stream.filter(|entry| {
                    entry.session_id == finished.session_id
                        && entry.status == MessageStatus::Streaming
                });
                if let Some(entry) = live {
                    view.msg.content.clone_from(&entry.content);
                    view.msg.thinking.clone_from(&entry.thinking);
                    view.msg.tool_trace.clone_from(&entry.tool_trace);
                    view.tool_marks.clone_from(&entry.tool_marks);
                    view.doc = entry.doc.clone();
                }
                view.msg.status = finished.status;
                view.msg.error_text = finished.error_text;
                view.msg.input_tokens = finished.input_tokens;
                view.msg.output_tokens = finished.output_tokens;
                if let Some(cached) = finished.cached_input_tokens {
                    view.msg.cached_input_tokens = cached;
                }
                if let Some(thinking) = finished.thinking_tokens {
                    view.msg.thinking_tokens = thinking;
                }
                if let Some(vision) = finished.vision_images {
                    view.msg.vision_images = vision;
                }
                view.msg.usage_cost_micro_usd = finished.usage_cost_micro_usd;
                view.msg.usage_billing = finished.usage_billing;
                view.tool_capped = finished.capped;
                view.doc.finish();
                return;
            }
        }
    }

    /// Apply one targeted daemon patch (no full snapshot replay).
    pub fn apply_patch(&mut self, patch: AppPatch) {
        match patch {
            AppPatch::ActiveSession {
                active_session_id,
                session,
                messages,
                has_more,
                sectioned_runs,
            } => {
                self.sectioned_runs = sectioned_runs;
                self.apply_active_session_patch(active_session_id, session, messages, has_more);
            }
            AppPatch::ProjectSwitched {
                project,
                active_project_id,
                sessions,
            } => self.apply_project_switched_patch(project, active_project_id, sessions),
            AppPatch::SettingChanged { key, value_json } => {
                self.apply_setting_patch(&key, &value_json);
            }
            AppPatch::ProviderUpdated(info) => {
                let provider_id = info.config.provider_id.clone();
                if let Some(existing) = self
                    .providers
                    .iter_mut()
                    .find(|row| row.config.provider_id == provider_id)
                {
                    *existing = info;
                } else {
                    self.providers.push(info);
                }
                self.ensure_selection();
            }
            AppPatch::SessionUpdated(row) => self.upsert_session_row(row),
            AppPatch::SessionRemoved { session_id } => {
                self.sessions.retain(|row| row.id != session_id);
                if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                    self.active_session_id = None;
                    self.messages.clear();
                    self.queue.clear();
                    self.attachments.clear();
                }
            }
            AppPatch::ProjectUpdated(project) => self.upsert_project_row(project),
            AppPatch::SkillUpdated(summary) => self.upsert_skill_row(summary),
            AppPatch::SkillRemoved { slug } => {
                self.skills.retain(|row| row.slug != slug);
            }
            AppPatch::PermissionRequest(prompt) => self.apply_permission_request(prompt),
            AppPatch::PermissionResolved { request_id } => {
                self.apply_permission_resolved(&request_id);
            }
        }
    }

    /// Land in a switched-to session: adopt its row/selection and replay
    /// page, mirroring the session-change block of `apply_snapshot`.
    fn apply_active_session_patch(
        &mut self,
        active_session_id: Option<String>,
        session: Option<SessionSummary>,
        messages: Vec<ChatMessage>,
        has_more: bool,
    ) {
        let changed = self.active_session_id != active_session_id;
        if let Some(row) = session {
            self.upsert_session_row(row);
        }
        self.active_session_id = active_session_id.clone();
        // Opening a session acknowledges its unread completion.
        if changed {
            if let Some(id) = active_session_id.as_deref() {
                self.unread_session_ids.remove(id);
            }
        }
        self.messages = messages.into_iter().map(message_view).collect();
        self.has_more = has_more;
        self.ready = true;
        if changed {
            // The queue is keyed to a session; never let a previous
            // session's pending turns bleed into the newly active one.
            self.queue.clear();
            self.attachments.clear();
            if let Some(session) = self.active_session() {
                let provider_id = session.provider_id.clone();
                let model_id = session.model_id.clone();
                let thinking = session.thinking_level;
                self.selection = ModelSelection {
                    provider_id,
                    model_id,
                };
                self.thinking = thinking;
            }
        }
        self.ensure_selection();
    }

    /// Merge a project switch: swap in the new project's session rows,
    /// keep other projects' rows, and drop project-keyed Files state.
    fn apply_project_switched_patch(
        &mut self,
        project: Option<ProjectSummary>,
        active_project_id: Option<String>,
        sessions: Vec<SessionSummary>,
    ) {
        let prev_project = self.active_project_id.clone();
        if let Some(project) = project {
            self.upsert_project_row(project);
        }
        self.active_project_id = active_project_id.clone();
        self.sessions
            .retain(|row| row.project_id != active_project_id);
        self.sessions.extend(sessions);
        if prev_project != self.active_project_id {
            // Files/preview state is keyed to the project; never show the
            // previous project's tree or open file after a switch.
            self.files_listing = None;
            self.files_rel.clear();
            self.files_file = None;
            self.files_draft.clear();
            self.files_editing = false;
        }
        if !self.table_read_only_touched {
            self.table_read_only_ctx = self.active_project_id.is_some();
        }
    }

    /// Apply one JSON-encoded persisted setting; unknown keys are ignored
    /// so an older client tolerates a newer daemon.
    fn apply_setting_patch(&mut self, key: &str, value_json: &str) {
        match key {
            "quota_settings" => {
                if let Ok(settings) = serde_json::from_str::<QuotaSettings>(value_json) {
                    self.quota_settings = settings.normalized();
                }
            }
            "sectioned_settings" => {
                if let Ok(settings) = serde_json::from_str::<SectionedSettings>(value_json) {
                    self.sectioned_settings = settings.normalized();
                }
            }
            "appearance" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    if let Some(mode) = AppearanceMode::parse(&value) {
                        if self.appearance != mode {
                            self.appearance = mode;
                            bridge::set_pref(APPEARANCE_PREF_KEY, mode.as_str());
                            bridge::apply_appearance(mode);
                        }
                    }
                }
            }
            "voice_engine" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    self.voice_engine = mesa_proto::normalize_voice_engine(&value);
                }
            }
            "github_username" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    self.github_username = value;
                }
            }
            "auto_commit_global" => {
                if let Some(value) = patch_bool(value_json) {
                    self.auto_commit_global = value;
                }
            }
            "voice_whisper_available" => {
                if let Some(value) = patch_bool(value_json) {
                    self.voice_whisper_available = value;
                }
            }
            "pilot_overlay" => {
                if let Some(value) = patch_bool(value_json) {
                    self.pilot_overlay = value;
                }
            }
            "usage_footer" => {
                if let Some(value) = patch_bool(value_json) {
                    self.usage_footer_enabled = value;
                }
            }
            "has_git_pat" => {
                if let Some(value) = patch_bool(value_json) {
                    self.has_git_pat = value;
                }
            }
            _ => {}
        }
    }

    fn upsert_session_row(&mut self, row: SessionSummary) {
        if let Some(existing) = self.sessions.iter_mut().find(|item| item.id == row.id) {
            *existing = row;
        } else {
            self.sessions.insert(0, row);
        }
    }

    fn upsert_project_row(&mut self, project: ProjectSummary) {
        if let Some(existing) = self.projects.iter_mut().find(|item| item.id == project.id) {
            *existing = project;
        } else {
            self.projects.push(project);
        }
    }

    fn upsert_skill_row(&mut self, summary: SkillSummary) {
        let slug = summary.slug.clone();
        if let Some(existing) = self.skills.iter_mut().find(|row| row.slug == slug) {
            *existing = summary;
            return;
        }
        let needle = slug.to_lowercase();
        let pos = self
            .skills
            .iter()
            .position(|row| row.slug.to_lowercase() >= needle)
            .unwrap_or(self.skills.len());
        self.skills.insert(pos, summary);
    }

    /// Store one drawer search answer.
    pub fn apply_search_results(&mut self, query: String, hits: Vec<SearchHit>, fts: bool) {
        self.search_query = query;
        self.search_hits = hits;
        self.search_fts_available = fts;
    }

    /// Mirror per-turn usage onto the matching message view (footer data).
    pub fn apply_message_usage(&mut self, usage: MessageUsage) {
        for view in &mut self.messages {
            if view.msg.id == usage.message_id && view.msg.session_id == usage.session_id {
                view.msg.input_tokens = Some(usage.input_tokens);
                view.msg.cached_input_tokens = usage.cached_input_tokens;
                view.msg.output_tokens = Some(usage.output_tokens);
                view.msg.thinking_tokens = usage.thinking_tokens;
                view.msg.vision_images = usage.vision_images;
                view.msg.usage_cost_micro_usd = usage.cost_micro_usd;
                view.msg.usage_billing = usage.billing;
                return;
            }
        }
    }

    /// Store the latest Usage & Quota rollup for the Settings panel.
    pub fn apply_usage_summary(&mut self, summary: UsageSummary) {
        self.usage_summary = Some(summary);
    }

    /// Enqueue a new permission prompt (deduped by `request_id`).
    pub fn apply_permission_request(&mut self, prompt: PermissionPrompt) {
        if self
            .permission_queue
            .iter()
            .any(|queued| queued.request_id == prompt.request_id)
        {
            return;
        }
        self.permission_queue.push(prompt);
    }

    /// Drop one prompt after the daemon resolved/cancelled it.
    pub fn apply_permission_resolved(&mut self, request_id: &str) {
        self.permission_queue
            .retain(|queued| queued.request_id != request_id);
        if self.permission_queue.is_empty() {
            self.permission_minimized = false;
            self.permission_answers.clear();
            self.permission_note.clear();
        }
    }

    /// Front prompt of the queue, if any.
    pub fn front_permission(&self) -> Option<&PermissionPrompt> {
        self.permission_queue.first()
    }

    /// Toggle one option for one `AskUserQuestion` question.
    pub fn toggle_permission_answer(&mut self, question: &str, label: &str, multi: bool) {
        let selected = self
            .permission_answers
            .entry(question.to_owned())
            .or_default();
        if multi {
            if let Some(index) = selected.iter().position(|value| value == label) {
                selected.remove(index);
            } else {
                selected.push(label.to_owned());
            }
        } else if selected.len() == 1 && selected[0] == label {
            selected.clear();
        } else {
            *selected = vec![label.to_owned()];
        }
    }

    /// Flatten draft answers into the wire `(question, answer)` pairs.
    pub fn permission_answer_pairs(&self) -> Vec<(String, String)> {
        self.permission_answers
            .iter()
            .flat_map(|(question, answers)| {
                answers
                    .iter()
                    .map(move |answer| (question.clone(), answer.clone()))
            })
            .collect()
    }

    /// Send the user's decision for the front prompt (or `request_id`).
    pub fn respond_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        reason: Option<String>,
        answers: Vec<(String, String)>,
    ) {
        self.apply_permission_resolved(request_id);
        bridge::send_body(ClientBody::RespondPermission {
            request_id: request_id.to_owned(),
            decision,
            reason,
            answers,
        });
    }

    /// Forget every session rule for the active chat session.
    pub fn reset_session_approvals(&mut self) {
        if let Some(session_id) = self.active_session_id.clone() {
            bridge::send_body(ClientBody::ClearSessionPermissions { session_id });
        }
    }

    /// Arm a jump to `message_id` in `session_id` (drawer search hits).
    pub fn jump_to_message(&mut self, session_id: &str, message_id: &str) {
        self.scroll_target = Some((session_id.to_owned(), message_id.to_owned()));
    }

    /// Prepend a page of older messages for replay in the active session.
    pub fn apply_page(&mut self, page: MessagePage) {
        if self.active_session_id.as_deref() != Some(page.session_id.as_str()) {
            return;
        }
        self.has_more = page.has_more;
        let mut older: Vec<MessageView> = page
            .messages
            .into_iter()
            .filter(|msg| !self.messages.iter().any(|view| view.msg.id == msg.id))
            .map(message_view)
            .collect();
        if older.is_empty() {
            return;
        }
        older.extend(std::mem::take(&mut self.messages));
        self.messages = older;
    }

    /// Whether any visible turn is still streaming.
    pub fn is_generating(&self) -> bool {
        self.messages
            .iter()
            .any(|view| view.msg.status == MessageStatus::Streaming)
    }

    pub fn active_session(&self) -> Option<&SessionSummary> {
        let id = self.active_session_id.as_deref()?;
        self.sessions.iter().find(|session| session.id == id)
    }

    /// Sessions with a live stream right now (thin wrapper over the
    /// signal kept outside the model; see `AppModel::unread_session_ids`).
    pub fn running_session_ids(stream: &ActiveStreamState) -> Vec<String> {
        stream.running_session_ids()
    }

    /// Mark one finished session unread unless it is currently active.
    pub fn mark_stream_finished(&mut self, session_id: &str, active_id: Option<&str>) {
        if active_id == Some(session_id) {
            return;
        }
        self.unread_session_ids.insert(session_id.to_owned());
    }

    /// True when this session completed in the background and is unread.
    pub fn is_unread_session(&self, session_id: &str) -> bool {
        self.unread_session_ids.contains(session_id)
    }

    /// Acknowledge one session's unread completion (clear on open).
    pub fn clear_unread_session(&mut self, session_id: &str) {
        self.unread_session_ids.remove(session_id);
    }

    /// Prune unread marks for sessions that no longer exist.
    pub fn prune_unread_sessions(&mut self) {
        let known: HashSet<&str> = self.sessions.iter().map(|row| row.id.as_str()).collect();
        self.unread_session_ids
            .retain(|id| known.contains(id.as_str()));
    }

    /// API providers first, then every installed hosted CLI harness.
    pub fn model_options(&self) -> Vec<ModelGroup> {
        let mut groups: Vec<ModelGroup> = self
            .providers
            .iter()
            .filter(|provider| provider.config.enabled)
            // Only offer providers the user can actually call: a provider
            // needing a key that has none must never appear as a selectable
            // (or auto-selected) model — that was the Table/Orchestrator
            // "No API key set for Anthropic" dead end. Local-GGUF and
            // custom endpoints need no key.
            .filter(|provider| {
                !mesa_proto::provider_needs_api_key(&provider.config.provider_id)
                    || provider.has_api_key
            })
            .filter_map(|provider| {
                let mut models: Vec<String> = Vec::new();
                let choices = std::iter::once(&provider.config.default_model)
                    .chain(provider.catalog_models.iter())
                    .chain(provider.config.custom_models.iter());
                for model in choices {
                    let model = model.trim();
                    if !model.is_empty() && !models.iter().any(|existing| existing == model) {
                        models.push(model.to_owned());
                    }
                }
                if models.is_empty() {
                    None
                } else {
                    // The local GGUF runtime is metered at exactly $0 and
                    // always available offline; say so in the picker.
                    let tag = (provider.config.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID)
                        .then(|| "Local · $0".to_owned());
                    Some(ModelGroup {
                        provider_id: provider.config.provider_id.clone(),
                        label: provider.config.display_name.clone(),
                        models,
                        tag,
                    })
                }
            })
            .collect();
        for id in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            let Some(info) = self.harnesses.get(&id) else {
                continue;
            };
            if !info.in_model_picker() {
                continue;
            }
            groups.push(ModelGroup {
                provider_id: info.id.provider_id().to_owned(),
                label: info.id.picker_label().to_owned(),
                models: info.picker_models(),
                tag: info.picker_tag().map(str::to_owned),
            });
        }
        groups
    }

    /// Flat `(value, label)` options for the Orchestrator role pickers.
    ///
    /// Sourced from [`Self::model_options`] — the same list the header model
    /// picker shows — so every enabled API provider model and every model of
    /// an installed, picker-visible harness (grouped `agy` slugs included)
    /// is routable, instead of the pickers collapsing to just the Default
    /// row. Values encode `<provider_id>::<model_id>` so a role can route
    /// across providers; the empty value is the Default row.
    pub fn role_model_options(&self) -> Vec<(String, String)> {
        let mut options: Vec<(String, String)> =
            vec![(String::new(), "Default (active chat model)".to_owned())];
        for group in self.model_options() {
            let discovered: &[mesa_proto::HarnessModelEntry] = HarnessId::parse(&group.provider_id)
                .and_then(|id| self.harnesses.get(&id))
                .map(|info| info.discovered_models.as_slice())
                .unwrap_or(&[]);
            for model in &group.models {
                let label = if discovered.is_empty() {
                    model.clone()
                } else {
                    format_harness_model_label(discovered, model)
                };
                let value = format!("{}::{model}", group.provider_id);
                if !options.iter().any(|(existing, _)| existing == &value) {
                    options.push((value, format!("{} · {label}", group.label)));
                }
            }
        }
        options
    }

    /// Map a stored role slug to the picker option value that displays it.
    ///
    /// An encoded `<provider_id>::<model_id>` value passes through. A bare
    /// legacy slug (rows written before encoding existed) resolves exactly
    /// like the runtime resolves it: against the active chat provider first,
    /// then against any provider offering that model. Unmatched slugs pass
    /// through so the picker can show them verbatim instead of silently
    /// falling back to Default.
    pub fn resolve_role_value(&self, stored: &str) -> String {
        let stored = stored.trim();
        if stored.is_empty() || stored.contains("::") {
            return stored.to_owned();
        }
        let options = self.role_model_options();
        let own = format!("{}::{stored}", self.selection.provider_id);
        if options.iter().any(|(value, _)| value == &own) {
            return own;
        }
        let suffix = format!("::{stored}");
        for (value, _) in &options {
            if value.ends_with(&suffix) {
                return value.clone();
            }
        }
        stored.to_owned()
    }

    /// Grouped models discovered for one harness, in the CLI's own order.
    pub fn grouped_harness_models(&self, id: HarnessId) -> Vec<GroupedHarnessModel> {
        self.harnesses
            .get(&id)
            .map(|info| group_harness_models(&info.discovered_models))
            .unwrap_or_default()
    }

    /// The grouped entry that owns the current selection, if any.
    pub fn selected_grouped_model(&self) -> Option<GroupedHarnessModel> {
        let id = HarnessId::parse(&self.selection.provider_id)?;
        let slug = self.selection.model_id.as_str();
        self.grouped_harness_models(id)
            .into_iter()
            .find(|group| group.variants.iter().any(|variant| variant.slug == slug))
    }

    /// Friendly header label; the exact slug stays in `selection.model_id`.
    pub fn selection_label(&self) -> String {
        let model_id = self.selection.model_id.trim();
        if model_id.is_empty() {
            return "Choose model".to_owned();
        }
        let Some(id) = HarnessId::parse(&self.selection.provider_id) else {
            return model_id.to_owned();
        };
        match self.harnesses.get(&id) {
            Some(info) if !info.discovered_models.is_empty() => {
                format_harness_model_label(&info.discovered_models, model_id)
            }
            _ => model_id.to_owned(),
        }
    }

    /// Clamp, adopt and persist the Quota Saver controls.
    pub fn set_quota_settings(&mut self, settings: QuotaSettings) {
        let normalized = settings.normalized();
        self.quota_settings = normalized.clone();
        bridge::send_body(ClientBody::SetQuotaSettings {
            settings: normalized,
        });
    }

    /// Persist and apply the palette, and mirror it onto the host system bars.
    pub fn set_appearance(&mut self, mode: AppearanceMode) {
        self.appearance = mode;
        bridge::set_pref(APPEARANCE_PREF_KEY, mode.as_str());
        bridge::apply_appearance(mode);
        bridge::send_body(ClientBody::SetAppearance { mode });
    }

    /// Persist a model preference, adopt it immediately and update the active
    /// session row so the header and the provider invoked by the daemon agree.
    pub fn select_model(&mut self, provider_id: &str, model_id: &str) {
        self.selection = ModelSelection {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        };
        bridge::set_pref(MODEL_PREF_KEY, &format!("{provider_id}/{model_id}"));
        if let Some(session_id) = self.active_session_id.clone() {
            bridge::send_body(ClientBody::SetSessionModel {
                session_id,
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
                thinking_level: self.thinking,
            });
        }
    }

    /// Persist a thinking preference and mirror it onto the active session.
    pub fn set_thinking(&mut self, level: ThinkingLevel) {
        self.thinking = level;
        bridge::set_pref(THINKING_PREF_KEY, level.as_str());
        if let Some(session_id) = self.active_session_id.clone() {
            bridge::send_body(ClientBody::SetSessionModel {
                session_id,
                provider_id: self.selection.provider_id.clone(),
                model_id: self.selection.model_id.clone(),
                thinking_level: level,
            });
        }
    }

    /// Keep a still-valid preference, else pick the first keyed provider with a
    /// default model, else fall back to Anthropic's curated default.
    fn ensure_selection(&mut self) {
        let valid = self.model_options().iter().any(|group| {
            group.provider_id == self.selection.provider_id
                && group.models.contains(&self.selection.model_id)
        });
        if valid {
            return;
        }
        let keyed = self.providers.iter().find(|provider| {
            provider.config.enabled
                && provider.has_api_key
                && !provider.config.default_model.is_empty()
        });
        let (provider_id, model_id) = match keyed {
            Some(provider) => (
                provider.config.provider_id.clone(),
                provider.config.default_model.clone(),
            ),
            None => (DEFAULT_PROVIDER.to_owned(), DEFAULT_MODEL.to_owned()),
        };
        self.selection = ModelSelection {
            provider_id,
            model_id,
        };
    }
}

/// Composite key of one seat's live stream (unit separator cannot appear in
/// the generated ids, so prefix scans stay unambiguous).
fn table_live_key(run_id: &str, seat_id: &str, round: u32) -> String {
    format!("{run_id}\u{1f}{seat_id}\u{1f}{round}")
}

/// Micro-USD formatting lives in `mesa-proto` (shared with `mesa-core`,
/// which this crate must never depend on: its SQLite cannot build for WASM);
/// re-exported here for the usage views in this crate.
pub use mesa_proto::format_usd;

/// Compact token count: `999`, `1.2k`, `3.4M`.
pub fn compact_tokens(count: u64) -> String {
    if count < 1_000 {
        return count.to_string();
    }
    if count < 1_000_000 {
        return trim_tenths(count as f64 / 1_000.0, "k");
    }
    trim_tenths(count as f64 / 1_000_000.0, "M")
}

fn trim_tenths(value: f64, suffix: &str) -> String {
    let text = format!("{value:.1}");
    let text = text.strip_suffix(".0").unwrap_or(&text);
    format!("{text}{suffix}")
}

/// One-line per-turn usage footer: `1.2k in · 800 cached · 340 out · $0.0042`,
/// or `$0.00 (Subscription)` / `(Free)` / `(Local)` for non-metered billing.
/// `None` when the turn recorded no usage at all.
pub fn usage_footer_text(msg: &ChatMessage) -> Option<String> {
    let billing = msg.usage_billing.as_str();
    let has_tokens = msg.input_tokens.is_some() || msg.output_tokens.is_some();
    if !has_tokens && billing.is_empty() {
        return None;
    }
    let cost = match billing {
        "subscription" => "$0.00 (Subscription)".to_owned(),
        "free" => "$0.00 (Free)".to_owned(),
        "local" => "$0.00 (Local)".to_owned(),
        _ => format_usd(msg.usage_cost_micro_usd),
    };
    if !has_tokens {
        return Some(cost);
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(input) = msg.input_tokens {
        parts.push(format!("{} in", compact_tokens(u64::from(input))));
    }
    if msg.cached_input_tokens > 0 {
        parts.push(format!(
            "{} cached",
            compact_tokens(u64::from(msg.cached_input_tokens))
        ));
    }
    if let Some(output) = msg.output_tokens {
        parts.push(format!("{} out", compact_tokens(u64::from(output))));
    }
    if msg.thinking_tokens > 0 {
        parts.push(format!(
            "{} thinking",
            compact_tokens(u64::from(msg.thinking_tokens))
        ));
    }
    if msg.vision_images > 0 {
        parts.push(format!("{} img", msg.vision_images));
    }
    parts.push(cost);
    Some(parts.join(" · "))
}

/// One Usage & Quota bucket line (today / 7-day / total).
pub fn usage_bucket_line(label: &str, bucket: &UsageBucket) -> String {
    format!(
        "{label} — {} in · {} cached · {} out · {}",
        compact_tokens(bucket.input_tokens),
        compact_tokens(bucket.cached_input_tokens),
        compact_tokens(bucket.output_tokens),
        format_usd(bucket.cost_micro_usd)
    )
}

pub fn seat_value(seat: &TableSeatRef) -> String {
    format!("{}::{}", seat.provider_id, seat.model_id)
}

/// Parse a picker value back into a seat reference.
pub fn parse_seat_value(value: &str) -> Option<TableSeatRef> {
    let (provider_id, model_id) = value.trim().split_once("::")?;
    let seat = TableSeatRef {
        provider_id: provider_id.trim().to_owned(),
        model_id: model_id.trim().to_owned(),
    };
    if seat.provider_id.is_empty() || seat.model_id.is_empty() {
        None
    } else {
        Some(seat)
    }
}

/// Record one live tool-call delta in a streaming turn's trace.
///
/// The running delta creates the entry (and its block mark); the finished
/// delta for the same id fills in the bounded result in place.
fn upsert_tool_call(
    doc: &StreamingDoc,
    trace: &mut Vec<ToolCallDelta>,
    marks: &mut Vec<(usize, String)>,
    call: &ToolCallDelta,
) {
    let existing = trace.iter_mut().find(|row| row.id == call.id);
    match existing {
        Some(row) => {
            row.name.clone_from(&call.name);
            if !call.arguments.is_empty() {
                let arguments = call.arguments.clone();
                row.arguments = arguments;
            }
            if call.result.is_some() {
                row.result.clone_from(&call.result);
                row.failed = call.failed;
            }
        }
        None => {
            let mark = (doc.completed_len(), call.id.clone());
            marks.push(mark);
            trace.push(call.clone());
        }
    }
}

/// Parse a JSON bool carried by `AppPatch::SettingChanged`.
fn patch_bool(value_json: &str) -> Option<bool> {
    serde_json::from_str(value_json.trim()).ok()
}

/// Whether a persisted message carries one of the daemon's mid-task pause
/// notes, so cold replay can resurrect the Continue chip.
fn paused_note(content: &str) -> bool {
    content.contains("[Tool loop paused") || content.contains("[Output truncated at max tokens")
}

/// Completed turns render once; streaming turns keep a live markdown tail.
fn message_view(msg: ChatMessage) -> MessageView {
    let mut doc = StreamingDoc::default();
    doc.push(&msg.content);
    if msg.status != MessageStatus::Streaming {
        doc.finish();
    }
    // Cold replay has no live paused flag, so recover it from the persisted
    // note the daemon appends when a turn pauses mid-task (the legacy
    // cap note, the runaway-guard pause, or a spent truncation budget).
    let tool_capped = paused_note(&msg.content);
    MessageView {
        msg,
        doc,
        tool_capped,
        tool_marks: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{paused_note, AppModel};
    use mesa_proto::{AttachmentSummary, FileContent};

    #[test]
    fn paused_notes_resurrect_the_continue_chip_on_cold_replay() {
        assert!(paused_note(
            "work\n\n[Tool loop paused after 40 iterations — tap Continue]"
        ));
        assert!(paused_note(
            "work\n\n[Tool loop paused: repeated identical failing tool calls — tap Continue]"
        ));
        assert!(paused_note(
            "partial\n\n[Output truncated at max tokens — tap Continue to resume]"
        ));
        assert!(!paused_note("a finished reply"));
        assert!(!paused_note(""));
    }

    fn summary(id: &str) -> AttachmentSummary {
        AttachmentSummary {
            id: id.to_owned(),
            name: format!("{id}.png"),
            kind: "image".to_owned(),
            size_bytes: 10,
            thumbnail: String::new(),
        }
    }

    #[test]
    fn submitted_attachments_clear_immediately_and_never_resend() {
        let mut model = AppModel::default();
        model.apply_attachments(vec![summary("a"), summary("b"), summary("c")]);
        assert_eq!(model.attachments.len(), 3);
        // The composer clears exactly the submitted ids on send.
        model.clear_submitted_attachments(&["a".to_owned(), "c".to_owned()]);
        let remaining: Vec<&str> = model
            .attachments
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(remaining, vec!["b"]);
        // Unknown ids are a no-op and clearing the rest empties the strip.
        model.clear_submitted_attachments(&["missing".to_owned()]);
        assert_eq!(model.attachments.len(), 1);
        model.clear_submitted_attachments(&["b".to_owned()]);
        assert!(model.attachments.is_empty());
    }

    #[test]
    fn draft_survives_stream_finish_and_snapshot_replay() {
        use mesa_proto::{AppSnapshot, MessageStatus, StreamFinished};

        let mut model = AppModel {
            draft: "half-written follow-up".to_owned(),
            ..AppModel::default()
        };
        // A finished stream must never wipe text typed while it ran.
        model.apply_finished(
            StreamFinished {
                session_id: "s1".to_owned(),
                message_id: "m1".to_owned(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                capped: false,
                cached_input_tokens: None,
                thinking_tokens: None,
                vision_images: None,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            },
            None,
        );
        assert_eq!(model.draft, "half-written follow-up");
        // Snapshot replay (attach/reattach) preserves it too.
        model.apply_snapshot(AppSnapshot::default());
        assert_eq!(model.draft, "half-written follow-up");
        // Only the explicit clear used by submit/queue/steer empties it.
        model.clear_draft();
        assert!(model.draft.is_empty());
    }

    #[test]
    fn stream_deltas_live_outside_app_model_until_finished_merges() {
        use super::{message_view, ActiveStreamState};
        use mesa_proto::{
            ChatMessage, MessageRole, MessageStatus, StreamDelta, StreamFinished, ToolCallDelta,
        };

        // Static placeholder created by MessageCreated (empty streaming row).
        let placeholder = ChatMessage {
            id: "m1".to_owned(),
            session_id: "s1".to_owned(),
            role: MessageRole::Assistant,
            content: String::new(),
            thinking: String::new(),
            status: MessageStatus::Streaming,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: 1,
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        };
        let mut model = AppModel {
            active_session_id: Some("s1".to_owned()),
            messages: vec![message_view(placeholder.clone())],
            draft: "typed mid-stream".to_owned(),
            ..AppModel::default()
        };
        let delta = |text: &str, thinking: &str| StreamDelta {
            session_id: "s1".to_owned(),
            message_id: "m1".to_owned(),
            text_delta: text.to_owned(),
            thinking_delta: thinking.to_owned(),
            tool_call: None,
        };
        let mut stream = ActiveStreamState::default();
        stream.apply_delta(delta("Hel", "t"), Some(&model.messages[0]));
        stream.apply_delta(
            StreamDelta {
                tool_call: Some(ToolCallDelta {
                    id: "c1".to_owned(),
                    name: "list_dir".to_owned(),
                    arguments: "{}".to_owned(),
                    result: None,
                    failed: false,
                }),
                ..delta("lo", "h")
            },
            None,
        );
        // Deltas never touched the static model.
        assert!(model.messages[0].msg.content.is_empty());
        assert!(model.messages[0].msg.tool_trace.is_empty());
        let entry = stream.by_id.get("m1").expect("stream entry");
        assert_eq!(entry.content, "Hello");
        assert_eq!(entry.thinking, "th");
        assert_eq!(entry.tool_trace.len(), 1);
        assert_eq!(entry.tool_trace[0].name, "list_dir");
        assert!(!entry.tool_marks.is_empty());
        // Finished folds the entry into the static view and removes it.
        let finished = StreamFinished {
            session_id: "s1".to_owned(),
            message_id: "m1".to_owned(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: Some(10),
            output_tokens: Some(5),
            capped: false,
            cached_input_tokens: None,
            thinking_tokens: None,
            vision_images: None,
            usage_cost_micro_usd: 42,
            usage_billing: "metered".to_owned(),
        };
        let entry = stream.take("m1");
        assert!(!stream.contains("m1"));
        model.apply_finished(finished, entry.as_ref());
        let view = &model.messages[0];
        assert_eq!(view.msg.content, "Hello");
        assert_eq!(view.msg.thinking, "th");
        assert_eq!(view.msg.tool_trace.len(), 1);
        assert_eq!(view.msg.status, MessageStatus::Complete);
        assert_eq!(view.msg.usage_cost_micro_usd, 42);
        assert_eq!(model.draft, "typed mid-stream");
        // A reattach-seeded view keeps its flushed prefix on later deltas.
        let mut replayed = placeholder.clone();
        replayed.content = "prefix ".to_owned();
        let seeded_view = message_view(replayed);
        let mut stream2 = ActiveStreamState::default();
        stream2.apply_delta(delta("rest", ""), Some(&seeded_view));
        assert_eq!(stream2.by_id["m1"].content, "prefix rest");
    }

    #[test]
    fn app_patch_settings_provider_and_sessions_apply() {
        use mesa_proto::{
            AppPatch, ProviderConfig, ProviderInfo, SectionedRunSummary, SessionSummary,
            SkillSummary, ThinkingLevel,
        };

        let mut model = AppModel::default();
        model.apply_patch(AppPatch::SettingChanged {
            key: "auto_commit_global".to_owned(),
            value_json: "true".to_owned(),
        });
        assert!(model.auto_commit_global);
        model.apply_patch(AppPatch::SettingChanged {
            key: "has_git_pat".to_owned(),
            value_json: "false".to_owned(),
        });
        assert!(!model.has_git_pat);
        // Unknown keys are tolerated for forward compatibility.
        model.apply_patch(AppPatch::SettingChanged {
            key: "from_the_future".to_owned(),
            value_json: "{}".to_owned(),
        });

        let session = SessionSummary {
            id: "s1".to_owned(),
            title: "One".to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-test".to_owned(),
            thinking_level: ThinkingLevel::Low,
            created_at_ms: 1,
            updated_at_ms: 2,
            project_id: None,
        };
        model.apply_patch(AppPatch::ActiveSession {
            active_session_id: Some("s1".to_owned()),
            session: Some(session.clone()),
            messages: Vec::new(),
            has_more: false,
            sectioned_runs: vec![SectionedRunSummary {
                id: "run-1".to_owned(),
                session_id: "s1".to_owned(),
                ..SectionedRunSummary::default()
            }],
        });
        assert_eq!(model.active_session_id.as_deref(), Some("s1"));
        assert_eq!(model.sessions.len(), 1);
        // A session switch replaces the inline Orchestrator runs too.
        assert_eq!(model.sectioned_runs.len(), 1);
        assert_eq!(model.sectioned_runs[0].session_id, "s1");
        let mut renamed = session.clone();
        renamed.title = "Renamed".to_owned();
        model.apply_patch(AppPatch::SessionUpdated(renamed));
        assert_eq!(model.sessions[0].title, "Renamed");
        model.apply_patch(AppPatch::SessionRemoved {
            session_id: "s1".to_owned(),
        });
        assert!(model.sessions.is_empty());
        assert!(model.active_session_id.is_none());

        model.apply_patch(AppPatch::ProviderUpdated(ProviderInfo {
            config: ProviderConfig {
                provider_id: "anthropic".to_owned(),
                display_name: "Anthropic".to_owned(),
                base_url: String::new(),
                enabled: true,
                default_model: "claude-test".to_owned(),
                custom_models: Vec::new(),
            },
            catalog_models: Vec::new(),
            has_api_key: true,
        }));
        assert!(model
            .providers
            .iter()
            .any(|row| row.config.provider_id == "anthropic" && row.has_api_key));

        model.apply_patch(AppPatch::SkillUpdated(SkillSummary {
            slug: "kept".to_owned(),
            name: "Kept".to_owned(),
            description: String::new(),
            category: "General".to_owned(),
            source_url: String::new(),
            enabled: true,
            has_scripts: false,
            has_references: false,
        }));
        assert_eq!(model.skills.len(), 1);
        model.apply_patch(AppPatch::SkillRemoved {
            slug: "kept".to_owned(),
        });
        assert!(model.skills.is_empty());
    }

    #[test]
    fn voice_final_appends_without_clearing_and_partial_only_ghosts() {
        let mut model = AppModel {
            draft: "hello ".to_owned(),
            voice_listening: true,
            ..AppModel::default()
        };
        // A partial feeds the ghost line only; the draft stays untouched.
        model.apply_voice_transcript(true, "wor".to_owned(), String::new());
        assert_eq!(model.voice_partial, "wor");
        assert_eq!(model.draft, "hello ");
        assert!(model.voice_listening);
        // The final appends with exactly one space and stops listening.
        model.apply_voice_transcript(false, "world".to_owned(), String::new());
        assert_eq!(model.draft, "hello world");
        assert!(!model.voice_listening);
        assert!(model.voice_partial.is_empty());
        // Kurdish text appends verbatim; errors never touch the draft.
        model.apply_voice_transcript(false, "سڵاو".to_owned(), String::new());
        assert_eq!(model.draft, "hello world سڵاو");
        model.apply_voice_transcript(false, String::new(), "denied".to_owned());
        assert_eq!(model.draft, "hello world سڵاو");
        assert!(!model.voice_listening);
    }

    /// One API provider (default + catalog + custom models) and one ready
    /// harness with a discovered XHigh slug, mirroring a phone snapshot.
    fn role_test_model() -> AppModel {
        use mesa_proto::{
            HarnessId, HarnessInfo, HarnessModelEntry, HarnessState, ProviderConfig, ProviderInfo,
        };

        let mut model = AppModel {
            providers: vec![ProviderInfo {
                config: ProviderConfig {
                    provider_id: "openai".to_owned(),
                    display_name: "OpenRouter".to_owned(),
                    base_url: "https://openrouter.ai/api/v1".to_owned(),
                    enabled: true,
                    default_model: "openai/gpt-5".to_owned(),
                    custom_models: vec!["acme/tuned-1".to_owned()],
                },
                catalog_models: vec!["anthropic/claude-sonnet-4".to_owned()],
                has_api_key: true,
            }],
            ..AppModel::default()
        };
        model.harnesses.insert(
            HarnessId::Agy,
            HarnessInfo {
                id: HarnessId::Agy,
                state: HarnessState::Ready,
                installed: true,
                discovered_models: vec![HarnessModelEntry {
                    slug: "gemini-4-neon-xhigh".to_owned(),
                    display_name: "Gemini 4 Neon (XHigh)".to_owned(),
                }],
                ..HarnessInfo::default()
            },
        );
        model.selection.provider_id = "cli-agy".to_owned();
        model.selection.model_id = "default".to_owned();
        model
    }

    #[test]
    fn role_options_offer_default_plus_provider_and_harness_models() {
        let options = role_test_model().role_model_options();
        // Default is first and names the row the runtime falls back to.
        assert_eq!(
            options.first().map(|row| row.1.as_str()),
            Some("Default (active chat model)")
        );
        assert_eq!(options[0].0, "");
        // Every header-picker model is routable, encoded with its provider.
        for value in [
            "openai::openai/gpt-5",
            "openai::anthropic/claude-sonnet-4",
            "openai::acme/tuned-1",
            "cli-agy::gemini-4-neon-xhigh",
        ] {
            assert!(
                options.iter().any(|(candidate, _)| candidate == value),
                "missing role option {value}"
            );
        }
        // Harness rows keep the friendly grouped label, thinking level and all.
        let (_, label) = options
            .iter()
            .find(|(value, _)| value == "cli-agy::gemini-4-neon-xhigh")
            .expect("harness role option");
        assert!(label.contains("XHigh"), "{label}");
    }

    #[test]
    fn resolve_role_value_binds_bare_slugs_like_the_runtime() {
        let model = role_test_model();
        assert_eq!(model.resolve_role_value(""), "");
        assert_eq!(model.resolve_role_value("  "), "");
        // Encoded values pass through untouched.
        assert_eq!(
            model.resolve_role_value("openai::acme/tuned-1"),
            "openai::acme/tuned-1"
        );
        // Bare slugs bind to the active chat provider (cli-agy) first.
        assert_eq!(
            model.resolve_role_value("gemini-4-neon-xhigh"),
            "cli-agy::gemini-4-neon-xhigh"
        );
        // ...and otherwise to the provider offering that model.
        assert_eq!(
            model.resolve_role_value("acme/tuned-1"),
            "openai::acme/tuned-1"
        );
        // Unknown slugs survive verbatim so the picker can show them.
        assert_eq!(model.resolve_role_value("retired-model"), "retired-model");
    }

    fn file_content(rel: &str, content: &str, mtime_ns: u64) -> FileContent {
        FileContent {
            project_id: "p1".to_owned(),
            rel: rel.to_owned(),
            content: content.to_owned(),
            size_bytes: content.len() as u64,
            mtime_ns,
            content_sha256: "hash".to_owned(),
            binary: false,
        }
    }

    #[test]
    fn file_content_save_and_stale_reemit_edit_semantics() {
        let mut model = AppModel::default();
        model.apply_file_content(file_content("a.rs", "one\n", 10));
        assert_eq!(model.files_draft, "one\n");
        assert!(!model.files_editing);

        // Editing the draft, then our own saved copy landing exits edit mode.
        model.files_editing = true;
        model.files_draft = "two\n".to_owned();
        model.apply_file_content(file_content("a.rs", "two\n", 20));
        assert!(!model.files_editing);
        assert_eq!(model.files_file.as_ref().expect("file").mtime_ns, 20);

        // Editing again: a differing re-emit (stale guard) keeps the draft
        // and edit mode, but refreshes the viewed file/mtime.
        model.files_editing = true;
        model.files_draft = "mine\n".to_owned();
        model.apply_file_content(file_content("a.rs", "theirs\n", 30));
        assert!(model.files_editing);
        assert_eq!(model.files_draft, "mine\n");
        assert_eq!(model.files_file.as_ref().expect("file").content, "theirs\n");

        // A different file always replaces the draft.
        model.apply_file_content(file_content("b.rs", "other\n", 40));
        assert!(!model.files_editing);
        assert_eq!(model.files_draft, "other\n");
    }

    #[test]
    fn preview_console_is_bounded_to_500_lines() {
        let mut model = AppModel::default();
        let lines: Vec<String> = (0..520).map(|n| format!("line {n}")).collect();
        model.apply_preview_console(lines);
        assert_eq!(model.preview_console.len(), 500);
        assert_eq!(
            model.preview_console.first().map(String::as_str),
            Some("line 20")
        );
        model.apply_preview_console(vec!["line 520".to_owned()]);
        assert_eq!(model.preview_console.len(), 500);
        assert_eq!(
            model.preview_console.last().map(String::as_str),
            Some("line 520")
        );
    }

    #[test]
    fn usage_footer_and_formatting() {
        use mesa_proto::{ChatMessage, MessageRole, MessageStatus};
        fn msg() -> ChatMessage {
            ChatMessage {
                id: "m1".to_owned(),
                session_id: "s1".to_owned(),
                role: MessageRole::Assistant,
                content: "hi".to_owned(),
                thinking: String::new(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: Some(1200),
                output_tokens: Some(340),
                created_at_ms: 1,
                attachment_names: Vec::new(),
                tool_trace: Vec::new(),
                cached_input_tokens: 800,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 4200,
                usage_billing: "metered".to_owned(),
            }
        }
        assert_eq!(super::format_usd(4200), "$0.0042");
        assert_eq!(super::compact_tokens(999), "999");
        assert_eq!(super::compact_tokens(1200), "1.2k");
        assert_eq!(super::compact_tokens(3_400_000), "3.4M");
        assert_eq!(
            super::usage_footer_text(&msg()).as_deref(),
            Some("1.2k in · 800 cached · 340 out · $0.0042")
        );
        let mut sub = msg();
        sub.usage_billing = "subscription".to_owned();
        sub.usage_cost_micro_usd = 0;
        assert_eq!(
            super::usage_footer_text(&sub).as_deref(),
            Some("1.2k in · 800 cached · 340 out · $0.00 (Subscription)")
        );
        let mut bare = msg();
        bare.input_tokens = None;
        bare.output_tokens = None;
        bare.usage_billing = String::new();
        assert_eq!(super::usage_footer_text(&bare), None);
        let mut free = msg();
        free.input_tokens = None;
        free.output_tokens = None;
        free.usage_billing = "free".to_owned();
        assert_eq!(
            super::usage_footer_text(&free).as_deref(),
            Some("$0.00 (Free)")
        );
    }

    #[test]
    fn pilot_selftest_applier_stores_report_and_clears_running() {
        use mesa_proto::{PilotSelfTestReport, PilotSelfTestStep};

        let mut model = AppModel {
            pilot_selftest_running: true,
            ..AppModel::default()
        };
        let report = PilotSelfTestReport {
            passed: false,
            fgs_active: true,
            steps: vec![PilotSelfTestStep {
                name: "bg_screenshot".to_owned(),
                ok: false,
                ms: 42,
                detail: "mesa-pilot command_timeout after 42ms: boom".to_owned(),
            }],
        };
        model.apply_pilot_selftest(report.clone());
        assert!(!model.pilot_selftest_running);
        assert_eq!(model.pilot_selftest, Some(report));
    }

    #[test]
    fn stream_finish_marks_inactive_session_unread_and_active_skips() {
        let mut model = AppModel::default();
        model.mark_stream_finished("s2", Some("s1"));
        assert!(model.is_unread_session("s2"));
        model.mark_stream_finished("s1", Some("s1"));
        assert!(!model.is_unread_session("s1"));
        model.mark_stream_finished("s3", None);
        assert!(model.is_unread_session("s3"));
    }

    #[test]
    fn unread_clears_on_open_and_prunes_missing_sessions() {
        let mut model = AppModel::default();
        model.mark_stream_finished("s2", Some("s1"));
        model.clear_unread_session("s2");
        assert!(!model.is_unread_session("s2"));
        model.mark_stream_finished("gone", Some("s1"));
        model.prune_unread_sessions();
        assert!(!model.is_unread_session("gone"));
    }

    #[test]
    fn running_session_ids_dedupe_and_sort_stream_sessions() {
        let mut stream = super::ActiveStreamState::default();
        for (message_id, session_id) in [("m1", "s2"), ("m2", "s1"), ("m3", "s2")] {
            stream.by_id.insert(
                message_id.to_owned(),
                super::StreamingMessage::new(session_id.to_owned()),
            );
        }
        assert_eq!(
            super::ActiveStreamState::running_session_ids(&stream),
            vec!["s1".to_owned(), "s2".to_owned()]
        );
        assert_eq!(
            AppModel::running_session_ids(&stream),
            vec!["s1".to_owned(), "s2".to_owned()]
        );
    }

    #[test]
    fn device_selftest_appliers_upsert_steps_and_store_report() {
        use mesa_proto::{DeviceSelfTestReport, DeviceSelfTestStatus, DeviceSelfTestStep};

        let mut model = AppModel::default();
        let running = DeviceSelfTestStep {
            step: "keystore".to_owned(),
            status: DeviceSelfTestStatus::Running,
            ms: 0,
            detail: String::new(),
        };
        model.apply_device_selftest_step(running);
        assert!(model.device_selftest_running);
        assert_eq!(model.device_selftest_steps.len(), 1);
        model.apply_device_selftest_step(DeviceSelfTestStep {
            step: "keystore".to_owned(),
            status: DeviceSelfTestStatus::Pass,
            ms: 42,
            detail: "sentinel ok".to_owned(),
        });
        assert_eq!(model.device_selftest_steps.len(), 1);
        assert_eq!(
            model.device_selftest_steps[0].status,
            DeviceSelfTestStatus::Pass
        );
        model.apply_device_selftest_report(DeviceSelfTestReport {
            markdown: "# Mesa Full Device Self-Test\n".to_owned(),
        });
        assert!(!model.device_selftest_running);
        assert_eq!(
            model.device_selftest_markdown.as_deref(),
            Some("# Mesa Full Device Self-Test\n")
        );
    }
}
