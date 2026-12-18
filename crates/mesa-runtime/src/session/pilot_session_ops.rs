//! Actor wiring for Pilot Live sessions (Mesa 15.1).
//!
//! The actor checks readiness, binds the route to one exact provider and model,
//! admits the run through `PilotService` under the `pilot-live:` owner and hands
//! one [`SessionWorker`] its own task. The worker never touches chat state. Its
//! views and its single end come back as [`AuxEvent`]s, and only the current run
//! may update the state. Presses name their run, so a stale press is dropped.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use mesa_core::pilot_live_session::PlannerRoute;
use mesa_core::pilot_speech::{
    encode_wav_16k_mono, SpeechEvent, UtteranceDetector, MAX_CHUNK_SAMPLES,
};
use mesa_proto::{
    ClientBody, DaemonBody, HarnessId, PilotReadiness, PilotSessionPhase, PilotSessionView,
    SpeechSetupView, LOCAL_GGUF_PROVIDER_ID, MIC_ALLOWED,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_util::sync::CancellationToken;

use super::voice_ops::transcribe_with;
use super::{AuxEvent, Session};
use crate::local_llm::models as llm_models;
use crate::pilot::live::{admit_live_run, owner_tag, LiveHostSink, LivePlan};
use crate::pilot::session_planner::{planner_client, GenerationPlanner};
use crate::pilot::session_prompt::MAX_TASK_CHARS;
use crate::pilot::session_run::{
    SessionCommand, SessionEnd, SessionEvent, SessionPlanner, SessionSetup, SessionWorker,
    HOST_SESSION_HIDE, HOST_SESSION_MIC_PREPARE, HOST_SESSION_MIC_STOP,
};
use crate::pilot::stage_server::new_stage_token;
use crate::pilot::PilotService;
use crate::shell::ShellLauncher;
use crate::speech::engine::Backend;

const WORKER_FAILED: &str = "The Live session stopped unexpectedly. Nothing else will be tapped.";
const LOCKED_REASON: &str =
    "The phone locked, so the session stopped. Nothing else will be tapped.";
const MIC_FAILED_REASON: &str =
    "The microphone stopped, so the session stopped. Nothing else will be tapped.";
const MIC_DENIED_REASON: &str =
    "Microphone access is off for Mesa. Allow it, then start Hands-free again.";
/// One audio chunk from the microphone: 16-bit samples, little-endian.
const MAX_AUDIO_BYTES: usize = MAX_CHUNK_SAMPLES * 2;

/// The one session this actor knows about.
struct SessionRun {
    run_id: String,
    /// Cancels the whole run: Settings Stop, Pill Off and teardown use it.
    token: CancellationToken,
    /// Open only while the worker has the recorder running. Every chunk is
    /// dropped while it is closed, so no audio is heard before the start.
    capture: Arc<AtomicBool>,
    commands: UnboundedSender<SessionCommand>,
    /// The pill's first-draw confirmations for this run's outlines.
    draws: UnboundedSender<String>,
    /// Set only for a Hands-free run: the microphone's listener.
    hearing: Option<Hearing>,
    /// The fixed line that replaces the end message when the cause is known.
    reason: Option<String>,
}

/// The Hands-free listener of one run. Its audio arrives from the microphone.
struct Hearing {
    detector: UtteranceDetector,
    /// The latest transcript, shared with the worker, which takes it on `Heard`.
    spoken: Arc<Mutex<Option<String>>>,
    /// The id of the newest utterance. Any older transcript is dropped.
    latest: u64,
    /// Speech is in progress. Resume is refused until it ends.
    speaking: bool,
}

/// Serializes Hands-free transcriptions, since they share one guest WAV path.
fn whisper_gate() -> Arc<tokio::sync::Mutex<()>> {
    static GATE: OnceLock<Arc<tokio::sync::Mutex<()>>> = OnceLock::new();
    GATE.get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Session state on the actor. `view` is the last state to show in Settings.
#[derive(Default)]
pub(super) struct PilotSessionState {
    run: Option<SessionRun>,
    view: PilotSessionView,
    generation: u64,
    press: PressGate,
}

/// The one press the pill or Settings may send next. It opens with the press id
/// of the worker's latest view and closes on the first accepted press. A
/// duplicate, a stale id and a press without an id are all dropped. `stop` and
/// a pill failure bypass it, so Stop always reaches the run.
#[derive(Default)]
struct PressGate {
    open: Option<String>,
}

impl PressGate {
    /// Open for the buttons of the view just shown. An empty id closes it.
    fn open_for(&mut self, press_id: &str) {
        self.open = (!press_id.is_empty()).then(|| press_id.to_owned());
    }

    /// Accept `press_id` once, and only when it is the open id.
    fn accept(&mut self, press_id: &str) -> bool {
        if self.open.as_deref() == Some(press_id) {
            self.open = None;
            return true;
        }
        false
    }
}

/// Split a host press `session_<verb>:<run>[:<press>]`. A missing press id is
/// empty, which only `stop` can use.
fn split_session_action(action: &str) -> Option<(&str, &str, &str)> {
    let mut parts = action.splitn(3, ':');
    let verb = parts.next()?;
    let run_id = parts.next()?;
    let press_id = parts.next().unwrap_or_default();
    Some((verb, run_id, press_id))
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

/// Whether a phase takes a spoken task or correction. Speech in any other phase
/// is not kept, so a transcript never waits for a screen that is no longer shown.
fn phase_hears(phase: PilotSessionPhase) -> bool {
    matches!(
        phase,
        PilotSessionPhase::Listening | PilotSessionPhase::Review | PilotSessionPhase::Finished
    )
}

/// The spoken stop word, which ends the session like the Stop button.
fn is_spoken_stop(text: &str) -> bool {
    text.trim()
        .trim_end_matches(['.', '!', '?'])
        .eq_ignore_ascii_case("stop")
}

/// The fixed line for a press that ends the run for a known cause.
fn press_reason(verb: &str) -> Option<&'static str> {
    match session_verb(verb) {
        "locked" => Some(LOCKED_REASON),
        "mic_failed" => Some(MIC_FAILED_REASON),
        "mic_denied" => Some(MIC_DENIED_REASON),
        _ => None,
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
        "locked" => SessionCommand::Locked,
        "mic_failed" | "mic_denied" => SessionCommand::MicFailed,
        "mic_ready" => SessionCommand::MicReady,
        "mic_started" => SessionCommand::MicStarted,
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

/// The readiness rows Settings shows, in order, each with its one-line fix.
/// Shizuku, Pill On and the speech model gate a Start. The microphone row shows
/// the real permission and never gates one: Android asks when Hands-free starts.
fn readiness_rows(shizuku: bool, pill: bool, speech: &SpeechSetupView) -> Vec<PilotReadiness> {
    let row = |item: &str, ready: bool, fix: &str| PilotReadiness {
        item: item.to_owned(),
        ready,
        fix: if ready { String::new() } else { fix.to_owned() },
    };
    let speech_fix = format!("{} {}", speech.message, speech.fix);
    vec![
        row("Shizuku", shizuku, "Use Check Shizuku above, then recheck."),
        row(
            "Pill On",
            pill,
            "Turn on Pill On above. If the pill does not appear, allow Mesa to draw over other apps.",
        ),
        row("Speech model", speech.is_ready(), speech_fix.trim()),
        row(
            "Microphone",
            speech.mic == MIC_ALLOWED,
            "Android asks for the microphone when Hands-free starts.",
        ),
    ]
}

/// The refusal for a Hands-free start while speech is not ready. It repeats the
/// state's own message and fix, so Settings and the refusal say the same thing.
fn speech_refusal(view: &SpeechSetupView) -> String {
    format!(
        "Hands-free needs speech set up. {} {}",
        view.message, view.fix
    )
    .trim()
    .to_owned()
}

/// The refusal for a CLI harness route. Each harness has its own reason: its
/// isolated single-turn adapter cannot be verified in this build, so the route
/// stays off rather than running the coding harness.
fn cli_route_refusal(harness: HarnessId) -> String {
    format!(
        "{} cannot run a Live session yet: its isolated single-turn adapter cannot be verified in this build, so this route stays off. Pick an API model or the local model.",
        harness.picker_label()
    )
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
                self.pilot_session_start(&task, &provider_id, &model_id, false)
                    .await
            }
            ClientBody::PilotSessionStartHandsFree {
                provider_id,
                model_id,
            } => {
                self.pilot_session_start("", &provider_id, &model_id, true)
                    .await
            }
            ClientBody::PilotSessionAction {
                run_id,
                verb,
                press_id,
            } => {
                self.pilot_session_press(&run_id, &verb, &press_id);
            }
            ClientBody::PilotSessionRefresh => {
                // Recheck the speech setup too. The probe answers later, and
                // its answer refreshes the rows again.
                self.start_speech_probe();
                self.emit_pilot_session().await;
            }
            _ => {}
        }
    }

    /// Publish the session state for Settings and the pill's last line, with
    /// the readiness rows checked now.
    pub(super) async fn emit_pilot_session(&mut self) {
        let shizuku = self.shared.pilot().status().state.connected();
        self.pilot_session.view.readiness =
            readiness_rows(shizuku, self.pilot.overlay, self.voice.speech.view());
        self.emit(DaemonBody::PilotSession(self.pilot_session.view.clone()))
            .await;
    }

    /// Show a refusal in Settings. Nothing is read, shared or drawn. A refused
    /// Start while a run is live only changes the message, so the live run's
    /// view and its buttons stay in place.
    async fn pilot_session_note(&mut self, message: &str) {
        if self.pilot_session.run.is_some() {
            self.pilot_session.view.message = message.to_owned();
        } else {
            self.pilot_session.view = PilotSessionView {
                message: message.to_owned(),
                ..PilotSessionView::default()
            };
        }
        self.emit_pilot_session().await;
    }

    /// Check readiness, bind the route, admit the run and start its worker.
    /// A Hands-free start has no typed task: the worker listens for the spoken one.
    async fn pilot_session_start(
        &mut self,
        task: &str,
        provider_id: &str,
        model_id: &str,
        hands_free: bool,
    ) {
        if self.pilot_session.run.is_some() {
            self.pilot_session_note("A Live session is already running. Stop it first.")
                .await;
            return;
        }
        let task = task.trim();
        if !hands_free && task.is_empty() {
            self.pilot_session_note("Type what the phone should do first.")
                .await;
            return;
        }
        if task.chars().count() > MAX_TASK_CHARS {
            self.pilot_session_note("The task is too long. Shorten it to 1000 characters.")
                .await;
            return;
        }
        if hands_free && !self.voice.speech.ready() {
            let message = speech_refusal(self.voice.speech.view());
            self.pilot_session_note(&message).await;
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
        let (draws_tx, draws_rx) = unbounded_channel();
        let capture = Arc::new(AtomicBool::new(false));
        let spoken = Arc::new(Mutex::new(None));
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
            draws: draws_rx,
            spoken: spoken.clone(),
            hands_free,
            capture: capture.clone(),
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
        let hearing = hands_free.then(|| Hearing {
            detector: UtteranceDetector::new(),
            spoken,
            latest: 0,
            speaking: false,
        });
        self.pilot_session.run = Some(SessionRun {
            run_id: run_id.clone(),
            token,
            capture,
            commands: commands_tx,
            draws: draws_tx,
            hearing,
            reason: None,
        });
        if hands_free {
            // Prepare only, while Mesa is visible: the permission and the
            // foreground service. The worker starts recording after the bind
            // and consent, and only then does audio reach the actor.
            let _ = self
                .shared
                .transport
                .host_request(HOST_SESSION_MIC_PREPARE, &run_id);
        }
        // Closed until the worker's first view opens it.
        self.pilot_session.press = PressGate::default();
        self.pilot_session.view = PilotSessionView {
            run_id,
            route: bound.label,
            message: if hands_free {
                "Starting Hands-free…".to_owned()
            } else {
                "Starting the session…".to_owned()
            },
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
        let config = match self.load_provider_config(provider_id).await {
            Some(config) if config.enabled => config,
            Some(_) => {
                return Err(
                    "That provider is turned off. Turn it on in Providers & Models.".to_owned(),
                );
            }
            None => match HarnessId::parse(provider_id) {
                Some(harness) => return Err(cli_route_refusal(harness)),
                None => return Err("Pick a model from a provider that is set up.".to_owned()),
            },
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
    /// presses. Every verb but Stop and a pill failure must carry the open
    /// `press_id` of the view it was pressed from, and is then closed. Stop also
    /// cancels the run's token at once.
    pub(super) fn pilot_session_press(&mut self, run_id: &str, verb: &str, press_id: &str) {
        if session_verb(verb) == "drawn" {
            // The pill's first-draw confirmation. It is not a press: it takes no
            // press id and is matched to one outline by its rectangle.
            if let Some(run) = self
                .pilot_session
                .run
                .as_ref()
                .filter(|run| run.run_id == run_id)
            {
                let _ = run.draws.send(press_id.to_owned());
            }
            return;
        }
        // The phone's microphone answers name their run and are not presses, so
        // they bypass the press gate. Each goes only to the run it names.
        if matches!(session_verb(verb), "mic_ready" | "mic_started") {
            if let Some(run) = self
                .pilot_session
                .run
                .as_ref()
                .filter(|run| run.run_id == run_id)
            {
                let command = if session_verb(verb) == "mic_ready" {
                    SessionCommand::MicReady
                } else {
                    SessionCommand::MicStarted
                };
                let _ = run.commands.send(command);
            } else {
                log::debug!("ignoring a microphone answer for another run");
            }
            return;
        }
        let Some(command) = session_command(session_verb(verb)) else {
            log::debug!("ignoring an unknown pilot session press");
            return;
        };
        let Some(run) = self.pilot_session.run.as_mut() else {
            log::debug!("ignoring a pilot session press with no run");
            return;
        };
        if run.run_id != run_id {
            log::debug!("ignoring a stale pilot session press");
            return;
        }
        // Resume waits for the speech to end, so a press cannot race the speaker.
        if command == SessionCommand::Resume
            && run.hearing.as_ref().is_some_and(|hearing| hearing.speaking)
        {
            log::debug!("ignoring Resume while speech is in progress");
            return;
        }
        let urgent = matches!(
            command,
            SessionCommand::Stop
                | SessionCommand::PillFailed
                | SessionCommand::Locked
                | SessionCommand::MicFailed
        );
        if !urgent && !self.pilot_session.press.accept(press_id) {
            log::debug!("ignoring a stale or repeated pilot session press");
            return;
        }
        if let Some(reason) = press_reason(verb) {
            run.reason = Some(reason.to_owned());
        }
        if matches!(
            command,
            SessionCommand::Stop | SessionCommand::Locked | SessionCommand::MicFailed
        ) {
            run.token.cancel();
        }
        // Pause, Stop and every end close the microphone at once, before the
        // worker has acted on the press.
        if matches!(
            command,
            SessionCommand::Pause
                | SessionCommand::Stop
                | SessionCommand::PillFailed
                | SessionCommand::Locked
                | SessionCommand::MicFailed
        ) {
            run.capture.store(false, Ordering::Release);
        }
        let _ = run.commands.send(command);
    }

    /// Host actions for a session arrive as `session_<verb>:<run_id>[:<press_id>]`.
    pub(super) fn on_pilot_session_action(&mut self, action: &str) {
        let Some((verb, run_id, press_id)) = split_session_action(action) else {
            return;
        };
        self.pilot_session_press(run_id, verb, press_id);
    }

    /// Apply the worker's latest view for the current run only. Its press id
    /// opens the buttons it shows.
    pub(super) async fn on_pilot_session_view(&mut self, run_id: String, view: PilotSessionView) {
        match self.pilot_session.run.as_ref() {
            Some(run) if run.run_id == run_id => {}
            _ => {
                log::debug!("ignoring a late pilot session view");
                return;
            }
        }
        self.pilot_session.press.open_for(&view.press_id);
        self.pilot_session.view = view;
        self.emit_pilot_session().await;
    }

    /// The run's single end: release its keep-alive slot and show why it ended.
    pub(super) async fn on_pilot_session_ended(&mut self, run_id: String, end: SessionEnd) {
        let (hands_free, reason) = match self.pilot_session.run.as_ref() {
            Some(run) if run.run_id == run_id => (run.hearing.is_some(), run.reason.clone()),
            _ => {
                log::debug!("ignoring a late pilot session end");
                return;
            }
        };
        self.pilot_session.run = None;
        self.pilot_session.press = PressGate::default();
        self.keepalive_end();
        if hands_free {
            let _ = self
                .shared
                .transport
                .host_request(HOST_SESSION_MIC_STOP, &run_id);
        }
        let mut view = std::mem::take(&mut self.pilot_session.view);
        view.run_id = run_id;
        view.phase = mesa_proto::PilotSessionPhase::Ended;
        view.consent.clear();
        view.message = reason.unwrap_or_else(|| end_message(&end));
        self.pilot_session.view = view;
        self.emit_pilot_session().await;
    }

    /// One Hands-free microphone chunk. Speech onset pauses the session, and an
    /// end of speech lets the transcript be taken. Only the chunk's run hears it.
    pub(super) fn on_pilot_audio(&mut self, run_id: &str, pcm: &[u8]) {
        let Some(samples) = pcm_samples(pcm) else {
            return;
        };
        let Some(run) = self
            .pilot_session
            .run
            .as_mut()
            .filter(|run| run.run_id == run_id)
        else {
            return;
        };
        let Some(hearing) = run.hearing.as_mut() else {
            return;
        };
        // Capture is closed: this audio is stale. Drop it and forget any speech
        // half-heard, so nothing from before a pause or stop is ever transcribed.
        if !run.capture.load(Ordering::Acquire) {
            hearing.detector = UtteranceDetector::new();
            hearing.speaking = false;
            return;
        }
        let Ok(events) = hearing.detector.push(&samples) else {
            return;
        };
        let mut utterances = Vec::new();
        for event in events {
            match event {
                SpeechEvent::Onset => {
                    hearing.speaking = true;
                    let _ = run.commands.send(SessionCommand::SpeechOnset);
                }
                SpeechEvent::Discarded => {
                    hearing.speaking = false;
                    let _ = run.commands.send(SessionCommand::SpeechEnd);
                }
                SpeechEvent::Utterance { id, samples, .. } => {
                    hearing.speaking = false;
                    hearing.latest = id;
                    utterances.push((id, samples));
                    let _ = run.commands.send(SessionCommand::SpeechEnd);
                }
            }
        }
        if utterances.is_empty() {
            return;
        }
        let run_id = run_id.to_owned();
        let backend = self.voice.speech.backend();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        for (id, speech) in utterances {
            tokio::spawn(transcribe_utterance(
                self.aux_tx.clone(),
                backend.clone(),
                launcher.clone(),
                data_dir.clone(),
                run_id.clone(),
                id,
                speech,
            ));
        }
    }

    /// The transcript of one utterance. Only the newest utterance of the
    /// current run is kept, and only in a phase that takes speech.
    pub(super) async fn on_pilot_utterance(
        &mut self,
        run_id: String,
        id: u64,
        result: Result<String, String>,
    ) {
        let mut notice = None;
        let phase = self.pilot_session.view.phase;
        match self.pilot_session.run.as_mut() {
            Some(run) if run.run_id == run_id => {
                let Some(hearing) = run.hearing.as_mut() else {
                    return;
                };
                if hearing.latest != id {
                    return;
                }
                match result {
                    Err(message) => notice = Some(format!("Did not hear that: {message}")),
                    Ok(text) => {
                        let text = text.trim().to_owned();
                        if is_spoken_stop(&text) {
                            run.token.cancel();
                            let _ = run.commands.send(SessionCommand::Stop);
                        } else if phase_hears(phase) {
                            if let Ok(mut slot) = hearing.spoken.lock() {
                                *slot = Some(text);
                            }
                            let _ = run.commands.send(SessionCommand::Heard);
                        }
                    }
                }
            }
            _ => {
                log::debug!("ignoring a late Hands-free transcript");
                return;
            }
        }
        if let Some(message) = notice {
            self.pilot_session.view.message = message;
            self.emit_pilot_session().await;
        }
    }

    /// Stop the session on teardown or Pill Off. The worker ends and reports.
    pub(super) fn cancel_pilot_session(&self) {
        if let Some(run) = self.pilot_session.run.as_ref() {
            run.capture.store(false, Ordering::Release);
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
    fn the_press_gate_accepts_the_open_id_exactly_once() {
        let mut gate = PressGate::default();
        assert!(!gate.accept("4"), "nothing is open before the first view");
        gate.open_for("4");
        assert!(gate.accept("4"));
        assert!(!gate.accept("4"), "a repeated press is dropped");
    }

    #[test]
    fn the_press_gate_drops_stale_and_unbound_presses() {
        let mut gate = PressGate::default();
        gate.open_for("5");
        assert!(!gate.accept("4"), "a press from an earlier view is stale");
        assert!(!gate.accept(""), "a press with no id is never accepted");
        assert!(gate.accept("5"));
    }

    #[test]
    fn a_newer_view_replaces_the_open_id_and_an_empty_view_closes_it() {
        let mut gate = PressGate::default();
        gate.open_for("1");
        gate.open_for("2");
        assert!(!gate.accept("1"), "the older view's buttons are gone");
        assert!(gate.accept("2"));
        gate.open_for("3");
        gate.open_for("");
        assert!(!gate.accept("3"), "an ended view has no buttons");
    }

    #[test]
    fn a_host_press_splits_into_verb_run_and_optional_press() {
        assert_eq!(
            split_session_action("session_run:abc:9"),
            Some(("session_run", "abc", "9"))
        );
        assert_eq!(
            split_session_action("session_stop:abc"),
            Some(("session_stop", "abc", ""))
        );
        assert_eq!(split_session_action("session_stop"), None);
    }

    #[test]
    fn readiness_names_each_missing_item_with_its_fix() {
        let mut speech = SpeechSetupView {
            stage: mesa_proto::STAGE_MISSING_MODEL.to_owned(),
            ..Default::default()
        };
        speech.message = "Whisper turns speech into text.".to_owned();
        speech.fix = "Press Install Whisper.".to_owned();
        speech.mic = mesa_proto::MIC_ASK_ON_START.to_owned();
        let rows = readiness_rows(false, true, &speech);
        let shizuku = rows.iter().find(|row| row.item == "Shizuku").expect("row");
        assert!(!shizuku.ready);
        assert!(shizuku.fix.contains("Check Shizuku"));
        let pill = rows.iter().find(|row| row.item == "Pill On").expect("row");
        assert!(pill.ready && pill.fix.is_empty(), "a ready item has no fix");
        let model = rows
            .iter()
            .find(|row| row.item == "Speech model")
            .expect("row");
        assert!(!model.ready);
        assert!(model.fix.contains("Install Whisper"), "{}", model.fix);
        let mic = rows
            .iter()
            .find(|row| row.item == "Microphone")
            .expect("row");
        assert!(!mic.ready, "ask on start is not a granted permission");

        speech.stage = mesa_proto::STAGE_READY.to_owned();
        speech.mic = mesa_proto::MIC_ALLOWED.to_owned();
        let rows = readiness_rows(true, true, &speech);
        assert!(rows.iter().all(|row| row.ready), "every row ready");
        assert!(speech_refusal(&speech).starts_with("Hands-free needs speech set up."));
    }

    #[test]
    fn each_cli_harness_has_its_own_refusal() {
        for harness in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            let text = cli_route_refusal(harness);
            assert!(text.contains(harness.picker_label()), "{text}");
            assert!(text.contains("stays off"), "{text}");
        }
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

/// The samples of one microphone chunk, or `None` when the bytes are not whole
/// 16-bit samples or the chunk is larger than the capture ever sends.
fn pcm_samples(pcm: &[u8]) -> Option<Vec<i16>> {
    if pcm.len() > MAX_AUDIO_BYTES || !pcm.len().is_multiple_of(2) {
        return None;
    }
    Some(
        pcm.chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect(),
    )
}

/// Write one utterance as a WAV in the app's voice folder, transcribe it in
/// the guest, and report the text for `run_id`. The host file is always removed.
async fn transcribe_utterance(
    tx: UnboundedSender<AuxEvent>,
    backend: Option<Backend>,
    launcher: Option<ShellLauncher>,
    data_dir: PathBuf,
    run_id: String,
    id: u64,
    speech: Vec<i16>,
) {
    let voice_dir = data_dir.join("voice");
    let host_wav = voice_dir.join(format!("pilot-{run_id}-{id}.wav"));
    let result = match backend {
        None => Err("Speech is not ready. Set it up in Settings.".to_owned()),
        Some(backend) => {
            let written = std::fs::create_dir_all(&voice_dir)
                .and_then(|()| std::fs::write(&host_wav, encode_wav_16k_mono(&speech)));
            match written {
                Err(_) => Err("Could not save the recording".to_owned()),
                Ok(()) => {
                    let gate = whisper_gate();
                    let _turn = gate.lock().await;
                    transcribe_with(&backend, launcher.as_ref(), &data_dir, &host_wav).await
                }
            }
        }
    };
    let _ = std::fs::remove_file(&host_wav);
    let _ = tx.send(AuxEvent::PilotUtterance { run_id, id, result });
}

#[cfg(test)]
mod hands_free_tests {
    use super::*;

    #[test]
    fn hands_free_verbs_map_to_the_worker_and_end_the_run_with_a_reason() {
        assert_eq!(session_command("locked"), Some(SessionCommand::Locked));
        assert_eq!(
            session_command("mic_failed"),
            Some(SessionCommand::MicFailed)
        );
        assert_eq!(
            session_command("mic_denied"),
            Some(SessionCommand::MicFailed)
        );
        assert!(press_reason("session_locked").is_some_and(|text| text.contains("locked")));
        assert_eq!(press_reason("stop"), None);
        let split = split_session_action("session_locked:run-1");
        assert_eq!(split, Some(("session_locked", "run-1", "")));
    }

    #[test]
    fn spoken_stop_and_the_phases_that_take_speech_follow_the_rules() {
        assert!(is_spoken_stop("Stop."));
        assert!(is_spoken_stop(" stop "));
        assert!(!is_spoken_stop("stop the music"));
        assert!(phase_hears(PilotSessionPhase::Listening));
        assert!(phase_hears(PilotSessionPhase::Review));
        assert!(phase_hears(PilotSessionPhase::Finished));
        assert!(!phase_hears(PilotSessionPhase::Running));
        assert!(!phase_hears(PilotSessionPhase::Paused));
    }

    #[test]
    fn a_microphone_chunk_is_whole_bounded_little_endian_samples() {
        assert_eq!(pcm_samples(&[1_u8, 0, 255, 255]), Some(vec![1, -1]));
        assert_eq!(pcm_samples(&[1_u8]), None, "an odd byte is not a sample");
        let oversized = [0_u8; MAX_AUDIO_BYTES + 2];
        assert_eq!(pcm_samples(&oversized), None, "a larger chunk is refused");
    }
}
