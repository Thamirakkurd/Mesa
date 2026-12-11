//! Phase 1 app commands: session CRUD, provider settings and snapshot replay.
//!
//! Every mutation is queued on the dedicated writer thread. Because the actor
//! sends a `LoadApp` request after each mutation on the same channel, the
//! resulting `AppSnapshot` always reflects the committed state.

use mesa_core::{new_id, now_ms, AppData, MessagePageData, ProviderConfig};
use mesa_proto::{
    is_chat_provider, is_known_provider, AppSnapshot, AppearanceMode, ChatMessage, ClientBody,
    DaemonBody, MessagePage, MessageStatus, Notice, ProviderInfo, QuotaSettings, SessionSummary,
    ThinkingLevel,
};
use tokio::sync::oneshot;

use super::{LiveGen, Session};
use crate::config::{DAEMON_SHA, MAX_TITLE_CHARS};
use crate::conv_writer::ConvCmd;
use crate::provider::catalog_models;
use crate::writer::WriterCmd;

/// Upper bound on user-entered custom model ids in one provider config.
const MAX_CUSTOM_MODELS: usize = 64;

impl Session {
    /// Replay authoritative Phase 1 state, including non-secret key status.
    pub(super) async fn send_app_snapshot(&self) {
        let data = self.load_app_data().await.unwrap_or_default();
        let mut messages = data.messages;
        for message in &mut messages {
            if let Some(gen) = self.gens.get(&message.id) {
                overlay_live_gen(message, gen);
            }
        }
        let mut providers: Vec<ProviderInfo> = data
            .providers
            .into_iter()
            .map(|config| self.provider_info(config))
            .collect();
        // The local GGUF provider has no secret row: synthesize its entry
        // from the scanned guest models so pickers offer it exactly when a
        // model is installed (replacing any stale synthesized duplicate).
        let local_llm = self.local_llm_status(100, "");
        providers.retain(|info| info.config.provider_id != mesa_proto::LOCAL_GGUF_PROVIDER_ID);
        providers.push(self.local_provider_info(&local_llm));
        let pilot = self.shared.pilot();
        let (skills, skill_catalog) = self.skill_snapshot(&data.skills);
        let active_session = data.active_session_id.clone();
        let snapshot = AppSnapshot {
            sessions: data.sessions,
            active_session_id: active_session.clone(),
            messages,
            has_more_messages: data.has_more_messages,
            providers,
            health: self.build_health(),
            daemon_sha: DAEMON_SHA.to_owned(),
            projects: data.projects,
            active_project_id: data.active_project_id,
            rootfs: self.rootfs.clone(),
            has_git_pat: self.shared.has_provider_key("git_pat"),
            update: self.update.clone(),
            harnesses: self.harnesses.to_vec(),
            appearance: self.appearance,
            shizuku: pilot.status(),
            pilot_active: pilot.is_active(),
            is_dev_flavor: self.shared.is_dev_flavor(),
            mcp_servers: self.mark_mcp_secrets(data.mcp_servers),
            skills,
            skill_catalog,
            dev_tools: self.dev_tools.clone(),
            auto_commit_global: data.auto_commit_global,
            checkpoints: data.checkpoints,
            sectioned_runs: data.sectioned_runs,
            table_runs: data.table_runs,
            sectioned_settings: self.sectioned_settings.clone(),
            github_username: self.github_username.clone(),
            github_device_flow_available: !crate::github::GITHUB_CLIENT_ID.trim().is_empty(),
            tool_loop_cap: self.tool_loop_cap as u32,
            pilot_overlay: self.pilot_overlay,
            usage_footer: self.usage_footer,
            quota_settings: self.quota_settings.clone(),
            voice_engine: self.voice_engine.clone(),
            local_llm,
            voice_whisper_available: self.voice_whisper_available,
        };
        self.emit(DaemonBody::AppSnapshot(snapshot)).await;
        // A freshly attached WebView starts with empty composer state: replay
        // the authoritative queue and chip strip alongside the snapshot.
        if let Some(session_id) = active_session.as_deref() {
            self.emit_queue(session_id).await;
        }
        self.emit_attachments().await;
    }

    /// Dispatch a Phase 1 control body; Spike 1/2 bodies are handled elsewhere.
    pub(super) async fn on_app_command(&mut self, body: ClientBody) {
        // Phase 4 groups first; `Err(body)` hands the command back untouched.
        let body = match self.try_phase4_command(body).await {
            Ok(()) => return,
            Err(body) => body,
        };
        match body {
            ClientBody::ListSessions | ClientBody::ListProjects => {
                self.send_app_snapshot().await;
            }
            command @ (ClientBody::SaveProviderConfig { .. }
            | ClientBody::SetProviderApiKey { .. }
            | ClientBody::RefreshProviderModels { .. }) => {
                self.on_provider_config_command(command).await;
            }
            ClientBody::HarnessCommand { harness, op } => {
                self.harness_command(harness, op).await;
            }
            ClientBody::SetAppearance { mode } => self.set_appearance(mode).await,
            command @ (ClientBody::CheckShizuku
            | ClientBody::StopPilot
            | ClientBody::TestBackgroundPilot
            | ClientBody::SetPilotOverlay { .. }) => {
                self.on_pilot_command(command).await;
                self.emit_pilot_status().await;
            }
            command @ (ClientBody::SaveMcpServer { .. }
            | ClientBody::ToggleMcpServer { .. }
            | ClientBody::DeleteMcpServer { .. }
            | ClientBody::SetMcpSecret { .. }
            | ClientBody::TestMcpServer { .. }) => self.on_mcp_command(command).await,
            command @ (ClientBody::InstallCatalogSkill { .. }
            | ClientBody::CreateCustomSkill { .. }
            | ClientBody::ImportSkillFromUrl { .. }
            | ClientBody::ToggleSkill { .. }
            | ClientBody::UpdateSkill { .. }
            | ClientBody::UninstallSkill { .. }
            | ClientBody::InspectSkill { .. }) => self.on_skill_command(command).await,
            command @ (ClientBody::RefreshDevTools | ClientBody::InstallDevTool { .. }) => {
                self.on_devtools_command(command).await;
            }
            command @ (ClientBody::ExportBackup
            | ClientBody::ListBackups
            | ClientBody::RestoreBackup { .. }
            | ClientBody::SaveBackupCopy { .. }
            | ClientBody::PickBackupFile) => self.on_backup_command(command).await,
            command @ (ClientBody::SetAutoCommitGlobal { .. }
            | ClientBody::SetProjectAutoCommit { .. }
            | ClientBody::LoadTurnDiff { .. }
            | ClientBody::RevertTurnCheckpoint { .. }) => {
                self.on_checkpoint_command(command).await;
            }
            command @ (ClientBody::SendTurn { .. }
            | ClientBody::QueueUserMessage { .. }
            | ClientBody::EditQueuedMessage { .. }
            | ClientBody::ReorderQueuedMessage { .. }
            | ClientBody::CancelQueuedMessage { .. }
            | ClientBody::SteerGeneration { .. }) => self.on_queue_command(command).await,
            command @ (ClientBody::PickMedia
            | ClientBody::PickFile
            | ClientBody::RemoveAttachment { .. }
            | ClientBody::CaptureScreenAttachment) => self.on_attachment_command(command).await,
            command @ (ClientBody::WatchCi { .. } | ClientBody::CheckCi) => {
                self.on_ci_command(command).await
            }
            command @ (ClientBody::SendNotification { .. } | ClientBody::ClearNotifications) => {
                self.on_notify_command(command).await
            }
            ClientBody::OpenUrl { url } => {
                if url.starts_with("https://github.com/") {
                    let _ = self.shared.transport.host_request("open_url", &url);
                }
            }
            ClientBody::AutoInstallShizuku => {
                let _ = self.shared.transport.host_request("install_shizuku", "");
            }
            command @ (ClientBody::ProvisionShizuku | ClientBody::ImportShizukuDex) => {
                self.on_pilot_command(command).await;
                self.send_app_snapshot().await;
            }
            command @ (ClientBody::CreateQuickProject
            | ClientBody::CreateProjectTemplate { .. }
            | ClientBody::ImportProjectZip
            | ClientBody::CloneProjectUrl { .. }
            | ClientBody::ListGitHubRepos
            | ClientBody::StartGitHubDeviceFlow
            | ClientBody::CloneGitHubRepo { .. }) => {
                self.on_project_create_command(command).await;
            }
            command @ (ClientBody::StartSectionedTurn { .. }
            | ClientBody::CancelSectionedRun { .. }
            | ClientBody::SetSectionedSettings { .. }
            | ClientBody::ApproveSectionedRun { .. }
            | ClientBody::EditSectionPlan { .. }
            | ClientBody::DropSectionPlan { .. }
            | ClientBody::ResolveSectionConflict { .. }) => {
                self.on_section_command(command).await;
            }
            command @ (ClientBody::StartTableTurn { .. }
            | ClientBody::CancelTableRun { .. }
            | ClientBody::TableHandoff(..)) => {
                self.on_table_command(command).await;
            }
            other => self.on_conversation_command(other).await,
        }
    }

    /// Phase 4 command groups: Files/Preview, voice, local GGUF, history.
    /// `Err(body)` returns an unhandled command for the main dispatch.
    async fn try_phase4_command(&mut self, body: ClientBody) -> Result<(), ClientBody> {
        match body {
            command @ (ClientBody::ListDir { .. }
            | ClientBody::ReadFile { .. }
            | ClientBody::WriteFile { .. }
            | ClientBody::ListLocalPorts
            | ClientBody::OpenPreview { .. }) => {
                self.on_files_command(command).await;
                Ok(())
            }
            command @ (ClientBody::StartVoice { .. }
            | ClientBody::StopVoice
            | ClientBody::SetVoiceEngine { .. }) => {
                self.on_voice_command(command).await;
                Ok(())
            }
            command @ (ClientBody::LocalLlmInstall
            | ClientBody::LocalLlmStart { .. }
            | ClientBody::LocalLlmStop
            | ClientBody::LocalLlmImport
            | ClientBody::LocalLlmDownload { .. }
            | ClientBody::LocalLlmDelete { .. }
            | ClientBody::LocalLlmRefresh) => {
                self.on_local_llm_command(command).await;
                Ok(())
            }
            command @ (ClientBody::SearchSessions { .. }
            | ClientBody::ForkSession { .. }
            | ClientBody::ExportSession { .. }
            | ClientBody::RequestUsageSummary
            | ClientBody::SetUsageFooter { .. }) => {
                self.on_history_command(command).await;
                Ok(())
            }
            other => Err(other),
        }
    }

    /// Provider configuration commands (keys are never echoed back).
    async fn on_provider_config_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::SaveProviderConfig {
                provider_id,
                base_url,
                default_model,
                custom_models,
                enabled,
            } => {
                self.save_provider_config(
                    provider_id,
                    base_url,
                    default_model,
                    custom_models,
                    enabled,
                )
                .await;
                self.send_app_snapshot().await;
            }
            ClientBody::SetProviderApiKey {
                provider_id,
                api_key,
            } => {
                self.set_provider_key(provider_id, api_key).await;
                self.send_app_snapshot().await;
            }
            ClientBody::RefreshProviderModels { provider_id } => {
                self.refresh_models(provider_id).await;
            }
            _ => {}
        }
    }

    /// Session, project, git, rootfs and updater commands.
    async fn on_conversation_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::CreateSession {
                title,
                provider_id,
                model_id,
                thinking_level,
            } => {
                self.create_session(title, provider_id, model_id, thinking_level)
                    .await;
                self.send_app_snapshot().await;
            }
            ClientBody::SelectSession { session_id } => {
                self.select_session(session_id);
                self.send_app_snapshot().await;
            }
            ClientBody::DeleteSession { session_id } => {
                // Cancel the stream first; the writer cascades the rows.
                self.drop_session_generations(&session_id);
                self.conv(ConvCmd::DeleteSession { id: session_id });
                self.send_app_snapshot().await;
            }
            ClientBody::RenameSession { session_id, title } => {
                self.rename_session(session_id, title);
                self.send_app_snapshot().await;
            }
            ClientBody::LoadOlderMessages {
                session_id,
                before_message_id,
            } => self.send_message_page(session_id, before_message_id).await,
            ClientBody::SendUserMessage {
                session_id,
                text,
                provider_id,
                model_id,
                thinking_level,
            } => {
                self.on_send_user_message(session_id, text, provider_id, model_id, thinking_level)
                    .await;
            }
            ClientBody::CancelGeneration { session_id } => {
                self.on_cancel_generation(&session_id);
            }
            ClientBody::SetToolLoopCap { cap } => self.set_tool_loop_cap(cap).await,
            ClientBody::SetQuotaSettings { settings } => self.set_quota_settings(settings).await,
            ClientBody::ContinueTurn { session_id } => self.continue_turn(session_id).await,
            ClientBody::SetSessionModel {
                session_id,
                provider_id,
                model_id,
                thinking_level,
            } => {
                self.set_session_model(session_id, provider_id, model_id, thinking_level)
                    .await;
                self.send_app_snapshot().await;
            }
            ClientBody::CreateProject { name } => {
                self.create_project(name).await;
                // A new project becomes active; project-scoped servers follow.
                self.sync_mcp_configs().await;
            }
            ClientBody::SelectProject { project_id } => {
                self.select_project(project_id).await;
                // Project-scoped servers move into the new active `.mcp.json`.
                self.sync_mcp_configs().await;
            }
            ClientBody::DeleteProject {
                project_id,
                delete_files,
            } => {
                self.delete_project(project_id, delete_files).await;
                // Cascaded project-scoped servers leave the harness configs.
                self.sync_mcp_configs().await;
            }
            ClientBody::InstallUbuntuRootfs { force } => self.ensure_ubuntu(force),
            ClientBody::BootstrapToolchain => self.install_toolchain().await,
            ClientBody::SetGitPat { pat } => self.set_git_pat(pat).await,
            ClientBody::GitCommand { project_id, op } => {
                self.git_command(project_id, op).await;
            }
            ClientBody::CheckForUpdate => self.check_for_update().await,
            ClientBody::DownloadUpdate => self.download_update().await,
            ClientBody::InstallUpdate => self.install_update().await,
            _ => {}
        }
    }

    /// Persist the palette, mirror it onto the host system bars and republish.
    async fn set_appearance(&mut self, mode: AppearanceMode) {
        self.appearance = mode;
        self.conv(ConvCmd::SetAppearance(mode));
        self.push_host_theme();
        self.send_app_snapshot().await;
    }

    /// Load the persisted palette once on cold start. The host request keeps
    /// the status/navigation icons in sync after a daemon restart.
    pub(super) async fn load_appearance(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadAppearance { reply });
        match receiver.await {
            Ok(Ok(mode)) => self.appearance = mode,
            Ok(Err(err)) => log::error!("appearance load failed: {err}"),
            Err(_) => log::error!("appearance receiver was dropped"),
        }
        self.push_host_theme();
    }

    /// Load the persisted sectioned-mode controls once on cold start.
    pub(super) async fn load_sectioned_settings(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadSectionedSettings { reply });
        match receiver.await {
            Ok(Ok(settings)) => self.sectioned_settings = settings.normalized(),
            Ok(Err(err)) => log::error!("sectioned settings load failed: {err}"),
            Err(_) => log::error!("sectioned settings receiver was dropped"),
        }
    }

    /// Load the connected GitHub login (display only) from `app_meta`.
    pub(super) async fn load_github_username(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: "github_username".to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(value))) => self.github_username = value,
            Ok(Ok(None)) => {}
            Ok(Err(err)) => log::error!("github username load failed: {err}"),
            Err(_) => log::error!("github username receiver was dropped"),
        }
    }

    /// Load the persisted API tool-loop cap once on cold start.
    pub(super) async fn load_tool_loop_cap(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: "tool_loop_cap".to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(value))) => {
                if let Ok(cap) = value.trim().parse::<u32>() {
                    self.tool_loop_cap = crate::provider::tool_loop::clamp_cap(cap);
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => log::error!("tool loop cap load failed: {err}"),
            Err(_) => log::error!("tool loop cap receiver was dropped"),
        }
    }

    /// Clamp, persist and republish the API tool-loop iteration cap.
    async fn set_tool_loop_cap(&mut self, cap: u32) {
        let clamped = crate::provider::tool_loop::clamp_cap(cap);
        self.tool_loop_cap = clamped;
        self.conv(ConvCmd::SetMeta {
            key: "tool_loop_cap".to_owned(),
            value: Some(clamped.to_string()),
        });
        self.send_app_snapshot().await;
    }

    /// Load the persisted Quota Saver controls once on cold start.
    pub(super) async fn load_quota_settings(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: "quota_settings".to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(value))) => {
                if let Ok(settings) = serde_json::from_str::<QuotaSettings>(&value) {
                    self.quota_settings = settings.normalized();
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => log::error!("quota settings load failed: {err}"),
            Err(_) => log::error!("quota settings receiver was dropped"),
        }
    }

    /// Clamp, persist and republish the Quota Saver controls.
    async fn set_quota_settings(&mut self, settings: QuotaSettings) {
        let normalized = settings.normalized();
        self.quota_settings = normalized.clone();
        if let Ok(value) = serde_json::to_string(&normalized) {
            self.conv(ConvCmd::SetMeta {
                key: "quota_settings".to_owned(),
                value: Some(value),
            });
        }
        self.send_app_snapshot().await;
    }

    /// Resume a capped tool-loop turn through the normal send path, using
    /// the session's saved provider/model/thinking selection.
    async fn continue_turn(&mut self, session_id: String) {
        let Some(session) = self.get_session(&session_id).await else {
            return;
        };
        self.on_send_user_message(
            session_id,
            "Continue.".to_owned(),
            session.provider_id,
            session.model_id,
            session.thinking_level,
        )
        .await;
    }

    /// Ask the Android shell to flip its system bar icons; no dim or scrim.
    pub(super) fn push_host_theme(&self) {
        let host = &self.shared.transport;
        if let Err(err) = host.host_request("set_theme", self.appearance.as_str()) {
            log::error!("theme host request failed: {err}");
        }
    }

    /// Persist a header model-picker change onto the active session row.
    /// Unknown providers and sessions are ignored, so a stale UI cannot create
    /// a dangling row. The writer FIFO keeps the snapshot below consistent.
    async fn set_session_model(
        &self,
        session_id: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
    ) {
        if !is_chat_provider(&provider_id) || session_id.trim().is_empty() {
            return;
        }
        if self.get_session(&session_id).await.is_none() {
            return;
        }
        self.conv(ConvCmd::UpdateSessionModel {
            id: session_id,
            provider_id,
            model_id,
            thinking: thinking_level,
            at_ms: now_ms(),
        });
    }

    fn provider_info(&self, config: ProviderConfig) -> ProviderInfo {
        let id = config.provider_id.clone();
        if id == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
            // Defensive: snapshots filter this id out and synthesize the
            // entry from the live model scan instead.
            let status = self.local_llm_status(100, "");
            return self.local_provider_info(&status);
        }
        let models = self
            .remote_models
            .get(&id)
            .filter(|models| !models.is_empty())
            .cloned()
            .unwrap_or_else(|| catalog_models(&id));
        ProviderInfo {
            catalog_models: models,
            has_api_key: self.shared.has_provider_key(&id),
            config,
        }
    }

    /// Emit one non-secret operation notice to the UI.
    pub(super) async fn emit_notice(&self, scope: &str, ok: bool, text: impl Into<String>) {
        self.emit(DaemonBody::Notice(Notice {
            scope: scope.to_owned(),
            ok,
            text: text.into(),
        }))
        .await;
    }

    /// Read app data from the writer, falling back to an empty snapshot.
    pub(super) async fn load_app_data(&self) -> Option<AppData> {
        let (reply, receiver) = oneshot::channel();
        let cmd = WriterCmd::Conv(ConvCmd::LoadApp { reply });
        if self.writer_tx.send(cmd).is_err() {
            log::error!("writer is unavailable for an app snapshot");
            return None;
        }
        match receiver.await {
            Ok(Ok(data)) => Some(data),
            Ok(Err(err)) => {
                log::error!("app snapshot load failed: {err}");
                None
            }
            Err(_) => None,
        }
    }

    /// Queue one writer command, logging sender failure without payload data.
    pub(super) fn conv(&self, cmd: ConvCmd) {
        if self.writer_tx.send(WriterCmd::Conv(cmd)).is_err() {
            log::error!("writer is unavailable for an app command");
        }
    }

    async fn create_session(
        &self,
        title: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
    ) {
        let provider_id = if is_chat_provider(&provider_id) {
            provider_id
        } else {
            "anthropic".to_owned()
        };
        let at_ms = now_ms();
        let session = SessionSummary {
            id: new_id("ses"),
            title: clean_title(&title),
            provider_id,
            model_id,
            thinking_level,
            created_at_ms: at_ms,
            updated_at_ms: at_ms,
            project_id: self.active_project_id().await,
        };
        let id = session.id.clone();
        self.conv(ConvCmd::CreateSession(session));
        self.conv(ConvCmd::SetActiveSession(Some(id)));
    }

    fn select_session(&self, session_id: String) {
        let id = if session_id.trim().is_empty() {
            None
        } else {
            Some(session_id)
        };
        self.conv(ConvCmd::SetActiveSession(id));
    }

    fn rename_session(&self, session_id: String, title: String) {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return;
        }
        let title: String = trimmed.chars().take(MAX_TITLE_CHARS).collect();
        self.conv(ConvCmd::RenameSession {
            id: session_id,
            title,
            at_ms: now_ms(),
        });
    }

    async fn save_provider_config(
        &mut self,
        provider_id: String,
        base_url: String,
        default_model: String,
        custom_models: Vec<String>,
        enabled: bool,
    ) {
        if !is_known_provider(&provider_id) {
            return;
        }
        if provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
            // Keyless loopback provider: only the selected model file is
            // metadata, stored under the `local_llm_settings` meta key.
            // The snapshot synthesizes the provider row from the models.
            self.local_llm_settings.model =
                crate::local_llm::models::sanitize_model_name(&default_model).unwrap_or_default();
            self.persist_local_llm_settings();
            return;
        }
        let display_name = self.display_name(&provider_id).await;
        self.conv(ConvCmd::SaveProviderConfig(ProviderConfig {
            provider_id,
            display_name,
            base_url: base_url.trim().to_owned(),
            enabled,
            default_model: default_model.trim().to_owned(),
            custom_models: clean_models(custom_models),
        }));
    }

    /// Preserve the seeded display name for known providers.
    async fn display_name(&self, provider_id: &str) -> String {
        self.load_app_data()
            .await
            .and_then(|data| {
                data.providers
                    .into_iter()
                    .find(|config| config.provider_id == provider_id)
                    .map(|config| config.display_name)
            })
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| provider_id.to_owned())
    }

    /// Store a trimmed key in the vault and ask the host to encrypt it.
    async fn set_provider_key(&self, provider_id: String, api_key: String) {
        if !is_known_provider(&provider_id) {
            return;
        }
        if provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
            // The local runtime is keyless by design; never vault a key.
            return;
        }
        let key = api_key.trim().to_owned();
        self.shared.set_provider_key(&provider_id, &key);
        let host = &self.shared.transport;
        if let Err(err) = host.persist_provider_key(&provider_id, &key) {
            log::error!("provider key persistence failed: {err}");
        }
        if provider_id == "opencode" && !key.is_empty() {
            self.refresh_models(provider_id).await;
        }
    }

    async fn send_message_page(&self, session_id: String, before_message_id: String) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadPage {
            session_id: session_id.clone(),
            before_message_id,
            reply,
        });
        let page = match receiver.await {
            Ok(Ok(page)) => page,
            Ok(Err(err)) => {
                log::error!("message page load failed: {err}");
                MessagePageData::default()
            }
            Err(_) => MessagePageData::default(),
        };
        self.emit(DaemonBody::MessagePage(MessagePage {
            session_id,
            messages: page.messages,
            has_more: page.has_more,
        }))
        .await;
    }
}

/// Overlay one in-flight generation onto its snapshot message.
///
/// Only the already-flushed prefix has been sent as a delta; the pending
/// tail is replayed on the next tick. Including it here would duplicate
/// those bytes after a renderer reattach. The live tool trace (closed
/// iterations plus the open one, flattened exactly like the persisted
/// projection) rides along so a WebView crash mid-tool-loop reattaches
/// with its tool pills intact; a generation with no trace yet leaves any
/// persisted trace untouched.
fn overlay_live_gen(message: &mut ChatMessage, gen: &LiveGen) {
    message.content = flushed_prefix(&gen.content, &gen.pending_text).to_owned();
    message.thinking = flushed_prefix(&gen.thinking, &gen.pending_thinking).to_owned();
    message.status = MessageStatus::Streaming;
    let mut iterations = gen.trace_iterations.clone();
    if let Some(open) = &gen.trace_current {
        if !open.calls.is_empty() || !open.results.is_empty() {
            iterations.push(open.clone());
        }
    }
    let flattened = mesa_proto::flatten_tool_trace(&iterations);
    if !flattened.is_empty() {
        message.tool_trace = flattened;
    }
}

/// Portion of a live turn already delivered as coalesced deltas.
fn flushed_prefix<'a>(full: &'a str, pending: &str) -> &'a str {
    let end = full.len().saturating_sub(pending.len());
    if full.is_char_boundary(end) {
        &full[..end]
    } else {
        full
    }
}

fn clean_title(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "New chat".to_owned();
    }
    trimmed.chars().take(MAX_TITLE_CHARS).collect()
}

fn clean_models(models: Vec<String>) -> Vec<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for model in models {
        let model = model.trim();
        if model.is_empty() || cleaned.iter().any(|m| m.as_str() == model) {
            continue;
        }
        if cleaned.len() == MAX_CUSTOM_MODELS {
            break;
        }
        cleaned.push(model.to_owned());
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use mesa_proto::{
        ChatMessage, MessageRole, MessageStatus, ToolCallDelta, ToolTraceCall,
        ToolTraceIteration, ToolTraceResult,
    };

    use super::{overlay_live_gen, LiveGen};

    fn live_gen() -> LiveGen {
        LiveGen {
            session_id: "s1".to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-test".to_owned(),
            prompt_hint: String::new(),
            checkpoint: None,
            section_run_id: None,
            table_run_id: None,
            content: "flushed texttail".to_owned(),
            thinking: "flushed thought".to_owned(),
            pending_text: "tail".to_owned(),
            pending_thinking: String::new(),
            pending_tool_calls: Vec::new(),
            completed_tool_calls: Vec::new(),
            trace_iterations: vec![ToolTraceIteration {
                text: "checking".to_owned(),
                calls: vec![ToolTraceCall {
                    id: "c1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{}".to_owned(),
                }],
                results: vec![ToolTraceResult {
                    id: "c1".to_owned(),
                    name: "read_file".to_owned(),
                    content: "hello".to_owned(),
                    is_error: false,
                }],
            }],
            trace_current: Some(ToolTraceIteration {
                text: String::new(),
                calls: vec![ToolTraceCall {
                    id: "c2".to_owned(),
                    name: "grep_search".to_owned(),
                    arguments: "{}".to_owned(),
                }],
                results: Vec::new(),
            }),
            tool_capped: false,
            pilot_left_mesa: false,
            token: tokio_util::sync::CancellationToken::new(),
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            last_checkpoint: tokio::time::Instant::now(),
            dirty: true,
        }
    }

    fn message() -> ChatMessage {
        ChatMessage {
            id: "m1".to_owned(),
            session_id: "s1".to_owned(),
            role: MessageRole::Assistant,
            content: String::new(),
            thinking: String::new(),
            status: MessageStatus::Complete,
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
        }
    }

    #[test]
    fn overlay_replays_flushed_prefix_and_the_live_tool_trace() {
        // A WebView reattach mid-tool-loop must restore the visible pills
        // (closed iteration + the still-running open call) without
        // duplicating the unflushed pending text tail.
        let mut message = message();
        overlay_live_gen(&mut message, &live_gen());
        assert_eq!(message.content, "flushed text");
        assert_eq!(message.thinking, "flushed thought");
        assert_eq!(message.status, MessageStatus::Streaming);
        assert_eq!(
            message.tool_trace,
            vec![
                ToolCallDelta {
                    id: "c1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{}".to_owned(),
                    result: Some("hello".to_owned()),
                    failed: false,
                },
                ToolCallDelta {
                    id: "c2".to_owned(),
                    name: "grep_search".to_owned(),
                    arguments: "{}".to_owned(),
                    result: None,
                    failed: false,
                },
            ],
        );
    }

    #[test]
    fn overlay_without_a_trace_keeps_the_persisted_one() {
        let mut gen = live_gen();
        gen.trace_iterations.clear();
        gen.trace_current = None;
        let existing = vec![ToolCallDelta {
            id: "c0".to_owned(),
            name: "list_dir".to_owned(),
            arguments: "{}".to_owned(),
            result: Some("done".to_owned()),
            failed: false,
        }];
        let mut message = message();
        message.tool_trace = existing.clone();
        overlay_live_gen(&mut message, &gen);
        assert_eq!(message.tool_trace, existing);
    }
}
