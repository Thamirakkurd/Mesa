//! Actor wiring for Table Mode roundtables.
//!
//! Round 1 spawns every seat as an isolated generation (no chat history, no
//! resumed CLI session), Round 2 optionally cross-critiques anonymized
//! answers, and the Chair synthesizes the consensus. Seats stream as
//! `TableSeatDelta` frames and persist through the FIFO writer thread.

use mesa_core::{new_id, now_ms};
use mesa_proto::{
    ChatMessage, ClientBody, DaemonBody, HarnessId, MessageRole, MessageStatus, TableHandoff,
    TableHandoffTarget, TableRunStatus, TableRunSummary, TableSeatRef, TableSeatStatus,
    TableSeatSummary, TableStart, TableSynthesis, ThinkingLevel,
};

use super::harness_gen_ops::selected_harness_model;
use super::Session;
use crate::conv_writer::ConvCmd;
use crate::generation::{run_generation, GenerationJob};
use crate::harness::{self, HarnessRun};
use crate::provider::{ChatTurn, GenerationRequest, ToolSet, ToolWorkspace};
use crate::table::{self, SeatAnswer};

/// Separator between a seat's preserved Round 1 answer and its Round 2
/// critique inside the single persisted seat row.
const ROUND2_MARKER: &str = "\n\n--- Round 2 critique ---\n";

/// Current phase of one live table run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TablePhase {
    Round1,
    Round2,
    Chair,
}

/// Immutable spawn inputs retained for one live table run.
#[derive(Clone)]
pub(super) struct TableContext {
    pub(super) session_id: String,
    pub(super) prompt: String,
    pub(super) chair: TableSeatRef,
    pub(super) read_only_ctx: bool,
    pub(super) cross_critique: bool,
    pub(super) phase: TablePhase,
    /// Round 1 answers snapshot, captured before Round 2 overwrites seats.
    pub(super) r1_answers: Vec<SeatAnswer>,
    /// Live generation id of the Chair synthesis, while it runs.
    pub(super) chair_gen_id: Option<String>,
}

impl Session {
    /// Dispatch Table Mode control bodies.
    pub(super) async fn on_table_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::StartTableTurn { session_id, start } => {
                self.start_table_run(&session_id, start).await;
            }
            ClientBody::CancelTableRun { run_id } => self.cancel_table_run(&run_id).await,
            ClientBody::TableHandoff(handoff) => self.table_handoff(handoff).await,
            _ => {}
        }
    }

    /// Validate, persist and fan out one blind Round 1 to every seat.
    pub(super) async fn start_table_run(&mut self, session_id: &str, start: TableStart) {
        if let Err(message) = start.validate() {
            self.emit_notice("table", false, message).await;
            return;
        }
        // A fresh "New chat" carries no session id yet (the drawer only
        // deselects). Create + select the session on first send from the
        // chair (or first seat) ref, and broadcast a snapshot so the UI
        // adopts it before any seat output arrives, instead of rejecting
        // the send with "Select a chat session first".
        let created_session = if session_id.trim().is_empty() {
            let (provider_id, model_id) = if !start.chair.provider_id.trim().is_empty() {
                (
                    start.chair.provider_id.clone(),
                    start.chair.model_id.clone(),
                )
            } else if let Some(seat) = start.seats.first() {
                (seat.provider_id.clone(), seat.model_id.clone())
            } else {
                (String::new(), String::new())
            };
            match self
                .resolve_session(
                    session_id,
                    &start.prompt,
                    &provider_id,
                    &model_id,
                    ThinkingLevel::Medium,
                )
                .await
            {
                Some(id) => Some(id),
                None => {
                    self.emit_notice("table", false, "Could not create a chat session")
                        .await;
                    return;
                }
            }
        } else {
            None
        };
        let session_id = created_session.as_deref().unwrap_or(session_id);
        if self.gens.values().any(|gen| gen.session_id == session_id) {
            self.emit_notice("table", false, "Session is busy; wait for its turn")
                .await;
            return;
        }
        let live = self.table.runs.values().any(|run| {
            run.session_id == session_id
                && matches!(
                    run.status,
                    TableRunStatus::Running
                        | TableRunStatus::CrossCritique
                        | TableRunStatus::Synthesizing
                )
        });
        if live {
            self.emit_notice("table", false, "A table is already running in this session")
                .await;
            return;
        }
        let run_id = new_id("tbl");
        let seats: Vec<TableSeatSummary> = table::plan_seats(&start.seats)
            .into_iter()
            .map(|plan| TableSeatSummary {
                id: new_id("seat"),
                run_id: run_id.clone(),
                session_id: session_id.to_owned(),
                seat_index: plan.seat_index,
                label: plan.label,
                provider_id: plan.provider_id,
                model_id: plan.model_id,
                round: 1,
                content: String::new(),
                error: String::new(),
                status: TableSeatStatus::Pending,
            })
            .collect();
        let run = TableRunSummary {
            id: run_id.clone(),
            session_id: session_id.to_owned(),
            prompt: start.prompt.clone(),
            chair: start.chair.clone(),
            read_only_ctx: start.read_only_ctx,
            cross_critique: start.cross_critique,
            status: TableRunStatus::Running,
            seats,
            synthesis: String::new(),
            created_at_ms: now_ms(),
        };
        self.conv(ConvCmd::UpsertTableRun { run: run.clone() });
        for seat in &run.seats {
            self.conv(ConvCmd::UpsertTableSeat { seat: seat.clone() });
        }
        self.emit_table_run(&run).await;
        self.table.runs.insert(run_id.clone(), run);
        self.prune_table_runs();
        self.table.contexts.insert(
            run_id.clone(),
            TableContext {
                session_id: session_id.to_owned(),
                prompt: start.prompt.clone(),
                chair: start.chair,
                read_only_ctx: start.read_only_ctx,
                cross_critique: start.cross_critique,
                phase: TablePhase::Round1,
                r1_answers: Vec::new(),
                chair_gen_id: None,
            },
        );
        self.spawn_round1(&run_id, &start.prompt).await;
    }

    /// Mark every seat running, then spawn each blind Round 1 generation.
    async fn spawn_round1(&mut self, run_id: &str, prompt: &str) {
        let seats = self.mark_seats_running(run_id, 1, false).await;
        for seat in seats {
            if let Err(reason) = self
                .spawn_table_generation(
                    &seat.id,
                    &seat.session_id,
                    &seat.provider_id,
                    &seat.model_id,
                    prompt,
                    run_id,
                )
                .await
            {
                self.fail_table_seat(run_id, &seat.id, reason).await;
            }
        }
        // Every seat failed to start: settle the run instead of stranding it.
        self.advance_table_run(run_id).await;
    }

    /// Flip seats to Running (persisted) and return their spawn rows.
    /// `only_completed` restricts Round 2 to seats that answered in Round 1.
    async fn mark_seats_running(
        &mut self,
        run_id: &str,
        round: u32,
        only_completed: bool,
    ) -> Vec<TableSeatSummary> {
        let mut spawned = Vec::new();
        if let Some(run) = self.table.runs.get_mut(run_id) {
            for seat in &mut run.seats {
                let eligible = !only_completed || seat.status == TableSeatStatus::Completed;
                if eligible {
                    seat.round = round;
                    seat.status = TableSeatStatus::Running;
                    seat.error.clear();
                    // Round 2 keeps the Round 1 answer in the row; the
                    // critique is appended behind ROUND2_MARKER on finish
                    // so saved runs retain both rounds.
                    spawned.push(seat.clone());
                }
            }
        }
        for seat in &spawned {
            self.conv(ConvCmd::UpsertTableSeat { seat: seat.clone() });
        }
        if let Some(run) = self.table.runs.get(run_id).cloned() {
            self.emit_table_run(&run).await;
        }
        spawned
    }

    /// Spawn one isolated generation for a seat or the Chair.
    ///
    /// Returns the failure reason when the generation cannot start at all
    /// (no key, harness not ready, no launcher); stream failures arrive
    /// later as terminal generation events.
    async fn spawn_table_generation(
        &mut self,
        message_id: &str,
        session_id: &str,
        provider_id: &str,
        model_id: &str,
        prompt: &str,
        run_id: &str,
    ) -> Result<(), String> {
        if let Some(harness) = HarnessId::parse(provider_id) {
            return self
                .spawn_table_harness(message_id, session_id, harness, model_id, prompt, run_id)
                .await;
        }
        self.spawn_table_api(
            message_id,
            session_id,
            provider_id,
            model_id,
            prompt,
            run_id,
        )
        .await
    }

    /// Run one seat on a hosted CLI harness with no resumed history.
    async fn spawn_table_harness(
        &mut self,
        message_id: &str,
        session_id: &str,
        harness: HarnessId,
        model_id: &str,
        prompt: &str,
        run_id: &str,
    ) -> Result<(), String> {
        if !self.harnesses[harness_index(harness)].accepts_turns() {
            return Err(format!("{} is not ready", harness_label(harness)));
        }
        let Some(launcher) = self.shared.launcher() else {
            return Err("Shell launcher unavailable".to_owned());
        };
        let read_only_ctx = self
            .table
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.read_only_ctx);
        let permission_mode = self.harness_prefs.get(harness).permission_mode.clone();
        // Without read-only context the seat gets no project cwd at all;
        // with it, the seat debates the repo in plan mode (below).
        let guest_cwd = if read_only_ctx {
            self.active_project_dir()
                .await
                .map(|dir| format!("/workspace/{dir}"))
        } else {
            None
        };
        let handle = self.tag_table_gen(message_id, session_id, harness.as_str(), model_id, run_id);
        let table_tx = if harness == HarnessId::Claude {
            Some(self.permission_tx())
        } else {
            None
        };
        let table_model = selected_harness_model(model_id, "");
        let effort = self.session_harness_effort(harness, session_id).await;
        let run = HarnessRun {
            id: harness,
            message_id: message_id.to_owned(),
            generation_id: handle.generation_id,
            token: handle.token,
            events: self.gen_tx.clone(),
            launcher,
            workspace: Some(self.shared.workspace_root()),
            guest_cwd,
            prompt: prompt.to_owned(),
            model: table_model.clone(),
            permission_mode,
            // Table seats debate, they never write: parallel writable
            // seats in one checkout would race each other, so harness
            // seats run read-only (permission args per harness). The
            // `plan_mode` flag only auto-handles Claude's ExitPlanMode
            // tool, so it is not forced for every harness (notably agy).
            read_only: true,
            resume: None,
            fresh_prompt: None,
            steer: None,
            extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
            permission_tx: table_tx,
            chat_session_id: session_id.to_owned(),
            source_label: format!("Table · {table_model}"),
            plan_mode: harness == HarnessId::Claude,
            effort,
            pilot: None,
        };
        tokio::spawn(harness::run(run));
        Ok(())
    }

    /// Run one seat on a direct API provider (workspace block + read-only
    /// tools when the run's read-only context is on).
    async fn spawn_table_api(
        &mut self,
        message_id: &str,
        session_id: &str,
        provider_id: &str,
        model_id: &str,
        prompt: &str,
        run_id: &str,
    ) -> Result<(), String> {
        let read_only_ctx = self
            .table
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.read_only_ctx);
        let ctx = self.load_generation_context(session_id, provider_id).await;
        let provider = ctx.provider.clone().unwrap_or_default();
        if mesa_proto::provider_needs_api_key(provider_id)
            && !self.shared.has_provider_key(provider_id)
        {
            let display = if provider.display_name.trim().is_empty() {
                provider_id
            } else {
                provider.display_name.as_str()
            };
            return Err(format!(
                "No API key set for {display}. Open Providers & Models to add a key."
            ));
        }
        let api_key = self.shared.provider_key(provider_id).unwrap_or_default();
        let mut turns = Vec::new();
        let mut tool_set = None;
        let mut tool_workspace = None;
        if read_only_ctx {
            if let Some(workspace) = self.workspace_turn_context(session_id).await {
                turns.push(ChatTurn::new(MessageRole::System, workspace.block));
                // Read-only workspace context also offers the read-only
                // tools (never write/run), so a seat can inspect the repo.
                let launcher = self.shared.launcher();
                if launcher.is_some() {
                    let mut set = ToolSet::read_only();
                    set.tool_output_cap_bytes = self.quota_settings.tool_output_cap_bytes as usize;
                    set.gen_tag = Some(message_id.to_owned());
                    tool_set = Some(set);
                }
                tool_workspace = Some(ToolWorkspace {
                    workspace: self.shared.workspace_root(),
                    root_path: workspace.root_path,
                    launcher,
                    extra_env: Vec::new(),
                });
            }
        }
        turns.push(ChatTurn::new(MessageRole::User, prompt.to_owned()));
        let request = GenerationRequest {
            provider_id: provider_id.to_owned(),
            base_url: provider.base_url.clone(),
            api_key,
            model: model_id.trim().to_owned(),
            thinking: ThinkingLevel::default(),
            turns,
            session_id: session_id.to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            // Read-only workspace tools when the run's context is on;
            // truncation auto-continue still applies inside the engine.
            tool_set,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: self.quota_settings.clone(),
        };
        let handle =
            self.tag_table_gen(message_id, session_id, provider_id, &request.model, run_id);
        // Local seats pin the loopback base, load the resolved model file
        // and auto-start `llama-server` like single-agent chat turns.
        let mut request = request;
        let local_llm = self.prepare_local_llm(&mut request);
        let job = GenerationJob {
            message_id: message_id.to_owned(),
            generation_id: handle.generation_id,
            request,
            client: self.http_client(),
            token: handle.token,
            events: self.gen_tx.clone(),
            tool_workspace,
            pilot: None,
            local_llm,
            unattended: true,
            words: None,
        };
        tokio::spawn(run_generation(job));
        Ok(())
    }

    /// Insert live state for a seat/Chair and tag it with its table run.
    fn tag_table_gen(
        &mut self,
        message_id: &str,
        session_id: &str,
        provider_id: &str,
        model_id: &str,
        run_id: &str,
    ) -> crate::session::gen_ops::LiveGenHandle {
        let handle = self.insert_live_gen(message_id, session_id, provider_id, model_id);
        if let Some(gen) = self.gens.get_mut(message_id) {
            gen.table_run_id = Some(run_id.to_owned());
        }
        handle
    }

    /// Mark one seat failed before its generation could start.
    ///
    /// Deliberately does not advance the run: spawn loops call
    /// [`Self::advance_table_run`] once after every spawn settles, which
    /// keeps the async call graph acyclic.
    async fn fail_table_seat(&mut self, run_id: &str, seat_id: &str, reason: String) {
        let changed = {
            let Some(run) = self.table.runs.get_mut(run_id) else {
                return;
            };
            let Some(seat) = run.seats.iter_mut().find(|seat| seat.id == seat_id) else {
                return;
            };
            seat.status = TableSeatStatus::Failed;
            seat.error = reason;
            seat.clone()
        };
        self.persist_seat(changed).await;
    }

    /// Apply one seat's terminal generation event and advance the run.
    pub(super) async fn finish_table_seat(
        &mut self,
        run_id: &str,
        seat_id: &str,
        status: MessageStatus,
        error_text: Option<String>,
        output: String,
    ) {
        let is_chair = self
            .table
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.chair_gen_id.as_deref() == Some(seat_id));
        if is_chair {
            self.finish_chair(run_id, status, error_text, output).await;
            return;
        }
        let run_cancelled = self
            .table
            .runs
            .get(run_id)
            .is_some_and(|run| run.status == TableRunStatus::Cancelled);
        let seat_status = if run_cancelled || status == MessageStatus::Cancelled {
            TableSeatStatus::Cancelled
        } else if status == MessageStatus::Complete {
            TableSeatStatus::Completed
        } else {
            TableSeatStatus::Failed
        };
        let changed = {
            let Some(run) = self.table.runs.get_mut(run_id) else {
                return;
            };
            let Some(seat) = run.seats.iter_mut().find(|seat| seat.id == seat_id) else {
                return;
            };
            seat.status = seat_status;
            seat.content = if seat.round >= 2 && !seat.content.trim().is_empty() {
                if output.trim().is_empty() {
                    seat.content.clone()
                } else {
                    format!("{}{ROUND2_MARKER}{output}", seat.content)
                }
            } else {
                output
            };
            seat.error = match seat_status {
                TableSeatStatus::Completed => String::new(),
                _ => error_text.unwrap_or_default(),
            };
            seat.clone()
        };
        self.persist_seat(changed).await;
        self.advance_table_run(run_id).await;
    }

    /// Persist + emit one seat row change.
    async fn persist_seat(&mut self, seat: TableSeatSummary) {
        let run_id = seat.run_id.clone();
        self.conv(ConvCmd::UpsertTableSeat { seat });
        if let Some(run) = self.table.runs.get(&run_id).cloned() {
            self.emit_table_run(&run).await;
        }
    }

    /// Advance the phase machine until it settles on a live round.
    ///
    /// The decision itself is synchronous ([`Self::table_decision`]); this
    /// loop only executes it, so spawn failures inside a round re-decide
    /// here instead of recursing through nested async calls.
    async fn advance_table_run(&mut self, run_id: &str) {
        loop {
            match self.table_decision(run_id) {
                TableAction::None => return,
                TableAction::CleanupCancelled => {
                    self.finish_cancelled_run(run_id).await;
                    return;
                }
                TableAction::FailEmpty => {
                    self.finish_failed_run(run_id).await;
                    return;
                }
                TableAction::Round2 => self.start_round2(run_id).await,
                TableAction::Chair(round1) => {
                    self.start_chair(run_id, &round1).await;
                    return;
                }
            }
        }
    }

    /// Synchronous phase decision for one run.
    fn table_decision(&self, run_id: &str) -> TableAction {
        let Some(run) = self.table.runs.get(run_id) else {
            return TableAction::None;
        };
        if run.status == TableRunStatus::Cancelled {
            return TableAction::CleanupCancelled;
        }
        let Some(ctx) = self.table.contexts.get(run_id) else {
            return TableAction::None;
        };
        if !table::all_seats_terminal(&run.seats) {
            return TableAction::None;
        }
        match ctx.phase {
            TablePhase::Round1 => {
                let answers = seat_answers(&run.seats);
                if answers.is_empty() {
                    // No seat answered: the Chair would synthesize nothing.
                    TableAction::FailEmpty
                } else if table::should_run_round2(ctx.cross_critique, &answers) {
                    TableAction::Round2
                } else {
                    TableAction::Chair(answers)
                }
            }
            TablePhase::Round2 => {
                let round1 = if ctx.r1_answers.is_empty() {
                    seat_answers(&run.seats)
                } else {
                    ctx.r1_answers.clone()
                };
                TableAction::Chair(round1)
            }
            TablePhase::Chair => TableAction::None,
        }
    }

    /// Snapshot Round 1 answers and spawn the anonymized cross-critique.
    async fn start_round2(&mut self, run_id: &str) {
        let (answers, run_prompt) = {
            let Some(run) = self.table.runs.get(run_id) else {
                return;
            };
            let answers = seat_answers(&run.seats);
            let Some(ctx) = self.table.contexts.get(run_id) else {
                return;
            };
            (answers, ctx.prompt.clone())
        };
        let Some(ctx) = self.table.contexts.get_mut(run_id) else {
            return;
        };
        ctx.phase = TablePhase::Round2;
        ctx.r1_answers = answers.clone();
        if let Some(run) = self.table.runs.get_mut(run_id) {
            run.status = TableRunStatus::CrossCritique;
        }
        if let Some(run) = self.table.runs.get(run_id).cloned() {
            self.conv(ConvCmd::UpsertTableRun { run: run.clone() });
            self.emit_table_run(&run).await;
        }
        let seats = self.mark_seats_running(run_id, 2, true).await;
        for seat in seats {
            let prompt = table::round2_prompt(&run_prompt, seat.seat_index, &answers);
            if let Err(reason) = self
                .spawn_table_generation(
                    &seat.id,
                    &seat.session_id,
                    &seat.provider_id,
                    &seat.model_id,
                    &prompt,
                    run_id,
                )
                .await
            {
                self.fail_table_seat(run_id, &seat.id, reason).await;
            }
        }
    }

    /// Spawn the Chair synthesis over the collected answers.
    async fn start_chair(&mut self, run_id: &str, round1: &[SeatAnswer]) {
        let (chair, session_id, run_prompt) = {
            let Some(ctx) = self.table.contexts.get_mut(run_id) else {
                return;
            };
            ctx.phase = TablePhase::Chair;
            if ctx.r1_answers.is_empty() {
                ctx.r1_answers = round1.to_vec();
            }
            (
                ctx.chair.clone(),
                ctx.session_id.clone(),
                ctx.prompt.clone(),
            )
        };
        if let Some(run) = self.table.runs.get_mut(run_id) {
            run.status = TableRunStatus::Synthesizing;
        }
        if let Some(run) = self.table.runs.get(run_id).cloned() {
            self.conv(ConvCmd::UpsertTableRun { run: run.clone() });
            self.emit_table_run(&run).await;
        }
        let round2: Vec<SeatAnswer> = self
            .table
            .runs
            .get(run_id)
            .map(|run| {
                run.seats
                    .iter()
                    .filter(|seat| seat.round == 2 && seat.status == TableSeatStatus::Completed)
                    .map(|seat| SeatAnswer {
                        seat_index: seat.seat_index,
                        content: critique_part(&seat.content),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let prompt = table::chair_prompt(&run_prompt, round1, &round2);
        let chair_id = new_id("chair");
        if let Some(ctx) = self.table.contexts.get_mut(run_id) {
            ctx.chair_gen_id = Some(chair_id.clone());
        }
        if let Err(reason) = self
            .spawn_table_generation(
                &chair_id,
                &session_id,
                &chair.provider_id,
                &chair.model_id,
                &prompt,
                run_id,
            )
            .await
        {
            self.finish_chair(run_id, MessageStatus::Error, Some(reason), String::new())
                .await;
        }
    }

    /// Apply the Chair's terminal event: persist and emit the synthesis.
    async fn finish_chair(
        &mut self,
        run_id: &str,
        status: MessageStatus,
        _error_text: Option<String>,
        output: String,
    ) {
        let ctx = self.table.contexts.get(run_id).cloned();
        let r1 = ctx
            .as_ref()
            .map(|ctx| ctx.r1_answers.clone())
            .filter(|answers| !answers.is_empty())
            .unwrap_or_else(|| {
                self.table
                    .runs
                    .get(run_id)
                    .map(|run| seat_answers(&run.seats))
                    .unwrap_or_default()
            });
        let cancelled = status == MessageStatus::Cancelled
            || self
                .table
                .runs
                .get(run_id)
                .is_some_and(|run| run.status == TableRunStatus::Cancelled);
        if cancelled {
            self.finish_cancelled_chair(run_id, &output).await;
            return;
        }
        let ok = status == MessageStatus::Complete && !output.trim().is_empty();
        let synthesis = if ok {
            output
        } else {
            table::fallback_synthesis(&r1)
        };
        let final_run = {
            let Some(run) = self.table.runs.get_mut(run_id) else {
                return;
            };
            run.synthesis = synthesis.clone();
            run.status = if ok {
                TableRunStatus::Completed
            } else {
                TableRunStatus::Failed
            };
            run.clone()
        };
        self.conv(ConvCmd::UpsertTableRun {
            run: final_run.clone(),
        });
        self.emit_table_run(&final_run).await;
        self.emit(DaemonBody::TableSynthesis(TableSynthesis {
            run_id: run_id.to_owned(),
            session_id: final_run.session_id.clone(),
            content: synthesis,
            chair_provider_id: final_run.chair.provider_id.clone(),
            chair_model_id: final_run.chair.model_id.clone(),
        }))
        .await;
        let background = !self.shared.host_status().ui_foreground;
        if background {
            let body = if final_run.status == TableRunStatus::Completed {
                "Table run finished"
            } else {
                "Table run failed"
            };
            self.post_notification("Mesa", body).await;
        }
        self.table.forget_context(run_id);
        let text = if ok {
            "Table synthesis finished"
        } else {
            "Chair failed — showing the seats' answers verbatim"
        };
        self.emit_notice("table", ok, text).await;
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// The Chair (or the whole run) was cancelled: settle as Cancelled
    /// without fabricating a "Chair failed" verbatim synthesis. Any partial
    /// Chair output is kept as the run's synthesis; otherwise the previous
    /// (empty) synthesis stays so a handoff reports "nothing to hand off".
    async fn finish_cancelled_chair(&mut self, run_id: &str, output: &str) {
        let final_run = {
            let Some(run) = self.table.runs.get_mut(run_id) else {
                return;
            };
            run.status = TableRunStatus::Cancelled;
            if !output.trim().is_empty() {
                run.synthesis = output.to_owned();
            }
            run.clone()
        };
        self.conv(ConvCmd::UpsertTableRun {
            run: final_run.clone(),
        });
        self.emit_table_run(&final_run).await;
        self.table.forget_context(run_id);
        self.emit_notice("table", false, "Table cancelled").await;
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// Cancel every live seat/Chair of one run; finalization drains it.
    async fn cancel_table_run(&mut self, run_id: &str) {
        if !self.table.runs.contains_key(run_id) {
            self.emit_notice("table", false, "Table run not found")
                .await;
            return;
        }
        let changed = {
            let Some(run) = self.table.runs.get_mut(run_id) else {
                return;
            };
            if matches!(
                run.status,
                TableRunStatus::Completed | TableRunStatus::Failed | TableRunStatus::Cancelled
            ) {
                return;
            }
            run.status = TableRunStatus::Cancelled;
            run.clone()
        };
        self.conv(ConvCmd::UpsertTableRun {
            run: changed.clone(),
        });
        self.emit_table_run(&changed).await;
        for gen in self
            .gens
            .values()
            .filter(|gen| gen.table_run_id.as_deref() == Some(run_id))
        {
            gen.token.cancel();
        }
        self.finish_cancelled_run(run_id).await;
    }

    /// Fail a run where every seat failed before anyone answered.
    async fn finish_failed_run(&mut self, run_id: &str) {
        let changed = {
            let Some(run) = self.table.runs.get_mut(run_id) else {
                return;
            };
            run.status = TableRunStatus::Failed;
            run.clone()
        };
        self.table.forget_context(run_id);
        self.conv(ConvCmd::UpsertTableRun {
            run: changed.clone(),
        });
        self.emit_table_run(&changed).await;
        self.emit_notice("table", false, "All seats failed — nothing to synthesize")
            .await;
        self.send_app_snapshot().await;
        self.drain_session(&changed.session_id).await;
    }

    /// Clean up a cancelled run once no generation of it is still live.
    async fn finish_cancelled_run(&mut self, run_id: &str) {
        let still_live = self
            .gens
            .values()
            .any(|gen| gen.table_run_id.as_deref() == Some(run_id));
        if still_live {
            return;
        }
        let session_id = self
            .table
            .runs
            .get(run_id)
            .map(|run| run.session_id.clone());
        self.table.forget_context(run_id);
        self.emit_notice("table", false, "Table cancelled").await;
        self.send_app_snapshot().await;
        if let Some(session_id) = session_id {
            self.drain_session(&session_id).await;
        }
    }

    /// Hand a finished synthesis off to Chat or Orchestrator Mode.
    async fn table_handoff(&mut self, handoff: TableHandoff) {
        let Some(run) = self.find_table_run(&handoff.run_id).await else {
            self.emit_notice("table", false, "Table run not found")
                .await;
            return;
        };
        let synthesis = run.synthesis.trim().to_owned();
        if synthesis.is_empty() {
            self.emit_notice(
                "table",
                false,
                "Nothing to hand off yet — the Chair has not run",
            )
            .await;
            return;
        }
        match handoff.target {
            TableHandoffTarget::Chat => self.handoff_to_chat(&run, &synthesis).await,
            TableHandoffTarget::Orchestrator => {
                let prompt = format!(
                    "Implement the Table Mode recommendation below, adapting \
                     it to the actual codebase as needed.\n\n{synthesis}"
                );
                // The Chair leads; any seat (CLI harness, API provider or
                // Local GGUF) can stand in when the Chair ref is blank.
                let Some((provider_id, model_id)) = handoff_target(&run) else {
                    self.emit_notice("table", false, "Send to Orchestrator needs a Chair or seat")
                        .await;
                    return;
                };
                if !self.section.settings.enabled {
                    let mut settings = self.section.settings.clone();
                    settings.enabled = true;
                    self.section.settings = settings.clone();
                    self.conv(ConvCmd::SetSectionedSettings(settings.normalized()));
                }
                let sections = self.section.settings.parallel_concurrency.clamp(1, 6);
                self.start_run(&run.session_id, &prompt, &provider_id, &model_id, sections)
                    .await;
            }
        }
    }

    /// Seed the chat with the Chair synthesis as a completed assistant turn.
    async fn handoff_to_chat(&mut self, run: &TableRunSummary, synthesis: &str) {
        let message = ChatMessage {
            id: new_id("msg"),
            session_id: run.session_id.clone(),
            role: MessageRole::Assistant,
            content: chat_handoff_content(run, synthesis),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: now_ms(),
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
        self.conv(ConvCmd::InsertMessage(message.clone()));
        self.emit(DaemonBody::MessageCreated(message)).await;
        self.emit_notice("table", true, "Synthesis sent to chat")
            .await;
        self.send_app_snapshot().await;
    }

    /// Emit the authoritative run snapshot for the Table sheet.
    async fn emit_table_run(&self, run: &TableRunSummary) {
        self.emit(DaemonBody::TableRunUpdated(run.clone())).await;
    }

    /// Reload the active session's persisted runs on cold start. Runs a
    /// previous daemon left mid-flight are marked Failed (their seats'
    /// generations no longer exist) so status and handoffs stay truthful
    /// instead of stranding `running` rows forever.
    pub(super) async fn load_table_runs(&mut self) {
        let Some(data) = self.load_app_data().await else {
            return;
        };
        for mut run in data.table_runs {
            let interrupted = matches!(
                run.status,
                TableRunStatus::Running
                    | TableRunStatus::CrossCritique
                    | TableRunStatus::Synthesizing
            );
            if interrupted {
                run.status = TableRunStatus::Failed;
                for seat in &mut run.seats {
                    if matches!(
                        seat.status,
                        TableSeatStatus::Pending | TableSeatStatus::Running
                    ) {
                        seat.status = TableSeatStatus::Failed;
                        seat.error = "Interrupted by a daemon restart".to_owned();
                    }
                }
                self.conv(ConvCmd::UpsertTableRun { run: run.clone() });
                for seat in &run.seats {
                    self.conv(ConvCmd::UpsertTableSeat { seat: seat.clone() });
                }
            }
            self.table.runs.insert(run.id.clone(), run);
        }
    }

    /// Find one run in memory, falling back to the persisted snapshot (the
    /// in-memory map is pruned and only the active session is reloaded).
    async fn find_table_run(&self, run_id: &str) -> Option<TableRunSummary> {
        if let Some(run) = self.table.runs.get(run_id) {
            return Some(run.clone());
        }
        let data = self.load_app_data().await?;
        data.table_runs.into_iter().find(|run| run.id == run_id)
    }

    /// Bound the in-memory map: drop the oldest finished runs past 20.
    fn prune_table_runs(&mut self) {
        let mut finished: Vec<(u64, String)> = self
            .table
            .runs
            .values()
            .filter(|run| {
                matches!(
                    run.status,
                    TableRunStatus::Completed | TableRunStatus::Failed | TableRunStatus::Cancelled
                )
            })
            .map(|run| (run.created_at_ms, run.id.clone()))
            .collect();
        finished.sort_unstable();
        let excess = finished.len().saturating_sub(20);
        for (_, id) in finished.into_iter().take(excess) {
            self.table.runs.remove(&id);
        }
    }
}

/// Orchestrator target for a Send-to-Orchestrator handoff: the Chair when
/// it has a provider, else the first seat that does. Every role may run on
/// a CLI harness, a configured API provider or Local GGUF, so none is
/// excluded.
fn handoff_target(run: &TableRunSummary) -> Option<(String, String)> {
    if !run.chair.provider_id.trim().is_empty() {
        return Some((run.chair.provider_id.clone(), run.chair.model_id.clone()));
    }
    run.seats
        .iter()
        .find(|seat| !seat.provider_id.trim().is_empty())
        .map(|seat| (seat.provider_id.clone(), seat.model_id.clone()))
}

/// Chat handoff body: a synthesis header (question, Chair, seats) above
/// the Chair's text, so the assistant message is not a bare answer.
fn chat_handoff_content(run: &TableRunSummary, synthesis: &str) -> String {
    let seats = run
        .seats
        .iter()
        .map(|seat| format!("{} ({}/{})", seat.label, seat.provider_id, seat.model_id))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "## Table synthesis\n\n**Question:** {}\n\n**Chair:** {}/{}\n\n**Seats:** {}\n\n---\n\n{}",
        run.prompt.trim(),
        run.chair.provider_id,
        run.chair.model_id,
        seats,
        synthesis
    )
}

/// Completed, non-empty seat answers in seat order. For Round 2 rows the
/// preserved Round 1 part (before [`ROUND2_MARKER`]) is the answer.
fn seat_answers(seats: &[TableSeatSummary]) -> Vec<SeatAnswer> {
    seats
        .iter()
        .filter(|seat| seat.status == TableSeatStatus::Completed && !seat.content.trim().is_empty())
        .map(|seat| SeatAnswer {
            seat_index: seat.seat_index,
            content: round1_part(&seat.content, seat.round),
        })
        .collect()
}

/// The Round 1 portion of one seat row (the whole content before Round 2).
fn round1_part(content: &str, round: u32) -> String {
    if round >= 2 {
        content
            .split(ROUND2_MARKER)
            .next()
            .unwrap_or(content)
            .to_owned()
    } else {
        content.to_owned()
    }
}

/// The Round 2 critique portion of one seat row. No marker means the
/// critique never landed (empty Round 2 output), so the result is empty
/// rather than a second copy of the Round 1 answer.
fn critique_part(content: &str) -> String {
    content
        .split(ROUND2_MARKER)
        .nth(1)
        .unwrap_or_default()
        .to_owned()
}

/// Next executable step of a table run, decided synchronously.
enum TableAction {
    /// Still waiting on live seats (or already synthesizing).
    None,
    /// Cancelled and drained: drop the retained context.
    CleanupCancelled,
    /// Every seat failed Round 1: fail the run instead of running Chair.
    FailEmpty,
    /// Round 1 is terminal with enough answers: cross-critique.
    Round2,
    /// Answers are ready: run the Chair with this Round 1 snapshot.
    Chair(Vec<SeatAnswer>),
}

fn harness_index(id: HarnessId) -> usize {
    match id {
        HarnessId::Agy => 0,
        HarnessId::Claude => 1,
        HarnessId::Deepseek => 2,
    }
}

fn harness_label(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => "Antigravity CLI",
        HarnessId::Claude => "Claude Code",
        HarnessId::Deepseek => "DeepSeek CLI (dsh)",
    }
}
