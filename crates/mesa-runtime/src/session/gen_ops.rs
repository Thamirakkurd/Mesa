//! Generation commands: spawn, coalesce, checkpoint and finalize assistant turns.
//!
//! Network work is delegated to spawned [`run_generation`] tasks. The actor only
//! accumulates deltas, flushes them on the shared ~33 ms tick and writes the
//! terminal row to SQLite through the FIFO writer thread.

use mesa_core::{
    new_id, now_ms, Billing, MessageFinal, ReplayIteration, ReplayMessage, UsageEvent,
};
use mesa_proto::{
    is_chat_provider, is_harness_provider, ChatMessage, DaemonBody, HarnessId, MessageRole,
    MessageStatus, MessageUsage, SessionSummary, StreamDelta, StreamFinished, TableSeatDelta,
    ThinkingLevel, ToolCallDelta, ToolTraceCall, ToolTraceIteration, ToolTraceResult,
};
#[cfg(test)]
use std::sync::atomic::Ordering;

use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::turn_target::{capture, Mismatch, TurnTarget};
use super::{checkpoint_ops::TurnEnding, LiveGen, PendingStreamChunk, Session};
use crate::config::{GEN_CHECKPOINT, HISTORY_LIMIT, MAX_USER_TEXT_BYTES};
use crate::conv_writer::{ConvCmd, GenerationContext, ReplayMode, StoredHistory};
use crate::generation::{
    build_client, collect_workspace_context, render_workspace_block, run_generation, GenEvent,
    GenEventKind, GenerationJob,
};
use crate::provider::tool_loop::append_tool_turns;
use crate::provider::{
    compact_history, is_prompt_turn, normalize_turns, older_history_recap, ChatTurn,
    GenerationRequest, McpToolDef, ParsedToolCall, ToolResultData, ToolSet, ToolWorkspace,
};

/// Seat and Chair labels for one flush, keyed by generation id: run id, seat
/// index, label and round.
type SeatMeta = std::collections::HashMap<String, (String, u32, String, u32)>;

/// Result of one session-row lookup; a failed read is not a missing chat.
pub(super) enum SessionLookup {
    Found(Box<SessionSummary>),
    Missing,
    Failed,
}

/// Identity and cancellation handle returned when inserting a live turn.
pub(super) struct LiveGenHandle {
    pub(super) generation_id: u64,
    pub(super) token: CancellationToken,
}

impl Session {
    /// Begin one assistant turn, auto-creating a session when needed.
    pub(super) async fn on_send_user_message(
        &mut self,
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking: ThinkingLevel,
    ) {
        self.on_send_user_message_with_arm(session_id, text, provider_id, model_id, thinking, true)
            .await;
    }

    /// Begin one assistant turn, only re-arming a stopped CLI pilot bridge
    /// when `allow_pilot_arm` is true (direct user-initiated sends, never
    /// queued drains or `QueueUserMessage`).
    pub(super) async fn on_send_user_message_with_arm(
        &mut self,
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking: ThinkingLevel,
        allow_pilot_arm: bool,
    ) {
        let Some(target) = self.capture_or_notice(&session_id).await else {
            // Nothing was sent: hand any claimed chips back to the composer.
            let held = std::mem::take(&mut self.pending_turn_attachments);
            self.attachments.extend(held);
            self.emit_attachments().await;
            return;
        };
        self.send_with_target(
            session_id,
            text,
            provider_id,
            model_id,
            thinking,
            allow_pilot_arm,
            target,
        )
        .await;
    }

    /// Begin one assistant turn bound to `target`: the project root, draft
    /// activation, tool root, CLI cwd, attachment paths and checkpoint all
    /// come from this one validated value, never from the live active
    /// project.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_with_target(
        &mut self,
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking: ThinkingLevel,
        allow_pilot_arm: bool,
        target: TurnTarget,
    ) {
        if !valid_send(&text, &provider_id) {
            self.restore_pending_attachments().await;
            return;
        }
        let Some(session_id) = self
            .resolve_session_in(
                &session_id,
                &text,
                &provider_id,
                &model_id,
                thinking,
                target.project_id.clone(),
            )
            .await
        else {
            // Nothing was sent: the claimed chips go back to the composer.
            self.restore_pending_attachments().await;
            return;
        };
        self.send_resolved(
            session_id,
            text,
            provider_id,
            model_id,
            thinking,
            allow_pilot_arm,
            target,
        )
        .await;
    }

    /// Continue a send whose session was already resolved and validated.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_resolved(
        &mut self,
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking: ThinkingLevel,
        allow_pilot_arm: bool,
        mut target: TurnTarget,
    ) {
        target.session_id = session_id.clone();
        if self.session_busy(&session_id) {
            self.enqueue_current(session_id, text, provider_id, model_id, thinking, target)
                .await;
            return;
        }
        let assistant_id = self.insert_turns(&session_id, &text).await;
        if is_harness_provider(&provider_id) {
            self.on_send_harness_message(
                &session_id,
                &assistant_id,
                &provider_id,
                &model_id,
                thinking,
                &text,
                allow_pilot_arm,
                &target,
            )
            .await;
            return;
        }
        let (mut turns, base_url, display_name) =
            self.context(&session_id, &provider_id, &assistant_id).await;
        if mesa_proto::provider_needs_api_key(&provider_id)
            && !self.shared.has_provider_key(&provider_id)
        {
            let error =
                format!("No API key set for {display_name}. Open Providers & Models to add a key.");
            self.pending_turn_attachments.clear();
            // No live generation exists yet, so finalize the placeholder directly.
            self.fail_without_key(&assistant_id, &session_id, error)
                .await;
            return;
        }
        let api_key = self.shared.provider_key(&provider_id).unwrap_or_default();
        // Direct API models cannot see the guest filesystem, so outside
        // General a leading system turn carries the workspace snapshot
        // (Anthropic `system`, OpenAI system message, Gemini instructions)
        // and the same project enables the confined PRoot tool loop: an
        // attached workspace always offers tools in Single API mode.
        let workspace_turn = self.workspace_turn_context_for(&target).await;
        let mut tool_set = None;
        let mut tool_workspace = None;
        if let Some(turn_context) = &workspace_turn {
            turns.insert(
                0,
                ChatTurn::new(MessageRole::System, turn_context.block.clone()),
            );
            let launcher = self.shared.launcher();
            // Without a guest launcher every tool call would fail; offer
            // no tools at all (the workspace system block still applies).
            if launcher.is_some() {
                tool_set = Some(self.api_tool_set(turn_context.pilot_enabled, &assistant_id));
            }
            tool_workspace = Some(ToolWorkspace {
                workspace: self.shared.workspace_root(),
                root_path: turn_context.root_path.clone(),
                launcher,
                extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
            });
        }
        // The (provider_id, model_id) from the frame are authoritative:
        // `resolve_session` already queued UpdateSessionModel before dispatch,
        // so the session row and the dispatched request use the same pair.
        let request = GenerationRequest {
            provider_id,
            base_url,
            api_key,
            model: model_id,
            thinking,
            turns,
            session_id: session_id.clone(),
            extra_headers: Vec::new(),
            attachments: std::mem::take(&mut self.pending_turn_attachments),
            tool_set,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: self.quota_settings.clone(),
        };
        self.spawn_generation(&assistant_id, &session_id, request, tool_workspace, &target)
            .await;
    }

    /// Finalize the placeholder when no key is configured and no task was spawned.
    pub(super) async fn fail_without_key(
        &mut self,
        assistant_id: &str,
        session_id: &str,
        error: String,
    ) {
        self.conv(ConvCmd::FinalizeMessage(MessageFinal {
            id: assistant_id.to_owned(),
            content: String::new(),
            thinking: String::new(),
            status: MessageStatus::Error,
            error_text: Some(error.clone()),
            input_tokens: None,
            output_tokens: None,
            tool_trace: String::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
            at_ms: now_ms(),
        }));
        self.emit(DaemonBody::StreamFinished(StreamFinished {
            session_id: session_id.to_owned(),
            message_id: assistant_id.to_owned(),
            status: MessageStatus::Error,
            error_text: Some(error),
            input_tokens: None,
            output_tokens: None,
            capped: false,
            cached_input_tokens: None,
            thinking_tokens: None,
            vision_images: None,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        }))
        .await;
        self.drain_session(session_id).await;
    }

    /// Find or create the session for a caller that names no project: only a
    /// new chat (empty id) in the active project is ever created.
    pub(super) async fn resolve_session(
        &mut self,
        session_id: &str,
        text: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
    ) -> Option<String> {
        let Ok(project_id) = self.active_project_lookup().await else {
            self.emit_target_gone(&Mismatch::LookupFailed).await;
            return None;
        };
        self.resolve_session_in(
            session_id,
            text,
            provider_id,
            model_id,
            thinking,
            project_id,
        )
        .await
    }

    /// Find or create the session a user turn belongs to, selecting it.
    ///
    /// An empty id is an intentional new chat, created in `project_id`. A
    /// non-empty id must name an existing chat stored with that same project;
    /// a deleted chat, a chat of another project or a failed lookup yields
    /// `None` (with a notice) and never creates a replacement chat.
    pub(super) async fn resolve_session_in(
        &mut self,
        session_id: &str,
        text: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
        project_id: Option<String>,
    ) -> Option<String> {
        let existing = match self.lookup_existing(session_id).await {
            Ok(existing) => existing,
            Err(reason) => {
                self.emit_target_gone(&reason).await;
                return None;
            }
        };
        match self
            .apply_session(existing, text, provider_id, model_id, thinking, project_id)
            .await
        {
            Ok(id) => Some(id),
            Err(reason) => {
                self.emit_target_gone(&reason).await;
                None
            }
        }
    }

    /// Look up the named chat without side effects or notices. An empty id is
    /// an intentional new chat (`Ok(None)`).
    pub(super) async fn lookup_existing(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionSummary>, Mismatch> {
        if session_id.trim().is_empty() {
            return Ok(None);
        }
        match self.lookup_session(session_id).await {
            SessionLookup::Found(session) => Ok(Some(*session)),
            SessionLookup::Missing => Err(Mismatch::SessionDeleted),
            SessionLookup::Failed => Err(Mismatch::LookupFailed),
        }
    }

    /// Create the new chat or update the existing one's model. Refuses a chat
    /// stored under another project; never emits a notice itself.
    pub(super) async fn apply_session(
        &mut self,
        existing: Option<SessionSummary>,
        text: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
        project_id: Option<String>,
    ) -> Result<String, Mismatch> {
        let Some(session) = existing else {
            let at_ms = now_ms();
            let session = SessionSummary {
                id: new_id("ses"),
                title: snippet(text),
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
                thinking_level: thinking,
                created_at_ms: at_ms,
                updated_at_ms: at_ms,
                project_id,
            };
            let id = session.id.clone();
            self.conv(ConvCmd::CreateSession(session));
            self.conv(ConvCmd::SetActiveSession(Some(id.clone())));
            self.send_app_snapshot().await;
            return Ok(id);
        };
        if session.project_id != project_id {
            return Err(Mismatch::SessionOtherProject);
        }
        let at_ms = now_ms();
        self.conv(ConvCmd::UpdateSessionModel {
            id: session.id.clone(),
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
            thinking,
            at_ms,
        });
        if session.title == "New chat" {
            self.conv(ConvCmd::RenameSession {
                id: session.id.clone(),
                title: snippet(text),
                at_ms,
            });
        }
        Ok(session.id)
    }

    /// Persist the user turn and its empty streaming assistant placeholder.
    ///
    /// The user bubble carries the sent attachments' names as inert chips;
    /// the pending set is copied (not taken) because the harness/API paths
    /// still own consuming the staged files for this turn.
    async fn insert_turns(&self, session_id: &str, text: &str) -> String {
        let at_ms = now_ms();
        let user = ChatMessage {
            id: new_id("msg"),
            session_id: session_id.to_owned(),
            role: MessageRole::User,
            content: text.to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: at_ms,
            attachment_names: self
                .pending_turn_attachments
                .iter()
                .map(|row| row.name.clone())
                .collect(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        };
        let assistant_id = new_id("msg");
        let assistant = ChatMessage {
            id: assistant_id.clone(),
            session_id: session_id.to_owned(),
            role: MessageRole::Assistant,
            content: String::new(),
            thinking: String::new(),
            status: MessageStatus::Streaming,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: at_ms,
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        };
        self.conv(ConvCmd::InsertMessage(user.clone()));
        self.conv(ConvCmd::InsertMessage(assistant.clone()));
        self.emit(DaemonBody::MessageCreated(user)).await;
        self.emit(DaemonBody::MessageCreated(assistant)).await;
        assistant_id
    }

    /// Build the prompt plus the non-secret provider metadata for one turn.
    async fn context(
        &self,
        session_id: &str,
        provider_id: &str,
        assistant_id: &str,
    ) -> (Vec<ChatTurn>, String, String) {
        let GenerationContext {
            history,
            stored,
            provider,
            skills,
        } = self
            .load_stored_generation_context(session_id, provider_id)
            .await;
        // Include recent Orchestrator runs in this session so switching from
        // Orchestrator back to Single API mode retains full context.
        let runs = self.load_session_runs(session_id).await;
        let run_handoff = super::handoff::format_chat_handoff(&[], &runs, None, None);
        let handoff =
            (!run_handoff.is_empty()).then(|| ChatTurn::new(MessageRole::System, run_handoff));
        let turns = window_turns(
            stored,
            history,
            assistant_id,
            handoff,
            |prompt| self.skill_prompt(prompt, &skills),
            &self.quota_settings,
        );
        let provider = provider.unwrap_or_default();
        let display = if provider.display_name.trim().is_empty() {
            provider_id.to_owned()
        } else {
            provider.display_name
        };
        (turns, provider.base_url, display)
    }

    /// Workspace snapshot plus tool-loop inputs for one API turn, outside
    /// `General`. `pilot_enabled` mirrors the registry row only; the live
    /// Shizuku connection is checked again in [`Self::api_tool_set`].
    pub(super) async fn workspace_turn_context(&self) -> Option<WorkspaceTurn> {
        let world = self.target_world("").await;
        let target = capture("", &world).ok()?;
        self.workspace_turn_context_for(&target).await
    }

    /// Same as [`Self::workspace_turn_context`] for an already validated
    /// target: the project, draft root and tool root come only from it.
    pub(super) async fn workspace_turn_context_for(
        &self,
        target: &TurnTarget,
    ) -> Option<WorkspaceTurn> {
        let project_id = target.project_id.clone()?;
        let data = self.load_app_data().await?;
        let pilot_enabled = data
            .mcp_servers
            .iter()
            .any(|server| server.is_pilot() && server.enabled);
        let project = data
            .projects
            .into_iter()
            .find(|project| project.id == project_id)?;
        let root_path = target.tool_root()?;
        let launcher = self.shared.launcher();
        let ctx =
            collect_workspace_context(launcher.as_ref(), &self.shared.workspace_root(), &project)
                .await?;
        // Pilot CI tools default to this project's origin remote; the
        // contract rides along when pilot is enabled or GitHub connected.
        self.shared.pilot().set_default_repo(&ctx.remote);
        let github_connected = self.shared.has_provider_key("git_pat");
        let mut block = render_workspace_block(&ctx, pilot_enabled, github_connected);
        if target.draft.is_some() {
            let fw = self
                .ui_draft
                .active
                .as_ref()
                .map(|d| d.framework.label())
                .unwrap_or("UI");
            block.push_str(&format!(
                "\n\n[Draft UI mode active]\n\
                 - You are editing an isolated UI draft in /workspace/{root_path} (framework: {fw}).\n\
                 - Focus on UI changes only; the preview updates automatically.\n\
                 - Never edit Mesa's preview harness files listed in .mesa-harness.json.\n\
                 - Call `draft_status` to check build errors and current revision cheaply."
            ));
        }
        Some(WorkspaceTurn {
            block,
            root_path,
            pilot_enabled,
        })
    }

    /// Tools offered to one API turn in a project.
    ///
    /// The Orchestrator Read-only safety switch gates mutating tools
    /// exactly like the harness path; `mesa-pilot` MCP tools join only
    /// when the registry enables the row AND Shizuku is connected now.
    fn api_tool_set(&self, pilot_enabled: bool, gen_tag: &str) -> ToolSet {
        let read_only = self.section.settings.enabled && self.section.settings.read_only;
        let mut set = if read_only {
            ToolSet::read_only()
        } else {
            ToolSet::writable()
        };
        set.tool_output_cap_bytes = self.quota_settings.tool_output_cap_bytes as usize;
        set.gen_tag = Some(gen_tag.to_owned());
        if pilot_enabled && self.shared.pilot().status().state.connected() {
            set.mcp = pilot_mcp_defs();
        }
        set
    }

    /// Insert live state and return the generation id + cancellation token
    /// shared with the spawned task.
    ///
    /// This is the one insertion point for API generations, harness runs,
    /// section jobs and table seats, so a fresh id also takes the host
    /// foreground keep-alive here; `finalize_gen` (or
    /// `drop_session_generations`) releases it exactly once. Re-inserting
    /// an already-live id replaces the state, cancels the replaced token,
    /// allocates a fresh `generation_id`, and keeps the single slot.
    pub(super) fn insert_live_gen(
        &mut self,
        message_id: &str,
        session_id: &str,
        provider_id: &str,
        model_id: &str,
    ) -> LiveGenHandle {
        self.next_gen_id = self.next_gen_id.wrapping_add(1).max(1);
        let generation_id = self.next_gen_id;
        let token = CancellationToken::new();
        let gen = LiveGen {
            generation_id,
            session_id: session_id.to_owned(),
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
            prompt_hint: String::new(),
            checkpoint: None,
            target: None,
            section_run_id: None,
            section_attempt: 0,
            table_run_id: None,
            content: String::new(),
            thinking: String::new(),
            current_iter_thinking: String::new(),
            tool_since_text: false,
            pending_stream: Vec::new(),
            completed_tool_calls: Vec::new(),
            trace_iterations: Vec::new(),
            trace_current: None,
            tool_capped: false,
            pilot_left_mesa: false,
            token: token.clone(),
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            last_checkpoint: Instant::now(),
            last_progress: Instant::now(),
            started_tools: std::collections::HashSet::new(),
            dirty: false,
        };
        let already_live = self.gens.contains_key(message_id);
        if let Some(prev) = self.gens.insert(message_id.to_owned(), gen) {
            prev.token.cancel();
            // The replaced generation can never act again; only its own
            // generation id is forgotten, so the replacement is untouched.
            let pilot = self.shared.pilot();
            pilot.release_owner(message_id, prev.generation_id);
            pilot.release_harness(message_id, prev.generation_id);
        }
        if !already_live {
            self.keepalive_begin();
        }
        LiveGenHandle {
            generation_id,
            token,
        }
    }

    /// Pin a local-GGUF request to the loopback `llama-server`: load the
    /// resolved model file, refresh the idle timer and return the
    /// auto-start handle the generation task must ensure before its first
    /// stream. Remote providers pass through untouched (`None`).
    pub(super) fn prepare_local_llm(
        &mut self,
        request: &mut GenerationRequest,
    ) -> Option<crate::local_llm::LocalLlmEnsure> {
        if request.provider_id != mesa_proto::LOCAL_GGUF_PROVIDER_ID {
            return None;
        }
        request.base_url = mesa_proto::LOCAL_LLM_BASE_URL.to_owned();
        request.api_key.clear();
        request.extra_headers.clear();
        let model_file = self
            .resolve_local_model(&request.model)
            .unwrap_or_else(|| request.model.clone());
        request.model = model_file.clone();
        self.touch_local_llm();
        self.local_llm_ensure(model_file)
    }

    /// Insert live state and spawn the cancellable HTTP task.
    async fn spawn_generation(
        &mut self,
        message_id: &str,
        session_id: &str,
        mut request: GenerationRequest,
        tool_workspace: Option<ToolWorkspace>,
        target: &TurnTarget,
    ) {
        let local_llm = self.prepare_local_llm(&mut request);
        let hint = request
            .turns
            .iter()
            .rev()
            .find(|turn| turn.role == MessageRole::User)
            .map_or(String::new(), |turn| turn.content.clone());
        let checkpoint = self.begin_checkpoint(message_id, target).await;
        let vision_images = request
            .attachments
            .iter()
            .filter(|item| {
                item.kind == crate::attachments::AttachmentKind::Image
                    || item.kind == crate::attachments::AttachmentKind::Screenshot
            })
            .count() as u32;
        let handle =
            self.insert_live_gen(message_id, session_id, &request.provider_id, &request.model);
        if let Some(gen) = self.gens.get_mut(message_id) {
            gen.prompt_hint = hint;
            gen.checkpoint = checkpoint;
            gen.target = Some(target.clone());
            gen.vision_images = vision_images;
        }
        // MCP execution needs the live pilot service; the schemas were only
        // offered when Shizuku was connected at dispatch time.
        let pilot = tool_workspace.as_ref().map(|_| self.shared.pilot());
        let job = GenerationJob {
            message_id: message_id.to_owned(),
            generation_id: handle.generation_id,
            request,
            client: self.http_client(),
            token: handle.token,
            events: self.gen_tx.clone(),
            tool_workspace,
            pilot,
            local_llm,
            unattended: false,
        };
        tokio::spawn(run_generation(job));
    }

    /// Cancel every generation belonging to one session; finalization follows.
    pub(super) fn on_cancel_generation(&self, session_id: &str) {
        for gen in self
            .gens
            .values()
            .filter(|gen| gen.session_id == session_id)
        {
            gen.token.cancel();
        }
    }

    /// Drop a deleted session's live turns without finalizing cascaded rows.
    pub(super) fn drop_session_generations(&mut self, session_id: &str) {
        let ids: Vec<String> = self
            .gens
            .iter()
            .filter(|(_, gen)| gen.session_id == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(gen) = self.gens.remove(&id) {
                gen.token.cancel();
                let pilot = self.shared.pilot();
                pilot.release_owner(&id, gen.generation_id);
                pilot.release_harness(&id, gen.generation_id);
                // Dropped turns never reach `finalize_gen`; release their
                // keep-alive slot here so the count cannot leak.
                self.keepalive_end();
            }
        }
    }

    /// Apply one generation task event to live state and finalize on `Finished`.
    pub(super) async fn on_gen_event(&mut self, ev: GenEvent) {
        let GenEvent {
            message_id,
            generation_id,
            kind,
        } = ev;
        let mut cli_session = None;
        let mut tool_call_event = false;
        let mut cli_started = false;
        let mut compaction_notice = None;
        let finished = match self.gens.get_mut(&message_id) {
            None => return,
            Some(gen) if gen.generation_id != generation_id => {
                log::debug!(
                    "ignoring stale generation event: id={message_id} \
                     event_gen={generation_id} live_gen={}",
                    gen.generation_id
                );
                return;
            }
            Some(gen) => match kind {
                GenEventKind::Delta { mut text, thinking } => {
                    if !text.is_empty() {
                        if std::mem::take(&mut gen.tool_since_text) {
                            text = paragraph_break(&gen.content, text);
                        }
                        gen.content.push_str(&text);
                    }
                    if !thinking.is_empty() {
                        gen.thinking.push_str(&thinking);
                        gen.current_iter_thinking.push_str(&thinking);
                    }
                    if !text.is_empty() || !thinking.is_empty() {
                        gen.last_progress = Instant::now();
                        push_pending_delta(&mut gen.pending_stream, text, thinking);
                    }
                    gen.dirty = true;
                    None
                }
                GenEventKind::ToolCall(delta) => {
                    tool_call_event = true;
                    gen.tool_since_text = true;
                    if note_tool_progress(gen, &delta) {
                        gen.last_progress = Instant::now();
                    }
                    record_trace_tool_call(gen, &delta);
                    if delta.result.is_some() {
                        gen.completed_tool_calls.push(delta.clone());
                    }
                    gen.pending_stream.push(PendingStreamChunk::Tool(delta));
                    gen.dirty = true;
                    None
                }
                GenEventKind::IterationText(text) => {
                    gen.last_progress = Instant::now();
                    begin_trace_iteration(gen, text);
                    None
                }
                GenEventKind::Capped => {
                    gen.tool_capped = true;
                    None
                }
                GenEventKind::Compacted(text) => {
                    // Only the live generation reaches here (stale events
                    // returned above), and the engine sends this at most once.
                    compaction_notice = Some(text);
                    None
                }
                GenEventKind::Started => {
                    // Only the live generation reaches here: a stale or
                    // replaced one was dropped above.
                    cli_started = true;
                    None
                }
                GenEventKind::Usage {
                    input_tokens,
                    output_tokens,
                    cached_input_tokens,
                    thinking_tokens,
                } => {
                    accumulate_usage(
                        gen,
                        input_tokens,
                        output_tokens,
                        cached_input_tokens,
                        thinking_tokens,
                    );
                    None
                }
                GenEventKind::CliSession(cli_id) => {
                    cli_session = Some((
                        gen.session_id.clone(),
                        gen.provider_id.clone(),
                        cli_id,
                        gen.section_run_id.is_some() || gen.table_run_id.is_some(),
                    ));
                    None
                }
                GenEventKind::Finished { status, error_text } => {
                    Some((status, error_text, gen.provider_id.clone()))
                }
            },
        };
        if let Some((session_id, provider_id, cli_id, is_section)) = cli_session {
            // A section's CLI id must never overwrite the chat's `--resume` id:
            // every section is a blind, isolated subagent with no shared history.
            if !is_section {
                if let Some(harness) = HarnessId::parse(&provider_id) {
                    self.conv(ConvCmd::SetHarnessSession {
                        session_id,
                        harness: harness.as_str().to_owned(),
                        cli_session_id: cli_id,
                    });
                }
            }
        }
        if cli_started {
            // The CLI itself is running (the run task proved it: a direct
            // spawn, or for a guest launch the CLI's own init record or its
            // MCP child's token acknowledgement): this explicitly requested,
            // still-live, unstopped run may reopen a stopped bridge. The
            // service re-validates id, generation, cancellation, Stop state
            // and unretired stopped runs under its own lock.
            self.shared
                .pilot()
                .confirm_harness_started(&message_id, generation_id);
        }
        if let Some(text) = compaction_notice {
            // A status notice, not assistant text: the transcript is untouched.
            self.emit_notice("composer", true, text).await;
        }
        if tool_call_event {
            self.sync_pilot_status().await;
        }
        if let Some((status, error_text, provider_id)) = finished {
            if let Some(harness) = error_text
                .as_deref()
                .and_then(mesa_proto::auth_required_harness)
            {
                self.mark_harness_auth_required(harness).await;
            }
            if status == MessageStatus::Complete {
                if let Some(harness) = HarnessId::parse(&provider_id) {
                    self.mark_harness_verified(harness).await;
                }
            }
            self.finalize_gen(&message_id, status, error_text).await;
        }
    }

    /// Seat and Chair labels keyed by generation id, for table output only.
    fn table_seat_meta(&self) -> SeatMeta {
        #[cfg(test)]
        self.probe.seat_map_builds.fetch_add(1, Ordering::SeqCst);
        let mut seat_meta = SeatMeta::new();
        for (run_id, run) in &self.table.runs {
            for seat in &run.seats {
                seat_meta.insert(
                    seat.id.clone(),
                    (
                        run_id.clone(),
                        seat.seat_index,
                        seat.label.clone(),
                        seat.round,
                    ),
                );
            }
        }
        for (run_id, ctx) in &self.table.contexts {
            if let Some(chair_id) = &ctx.chair_gen_id {
                let index = self
                    .table
                    .runs
                    .get(run_id)
                    .map_or(0, |run| run.seats.len() as u32);
                seat_meta.insert(
                    chair_id.clone(),
                    (run_id.clone(), index, "Chair".to_owned(), 3),
                );
            }
        }
        seat_meta
    }

    /// Coalesce pending deltas at ~30 Hz and checkpoint text into SQLite.
    pub(super) async fn flush_generations(&mut self) {
        // Idle chat ticks are the common case: with no queued output and no
        // checkpoint due, skip the seat map and the sweep entirely.
        if !self.gens.values().any(gen_needs_flush) {
            return;
        }
        // Table seats and the Chair stream as `TableSeatDelta`, never as chat
        // `StreamDelta`: look their labels up before the mutable gen sweep.
        let seat_meta = if self.gens.values().any(seat_output_pending) {
            self.table_seat_meta()
        } else {
            SeatMeta::new()
        };
        let mut frames: Vec<DaemonBody> = Vec::new();
        let mut progress: Vec<(String, String, String)> = Vec::new();
        for (id, gen) in self.gens.iter_mut() {
            if gen.table_run_id.is_some() {
                frames.extend(table_seat_frame(id, gen, &seat_meta));
                continue;
            }
            for chunk in std::mem::take(&mut gen.pending_stream) {
                if let Some(delta) = stream_delta_from_chunk(&gen.session_id, id, chunk) {
                    frames.push(DaemonBody::StreamDelta(delta));
                }
            }
            if gen.dirty && gen.last_checkpoint.elapsed() >= GEN_CHECKPOINT {
                gen.last_checkpoint = Instant::now();
                gen.dirty = false;
                progress.push((id.clone(), gen.content.clone(), gen.thinking.clone()));
            }
        }
        for frame in frames {
            self.emit(frame).await;
        }
        for (id, content, thinking) in progress {
            self.conv(ConvCmd::MessageProgress {
                id,
                content,
                thinking,
            });
        }
    }

    /// Cancel and finalize every live turn on actor shutdown.
    pub(super) async fn finalize_all_generations_cancelled(&mut self) {
        // Shutdown must not drain the visible queue into new generations.
        self.book.clear();
        let ids: Vec<String> = self.gens.keys().cloned().collect();
        for id in ids {
            if let Some(gen) = self.gens.get(&id) {
                gen.token.cancel();
            }
            self.finalize_gen(&id, MessageStatus::Cancelled, None).await;
        }
    }

    /// Price one finished turn and append its `usage_events` row when any
    /// token accounting exists. Returns `(cost_micro_usd, billing)` for the
    /// chat finalize path (message row + wire frames); the dollar cost is
    /// only ever nonzero for metered API billing.
    fn record_gen_usage(&self, gen: &LiveGen, message_id: &str) -> (u64, String) {
        let input = u64::from(gen.input_tokens.unwrap_or(0));
        let cached = u64::from(gen.cached_input_tokens);
        let output = u64::from(gen.output_tokens.unwrap_or(0));
        let thinking = u64::from(gen.thinking_tokens);
        let vision = u64::from(gen.vision_images);
        let harness = HarnessId::parse(&gen.provider_id)
            .map(|id| id.as_str().to_owned())
            .unwrap_or_else(|| "api".to_owned());
        // Metered usage without a known price is recorded as unpriced: its
        // cost is unknown, never a zero-rate estimate. OpenCode `:free` names
        // are not free proof, so they land here unless an override prices them.
        let overrides = Some(self.pricing_overrides.as_str());
        let billing =
            mesa_core::final_billing(&gen.provider_id, &harness, &gen.model_id, overrides);
        let cost = if billing == Billing::Metered {
            let rates = mesa_core::rates_for(&gen.model_id, Some(&self.pricing_overrides));
            mesa_core::cost_micro(&rates, input, cached, output)
        } else {
            0
        };
        if input + cached + output + thinking + vision > 0 {
            self.conv(ConvCmd::RecordUsage(UsageEvent {
                message_id: message_id.to_owned(),
                session_id: gen.session_id.clone(),
                provider_id: gen.provider_id.clone(),
                model_id: gen.model_id.clone(),
                harness,
                input_tokens: input,
                cached_input_tokens: cached,
                output_tokens: output,
                thinking_tokens: thinking,
                vision_images: vision,
                cost_micro_usd: cost,
                billing,
                created_at_ms: now_ms(),
            }));
        }
        (cost, billing.as_str().to_owned())
    }

    /// Whether any other live generation still belongs to the grouped
    /// run `run_key` (a Table run when `table`, a sectioned run else).
    fn group_run_open(&self, run_key: &str, table: bool) -> bool {
        self.gens.values().any(|other| {
            let held = if table {
                other.table_run_id.as_deref()
            } else {
                other.section_run_id.as_deref()
            };
            held == Some(run_key)
        })
    }

    /// Remove one live turn, flush its tail, persist and announce the status.
    pub(super) async fn finalize_gen(
        &mut self,
        message_id: &str,
        status: MessageStatus,
        error_text: Option<String>,
    ) {
        let Some(mut gen) = self.gens.remove(message_id) else {
            return;
        };
        // The request is over: forget its pilot ownership. A request the
        // user stopped must not bring the user back automatically.
        let pilot = self.shared.pilot();
        let owner_stopped = pilot.release_owner(message_id, gen.generation_id);
        let harness_stopped = pilot.release_harness(message_id, gen.generation_id);
        let user_stopped = owner_stopped || harness_stopped;
        // Captured before the live state is consumed: it alone decides
        // whether this turn may auto-commit.
        let ending = TurnEnding {
            status,
            errored: error_text.is_some(),
            cancelled: gen.token.is_cancelled(),
            stopped: user_stopped,
            capped: gen.tool_capped,
        };
        // Every ending path (complete / error / Stop) drops this turn's
        // pending prompts; the blocked run already unwound by now.
        self.clear_permissions_for_message(message_id).await;
        let session_id = gen.session_id.clone();
        let hint = gen.prompt_hint.clone();
        let checkpoint = gen.checkpoint.clone();
        let section_run = gen.section_run_id.clone();
        let table_run = gen.table_run_id.clone();
        // The turn's own left-Mesa record; the service-side tagged /
        // untagged records are consumed inside `begin_auto_return`.
        let pilot_left = gen.pilot_left_mesa;
        // The shared untagged slot belongs to a live harness turn; this
        // (already removed) turn may only take it when no *other* live
        // generation is a harness run.
        let other_untagged_live = self.gens.iter().any(|(other_id, other)| {
            other_id != message_id && HarnessId::parse(&other.provider_id).is_some()
        });
        // Telemetry for every branch (chat finalize replays the returned
        // `(cost, billing)` on the message row and the wire frames).
        let (usage_cost, usage_billing) = self.record_gen_usage(&gen, message_id);
        // A background turn cannot show its result in the UI until resume.
        // Only chat turns notify here: sections and seats are part of a run
        // whose terminal finalizer posts exactly one summary instead.
        if section_run.is_none()
            && table_run.is_none()
            && status != MessageStatus::Cancelled
            && !self.shared.host_status().ui_foreground
        {
            let body = match status {
                MessageStatus::Complete => "Reply ready",
                _ => "Generation failed",
            };
            self.post_notification("Mesa", body).await;
        }
        if let Some(run_id) = table_run {
            let run_key = run_id.clone();
            // The live flush never sees this generation again, so its queued
            // tail goes out before the seat settles and the run advances.
            self.flush_table_seat_tail(message_id, &mut gen).await;
            let output = section_output(&gen);
            self.finish_table_seat(&run_id, message_id, status, error_text, output)
                .await;
            // Only the last finishing seat brings the user back; a pending
            // return holds the session and this seat's slot until it completes.
            let mut held = false;
            if !self.group_run_open(&run_key, true) {
                held = self.begin_auto_return(
                    &session_id,
                    None,
                    pilot_left,
                    other_untagged_live,
                    user_stopped,
                );
            }
            // Each seat holds its own keep-alive slot, released at its own
            // finalize even while sibling seats keep the host active. A queued
            // chat turn is drained BEFORE that slot drops, so it acquires its
            // own slot first.
            self.release_turn(&session_id, held).await;
            return;
        }
        if let Some(run_id) = section_run {
            let run_key = run_id.clone();
            let output = section_output(&gen);
            let finish = super::orchestrator::SectionFinish {
                raw: gen.content.clone(),
                tools_used: gen.completed_tool_calls.len(),
                attempt: gen.section_attempt,
                cancelled: gen.token.is_cancelled(),
                provider_id: gen.provider_id.clone(),
                model_id: gen.model_id.clone(),
            };
            self.finish_section(&run_id, message_id, status, error_text, output, finish)
                .await;
            // Only the last finishing section brings the user back; a pending
            // return holds the session and this section's slot until it completes.
            let mut held = false;
            if !self.group_run_open(&run_key, false) {
                held = self.begin_auto_return(
                    &session_id,
                    None,
                    pilot_left,
                    other_untagged_live,
                    user_stopped,
                );
            }
            // Each section holds its own keep-alive slot, released at its own
            // finalize even while sibling sections keep the host active. A
            // queued chat turn is drained BEFORE that slot drops.
            self.release_turn(&session_id, held).await;
            return;
        }
        // Tool calls persist as the structured trace (below), never as
        // thinking text: cold-start replay renders them as pills and the
        // next turn expands them back into tool turns. Built before the
        // pending fields move out of `gen`; the deltas only reach the UI.
        let git_token = self.shared.provider_key("git_pat");
        let tool_trace = finish_trace_json(&gen, git_token.as_deref());
        // A turn the assistant handed over reports back what it really did.
        let delegated = self
            .assistant_delegated(message_id)
            .then(|| (gen.completed_tool_calls.clone(), gen.content.clone()));
        let thinking = gen.thinking;
        self.flush_pending_stream(&session_id, message_id, gen.pending_stream)
            .await;
        self.conv(ConvCmd::FinalizeMessage(MessageFinal {
            id: message_id.to_owned(),
            content: gen.content,
            thinking,
            status,
            error_text: error_text.clone(),
            input_tokens: gen.input_tokens,
            output_tokens: gen.output_tokens,
            tool_trace,
            cached_input_tokens: gen.cached_input_tokens,
            thinking_tokens: gen.thinking_tokens,
            vision_images: gen.vision_images,
            usage_cost_micro_usd: usage_cost,
            usage_billing: usage_billing.clone(),
            at_ms: now_ms(),
        }));
        self.emit(DaemonBody::StreamFinished(StreamFinished {
            session_id: session_id.clone(),
            message_id: message_id.to_owned(),
            status,
            error_text: error_text.clone(),
            input_tokens: gen.input_tokens,
            output_tokens: gen.output_tokens,
            capped: gen.tool_capped,
            cached_input_tokens: Some(gen.cached_input_tokens),
            thinking_tokens: Some(gen.thinking_tokens),
            vision_images: Some(gen.vision_images),
            usage_cost_micro_usd: usage_cost,
            usage_billing: usage_billing.clone(),
        }))
        .await;
        self.emit(DaemonBody::MessageUsage(MessageUsage {
            message_id: message_id.to_owned(),
            session_id: session_id.clone(),
            input_tokens: gen.input_tokens.unwrap_or(0),
            cached_input_tokens: gen.cached_input_tokens,
            output_tokens: gen.output_tokens.unwrap_or(0),
            thinking_tokens: gen.thinking_tokens,
            vision_images: gen.vision_images,
            cost_micro_usd: usage_cost,
            billing: usage_billing,
        }))
        .await;
        // Even a stopped turn can leave edits worth diffing and reverting;
        // `ending` keeps an interrupted one from being committed.
        if let Some(pending) = checkpoint {
            self.finish_checkpoint(pending, message_id, &session_id, &hint, ending)
                .await;
        }
        if let Some((calls, content)) = delegated {
            self.assistant_delegate_done(message_id, status, &calls, &content);
        }
        // Complete, Error and Cancelled all land here: when the turn left
        // Mesa for another app, bring the user back before the next queued
        // turn starts in the foreground. The return runs off the actor; the
        // queued turn is drained when it completes, before this turn's
        // keep-alive slot is released, so there is no WakeLock gap.
        let held = self.begin_auto_return(
            &session_id,
            Some(message_id),
            pilot_left,
            other_untagged_live,
            user_stopped,
        );
        self.release_turn(&session_id, held).await;
    }

    /// Emit one table seat's unflushed tail as a `TableSeatDelta`, built by the
    /// same code as the 33 ms flush. Seat labels are read before the seat
    /// settles, while its run is still registered.
    async fn flush_table_seat_tail(&mut self, seat_id: &str, gen: &mut LiveGen) {
        if gen.pending_stream.is_empty() {
            return;
        }
        let seat_meta = self.table_seat_meta();
        if let Some(frame) = table_seat_frame(seat_id, gen, &seat_meta) {
            self.emit(frame).await;
        }
    }

    /// Emit the coalescer's unflushed text/thinking/tool tail in exact
    /// chronological order so the UI sees them before `StreamFinished`.
    async fn flush_pending_stream(
        &mut self,
        session_id: &str,
        message_id: &str,
        pending: Vec<PendingStreamChunk>,
    ) {
        for chunk in pending {
            if let Some(delta) = stream_delta_from_chunk(session_id, message_id, chunk) {
                self.emit(DaemonBody::StreamDelta(delta)).await;
            }
        }
    }

    /// Look up one session without blocking any writer mutation.
    pub(super) async fn get_session(&self, id: &str) -> Option<SessionSummary> {
        match self.lookup_session(id).await {
            SessionLookup::Found(session) => Some(*session),
            SessionLookup::Missing | SessionLookup::Failed => None,
        }
    }

    /// Like [`Self::get_session`], but a failed database read is `Failed`
    /// instead of looking like a deleted chat.
    pub(super) async fn lookup_session(&self, id: &str) -> SessionLookup {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetSession {
            id: id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(session))) => SessionLookup::Found(Box::new(session)),
            Ok(Ok(None)) => SessionLookup::Missing,
            Ok(Err(err)) => {
                log::error!("session lookup failed: {err}");
                SessionLookup::Failed
            }
            Err(_) => SessionLookup::Failed,
        }
    }

    /// Read the flat bounded history and provider config. CLI handoff, Table
    /// and Orchestrator use this; their behaviour is unchanged.
    pub(super) async fn load_generation_context(
        &self,
        session_id: &str,
        provider_id: &str,
    ) -> GenerationContext {
        self.read_generation_context(session_id, provider_id, ReplayMode::Flat)
            .await
    }

    /// Read the interactive Single API window: each row with its stored tool
    /// iterations, plus bounded excerpts of anything older than the window.
    pub(super) async fn load_stored_generation_context(
        &self,
        session_id: &str,
        provider_id: &str,
    ) -> GenerationContext {
        self.read_generation_context(session_id, provider_id, ReplayMode::Stored)
            .await
    }

    async fn read_generation_context(
        &self,
        session_id: &str,
        provider_id: &str,
        replay: ReplayMode,
    ) -> GenerationContext {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadGenerationContext {
            session_id: session_id.to_owned(),
            provider_id: provider_id.to_owned(),
            history_limit: HISTORY_LIMIT,
            replay,
            reply,
        });
        match receiver.await {
            Ok(Ok(ctx)) => ctx,
            _ => GenerationContext {
                history: Vec::new(),
                stored: None,
                provider: None,
                skills: Vec::new(),
            },
        }
    }

    /// Build the HTTP client once and clone its cheap handle per turn.
    pub(super) fn http_client(&mut self) -> reqwest::Client {
        if self.http.is_none() {
            #[cfg(test)]
            self.probe
                .http_clients
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.http = Some(build_client());
        }
        self.http.clone().expect("http client is initialized")
    }
}

/// Snapshot block and tool inputs gathered for one API turn.
pub(super) struct WorkspaceTurn {
    pub(super) block: String,
    pub(super) root_path: String,
    pub(super) pilot_enabled: bool,
}

/// `mesa-pilot` tool contracts as API-loop MCP definitions.
fn pilot_mcp_defs() -> Vec<McpToolDef> {
    crate::pilot::mcp::builtin_tool_specs()
        .into_iter()
        .map(|spec| McpToolDef {
            server_id: crate::mcp::PILOT_SERVER_ID.to_owned(),
            name: spec.name,
            description: spec.description,
            input_schema: spec.input_schema,
        })
        .collect()
}

/// Reject blank turns, oversized UTF-8 payloads and unknown provider ids.
/// Only the provider id is ever logged — never the message text.
fn valid_send(text: &str, provider_id: &str) -> bool {
    if text.trim().is_empty() || text.len() > MAX_USER_TEXT_BYTES {
        return false;
    }
    if !is_chat_provider(provider_id) {
        log::warn!("rejecting message for unknown provider: {provider_id}");
        return false;
    }
    true
}

/// Prefix `text` with the separator that starts a new paragraph after a
/// tool call, so answer text from consecutive assistant messages never
/// glues into one sentence ("…the plan.Step 0's…").
fn paragraph_break(content: &str, text: String) -> String {
    if content.trim().is_empty() || content.ends_with("\n\n") || text.starts_with("\n\n") {
        return text;
    }
    if content.ends_with('\n') && text.starts_with('\n') {
        return text;
    }
    let sep = if content.ends_with('\n') || text.starts_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{sep}{text}")
}

/// Short human label for one tool call's arguments: the first descriptive
/// field (description, command, path, pattern, url, query), capped at 80
/// chars. Never the raw JSON object.
fn tool_args_label(arguments: &str) -> String {
    const KEYS: [&str; 8] = [
        "description",
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "prompt",
    ];
    let value: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let picked = KEYS
        .iter()
        .find_map(|key| value.get(key).and_then(serde_json::Value::as_str))
        .unwrap_or_default();
    let line = picked.lines().next().unwrap_or_default().trim();
    let mut label: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        label.push('…');
    }
    label
}

/// One table seat's (or the Chair's) live `TableSeatDelta` built from its
/// queued chunks, or `None` when nothing printable is queued. The flush sweep
/// and finalization both build seat frames here, so a seat's tail is shaped
/// exactly like its ticks.
fn table_seat_frame(id: &str, gen: &mut LiveGen, seat_meta: &SeatMeta) -> Option<DaemonBody> {
    let (mut text_delta, mut thinking_delta) = (String::new(), String::new());
    for chunk in std::mem::take(&mut gen.pending_stream) {
        match chunk {
            PendingStreamChunk::Delta { text, thinking } => {
                text_delta.push_str(&text);
                thinking_delta.push_str(&thinking);
            }
            // Seat tool calls ride the seat's thinking delta instead of
            // being silently discarded.
            PendingStreamChunk::Tool(tool_call) => {
                thinking_delta.push_str(&tool_call_line(&tool_call));
            }
        }
    }
    gen.dirty = false;
    if text_delta.is_empty() && thinking_delta.is_empty() {
        return None;
    }
    let (run_id, seat_index, label, round) = seat_meta
        .get(id)
        .cloned()
        .unwrap_or_else(|| (String::new(), 0, "Seat".to_owned(), 1));
    Some(DaemonBody::TableSeatDelta(TableSeatDelta {
        run_id,
        seat_id: id.to_owned(),
        seat_index,
        label,
        round,
        text_delta,
        thinking_delta,
    }))
}

/// One compact activity line for a tool call (`▸ Bash: List files`).
///
/// Live Table seat thinking shows these; the UI's step lines and filters
/// key on the `▸` prefix. Raw argument JSON and results are never shown.
fn tool_call_line(call: &mesa_proto::ToolCallDelta) -> String {
    let label = tool_args_label(&call.arguments);
    let mut line = if label.is_empty() {
        format!("\n▸ {}", call.name)
    } else {
        format!("\n▸ {}: {label}", call.name)
    };
    if call.failed {
        line.push_str(" (failed)");
    }
    line.push('\n');
    line
}

/// Final output of an Orchestrator section or Table seat: the agent's own
/// answer text. Tool calls are not appended (they made outputs unreadable
/// and flooded review/handoff prompts); a turn that ended without text
/// gets a one-line count of the tools it used instead.
///
/// That count is **display text only**. Routing decisions (the Reviewer's
/// verdict above all) read the separate raw answer in
/// `orchestrator::SectionFinish`, so this placeholder can never be mistaken
/// for a finding.
fn section_output(gen: &LiveGen) -> String {
    if !gen.content.trim().is_empty() {
        return gen.content.clone();
    }
    let mut counts: Vec<(String, usize)> = Vec::new();
    for call in &gen.completed_tool_calls {
        match counts.iter_mut().find(|(name, _)| *name == call.name) {
            Some((_, count)) => *count += 1,
            None => counts.push((call.name.clone(), 1)),
        }
    }
    if counts.is_empty() {
        return String::new();
    }
    let used = counts
        .iter()
        .map(|(name, count)| format!("{name} ×{count}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("_No final summary was written. Tools used: {used}._")
}

/// Replay one persisted message as provider turns.
///
/// An assistant message with a trace expands into the same
/// assistant(tool_calls) / user(tool_results) pair `append_tool_turns`
/// produces for a live turn, followed by its final text, so **Continue**
/// and follow-ups remember earlier tool outputs. Provider reasoning in
/// `thinking` is never replayed, and signed Anthropic thinking blocks are
/// not persisted, so the replayed pair carries none.
///
/// A cancelled/interrupted tool turn can have empty final text. That empty
/// assistant turn must NOT be replayed blank: `normalize_turns` drops blank
/// non-tool turns, which would leave the tool-result `User` turn directly
/// followed by the next `User` turn — an alternating-role violation strict
/// dialects (Anthropic) reject with HTTP 400. A placeholder keeps the
/// alternation intact.
fn expand_history_message(m: ChatMessage) -> Vec<ChatTurn> {
    if m.role == MessageRole::Assistant && !m.tool_trace.is_empty() {
        let calls: Vec<ParsedToolCall> = m.tool_trace.iter().map(trace_call).collect();
        let results: Vec<ToolResultData> = m.tool_trace.iter().map(trace_result).collect();
        let mut turns = Vec::with_capacity(3);
        append_tool_turns(&mut turns, "", &calls, &results, &[]);
        let final_text = if m.content.trim().is_empty() {
            "[Turn stopped before final reply]".to_owned()
        } else {
            m.content
        };
        turns.push(ChatTurn::new(MessageRole::Assistant, final_text));
        return turns;
    }
    // Legacy rows (written before the trace column) still carry the `▸`
    // tool lines inside thinking; fold that digest in exactly as before.
    let content = if m.role == MessageRole::Assistant {
        with_tool_digest(&m.content, &m.thinking)
    } else {
        m.content
    };
    vec![ChatTurn::new(m.role, content)]
}

/// One flattened trace delta back into its structured call.
fn trace_call(delta: &ToolCallDelta) -> ParsedToolCall {
    parsed_call(&delta.id, &delta.name, &delta.arguments)
}

/// A structured call from stored id, name and JSON arguments. Arguments that
/// do not parse become an empty object, as the flat replay has always done.
fn parsed_call(id: &str, name: &str, arguments: &str) -> ParsedToolCall {
    let arguments = serde_json::from_str(arguments)
        .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()));
    ParsedToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments,
        thought_signature: None,
    }
}

/// Rows that replay into the prompt: a reply with text or a tool trace. Empty
/// placeholders and the current reply's own row are skipped. Errored turns
/// with partial content still replay, so a manual Continue after a
/// recoverable error resumes the exact turn; a still-streaming row never does.
fn replayable(message: &ChatMessage, assistant_id: &str) -> bool {
    message.id != assistant_id
        && (!message.content.trim().is_empty() || !message.tool_trace.is_empty())
        && message.status != MessageStatus::Streaming
}

/// Turns for the flat window (the fallback when no stored window exists).
fn flat_turns(history: Vec<ChatMessage>, assistant_id: &str) -> Vec<ChatTurn> {
    let turns = history
        .into_iter()
        .filter(|message| replayable(message, assistant_id))
        .flat_map(expand_history_message);
    normalize_turns(turns.collect())
}

/// Request turns for one interactive Single API window, in the order a turn
/// needs them: the stored window (or the flat fallback when there is no stored
/// window), the run handoff in front, `/<slug>` skill expansion of the last
/// prompt turn, then Quota Saver. Shared by `Session::context` and the replay
/// pipeline test, so both run the same steps.
pub(crate) fn window_turns(
    stored: Option<StoredHistory>,
    history: Vec<ChatMessage>,
    assistant_id: &str,
    handoff: Option<ChatTurn>,
    expand_skill: impl FnOnce(&str) -> String,
    quota: &mesa_proto::QuotaSettings,
) -> Vec<ChatTurn> {
    let mut turns = match stored {
        Some(stored) => stored_turns(stored, assistant_id),
        None => flat_turns(history, assistant_id),
    };
    if let Some(handoff) = handoff {
        turns.insert(0, handoff);
    }
    // Explicitly invoked `/<slug>` skills are injected only into the final
    // user turn of a native API request, never into CLI harness prompts.
    // Only a person's own prompt qualifies: never a recap or a nudge.
    if let Some(index) = turns.iter().rposition(is_prompt_turn) {
        let expanded = expand_skill(&turns[index].content);
        turns[index].content = expanded;
    }
    // Quota Saver replay: digest stale tool results and prune older
    // history images in this copy only; persisted rows are untouched.
    compact_history(&mut turns, quota);
    turns
}

/// Turns for one stored window, oldest first. Every replayable row is
/// expanded from its stored iterations and the result is normalized. A recap
/// of the older excerpts, when there is any, leads the window; it is added
/// whatever the size of the window, and it is never merged with a turn.
pub(crate) fn stored_turns(stored: StoredHistory, assistant_id: &str) -> Vec<ChatTurn> {
    let recap = older_history_recap(&stored.older);
    let turns = stored
        .rows
        .into_iter()
        .filter(|row| replayable(&row.message, assistant_id))
        .flat_map(expand_stored_message);
    let mut turns = normalize_turns(turns.collect());
    if let Some(recap) = recap {
        turns.insert(0, recap);
    }
    turns
}

/// Replay one stored row. Each batch that issued calls becomes one assistant
/// call group followed by its matching results, in stored order, with ids,
/// arguments and redacted results exactly as stored. The final reply comes
/// once, last. Narration the final content already holds is not repeated,
/// and thinking-only batches are skipped. Rows without a call batch use the
/// flat expansion, which also covers legacy and damaged traces.
fn expand_stored_message(row: ReplayMessage) -> Vec<ChatTurn> {
    let has_batch = row.iterations.iter().any(|batch| !batch.calls.is_empty());
    if row.message.role != MessageRole::Assistant || !has_batch {
        return expand_history_message(row.message);
    }
    let message = row.message;
    let iterations = row.iterations;
    let mut turns = Vec::with_capacity(iterations.len() * 2 + 1);
    for batch in iterations.iter().filter(|batch| !batch.calls.is_empty()) {
        let calls: Vec<ParsedToolCall> = batch
            .calls
            .iter()
            .map(|call| parsed_call(&call.id, &call.name, &call.arguments))
            .collect();
        let results: Vec<ToolResultData> = batch
            .calls
            .iter()
            .map(|call| stored_result(call, &batch.results))
            .collect();
        let narration = narration_to_replay(batch, &message.content);
        append_tool_turns(&mut turns, narration, &calls, &results, &[]);
    }
    let final_text = if message.content.trim().is_empty() {
        "[Turn stopped before final reply]".to_owned()
    } else {
        message.content
    };
    turns.push(ChatTurn::new(MessageRole::Assistant, final_text));
    turns
}

/// The narration of one batch that the final content does not already carry.
/// The live stream writes each batch's text into the reply content too, so
/// normally this is empty and the text reaches the model once, in the reply.
fn narration_to_replay<'a>(batch: &'a ReplayIteration, content: &str) -> &'a str {
    let text = batch.text.trim();
    if text.is_empty() || content.contains(text) {
        ""
    } else {
        text
    }
}

/// The stored result for one call. A call with no recorded result gets the
/// same error text the flat replay uses, so an unanswered call is never sent
/// without a result.
fn stored_result(call: &ToolTraceCall, results: &[ToolTraceResult]) -> ToolResultData {
    match results.iter().find(|result| result.id == call.id) {
        Some(result) => ToolResultData {
            id: result.id.clone(),
            name: result.name.clone(),
            content: result.content.clone(),
            is_error: result.is_error,
            images: Vec::new(),
        },
        None => ToolResultData {
            id: call.id.clone(),
            name: call.name.clone(),
            content: "[tool result unavailable]".to_owned(),
            is_error: true,
            images: Vec::new(),
        },
    }
}

/// One flattened trace delta back into its structured result.
fn trace_result(delta: &ToolCallDelta) -> ToolResultData {
    // History replay carries the persisted text only: the trace stores the
    // staged image file path in that text, never base64 payloads, so no
    // inline images are re-attached on replay.
    ToolResultData {
        id: delta.id.clone(),
        name: delta.name.clone(),
        content: delta
            .result
            .clone()
            .unwrap_or_else(|| "[tool result unavailable]".to_owned()),
        is_error: delta.failed || delta.result.is_none(),
        images: Vec::new(),
    }
}

/// Fold one iteration's provider usage into the turn totals. API tool-loop
/// turns emit one event per iteration, so summing (not overwriting) keeps
/// the ledger honest across a capped loop; single-shot turns emit once.
fn accumulate_usage(
    gen: &mut LiveGen,
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
    cached_input_tokens: u32,
    thinking_tokens: u32,
) {
    if let Some(value) = input_tokens {
        let total = gen.input_tokens.unwrap_or(0).saturating_add(value);
        gen.input_tokens = Some(total);
    }
    if let Some(value) = output_tokens {
        let total = gen.output_tokens.unwrap_or(0).saturating_add(value);
        gen.output_tokens = Some(total);
    }
    gen.cached_input_tokens = gen.cached_input_tokens.saturating_add(cached_input_tokens);
    gen.thinking_tokens = gen.thinking_tokens.saturating_add(thinking_tokens);
}

/// True when a flush sweep has work for this turn: queued stream chunks, or a
/// chat turn that is dirty with its one-second SQLite checkpoint now due.
fn gen_needs_flush(gen: &LiveGen) -> bool {
    if !gen.pending_stream.is_empty() {
        return true;
    }
    gen.table_run_id.is_none() && gen.dirty && gen.last_checkpoint.elapsed() >= GEN_CHECKPOINT
}

/// True when a table seat or Chair has queued output that needs its label.
fn seat_output_pending(gen: &LiveGen) -> bool {
    gen.table_run_id.is_some() && !gen.pending_stream.is_empty()
}

/// Coalesce a text/thinking delta onto the tail of `pending_stream`.
fn push_pending_delta(pending: &mut Vec<PendingStreamChunk>, text: String, thinking: String) {
    if let Some(PendingStreamChunk::Delta {
        text: pending_text,
        thinking: pending_thinking,
    }) = pending.last_mut()
    {
        pending_text.push_str(&text);
        pending_thinking.push_str(&thinking);
    } else {
        pending.push(PendingStreamChunk::Delta { text, thinking });
    }
}

/// Convert one queued chunk into a wire `StreamDelta` (skipping empty deltas).
fn stream_delta_from_chunk(
    session_id: &str,
    message_id: &str,
    chunk: PendingStreamChunk,
) -> Option<StreamDelta> {
    match chunk {
        PendingStreamChunk::Delta { text, thinking } => {
            if text.is_empty() && thinking.is_empty() {
                None
            } else {
                Some(StreamDelta {
                    session_id: session_id.to_owned(),
                    message_id: message_id.to_owned(),
                    text_delta: text,
                    thinking_delta: thinking,
                    tool_call: None,
                })
            }
        }
        PendingStreamChunk::Tool(tool_call) => Some(StreamDelta {
            session_id: session_id.to_owned(),
            message_id: message_id.to_owned(),
            text_delta: String::new(),
            thinking_delta: String::new(),
            tool_call: Some(tool_call),
        }),
    }
}

/// Start a new trace iteration with the text and thinking that preceded its
/// tool calls, closing (and keeping) the iteration collected so far.
/// True when a tool event is real progress: the first start of a call id, or
/// its first completion. Duplicate or replayed events return false.
fn note_tool_progress(gen: &mut LiveGen, delta: &ToolCallDelta) -> bool {
    if delta.result.is_some() {
        !gen.completed_tool_calls.iter().any(|c| c.id == delta.id)
    } else {
        gen.started_tools.insert(delta.id.clone())
    }
}

fn begin_trace_iteration(gen: &mut LiveGen, text: String) {
    if let Some(done) = gen.trace_current.take() {
        if !done.calls.is_empty() || !done.results.is_empty() || !done.thinking.trim().is_empty() {
            gen.trace_iterations.push(done);
        }
    }
    gen.trace_current = Some(ToolTraceIteration {
        text,
        thinking: std::mem::take(&mut gen.current_iter_thinking),
        calls: Vec::new(),
        results: Vec::new(),
    });
}

/// Upsert one live tool-call delta into the open trace iteration.
fn record_trace_tool_call(gen: &mut LiveGen, delta: &ToolCallDelta) {
    let split_for_new_thought = gen.trace_current.as_ref().is_some_and(|existing| {
        !gen.current_iter_thinking.trim().is_empty()
            && !existing.calls.iter().any(|c| c.id == delta.id)
    });
    if split_for_new_thought {
        if let Some(done) = gen.trace_current.take() {
            gen.trace_iterations.push(done);
        }
    }
    let iteration = gen.trace_current.get_or_insert_with(|| ToolTraceIteration {
        text: String::new(),
        thinking: std::mem::take(&mut gen.current_iter_thinking),
        calls: Vec::new(),
        results: Vec::new(),
    });
    let call = ToolTraceCall {
        id: delta.id.clone(),
        name: delta.name.clone(),
        arguments: delta.arguments.clone(),
    };
    match iteration.calls.iter_mut().find(|c| c.id == call.id) {
        Some(existing) => *existing = call,
        None => iteration.calls.push(call),
    }
    if let Some(content) = &delta.result {
        let result = ToolTraceResult {
            id: delta.id.clone(),
            name: delta.name.clone(),
            content: cap_trace_result(content),
            is_error: delta.failed,
        };
        match iteration.results.iter_mut().find(|r| r.id == result.id) {
            Some(existing) => *existing = result,
            None => iteration.results.push(result),
        }
    }
}

/// Serialize the closed trace (plus the open iteration) as compact JSON.
///
/// A call still running at finalization (cancelled mid-tool) gains a
/// synthesized error result so replayed tool turns stay complete.
fn finish_trace_json(gen: &LiveGen, token: Option<&str>) -> String {
    let mut iterations = gen.trace_iterations.clone();
    if let Some(mut open) = gen.trace_current.clone() {
        for call in &open.calls {
            if !open.results.iter().any(|r| r.id == call.id) {
                open.results.push(ToolTraceResult {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    content: "[tool call interrupted before a result was recorded]".to_owned(),
                    is_error: true,
                });
            }
        }
        if !open.calls.is_empty() || !open.results.is_empty() || !open.thinking.trim().is_empty() {
            iterations.push(open);
        }
    }
    if !gen.current_iter_thinking.trim().is_empty() && !iterations.is_empty() {
        iterations.push(ToolTraceIteration {
            text: String::new(),
            thinking: gen.current_iter_thinking.clone(),
            calls: Vec::new(),
            results: Vec::new(),
        });
    }
    if iterations.is_empty() {
        return String::new();
    }
    let json = serde_json::to_string(&iterations).unwrap_or_default();
    // Defense in depth: tool results are already redacted at execution
    // time (`tool_loop::redact_env_token`); scrub the vault token here
    // too so a result echoed through any other path (MCP, bridge) can
    // never persist into SQLite. GitHub tokens are `[A-Za-z0-9_]`-safe,
    // so a plain replace on the serialized JSON is exact.
    match token {
        Some(token) if !token.is_empty() => json.replace(token, "***"),
        _ => json,
    }
}

/// Persisted result ceiling: 6 KiB per tool result in the trace column.
const TRACE_RESULT_CAP: usize = 6 * 1024;

/// Cap one persisted result at [`TRACE_RESULT_CAP`] with the shared
/// ANSI-stripping head+tail compaction used for live tool outputs.
fn cap_trace_result(content: &str) -> String {
    crate::provider::quota::head_tail_truncate(content, TRACE_RESULT_CAP)
}

/// Append the `▸` tool-call lines found in `thinking` to `content` as a
/// compact digest for the model; unchanged when no digest exists.
fn with_tool_digest(content: &str, thinking: &str) -> String {
    let digest: Vec<&str> = thinking
        .lines()
        .filter(|line| line.trim_start().starts_with('▸'))
        .collect();
    if digest.is_empty() {
        return content.to_owned();
    }
    format!("{content}\n{}", digest.join("\n"))
}

/// First non-empty line of a user turn, capped at 48 characters.
fn snippet(text: &str) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    let short: String = first.chars().take(48).collect();
    if short.is_empty() {
        "New chat".to_owned()
    } else {
        short
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        accumulate_usage, begin_trace_iteration, cap_trace_result, expand_history_message,
        finish_trace_json, gen_needs_flush, note_tool_progress, paragraph_break,
        record_trace_tool_call, seat_output_pending, section_output, stored_turns, tool_call_line,
        LiveGen,
    };
    use crate::config::{GEN_CHECKPOINT, HISTORY_LIMIT};
    use crate::conv_writer::{load_generation, ReplayMode, StoredHistory};
    use crate::provider::{compact_history, ChatTurn};
    use mesa_core::{
        ConversationStore, MessageFinal, OlderContext, ReplayIteration, ReplayMessage, SqliteStore,
    };
    use mesa_proto::{
        ChatMessage, MessageRole, MessageStatus, QuotaSettings, SessionSummary, ThinkingLevel,
        ToolCallDelta, ToolTraceCall, ToolTraceIteration, ToolTraceResult,
    };
    use tokio::sync::oneshot;

    fn delta(id: &str, result: Option<&str>, failed: bool) -> ToolCallDelta {
        ToolCallDelta {
            id: id.to_owned(),
            name: "read_file".to_owned(),
            arguments: "{\"path\":\"hello.txt\"}".to_owned(),
            result: result.map(str::to_owned),
            failed,
        }
    }

    fn assistant(content: &str, thinking: &str, trace: Vec<ToolCallDelta>) -> ChatMessage {
        ChatMessage {
            id: "m1".to_owned(),
            session_id: "s1".to_owned(),
            role: MessageRole::Assistant,
            content: content.to_owned(),
            thinking: thinking.to_owned(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: 1,
            attachment_names: Vec::new(),
            tool_trace: trace,
            thinking_steps: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        }
    }

    #[test]
    fn text_after_a_tool_call_starts_a_new_paragraph() {
        let br = |content: &str, text: &str| paragraph_break(content, text.to_owned());
        assert_eq!(br("in the plan.", "Step 0"), "\n\nStep 0");
        assert_eq!(br("", "Step 0"), "Step 0");
        assert_eq!(br("done.\n\n", "Next"), "Next");
        assert_eq!(br("done.\n", "Next"), "\nNext");
        assert_eq!(br("done.", "\n\nNext"), "\n\nNext");
        assert_eq!(br("done.\n", "\nNext"), "\nNext");
    }

    #[test]
    fn tool_lines_are_compact_labels_not_raw_json() {
        let mut call = delta("t1", Some("line one\nline two"), false);
        call.name = "Bash".to_owned();
        call.arguments = json!({"command": "ls -la", "description": "List files"}).to_string();
        assert_eq!(tool_call_line(&call), "\n▸ Bash: List files\n");
        call.arguments = "{}".to_owned();
        call.failed = true;
        assert_eq!(tool_call_line(&call), "\n▸ Bash (failed)\n");
        call.arguments = json!({"command": "x".repeat(100)}).to_string();
        assert!(tool_call_line(&call).contains(&format!("{}…", "x".repeat(80))));
    }

    #[test]
    fn section_output_is_the_answer_text_or_a_tool_count() {
        let mut gen = live_gen();
        gen.completed_tool_calls =
            vec![delta("a", Some("ok"), false), delta("b", Some("ok"), false)];
        assert_eq!(
            section_output(&gen),
            "_No final summary was written. Tools used: read_file ×2._"
        );
        gen.content = "Edited mesa.css.".to_owned();
        assert_eq!(section_output(&gen), "Edited mesa.css.");
        assert_eq!(section_output(&live_gen()), "");
    }

    #[test]
    fn idle_turn_has_no_flush_work() {
        let gen = live_gen();
        assert!(!gen_needs_flush(&gen));
        assert!(!seat_output_pending(&gen));
    }

    #[test]
    fn queued_chat_output_needs_a_flush_at_once() {
        let mut gen = live_gen();
        super::push_pending_delta(&mut gen.pending_stream, "a".to_owned(), String::new());
        assert!(gen_needs_flush(&gen));
        assert!(!seat_output_pending(&gen));
    }

    #[test]
    fn dirty_chat_turn_flushes_only_when_its_checkpoint_is_due() {
        let mut gen = live_gen();
        // The last delta already flushed; only the one-second checkpoint is left.
        gen.dirty = true;
        assert!(!gen_needs_flush(&gen));
        gen.last_checkpoint = tokio::time::Instant::now()
            .checked_sub(GEN_CHECKPOINT)
            .expect("the monotonic clock is past one checkpoint interval");
        assert!(gen_needs_flush(&gen));
    }

    #[test]
    fn seat_output_needs_its_label_and_a_dirty_seat_alone_is_no_work() {
        let mut gen = live_gen();
        gen.table_run_id = Some("run-1".to_owned());
        gen.dirty = true;
        gen.last_checkpoint = tokio::time::Instant::now()
            .checked_sub(GEN_CHECKPOINT)
            .expect("the monotonic clock is past one checkpoint interval");
        assert!(!gen_needs_flush(&gen));
        super::push_pending_delta(&mut gen.pending_stream, "a".to_owned(), String::new());
        assert!(seat_output_pending(&gen));
        assert!(gen_needs_flush(&gen));
    }

    fn live_gen() -> LiveGen {
        LiveGen {
            generation_id: 0,
            session_id: "s1".to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-test".to_owned(),
            prompt_hint: String::new(),
            checkpoint: None,
            target: None,
            section_run_id: None,
            section_attempt: 0,
            table_run_id: None,
            content: String::new(),
            thinking: String::new(),
            current_iter_thinking: String::new(),
            tool_since_text: false,
            pending_stream: Vec::new(),
            completed_tool_calls: Vec::new(),
            trace_iterations: Vec::new(),
            trace_current: None,
            tool_capped: false,
            pilot_left_mesa: false,
            token: tokio_util::sync::CancellationToken::new(),
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            last_checkpoint: tokio::time::Instant::now(),
            last_progress: tokio::time::Instant::now(),
            started_tools: std::collections::HashSet::new(),
            dirty: false,
        }
    }

    #[test]
    fn tool_progress_counts_each_start_and_completion_once() {
        let mut gen = live_gen();
        assert!(note_tool_progress(&mut gen, &delta("a", None, false)));
        assert!(
            !note_tool_progress(&mut gen, &delta("a", None, false)),
            "duplicate start"
        );
        // Overlapping tool: a different id is its own progress.
        assert!(note_tool_progress(&mut gen, &delta("b", None, false)));
        assert!(note_tool_progress(&mut gen, &delta("a", Some("ok"), false)));
        gen.completed_tool_calls.push(delta("a", Some("ok"), false));
        assert!(
            !note_tool_progress(&mut gen, &delta("a", Some("ok"), false)),
            "replayed completion"
        );
    }

    #[test]
    fn traced_reply_expands_to_alternating_tool_turns_then_final_text() {
        let message = assistant(
            "done",
            "reasoning stays out",
            vec![
                delta("c1", Some("hi"), false),
                delta("c2", Some("boom"), true),
            ],
        );
        let turns = expand_history_message(message);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].role, MessageRole::Assistant);
        assert_eq!(turns[0].tool_calls.len(), 2);
        assert_eq!(
            turns[0].tool_calls[0].arguments,
            json!({ "path": "hello.txt" })
        );
        assert_eq!(turns[1].role, MessageRole::User);
        assert_eq!(turns[1].tool_results.len(), 2);
        assert_eq!(turns[1].tool_results[0].content, "hi");
        assert!(!turns[1].tool_results[0].is_error);
        assert!(turns[1].tool_results[1].is_error);
        assert_eq!(turns[2].role, MessageRole::Assistant);
        assert_eq!(turns[2].content, "done");
    }

    #[test]
    fn cancelled_tool_only_reply_never_leaves_adjacent_user_turns_after_normalize() {
        // Root cause: a cancelled tool turn persists empty final text. The
        // old expansion replayed that as a blank assistant turn, which
        // `normalize_turns` drops (blank + no tool data), leaving the
        // tool-result User turn directly before the next User turn — the
        // alternating-role Anthropic 400. The placeholder must keep an
        // assistant turn between them.
        let message = assistant("", "", vec![delta("c1", Some("hi"), false)]);
        let mut turns = vec![ChatTurn::new(MessageRole::User, "first")];
        turns.extend(expand_history_message(message));
        turns.push(ChatTurn::new(MessageRole::User, "next"));
        let normalized = crate::provider::normalize_turns(turns);
        // The exchange follows a real user turn, so it stays whole: the call,
        // its result, the placeholder reply and the next User turn.
        assert_eq!(normalized.len(), 5);
        assert_eq!(normalized[1].tool_calls.len(), 1);
        assert_eq!(normalized[2].role, MessageRole::User);
        assert!(!normalized[2].tool_results.is_empty());
        assert_eq!(normalized[3].role, MessageRole::Assistant);
        assert_eq!(normalized[3].content, "[Turn stopped before final reply]");
        assert_eq!(normalized[4].content, "next");
        for pair in normalized.windows(2) {
            assert!(
                !(pair[0].role == MessageRole::User && pair[1].role == MessageRole::User),
                "adjacent user turns: {:?} then {:?}",
                pair[0].content,
                pair[1].content
            );
        }
        assert_no_orphan_results(&normalized);
    }

    /// Plain chat row; `at` orders it inside the session.
    fn chat(id: &str, session: &str, role: MessageRole, content: &str, at: u64) -> ChatMessage {
        ChatMessage {
            id: id.to_owned(),
            session_id: session.to_owned(),
            role,
            content: content.to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: at,
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        }
    }

    /// A stored reply that has a tool trace, as SQLite rows do.
    fn traced(mut message: ChatMessage) -> ChatMessage {
        message.tool_trace.push(ToolCallDelta {
            id: "trace".to_owned(),
            name: "read_file".to_owned(),
            arguments: "{}".to_owned(),
            result: None,
            failed: false,
        });
        message
    }

    /// One stored batch: a single read call `call-{index}` with its result.
    fn batch(index: usize, text: &str) -> ReplayIteration {
        let id = format!("call-{index}");
        ReplayIteration {
            text: text.to_owned(),
            calls: vec![ToolTraceCall {
                id: id.clone(),
                name: "read_file".to_owned(),
                arguments: json!({ "path": format!("src/{index}.rs") }).to_string(),
            }],
            results: vec![ToolTraceResult {
                id,
                name: "read_file".to_owned(),
                content: format!("body-{index}"),
                is_error: false,
            }],
        }
    }

    fn replayed(message: ChatMessage, iterations: Vec<ReplayIteration>) -> ReplayMessage {
        ReplayMessage {
            message,
            iterations,
        }
    }

    /// Every tool result follows the call turn that issued its id.
    fn assert_no_orphan_results(turns: &[ChatTurn]) {
        for (index, turn) in turns.iter().enumerate() {
            for result in &turn.tool_results {
                let answered = index > 0
                    && turns[index - 1]
                        .tool_calls
                        .iter()
                        .any(|call| call.id == result.id);
                assert!(answered, "orphan result {} at turn {index}", result.id);
            }
        }
    }

    fn stored_session(id: &str) -> SessionSummary {
        SessionSummary {
            id: id.to_owned(),
            title: id.to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-sonnet-5-5".to_owned(),
            thinking_level: ThinkingLevel::Off,
            created_at_ms: 1,
            updated_at_ms: 1,
            project_id: None,
        }
    }

    #[test]
    fn seven_stored_batches_replay_as_seven_groups_and_the_oldest_is_digested() {
        let mut iterations: Vec<ReplayIteration> = (0..7).map(|index| batch(index, "")).collect();
        // The first batch's narration is also in the reply content below.
        iterations[0].text = "Checking".to_owned();
        let reply = chat(
            "a1",
            "s1",
            MessageRole::Assistant,
            "Checking the files. All read.",
            2,
        );
        let request = chat("u1", "s1", MessageRole::User, "read them all", 1);
        let stored = StoredHistory {
            rows: vec![replayed(request, Vec::new()), replayed(reply, iterations)],
            older: OlderContext::default(),
        };
        let mut turns = stored_turns(stored, "a-new");
        // The user turn, seven (call group, results) pairs, then the reply.
        assert_eq!(turns.len(), 16);
        assert_eq!(turns[0].content, "read them all");
        for index in 0..7 {
            let call = &turns[1 + 2 * index];
            assert_eq!(call.role, MessageRole::Assistant);
            assert_eq!(call.tool_calls.len(), 1);
            assert_eq!(call.tool_calls[0].id, format!("call-{index}"));
            let result = &turns[2 + 2 * index];
            assert_eq!(result.role, MessageRole::User);
            assert_eq!(result.tool_results[0].id, format!("call-{index}"));
            assert_eq!(result.tool_results[0].content, format!("body-{index}"));
        }
        // The narration already sits in the reply, so it is not repeated.
        assert!(turns[1].content.is_empty());
        let last = turns.last().expect("final reply");
        assert_eq!(last.content, "Checking the files. All read.");
        assert!(last.tool_calls.is_empty());
        assert_no_orphan_results(&turns);
        // Six batches are kept verbatim; the oldest result is digested.
        let quota = QuotaSettings {
            digest_after_tool_turns: 6,
            ..QuotaSettings::default()
        };
        compact_history(&mut turns, &quota);
        assert!(turns[2].tool_results[0].content.starts_with("[read_file"));
        assert_eq!(turns[4].tool_results[0].content, "body-1");
        assert_eq!(turns[14].tool_results[0].content, "body-6");
    }

    #[test]
    fn thinking_only_and_unanswered_batches_replay_without_orphans() {
        // A thinking-only batch is skipped. A call with no result gets the
        // flat replay's error text, and a result with no call is dropped.
        let open = ReplayIteration {
            text: String::new(),
            calls: vec![ToolTraceCall {
                id: "open".to_owned(),
                name: "run_command".to_owned(),
                arguments: "{}".to_owned(),
            }],
            results: vec![ToolTraceResult {
                id: "ghost".to_owned(),
                name: "run_command".to_owned(),
                content: "never called".to_owned(),
                is_error: false,
            }],
        };
        // A blank reply that was interrupted: no final text, one open batch.
        let blank = traced(chat("a1", "s1", MessageRole::Assistant, "", 2));
        let user = chat("u1", "s1", MessageRole::User, "run it", 1);
        let stored = StoredHistory {
            rows: vec![
                replayed(user, Vec::new()),
                replayed(blank, vec![ReplayIteration::default(), open]),
            ],
            older: OlderContext::default(),
        };
        let turns = stored_turns(stored, "a-new");
        // The user turn, the open call, its unanswered result, the placeholder.
        assert_eq!(turns.len(), 4);
        assert_eq!(turns[1].tool_calls[0].id, "open");
        assert_eq!(turns[2].tool_results.len(), 1);
        assert_eq!(turns[2].tool_results[0].id, "open");
        assert!(turns[2].tool_results[0].is_error);
        assert_eq!(
            turns[2].tool_results[0].content,
            "[tool result unavailable]"
        );
        assert_eq!(turns[3].content, "[Turn stopped before final reply]");
        assert_no_orphan_results(&turns);
    }

    #[test]
    fn oldest_fetched_row_with_a_trace_never_leaves_an_orphan_result() {
        // The window's oldest fetched row is an assistant reply with two
        // stored batches. Its leading exchange goes as one unit, so the
        // tool result is never sent without the call it answers.
        let head = traced(chat("a0", "s1", MessageRole::Assistant, "Earlier reply", 1));
        let keep = chat("u1", "s1", MessageRole::User, "keep tabs", 2);
        let last = chat("a1", "s1", MessageRole::Assistant, "ok", 3);
        let rows = vec![
            replayed(head, vec![batch(0, ""), batch(1, "")]),
            replayed(keep, Vec::new()),
            replayed(last, Vec::new()),
        ];
        let older = OlderContext {
            older_rows: 1,
            first_user: Some("Build the parser".to_owned()),
            recent_users: Vec::new(),
            first_user_in_recent: false,
        };
        let turns = stored_turns(StoredHistory { rows, older }, "a-new");
        assert_no_orphan_results(&turns);
        assert_eq!(turns.len(), 3);
        assert!(turns[0].generated_recap);
        assert!(turns[0].content.contains("original goal: Build the parser"));
        assert_eq!(turns[1].role, MessageRole::User);
        assert_eq!(turns[1].content, "keep tabs");
    }

    #[test]
    fn older_excerpts_lead_the_window_as_one_recap_below_the_trigger() {
        let goal = "Build the parser end to end";
        let older = OlderContext {
            older_rows: 3,
            first_user: Some(goal.to_owned()),
            recent_users: vec![goal.to_owned(), "Actually only the lexer".to_owned()],
            first_user_in_recent: true,
        };
        let later = chat("u9", "s1", MessageRole::User, "Keep tabs too", 9);
        let rows = vec![replayed(later, Vec::new())];
        let turns = stored_turns(StoredHistory { rows, older }, "a-new");
        assert_eq!(turns.len(), 2);
        let recap = &turns[0];
        assert!(recap.generated_recap);
        // The goal row is listed once, and the later correction follows it.
        assert_eq!(recap.content.matches(goal).count(), 1);
        assert!(recap.content.contains(&format!("original goal: {goal}")));
        assert!(recap.content.contains("  - Actually only the lexer"));
        assert!(recap.content.contains("3 older message(s) not shown"));
        // The person's own request stays a separate, unflagged turn.
        assert!(!turns[1].generated_recap);
        assert_eq!(turns[1].content, "Keep tabs too");
    }

    #[test]
    fn a_bare_older_count_adds_no_recap() {
        let older = OlderContext {
            older_rows: 5,
            ..OlderContext::default()
        };
        let hi = chat("u1", "s1", MessageRole::User, "hi", 1);
        let rows = vec![replayed(hi, Vec::new())];
        let turns = stored_turns(StoredHistory { rows, older }, "a-new");
        assert_eq!(turns.len(), 1);
        assert!(!turns[0].generated_recap);
    }

    #[test]
    fn stored_window_survives_close_and_reopen_for_a_cold_continue() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("chat.sqlite");
        let trace: Vec<ToolTraceIteration> = (0..7)
            .map(|index| {
                let part = batch(index, "");
                ToolTraceIteration {
                    text: part.text,
                    thinking: String::new(),
                    calls: part.calls,
                    results: part.results,
                }
            })
            .collect();
        {
            let mut store = SqliteStore::open(&path).expect("open");
            store.create_session(&stored_session("s1")).expect("s1");
            store.create_session(&stored_session("s2")).expect("s2");
            let other = chat("u-other", "s2", MessageRole::User, "other", 1);
            store.insert_message(&other).expect("other chat");
            let user = chat("u1", "s1", MessageRole::User, "read every file", 2);
            store.insert_message(&user).expect("user");
            let placeholder = ChatMessage {
                status: MessageStatus::Streaming,
                ..chat("a1", "s1", MessageRole::Assistant, "", 3)
            };
            store.insert_message(&placeholder).expect("placeholder");
            let finished = MessageFinal {
                id: "a1".to_owned(),
                content: "All seven read.".to_owned(),
                thinking: String::new(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                tool_trace: serde_json::to_string(&trace).expect("trace json"),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
                at_ms: 4,
            };
            store.finalize_message(&finished).expect("finalize");
        }
        // Reopen from disk, as a cold start does, and read the window.
        let store = SqliteStore::open(&path).expect("reopen");
        let (reply, mut receiver) = oneshot::channel();
        load_generation(
            &store,
            "s1",
            "anthropic",
            HISTORY_LIMIT,
            ReplayMode::Stored,
            reply,
        );
        let ctx = receiver
            .try_recv()
            .expect("reply sent")
            .expect("window read");
        let stored = ctx.stored.expect("stored window");
        // Only this chat's rows, with all seven batches on the reply.
        assert_eq!(stored.rows.len(), 2);
        assert!(stored.rows.iter().all(|row| row.message.session_id == "s1"));
        assert_eq!(stored.rows[1].iterations.len(), 7);
        let turns = stored_turns(stored, "a-new");
        // The user turn, seven call groups, then the reply once.
        assert_eq!(turns.len(), 16);
        assert_no_orphan_results(&turns);
        assert_eq!(turns[15].content, "All seven read.");
    }

    #[test]
    fn legacy_thinking_digest_still_expands_without_a_trace() {
        let message = assistant("final", "reason\n▸ read_file {} → hi", Vec::new());
        let turns = expand_history_message(message);
        assert_eq!(turns.len(), 1);
        assert!(turns[0].content.starts_with("final"));
        assert!(turns[0].content.contains("▸ read_file"));
        assert!(turns[0].tool_calls.is_empty());
    }

    #[test]
    fn trace_groups_iterations_and_synthesizes_interrupted_results() {
        let mut gen = live_gen();
        begin_trace_iteration(&mut gen, "checking".to_owned());
        record_trace_tool_call(&mut gen, &delta("c1", None, false));
        record_trace_tool_call(&mut gen, &delta("c1", Some("hi"), false));
        begin_trace_iteration(&mut gen, "again".to_owned());
        // Cancelled mid-tool: a running call with no result.
        record_trace_tool_call(&mut gen, &delta("c2", None, false));
        let parsed: Vec<ToolTraceIteration> =
            serde_json::from_str(&finish_trace_json(&gen, None)).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].text, "checking");
        assert_eq!(parsed[0].results[0].content, "hi");
        assert!(!parsed[0].results[0].is_error);
        assert_eq!(parsed[1].text, "again");
        assert!(parsed[1].results[0].is_error);
        assert!(parsed[1].results[0].content.contains("interrupted"));
    }

    #[test]
    fn finish_trace_json_scrubs_the_vault_token_from_results() {
        // Defense in depth: even if a result echoed the injected token
        // past execution-time redaction, the persisted trace must not
        // contain it (it would replay to the provider verbatim).
        let mut gen = live_gen();
        begin_trace_iteration(&mut gen, "run".to_owned());
        record_trace_tool_call(&mut gen, &delta("c1", Some("env GH_TOKEN=ghp_x"), false));
        let json = finish_trace_json(&gen, Some("ghp_x"));
        assert!(!json.contains("ghp_x"), "{json}");
        assert!(json.contains("***"), "{json}");
    }

    #[test]
    fn usage_accumulates_across_tool_loop_iterations() {
        // Each iteration reports its own request totals; the turn ledger
        // must sum them instead of keeping only the final iteration.
        let mut gen = live_gen();
        accumulate_usage(&mut gen, Some(120), Some(45), 30, 4);
        accumulate_usage(&mut gen, Some(300), Some(60), 200, 9);
        accumulate_usage(&mut gen, None, Some(10), 0, 0);
        assert_eq!(gen.input_tokens, Some(420));
        assert_eq!(gen.output_tokens, Some(115));
        assert_eq!(gen.cached_input_tokens, 230);
        assert_eq!(gen.thinking_tokens, 13);
    }

    #[test]
    fn trace_result_cap_keeps_head_and_tail_within_six_kib() {
        assert_eq!(cap_trace_result("short"), "short");
        let long = format!("{}TAIL", "a".repeat(7_000));
        let capped = cap_trace_result(&long);
        assert!(capped.len() <= 6 * 1024, "len {}", capped.len());
        assert!(capped.starts_with('a'));
        assert!(capped.ends_with("TAIL"));
        assert!(capped.contains("lines total"), "{capped}");
    }
}
