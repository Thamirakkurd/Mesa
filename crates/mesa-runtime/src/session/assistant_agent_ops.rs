//! The assistant's model session, in the actor (Mesa 17, `ARCHITECTURE.md` §27).
//!
//! `assistant_ops` keeps the fast local path (a standalone "open <app>") and the
//! microphone. Everything else a person says goes here, in full wording, to the
//! one model the chat picker selected:
//!
//! - The selection (provider, model, effort) is mirrored from the chat by an
//!   append-only frame and saved, so a cold start with no WebView still has it.
//! - The route is bound by `pilot_session_bind`, so the route checks and the
//!   Local GGUF hold are the ones the Pilot session uses. A provider is never
//!   switched quietly: a missing key, a disabled provider or an uninstalled
//!   local model is named and the rest of Mesa keeps working.
//! - One Rust session task owns the goal, turns and results. It outlives the
//!   command surface: closing the surface does not end it.
//! - Stop cancels the model call, the phone tools, the project turn, the
//!   recorder and the speech.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use mesa_core::assistant_agent::{route_goal, GoalRoute};
use mesa_core::now_ms;
use mesa_core::pilot_live_session::PlannerRoute;
use mesa_proto::{ThinkingLevel, ToolCallDelta};
use serde_json::json;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::assistant_agent::driver::PilotDriver;
use crate::assistant_agent::exec::{Agent, RouteInfo, Signals};
use crate::assistant_agent::model::{bounded_route, PlannerModel, RouteBinding};
use crate::assistant_agent::report::{render, test_status, Ending};
use crate::assistant_agent::worker::{run_session, AgentCmd, AgentEvent, Sink, SinkHost};
use crate::assistant_agent::{AgentHost, AgentModel, ConsentAsk, TurnEnd};
use crate::conv_writer::ConvCmd;
use crate::local_llm::LocalHold;
use crate::pilot::stage_server::new_stage_token;
use crate::pilot::status::PilotStatusUpdate;

/// The app meta key holding the mirrored selection.
const META_SELECTION: &str = "assistant_selection";
/// Longest provider, model or effort text taken from the chat.
const MAX_SELECTION_CHARS: usize = 200;
/// How long a keyed provider's key may take to appear after a cold start.
const KEY_WAIT: Duration = Duration::from_secs(3);
const KEY_POLL: Duration = Duration::from_millis(250);
/// A standalone launch is remembered this long, for "tap it" a moment later.
const LAUNCH_MEMORY_MS: u64 = 5 * 60 * 1000;

pub(super) const NO_MODEL: &str =
    "Pick a model in Mesa chat first, then ask again. I did not read \
                                   your screen.";
const GONE: &str = "That session ended. Ask again.";

/// The provider, model and effort the chat picker has selected. Non-secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) provider_id: String,
    pub(super) model_id: String,
    pub(super) effort: String,
}

/// One running assistant session.
struct AgentRun {
    id: u64,
    /// What this run was started on: provider, model, effort, endpoint, key and
    /// GGUF generation. A changed selection never reaches an old run.
    binding: RouteBinding,
    commands: UnboundedSender<AgentCmd>,
    cancel: CancellationToken,
    signals: Arc<Signals>,
    driver: Arc<PilotDriver>,
    busy: bool,
    /// Whether the goal in flight was spoken, so its answer is spoken back.
    voice: bool,
    /// Keeps the Local GGUF model loaded for the life of the session.
    _hold: Option<LocalHold>,
}

/// A delegated coding turn waiting for its real result.
struct Delegation {
    reply: oneshot::Sender<Result<String, String>>,
    files: Vec<String>,
}

/// The agent's state in the actor.
#[derive(Default)]
pub(super) struct AgentState {
    selection: Option<Selection>,
    run: Option<AgentRun>,
    next_id: u64,
    /// The last standalone launch: `(package, label, at_ms)`.
    launch: Option<(String, String, u64)>,
    consent: Option<oneshot::Sender<bool>>,
    /// The question the pending consent shows, so a surface opened after it was
    /// asked can show it too.
    consent_text: String,
    delegations: HashMap<String, Delegation>,
    /// The one session phone coding runs in, per project: `(project, session)`.
    project_session: Option<(String, String)>,
    /// The invocation whose answer is being spoken.
    speaking: Option<String>,
    /// Bumped on every selection change, so a run bound to an older choice is
    /// recognisable and its late events are dropped.
    selection_generation: u64,
    /// What a goal said earlier in this conversation, for follow-ups.
    memory: Vec<String>,
    /// Drafts reviewed but not sent yet, newest last.
    drafts: Vec<String>,
    /// The consent granted for the task in flight.
    grant: Option<String>,
}

impl AgentState {
    pub(super) fn active(&self) -> bool {
        self.run.is_some()
    }

    pub(super) fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    pub(super) fn remember_launch(&mut self, package: &str, label: &str) {
        self.launch = Some((package.to_owned(), label.to_owned(), now_ms()));
    }
}

/// A selection field is plain text of a bounded length.
fn plain_field(text: &str) -> Option<String> {
    let text = text.trim();
    let ok = !text.is_empty()
        && text.chars().count() <= MAX_SELECTION_CHARS
        && !text.chars().any(char::is_control);
    ok.then(|| text.to_owned())
}

/// What a bound route means for the person's data. Only the on-device route
/// keeps screen text on the phone: every other route asks for consent first.
fn route_info(route: &PlannerRoute, label: &str) -> RouteInfo {
    let (remote, destination) = match route {
        PlannerRoute::Local { .. } => (false, "this phone".to_owned()),
        PlannerRoute::Remote { endpoint, .. } => (true, endpoint.clone()),
        PlannerRoute::Cli { harness, .. } => (true, harness.clone()),
    };
    RouteInfo {
        remote,
        provider: label.to_owned(),
        destination,
    }
}

impl Session {
    /// The chat's current model, mirrored by the UI. Saved so a cold start with no
    /// WebView still knows it. An empty or malformed one clears nothing.
    pub(super) fn on_assistant_selection(
        &mut self,
        provider_id: &str,
        model_id: &str,
        effort: &str,
    ) {
        let (Some(provider_id), Some(model_id)) = (plain_field(provider_id), plain_field(model_id))
        else {
            return;
        };
        let effort = plain_field(effort).unwrap_or_default();
        let value = format!("{provider_id}\t{model_id}\t{effort}");
        // A different route means the worker in flight is answering from the
        // old provider, model, endpoint or effort; `set_selection` cancels it
        // before anything else can read the new choice, so no request is ever
        // sent on a stale binding and no late event is taken for the new
        // route's answer.
        self.set_selection(&provider_id, &model_id, &effort);
        self.conv(ConvCmd::SetMeta {
            key: META_SELECTION.to_owned(),
            value: Some(value),
        });
    }

    /// Bump the selection generation and store a new choice. Returns whether
    /// the route really changed.
    fn set_selection(&mut self, provider_id: &str, model_id: &str, effort: &str) -> bool {
        let changed = match self.assistant.agent.selection.as_ref() {
            Some(old) => {
                old.provider_id != provider_id || old.model_id != model_id || old.effort != effort
            }
            // The first known choice still invalidates anything bound before it
            // was known (a cold start with no WebView binds after this).
            None => self.assistant.agent.run.is_some(),
        };
        if changed || self.assistant.agent.selection.is_none() {
            self.assistant.agent.selection_generation += 1;
        }
        if changed {
            // Nothing bound to the old choice may survive it: not the run, not
            // its queued calls, not the held model, drafts, memory or grants.
            self.agent_rebind();
        }
        self.assistant.agent.selection = Some(Selection {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
            effort: effort.to_owned(),
        });
        changed
    }

    /// True when the chosen route is a CLI harness rather than an API or local
    /// model, so "no key" is not a failure for it.
    fn route_is_cli(&self) -> bool {
        self.assistant
            .agent
            .selection()
            .is_some_and(|selection| selection.provider_id.starts_with("cli"))
    }

    /// True when a provider key is loaded for that provider.
    fn has_provider_key(&self, provider_id: &str) -> bool {
        self.shared.has_provider_key(provider_id)
    }

    /// True when the chosen route runs the model on this phone, so it needs no
    /// key and sends nothing off the device.
    fn selection_is_local(&self) -> bool {
        self.assistant
            .agent
            .selection()
            .is_some_and(|selection| selection.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID)
    }

    /// The one status line for a route, shared by the picker, the capabilities
    /// answer and consent: Local only when the route really runs on the phone.
    fn route_status(&self, route: &str, local: bool) -> &'static str {
        if local || route == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
            "Local"
        } else if route.starts_with("cli") {
            "CLI"
        } else {
            "API"
        }
    }

    /// Drop everything bound to the previous route: the run, its queued work,
    /// the held local model, drafts, memory and grants. The next goal binds
    /// again from the current selection.
    fn agent_rebind(&mut self) {
        if let Some(run) = self.assistant.agent.run.take() {
            run.cancel.cancel();
            run.signals.pause();
            let driver = Arc::clone(&run.driver);
            tokio::spawn(async move { driver.release().await });
            // Dropping the run releases the hold, so the old GGUF unloads.
            drop(run);
        }
        self.assistant.agent.drafts.clear();
        self.assistant.agent.memory.clear();
        self.assistant.agent.grant = None;
        self.assistant.agent.launch = None;
        let _ = self
            .shared
            .transport
            .host_request(super::assistant_ops::HOST_ASSISTANT_ACTIVE, "0");
        self.agent_indicator(None);
        self.assistant_abandon_agent_requests();
    }

    /// Load the saved selection once on cold start.
    pub(super) async fn load_assistant_selection(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: META_SELECTION.to_owned(),
            reply,
        });
        if let Ok(Ok(Some(value))) = receiver.await {
            // A selection the UI already sent this run is newer than the saved one.
            if self.assistant.agent.selection.is_some() {
                return;
            }
            let mut parts = value.split('\t');
            if let (Some(provider), Some(model)) = (parts.next(), parts.next()) {
                let effort = parts.next().unwrap_or("");
                self.on_assistant_selection(provider, model, effort);
            }
        }
    }

    /// "What can you do here?", from what is live right now.
    pub(super) async fn assistant_capabilities(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        match self.assistant.agent.selection() {
            Some(selection) => {
                // Say where the answer will really come from: the bound run's
                // route when there is one, otherwise the selection as chosen.
                let active = self
                    .assistant
                    .agent
                    .run
                    .as_ref()
                    .map(|run| run.binding.clone());
                // One resolver decides the status for the bound run and for an
                // idle choice alike: an on-device GGUF is Local even before it
                // ran, and is never reported as API or as missing a key.
                let status = match &active {
                    Some(binding) => self.route_status(&binding.route, binding.is_local()),
                    None => self.route_status(&selection.provider_id, self.selection_is_local()),
                };
                let effort = if selection.effort.is_empty() {
                    "default effort".to_owned()
                } else {
                    format!("{} effort", selection.effort)
                };
                lines.push(format!(
                    "Selected: {} from {} ({effort}).",
                    selection.model_id, selection.provider_id
                ));
                match active {
                    Some(binding) => {
                        lines.push(format!("Active now: {} ({status}).", binding.route))
                    }
                    None => lines.push(format!(
                        "Nothing is running yet; the next goal uses that choice ({status})."
                    )),
                }
                if !self.has_provider_key(&selection.provider_id)
                    && !self.selection_is_local()
                    && !self.route_is_cli()
                {
                    lines.push(format!(
                        "No key is loaded for {} yet: add one in Settings → Providers, \
                         otherwise the request fails with \"missing API key\".",
                        selection.provider_id
                    ));
                }
            }
            None => lines.push("Pick a model in Mesa chat so I can answer questions.".to_owned()),
        }
        lines.push("Say \"open\" and an app's name to open it, even with no model.".to_owned());
        if self.shared.pilot().status().state.connected() {
            lines.push(
                "I can read, tap, scroll and type in apps you ask me to use, and draft messages \
                 for you to send."
                    .to_owned(),
            );
        } else {
            lines.push("Connect Shizuku in Settings to let me read and tap other apps.".to_owned());
        }
        let world = self.target_world("").await;
        if world.active_project_id.is_some() {
            lines.push("I can hand coding to your selected Mesa project.".to_owned());
        }
        lines.push(
            "Try: \"What is fifteen percent of eighty?\" or \"Open Notes and start a note.\""
                .to_owned(),
        );
        lines.join(" ")
    }

    /// Route one final goal, typed or heard. `voice` says it was spoken.
    pub(super) async fn assistant_route(&mut self, text: String, voice: bool) {
        match route_goal(&text) {
            GoalRoute::Stop => {
                self.agent_stop();
                self.assistant_end_step("Stopped.");
            }
            GoalRoute::Pause => self.agent_pause(),
            GoalRoute::Resume if self.assistant.agent.active() => self.agent_resume(),
            GoalRoute::Capabilities => {
                let text = self.assistant_capabilities().await;
                self.assistant_end_step(&text);
            }
            GoalRoute::Launch => self.assistant_begin_launch(text),
            GoalRoute::Resume | GoalRoute::Model => self.agent_goal(text, voice).await,
        }
    }

    fn agent_pause(&mut self) {
        let Some(run) = self.assistant.agent.run.as_ref() else {
            self.assistant_end_step("Nothing is running.");
            return;
        };
        run.signals.pause();
        self.agent_stop_speaking();
        self.assistant_ui("paused", "Paused. Say continue to go on.", json!({}));
    }

    fn agent_resume(&mut self) {
        if let Some(run) = self.assistant.agent.run.as_ref() {
            run.signals.unpause();
            let _ = run.commands.send(AgentCmd::Resume);
        }
        self.assistant_ui("idle", "Okay. What next?", json!({}));
    }

    /// Stop everything the agent holds: the model call, the phone tools, the
    /// project turn and the speech. The recorder is released by the caller.
    pub(super) fn agent_stop(&mut self) {
        self.agent_stop_speaking();
        self.assistant.agent.consent = None;
        let delegations: Vec<String> = self.assistant.agent.delegations.keys().cloned().collect();
        for message_id in delegations {
            let session_id = self.gens.get(&message_id).map(|gen| gen.session_id.clone());
            if let Some(session_id) = session_id {
                self.on_cancel_generation(&session_id);
            }
        }
        let Some(run) = self.assistant.agent.run.take() else {
            return;
        };
        run.cancel.cancel();
        run.signals.pause();
        let driver = Arc::clone(&run.driver);
        tokio::spawn(async move { driver.release().await });
        let _ = self
            .shared
            .transport
            .host_request(super::assistant_ops::HOST_ASSISTANT_ACTIVE, "0");
        self.agent_indicator(None);
        self.assistant_abandon_agent_requests();
    }

    /// The visible "Mesa is working" indicator with Stop: the Live Update
    /// notification the Pilot already uses, drawn by the phone from this text.
    /// `None` clears it. The floating mic shows its own, when it is allowed.
    fn agent_indicator(&self, line: Option<&str>) {
        let update = match line {
            Some(line) => PilotStatusUpdate::active(format!("Assistant: {line}")),
            None => PilotStatusUpdate::cleared(),
        };
        let _ = self
            .shared
            .transport
            .host_request("pilot_status", &update.encode());
    }

    /// Take one app, or every app, out of the session's reach.
    pub(super) fn agent_revoke(&mut self, package: &str) {
        let Some(run) = self.assistant.agent.run.as_ref() else {
            return;
        };
        let target = if package.is_empty() {
            None
        } else {
            Some(package.to_owned())
        };
        run.signals.revoke(target);
        self.assistant_ui("idle", "Control of apps turned off.", json!({}));
    }

    /// Wait, with a deadline, for a keyed provider's key to be loaded. The vault
    /// can still be opening right after a cold start.
    async fn wait_for_key(&self, provider_id: &str) {
        if !mesa_proto::provider_needs_api_key(provider_id) {
            return;
        }
        let mut waited = Duration::ZERO;
        while !self.shared.has_provider_key(provider_id) && waited < KEY_WAIT {
            tokio::time::sleep(KEY_POLL).await;
            waited += KEY_POLL;
        }
    }

    /// Give one goal, with its full wording, to the session. A running turn is
    /// replaced by the newer request. A first goal binds the selected route.
    pub(super) async fn agent_goal(&mut self, text: String, voice: bool) {
        if let Some(run) = self.assistant.agent.run.as_mut() {
            if run.busy {
                run.signals.interrupt();
            }
            run.busy = true;
            run.voice = voice;
            let _ = run.commands.send(AgentCmd::Goal(text));
            self.assistant_ui("working", "On it…", json!({"agent": true}));
            return;
        }
        let Some(selection) = self.assistant.agent.selection.clone() else {
            self.assistant_end_step(NO_MODEL);
            return;
        };
        self.assistant_ui(
            "working",
            "Getting the model ready…",
            json!({"agent": true}),
        );
        self.wait_for_key(&selection.provider_id).await;
        let effort = ThinkingLevel::parse(&selection.effort).unwrap_or_default();
        let bound = match self
            .pilot_session_bind(&selection.provider_id, &selection.model_id, effort)
            .await
        {
            Ok(bound) => bound,
            Err(message) => {
                self.assistant_end_step(&message);
                return;
            }
        };
        let route = route_info(&bound.route, &bound.label);
        self.assistant.agent.next_id += 1;
        let id = self.assistant.agent.next_id;
        let cancel = CancellationToken::new();
        let signals = Arc::new(Signals::default());
        let driver = Arc::new(PilotDriver::new(
            self.shared.pilot(),
            new_stage_token(),
            id,
            cancel.clone(),
        ));
        let tx = self.aux_tx.clone();
        let sink: Sink = Arc::new(move |event| {
            let _ = tx.send(AuxEvent::Agent { run: id, event });
        });
        let host: Arc<dyn AgentHost> = Arc::new(SinkHost::new(sink.clone()));
        let mut agent = Agent::new(driver.clone(), host, route, Arc::clone(&signals));
        // The launch the person just made is remembered, so "tap it" has an app.
        if let Some((package, label, at)) = self.assistant.agent.launch.clone() {
            if now_ms().saturating_sub(at) < LAUNCH_MEMORY_MS {
                agent.bind(&package, &label);
            }
        }
        let model: Arc<dyn AgentModel> = Arc::new(PlannerModel::new(bound.planner));
        let binding = RouteBinding {
            route: bounded_route(&bound.route),
            selection: self.assistant.agent.selection_generation,
            keys: self.shared.provider_keys_generation(),
            gguf: match &bound.route {
                PlannerRoute::Local { model } => Some(model.clone()),
                _ => None,
            },
        };
        log::debug!("assistant run {id} bound to {binding}");
        let (commands, receiver) = unbounded_channel();
        let _ = commands.send(AgentCmd::Goal(text));
        tokio::spawn(run_session(agent, model, receiver, cancel.clone(), sink));
        self.assistant.agent.run = Some(AgentRun {
            id,
            binding,
            commands,
            cancel,
            signals,
            driver,
            busy: true,
            voice,
            _hold: bound.hold,
        });
        let _ = self
            .shared
            .transport
            .host_request(super::assistant_ops::HOST_ASSISTANT_ACTIVE, "1");
        self.agent_indicator(Some("working"));
        self.assistant_ui("working", "On it…", json!({"agent": true}));
    }

    /// The person answered a consent question: index 0 allows it.
    pub(super) fn agent_consent_answer(&mut self, allow: bool) -> bool {
        match self.assistant.agent.consent.take() {
            Some(reply) => {
                let _ = reply.send(allow);
                // Allowed: the surface steps aside so the app is what gets read.
                let extra = json!({"agent": true, "dismiss": allow});
                self.assistant_ui("working", "On it…", extra);
                true
            }
            None => false,
        }
    }

    /// A surface opened while a consent question was waiting: show it there too.
    pub(super) fn agent_show_pending_consent(&self) {
        if self.assistant.agent.consent.is_none() {
            return;
        }
        self.assistant_ui(
            "choose",
            &self.assistant.agent.consent_text,
            json!({"choices": ["Allow for this task", "Not now"], "consent": true}),
        );
    }

    /// One event from the session task. Events of a replaced or ended session
    /// are dropped.
    pub(super) async fn on_agent_event(&mut self, run: u64, event: AgentEvent) {
        let current = self.assistant.agent.run.as_ref().map(|current| current.id);
        // A late event from a run that was cancelled by a route change must not
        // reach the new route's conversation, even before the new run exists.
        let stale = self
            .assistant
            .agent
            .run
            .as_ref()
            .is_some_and(|current| current.id == run && current.cancel.is_cancelled());
        // A run whose provider, model, effort, endpoint, key or GGUF changed
        // under it is answering from a route that no longer exists. Drop its
        // events and cancel it rather than letting them reach the new route.
        let rebound = self.assistant.agent.run.as_ref().is_some_and(|current| {
            current.id == run
                && !current.cancel.is_cancelled()
                && !current.binding.still_matches(&RouteBinding {
                    route: current.binding.route.clone(),
                    selection: self.assistant.agent.selection_generation,
                    keys: self.shared.provider_keys_generation(),
                    gguf: current.binding.gguf.clone(),
                })
        });
        if rebound {
            let route = self
                .assistant
                .agent
                .run
                .as_ref()
                .map(|r| r.binding.to_string())
                .unwrap_or_default();
            log::debug!("assistant run {run} dropped: bound to {route}");
        }
        if current != Some(run) || stale || rebound {
            log::debug!("dropping an event from an ended assistant session");
            // A request from a dead session still gets an answer, so nothing waits.
            match event {
                AgentEvent::Open { reply, .. } => {
                    let _ = reply.send(Err(GONE.to_owned()));
                }
                AgentEvent::Delegate { reply, .. } => {
                    let _ = reply.send(Err(GONE.to_owned()));
                }
                AgentEvent::Consent { reply, .. } => {
                    let _ = reply.send(false);
                }
                _ => {}
            }
            return;
        }
        match event {
            AgentEvent::Status(line) => {
                self.assistant_ui("working", &line, json!({"agent": true}));
                self.agent_indicator(Some(&line));
            }
            AgentEvent::Say(text) => {
                self.assistant_ui("answer", &text, json!({"agent": true}));
                self.agent_speak(&text);
            }
            AgentEvent::NeedScreen => {
                // The command surface steps aside so the app underneath is in front.
                self.assistant_ui(
                    "working",
                    "Looking at the screen…",
                    json!({"dismiss": true}),
                );
            }
            AgentEvent::Consent { ask, reply } => self.agent_ask_consent(&ask, reply),
            AgentEvent::Open { name, reply } => self.agent_open_begin(name, reply),
            AgentEvent::Delegate { task, reply } => self.agent_delegate(task, reply).await,
            AgentEvent::TurnDone(end) => self.agent_turn_done(&end).await,
            AgentEvent::Ended(reason) => self.agent_ended(&reason),
        }
    }

    fn agent_ask_consent(&mut self, ask: &ConsentAsk, reply: oneshot::Sender<bool>) {
        let question = format!(
            "Send {} to {} at {}? Nothing else leaves your phone.",
            ask.data, ask.provider, ask.destination
        );
        self.assistant.agent.consent = Some(reply);
        self.assistant.agent.consent_text = question.clone();
        if !self.assistant_surface_open() {
            let _ = self
                .shared
                .transport
                .host_request(super::assistant_ops::HOST_ASSISTANT_TRY, "");
        }
        self.assistant_ui(
            "choose",
            &question,
            json!({"choices": ["Allow for this task", "Not now"], "consent": true}),
        );
    }

    async fn agent_turn_done(&mut self, end: &TurnEnd) {
        let voice = match self.assistant.agent.run.as_mut() {
            Some(run) => {
                run.busy = false;
                run.voice
            }
            None => false,
        };
        let text = end.text().to_owned();
        if text.is_empty() {
            return;
        }
        let phase = match end {
            TurnEnd::Answered(_) | TurnEnd::Finished(_) => "answer",
            TurnEnd::Asked(_) => "ask",
            TurnEnd::Stopped(_) => "idle",
            TurnEnd::Failed(_) => "error",
        };
        self.assistant_ui(phase, &text, json!({"agent": true}));
        if !self.assistant_surface_open() {
            self.post_notification("Mesa", &text).await;
        }
        if voice || self.pilot_session_speaks_results() {
            self.agent_speak(&text);
        }
    }

    fn agent_ended(&mut self, reason: &str) {
        if let Some(run) = self.assistant.agent.run.take() {
            run.cancel.cancel();
            let driver = Arc::clone(&run.driver);
            tokio::spawn(async move { driver.release().await });
            let _ = self
                .shared
                .transport
                .host_request(super::assistant_ops::HOST_ASSISTANT_ACTIVE, "0");
            self.agent_indicator(None);
        }
        self.assistant_abandon_agent_requests();
        if !reason.is_empty() {
            self.assistant_ui("idle", reason, json!({}));
        }
        self.assistant_session_over();
    }

    /// Speak one answer. The recorder is never open while Mesa speaks, so the
    /// speech cannot be heard as a command.
    fn agent_speak(&mut self, text: &str) {
        let Some(id) = self.assistant_live_id() else {
            return;
        };
        self.assistant.agent.speaking = Some(id.clone());
        let _ = self
            .shared
            .transport
            .host_request("pilot_speak", &format!("{id}\n{text}"));
    }

    pub(super) fn agent_stop_speaking(&mut self) {
        if let Some(id) = self.assistant.agent.speaking.take() {
            let _ = self.shared.transport.host_request("pilot_speak_stop", &id);
        }
    }

    /// The speech shim finished or failed for this invocation. Returns whether it
    /// was the assistant's.
    pub(super) fn assistant_speak_done(&mut self, run_id: &str) -> bool {
        if self.assistant.agent.speaking.as_deref() != Some(run_id) {
            return false;
        }
        self.assistant.agent.speaking = None;
        // Audio queued while Mesa spoke is echo, never a command.
        self.mic.advance();
        // A spoken question gets a spoken follow-up window: the mic opens again
        // with its visible listening timeout, only while the surface is on screen.
        let follow_up = self
            .assistant
            .agent
            .run
            .as_ref()
            .is_some_and(|run| run.voice && !run.busy);
        if follow_up && self.assistant_surface_open() {
            self.assistant_mic_tap();
        }
        true
    }

    /// Hand a coding task to the selected project, in the real project path:
    /// the target is captured once, the tools are the project's own and Stop
    /// cancels the turn. The reply is the turn's real result.
    async fn agent_delegate(
        &mut self,
        task: String,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Some(selection) = self.assistant.agent.selection.clone() else {
            let _ = reply.send(Err(NO_MODEL.to_owned()));
            return;
        };
        let world = self.target_world("").await;
        let target = match super::turn_target::capture("", &world) {
            Ok(target) => target,
            Err(_) => {
                let _ = reply.send(Err(
                    "I could not tell which project is selected. Nothing was changed.".to_owned(),
                ));
                return;
            }
        };
        let Some(project_id) = target.project_id.clone() else {
            let _ = reply.send(Err(
                "No Mesa project is selected, so I changed nothing. Use clarify to ask which \
                 project, or select one in Mesa."
                    .to_owned(),
            ));
            return;
        };
        let thinking = ThinkingLevel::parse(&selection.effort).unwrap_or_default();
        let existing = self
            .assistant
            .agent
            .project_session
            .as_ref()
            .filter(|(project, _)| *project == project_id)
            .map(|(_, session)| session.clone())
            .unwrap_or_default();
        let session_id = self
            .resolve_session_in(
                &existing,
                &task,
                &selection.provider_id,
                &selection.model_id,
                thinking,
                target.project_id.clone(),
            )
            .await;
        let Some(session_id) = session_id else {
            let _ = reply.send(Err("The project chat could not start.".to_owned()));
            return;
        };
        if self.session_busy(&session_id) {
            let _ = reply.send(Err(
                "The project is busy with another turn. I did not queue anything.".to_owned(),
            ));
            return;
        }
        self.assistant.agent.project_session = Some((project_id, session_id.clone()));
        // Phone context stays apart from the chat: no staged chip rides along.
        self.pending_turn_attachments.clear();
        self.send_resolved(
            session_id.clone(),
            task,
            selection.provider_id,
            selection.model_id,
            thinking,
            false,
            target,
        )
        .await;
        let message_id = self
            .gens
            .iter()
            .find(|(_, gen)| gen.session_id == session_id)
            .map(|(id, _)| id.clone());
        match message_id {
            Some(id) => {
                self.assistant.agent.delegations.insert(
                    id,
                    Delegation {
                        reply,
                        files: Vec::new(),
                    },
                );
            }
            None => {
                let _ = reply.send(Err(
                    "The project turn did not start. Check the provider key in Mesa.".to_owned(),
                ));
            }
        }
    }

    /// The files a delegated turn's checkpoint recorded.
    pub(super) fn assistant_note_files(&mut self, message_id: &str, files: &[String]) {
        if let Some(delegation) = self.assistant.agent.delegations.get_mut(message_id) {
            delegation.files = files.to_vec();
        }
    }

    /// Whether this turn was handed over by the assistant.
    pub(super) fn assistant_delegated(&self, message_id: &str) -> bool {
        self.assistant.agent.delegations.contains_key(message_id)
    }

    /// A delegated turn ended: report what it really did.
    pub(super) fn assistant_delegate_done(
        &mut self,
        message_id: &str,
        status: mesa_proto::MessageStatus,
        calls: &[ToolCallDelta],
        content: &str,
    ) {
        let Some(delegation) = self.assistant.agent.delegations.remove(message_id) else {
            return;
        };
        let (insertions, deletions) = self
            .checkpoints
            .iter()
            .find(|row| row.message_id == message_id)
            .map_or((0, 0), |row| (row.insertions, row.deletions));
        let ending = match status {
            mesa_proto::MessageStatus::Complete => Ending::Complete,
            mesa_proto::MessageStatus::Cancelled => Ending::Stopped,
            _ => Ending::Failed,
        };
        let text = render(
            ending,
            &delegation.files,
            insertions,
            deletions,
            &test_status(calls),
            content,
        );
        let result = if ending == Ending::Complete {
            Ok(text)
        } else {
            Err(text)
        };
        let _ = delegation.reply.send(result);
    }

    /// Whether Settings has Speak results on, so typed goals are spoken too.
    fn pilot_session_speaks_results(&self) -> bool {
        self.pilot_session.speak_results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_on_device_route_keeps_screen_text_on_the_phone() {
        let local = route_info(
            &PlannerRoute::Local {
                model: "m.gguf".to_owned(),
            },
            "Local",
        );
        assert!(!local.remote);
        assert_eq!(local.destination, "this phone");
        let remote = route_info(
            &PlannerRoute::Remote {
                provider: "openai".to_owned(),
                model: "gpt".to_owned(),
                endpoint: "https://api.example/v1".to_owned(),
            },
            "OpenAI",
        );
        assert!(remote.remote);
        assert_eq!(remote.destination, "https://api.example/v1");
        let cli = route_info(
            &PlannerRoute::Cli {
                harness: "claude".to_owned(),
                model: "m".to_owned(),
            },
            "Claude",
        );
        assert!(cli.remote, "a CLI harness is never assumed offline");
    }

    #[test]
    fn a_selection_field_is_plain_and_bounded() {
        assert_eq!(plain_field("  gpt-5  "), Some("gpt-5".to_owned()));
        assert_eq!(plain_field(""), None);
        assert_eq!(plain_field("a\nb"), None);
        assert_eq!(plain_field(&"x".repeat(MAX_SELECTION_CHARS + 1)), None);
    }

    #[test]
    fn a_remembered_launch_is_kept_for_the_next_request() {
        let mut state = AgentState::default();
        assert!(!state.active());
        state.remember_launch("com.fake.browse", "Browse");
        let (package, label, _) = state.launch.expect("remembered");
        assert_eq!(
            (package.as_str(), label.as_str()),
            ("com.fake.browse", "Browse")
        );
    }
}
