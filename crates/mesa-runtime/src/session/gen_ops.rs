//! Generation commands: spawn, coalesce, checkpoint and finalize assistant turns.
//!
//! Network work is delegated to spawned [`run_generation`] tasks. The actor only
//! accumulates deltas, flushes them on the shared ~33 ms tick and writes the
//! terminal row to SQLite through the FIFO writer thread.

use mesa_core::{new_id, now_ms, Billing, MessageFinal, UsageEvent};
use mesa_proto::{
    is_chat_provider, is_harness_provider, own_words, ChatMessage, DaemonBody, HarnessId,
    MessageRole, MessageStatus, MessageUsage, ProjectSummary, SessionSummary, StreamDelta,
    StreamFinished, TableSeatDelta, ThinkingLevel, ToolCallDelta, ToolTraceCall,
    ToolTraceIteration, ToolTraceResult, LIVE_HINT,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::harness_gen_ops::WORK_HINT;
use super::picture_ops::{read_files, FilesByMessage};
use super::programs_ops::MOVING;
use super::{LiveGen, Looked, OpenCli, PendingStreamChunk, Session};
use crate::attachments::{self, StagedAttachment};
use crate::config::{GEN_CHECKPOINT, HISTORY_LIMIT, MAX_USER_TEXT_BYTES};
use crate::conv_writer::{ConvCmd, GenerationContext};
use crate::generation::{
    build_client, collect_workspace_context, render_workspace_block, run_generation, GenEvent,
    GenEventKind, GenerationJob, WorkspaceContext,
};
use crate::provider::tool_loop::append_tool_turns;
use crate::provider::{
    compact_history, normalize_turns, ChatTurn, GenerationRequest, McpToolDef, ParsedToolCall,
    ToolResultData, ToolSet, ToolWorkspace,
};

/// How many pictures of earlier messages a service gets again.
const PICTURES_AGAIN: usize = 4;
/// Antigravity is asked for its plan after an answer, but not more often than this.
const AGY_PLAN_AGE_MS: u64 = 3 * 60_000;

/// So many messages go with a question in Draft UI: the last two with their answers, itself,
/// and the empty answer below it.
const DRAFT_HISTORY: usize = 6;

/// How long what was seen of a project stays true, and when to look again before a question.
const LOOK_LASTS: std::time::Duration = std::time::Duration::from_secs(60);
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(10);

/// How long to wait for a connection that is made ahead.
const OPEN_LINE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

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
        let files = !self.pending_turn_attachments.is_empty();
        if let Some(reason) = cannot_send(&text, files, &provider_id) {
            self.pending_turn_attachments.clear();
            return self.emit_notice("chat", false, reason).await;
        }
        let Some(session_id) = self
            .resolve_session(&session_id, &text, &provider_id, &model_id, thinking)
            .await
        else {
            self.pending_turn_attachments.clear();
            return;
        };
        self.adopt_pending_attachments(&session_id).await;
        if self.gens.values().any(|gen| gen.session_id == session_id) {
            self.enqueue_current(session_id, text, provider_id, model_id, thinking)
                .await;
            return;
        }
        let assistant_id = self.insert_turns(&session_id, &text).await;
        if self.is_moving_ubuntu() {
            self.pending_turn_attachments.clear();
            self.fail_without_key(&assistant_id, &session_id, MOVING.to_owned())
                .await;
            return;
        }
        if is_harness_provider(&provider_id) {
            self.on_send_harness_message(
                &session_id,
                &assistant_id,
                &provider_id,
                &model_id,
                thinking,
                &text,
                allow_pilot_arm,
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
        // and the same project enables the confined vroot tool loop: an
        // attached workspace always offers tools in Single API mode.
        let workspace_turn = self.workspace_turn_context(&session_id).await;
        let mut tool_set = None;
        let mut tool_workspace = None;
        let is_local = crate::provider::is_local_provider(&provider_id);
        let in_draft = self.is_in_draft(&session_id).await;
        let desk = self.desk_link(&session_id, &assistant_id);
        let builtin_mcp = if in_draft {
            Vec::new()
        } else {
            self.builtin_api_mcp_defs().await
        };
        if let Some(turn_context) = &workspace_turn {
            turns.insert(
                0,
                ChatTurn::new(MessageRole::System, turn_context.block.clone()),
            );
            let launcher = self.shared.launcher();
            // Without a guest launcher every tool call would fail; offer
            // no tools at all (the workspace system block still applies).
            // Local GGUF models follow `tool_calling` ("auto" enables tools
            // at >=8K ctx so 4K models never overflow `n_ctx`).
            if launcher.is_some()
                && (provider_id != mesa_proto::LOCAL_GGUF_PROVIDER_ID
                    || self.local_llm_settings.tools_enabled())
            {
                let mut set = self.api_tool_set(
                    turn_context.pilot_enabled,
                    &assistant_id,
                    in_draft,
                    builtin_mcp.clone(),
                );
                set.desk = desk.clone().filter(|_| !in_draft);
                tool_set = Some(set);
            }
            tool_workspace = Some(ToolWorkspace {
                workspace: self.shared.workspace_root(),
                root_path: turn_context.root_path.clone(),
                launcher,
                extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
            });
        }
        // Models on the phone are slower with every word before the question, and a change in
        // Draft UI needs none of this.
        if !is_local && !in_draft {
            let hint = match tool_set {
                Some(_) => format!("{LIVE_HINT}\n{WORK_HINT}"),
                None => LIVE_HINT.to_owned(),
            };
            let at = usize::from(workspace_turn.is_some());
            turns.insert(at, ChatTurn::new(MessageRole::System, hint));
        }
        // A chat without a project can still wake up and use enabled built-in MCPs.
        if workspace_turn.is_none() && !is_local {
            let mut set = desk.map(ToolSet::desk_only);
            if !builtin_mcp.is_empty() {
                let target = set.get_or_insert_with(|| ToolSet {
                    only_desk: true,
                    ..ToolSet::writable()
                });
                target.mcp = builtin_mcp;
            }
            tool_set = set;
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
        self.spawn_generation(&assistant_id, &session_id, request, tool_workspace)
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
        self.own_task_ended(session_id, MessageStatus::Error, Some(&error))
            .await;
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

    /// Find or create the session a user turn belongs to, selecting it.
    pub(super) async fn resolve_session(
        &mut self,
        session_id: &str,
        text: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
    ) -> Option<String> {
        let existing = if session_id.trim().is_empty() {
            None
        } else {
            self.get_session(session_id).await
        };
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
                project_id: self.active_project_id().await,
            };
            let id = session.id.clone();
            self.conv(ConvCmd::CreateSession(session));
            self.conv(ConvCmd::SetActiveSession(Some(id.clone())));
            self.send_app_snapshot().await;
            return Some(id);
        };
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
        Some(session.id)
    }

    /// Persist and show the words of the user.
    ///
    /// The user bubble carries the sent attachments' names as inert chips;
    /// the pending set is copied (not taken) because the harness/API paths
    /// still own consuming the staged files for this turn.
    pub(super) async fn insert_user_words(&mut self, session_id: &str, text: &str, at_ms: u64) {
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
            tool_places: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        };
        self.conv(ConvCmd::InsertMessage(user.clone()));
        self.keep_files(&user.id).await;
        self.emit(DaemonBody::MessageCreated(user)).await;
    }

    /// Persist the user turn and its empty streaming assistant placeholder.
    async fn insert_turns(&mut self, session_id: &str, text: &str) -> String {
        let at_ms = now_ms();
        self.insert_user_words(session_id, text, at_ms).await;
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
            tool_places: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        };
        self.conv(ConvCmd::InsertMessage(assistant.clone()));
        self.emit(DaemonBody::MessageCreated(assistant)).await;
        assistant_id
    }

    /// The chat as a service gets it, without the answer `assistant_id` that is to come. The
    /// words of text files stand below the message they came with, and pictures go with it.
    fn turns_with_files(
        history: Vec<ChatMessage>,
        files: &FilesByMessage,
        provider_id: &str,
        assistant_id: &str,
    ) -> Vec<ChatTurn> {
        // A model on the phone can hold only a few pages.
        let on_phone = crate::provider::is_local_provider(provider_id);
        let most = if on_phone { 8_000 } else { 200_000 };
        // Others may have models that cannot see, and they refuse the whole chat then.
        let all_see = matches!(provider_id, "anthropic" | "gemini" | "openai");
        // The files of the newest message are in the request itself.
        let newest = history.iter().rfind(|one| one.role == MessageRole::User);
        let newest = newest.map(|message| message.id.clone());
        let mut again = if all_see { PICTURES_AGAIN } else { 0 };
        let mut turns: Vec<Vec<ChatTurn>> = Vec::with_capacity(history.len());
        for mut message in history.into_iter().rev() {
            // Errored turns with partial content replay too, so the manual Continue after a
            // recoverable error resumes the exact turn. A row that still streams never does.
            if message.id == assistant_id || message.status == MessageStatus::Streaming {
                continue;
            }
            let kept = files.iter().find(|(id, _)| *id == message.id);
            let files = kept.map_or(&[][..], |(_, files)| files);
            message.content = words_for_model(&message, files, most);
            if message.content.trim().is_empty() && message.tool_trace.is_empty() {
                continue;
            }
            let earlier = newest.as_ref() != Some(&message.id);
            let mut expanded = expand_history_message(message);
            if let Some(first) = expanded.first_mut().filter(|_| earlier) {
                let pictures = files.iter().filter(|file| file.mime.starts_with("image/"));
                first.files = pictures.take(again).cloned().collect();
                again -= first.files.len();
            }
            turns.push(expanded);
        }
        normalize_turns(turns.into_iter().rev().flatten().collect())
    }

    /// Build the prompt plus the non-secret provider metadata for one turn.
    async fn context(
        &self,
        session_id: &str,
        provider_id: &str,
        assistant_id: &str,
    ) -> (Vec<ChatTurn>, String, String) {
        let mut ctx = self.load_generation_context(session_id, provider_id).await;
        let draft = self.draft_note(session_id).await;
        if draft.is_some() {
            // A wish is about the app as it is now. The long talk before it only costs tokens.
            forget_all_but(&mut ctx.history, DRAFT_HISTORY);
        }
        let files = read_files(ctx.files);
        let mut turns = Self::turns_with_files(ctx.history, &files, provider_id, assistant_id);
        // Include recent Orchestrator runs in this session so switching from
        // Orchestrator back to Single API mode retains full context.
        let runs = self.load_session_runs(session_id).await;
        let run_handoff = super::handoff::format_chat_handoff(&[], &runs, None, None);
        if !run_handoff.is_empty() {
            turns.insert(0, ChatTurn::new(MessageRole::System, run_handoff));
        }
        // Explicitly invoked `/<slug>` skills are injected only into the final
        // user turn of a native API request, never into CLI harness prompts.
        if let Some(last) = turns
            .iter_mut()
            .rev()
            .find(|turn| turn.role == MessageRole::User)
        {
            let expanded = self.skill_prompt(&last.content, &ctx.skills);
            last.content = expanded;
            if let Some(note) = draft {
                last.content.push_str("\n\n");
                last.content.push_str(&note);
            }
        }
        // Quota Saver replay: digest stale tool results and prune older
        // history images in this copy only; persisted rows are untouched.
        compact_history(&mut turns, &self.quota_settings);
        let provider = ctx.provider.unwrap_or_default();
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
    pub(super) async fn workspace_turn_context(
        &mut self,
        session_id: &str,
    ) -> Option<WorkspaceTurn> {
        let project = self.project_of_chat(session_id).await?;
        let data = self.load_app_data().await?;
        let pilot_enabled = data
            .mcp_servers
            .iter()
            .any(|server| server.is_pilot() && server.enabled);
        let root_path = project.root_path.trim().trim_matches('/').to_owned();
        let ctx = self.look_at(&project).await?;
        // Pilot CI tools default to this project's origin remote; the
        // contract rides along when pilot is enabled or GitHub connected.
        self.shared.pilot().set_default_repo(&ctx.remote);
        let github_connected = self.shared.has_provider_key("git_pat");
        let block = render_workspace_block(&ctx, pilot_enabled, github_connected);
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
    fn api_tool_set(
        &self,
        pilot_enabled: bool,
        gen_tag: &str,
        in_draft: bool,
        mut extra_mcp: Vec<McpToolDef>,
    ) -> ToolSet {
        let read_only = self.section.settings.enabled && self.section.settings.read_only;
        let mut set = if read_only {
            ToolSet::read_only()
        } else {
            ToolSet::writable()
        };
        set.tool_output_cap_bytes = self.quota_settings.tool_output_cap_bytes as usize;
        set.gen_tag = Some(gen_tag.to_owned());
        set.files_only = in_draft;
        if !set.files_only {
            if pilot_enabled && self.shared.pilot().status().state.connected() {
                set.mcp.extend(pilot_mcp_defs());
            }
            set.mcp.append(&mut extra_mcp);
        }
        set
    }

    /// Collect enabled in-process Kling, Research (when Research mode is ON),
    /// and Orchestrator V3 (`mesa-agents`, when Orchestrator mode is active) MCP schemas.
    async fn builtin_api_mcp_defs(&self) -> Vec<McpToolDef> {
        let Some(data) = self.load_app_data().await else {
            return Vec::new();
        };
        let research_on = self.section.settings.research_mode;
        let orchestrator_on = self.section.settings.enabled;
        let mut defs = Vec::new();
        for server in data.mcp_servers.iter().filter(|s| s.enabled) {
            if server.is_kling() {
                defs.extend(crate::kling::mcp::api_tool_defs(&self.shared.kling()).await);
            } else if server.is_agents() {
                if orchestrator_on {
                    defs.extend(crate::agents::mcp::api_tool_defs());
                }
            } else if let Some(site) = crate::web_mcp::WebMcpSite::from_server_id(&server.id) {
                if research_on {
                    defs.extend(crate::web_mcp::mcp::api_tool_defs(site));
                }
            }
        }
        defs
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
            run_id: message_id.to_owned(),
            ..LiveGen::new(
                generation_id,
                session_id,
                provider_id,
                model_id,
                token.clone(),
            )
        };
        let already_live = self.gens.contains_key(message_id);
        if let Some(prev) = self.gens.insert(message_id.to_owned(), gen) {
            prev.token.cancel();
            // The replaced generation can never act again; only its own
            // generation id is forgotten, so the replacement is untouched.
            let pilot = self.shared.pilot();
            pilot.release_owner(&prev.run_id, prev.generation_id);
            pilot.release_harness(&prev.run_id, prev.generation_id);
        }
        if !already_live {
            self.keepalive_begin();
        }
        LiveGenHandle {
            generation_id,
            token,
        }
    }

    /// Pin the local provider to on-device inference and load the
    /// resolved model file, refresh the idle timer and return the
    /// auto-start handle the generation task must ensure before its first
    /// stream. Remote providers pass through untouched (`None`).
    pub(super) fn prepare_local_llm(
        &mut self,
        request: &mut GenerationRequest,
    ) -> Option<crate::local_llm::LocalLlmEnsure> {
        if !crate::provider::is_local_provider(&request.provider_id) {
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
        let engine = self.local_llm_ensure(model_file)?;
        self.drop_other_preparation(&engine.request);
        Some(engine)
    }

    /// Insert live state and spawn the cancellable HTTP task.
    async fn spawn_generation(
        &mut self,
        message_id: &str,
        session_id: &str,
        mut request: GenerationRequest,
        tool_workspace: Option<ToolWorkspace>,
    ) {
        let mut local_llm = self.prepare_local_llm(&mut request);
        if request.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
            for gen in self
                .gens
                .values()
                .filter(|gen| gen.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID)
            {
                gen.token.cancel();
            }
            if let Some(ensure) = local_llm.as_mut() {
                ensure.preempt = true;
            }
        }
        let hint = request
            .turns
            .iter()
            .rev()
            .find(|turn| turn.role == MessageRole::User)
            .map_or(String::new(), |turn| turn.content.clone());
        // Answers that change nothing do not have to wait for it.
        let before = self.begin_checkpoint(message_id, session_id).await;
        if let Some(set) = request.tool_set.as_mut() {
            set.before.clone_from(&before);
        }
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
            gen.before = before;
            gen.vision_images = vision_images;
        }
        // MCP execution needs the live in-process services.
        let pilot = tool_workspace.as_ref().map(|_| self.shared.pilot());
        let kling = Some(self.shared.kling());
        let web_mcp = Some(self.shared.web_mcp());
        let agents = self.section.settings.enabled.then(|| self.shared.agents());
        // A model without tools has no steps between which it could read anything.
        let has_steps = |set: &ToolSet| !set.only_desk || !set.mcp.is_empty();
        let words = request.tool_set.as_ref().is_some_and(has_steps).then(|| {
            let (say, words) = mpsc::unbounded_channel();
            if let Some(gen) = self.gens.get_mut(message_id) {
                gen.steer = Some(say);
                gen.steerable = true;
            }
            words
        });
        let job = GenerationJob {
            message_id: message_id.to_owned(),
            generation_id: handle.generation_id,
            request,
            client: self.http_client(),
            token: handle.token,
            events: self.gen_tx.clone(),
            tool_workspace,
            pilot,
            kling,
            web_mcp,
            agents,
            local_llm,
            unattended: false,
            words,
        };
        tokio::spawn(run_generation(job));
    }

    /// Cancel every generation belonging to one session; finalization follows.
    pub(super) fn on_cancel_generation(&self, session_id: &str) {
        self.shared.agents().cancel_chat_workers(session_id);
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
        self.shared.agents().cancel_chat_workers(session_id);
        self.open_cli.take_if(|cli| cli.session_id == session_id);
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
                pilot.release_owner(&gen.run_id, gen.generation_id);
                pilot.release_harness(&gen.run_id, gen.generation_id);
                // Dropped turns never reach `finalize_gen`; release their
                // keep-alive slot here so the count cannot leak.
                self.keepalive_end();
            }
        }
    }

    /// Apply one generation task event to live state and finalize on `Finished`.
    pub(super) async fn on_gen_event(&mut self, ev: GenEvent) {
        let GenEvent {
            message_id: run_id,
            generation_id,
            kind,
        } = ev;
        let message_id = self.message_of(run_id.clone(), generation_id);
        let mut cli_session = None;
        let mut tool_call_event = false;
        let kind = match kind {
            GenEventKind::Plan(id, limits) => {
                return self.keep_plan(id, limits, false).await;
            }
            GenEventKind::TryingAgain(reason) => {
                let text = format!("No answer yet: {reason}. Trying again…");
                return self.emit_notice("chat", false, text).await;
            }
            kind => kind,
        };
        let mut cli_started = false;
        let mut read = None;
        let mut ready = false;
        let mut step_done = false;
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
                        push_pending_delta(&mut gen.pending_stream, text, thinking);
                    }
                    gen.dirty = true;
                    None
                }
                GenEventKind::ToolCall(delta) => {
                    tool_call_event = true;
                    gen.tool_since_text = true;
                    record_trace_tool_call(gen, &delta);
                    gen.has_acted |= crate::provider::is_acting(&delta.name);
                    if delta.result.is_none() {
                        gen.open_calls.insert(delta.id.clone());
                    } else {
                        gen.open_calls.remove(&delta.id);
                        step_done = gen.open_calls.is_empty();
                        gen.completed_tool_calls.push(delta.clone());
                    }
                    gen.pending_stream.push(PendingStreamChunk::Tool(delta));
                    gen.dirty = true;
                    None
                }
                GenEventKind::IterationText(text) => {
                    begin_trace_iteration(gen, text);
                    None
                }
                GenEventKind::Capped => {
                    gen.tool_capped = true;
                    None
                }
                GenEventKind::Started => {
                    // Only the live generation reaches here: a stale or
                    // replaced one was dropped above.
                    cli_started = true;
                    None
                }
                // Handled above: it belongs to no answer.
                GenEventKind::Plan(..) | GenEventKind::TryingAgain(_) => None,
                GenEventKind::Steerable => {
                    gen.steerable = true;
                    ready = true;
                    None
                }
                GenEventKind::OnePromptOnly => {
                    self.agy_one_prompt = true;
                    None
                }
                GenEventKind::StaysOpen => {
                    gen.stays_open = true;
                    None
                }
                GenEventKind::SteerRead(id) => {
                    read = Some(id);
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
                    let status = match status {
                        MessageStatus::Cancelled if gen.makes_way => MessageStatus::Complete,
                        status => status,
                    };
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
                .confirm_harness_started(&run_id, generation_id);
        }
        if let Some(queue_id) = read {
            self.answer_below(&message_id, &queue_id).await;
        }
        if ready {
            let session_id = self.gens.get(&message_id).map(|gen| gen.session_id.clone());
            if let Some(session_id) = session_id {
                self.hand_over_waiting(&session_id).await;
            }
        }
        if step_done {
            self.make_way(&message_id);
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

    /// Coalesce pending deltas at ~30 Hz and checkpoint text into SQLite.
    pub(super) async fn flush_generations(&mut self) {
        // Table seats and the Chair stream as `TableSeatDelta`, never as chat
        // `StreamDelta`: look their labels up before the mutable gen sweep.
        let mut seat_meta: std::collections::HashMap<String, (String, u32, String, u32)> =
            std::collections::HashMap::new();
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
        let mut frames: Vec<DaemonBody> = Vec::new();
        let mut progress: Vec<(String, String, String)> = Vec::new();
        for (id, gen) in self.gens.iter_mut() {
            if gen.table_run_id.is_some() {
                // Seat tool calls ride the seat's thinking delta instead
                // of being silently discarded.
                let (mut text_delta, mut thinking_delta) = (String::new(), String::new());
                for chunk in std::mem::take(&mut gen.pending_stream) {
                    match chunk {
                        PendingStreamChunk::Delta { text, thinking } => {
                            text_delta.push_str(&text);
                            thinking_delta.push_str(&thinking);
                        }
                        PendingStreamChunk::Tool(tool_call) => {
                            thinking_delta.push_str(&tool_call_line(&tool_call));
                        }
                    }
                }
                gen.dirty = false;
                if !text_delta.is_empty() || !thinking_delta.is_empty() {
                    let (run_id, seat_index, label, round) = seat_meta
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| (String::new(), 0, "Seat".to_owned(), 1));
                    frames.push(DaemonBody::TableSeatDelta(TableSeatDelta {
                        run_id,
                        seat_id: id.clone(),
                        seat_index,
                        label,
                        round,
                        text_delta,
                        thinking_delta,
                    }));
                }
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
        self.queued.clear();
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
        let billing = mesa_core::billing_for(&gen.provider_id, &harness, &gen.model_id);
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
        let Some(gen) = self.gens.remove(message_id) else {
            return;
        };
        // The request is over: forget its pilot ownership. A request the
        // user stopped must not bring the user back automatically.
        let pilot = self.shared.pilot();
        let owner_stopped = pilot.release_owner(&gen.run_id, gen.generation_id);
        let harness_stopped = pilot.release_harness(&gen.run_id, gen.generation_id);
        let user_stopped = owner_stopped || harness_stopped;
        // Every ending path (complete / error / Stop) drops this turn's
        // pending prompts; the blocked run already unwound by now.
        self.clear_permissions_for_message(message_id).await;
        let session_id = gen.session_id.clone();
        let run_id = gen.run_id.clone();
        self.take_back(&session_id, gen.generation_id).await;
        let section_run = gen.section_run_id.clone();
        let table_run = gen.table_run_id.clone();
        // The turn's own left-Mesa record; the service-side tagged /
        // untagged records are consumed inside `auto_return_pilot`.
        let pilot_left = gen.pilot_left_mesa;
        // The shared untagged slot belongs to a live harness turn; this
        // (already removed) turn may only take it when no *other* live
        // generation is a harness run.
        let other_untagged_live = self.gens.iter().any(|(other_id, other)| {
            other_id != message_id && HarnessId::parse(&other.provider_id).is_some()
        });
        // A background turn cannot show its result in the UI until resume.
        // Only chat turns notify here: sections and seats are part of a run
        // whose terminal finalizer posts exactly one summary instead.
        if section_run.is_none()
            && table_run.is_none()
            && status != MessageStatus::Cancelled
            && !self.shared.host_status().ui_foreground
            && !self.own_tasks.desk.is_told_elsewhere(&session_id)
        {
            // What a model does by itself says what it is about.
            let title = own_words(&gen.prompt_hint).map_or("Mesa", |(name, _)| name);
            let body = match status {
                MessageStatus::Complete if title == "Mesa" => "Reply ready",
                MessageStatus::Complete => gen.content.as_str(),
                _ => "Generation failed",
            };
            self.notify_about(&session_id, title, body);
        }
        if let Some(run_id) = table_run {
            self.record_gen_usage(&gen, message_id);
            let run_key = run_id.clone();
            let output = section_output(&gen);
            self.finish_table_seat(&run_id, message_id, status, error_text, output)
                .await;
            // Only the last finishing seat brings the user back.
            if !self.group_run_open(&run_key, true) {
                self.auto_return_pilot(None, pilot_left, other_untagged_live, user_stopped)
                    .await;
            }
            // Release a chat turn queued while the table was running BEFORE
            // dropping this slot so `insert_live_gen` acquires its slot first.
            self.drain_session(&session_id).await;
            self.sync_pilot_status().await;
            // Each seat holds its own keep-alive slot, released at its own
            // finalize even while sibling seats keep the host active.
            self.keepalive_end();
            return;
        }
        if let Some(run_id) = section_run {
            self.record_gen_usage(&gen, message_id);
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
            // Only the last finishing section brings the user back.
            if !self.group_run_open(&run_key, false) {
                self.auto_return_pilot(None, pilot_left, other_untagged_live, user_stopped)
                    .await;
            }
            // Release a chat turn queued while sections were running BEFORE
            // dropping this slot so `insert_live_gen` acquires its slot first.
            self.drain_session(&session_id).await;
            self.sync_pilot_status().await;
            // Each section holds its own keep-alive slot, released at its
            // own finalize even while sibling sections keep the host active.
            self.keepalive_end();
            return;
        }
        // The other CLIs say after an answer how much of the plan is used.
        if gen.provider_id == HarnessId::Agy.provider_id() {
            self.read_plan_if_older(HarnessId::Agy, AGY_PLAN_AGE_MS);
        }
        // Releasing the last harness after a Pilot call invalidates its
        // connection. Let that process exit and resume its chat on a fresh one.
        let bridge_intact = gen
            .cli
            .as_ref()
            .and_then(|cli| cli.pilot)
            .is_none_or(|lease| pilot.bridge_is_current(lease));
        let open = (gen.stays_open && status == MessageStatus::Complete && bridge_intact)
            .then(|| (gen.cli.clone(), gen.steer.clone()));
        self.close_message(gen, message_id, status, error_text.clone())
            .await;
        self.own_task_ended(&session_id, status, error_text.as_deref())
            .await;
        if let Some((Some(setup), Some(say))) = open {
            self.open_cli = Some(OpenCli {
                session_id: session_id.clone(),
                setup,
                say,
            });
        }
        // Complete, Error and Cancelled all land here: when the turn left
        // Mesa for another app, bring the user back before the next
        // queued turn starts in the foreground.
        self.auto_return_pilot(Some(&run_id), pilot_left, other_untagged_live, user_stopped)
            .await;
        // Drain before releasing this turn's keep-alive slot so a queued next
        // turn acquires its slot in `insert_live_gen` without a WakeLock gap.
        self.drain_session(&session_id).await;
        self.sync_pilot_status().await;
        self.keepalive_end();
    }

    /// Persist and announce one finished chat message.
    async fn close_message(
        &mut self,
        gen: LiveGen,
        message_id: &str,
        status: MessageStatus,
        error_text: Option<String>,
    ) {
        let session_id = gen.session_id.clone();
        let hint = gen.prompt_hint.clone();
        // Only what has done something can have changed files.
        let before = gen.before.clone().filter(|_| gen.has_acted);
        let (usage_cost, usage_billing) = self.record_gen_usage(&gen, message_id);
        // Tool calls persist as the structured trace (below), never as
        // thinking text: cold-start replay renders them as pills and the
        // next turn expands them back into tool turns. Built before the
        // pending fields move out of `gen`; the deltas only reach the UI.
        let git_token = self.shared.provider_key("git_pat");
        let tool_trace = finish_trace_json(&gen, git_token.as_deref());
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
        // Even a stopped turn can leave edits worth diffing and reverting.
        let taken = match before {
            Some(before) => before.taken_soon().await,
            None => None,
        };
        if let Some(pending) = taken {
            self.finish_checkpoint(pending, message_id, &session_id, &hint)
                .await;
        }
        self.follow_code();
    }

    /// The message a run writes now. It is another one than at the start once the run
    /// answers words that came while it worked.
    pub(super) fn message_of(&self, run_id: String, generation_id: u64) -> String {
        if self.gens.contains_key(&run_id) {
            return run_id;
        }
        let now = self
            .gens
            .iter()
            .find(|(_, gen)| gen.generation_id == generation_id);
        now.map_or(run_id, |(id, _)| id.clone())
    }

    /// The agent has read words that were handed over while it worked: they go into the
    /// chat, what it wrote so far becomes a finished message, and the same run goes on below.
    async fn answer_below(&mut self, message_id: &str, queue_id: &str) {
        let Some((session_id, generation_id)) = self
            .gens
            .get(message_id)
            .map(|gen| (gen.session_id.clone(), gen.generation_id))
        else {
            return;
        };
        let turn = self.queued.get_mut(&session_id).and_then(|rows| {
            let at = rows.iter().position(|row| row.id == queue_id)?;
            Some(rows.remove(at))
        });
        // Taken back in the same moment.
        let Some(turn) = turn else {
            return;
        };
        self.emit_queue(&session_id).await;
        let Some(done) = self.gens.remove(message_id) else {
            return;
        };
        let (provider_id, model_id) = (done.provider_id.clone(), done.model_id.clone());
        let next = LiveGen {
            run_id: done.run_id.clone(),
            steer: done.steer.clone(),
            steerable: done.steerable,
            open_calls: done.open_calls.clone(),
            cli: done.cli.clone(),
            pilot_left_mesa: done.pilot_left_mesa,
            prompt_hint: turn.text.clone(),
            ..LiveGen::new(
                generation_id,
                &session_id,
                &provider_id,
                &model_id,
                done.token.clone(),
            )
        };
        self.close_message(done, message_id, MessageStatus::Complete, None)
            .await;
        self.pending_turn_attachments = turn.attachments;
        let below = self.insert_turns(&session_id, &turn.text).await;
        self.pending_turn_attachments.clear();
        let before = self.begin_checkpoint(&below, &session_id).await;
        self.gens.insert(below, LiveGen { before, ..next });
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
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetSession {
            id: id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(session)) => session,
            _ => None,
        }
    }

    /// Read the bounded history and provider config for a new turn.
    pub(super) async fn load_generation_context(
        &self,
        session_id: &str,
        provider_id: &str,
    ) -> GenerationContext {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadGenerationContext {
            session_id: session_id.to_owned(),
            provider_id: provider_id.to_owned(),
            history_limit: HISTORY_LIMIT,
            reply,
        });
        match receiver.await {
            Ok(Ok(ctx)) => ctx,
            _ => GenerationContext {
                history: Vec::new(),
                provider: None,
                skills: Vec::new(),
                files: Vec::new(),
            },
        }
    }

    /// The user is writing: do now what the question would wait for.
    pub(super) async fn on_typing(&mut self, provider_id: &str) {
        self.open_line(provider_id).await;
        // CLIs look at the project themselves, and what works now may still change it.
        let old = self.looked.as_ref().map(|looked| looked.at.elapsed());
        if is_harness_provider(provider_id)
            || !self.gens.is_empty()
            || old.is_some_and(|age| age < LOOK_AGAIN)
        {
            return;
        }
        let Some(project_id) = self.active_project_id().await else {
            return;
        };
        let projects = self.load_app_data().await.unwrap_or_default().projects;
        let Some(project) = projects.into_iter().find(|one| one.id == project_id) else {
            return;
        };
        let (launcher, root) = (self.shared.launcher(), self.shared.workspace_root());
        self.looked = Some(Looked {
            project_id,
            at: Instant::now(),
            found: tokio::spawn(async move {
                collect_workspace_context(launcher.as_ref(), &root, &project).await
            }),
        });
    }

    /// The project as it is now, or as it was a moment ago.
    async fn look_at(&mut self, project: &ProjectSummary) -> Option<WorkspaceContext> {
        let looked = self
            .looked
            .take()
            .filter(|looked| looked.project_id == project.id && looked.at.elapsed() < LOOK_LASTS);
        if let Some(looked) = looked {
            if let Ok(Some(found)) = looked.found.await {
                return Some(found);
            }
        }
        let launcher = self.shared.launcher();
        collect_workspace_context(launcher.as_ref(), &self.shared.workspace_root(), project).await
    }

    /// Connect to the service while the user is still writing. The message then goes out
    /// on the open connection. Nothing of the text is sent.
    async fn open_line(&mut self, provider_id: &str) {
        if is_harness_provider(provider_id) || !self.shared.has_provider_key(provider_id) {
            return;
        }
        let Some(config) = self.load_provider_config(provider_id).await else {
            return;
        };
        let request = self.http_client().head(config.base_url);
        tokio::spawn(async move {
            // The answer does not matter, only that there is a connection now.
            let _ = request.timeout(OPEN_LINE_TIMEOUT).send().await;
        });
    }

    /// Build the HTTP client once and clone its cheap handle per turn.
    pub(super) fn http_client(&mut self) -> reqwest::Client {
        if self.http.is_none() {
            self.http = Some(build_client());
        }
        self.http.clone().expect("http client is initialized")
    }
}

/// Keep the last `count` messages, and of those only the words.
fn forget_all_but(history: &mut Vec<ChatMessage>, count: usize) {
    history.drain(..history.len().saturating_sub(count));
    for message in history {
        message.tool_trace.clear();
        message.thinking_steps.clear();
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

/// Why this message cannot go out, in words for the user. A picture needs no words with it.
/// Only the provider id is ever logged — never the message text.
fn cannot_send(text: &str, files: bool, provider_id: &str) -> Option<&'static str> {
    if text.trim().is_empty() && !files {
        return Some("There is nothing to send");
    }
    if text.len() > MAX_USER_TEXT_BYTES {
        return Some("This text is too long for one message. Attach it as a file");
    }
    if !is_chat_provider(provider_id) {
        log::warn!("rejecting message for unknown provider: {provider_id}");
        return Some("Choose a model first");
    }
    None
}

/// The words of a message as a model gets them, with those of its text files. A message can
/// be only a picture, and then its name stands for the words.
fn words_for_model(message: &ChatMessage, files: &[StagedAttachment], most: usize) -> String {
    let mut words = message.content.clone();
    if words.trim().is_empty() && !message.attachment_names.is_empty() {
        words = format!(
            "[Sent without words: {}]",
            message.attachment_names.join(", ")
        );
    }
    let texts: Vec<String> = files
        .iter()
        .filter_map(attachments::text::words_of)
        .collect();
    if texts.is_empty() {
        return words;
    }
    let texts = texts.join("\n\n");
    let cut = texts.char_indices().nth(most);
    let cut = cut.map_or(texts.len(), |(at, _)| at);
    format!("{}\n\n{}", words.trim_end(), &texts[..cut])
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
    let arguments = serde_json::from_str(&delta.arguments)
        .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()));
    ParsedToolCall {
        id: delta.id.clone(),
        name: delta.name.clone(),
        arguments,
        thought_signature: None,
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
    let mut call = ToolTraceCall {
        id: delta.id.clone(),
        name: delta.name.clone(),
        arguments: delta.arguments.clone(),
        at: u32::try_from(gen.content.len()).ok(),
    };
    match iteration.calls.iter_mut().find(|c| c.id == call.id) {
        Some(existing) => {
            call.at = existing.at;
            *existing = call;
        }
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
#[path = "gen_ops_tests.rs"]
mod tests;
