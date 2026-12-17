//! Actor wiring for Pilot Live sessions (Mesa 15.1).
//!
//! The actor checks readiness, binds the route to one exact provider and model,
//! admits the run through `PilotService` under the `pilot-live:` owner and hands
//! one [`SessionWorker`] its own task. The worker never touches chat state. Its
//! views and its single end come back as [`AuxEvent`]s, and only the current run
//! may update the state. Presses name their run, so a stale press is dropped.

use std::sync::Arc;

use mesa_core::pilot_live_session::PlannerRoute;
use mesa_proto::{ClientBody, DaemonBody, HarnessId, PilotSessionView, LOCAL_GGUF_PROVIDER_ID};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::local_llm::models as llm_models;
use crate::pilot::live::{admit_live_run, owner_tag, LiveHostSink, LivePlan};
use crate::pilot::session_planner::{planner_client, GenerationPlanner};
use crate::pilot::session_prompt::MAX_TASK_CHARS;
use crate::pilot::session_run::{
    SessionCommand, SessionEnd, SessionEvent, SessionPlanner, SessionSetup, SessionWorker,
    HOST_SESSION_HIDE,
};
use crate::pilot::stage_server::new_stage_token;
use crate::pilot::PilotService;

const WORKER_FAILED: &str = "The Live session stopped unexpectedly. Nothing else will be tapped.";

/// The one session this actor knows about.
struct SessionRun {
    run_id: String,
    /// Cancels the whole run: Settings Stop, Pill Off and teardown use it.
    token: CancellationToken,
    commands: UnboundedSender<SessionCommand>,
}

/// Session state on the actor. `view` is the last state to show in Settings.
#[derive(Default)]
pub(super) struct PilotSessionState {
    run: Option<SessionRun>,
    view: PilotSessionView,
    generation: u64,
}

/// A bound planner route with the text the consent question needs.
struct BoundRoute {
    route: PlannerRoute,
    label: String,
    /// Non-secret detail for the consent question. Empty on this phone.
    disclosure: String,
    planner: Arc<dyn SessionPlanner>,
}

/// Delivers one run's end exactly once. Dropped unsent (a panicking worker),
/// it still hides the pill and reports a failure, so a run never strands its
/// pill or keep-alive slot.
struct SessionReporter {
    tx: UnboundedSender<AuxEvent>,
    host: LiveHostSink,
    pilot: Arc<PilotService>,
    run_id: String,
    generation_id: u64,
    sent: bool,
}

impl SessionReporter {
    fn view(&self, view: PilotSessionView) {
        let _ = self.tx.send(AuxEvent::PilotSessionView {
            run_id: self.run_id.clone(),
            view,
        });
    }

    fn finish(&mut self, end: SessionEnd) {
        self.sent = true;
        let _ = self.tx.send(AuxEvent::PilotSessionEnded {
            run_id: self.run_id.clone(),
            end,
        });
    }
}

impl Drop for SessionReporter {
    fn drop(&mut self) {
        // Idempotent and generation-checked, so it is safe on every exit.
        self.pilot
            .release_owner(&owner_tag(&self.run_id), self.generation_id);
        if self.sent {
            return;
        }
        (self.host.as_ref())(HOST_SESSION_HIDE, &self.run_id);
        let _ = self.tx.send(AuxEvent::PilotSessionEnded {
            run_id: self.run_id.clone(),
            end: SessionEnd::Failed(WORKER_FAILED.to_owned()),
        });
    }
}

/// Map one press verb to the worker's command. Unknown verbs are ignored.
fn session_command(verb: &str) -> Option<SessionCommand> {
    Some(match verb {
        "use" => SessionCommand::Use,
        "share" => SessionCommand::Share,
        "decline" => SessionCommand::Decline,
        "run" => SessionCommand::Run,
        "replan" => SessionCommand::Replan,
        "approve" => SessionCommand::Approve,
        "pause" => SessionCommand::Pause,
        "resume" => SessionCommand::Resume,
        "again" => SessionCommand::Again,
        "stop" => SessionCommand::Stop,
        "pill_failed" => SessionCommand::PillFailed,
        _ => return None,
    })
}

/// The host (for the pill) or Settings names the verb and the run.
fn session_verb(verb: &str) -> &str {
    verb.strip_prefix("session_").unwrap_or(verb)
}

/// The fixed line shown when a session ends.
fn end_message(end: &SessionEnd) -> String {
    match end {
        SessionEnd::Stopped => "Stopped. Nothing else will be tapped.".to_owned(),
        SessionEnd::Declined => "Declined. Nothing was shared.".to_owned(),
        SessionEnd::TimedOut => {
            "The session ended at its time limit. Nothing else will be tapped.".to_owned()
        }
        SessionEnd::Failed(text) => text.clone(),
    }
}

/// The destination of an endpoint URL, for the consent question: the host, and
/// the port only when it is not the https default. Never the path, query or
/// credentials. An IPv6 host is shown in brackets.
fn endpoint_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let hostport = authority.rsplit('@').next().unwrap_or_default();
    let (host, port) = match hostport.strip_prefix('[') {
        Some(bracketed) => {
            let host = bracketed.split(']').next().unwrap_or_default();
            let port = bracketed.split_once("]:").map(|(_, port)| port);
            (host, port)
        }
        None => match hostport.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (hostport, None),
        },
    };
    if host.is_empty() {
        return "the endpoint".to_owned();
    }
    let shown = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let digits = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    match port {
        Some(port) if port != "443" && digits(port) => format!("{shown}:{port}"),
        _ => shown,
    }
}

impl Session {
    /// Dispatch the Pilot Live session bodies; other commands are ignored.
    pub(super) async fn on_pilot_session_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::PilotSessionStart {
                task,
                provider_id,
                model_id,
            } => {
                self.pilot_session_start(&task, &provider_id, &model_id)
                    .await
            }
            ClientBody::PilotSessionAction { run_id, verb } => {
                self.pilot_session_press(&run_id, &verb);
            }
            ClientBody::PilotSessionRefresh => self.emit_pilot_session().await,
            _ => {}
        }
    }

    /// Publish the session state for Settings and the pill's last line.
    pub(super) async fn emit_pilot_session(&self) {
        self.emit(DaemonBody::PilotSession(self.pilot_session.view.clone()))
            .await;
    }

    /// Show a refusal in Settings. Nothing is read, shared or drawn.
    async fn pilot_session_note(&mut self, message: &str) {
        self.pilot_session.view = PilotSessionView {
            message: message.to_owned(),
            ..PilotSessionView::default()
        };
        self.emit_pilot_session().await;
    }

    /// Check readiness, bind the route, admit the run and start its worker.
    async fn pilot_session_start(&mut self, task: &str, provider_id: &str, model_id: &str) {
        if self.pilot_session.run.is_some() {
            self.pilot_session_note("A Live session is already running. Stop it first.")
                .await;
            return;
        }
        let task = task.trim();
        if task.is_empty() {
            self.pilot_session_note("Type what the phone should do first.")
                .await;
            return;
        }
        if task.chars().count() > MAX_TASK_CHARS {
            self.pilot_session_note("The task is too long. Shorten it to 1000 characters.")
                .await;
            return;
        }
        let pilot = self.shared.pilot();
        if !pilot.status().state.connected() {
            self.pilot_session_note("Connect Shizuku first: use Check Shizuku above.")
                .await;
            return;
        }
        if !self.pilot.overlay {
            self.pilot_session_note(
                "Turn on Pill On first. The Live session shows its pill there.",
            )
            .await;
            return;
        }
        let bound = match self.pilot_session_bind(provider_id, model_id).await {
            Ok(bound) => bound,
            Err(message) => {
                self.pilot_session_note(&message).await;
                return;
            }
        };
        self.pilot_session.generation = self.pilot_session.generation.wrapping_add(1);
        let generation_id = self.pilot_session.generation;
        let run_id = new_stage_token();
        let token = CancellationToken::new();
        let plan = LivePlan {
            run_id: run_id.clone(),
            generation_id,
            label: String::new(),
        };
        // Admission is the single coordinated check: it refuses overlapping
        // Pilot work (Preview included) and registers this run's owner.
        let call = match admit_live_run(&pilot, &plan, &token) {
            Ok(call) => call,
            Err(message) => {
                self.pilot_session_note(&message).await;
                return;
            }
        };
        let (commands_tx, commands_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = unbounded_channel();
        let transport = self.shared.transport.clone();
        let host: LiveHostSink = Arc::new(move |kind: &str, payload: &str| {
            let _ = transport.host_request(kind, payload);
        });
        let mut reporter = SessionReporter {
            tx: self.aux_tx.clone(),
            host: host.clone(),
            pilot: pilot.clone(),
            run_id: run_id.clone(),
            generation_id,
            sent: false,
        };
        let setup = SessionSetup {
            run_id: run_id.clone(),
            task: task.to_owned(),
            route: bound.route,
            route_label: bound.label.clone(),
            disclosure: bound.disclosure,
            planner: bound.planner,
            pilot,
            call,
            host,
            commands: commands_rx,
            events: events_tx,
        };
        // Held until this run's `PilotSessionEnded` (see `on_pilot_session_ended`).
        self.keepalive_begin();
        tokio::spawn(SessionWorker::new(setup).run());
        tokio::spawn(async move {
            while let Some(event) = events_rx.recv().await {
                match event {
                    SessionEvent::View(view) => reporter.view(view),
                    SessionEvent::Ended(end) => {
                        reporter.finish(end);
                        break;
                    }
                }
            }
            // A worker that panicked closes the channel without an end. The
            // reporter's drop reports it as a failure.
        });
        self.pilot_session.run = Some(SessionRun {
            run_id: run_id.clone(),
            token,
            commands: commands_tx,
        });
        self.pilot_session.view = PilotSessionView {
            run_id,
            route: bound.label,
            message: "Starting the session…".to_owned(),
            ..PilotSessionView::default()
        };
        self.emit_pilot_session().await;
    }

    /// Bind one exact provider and model. Local needs an installed file and the
    /// loopback server; remote needs an enabled provider, its key when it has
    /// one, and an https endpoint. CLI harnesses are refused with the reason.
    async fn pilot_session_bind(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<BoundRoute, String> {
        let model = model_id.trim();
        if model.is_empty() {
            return Err("Pick a model first.".to_owned());
        }
        let client = planner_client()?;
        let quota = self.quota_settings.clone();
        if provider_id == LOCAL_GGUF_PROVIDER_ID {
            let file = llm_models::sanitize_model_name(model)
                .filter(|name| {
                    self.local_llm_status(100, "")
                        .models
                        .iter()
                        .any(|installed| installed.name == *name)
                })
                .ok_or_else(|| {
                    "That local model is not installed. Install it in Providers & Models first."
                        .to_owned()
                })?;
            let ensure = self
                .local_llm_ensure(file.clone())
                .ok_or_else(|| "The local model server is not available here.".to_owned())?;
            let planner = GenerationPlanner::local(client, &file, ensure, quota);
            return Ok(BoundRoute {
                route: PlannerRoute::Local {
                    model: file.clone(),
                },
                label: format!("On this phone · {file}"),
                disclosure: String::new(),
                planner: Arc::new(planner),
            });
        }
        let config =
            match self.load_provider_config(provider_id).await {
                Some(config) if config.enabled => config,
                Some(_) => {
                    return Err(
                        "That provider is turned off. Turn it on in Providers & Models.".to_owned(),
                    );
                }
                None if HarnessId::parse(provider_id).is_some() => return Err(
                    "CLI harnesses (agy, claude, dsh) cannot run a Live session yet. Pick an API \
                     model or the local model."
                        .to_owned(),
                ),
                None => return Err("Pick a model from a provider that is set up.".to_owned()),
            };
        let name = if config.display_name.trim().is_empty() {
            provider_id.to_owned()
        } else {
            config.display_name.clone()
        };
        if mesa_proto::provider_needs_api_key(provider_id)
            && !self.shared.has_provider_key(provider_id)
        {
            return Err(format!(
                "No API key set for {name}. Add one in Providers & Models."
            ));
        }
        let base_url = config.base_url.trim().to_owned();
        if !base_url.starts_with("https://") {
            return Err(format!(
                "{name} has no https endpoint. Live sessions send only over https."
            ));
        }
        let host = endpoint_host(&base_url);
        let api_key = self.shared.provider_key(provider_id).unwrap_or_default();
        let planner =
            GenerationPlanner::remote(client, provider_id, &base_url, &api_key, model, quota);
        Ok(BoundRoute {
            route: PlannerRoute::Remote {
                provider: provider_id.to_owned(),
                model: model.to_owned(),
                endpoint: host.clone(),
            },
            label: format!("{name} · {model}"),
            disclosure: format!("{name} ({model}) at {host}; usage is billed by {name}"),
            planner: Arc::new(planner),
        })
    }

    /// Apply one press from the pill or Settings. Only the current run takes
    /// presses; Stop also cancels the run's token at once.
    pub(super) fn pilot_session_press(&self, run_id: &str, verb: &str) {
        let Some(command) = session_command(session_verb(verb)) else {
            log::debug!("ignoring an unknown pilot session press");
            return;
        };
        let Some(run) = self.pilot_session.run.as_ref() else {
            log::debug!("ignoring a pilot session press with no run");
            return;
        };
        if run.run_id != run_id {
            log::debug!("ignoring a stale pilot session press");
            return;
        }
        if command == SessionCommand::Stop {
            run.token.cancel();
        }
        let _ = run.commands.send(command);
    }

    /// Host actions for a session arrive as `session_<verb>:<run_id>`.
    pub(super) fn on_pilot_session_action(&self, action: &str) {
        let Some((verb, run_id)) = action.split_once(':') else {
            return;
        };
        self.pilot_session_press(run_id, verb);
    }

    /// Apply the worker's latest view for the current run only.
    pub(super) async fn on_pilot_session_view(&mut self, run_id: String, view: PilotSessionView) {
        match self.pilot_session.run.as_ref() {
            Some(run) if run.run_id == run_id => {}
            _ => {
                log::debug!("ignoring a late pilot session view");
                return;
            }
        }
        self.pilot_session.view = view;
        self.emit_pilot_session().await;
    }

    /// The run's single end: release its keep-alive slot and show why it ended.
    pub(super) async fn on_pilot_session_ended(&mut self, run_id: String, end: SessionEnd) {
        match self.pilot_session.run.as_ref() {
            Some(run) if run.run_id == run_id => {}
            _ => {
                log::debug!("ignoring a late pilot session end");
                return;
            }
        }
        self.pilot_session.run = None;
        self.keepalive_end();
        let mut view = std::mem::take(&mut self.pilot_session.view);
        view.run_id = run_id;
        view.phase = mesa_proto::PilotSessionPhase::Ended;
        view.consent.clear();
        view.message = end_message(&end);
        self.pilot_session.view = view;
        self.emit_pilot_session().await;
    }

    /// Stop the session on teardown or Pill Off. The worker ends and reports.
    pub(super) fn cancel_pilot_session(&self) {
        if let Some(run) = self.pilot_session.run.as_ref() {
            run.token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_consent_host_never_shows_a_path_query_or_credentials() {
        assert_eq!(
            endpoint_host("https://api.example.com/v1/chat"),
            "api.example.com"
        );
        assert_eq!(
            endpoint_host("https://user:secret@api.example.com:8443/v1?key=1"),
            "api.example.com:8443"
        );
        assert_eq!(
            endpoint_host("https://api.example.com:443/v1"),
            "api.example.com"
        );
        assert_eq!(
            endpoint_host("https://[2001:db8::1]:443/v1"),
            "[2001:db8::1]"
        );
        assert_eq!(
            endpoint_host("https://[2001:db8::1]:8443/v1"),
            "[2001:db8::1]:8443"
        );
        assert_eq!(
            endpoint_host("https://api.example.com:x/v1"),
            "api.example.com"
        );
        assert_eq!(endpoint_host("https://"), "the endpoint");
    }

    #[test]
    fn presses_map_only_the_known_verbs() {
        for (verb, command) in [
            ("use", SessionCommand::Use),
            ("share", SessionCommand::Share),
            ("decline", SessionCommand::Decline),
            ("run", SessionCommand::Run),
            ("replan", SessionCommand::Replan),
            ("approve", SessionCommand::Approve),
            ("pause", SessionCommand::Pause),
            ("resume", SessionCommand::Resume),
            ("again", SessionCommand::Again),
            ("stop", SessionCommand::Stop),
            ("pill_failed", SessionCommand::PillFailed),
        ] {
            assert_eq!(session_command(verb), Some(command));
        }
        assert_eq!(
            session_command(session_verb("session_share")),
            Some(SessionCommand::Share)
        );
        assert_eq!(session_command("live_point"), None);
        assert_eq!(session_command("tap"), None);
    }

    #[test]
    fn every_end_has_a_fixed_user_line() {
        assert!(end_message(&SessionEnd::Declined).contains("Nothing was shared"));
        assert!(end_message(&SessionEnd::Stopped).starts_with("Stopped"));
        assert_eq!(
            end_message(&SessionEnd::Failed("Failed here.".to_owned())),
            "Failed here."
        );
    }
}
