//! UI-side conversation model rebuilt from daemon snapshots and live deltas.
//!
//! This crate never opens SQLite itself: `mesa-runtime` owns the store and sends
//! authoritative snapshots plus deltas over the control lane. Every method here
//! is synchronous and cheap enough to run inside the 30 Hz coalescing loop.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use mesa_proto::{
    format_harness_model_label, group_harness_models, AppPatch, AppSnapshot, AppearanceMode,
    Assets, AttachmentSummary, BackupFile, CatalogSkill, ChatMessage, CiStatus, ClientBody,
    DevToolInfo, DraftCode, DraftLive, FileContent, FilesListing, GitHubDeviceFlow, GitHubRepo,
    GitResult, GroupedHarnessModel, HarnessId, HarnessInfo, HarnessLog, KlingStatus, LivePage,
    LocalLlmStatus, McpServerConfig, McpTestResult, MessagePage, MessageStatus, MessageUsage,
    NoDraft, Notice, OwnTasks, PermissionDecision, PermissionPrompt, PilotSelfTestReport,
    PilotStatus, PlanLimit, Programs, ProjectSummary, ProviderInfo, QueuedItemSummary,
    QuotaSettings, ResourceStatus, RestoreReport, RootfsProgress, SearchHit, SectionedRunSummary,
    SectionedSettings, SessionSummary, ShizukuStatus, SkillDetail, SkillSummary, StorageReport,
    StreamDelta, StreamFinished, TableRunStatus, TableRunSummary, TableSeatDelta, TableSeatRef,
    TableStart, TableSynthesis, TestApp, ThinkingLevel, ThinkingStep, ToolCallDelta,
    TurnCheckpointSummary, TurnDiff, UpdateStatus, UsageBucket, UsageSummary, WebAccountStatus,
};

use crate::bridge;
use crate::chat::StreamingDoc;

pub mod assistant;
mod chat;
mod composer;
mod files;
mod integrations;
mod orchestrator;
mod permissions;
mod pilot;
mod selection;
mod table;
mod usage;
pub use files::FilesGoing;
pub use table::{seat_value, table_status_settled};
pub use usage::{compact_tokens, usage_bucket_line, usage_footer_text};

#[cfg(test)]
mod tests;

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
    /// Completed-block count at which each tool call first appeared, keyed by
    /// call id. Older saved messages carry no places: their pills render after
    /// the settled text instead of between blocks.
    pub tool_marks: Vec<(usize, String)>,
}

/// One item's text opened in the isolated Select text sheet: a snapshot
/// taken when the sheet opened, so it never changes under the selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectTextTarget {
    /// What is shown (`message`, `report`, ...), for the accessible label.
    pub label: String,
    /// Source text of that one item.
    pub text: String,
    /// Why the sheet opened when it did not come from a direct tap
    /// (a clipboard failure), else `None`.
    pub note: Option<String>,
}

/// A picture as base64. `data` is empty when its file is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargePicture {
    pub id: String,
    pub mime: String,
    pub data: String,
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
    pub thinking_steps: Vec<ThinkingStep>,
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
            thinking_steps: Vec::new(),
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
            thinking_steps: view.msg.thinking_steps.clone(),
            status: MessageStatus::Streaming,
            doc: view.doc.clone(),
            tool_marks: view.tool_marks.clone(),
        }
    }

    fn push_delta(&mut self, delta: &StreamDelta) {
        self.doc.push(&delta.text_delta);
        self.content.push_str(&delta.text_delta);
        self.thinking.push_str(&delta.thinking_delta);
        if !delta.thinking_delta.is_empty() {
            let at = self.tool_trace.len();
            if let Some(last) = self
                .thinking_steps
                .last_mut()
                .filter(|step| step.before_tool == at)
            {
                last.text.push_str(&delta.thinking_delta);
            } else {
                self.thinking_steps.push(ThinkingStep {
                    before_tool: at,
                    text: delta.thinking_delta.clone(),
                });
            }
        }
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

/// How far Draft UI is. The drawing itself is only in the page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DraftNow {
    #[default]
    Closed,
    Reading,
    Nothing(NoDraft),
    Shown {
        /// Lines of the code that were not understood.
        unclear: Vec<String>,
    },
}

/// Every in-flight assistant turn, keyed by message id. Lives in its own
/// Dioxus signal (see `ui/shell/app.rs`); deltas write only here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveStreamState {
    pub by_id: HashMap<String, StreamingMessage>,
    /// Live streamed text per table seat/Chair, keyed run⇢seat⇢round.
    /// `TableRunUpdated` rows carry only settled seat content, so the live
    /// cards render this until the seat persists its final answer. It lives
    /// here (not on `AppModel`) so per-token deltas never re-render the app.
    pub table_live: HashMap<String, String>,
    /// How many milliseconds the first word of an answer took, for those of this run.
    pub first_words: HashMap<String, u32>,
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

    /// Whether the answer has begun and nobody has noted when.
    pub fn is_first_word(&self, message_id: &str) -> bool {
        let begun = self.by_id.get(message_id);
        begun.is_some_and(|entry| !entry.content.trim().is_empty())
            && !self.first_words.contains_key(message_id)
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
        self.table_live.clear();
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
    #[allow(dead_code)]
    Table,
}

impl ComposerMode {
    /// Every active run mode in segmented-menu order: Single · Orchestrator (V3).
    pub const ALL: [ComposerMode; 2] = [Self::Single, Self::Orchestrator];

    /// Segment caption in the model picker's run-mode control.
    pub fn segment(self) -> &'static str {
        match self {
            Self::Single => "Single",
            Self::Orchestrator => "Orchestrator",
            Self::Table => "Table",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AppModel {
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub messages: Vec<Rc<MessageView>>,
    pub has_more: bool,
    pub providers: Vec<ProviderInfo>,
    pub daemon_sha: String,
    pub selection: ModelSelection,
    pub thinking: ThinkingLevel,
    /// Latest transient non-secret notice (models, rootfs, git).
    pub notice: Option<Notice>,
    /// Item whose text is open in the isolated Select text sheet.
    pub select_text: Option<SelectTextTarget>,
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
    /// Non-secret status and consumer quota of the built-in Kling WebView.
    pub kling: KlingStatus,
    /// Non-secret statuses for built-in Reddit, X and YouTube WebViews, keyed by site.
    pub web_accounts: HashMap<String, WebAccountStatus>,
    /// Assistant (Skydive) status, settings, transcript and pending confirm.
    pub assistant: assistant::AssistantUiState,
    /// Whether a `mesa-pilot` MCP tool call is running right now.
    pub pilot_active: bool,
    /// Optional floating pilot-progress pill overlay toggle.
    pub pilot_overlay: bool,
    /// Latest zero-token background pilot self-test report, if one ran.
    pub pilot_selftest: Option<PilotSelfTestReport>,
    /// Whether a background pilot self-test is currently running.
    pub pilot_selftest_running: bool,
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
    /// Local GGUF worker status mirrored from the snapshot and
    /// live `LocalLlmStatus` frames.
    pub local_llm: LocalLlmStatus,
    /// What is free, and what Mesa has in memory. Only fresh while a page asks for it.
    pub resources: ResourceStatus,
    pub storage: StorageReport,
    /// Checkpoint summaries of the current session, keyed by message id.
    pub checkpoints: Vec<TurnCheckpointSummary>,
    /// Last loaded unified diff for the diff sheet.
    pub turn_diff: Option<TurnDiff>,
    /// Visible composer queue for the active session.
    pub queue: Vec<QueuedItemSummary>,
    /// Staged attachment chip strip.
    pub attachments: Vec<AttachmentSummary>,
    /// Long-press photo pop-up: `None` closed, `Some(items)` open (empty
    /// while the host is still reading the gallery).
    pub recent_media: Option<Vec<mesa_proto::RecentMediaItem>>,
    /// The files that went with messages, by the id of the message.
    pub sent_files: HashMap<String, Rc<Vec<AttachmentSummary>>>,
    /// The last picture that was asked for in its full size.
    pub picture: Option<LargePicture>,
    /// Unsent composer text. Kept on the model (not in the Composer
    /// component) so a stream finish, a snapshot replay or a view switch
    /// can never wipe it; only an explicit send clears it — see
    /// [`AppModel::clear_draft`]. Local UI state only, never serialised.
    pub draft: String,
    /// Non-secret GitHub Actions watcher state.
    pub ci: CiStatus,
    /// Recent orchestrator runs.
    pub sectioned_runs: Vec<SectionedRunSummary>,
    /// Recent Table Mode runs for the current session.
    pub table_runs: Vec<TableRunSummary>,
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
    pub files_listing: Option<Rc<FilesListing>>,
    /// The pictures, 3D models and sounds of the open project.
    pub assets: Rc<Assets>,
    /// Whether the Files tab shows those, and not the folders.
    pub assets_open: bool,
    /// Project-relative directory the Files tab is browsing (`""` = root).
    pub files_rel: String,
    /// Whether dotfiles and `.gitignore`d entries are shown.
    pub files_show_hidden: bool,
    /// Names in the open folder that the user has selected.
    pub files_picked: Vec<String>,
    /// The sheet that asks where the selected files go.
    pub files_going: Option<FilesGoing>,
    /// What the daemon does with the selected files right now, such as "Copying".
    pub files_busy: Option<&'static str>,
    /// File open in the code viewer, if any.
    pub files_file: Option<FileContent>,
    /// Quick Edit draft; kept separate from `files_file.content` so a stale
    /// re-emit never clobbers an in-progress edit.
    pub files_draft: String,
    /// Whether the code viewer is in Quick Edit mode.
    pub files_editing: bool,
    /// Voice-to-prompt engine selection (`speech` default, `whisper`).
    pub voice_engine: String,
    /// True when `whisper-cli` and its model were detected in the guest.
    pub voice_whisper_available: bool,
    /// True while the daemon is installing `whisper-cli` and its model.
    pub voice_whisper_installing: bool,
    /// Selected local Whisper model id (`tiny` | `base` | `small`).
    pub voice_whisper_model: String,
    /// Whisper model ids and custom filenames detected on disk in the guest.
    pub voice_whisper_installed_models: Vec<String>,
    /// True when TinyASR has Silero VAD and at least one `.tzf` model installed.
    pub voice_tinyasr_available: bool,
    /// True while the daemon is downloading or unpacking a TinyASR model.
    pub voice_tinyasr_installing: bool,
    /// Live progress note during a TinyASR model download or unpack.
    pub voice_tinyasr_note: String,
    /// Selected TinyASR `.tzf` model filename (e.g. `"ku.tzf"`).
    pub voice_tinyasr_model: String,
    /// Selected TinyASR language/script code (e.g. `"ku-Sorani"` or `"auto"`).
    pub voice_tinyasr_lang: String,
    /// Installed TinyASR `.tzf` model filenames and their language codes.
    pub voice_tinyasr_installed_models: Vec<(String, Vec<String>)>,
    /// Selected TTS engine (`"android"` default, `"neural"` opt-in).
    pub tts_engine: String,
    /// Selected Neural TTS voice id.
    pub tts_voice: String,
    /// True when `sherpa-onnx-offline-tts` + at least one voice is installed.
    pub tts_neural_available: bool,
    /// True while a Neural TTS voice/binary install is running.
    pub tts_neural_installing: bool,
    pub tts_download: String,
    pub tts_error: String,
    /// Installed Neural TTS voice folder names detected in the guest.
    pub tts_installed_voices: Vec<String>,
    /// Whether voice capture is currently running (mic pulses).
    pub voice_listening: bool,
    /// The user has stopped it, and the last words are on their way.
    pub voice_closing: bool,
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
    /// What Draft UI shows, and the code of it.
    pub draft_now: DraftNow,
    /// The app itself or the website in Draft UI. `None` until the daemon has looked.
    pub draft_live: Option<DraftLive>,
    /// Its pages, and the one that was opened last.
    pub live_pages: Vec<LivePage>,
    pub live_page: u32,
    pub draft_code: Vec<DraftCode>,
    /// The app of the project as a real app on this phone.
    pub test_app: TestApp,
    /// The triggers and tasks that models have made.
    pub own_tasks: OwnTasks,
    /// The Linux programs, and the Ubuntu below them.
    pub programs: Programs,
    /// The one whose sheet is open.
    pub program_open: String,
    /// The answer that Draft UI shows no more, because the user goes on with the drawing.
    pub draft_read: Option<String>,
    /// Pending jump-to-message target `(session_id, message_id)`; the chat
    /// pane scrolls (paging older messages in) until the row exists.
    pub scroll_target: Option<(String, String)>,
}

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
        // The assistant fields are read by reference before anything moves out
        // of `snapshot`, so they must be applied first.
        self.assistant.apply_snapshot(&snapshot);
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
        self.messages = message_rows(snapshot.messages);
        self.has_more = snapshot.has_more_messages;
        self.providers = snapshot.providers;
        self.daemon_sha = snapshot.daemon_sha;
        self.projects = snapshot.projects;
        self.active_project_id = snapshot.active_project_id;
        if prev_project != self.active_project_id {
            // Files/preview state is keyed to the project; never show the
            // previous project's tree or open file after a switch.
            self.files_listing = None;
            self.assets = Rc::default();
            self.assets_open = false;
            self.files_rel.clear();
            self.files_picked.clear();
            self.files_going = None;
            self.files_busy = None;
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
        self.kling = snapshot.kling;
        self.web_accounts = snapshot
            .web_accounts
            .into_iter()
            .map(|status| (status.site.clone(), status))
            .collect();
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
        self.voice_whisper_installing = false;
        self.local_llm = snapshot.local_llm;
        // Keep a still-valid local selection on an unchanged session; on a
        // switch we adopt the session row first, then validate the choice.
        self.ensure_selection();
        if !std::mem::replace(&mut self.ready, true) {
            // The app was just opened, most likely to write to this model.
            self.prepare_model(true);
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
                checkpoints,
                table_runs,
            } => {
                self.sectioned_runs = sectioned_runs;
                self.checkpoints = checkpoints;
                self.table_runs = table_runs;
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
        self.active_session_id = active_session_id;
        self.messages = message_rows(messages);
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
            self.assets = Rc::default();
            self.assets_open = false;
            self.files_rel.clear();
            self.files_picked.clear();
            self.files_going = None;
            self.files_busy = None;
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
            "voice_whisper_installing" => {
                if let Some(value) = patch_bool(value_json) {
                    self.voice_whisper_installing = value;
                }
            }
            "voice_whisper_model" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    if !value.trim().is_empty() {
                        self.voice_whisper_model = value;
                    }
                }
            }
            "voice_whisper_installed_models" => {
                if let Ok(value) = serde_json::from_str::<Vec<String>>(value_json) {
                    self.voice_whisper_installed_models = value;
                }
            }
            "voice_tinyasr_available" => {
                if let Some(value) = patch_bool(value_json) {
                    self.voice_tinyasr_available = value;
                }
            }
            "voice_tinyasr_installing" => {
                if let Some(value) = patch_bool(value_json) {
                    self.voice_tinyasr_installing = value;
                }
            }
            "voice_tinyasr_note" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    self.voice_tinyasr_note = value;
                }
            }
            "voice_tinyasr_model" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    self.voice_tinyasr_model = value;
                }
            }
            "voice_tinyasr_lang" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    self.voice_tinyasr_lang = value;
                }
            }
            "voice_tinyasr_installed_models" => {
                if let Ok(value) = serde_json::from_str::<Vec<(String, Vec<String>)>>(value_json) {
                    self.voice_tinyasr_installed_models = value;
                }
            }
            "tts_engine" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    self.tts_engine = value;
                }
            }
            "tts_voice" => {
                if let Ok(value) = serde_json::from_str::<String>(value_json) {
                    if !value.trim().is_empty() {
                        self.tts_voice = value;
                    }
                }
            }
            "tts_neural_available" => {
                if let Some(value) = patch_bool(value_json) {
                    self.tts_neural_available = value;
                }
            }
            "tts_neural_installing" => {
                if let Some(value) = patch_bool(value_json) {
                    self.tts_neural_installing = value;
                }
            }
            "tts_download" => {
                if let Ok((voice, error)) = serde_json::from_str::<(String, String)>(value_json) {
                    self.tts_download = voice;
                    self.tts_error = error;
                }
            }
            "tts_installed_voices" => {
                if let Ok(value) = serde_json::from_str::<Vec<String>>(value_json) {
                    self.tts_installed_voices = value;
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
            "assistant_settings" => {
                if let Ok(settings) =
                    serde_json::from_str::<mesa_proto::AssistantSettings>(value_json)
                {
                    self.assistant.apply_settings(settings);
                }
            }
            _ => {}
        }
    }
}

/// Micro-USD formatting lives in `mesa-proto` (shared with `mesa-core`,
/// which this crate must never depend on: its SQLite cannot build for WASM);
/// re-exported here for the usage views in this crate.
pub use mesa_proto::format_usd;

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

/// Rows for a page of messages. They are shared, never copied: the page asks for all of them
/// after each small change, and finds out at once that none of them is another one.
fn message_rows(messages: Vec<ChatMessage>) -> Vec<Rc<MessageView>> {
    messages
        .into_iter()
        .map(message_view)
        .map(Rc::new)
        .collect()
}

/// Completed turns render once; streaming turns keep a live markdown tail.
fn message_view(msg: ChatMessage) -> MessageView {
    let mut doc = StreamingDoc::default();
    let mut tool_marks = Vec::new();
    let mut shown = 0;
    // As it was live: the text before a step ends there.
    for (call, place) in msg.tool_trace.iter().zip(&msg.tool_places) {
        let text = msg.content.get(shown..*place as usize).unwrap_or_default();
        shown += text.len();
        doc.push(text);
        doc.finish();
        tool_marks.push((doc.completed_len(), call.id.clone()));
    }
    doc.push(&msg.content[shown..]);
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
        tool_marks,
    }
}
