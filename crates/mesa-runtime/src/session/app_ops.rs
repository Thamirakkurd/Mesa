//! Phase 1 app commands: session CRUD, provider settings and snapshot replay.
//!
//! Every mutation is queued on the dedicated writer thread. Because the actor
//! sends a `LoadApp` request after each mutation on the same channel, the
//! resulting `AppSnapshot` always reflects the committed state.

use mesa_core::{new_id, now_ms, AppData, MessagePageData, ProviderConfig};
use mesa_proto::{
    is_chat_provider, is_known_provider, AppPatch, AppSnapshot, AppearanceMode, ChatMessage,
    ClientBody, DaemonBody, MessagePage, MessageStatus, Notice, ProviderInfo, QuotaSettings,
    SectionedRunSummary, SessionSummary, ThinkingLevel,
};
use tokio::sync::oneshot;

use super::{LiveGen, PendingStreamChunk, Session};
use crate::config::{DAEMON_SHA, MAX_TITLE_CHARS};
use crate::conv_writer::ConvCmd;
use crate::provider::catalog_models;
use crate::writer::WriterCmd;

/// Upper bound on user-entered custom model ids in one provider config.
const MAX_CUSTOM_MODELS: usize = crate::config::MAX_CUSTOM_MODELS;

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
            pilot_active: pilot.is_stoppable(),
            is_dev_flavor: self.shared.is_dev_flavor(),
            mcp_servers: self.mark_mcp_secrets(data.mcp_servers),
            skills,
            skill_catalog,
            dev_tools: self.dev_tools.clone(),
            auto_commit_global: data.auto_commit_global,
            checkpoints: data.checkpoints,
            sectioned_runs: data.sectioned_runs,
            table_runs: data.table_runs,
            sectioned_settings: self.section.settings.clone(),
            github_username: self.github_username.clone(),
            github_device_flow_available: !crate::github::GITHUB_CLIENT_ID.trim().is_empty(),
            pilot_overlay: self.pilot.overlay,
            pending_permissions: self.pending_permission_prompts(),
            usage_footer: self.usage_footer,
            quota_settings: self.quota_settings.clone(),
            voice_engine: self.voice.engine.clone(),
            local_llm,
            voice_whisper_available: self.voice.whisper_available,
            assistant: self.assistant_status(),
            assistant_settings: self.assistant.settings.clone(),
            kling: self.shared.kling().status(),
            web_accounts: self.shared.web_mcp().all_statuses(),
        };
        self.emit(DaemonBody::AppSnapshot(snapshot)).await;
        // A freshly attached WebView starts with empty composer state: replay
        // the authoritative queue and chip strip alongside the snapshot.
        if let Some(session_id) = active_session.as_deref() {
            self.emit_queue(session_id).await;
        }
        self.emit_attachments().await;
        self.emit_programs().await;
        if self.voice.whisper_installing {
            self.emit_setting_patch("voice_whisper_installing", "true".to_owned())
                .await;
        }
        let model_json = serde_json::to_string(&self.voice.whisper_model).unwrap_or_default();
        self.emit_setting_patch("voice_whisper_model", model_json)
            .await;
        let installed_json =
            serde_json::to_string(&self.voice.whisper_installed_models).unwrap_or_default();
        self.emit_setting_patch("voice_whisper_installed_models", installed_json)
            .await;
        self.emit_tinyasr_settings().await;
        let tts_engine_json = serde_json::to_string(&self.voice.tts_engine).unwrap_or_default();
        self.emit_setting_patch("tts_engine", tts_engine_json).await;
        let tts_voice_json = serde_json::to_string(&self.voice.tts_voice).unwrap_or_default();
        self.emit_setting_patch("tts_voice", tts_voice_json).await;
        self.emit_setting_patch(
            "tts_neural_available",
            self.voice.tts_neural_available.to_string(),
        )
        .await;
        self.emit_setting_patch(
            "tts_neural_installing",
            self.voice.tts_neural_installing.to_string(),
        )
        .await;
        self.emit_tts_download().await;
        self.emit_own_tasks().await;
        let tts_list_json =
            serde_json::to_string(&self.voice.tts_installed_voices).unwrap_or_default();
        self.emit_setting_patch("tts_installed_voices", tts_list_json)
            .await;
    }

    /// Emit one targeted `AppPatch` instead of a full snapshot replay.
    pub(super) async fn emit_patch(&self, patch: AppPatch) {
        self.emit(DaemonBody::AppPatch(patch)).await;
    }

    /// Emit one persisted-settings change (`value_json` is JSON-encoded).
    pub(super) async fn emit_setting_patch(&self, key: &str, value_json: String) {
        self.emit_patch(AppPatch::SettingChanged {
            key: key.to_owned(),
            value_json,
        })
        .await;
    }

    /// The persisted active session id, or `None` if the read failed.
    pub(super) async fn load_active_session_id(&self) -> Option<Option<String>> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetActiveSession { reply });
        match receiver.await {
            Ok(Ok(id)) => Some(id),
            _ => None,
        }
    }

    /// Replay page of one session with any live generation overlaid,
    /// exactly like the snapshot path builds it.
    async fn load_session_replay(&self, session_id: &str) -> Option<MessagePageData> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadSessionReplay {
            session_id: session_id.to_owned(),
            reply,
        });
        let mut page = match receiver.await {
            Ok(Ok(page)) => page,
            _ => return None,
        };
        for message in &mut page.messages {
            if let Some(gen) = self.gens.get(&message.id) {
                overlay_live_gen(message, gen);
            }
        }
        Some(page)
    }

    /// Checkpoints and Table Mode runs of one session (empty on a read
    /// failure, so a switch still lands in the conversation).
    pub(super) async fn load_session_extras(
        &self,
        session_id: &str,
    ) -> crate::conv_writer::SessionExtras {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadSessionExtras {
            session_id: session_id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(extras)) => extras,
            _ => (Vec::new(), Vec::new()),
        }
    }

    /// Recent Orchestrator runs of one session (empty on a read failure, so
    /// a switch still lands in the conversation).
    pub(super) async fn load_session_runs(&self, session_id: &str) -> Vec<SectionedRunSummary> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadSessionRuns {
            session_id: session_id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(runs)) => runs,
            _ => Vec::new(),
        }
    }

    /// Publish the active-session switch (row + replay page + queue/chips)
    /// without a full snapshot. Falls back to a snapshot when the targeted
    /// reads fail or the active row vanished mid-switch.
    pub(super) async fn emit_active_session_patch(&self) {
        let Some(active) = self.load_active_session_id().await else {
            self.send_app_snapshot().await;
            return;
        };
        let (session, messages, has_more, sectioned_runs) = match &active {
            Some(id) => {
                let Some(row) = self.get_session(id).await else {
                    self.send_app_snapshot().await;
                    return;
                };
                let Some(page) = self.load_session_replay(id).await else {
                    self.send_app_snapshot().await;
                    return;
                };
                let runs = self.load_session_runs(id).await;
                (Some(row), page.messages, page.has_more, runs)
            }
            None => (None, Vec::new(), false, Vec::new()),
        };
        let (checkpoints, table_runs) = match &active {
            Some(id) => self.load_session_extras(id).await,
            None => (Vec::new(), Vec::new()),
        };
        self.emit_patch(AppPatch::ActiveSession {
            active_session_id: active.clone(),
            session,
            messages,
            has_more,
            sectioned_runs,
            checkpoints,
            table_runs,
        })
        .await;
        if let Some(id) = active.as_deref() {
            self.emit_queue(id).await;
        }
        self.emit_attachments().await;
    }

    /// Publish one changed session row (rename / model selection).
    pub(super) async fn emit_session_updated_patch(&self, session_id: &str) {
        match self.get_session(session_id).await {
            Some(row) => self.emit_patch(AppPatch::SessionUpdated(row)).await,
            None => self.send_app_snapshot().await,
        }
    }

    /// Publish one changed project row (for example its auto-commit flag).
    pub(super) async fn emit_project_updated_patch(&self, project_id: &str) {
        match self.get_project(project_id).await {
            Some(row) => self.emit_patch(AppPatch::ProjectUpdated(row)).await,
            None => self.send_app_snapshot().await,
        }
    }

    /// One provider config read off the writer thread.
    pub(super) async fn load_provider_config(&self, provider_id: &str) -> Option<ProviderConfig> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetProviderConfig {
            id: provider_id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(config)) => config,
            _ => None,
        }
    }

    /// Publish one provider's fresh non-secret info (config save, key
    /// set/clear, refreshed model catalog). The local GGUF entry is
    /// synthesized, exactly like the snapshot path builds it.
    pub(super) async fn emit_provider_patch(&self, provider_id: &str) {
        if provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
            let info = self.local_provider_info(&self.local_llm_status(100, ""));
            self.emit_patch(AppPatch::ProviderUpdated(info)).await;
            return;
        }
        match self.load_provider_config(provider_id).await {
            Some(config) => {
                let info = self.provider_info(config);
                self.emit_patch(AppPatch::ProviderUpdated(info)).await;
            }
            None => self.send_app_snapshot().await,
        }
    }

    /// Dispatch a Phase 1 control body; Spike 1/2 bodies are handled elsewhere.
    pub(crate) async fn on_app_command(&mut self, body: ClientBody) {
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
                self.open_cli = None;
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
            | ClientBody::TestMcpServer { .. }) => {
                // A CLI reads its servers and skills when it starts.
                self.open_cli = None;
                self.on_mcp_command(command).await;
            }
            command @ (ClientBody::OpenKling
            | ClientBody::RefreshKling
            | ClientBody::SignOutKling
            | ClientBody::ExportKlingTrace
            | ClientBody::ConnectKlingOAuth) => {
                self.on_kling_command(command).await;
            }
            command @ (ClientBody::OpenWebMcp { .. }
            | ClientBody::RefreshWebMcp { .. }
            | ClientBody::SignOutWebMcp { .. }) => {
                self.on_web_mcp_command(command).await;
            }
            command @ (ClientBody::InstallCatalogSkill { .. }
            | ClientBody::CreateCustomSkill { .. }
            | ClientBody::ImportSkillFromUrl { .. }
            | ClientBody::ImportSkillFromFile
            | ClientBody::ToggleSkill { .. }
            | ClientBody::UpdateSkill { .. }
            | ClientBody::UninstallSkill { .. }
            | ClientBody::InspectSkill { .. }) => {
                self.open_cli = None;
                self.on_skill_command(command).await;
            }
            ClientBody::Resources { free } => self.on_resources(free).await,
            ClientBody::ReservedLauncherSwitch { .. } => {}
            ClientBody::Storage { clean } => self.on_storage(clean).await,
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
            | ClientBody::CancelQueuedMessage { .. }
            | ClientBody::SteerGeneration { .. }) => self.on_queue_command(command).await,
            command @ (ClientBody::PickMedia
            | ClientBody::PickFile
            | ClientBody::RemoveAttachment { .. }
            | ClientBody::CaptureScreenAttachment
            | ClientBody::ListRecentMedia
            | ClientBody::AttachRecentMedia { .. }) => self.on_attachment_command(command).await,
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
            command @ (ClientBody::StartAssistant { .. }
            | ClientBody::StopAssistant
            | ClientBody::AssistantSendText { .. }
            | ClientBody::AssistantToggleMic
            | ClientBody::TestAssistantNpu { .. }
            | ClientBody::TeachVoice { .. }
            | ClientBody::RemoveOlderSpeech
            | ClientBody::AssistantSpeechPack { .. }
            | ClientBody::AssistantConfirmReply { .. }
            | ClientBody::SetAssistantSettings(_)
            | ClientBody::AcceptAssistantDisclosure { .. }
            | ClientBody::ListAssistantWorkflows
            | ClientBody::SaveLastAssistantWorkflow { .. }
            | ClientBody::RenameAssistantWorkflow { .. }
            | ClientBody::DeleteAssistantWorkflow { .. }
            | ClientBody::OpenAccessibilitySettings
            | ClientBody::ChooseDefaultAssistant
            | ClientBody::TakeOverAssistant
            | ClientBody::ListPhoneApps
            | ClientBody::LockApp { .. }
            | ClientBody::AssistantSheetOpen(_)
            | ClientBody::ClearAssistantActionMemory) => {
                self.on_assistant_command(command).await;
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
            command @ (ClientBody::RespondPermission { .. }
            | ClientBody::ClearSessionPermissions { .. }) => {
                self.on_permission_command(command).await;
            }
            command @ (ClientBody::OpenDraft(_)
            | ClientBody::OpenServer { .. }
            | ClientBody::CloseDraft
            | ClientBody::TouchDraft { .. }
            | ClientBody::SeeDraft(_)
            | ClientBody::LoadDraftCode
            | ClientBody::BackDraft) => self.on_draft_command(command).await,
            ClientBody::TestApp(op) => self.on_test_app(op).await,
            ClientBody::Live(op) => self.on_live_command(op).await,
            ClientBody::OwnTasks(op) => self.on_own_tasks_command(op).await,
            ClientBody::Programs(op) => self.on_programs_command(op).await,
            other => self.on_conversation_command(other).await,
        }
    }

    /// Approval pop-up replies: record the user's decision, or drop one
    /// session's remembered rules.
    async fn on_permission_command(&mut self, command: ClientBody) {
        match command {
            ClientBody::RespondPermission {
                request_id,
                decision,
                reason,
                answers,
            } => {
                let _ = self
                    .respond_permission(&request_id, decision, reason, answers)
                    .await;
            }
            ClientBody::ClearSessionPermissions { session_id } => {
                self.clear_session_permissions(&session_id);
            }
            _ => {}
        }
    }

    /// Phase 4 command groups: Files, voice, local GGUF, history.
    /// `Err(body)` returns an unhandled command for the main dispatch.
    async fn try_phase4_command(&mut self, body: ClientBody) -> Result<(), ClientBody> {
        match body {
            command @ (ClientBody::ListDir { .. }
            | ClientBody::ReadFile { .. }
            | ClientBody::WriteFile { .. }
            | ClientBody::WorkOnFiles { .. }) => {
                self.on_files_command(command).await;
                Ok(())
            }
            command @ (ClientBody::StartVoice { .. }
            | ClientBody::StopVoice
            | ClientBody::SetVoiceEngine { .. }
            | ClientBody::InstallWhisper
            | ClientBody::SetWhisperModel { .. }
            | ClientBody::InstallWhisperModel { .. }
            | ClientBody::InstallWhisperCustomUrl { .. }
            | ClientBody::DeleteWhisperModel { .. }
            | ClientBody::SetTinyAsrModel { .. }
            | ClientBody::SetTinyAsrLang { .. }
            | ClientBody::InstallTinyAsrModel { .. }
            | ClientBody::InstallTinyAsrCustomUrl { .. }
            | ClientBody::DeleteTinyAsrModel { .. }
            | ClientBody::ImportTinyAsrModel
            | ClientBody::SetTtsEngine { .. }
            | ClientBody::SetTtsVoice { .. }
            | ClientBody::InstallTtsVoice { .. }
            | ClientBody::InstallTtsCustomUrl { .. }
            | ClientBody::DeleteTtsVoice { .. }
            | ClientBody::PreviewTtsVoice { .. }) => {
                self.on_voice_command(command).await;
                Ok(())
            }
            command @ (ClientBody::LocalLlmInstall
            | ClientBody::LocalLlmStart { .. }
            | ClientBody::LocalLlmStop
            | ClientBody::LocalLlmImport
            | ClientBody::LocalLlmDownload { .. }
            | ClientBody::LocalLlmDelete { .. }
            | ClientBody::LocalLlmRefresh
            | ClientBody::TestLocalSpeed { .. }
            | ClientBody::PrepareModel { .. }
            | ClientBody::SetLocalTuning(_)) => {
                self.on_local_llm_command(command).await;
                Ok(())
            }
            command @ (ClientBody::ShowFiles { .. }
            | ClientBody::OpenPicture { .. }
            | ClientBody::TakePicture { .. }) => {
                self.on_picture_command(command).await;
                Ok(())
            }
            command @ (ClientBody::ReadMade { .. }
            | ClientBody::OpenMade { .. }
            | ClientBody::SaveMade { .. }
            | ClientBody::ListAssets) => {
                self.on_made_command(command).await;
                Ok(())
            }
            command @ (ClientBody::SearchSessions { .. }
            | ClientBody::ForkSession { .. }
            | ClientBody::ExportSession { .. }
            | ClientBody::SaveLive { .. }
            | ClientBody::Typing { .. }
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
                let patch_id = provider_id.clone();
                self.save_provider_config(
                    provider_id,
                    base_url,
                    default_model,
                    custom_models,
                    enabled,
                )
                .await;
                self.emit_provider_patch(&patch_id).await;
            }
            ClientBody::SetProviderApiKey {
                provider_id,
                api_key,
            } => {
                let patch_id = provider_id.clone();
                self.set_provider_key(provider_id, api_key).await;
                self.emit_provider_patch(&patch_id).await;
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
                self.emit_active_session_patch().await;
            }
            ClientBody::SelectSession { session_id } => self.open_session(session_id).await,
            ClientBody::DeleteSession { session_id } => {
                // Cancel the stream first; the writer cascades the rows.
                self.drop_session_generations(&session_id);
                self.forget_own_tasks_of(&session_id).await;
                self.sync_pilot_status().await;
                self.clear_permissions_for_session(&session_id).await;
                self.clear_session_permissions(&session_id);
                let removed = session_id.clone();
                self.conv(ConvCmd::DeleteSession { id: session_id });
                self.emit_patch(AppPatch::SessionRemoved {
                    session_id: removed,
                })
                .await;
                self.emit_active_session_patch().await;
            }
            ClientBody::RenameSession { session_id, title } => {
                let patch_id = session_id.clone();
                self.rename_session(session_id, title);
                self.emit_session_updated_patch(&patch_id).await;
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
                self.sync_pilot_status().await;
            }
            ClientBody::SetQuotaSettings { settings } => self.set_quota_settings(settings).await,
            ClientBody::ContinueTurn { session_id } => self.continue_turn(session_id).await,
            ClientBody::SetSessionModel {
                session_id,
                provider_id,
                model_id,
                thinking_level,
            } => {
                let patch_id = session_id.clone();
                self.set_session_model(session_id, provider_id, model_id, thinking_level)
                    .await;
                self.emit_session_updated_patch(&patch_id).await;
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
        let value_json = format!("\"{}\"", mode.as_str());
        self.emit_setting_patch("appearance", value_json).await;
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
    }

    /// Load the persisted sectioned-mode controls once on cold start.
    pub(super) async fn load_sectioned_settings(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadSectionedSettings { reply });
        match receiver.await {
            Ok(Ok(settings)) => self.section.settings = settings.normalized(),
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
        let value_json = serde_json::to_string(&normalized).unwrap_or_default();
        if !value_json.is_empty() {
            self.conv(ConvCmd::SetMeta {
                key: "quota_settings".to_owned(),
                value: Some(value_json.clone()),
            });
            self.emit_setting_patch("quota_settings", value_json).await;
        }
    }

    /// Resume an interrupted turn through the normal send path, using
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
        let told = self.remote_models.get(&id);
        let told = told.filter(|models| !models.ids.is_empty());
        ProviderInfo {
            catalog_models: told.map_or_else(|| catalog_models(&id), |models| models.ids.clone()),
            model_names: told.map_or_else(Vec::new, |models| models.names.clone()),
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
        let cmd = WriterCmd::Conv(Box::new(ConvCmd::LoadApp { reply }));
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
        if self.writer_tx.send(WriterCmd::Conv(Box::new(cmd))).is_err() {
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

    /// Show another chat, or a new one when `session_id` is empty.
    pub(super) async fn open_session(&mut self, session_id: String) {
        // Staged chips belong to the chat they were picked in.
        self.draft_key = new_id("draft");
        if !self.attachments.is_empty() {
            self.attachments.clear();
            self.emit_attachments().await;
        }
        if !session_id.is_empty() {
            self.clear_notifications(&session_id);
        }
        self.select_session(session_id);
        self.emit_active_session_patch().await;
    }

    pub(super) fn select_session(&self, session_id: String) {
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
    pub(super) async fn display_name(&self, provider_id: &str) -> String {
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
        if !key.is_empty() {
            // This also tells the user right away when the key is wrong.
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
    let (pending_text_len, pending_thinking_len) = pending_delta_lens(&gen.pending_stream);
    message.content = flushed_prefix_len(&gen.content, pending_text_len).to_owned();
    message.thinking = flushed_prefix_len(&gen.thinking, pending_thinking_len).to_owned();
    message.status = MessageStatus::Streaming;
    let mut iterations = gen.trace_iterations.clone();
    if let Some(open) = &gen.trace_current {
        if !open.calls.is_empty() || !open.results.is_empty() || !open.thinking.trim().is_empty() {
            iterations.push(open.clone());
        }
    }
    if !gen.current_iter_thinking.trim().is_empty() {
        iterations.push(mesa_proto::ToolTraceIteration {
            text: String::new(),
            thinking: gen.current_iter_thinking.clone(),
            calls: Vec::new(),
            results: Vec::new(),
        });
    }
    let (flattened, thinking_steps) = mesa_proto::flatten_tool_trace_with_thinking(&iterations);
    if !flattened.is_empty() {
        message.tool_places = mesa_proto::tool_places(&iterations);
        message.tool_trace = flattened;
    }
    if !thinking_steps.is_empty() {
        message.thinking_steps = thinking_steps;
    }
}

/// Total unflushed `(text, thinking)` byte lengths queued in `pending_stream`.
fn pending_delta_lens(pending: &[PendingStreamChunk]) -> (usize, usize) {
    pending
        .iter()
        .fold((0, 0), |(text_len, thinking_len), chunk| match chunk {
            PendingStreamChunk::Delta { text, thinking } => {
                (text_len + text.len(), thinking_len + thinking.len())
            }
            PendingStreamChunk::Tool(_) => (text_len, thinking_len),
        })
}

/// Portion of a live turn already delivered as coalesced deltas.
fn flushed_prefix_len(full: &str, pending_len: usize) -> &str {
    let end = full.len().saturating_sub(pending_len);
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
        ChatMessage, MessageRole, MessageStatus, ToolCallDelta, ToolTraceCall, ToolTraceIteration,
        ToolTraceResult,
    };

    use super::{overlay_live_gen, LiveGen, PendingStreamChunk};

    fn live_gen() -> LiveGen {
        LiveGen {
            content: "flushed texttail".to_owned(),
            thinking: "flushed thought".to_owned(),
            pending_stream: vec![PendingStreamChunk::Delta {
                text: "tail".to_owned(),
                thinking: String::new(),
            }],
            trace_iterations: vec![ToolTraceIteration {
                text: "checking".to_owned(),
                thinking: String::new(),
                calls: vec![ToolTraceCall {
                    id: "c1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{}".to_owned(),
                    at: None,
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
                thinking: String::new(),
                calls: vec![ToolTraceCall {
                    id: "c2".to_owned(),
                    name: "grep_search".to_owned(),
                    arguments: "{}".to_owned(),
                    at: None,
                }],
                results: Vec::new(),
            }),
            dirty: true,
            ..LiveGen::new(
                0,
                "s1",
                "anthropic",
                "claude-test",
                tokio_util::sync::CancellationToken::new(),
            )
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
            thinking_steps: Vec::new(),
            tool_places: Vec::new(),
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
