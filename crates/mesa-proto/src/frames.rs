//! Wire-protocol message bodies shared by the WebView client and the daemon.
//!
//! These types are deliberately plain data: encoding and lane assignment live
//! in [`crate::codec`]. Every body is serde-serialisable so lane 0 can use
//! postcard without any per-type custom codec.

use serde::{Deserialize, Serialize};

use crate::conversation::{
    AppSnapshot, AppearanceMode, AssistantBackendKind, AssistantConfirmPrompt, AssistantDrawItem,
    AssistantMode, AssistantSettings, AssistantStatus, AssistantWorkflowInfo, AttachmentSummary, SentFiles,
    BackupFile, ChatMessage, CiStatus, DevToolInfo, FileContent, FilesListing, GitHubDeviceFlow,
    GitHubRepo, GitOp, GitResult, HarnessId, HarnessLog, HarnessOp, LocalLlmStatus, LocalTuning,
    McpServerConfig, McpTestResult, MessagePage, MessageUsage, Notice, PermissionDecision,
    PermissionPrompt, ProjectSummary, ProviderInfo, QueuedItemSummary, QuotaSettings,
    RecentMediaItem, ResourceStatus, RestoreReport, RootfsProgress, SearchHit, SectionSummary,
    SectionedRunSummary, SectionedSettings, SessionSummary, ShizukuStatus, SkillDetail,
    SkillSummary, StorageReport, StreamDelta, StreamFinished, TableHandoff, TableRunSummary,
    TableSeatDelta, TableStart, TableSynthesis, ThinkingLevel, TurnCheckpointSummary, TurnDiff,
    UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStage, UiDraftViewport, UiFramework,
    UpdateStatus, UsageSummary,
};

/// A frame sent from the WASM/WebView client to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientFrame {
    pub client_epoch: u64,
    pub seq: u64,
    pub body: ClientBody,
}

/// Default PTY stream id reserved for the Spike 2 shell session.
pub const SHELL_STREAM_ID: u32 = 2;

/// Commands and credit ACKs accepted by the daemon.
///
/// append-only: postcard encodes variant index, so new variants go last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum ClientBody {
    AckCredits(AckCredits),
    StartChatFlood {
        tokens_per_sec: u32,
        max_tokens: u32,
    },
    StartPtyFlood {
        stream_id: u32,
    },
    StopFlood,
    TriggerSyntheticCrash,
    RequestSnapshot,
    SpawnShell {
        stream_id: u32,
        cols: u16,
        rows: u16,
        no_seccomp: bool,
    },
    PtyInput {
        stream_id: u32,
        data: Vec<u8>,
    },
    PtyResize {
        stream_id: u32,
        cols: u16,
        rows: u16,
    },
    KillShell {
        stream_id: u32,
    },
    HostAction(HostAction),
    /// List every persisted session for the navigation drawer.
    ListSessions,
    /// Create a session; the daemon answers with an `AppSnapshot`.
    CreateSession {
        title: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
    },
    /// Make a session active; an empty `session_id` clears the active chat.
    SelectSession {
        session_id: String,
    },
    /// Delete a session and cascade-delete its messages.
    DeleteSession {
        session_id: String,
    },
    /// Rename a session from the drawer.
    RenameSession {
        session_id: String,
        title: String,
    },
    /// Send a user turn; an empty `session_id` auto-creates a session.
    SendUserMessage {
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
    },
    /// Cancel an in-flight generation, keeping the partial text/thinking.
    CancelGeneration {
        session_id: String,
    },
    /// Persist non-secret provider metadata; never carries an API key.
    SaveProviderConfig {
        provider_id: String,
        base_url: String,
        default_model: String,
        custom_models: Vec<String>,
        enabled: bool,
    },
    /// Store or clear a provider key (empty `api_key` clears it).
    /// secret: never log or echo — keep this value out of SQLite and the UI.
    SetProviderApiKey {
        provider_id: String,
        api_key: String,
    },
    /// Page older messages before a known id for replay.
    LoadOlderMessages {
        session_id: String,
        before_message_id: String,
    },
    /// Change the provider/model/thinking of an existing session immediately.
    /// Sent by the header model picker so the UI selection and the session row
    /// can never diverge; `SendUserMessage` also carries the authoritative pair.
    SetSessionModel {
        session_id: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
    },
    /// Fetch a fresh model list from the provider's `/models` endpoint.
    RefreshProviderModels {
        provider_id: String,
    },
    /// List projects in the navigation drawer.
    ListProjects,
    /// Create an empty project folder in the app workspace.
    CreateProject {
        name: String,
    },
    /// Select a project; an empty `project_id` selects General.
    SelectProject {
        project_id: String,
    },
    /// Delete a project row, optionally removing its workspace files.
    DeleteProject {
        project_id: String,
        delete_files: bool,
    },
    /// Download and verify the Ubuntu ARM64 rootfs (resumable).
    InstallUbuntuRootfs {
        force: bool,
    },
    /// Install git/curl/ripgrep/node in the live Ubuntu shell.
    BootstrapToolchain,
    /// Store, replace or clear the GitHub PAT in the AndroidKeyStore vault.
    SetGitPat {
        pat: String,
    },
    /// Run one git operation against a project's workspace folder.
    GitCommand {
        project_id: String,
        op: GitOp,
    },
    /// Check GitHub Releases for a newer APK (non-blocking).
    CheckForUpdate,
    /// Download and SHA-256 verify the latest APK into app-private cache.
    DownloadUpdate,
    /// Hand the verified APK to the host PackageInstaller flow.
    InstallUpdate,
    /// Manage one hosted CLI harness inside PRoot.
    HarnessCommand {
        harness: HarnessId,
        op: HarnessOp,
    },
    /// Select the Dark/Light/System palette; persisted in SQLite and mirrored
    /// onto the host's system bar icons.
    SetAppearance {
        mode: AppearanceMode,
    },
    /// Re-run the Shizuku `rish` probe and republish the bridge status.
    CheckShizuku,
    /// Abort every in-flight `mesa-pilot` host command immediately.
    StopPilot,
    /// Create or update one MCP server row. Secret entries carry only their
    /// vault slot; a raw value never travels on a save.
    SaveMcpServer {
        server: McpServerConfig,
    },
    /// Enable or disable one registered MCP server.
    ToggleMcpServer {
        id: String,
        enabled: bool,
    },
    /// Delete one non-builtin MCP server.
    DeleteMcpServer {
        id: String,
    },
    /// Store or clear one `mcp_secret:` vault slot.
    /// secret: never log or echo — keep this value out of SQLite and the UI.
    SetMcpSecret {
        slot: String,
        value: String,
    },
    /// Open a live connection and report the server's tool count.
    TestMcpServer {
        id: String,
    },
    /// Install one curated Discover-catalog skill by slug.
    InstallCatalogSkill {
        slug: String,
    },
    /// Create a custom skill from an inline editor.
    CreateCustomSkill {
        slug: String,
        name: String,
        description: String,
        category: String,
        body: String,
    },
    /// Import a skill from a GitHub repo/tree URL or a raw `SKILL.md` URL.
    ImportSkillFromUrl {
        url: String,
    },
    /// Enable or disable one installed skill.
    ToggleSkill {
        slug: String,
        enabled: bool,
    },
    /// Re-fetch a URL-backed skill from its recorded source.
    UpdateSkill {
        slug: String,
    },
    /// Uninstall one skill and remove both harness sync copies.
    UninstallSkill {
        slug: String,
    },
    /// Inspect the full `SKILL.md` and optional folders of one skill.
    InspectSkill {
        slug: String,
    },
    /// Refresh the cached guest developer-tool status.
    RefreshDevTools,
    /// Install or update one guest developer tool (serialized on the actor).
    InstallDevTool {
        id: String,
    },
    /// Write a consistent `.tar.gz` backup into app-private storage.
    ExportBackup,
    /// List locally stored backup archives.
    ListBackups,
    /// Restore a local archive after manifest and SQLite validation.
    RestoreBackup {
        path: String,
    },
    /// Ask the host SAF to save a copy of the newest local backup.
    SaveBackupCopy {
        path: String,
    },
    /// Ask the host SAF to pick an archive and copy it into app storage.
    PickBackupFile,
    /// Set the global auto-commit-after-turn default.
    SetAutoCommitGlobal {
        enabled: bool,
    },
    /// Per-project override: `None` inherits the global setting.
    SetProjectAutoCommit {
        project_id: String,
        mode: Option<bool>,
    },
    /// Load the bounded unified diff for one completed turn.
    LoadTurnDiff {
        message_id: String,
    },
    /// Restore a turn's exact pre-edit working tree.
    RevertTurnCheckpoint {
        message_id: String,
    },
    /// Queue a turn while the current one is streaming.
    QueueUserMessage {
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
        attachment_ids: Vec<String>,
    },
    /// Edit the text of one queued turn.
    EditQueuedMessage {
        session_id: String,
        queue_id: String,
        text: String,
    },
    /// Move one queued turn up or down by one slot.
    ReorderQueuedMessage {
        session_id: String,
        queue_id: String,
        up: bool,
    },
    /// Cancel one queued turn.
    CancelQueuedMessage {
        session_id: String,
        queue_id: String,
    },
    /// Interrupt the active turn and immediately send this steering instruction.
    SteerGeneration {
        session_id: String,
        text: String,
        queue_id: Option<String>,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
        attachment_ids: Vec<String>,
    },
    /// Ask the host SAF to pick an image or video.
    PickMedia,
    /// Ask the host SAF to pick any document.
    PickFile,
    /// Remove one staged attachment chip.
    RemoveAttachment {
        id: String,
    },
    /// Capture a live Shizuku screenshot and stage it as an attachment.
    CaptureScreenAttachment,
    /// Ask the host for the newest photos and videos (long-press on +).
    ListRecentMedia,
    /// Stage one item from [`DaemonBody::RecentMedia`] by its content URI.
    AttachRecentMedia {
        uri: String,
    },
    /// Send one turn with staged attachments, queueing it when a turn is active.
    SendTurn {
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
        attachment_ids: Vec<String>,
    },
    /// Start or stop periodic GitHub Actions polling.
    WatchCi {
        enabled: bool,
        repository: String,
    },
    /// Poll once immediately without changing the watch setting.
    CheckCi,
    /// Ask the host to post a notification; content is non-secret.
    SendNotification {
        title: String,
        body: String,
    },
    /// Clear all Mesa-hosted notifications.
    ClearNotifications,
    /// Open the host's Shizuku installation flow when it is not running.
    AutoInstallShizuku,
    /// Start a parallel sectioned turn across the selected harness.
    /// `section_count` caps how many sections the plan may contain; how
    /// many of them run at once is the persisted sectioned concurrency.
    StartSectionedTurn {
        session_id: String,
        prompt: String,
        provider_id: String,
        model_id: String,
        section_count: u32,
    },
    /// Cancel every section of one sectioned turn.
    CancelSectionedRun {
        run_id: String,
    },
    /// Provision `files/shizuku/` in Rust: download/extract the official DEX,
    /// write the Mesa-bound `rish`, chmod 700/400 and probe `uid=2000`.
    ProvisionShizuku,
    /// Ask the host SAF to pick a `rish_shizuku.dex` to import.
    ImportShizukuDex,
    /// One-tap scratch workspace under a unique `/workspace/<slug>` directory.
    CreateQuickProject,
    /// Scaffold a named project from a starter template.
    CreateProjectTemplate {
        name: String,
        template: String,
    },
    /// Ask the host SAF to pick a `.zip` archive to import as a project.
    ImportProjectZip,
    /// Clone a public HTTPS repository into a new project (full history).
    CloneProjectUrl {
        url: String,
    },
    /// Fetch repos visible to the stored GitHub token (`/user/repos`).
    ListGitHubRepos,
    /// Start the GitHub OAuth device flow (token stays in the daemon vault).
    StartGitHubDeviceFlow,
    /// Clone one browsed GitHub repository with the stored token.
    CloneGitHubRepo {
        full_name: String,
        clone_url: String,
        default_branch: String,
    },
    /// Persist Orchestrator Mode controls (also fired by the composer pill).
    SetSectionedSettings {
        settings: SectionedSettings,
    },
    /// Approve a paused plan and spawn its sections.
    ApproveSectionedRun {
        run_id: String,
    },
    /// Rename one section of a plan awaiting approval.
    EditSectionPlan {
        run_id: String,
        section_id: String,
        title: String,
    },
    /// Drop one section of a plan awaiting approval.
    DropSectionPlan {
        run_id: String,
        section_id: String,
    },
    /// Resolve a merge-conflict section: `retry` re-merges, `drop` discards it.
    ResolveSectionConflict {
        run_id: String,
        section_id: String,
        strategy: String,
    },
    /// Ask the host shell to open an allowlisted HTTPS page (device flow).
    OpenUrl {
        url: String,
    },
    /// Start a Table Mode roundtable: blind parallel seats, optional
    /// cross-critique, then Chair synthesis. `start.seats` holds 2..=5.
    StartTableTurn {
        session_id: String,
        start: TableStart,
    },
    /// Cancel every live seat (and the Chair) of one table run.
    CancelTableRun {
        run_id: String,
    },
    /// Hand a finished synthesis off to Chat or Orchestrator Mode.
    TableHandoff(TableHandoff),
    /// Continue a paused turn with a synthetic "Continue." user turn.
    ///
    /// Offered whenever a turn stopped mid-task — the tool-loop runaway
    /// guard paused it, its output was truncated at `max_tokens`/`length`
    /// past the auto-continue budget, it was stopped by the user, or it
    /// ended on a recoverable error — so the exact turn resumes in one tap
    /// without re-prompting. Tool iterations themselves are unlimited.
    ContinueTurn {
        session_id: String,
    },
    /// Toggle the optional floating pilot-progress pill overlay
    /// (Settings → Shizuku/Pilot). Persisted by the daemon and replayed
    /// as [`AppSnapshot::pilot_overlay`]; the draw permission itself is a
    /// host concern handled by the thin Android shim.
    SetPilotOverlay {
        enabled: bool,
    },
    /// Persist Quota Saver controls; the daemon clamps and replays them as
    /// [`AppSnapshot::quota_settings`]. Non-secret by construction.
    SetQuotaSettings {
        settings: QuotaSettings,
    },
    /// List one project directory for the Files tab (`rel` is project-relative,
    /// `""` for the root); answered with [`DaemonBody::FilesListing`].
    ListDir {
        project_id: String,
        rel: String,
        show_hidden: bool,
    },
    /// Read one project file for the code viewer; answered with
    /// [`DaemonBody::FileContent`] (binary/too-large files flagged, not sent).
    ReadFile {
        project_id: String,
        rel: String,
    },
    /// Quick Edit save; the daemon rejects the write when the on-disk file
    /// changed since it was opened. The guard compares
    /// `expected_content_sha256` (from [`DaemonBody::FileContent`], when
    /// non-empty) AND the `(expected_mtime_ns, expected_size_bytes)` fallback,
    /// so an external edit landing in the same coarse filesystem timestamp
    /// tick as the open is still refused.
    WriteFile {
        project_id: String,
        rel: String,
        content: String,
        expected_mtime_ns: u64,
        #[serde(default)]
        expected_content_sha256: String,
        #[serde(default)]
        expected_size_bytes: u64,
    },
    /// Ask the daemon for the listening loopback ports (`/proc/net/tcp`);
    /// answered with [`DaemonBody::LocalPorts`].
    ListLocalPorts,
    /// Open the local preview WebView for a validated loopback `url`.
    OpenPreview {
        url: String,
        desktop: bool,
    },
    /// Start voice-to-prompt listening; `lang` is a BCP-47 tag or `None`
    /// for the device default. Answered by streamed
    /// [`DaemonBody::VoiceTranscript`] frames.
    StartVoice {
        lang: Option<String>,
    },
    /// Stop voice-to-prompt listening/recording.
    StopVoice,
    /// Persist the voice engine selection (`phone`, `speech` or `whisper`); the
    /// daemon normalizes it and replays it as
    /// [`AppSnapshot::voice_engine`].
    SetVoiceEngine {
        engine: String,
    },
    /// Install the `llama-server` binary in the Ubuntu guest (apt first,
    /// pinned download fallback). Nothing is bundled into the APK.
    LocalLlmInstall,
    /// Start (or restart) `llama-server` with `model` (an installed `.gguf`
    /// file name), context `ctx` and `threads`; persisted as non-secret
    /// metadata and answered with [`DaemonBody::LocalLlmStatus`].
    LocalLlmStart {
        model: String,
        ctx: u32,
        threads: u32,
    },
    /// Stop the managed `llama-server` process group.
    LocalLlmStop,
    /// Ask the host SAF to pick a `.gguf` file to import (existing
    /// `pick_file` flow with the `gguf` purpose tag).
    LocalLlmImport,
    /// Download a GGUF model from a validated Hugging Face `resolve` URL
    /// with resumable progress frames.
    LocalLlmDownload {
        url: String,
    },
    /// Delete one installed model file by name.
    LocalLlmDelete {
        name: String,
    },
    /// Re-scan the guest install/models and republish the status.
    LocalLlmRefresh,
    /// Full-text search across every session's messages; answered with
    /// [`DaemonBody::SearchResults`] (FTS5 when available, `LIKE` otherwise).
    SearchSessions {
        q: String,
    },
    /// Clone the conversation up to `message_id` into a new branch session
    /// (`"<title> (fork)"`); the daemon selects the fork and snapshots.
    ForkSession {
        message_id: String,
    },
    /// Export one session as Markdown: the daemon writes
    /// `<cache>/exports/<slug>.md`, hands it to the `export_file` host
    /// action and answers with [`DaemonBody::SessionExported`].
    ExportSession {
        session_id: String,
    },
    /// Ask for a fresh Usage & Quota summary (today / 7-day / total, USD).
    RequestUsageSummary,
    /// Toggle the per-turn token/cost footer (persisted in `app_meta`).
    SetUsageFooter {
        enabled: bool,
    },
    /// Run the zero-token background pilot self-test (warm the persistent
    /// shell, launch Settings so Mesa backgrounds, capture a background
    /// screenshot, then return); answered with
    /// [`DaemonBody::PilotSelfTest`]. No LLM is involved.
    TestBackgroundPilot,
    /// Run the one-tap Full Device Self-Test in Diagnostics (Keystore,
    /// PRoot, frame pacing, background pilot, files/preview, backup dry
    /// run); answered with live [`DaemonBody::DeviceSelfTestStep`] frames
    /// and a final [`DaemonBody::DeviceSelfTestReport`]. Zero LLM tokens.
    RunDeviceSelfTest,
    /// Raw WebView-side timings answering a `FramePacingProbe::Report`
    /// during the self-test frame flood (microseconds per sample).
    FramePacingJsSamples(FramePacingJsSamples),
    /// Answer one pending permission prompt (`AllowOnce` /
    /// `AllowForSession` / `Deny`); `answers` carries `AskUserQuestion`
    /// question-text → chosen-label pairs.
    RespondPermission {
        request_id: String,
        decision: PermissionDecision,
        reason: Option<String>,
        answers: Vec<(String, String)>,
    },
    /// Drop every "Allow for session" rule remembered for one session.
    ClearSessionPermissions {
        session_id: String,
    },
    /// Detect the UI framework of a project without starting a draft.
    DetectUiDraft {
        project_id: String,
    },
    /// Start or resume Draft UI mode for a project.
    StartUiDraft {
        project_id: String,
        framework: UiFramework,
    },
    /// Stop the active Draft UI processes without discarding files.
    StopUiDraft {
        project_id: String,
    },
    /// Install the on-device toolchain for a Draft UI framework inside PRoot.
    SetupUiDraftToolchain {
        project_id: String,
        framework: UiFramework,
        accept_sdk_licenses: bool,
    },
    /// Open the shared Draft UI preview page via `PreviewActivity`.
    OpenUiDraftPreview {
        project_id: String,
        engine: UiDraftEngine,
        viewport: UiDraftViewport,
    },
    /// Switch the active Draft UI engine (Live / Translator / Real render).
    SetUiDraftEngine {
        project_id: String,
        engine: UiDraftEngine,
    },
    /// Trigger an explicit rebuild of the active Draft UI engine.
    RebuildUiDraft {
        project_id: String,
    },
    /// Revert the active draft workspace to an earlier revision.
    RevertUiDraft {
        project_id: String,
        rev: u32,
    },
    /// Apply draft changes back to the user's real project and commit.
    ApplyUiDraft {
        project_id: String,
        message: String,
    },
    /// Discard the draft folder and clear draft state for a project.
    DiscardUiDraft {
        project_id: String,
    },
    /// Start the assistant (Skydive) in a mode with an optional first prompt.
    StartAssistant {
        mode: AssistantMode,
        backend: AssistantBackendKind,
        prompt: String,
    },
    /// Stop the assistant and cancel anything in flight.
    StopAssistant,
    /// Feed typed text to the assistant as if it had been spoken.
    AssistantSendText {
        text: String,
    },
    /// Toggle push-to-talk: start recording, or stop and transcribe.
    AssistantToggleMic,
    /// Answer a pending risky-action confirmation.
    AssistantConfirmReply {
        confirm_id: String,
        approved: bool,
    },
    /// Replace the persisted assistant settings.
    SetAssistantSettings(AssistantSettings),
    /// Record that the user accepted the disclosure naming `providers`.
    AcceptAssistantDisclosure {
        providers: Vec<String>,
    },
    /// Build `whisper-cli` and download `ggml-base.bin` inside the Ubuntu
    /// guest for the optional local Whisper voice engine.
    InstallWhisper,
    /// Select the active local Whisper model id (`tiny` | `base` | `small`).
    SetWhisperModel {
        model: String,
    },
    /// Build `whisper-cli` (if missing) and download the chosen Whisper model
    /// inside the Ubuntu guest.
    InstallWhisperModel {
        model: String,
    },
    /// Persist how on-phone models run. Applies from the next load.
    SetLocalTuning(LocalTuning),
    /// Download a custom GGML Whisper model from an HTTPS URL (e.g. Hugging Face).
    InstallWhisperCustomUrl {
        url: String,
    },
    /// Delete one installed local Whisper model file inside the guest.
    DeleteWhisperModel {
        model: String,
    },
    /// Select TTS engine (`"android"` or `"neural"`).
    SetTtsEngine {
        engine: String,
    },
    /// Select active Neural TTS voice id.
    SetTtsVoice {
        voice: String,
    },
    /// Install `sherpa-onnx` (if missing) and download a curated Neural TTS voice.
    InstallTtsVoice {
        voice: String,
    },
    /// Download and unpack a custom Piper/Kokoro voice archive URL.
    InstallTtsCustomUrl {
        url: String,
    },
    /// Delete one installed Neural TTS voice folder.
    DeleteTtsVoice {
        voice: String,
    },
    /// Speak a short preview sentence using the selected Neural TTS voice.
    PreviewTtsVoice {
        voice: String,
    },
    /// Request the persisted list of user-saved Assistant workflows.
    ListAssistantWorkflows,
    /// Explicitly save the last completed Assistant run as a named workflow.
    SaveLastAssistantWorkflow {
        name: String,
    },
    /// Rename a saved Assistant workflow's display name/trigger.
    RenameAssistantWorkflow {
        id: String,
        name: String,
    },
    /// Delete a saved Assistant workflow.
    DeleteAssistantWorkflow {
        id: String,
    },
    /// Clear all self-learned Assistant action memory edges.
    /// Open Android's list of accessibility services.
    OpenAccessibilitySettings,
    /// The assistant sheet was opened or closed. The floating button makes room.
    AssistantSheetOpen(bool),
    /// Move the app from the assistant's own display to the real screen.
    TakeOverAssistant,
    ClearAssistantActionMemory,
    /// Measure the selected on-phone model on every processor, or stop doing so.
    TestLocalSpeed {
        cancel: bool,
    },
    /// Manage the built-in, pinned local English recognizer.
    AssistantSpeechPack {
        npu: bool,
        remove: bool,
    },
    /// Delete the older NPU speech model, once the newer one is there.
    RemoveOlderSpeech,
    /// Teach Mesa the voice of its owner with a few sentences, or stop doing so.
    TeachVoice {
        cancel: bool,
    },
    /// Run or cancel an offline speech benchmark with the assistant stopped.
    TestAssistantNpu {
        cancel: bool,
    },
    /// The user is about to use this on-phone model. Load it now instead of making the
    /// first message wait for it.
    PrepareModel {
        model_id: String,
        /// Mesa was only opened. Other apps should not be closed for that.
        maybe: bool,
    },
    /// Ask what is free and in memory, after taking out what is not in use if `free`.
    Resources {
        free: bool,
    },
    /// Count what Mesa stores, after deleting what installs left behind if `clean`.
    Storage {
        clean: bool,
    },
    /// Run Ubuntu's programs with the faster layer (vroot), or with PRoot. Mesa tries
    /// it first. Persisted; the answer comes as the setting [`FastUbuntu::KEY`].
    SetFastUbuntu {
        enabled: bool,
    },
    /// Open Android's page where the user chooses the phone's digital assistant.
    ChooseDefaultAssistant,
    /// Keep a live block as an `.html` file: in the project, or where the user chooses.
    SaveLive {
        title: String,
        code: String,
    },
    /// The user is writing to a model of this service. Its connection can be made now.
    Typing {
        provider_id: String,
    },
    /// The chat is open: show the files that went with its messages.
    ShowFiles {
        session_id: String,
    },
    /// Show one picture large. It is attached, or was sent in this chat.
    OpenPicture {
        session_id: String,
        id: String,
    },
    /// Copy one picture together with `words`, or save it to the phone's photos.
    TakePicture {
        session_id: String,
        id: String,
        words: String,
        save: bool,
    },
}

/// Host-side actions that require the Kotlin shell rather than the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostAction {
    RequestBatteryExemption,
}

/// Credit returned for a PTY stream after the client consumed `bytes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckCredits {
    pub stream_id: u32,
    pub bytes: u32,
}

/// A frame sent from the daemon to the WASM/WebView client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonFrame {
    pub client_epoch: u64,
    pub seq: u64,
    pub body: DaemonBody,
}

/// Snapshot, streaming and telemetry payloads emitted by the daemon.
///
/// append-only: postcard encodes variant index, so new variants go last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum DaemonBody {
    StateSnapshot(StateSnapshot),
    ChatDeltaBatch(ChatDeltaBatch),
    PtyChunk(PtyChunk),
    StatsTick(StatsTick),
    ProcHealth(ProcHealth),
    ShellSpawned(ShellSpawned),
    /// Full authoritative state on attach or renderer reattach.
    AppSnapshot(AppSnapshot),
    /// A user or assistant message row was persisted.
    MessageCreated(ChatMessage),
    /// A coalesced text/thinking delta for an in-flight assistant turn.
    StreamDelta(StreamDelta),
    /// Final lifecycle event for an assistant turn.
    StreamFinished(StreamFinished),
    /// Older messages paged in for replay.
    MessagePage(MessagePage),
    /// Transient, non-secret feedback for an async operation.
    Notice(Notice),
    /// Resumable rootfs download / extraction progress.
    RootfsProgress(RootfsProgress),
    /// Non-secret output of a guest git operation.
    GitResult(GitResult),
    /// Live APK self-updater state, including download progress.
    UpdateStatus(UpdateStatus),
    /// Sanitised progress line from a hosted CLI harness.
    HarnessLog(HarnessLog),
    /// Live Shizuku bridge status plus whether pilot automation is running.
    PilotStatus(PilotStatus),
    /// Result of one live MCP connection/tool-count probe.
    McpTestResult(McpTestResult),
    /// Full inspected contents of one installed skill.
    SkillDetail(SkillDetail),
    /// Live guest developer-tool status.
    DevToolsUpdated(Vec<DevToolInfo>),
    /// Locally stored backup archives.
    BackupList(Vec<BackupFile>),
    /// A backup export completed and produced `BackupFile`.
    BackupExported(BackupFile),
    /// A restore finished with this non-secret report.
    BackupRestored(RestoreReport),
    /// One turn's checkpoint row changed (commit or revert).
    TurnCheckpointUpdated(TurnCheckpointSummary),
    /// Bounded unified diff payload for one turn.
    TurnDiff(TurnDiff),
    /// The visible composer queue for one session changed.
    QueueUpdated {
        session_id: String,
        items: Vec<QueuedItemSummary>,
    },
    /// The staged attachment chip list changed.
    AttachmentsUpdated {
        items: Vec<AttachmentSummary>,
    },
    /// Newest photos and videos for the long-press pop-up; `denied` when the
    /// user refused media access (the UI then opens the system picker).
    RecentMedia {
        items: Vec<RecentMediaItem>,
        denied: bool,
    },
    /// GitHub Actions watcher state after a poll.
    CiStatus(CiStatus),
    /// One sectioned turn changed state.
    SectionedRunUpdated(SectionedRunSummary),
    /// One section inside a sectioned turn changed state.
    SectionUpdated {
        run_id: String,
        section: SectionSummary,
    },
    /// GitHub repository browse result (public and private when tokenized).
    GitHubRepos {
        username: String,
        repos: Vec<GitHubRepo>,
        error: String,
    },
    /// GitHub device-flow prompt for the connect modal.
    GitHubDeviceFlow(GitHubDeviceFlow),
    /// One Table Mode run changed state (seats, status or synthesis).
    TableRunUpdated(TableRunSummary),
    /// Live streaming chunk for one seat (or the Chair) of a table run.
    TableSeatDelta(TableSeatDelta),
    /// Terminal Chair synthesis for a table run.
    TableSynthesis(TableSynthesis),
    /// One project directory listing for the Files tab.
    FilesListing(FilesListing),
    /// One project file's viewer content (empty when binary/too large).
    FileContent(FileContent),
    /// Listening loopback ports detected host-side for the preview sheet.
    LocalPorts(Vec<u16>),
    /// Preview WebView console lines, streamed from the host shim in order.
    PreviewConsole {
        lines: Vec<String>,
    },
    /// Voice-to-prompt relay: interim (`partial`) or final transcript text,
    /// or a non-empty `error` while listening stopped. The UI appends a
    /// final `text` to the composer draft without clearing existing text.
    VoiceTranscript {
        partial: bool,
        text: String,
        error: String,
    },
    /// Local GGUF runtime status (install/run/models/progress) after any
    /// local-LLM operation or tick-driven change.
    LocalLlmStatus(LocalLlmStatus),
    /// Full-text search answer for the drawer search bar.
    SearchResults {
        query: String,
        hits: Vec<SearchHit>,
        /// False when FTS5 was unavailable and `LIKE` search answered.
        fts_available: bool,
    },
    /// Per-turn token/cost accounting for a just-finalized assistant turn.
    MessageUsage(MessageUsage),
    /// Settings → Usage & Quota rollup (tokens, cache %, USD by group).
    UsageSummary(UsageSummary),
    /// Markdown export finished: the file handed to the host `export_file`
    /// action (`path`) and the same text for clipboard copy (`markdown`).
    SessionExported {
        session_id: String,
        path: String,
        markdown: String,
    },
    /// Zero-token background pilot self-test report (per-step timeline).
    PilotSelfTest(PilotSelfTestReport),
    /// One small authoritative change (session switch, toggle, provider or
    /// skill edit) without a full `AppSnapshot` replay.
    AppPatch(AppPatch),
    /// One live step of the Full Device Self-Test (reported when the step
    /// starts with [`DeviceSelfTestStatus::Running`], then again with its
    /// final verdict). Append-only: new variants go last so postcard
    /// indexes of older variants hold.
    DeviceSelfTestStep(DeviceSelfTestStep),
    /// Final Full Device Self-Test report as copyable Markdown (timings,
    /// pass/fail/skip counts and device info). Sent once per run, after
    /// the last step frame.
    DeviceSelfTestReport(DeviceSelfTestReport),
    /// Phase marker around the self-test frame flood: `Begin` arms the
    /// WebView perf capture, `Report` asks the UI to send its samples back
    /// as [`ClientBody::FramePacingJsSamples`].
    FramePacingProbe(FramePacingPhase),
    /// Updated Draft UI state for one project.
    UiDraftState(UiDraftInfo),
    /// Live progress update during Draft UI setup, build, or capture.
    UiDraftProgress {
        project_id: String,
        stage: UiDraftStage,
        pct: u8,
        line: String,
    },
    /// Revision history list for a project's Draft UI.
    UiDraftRevisions {
        project_id: String,
        revisions: Vec<UiDraftRevision>,
    },
    /// Current assistant state.
    AssistantStatus(AssistantStatus),
    /// One assistant transcript entry; `final_turn` marks end of utterance.
    AssistantTranscript {
        role: String,
        text: String,
        final_turn: bool,
    },
    /// A risky action waiting for the user's decision.
    AssistantConfirmRequest(AssistantConfirmPrompt),
    /// Annotations to paint over the screen (empty vector clears).
    AssistantDraw(Vec<AssistantDrawItem>),
    /// A small JPEG (base64) of the assistant's own display. Empty: it is gone.
    AssistantPreview(String),
    /// Saved procedural workflows (replayed on open and after save/rename/delete).
    AssistantWorkflows(Vec<AssistantWorkflowInfo>),
    /// True when the active Assistant session has a distillable run trace ready
    /// for an explicit "Remember this workflow" save.
    AssistantWorkflowSaveable(bool),
    /// Companion to AssistantStatus, including on reattach. Keep this last to
    /// preserve existing postcard discriminants and the snapshot layout.
    AssistantControls {
        voice_on: bool,
        input_enabled: bool,
        confirm_id: Option<String>,
    },
    AssistantSpeech {
        installed: bool,
        accelerated: bool,
        /// The NPU has the model that hands over words sooner.
        newest: bool,
        /// The one before it is still on the phone.
        older: bool,
        busy: bool,
        note: String,
    },
    AssistantSpeechTest {
        testing: bool,
        paused: bool,
        report: String,
    },
    /// Whether Mesa knows its owner's voice, and the sentence to read aloud now.
    AssistantVoice {
        known: bool,
        /// 0 while nothing is being taught. The first sentence is 1.
        lesson: u8,
        lessons: u8,
        sentence: String,
        note: String,
    },
    ResourceStatus(ResourceStatus),
    StorageReport(StorageReport),
    /// Another app shared something with Mesa. A new chat is open, and `text` belongs in its
    /// text box. Files come as attachments.
    Shared {
        text: String,
    },
    /// The files that went with messages, to show them there.
    SentFiles {
        messages: Vec<SentFiles>,
    },
    /// The large picture that was asked for, as base64. `data` is empty when its file is gone.
    Picture {
        id: String,
        mime: String,
        data: String,
    },
}

/// A targeted delta to the UI's `AppModel`, replacing a full `AppSnapshot`
/// for the hottest small mutations (model picker, session switch/rename,
/// settings toggles, provider and skill edits). Variants carry exactly the
/// rows the daemon changed — fetched with single-row SQLite getters — so
/// the UI never re-renders settled Markdown HTML for a one-field tweak.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppPatch {
    /// The active session changed (select/create/fork/delete). Carries the
    /// adopted session row (when one is active) plus its replay page, which
    /// is all the UI needs to land in the conversation, including the
    /// session's Orchestrator runs (rendered inline in the chat).
    ActiveSession {
        active_session_id: Option<String>,
        session: Option<SessionSummary>,
        messages: Vec<ChatMessage>,
        has_more: bool,
        #[serde(default)]
        sectioned_runs: Vec<SectionedRunSummary>,
        /// Turn checkpoints of the session (diff/revert bars), oldest first.
        #[serde(default)]
        checkpoints: Vec<TurnCheckpointSummary>,
        /// Recent Table Mode runs of the session.
        #[serde(default)]
        table_runs: Vec<TableRunSummary>,
    },
    /// The active project switched (General when `None`). `sessions` holds
    /// only the newly active project's rows; the UI merges them over the
    /// rows it already holds for other projects. The active session and
    /// its messages do not change on a project switch (mirrors the old
    /// snapshot behaviour), so they are deliberately not carried.
    ProjectSwitched {
        project: Option<ProjectSummary>,
        active_project_id: Option<String>,
        sessions: Vec<SessionSummary>,
    },
    /// Both fields are non-secret; `value_json` is the JSON encoding of the
    /// new setting value (bool/number/string/object per `key`).
    SettingChanged { key: String, value_json: String },
    /// One provider's non-secret info changed (config, key status or the
    /// refreshed model catalog). Never carries an API key value.
    ProviderUpdated(ProviderInfo),
    /// One session row changed (rename or model/thinking selection).
    SessionUpdated(SessionSummary),
    /// One session row was deleted.
    SessionRemoved { session_id: String },
    /// One project row changed (for example its auto-commit override).
    ProjectUpdated(ProjectSummary),
    /// One installed skill's metadata changed (install/update/toggle).
    SkillUpdated(SkillSummary),
    /// One installed skill was uninstalled.
    SkillRemoved { slug: String },
    /// A hosted CLI harness needs interactive approval for one tool call.
    PermissionRequest(PermissionPrompt),
    /// A pending permission prompt was resolved or cancelled; dismiss it.
    PermissionResolved { request_id: String },
}

/// Live `mesa-pilot`/Shizuku status pushed whenever it changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotStatus {
    pub shizuku: ShizukuStatus,
    /// True while at least one MCP tool call is executing on the host.
    pub active: bool,
}

/// Report of the zero-token background `mesa-pilot` self-test: an overall
/// pass/fail, whether the foreground service was active when the test ran,
/// and the per-step timeline (each step's wall-clock milliseconds and a
/// detail line — the rendered pilot error text on failure).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotSelfTestReport {
    /// True only when every step passed.
    #[serde(default)]
    pub passed: bool,
    /// Whether the host foreground service was active at test start.
    #[serde(default)]
    pub fgs_active: bool,
    /// Ordered steps: `warm_up`, `fgs`, `launch_settings`,
    /// `bg_screenshot`, `resumed_activity`, `return_to_mesa`.
    #[serde(default)]
    pub steps: Vec<PilotSelfTestStep>,
}

/// One timed step of a [`PilotSelfTestReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotSelfTestStep {
    /// Stable step name (see [`PilotSelfTestReport::steps`]).
    #[serde(default)]
    pub name: String,
    /// Whether the step succeeded.
    #[serde(default)]
    pub ok: bool,
    /// Wall-clock milliseconds the step took.
    #[serde(default)]
    pub ms: u64,
    /// Detail text: the verified value on success, or the real failure
    /// (rendered pilot phase + stderr tail) on error.
    #[serde(default)]
    pub detail: String,
}

/// Lifecycle status of one Full Device Self-Test step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceSelfTestStatus {
    /// The step is currently executing (live progress frame).
    #[default]
    Running,
    /// The step ran and met its expectation.
    Pass,
    /// The step ran and missed its expectation (see the step detail).
    Fail,
    /// The step could not run here (prerequisite missing, e.g. Shizuku
    /// not connected); this is not a failure of the device.
    Skip,
}

impl DeviceSelfTestStatus {
    /// Short label for reports (`running`/`pass`/`fail`/`skip`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skip => "skip",
        }
    }
}

/// One live step of the Full Device Self-Test.
///
/// Sent twice per step: once as [`DeviceSelfTestStatus::Running`] when the
/// step starts and once with the final verdict. `detail` is non-secret by
/// construction — verdicts, counts, timings and failure classes only, never
/// key/token values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSelfTestStep {
    /// Stable step name (for example `keystore`, `proot_killpg`,
    /// `frame_pacing`, `pilot_screenshot`, `backup_dry_run`).
    #[serde(default)]
    pub step: String,
    /// Current lifecycle status of the step.
    #[serde(default)]
    pub status: DeviceSelfTestStatus,
    /// Wall-clock milliseconds the step took (0 while running).
    #[serde(default)]
    pub ms: u64,
    /// Detail line: measured values on pass, the real reason on
    /// fail/skip. Never carries a secret value.
    #[serde(default)]
    pub detail: String,
}

/// Final Full Device Self-Test report: the copyable Markdown summary
/// (device info, per-step timings/verdicts and pass/fail/skip counts)
/// produced once the run finishes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSelfTestReport {
    /// Markdown report text (`# Mesa Full Device Self-Test …`).
    #[serde(default)]
    pub markdown: String,
}

/// Phase marker the daemon sends around the self-test frame flood.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FramePacingPhase {
    /// Arm the WebView perf capture before the flood starts.
    Begin,
    /// Collect the capture and report the samples back to the daemon.
    Report,
}

/// Raw WebView-side timings (microseconds) captured between
/// [`FramePacingPhase::Begin`] and [`FramePacingPhase::Report`]:
/// per-message `onmessage` handler time, per-rAF Rust commit time, and
/// rAF intervals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramePacingJsSamples {
    /// `onmessage` handler durations, in microseconds.
    pub handler_us: Vec<u32>,
    /// rAF-batched Rust commit durations, in microseconds.
    pub commit_us: Vec<u32>,
    /// `requestAnimationFrame` intervals, in microseconds.
    pub raf_us: Vec<u32>,
}

/// Control event emitted whenever a new PTY shell session starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellSpawned {
    pub stream_id: u32,
    pub generation: u64,
    pub pid: u32,
}

/// Authoritative state used on attach and after a renderer crash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub runs: Vec<RunSnapshot>,
}

/// One run's persisted text and lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSnapshot {
    pub run_id: u64,
    pub status: RunStatus,
    pub text: String,
}

/// Lifecycle state of a run; `Running` is converted to `Interrupted` on boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RunStatus {
    Running,
    Completed,
    Interrupted,
    Failed,
}

/// A coalesced batch of chat tokens, keyed by `first_token` for gap detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatDeltaBatch {
    pub run_id: u64,
    pub first_token: u64,
    pub token_count: u32,
    pub text: String,
    pub sent_at_ms: u64,
}

/// Raw terminal bytes for a bounded PTY stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyChunk {
    pub stream_id: u32,
    pub data: Vec<u8>,
}

/// Live Spike 1 telemetry counters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsTick {
    pub chat_tokens_per_sec: u32,
    pub pty_bytes_per_sec: u64,
    pub pty_queue_depth: u32,
    pub pty_in_flight: u32,
    pub pty_window: u32,
    pub pty_pause_count: u64,
    pub outbound_queue_depth: u32,
    pub dropped_stale: u64,
    pub dropped_inbound: u64,
    pub crash_requests: u32,
}

/// Compact PPK/PTY health snapshot emitted on the control lane.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcHealth {
    /// Daemon pid, used as the root of the descendant tree.
    pub daemon_pid: u32,
    /// Monotonic generation of the active shell session, or 0 when idle.
    pub shell_generation: u64,
    /// Pid of the PRoot-traced shell leader, or 0 when idle.
    pub shell_pid: u32,
    /// Process group id used for the shell's `killpg` teardown.
    pub shell_pgid: u32,
    /// Whether the shell leader is still alive.
    pub shell_alive: bool,
    /// Whether the shell has produced its first prompt.
    pub shell_ready: bool,
    /// Number of currently active PTY shell sessions.
    pub active_sessions: u32,
    /// Live descendants of the daemon in the latest `/proc` scan.
    pub descendant_count: u32,
    /// High-water mark of `descendant_count` for this session.
    pub peak_descendants: u32,
    /// Descendants identified as PRoot tracer processes.
    pub tracer_count: u32,
    /// Descendants identified as guest tracees inside PRoot.
    pub tracee_count: u32,
    /// Descendants observed in the `Z` (zombie) state.
    pub zombie_count: u32,
    /// Reaped children killed by `SIGKILL` outside our teardown.
    pub unexpected_sigkills: u32,
    /// Background CPU usage in tenths of a percent (per-mille).
    pub bg_cpu_permille: u32,
    /// Host page size reported by the `/proc` scanner, in bytes.
    pub host_page_size: u32,
    /// Whether `PROOT_NO_SECCOMP` is enabled for new shells.
    pub no_seccomp: bool,
    /// Whether the WebView is currently in the foreground.
    pub ui_foreground: bool,
    /// Whether the `specialUse` foreground service is running.
    pub fgs_active: bool,
    /// Whether battery optimizations are disabled for this package.
    pub battery_exempt: bool,
    /// Human-readable description of the last shell exit.
    pub last_shell_exit: String,
    /// Human-readable description of the last process-group teardown.
    pub last_teardown: String,
    /// Last OS-level exit reason reported by Android.
    pub last_os_exit_reason: String,
    /// Shell setup progress or error reported by the host (rootfs/launcher).
    pub shell_setup: String,
}
