//! Actor wiring for Pilot Live sessions (Mesa 15.1).
//!
//! The actor checks readiness, binds the route to one exact provider and model,
//! admits the run through `PilotService` under the `pilot-live:` owner and hands
//! one [`SessionWorker`] its own task. The worker never touches chat state. Its
//! views and its single end come back as [`AuxEvent`]s, and only the current run
//! may update the state. Presses name their run, so a stale press is dropped.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mesa_core::pilot_live_session::PlannerRoute;
use mesa_core::pilot_speech::{
    capture_fault, encode_wav_16k_mono, fault_text, is_test_phrase, utterance_fault, CaptureFacts,
    CaptureFault, SpeechEvent, UtteranceDetector, MAX_CHUNK_SAMPLES,
};
use mesa_proto::{
    ClientBody, DaemonBody, HarnessId, PilotReadiness, PilotSessionPhase, PilotSessionView,
    PilotVoiceTestView, SpeechSetupView, LOCAL_GGUF_PROVIDER_ID, MIC_ALLOWED, VOICE_CHECKING,
    VOICE_FAILED, VOICE_HEARD, VOICE_IDLE, VOICE_LISTENING, VOICE_PREPARING,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::voice_ops::transcribe_with;
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::local_llm::{models as llm_models, LocalHold};
use crate::pilot::live::{admit_live_run, owner_tag, LiveHostSink, LivePlan, Rect};
use crate::pilot::session_planner::{planner_client, GenerationPlanner};
use crate::pilot::session_prompt::MAX_TASK_CHARS;
use crate::pilot::session_run::{
    SessionCommand, SessionEnd, SessionEvent, SessionPlanner, SessionSetup, SessionWorker,
    HOST_SESSION_HIDE, HOST_SESSION_MIC_PREPARE, HOST_SESSION_MIC_RELEASE, HOST_SESSION_MIC_START,
    HOST_SESSION_MIC_STOP, HOST_SESSION_NOTE,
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
    /// Keeps the local model held until the run ends (local route only).
    _hold: Option<LocalHold>,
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
    /// Sends the pill's text-only notes (capture and Heard lines) for this run.
    host: LiveHostSink,
    /// The pill's last reported rectangle, read by the worker before each tap.
    pill: Arc<Mutex<Option<Rect>>>,
}

/// The Hands-free listener of one run. Its audio arrives from the microphone.
struct Hearing {
    detector: UtteranceDetector,
    /// The latest transcript, shared with the worker, which takes it on `Heard`.
    spoken: Arc<Mutex<Option<String>>>,
    /// The id of the newest utterance. Any older transcript is dropped.
    latest: u64,
    /// Speech is in progress. Presses other than Stop and Pause are refused
    /// until it ends, so speech never grants Share, Run, Approve or Resume.
    speaking: bool,
    /// Any chunk was accepted in this capture, and any sample was non-zero.
    pcm_seen: bool,
    nonzero_seen: bool,
    /// The capture was open at the last check. Opening starts the quiet clock.
    was_open: bool,
    /// When the capture last heard speech loudness, or when it opened.
    quiet_since: Instant,
    /// The standing fault of this capture, from the last check.
    noted: Option<CaptureFault>,
    /// Transcriptions still running for this run. Pause, Stop and the end of
    /// the run abort them, which drops each engine child (`kill_on_drop`) and
    /// removes its private recording.
    inflight: Vec<tokio::task::AbortHandle>,
}

impl Drop for Hearing {
    fn drop(&mut self) {
        self.abort_inflight();
    }
}

impl Hearing {
    /// An explicit Pause: forget the half-heard speech and any pending audio,
    /// stop the transcriptions in flight, and drop their results. Nothing from
    /// before the pause can reach a resumed task, because no utterance id can
    /// equal `0`.
    fn reset_for_pause(&mut self) {
        self.detector = UtteranceDetector::new();
        self.speaking = false;
        self.latest = 0;
        self.abort_inflight();
    }

    fn abort_inflight(&mut self) {
        for handle in self.inflight.drain(..) {
            handle.abort();
        }
    }

    /// Try again after a quiet or unusable capture: start the listen afresh.
    /// The quiet clock, the signal flags and any hint restart from zero, so a
    /// dead microphone is reported again after its own two or five seconds.
    fn restart_listen(&mut self) {
        self.reset_for_pause();
        self.pcm_seen = false;
        self.nonzero_seen = false;
        self.noted = None;
        self.quiet_since = Instant::now();
    }
}

/// Presses that stay live while speech is in progress: Stop and Pause always
/// reach the run, and a failure or lock ends it. Everything else waits for the
/// speech to end and a fresh view, so speech never grants an action.
fn allowed_during_speech(command: SessionCommand) -> bool {
    matches!(
        command,
        SessionCommand::Stop
            | SessionCommand::Pause
            | SessionCommand::PillFailed
            | SessionCommand::Locked
            | SessionCommand::MicFailed
    )
}

/// One Hands-free microphone chunk as the daemon queued it. `capture` is the id
/// Rust minted for the recorder before it started and the recorder carried back
/// through JNI, so a late chunk can never take the id of a newer capture.
/// `generation` is the [`MicLink`] generation current when the chunk arrived,
/// and only the lost-chunk gap check uses it.
pub struct MicChunk {
    pub run_id: String,
    pub capture: u64,
    pub generation: u64,
    pub pcm: Vec<u8>,
}

/// Shared by the daemon's microphone entry point and the actor. Every change
/// that makes queued audio meaningless (a pause, a stop, a resume, a lost chunk)
/// advances the generation, so a stale chunk is recognised and discarded
/// whichever side reaches it first.
#[derive(Default)]
pub struct MicLink {
    generation: AtomicU64,
    /// The capture id Rust minted for the one recorder that may be heard now.
    /// Zero means no recorder may be heard.
    capture: AtomicU64,
    overflowed: AtomicBool,
}

impl MicLink {
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The minted capture id that may be heard now, or zero.
    pub fn capture(&self) -> u64 {
        self.capture.load(Ordering::Acquire)
    }

    /// Close the current capture: queued and late audio from it is stale, and
    /// nothing is heard until the next [`Self::mint`].
    pub fn advance(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.capture.store(0, Ordering::Release);
    }

    /// Mint the id of the next capture, before its recorder starts. Every
    /// earlier capture is closed by it.
    pub fn mint(&self) -> u64 {
        let next = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.capture.store(next, Ordering::Release);
        next
    }

    /// Called when the bounded queue is full and a chunk was lost. Returns true
    /// only for the first loss until the actor clears it, so each gap is
    /// reported once.
    pub fn mark_overflow(&self) -> bool {
        // The gap makes queued chunks stale, but the recorder keeps its capture.
        self.generation.fetch_add(1, Ordering::AcqRel);
        !self.overflowed.swap(true, Ordering::AcqRel)
    }

    pub fn clear_overflow(&self) {
        self.overflowed.store(false, Ordering::Release);
    }
}

/// One transcription job: the utterance and the capture it came from.
struct UtteranceJob {
    run_id: String,
    id: u64,
    generation: u64,
    speech: Vec<i16>,
}

/// Host requests for Speak results: one verified outcome to speak, and its stop.
const HOST_SESSION_SPEAK: &str = "pilot_speak";
const HOST_SESSION_SPEAK_STOP: &str = "pilot_speak_stop";

/// How long the voice test waits for its one phrase once listening has started.
const VOICE_TEST_LIMIT: Duration = Duration::from_secs(15);
const VOICE_TEST_NO_SPEECH: &str = "No speech was heard in 15 seconds. Nothing was sent.";
const VOICE_TEST_MIC_DENIED: &str =
    "Microphone access is off for Mesa. Allow it, then test the voice again.";
const VOICE_TEST_MIC_FAILED: &str = "The microphone could not start. Nothing was sent.";
const VOICE_TEST_LOCKED: &str = "The phone locked, so the voice test stopped. Nothing was sent.";
/// Bounded waits before the phone's answers arrive. A late or silent recorder
/// fails the test instead of leaving the microphone open.
const VOICE_TEST_PREPARE_LIMIT: Duration = Duration::from_secs(20);
const VOICE_TEST_START_LIMIT: Duration = Duration::from_secs(5);
/// A started recorder that sends no valid chunk for this long has a gap.
const VOICE_TEST_GAP_LIMIT: Duration = Duration::from_secs(3);
const VOICE_TEST_PREPARE_TIMEOUT: &str =
    "The microphone did not get ready in time. Nothing was sent.";
const VOICE_TEST_START_TIMEOUT: &str = "The microphone did not start in time. Nothing was sent.";
const VOICE_TEST_GAP: &str = "The microphone stopped sending sound. Nothing was sent.";

/// One microphone-only check. It holds the microphone and nothing else: no
/// planner, screen read, network or input. It ends after one phrase or the
/// time limit, or when the person presses Stop.
struct VoiceTest {
    id: String,
    /// When the test asked for the microphone. The preparation wait runs from here.
    prepared_since: Instant,
    /// The phone said the microphone is ready. A second Ready is ignored.
    ready_seen: bool,
    ready_at: Option<Instant>,
    /// The phone said the recorder started. A second Started is ignored.
    started_seen: bool,
    /// Set when the recorder reports it started; the time limit runs from here.
    listening_since: Option<Instant>,
    /// The last chunk that passed the bounds check. A gap after it fails the test.
    last_chunk: Option<Instant>,
    /// The one phrase has been sent for transcription. Later audio is ignored.
    closed: bool,
    detector: UtteranceDetector,
    pcm_seen: bool,
    nonzero_seen: bool,
    /// When the capture last heard speech loudness, or when it started.
    quiet_since: Instant,
    /// Android confirmed it silences the microphone for this test.
    silenced: bool,
    /// A failure reported by the microphone. The timer ends the test with it.
    failure: Option<String>,
    level: u8,
    inflight: Option<tokio::task::AbortHandle>,
}

impl VoiceTest {
    fn new(id: String) -> Self {
        Self {
            id,
            prepared_since: Instant::now(),
            ready_seen: false,
            ready_at: None,
            started_seen: false,
            listening_since: None,
            last_chunk: None,
            closed: false,
            detector: UtteranceDetector::new(),
            pcm_seen: false,
            nonzero_seen: false,
            quiet_since: Instant::now(),
            silenced: false,
            failure: None,
            level: 0,
            inflight: None,
        }
    }
}

impl Drop for VoiceTest {
    fn drop(&mut self) {
        // Ending the test stops its transcription too, which kills the engine.
        if let Some(handle) = self.inflight.take() {
            handle.abort();
        }
    }
}

/// Session state on the actor. `view` is the last state to show in Settings.
#[derive(Default)]
pub(super) struct PilotSessionState {
    run: Option<SessionRun>,
    view: PilotSessionView,
    generation: u64,
    press: PressGate,
    /// The last transcript taken for this run, shown as the Heard line.
    heard: String,
    /// The coarse microphone level for Settings. Never sent to the pill.
    level: u8,
    /// The one plain line about what the microphone hears or cannot hear.
    capture: String,
    /// Android reported that it silences Mesa's microphone (confirmed only).
    silenced: bool,
    /// The standing capture line last computed, so only a change replaces a
    /// transient line (a fault for the speech just heard).
    last_standing: String,
    /// The microphone-only voice test while it runs. Nothing else uses it.
    voice_test: Option<VoiceTest>,
    /// What Settings shows for the voice test. Cleared by a live session.
    voice_view: PilotVoiceTestView,
    /// The run whose verified outcome is being spoken. Its audio is not heard.
    speaking: Option<String>,
    /// The last outcome spoken, keyed by run and task, so a repeated view never speaks twice.
    spoken: Option<String>,
    /// How many tasks have entered Finished in this actor. Keys each speech to its task.
    finished_seq: u64,
    /// Settings: speak verified results aloud. Off by default; persisted.
    pub(super) speak_results: bool,
}

/// The line shown while Android has confirmed that it silences the microphone.
const SILENCED_TEXT: &str = "Android has silenced Mesa’s microphone, so nothing you say is heard. \
    Close the app that is using the microphone, then Stop and start again.";

/// The most of a transcript the Heard line shows.
const HEARD_CHARS: usize = 200;

/// A transcript as one plain line: control characters removed, then capped.
fn heard_line(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .take(HEARD_CHARS)
        .collect()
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
pub(super) struct BoundRoute {
    /// The local model claim for the run's life (local route only).
    pub(super) hold: Option<LocalHold>,
    pub(super) route: PlannerRoute,
    pub(super) label: String,
    /// Non-secret detail for the consent question. Empty on this phone.
    pub(super) disclosure: String,
    pub(super) planner: Arc<dyn SessionPlanner>,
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

/// Whether a phase takes a spoken task or correction. A correction can arrive
/// in any live phase, including mid-outline and while suspended, because speech
/// always starts an interruption. Before the microphone is started, and when
/// the session is not live, nothing is kept.
fn phase_hears(phase: PilotSessionPhase) -> bool {
    matches!(
        phase,
        PilotSessionPhase::Listening
            | PilotSessionPhase::Transcribing
            | PilotSessionPhase::Planning
            | PilotSessionPhase::Review
            | PilotSessionPhase::Running
            | PilotSessionPhase::Paused
            | PilotSessionPhase::NeedsApproval
            | PilotSessionPhase::Finished
            | PilotSessionPhase::Blocked
            | PilotSessionPhase::Verifying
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
        "check" => SessionCommand::Check,
        "retry" => SessionCommand::Retry,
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

/// Parse the pill's `left,top,right,bottom` report. Anything else is ignored.
fn parse_rect(text: &str) -> Option<Rect> {
    let values: Vec<i32> = text
        .split(',')
        .map(|part| part.trim().parse().ok())
        .collect::<Option<Vec<i32>>>()?;
    match values[..] {
        [left, top, right, bottom] => Some((left, top, right, bottom)),
        _ => None,
    }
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
                effort,
            } => {
                self.pilot_session_start(&task, &provider_id, &model_id, &effort, false)
                    .await
            }
            ClientBody::PilotSessionStartHandsFree {
                provider_id,
                model_id,
                effort,
            } => {
                self.pilot_session_start("", &provider_id, &model_id, &effort, true)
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
            ClientBody::PilotVoiceTestStart => self.voice_test_start().await,
            ClientBody::SetPilotSpeakResults { enabled } => {
                self.set_pilot_speak_results(enabled).await;
            }
            ClientBody::PilotVoiceTestStop => self.voice_test_stop().await,
            _ => {}
        }
    }

    /// Publish the session state for Settings and the pill's last line, with
    /// the readiness rows checked now.
    pub(super) async fn emit_pilot_session(&mut self) {
        let shizuku = self.shared.pilot().status().state.connected();
        self.pilot_session.view.readiness =
            readiness_rows(shizuku, self.pilot.overlay, self.voice.speech.view());
        self.pilot_session.view.heard = self.pilot_session.heard.clone();
        self.pilot_session.view.level = self.pilot_session.level;
        self.pilot_session.view.capture = self.pilot_session.capture.clone();
        self.pilot_session.view.speak_results = self.pilot_session.speak_results;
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
        effort: &str,
        hands_free: bool,
    ) {
        if self.pilot_session.run.is_some() {
            self.pilot_session_note("A Live session is already running. Stop it first.")
                .await;
            return;
        }
        // One microphone: Hands-free never starts while chat voice, the Preview
        // voice or the voice test holds it.
        if hands_free && self.assistant_holds_mic() {
            self.pilot_session_note("The assistant is listening. Stop it first.")
                .await;
            return;
        }
        if hands_free && (self.voice.listening || self.voice.recording.is_some()) {
            self.pilot_session_note("Chat voice is listening. Stop it first.")
                .await;
            return;
        }
        if hands_free && self.pilot_live.voice_capture.is_some() {
            self.pilot_session_note("Preview voice is listening. Stop it first.")
                .await;
            return;
        }
        if self.pilot_session.voice_test.is_some() {
            self.pilot_session_note("The voice test is using the microphone. Stop it first.")
                .await;
            return;
        }
        // A live session starts with no test data from an earlier voice test.
        self.pilot_session.voice_view = PilotVoiceTestView::default();
        self.emit_voice_test().await;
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
        // The planner sends the chat's reasoning effort. Unknown values mean off.
        let effort = mesa_proto::ThinkingLevel::parse(effort).unwrap_or_default();
        let bound = match self.pilot_session_bind(provider_id, model_id, effort).await {
            Ok(bound) => bound,
            Err(message) => {
                self.pilot_session_note(&message).await;
                return;
            }
        };
        let hold = bound.hold;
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
        let pill: Arc<Mutex<Option<Rect>>> = Arc::new(Mutex::new(None));
        let (events_tx, mut events_rx) = unbounded_channel();
        let transport = self.shared.transport.clone();
        // The recorder's capture id is minted in Rust, at the moment the worker asks
        // for the recorder, and travels with the start request.
        let mic = Arc::clone(&self.mic);
        let host: LiveHostSink = Arc::new(move |kind: &str, payload: &str| {
            if kind == HOST_SESSION_MIC_START {
                let capture = mic.mint();
                let _ = transport.host_request(kind, &format!("{payload}\t{capture}"));
            } else {
                let _ = transport.host_request(kind, payload);
            }
        });
        let run_host = host.clone();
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
            pill: pill.clone(),
            hands_free,
            capture: capture.clone(),
        };
        // Held until this run's `PilotSessionEnded` (see `on_pilot_session_ended`).
        self.keepalive_begin();
        tokio::spawn(SessionWorker::new(setup).run());
        tokio::spawn(async move {
            while let Some(event) = events_rx.recv().await {
                match event {
                    SessionEvent::View(view) => reporter.view(*view),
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
            pcm_seen: false,
            nonzero_seen: false,
            was_open: false,
            quiet_since: Instant::now(),
            noted: None,
            inflight: Vec::new(),
        });
        self.pilot_session.run = Some(SessionRun {
            run_id: run_id.clone(),
            _hold: hold,
            token,
            capture,
            commands: commands_tx,
            draws: draws_tx,
            hearing,
            reason: None,
            host: run_host,
            pill,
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
        // A new run starts with no capture line, meter or silence state.
        self.pilot_session.capture.clear();
        self.pilot_session.level = 0;
        self.pilot_session.silenced = false;
        self.pilot_session.last_standing.clear();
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
    pub(super) async fn pilot_session_bind(
        &self,
        provider_id: &str,
        model_id: &str,
        effort: mesa_proto::ThinkingLevel,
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
            let planner = planner.with_effort(effort);
            let hold = self.shared.local_llm().hold(&file)?;
            return Ok(BoundRoute {
                hold: Some(hold),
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
        let planner = planner.with_effort(effort);
        Ok(BoundRoute {
            hold: None,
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
        // The pill reports where it is, as `left,top,right,bottom`. It is not a press,
        // and only the run it names takes it.
        if session_verb(verb) == "pill_rect" {
            let rect = parse_rect(press_id);
            if let (Some(run), Some(rect)) = (
                self.pilot_session
                    .run
                    .as_ref()
                    .filter(|run| run.run_id == run_id),
                rect,
            ) {
                if let Ok(mut slot) = run.pill.lock() {
                    *slot = Some(rect);
                }
            }
            return;
        }
        // The speech shim reports the end of one outcome, or its failure. Either
        // ends the speaking hold, so the next correction is heard again.
        if matches!(session_verb(verb), "speak_done" | "speak_failed") {
            if self.pilot_session.speaking.as_deref() == Some(run_id) {
                self.pilot_session.speaking = None;
                // Audio queued while Mesa spoke is echo. Advancing the generation
                // drops it, so it never reaches the next task.
                self.mic.advance();
            } else {
                self.assistant_speak_done(run_id);
            }
            return;
        }
        // The voice test's microphone answers go only to the test, never to a run.
        if self.voice_test_owns(run_id) {
            self.voice_test_answer(session_verb(verb));
            return;
        }
        // The assistant's microphone answers go only to its live invocation.
        if self.assistant_live_is(run_id) {
            self.assistant_mic_answer(session_verb(verb));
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
        // A manual finish closes the speech in progress, with the same checks.
        // It is accepted only while speech is in progress: nothing else is granted.
        if session_verb(verb) == "finish" {
            self.finish_speech(run_id);
            return;
        }
        // Android's silencing report, sent only after its recording callback
        // confirmed it. Unknown is never reported, so nothing is said for it.
        match session_verb(verb) {
            "mic_silenced" => return self.on_mic_silence(run_id, true),
            "mic_unsilenced" => return self.on_mic_silence(run_id, false),
            _ => {}
        }
        let Some(command) = session_command(session_verb(verb)) else {
            log::debug!("ignoring an unknown pilot session press");
            return;
        };
        // Pause and Stop end any speech for this run, whatever the press gate says.
        if matches!(command, SessionCommand::Pause | SessionCommand::Stop) {
            self.stop_speaking(run_id);
        }
        let Some(run) = self.pilot_session.run.as_mut() else {
            log::debug!("ignoring a pilot session press with no run");
            return;
        };
        if run.run_id != run_id {
            log::debug!("ignoring a stale pilot session press");
            return;
        }
        // Speech in progress grants nothing: only Stop, Pause and the failure or
        // lock presses get through. Everything else waits for the end of speech
        // and a fresh view, so a press cannot race the speaker.
        if run.hearing.as_ref().is_some_and(|hearing| hearing.speaking)
            && !allowed_during_speech(command)
        {
            log::debug!("ignoring a press during speech");
            return;
        }
        // Pause only removes input, so it is never stale: it reaches the run
        // even when speech has closed the view's buttons.
        let urgent = matches!(
            command,
            SessionCommand::Stop
                | SessionCommand::Pause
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
        // An explicit Pause forgets the detector, speech and in-flight transcripts
        // now, so no pending audio or result survives into a resumed task.
        if let (SessionCommand::Pause, Some(hearing)) = (command, run.hearing.as_mut()) {
            hearing.reset_for_pause();
        }
        // Try again starts the listen afresh, so the quiet hint is judged anew.
        if let (SessionCommand::Retry, Some(hearing)) = (command, run.hearing.as_mut()) {
            hearing.restart_listen();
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
            self.mic.advance();
        }
        if matches!(command, SessionCommand::Resume | SessionCommand::Retry) {
            // Audio from before the resume must not reach the resumed task.
            self.mic.advance();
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
        // Each entry into Finished is one task's end, even when its text repeats
        // an earlier task's. A repeated view of the same finish does not count.
        if view.phase == PilotSessionPhase::Finished
            && self.pilot_session.view.phase != PilotSessionPhase::Finished
        {
            self.pilot_session.finished_seq += 1;
        }
        self.pilot_session.view = view;
        self.maybe_speak(&run_id);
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
        self.stop_speaking(&run_id);
        self.pilot_session.run = None;
        self.pilot_session.press = PressGate::default();
        self.pilot_session.heard.clear();
        self.pilot_session.level = 0;
        self.pilot_session.capture.clear();
        self.pilot_session.silenced = false;
        self.pilot_session.last_standing.clear();
        self.mic.advance();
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
    /// end of speech lets the transcript be taken. Only the chunk's run hears it,
    /// and only while its capture generation is still current.
    pub(super) fn on_pilot_audio(&mut self, chunk: MicChunk) {
        // Audio queued before a pause, stop, resume or lost chunk is stale, and so is
        // audio from any recorder but the one capture Rust minted.
        if chunk.generation != self.mic.generation() || chunk.capture != self.mic.capture() {
            return;
        }
        if self.assistant_owns(&chunk.run_id) {
            self.on_assistant_audio(&chunk.pcm);
            return;
        }
        if self.voice_test_owns(&chunk.run_id) {
            self.on_voice_test_audio(&chunk.pcm);
            return;
        }
        // Speech out loud is never heard back as a task or a correction.
        if self.pilot_session.speaking.as_deref() == Some(chunk.run_id.as_str()) {
            return;
        }
        let run_id = chunk.run_id.clone();
        let Some(samples) = pcm_samples(&chunk.pcm) else {
            return;
        };
        let events = {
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
            hearing.pcm_seen = true;
            if samples.iter().any(|sample| *sample != 0) {
                hearing.nonzero_seen = true;
            }
            if hearing.detector.speaking() || hearing.detector.last_frame_loud() {
                hearing.quiet_since = Instant::now();
            }
            events
        };
        self.route_events(&run_id, chunk.generation, events);
    }

    /// Apply the detector's events for one run: suspend input at onset, tell the
    /// worker how each utterance ended, and start transcription for each whole
    /// utterance. The microphone path and a manual finish both use this.
    fn route_events(&mut self, run_id: &str, generation: u64, events: Vec<SpeechEvent>) {
        let mut utterances = Vec::new();
        let mut speech_started = false;
        let mut dropped = false;
        {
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
            for event in events {
                match event {
                    SpeechEvent::Onset => {
                        hearing.speaking = true;
                        hearing.quiet_since = Instant::now();
                        hearing.noted = None;
                        speech_started = true;
                        // Every press from the view on screen is stale from here on:
                        // Run, Approve and the rest wait for the worker's next view.
                        // Stop, Pause and the failure presses stay live.
                        self.pilot_session.press.open_for("");
                        let _ = run.commands.send(SessionCommand::SpeechOnset);
                    }
                    SpeechEvent::Discarded => {
                        // A burst too short to be speech: nothing will be transcribed.
                        hearing.speaking = false;
                        let _ = run.commands.send(SessionCommand::Unheard);
                    }
                    SpeechEvent::Utterance {
                        id,
                        samples,
                        capped,
                    } => {
                        hearing.speaking = false;
                        hearing.latest = id;
                        if capped {
                            // Overflow: the utterance was cut at the limit, so a partial
                            // transcript is never acted on. Input stays suspended.
                            dropped = true;
                            let _ = run.commands.send(SessionCommand::Unheard);
                        } else {
                            utterances.push((id, samples));
                            let _ = run.commands.send(SessionCommand::SpeechEnd);
                        }
                    }
                }
            }
        }
        if speech_started {
            self.set_capture(String::new());
        }
        if dropped {
            self.set_capture(fault_text(CaptureFault::Dropped).to_owned());
        }
        if utterances.is_empty() {
            return;
        }
        let backend = self.voice.speech.backend();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        for (id, speech) in utterances {
            let job = UtteranceJob {
                run_id: run_id.to_owned(),
                id,
                generation,
                speech,
            };
            let handle = tokio::spawn(transcribe_utterance(
                self.aux_tx.clone(),
                backend.clone(),
                launcher.clone(),
                data_dir.clone(),
                job,
            ));
            if let Some(hearing) = self
                .pilot_session
                .run
                .as_mut()
                .and_then(|run| run.hearing.as_mut())
            {
                hearing.inflight.retain(|done| !done.is_finished());
                hearing.inflight.push(handle.abort_handle());
            }
        }
    }

    /// A manual finish: close the speech in progress now. It does nothing when no
    /// speech is in progress, and it never bypasses the length or cap checks.
    fn finish_speech(&mut self, run_id: &str) {
        let generation = self.mic.generation();
        let events = {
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
            if !hearing.speaking {
                return;
            }
            hearing.detector.finish_now()
        };
        self.route_events(run_id, generation, events);
    }

    /// The daemon lost a microphone chunk because its queue was full. Speech cut by
    /// the gap is never transcribed: the detector is forgotten and input suspends.
    pub(super) fn on_pilot_dropped(&mut self, run_id: &str) {
        self.mic.clear_overflow();
        if self.assistant_owns(run_id) {
            self.on_assistant_dropped();
            return;
        }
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
        hearing.detector = UtteranceDetector::new();
        hearing.speaking = false;
        let _ = run.commands.send(SessionCommand::Unheard);
        self.set_capture(fault_text(CaptureFault::Dropped).to_owned());
    }

    /// The transcript of one utterance. Only the newest utterance of the
    /// current run is kept, and only in a phase that takes speech. Every result
    /// ends in exactly one of Heard or Unheard, and an unusable one says why.
    pub(super) async fn on_pilot_utterance(
        &mut self,
        run_id: String,
        id: u64,
        generation: u64,
        result: Result<String, String>,
    ) {
        // A transcript from before a pause, stop or resume must never reach the
        // task. The worker has already left the phase that waited for it.
        if generation != self.mic.generation() {
            log::debug!("dropping a transcript from a closed microphone capture");
            return;
        }
        let phase = self.pilot_session.view.phase;
        let fault = utterance_fault(false, &result);
        let mut heard_now = false;
        match self.pilot_session.run.as_mut() {
            Some(run) if run.run_id == run_id => {
                let Some(hearing) = run.hearing.as_mut() else {
                    return;
                };
                if hearing.latest != id {
                    return;
                }
                match result {
                    // A failed engine ends in Unheard, with its plain sentence.
                    Err(_) => {
                        let _ = run.commands.send(SessionCommand::Unheard);
                    }
                    Ok(text) => {
                        let text = text.trim().to_owned();
                        if is_spoken_stop(&text) {
                            // Stop is handled here, before any planner request.
                            run.token.cancel();
                            let _ = run.commands.send(SessionCommand::Stop);
                        } else if text.is_empty() || !phase_hears(phase) {
                            let _ = run.commands.send(SessionCommand::Unheard);
                        } else {
                            self.pilot_session.heard = heard_line(&text);
                            heard_now = true;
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
        if let Some(fault) = fault {
            self.set_capture(fault_text(fault).to_owned());
        }
        if heard_now || fault.is_some() {
            self.post_pill_note();
            self.emit_pilot_session().await;
        }
    }

    /// Replace the capture line and send it to the pill, only when it changes.
    fn set_capture(&mut self, text: String) {
        if self.pilot_session.capture == text {
            return;
        }
        self.pilot_session.capture = text;
        self.post_pill_note();
    }

    /// Send the capture line and the Heard line to the pill. These are text
    /// only: the pill updates its detail lines and never its buttons, so no
    /// press id changes and the idle timer is not reset.
    fn post_pill_note(&self) {
        let Some(run) = self.pilot_session.run.as_ref() else {
            return;
        };
        let mut payload = String::new();
        payload.push_str(&run.run_id);
        payload.push_str("\ncapture\t");
        payload.push_str(&heard_line(&self.pilot_session.capture));
        if !self.pilot_session.heard.is_empty() {
            payload.push_str("\nheard\t");
            payload.push_str(&self.pilot_session.heard);
        }
        (run.host)(HOST_SESSION_NOTE, &payload);
    }

    /// Android has confirmed (or stopped) silencing the microphone for this run.
    fn on_mic_silence(&mut self, run_id: &str, silenced: bool) {
        if self
            .pilot_session
            .run
            .as_ref()
            .is_none_or(|run| run.run_id != run_id)
        {
            return;
        }
        self.pilot_session.silenced = silenced;
        self.refresh_capture();
    }

    /// Which Pilot feature holds the microphone, if any. The assistant asks
    /// this before it takes the microphone itself.
    pub(super) fn pilot_mic_holder(&self) -> Option<&'static str> {
        if self.pilot_session.run.is_some() {
            Some("A Pilot session")
        } else if self.pilot_session.voice_test.is_some() {
            Some("The voice test")
        } else {
            None
        }
    }

    /// Whether a Hands-free run holds the microphone, from its permission wait on.
    pub(super) fn pilot_hands_free_listening(&self) -> bool {
        self.pilot_session.voice_test.is_some()
            || self
                .pilot_session
                .run
                .as_ref()
                .is_some_and(|run| run.hearing.is_some())
    }

    /// Whether the actor's timer has anything to check. Only a live run does.
    pub(super) fn pilot_tick_armed(&self) -> bool {
        self.pilot_session.run.is_some()
            || self.pilot_session.voice_test.is_some()
            || self.assistant_capturing()
    }

    /// The timer for the microphone: standing faults (no sound in 2 seconds, or
    /// quiet for 5), the coarse meter and the Heard line. Throttled by its
    /// interval, and it sends Settings only the changes.
    pub(super) async fn on_pilot_tick(&mut self) {
        if self.pilot_session.voice_test.is_some() {
            self.voice_test_tick().await;
        }
        if self.assistant_capturing() {
            self.assistant_tick();
        }
        if self.pilot_session.run.is_none() {
            return;
        }
        self.refresh_capture();
        let state = &self.pilot_session;
        let changed = state.view.capture != state.capture
            || state.view.level != state.level
            || state.view.heard != state.heard;
        if changed {
            self.emit_pilot_session().await;
        }
    }

    /// Recompute the standing capture line. It changes only when the standing
    /// state does, so a transient line for the speech just heard stays in place.
    fn refresh_capture(&mut self) {
        let mut fault = None;
        let mut level = 0;
        if let Some(run) = self.pilot_session.run.as_mut() {
            if let Some(hearing) = run.hearing.as_mut() {
                let open = run.capture.load(Ordering::Acquire);
                if open && !hearing.was_open {
                    // The recorder opened now, so the quiet clock starts now.
                    hearing.quiet_since = Instant::now();
                }
                hearing.was_open = open;
                if open {
                    let quiet_ms = u64::try_from(hearing.quiet_since.elapsed().as_millis())
                        .unwrap_or(u64::MAX);
                    hearing.noted = capture_fault(CaptureFacts {
                        pcm_seen: hearing.pcm_seen,
                        nonzero_seen: hearing.nonzero_seen,
                        quiet_ms,
                    });
                    level = hearing.detector.level();
                } else {
                    hearing.noted = None;
                }
                fault = hearing.noted;
            }
        }
        self.pilot_session.level = level;
        let standing = if self.pilot_session.silenced {
            SILENCED_TEXT.to_owned()
        } else {
            fault.map(fault_text).unwrap_or_default().to_owned()
        };
        if standing != self.pilot_session.last_standing {
            self.pilot_session.last_standing = standing.clone();
            self.set_capture(standing);
        }
    }

    /// Stop the session on teardown or Pill Off. The worker ends and reports.
    pub(super) fn cancel_pilot_session(&self) {
        if let Some(run) = self.pilot_session.run.as_ref() {
            run.capture.store(false, Ordering::Release);
            run.token.cancel();
        }
        // Teardown releases the voice test's recorder too. A test left without its
        // recorder then fails on the gap check, so nothing keeps listening.
        if let Some(test) = self.pilot_session.voice_test.as_ref() {
            let _ = self
                .shared
                .transport
                .host_request(HOST_SESSION_MIC_STOP, &test.id);
        }
    }
}

/// The phrase the voice test asks for. It is compared with the transcript only.
const VOICE_TEST_PHRASE: &str = "Scroll down once";

/// What Settings shows for the test at this moment. Pure, so it is tested alone.
fn voice_view_for(test: &VoiceTest) -> PilotVoiceTestView {
    let (stage, message, note) = if test.closed {
        (
            VOICE_CHECKING,
            "Checking what Mesa heard. Nothing is sent to any service.".to_owned(),
            String::new(),
        )
    } else if test.listening_since.is_some() {
        let note = if test.silenced {
            SILENCED_TEXT.to_owned()
        } else {
            let facts = CaptureFacts {
                pcm_seen: test.pcm_seen,
                nonzero_seen: test.nonzero_seen,
                quiet_ms: u64::try_from(test.quiet_since.elapsed().as_millis()).unwrap_or(u64::MAX),
            };
            capture_fault(facts)
                .map(|fault| fault_text(fault).to_owned())
                .unwrap_or_default()
        };
        (
            VOICE_LISTENING,
            format!("Say “{VOICE_TEST_PHRASE}”. Nothing is sent to any service."),
            note,
        )
    } else {
        (
            VOICE_PREPARING,
            "Asking for the microphone. Nothing is sent to any service.".to_owned(),
            String::new(),
        )
    };
    PilotVoiceTestView {
        run_id: test.id.clone(),
        stage: stage.to_owned(),
        message,
        note,
        transcript: String::new(),
        level: test.level,
    }
}

/// Transcribe the voice test's one phrase under the Hands-free time limit and
/// report it to the actor. The recording is removed on every path.
async fn transcribe_voice_test(
    tx: UnboundedSender<AuxEvent>,
    backend: Option<Backend>,
    launcher: Option<ShellLauncher>,
    data_dir: PathBuf,
    id: String,
    speech: Vec<i16>,
    capped: bool,
) {
    let result = match tokio::time::timeout(
        UTTERANCE_TRANSCRIBE_LIMIT,
        transcribe_job(backend, launcher, &data_dir, &speech),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err("The speech engine took too long".to_owned()),
    };
    let _ = tx.send(AuxEvent::VoiceTestUtterance { id, capped, result });
}

impl Session {
    /// Whether `run_id` names the voice test that holds the microphone now.
    fn voice_test_owns(&self, run_id: &str) -> bool {
        self.pilot_session
            .voice_test
            .as_ref()
            .is_some_and(|test| test.id == run_id)
    }

    /// Settings' Test voice only. It is refused while a session, chat voice,
    /// Preview voice or another test holds the microphone, or speech is not ready.
    async fn voice_test_start(&mut self) {
        if self.pilot_session.voice_test.is_some() {
            self.emit_voice_test().await;
            return;
        }
        let refusal = if self.pilot_session.run.is_some() {
            Some("A Pilot session is running. Stop it before you test the voice.")
        } else if self.assistant_holds_mic() {
            Some("The assistant is listening. Stop it first.")
        } else if self.voice.listening || self.voice.recording.is_some() {
            Some("Chat voice is listening. Stop it first.")
        } else if self.pilot_live.voice_capture.is_some() {
            Some("Preview voice is listening. Stop it first.")
        } else if self.voice.speech.backend().is_none() {
            Some("Speech is not ready. Set it up in Settings.")
        } else {
            None
        };
        if let Some(message) = refusal {
            self.pilot_session.voice_view = PilotVoiceTestView {
                stage: VOICE_FAILED.to_owned(),
                message: message.to_owned(),
                ..PilotVoiceTestView::default()
            };
            self.emit_voice_test().await;
            return;
        }
        let id = format!("voicetest-{}", new_stage_token());
        self.mic.advance();
        let test = VoiceTest::new(id.clone());
        self.pilot_session.voice_view = voice_view_for(&test);
        self.pilot_session.voice_test = Some(test);
        let _ = self
            .shared
            .transport
            .host_request(HOST_SESSION_MIC_PREPARE, &id);
        self.emit_voice_test().await;
    }

    /// Stop the test now. Its transcript is erased from Settings.
    async fn voice_test_stop(&mut self) {
        if self.pilot_session.voice_test.is_some() {
            self.finish_voice_test(
                VOICE_IDLE,
                "Stopped. Nothing was sent.".to_owned(),
                String::new(),
            )
            .await;
        } else {
            self.pilot_session.voice_view = PilotVoiceTestView::default();
            self.emit_voice_test().await;
        }
    }

    /// End the test: release the microphone, stop any transcription in flight
    /// and keep only the outcome for Settings.
    async fn finish_voice_test(&mut self, stage: &str, message: String, transcript: String) {
        let Some(test) = self.pilot_session.voice_test.take() else {
            return;
        };
        let _ = self
            .shared
            .transport
            .host_request(HOST_SESSION_MIC_STOP, &test.id);
        let run_id = test.id.clone();
        // Dropping the test aborts a transcription still running.
        drop(test);
        self.mic.advance();
        self.pilot_session.voice_view = PilotVoiceTestView {
            run_id,
            stage: stage.to_owned(),
            message,
            note: String::new(),
            transcript,
            level: 0,
        };
        self.emit_voice_test().await;
    }

    /// The microphone's answers for the test. A failure is kept for the timer,
    /// so the test always ends in one place.
    fn voice_test_answer(&mut self, verb: &str) {
        let Some(test) = self.pilot_session.voice_test.as_mut() else {
            return;
        };
        // A test that already has a failure or its phrase is only waiting for the
        // timer or the transcript, so no late phone answer changes it.
        let finished = test.failure.is_some() || test.closed;
        match verb {
            "mic_ready" => {
                // Ready is accepted once, and only before the recorder starts.
                if finished || test.ready_seen {
                    return;
                }
                test.ready_seen = true;
                test.ready_at = Some(Instant::now());
                // The capture id is minted here, before the recorder starts.
                let capture = self.mic.mint();
                let _ = self
                    .shared
                    .transport
                    .host_request(HOST_SESSION_MIC_START, &format!("{}\t{capture}", test.id));
            }
            "mic_started" => {
                // Started counts once, and only after Ready for this test.
                if finished || !test.ready_seen || test.started_seen {
                    return;
                }
                test.started_seen = true;
                test.listening_since.get_or_insert_with(Instant::now);
                test.quiet_since = Instant::now();
            }
            "mic_denied" => test.failure = Some(VOICE_TEST_MIC_DENIED.to_owned()),
            "mic_failed" => test.failure = Some(VOICE_TEST_MIC_FAILED.to_owned()),
            // Lock and screen off end the test at the timer, and the microphone with it.
            "locked" => test.failure = Some(VOICE_TEST_LOCKED.to_owned()),
            "mic_silenced" => test.silenced = true,
            "mic_unsilenced" => test.silenced = false,
            _ => {}
        }
    }

    /// One chunk for the test. Only the first phrase is kept, and it is sent
    /// for transcription once; later audio is ignored.
    fn on_voice_test_audio(&mut self, pcm: &[u8]) {
        let Some(samples) = pcm_samples(pcm) else {
            return;
        };
        let backend = self.voice.speech.backend();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        let aux = self.aux_tx.clone();
        let Some(test) = self.pilot_session.voice_test.as_mut() else {
            return;
        };
        if test.listening_since.is_none() || test.closed {
            return;
        }
        let Ok(events) = test.detector.push(&samples) else {
            return;
        };
        test.pcm_seen = true;
        test.last_chunk = Some(Instant::now());
        if samples.iter().any(|sample| *sample != 0) {
            test.nonzero_seen = true;
        }
        if test.detector.speaking() || test.detector.last_frame_loud() {
            test.quiet_since = Instant::now();
        }
        test.level = test.detector.level();
        for event in events {
            let SpeechEvent::Utterance {
                samples: speech,
                capped,
                ..
            } = event
            else {
                continue;
            };
            test.closed = true;
            // The phrase is complete. The recorder is released now, before the
            // transcript is awaited; only the transcript remains to be heard.
            let _ = self
                .shared
                .transport
                .host_request(HOST_SESSION_MIC_RELEASE, &test.id);
            let job = tokio::spawn(transcribe_voice_test(
                aux.clone(),
                backend.clone(),
                launcher.clone(),
                data_dir.clone(),
                test.id.clone(),
                speech,
                capped,
            ));
            test.inflight = Some(job.abort_handle());
            break;
        }
    }

    /// The transcript of the test's phrase. Only the test still running takes it.
    pub(super) async fn on_voice_test_utterance(
        &mut self,
        id: String,
        capped: bool,
        result: Result<String, String>,
    ) {
        if !self.voice_test_owns(&id) {
            return;
        }
        match utterance_fault(capped, &result) {
            Some(fault) => {
                self.finish_voice_test(VOICE_FAILED, fault_text(fault).to_owned(), String::new())
                    .await;
            }
            None => {
                let text = result.unwrap_or_default();
                let message = if is_test_phrase(&text) {
                    "Heard the phrase. The microphone works. Nothing was sent."
                } else {
                    "Heard speech, but not the phrase. The microphone works. Nothing was sent."
                };
                self.finish_voice_test(VOICE_HEARD, message.to_owned(), heard_line(text.trim()))
                    .await;
            }
        }
    }

    /// The test's timer: a reported failure, the time limit, and the view.
    async fn voice_test_tick(&mut self) {
        let failure = self
            .pilot_session
            .voice_test
            .as_mut()
            .and_then(|test| test.failure.take());
        if let Some(message) = failure {
            self.finish_voice_test(VOICE_FAILED, message, String::new())
                .await;
            return;
        }
        // Bounded waits: the phone must report ready and started in time, and a
        // started recorder must keep sending valid chunks.
        let stalled = self.pilot_session.voice_test.as_ref().and_then(|test| {
            if test.failure.is_some() || test.closed {
                return None;
            }
            if !test.ready_seen && test.prepared_since.elapsed() > VOICE_TEST_PREPARE_LIMIT {
                return Some(VOICE_TEST_PREPARE_TIMEOUT);
            }
            if !test.started_seen
                && test
                    .ready_at
                    .is_some_and(|at| at.elapsed() > VOICE_TEST_START_LIMIT)
            {
                return Some(VOICE_TEST_START_TIMEOUT);
            }
            let last = test.last_chunk.or(test.listening_since)?;
            (test.started_seen && last.elapsed() > VOICE_TEST_GAP_LIMIT).then_some(VOICE_TEST_GAP)
        });
        if let Some(message) = stalled {
            self.finish_voice_test(VOICE_FAILED, message.to_owned(), String::new())
                .await;
            return;
        }
        let timed_out = self.pilot_session.voice_test.as_ref().is_some_and(|test| {
            !test.closed
                && test
                    .listening_since
                    .is_some_and(|since| since.elapsed() > VOICE_TEST_LIMIT)
        });
        if timed_out {
            self.finish_voice_test(VOICE_FAILED, VOICE_TEST_NO_SPEECH.to_owned(), String::new())
                .await;
            return;
        }
        let Some(test) = self.pilot_session.voice_test.as_ref() else {
            return;
        };
        let view = voice_view_for(test);
        if view != self.pilot_session.voice_view {
            self.pilot_session.voice_view = view;
            self.emit_voice_test().await;
        }
    }

    /// Speak one verified outcome once, when Speak results is on. The shim picks
    /// an installed offline voice and reports back; the run's audio is not heard
    /// until it does. Only a verified finish is ever passed here.
    fn maybe_speak(&mut self, run_id: &str) {
        let outcome = self.pilot_session.view.speak_outcome.clone();
        if self.pilot_session.view.phase != PilotSessionPhase::Finished
            || outcome.is_empty()
            || !self.pilot_session.speak_results
        {
            return;
        }
        // Keyed by run, task and outcome: each task's verified finish speaks once.
        let key = format!("{run_id}\n{}\n{outcome}", self.pilot_session.finished_seq);
        if self.pilot_session.spoken.as_deref() == Some(key.as_str()) {
            return;
        }
        self.pilot_session.spoken = Some(key.clone());
        self.pilot_session.speaking = Some(run_id.to_owned());
        let _ = self.shared.transport.host_request(HOST_SESSION_SPEAK, &key);
    }

    /// End speech for `run_id` now (Pause, Stop, the end of the run, or Speak
    /// results turned off). Only the run that is speaking is affected.
    fn stop_speaking(&mut self, run_id: &str) {
        if self.pilot_session.speaking.as_deref() == Some(run_id) {
            self.pilot_session.speaking = None;
            let _ = self
                .shared
                .transport
                .host_request(HOST_SESSION_SPEAK_STOP, run_id);
        }
    }

    /// Settings: Speak results on or off. Persisted; off by default.
    async fn set_pilot_speak_results(&mut self, enabled: bool) {
        self.pilot_session.speak_results = enabled;
        if let Some(run_id) = self.pilot_session.speaking.clone().filter(|_| !enabled) {
            self.stop_speaking(&run_id);
        }
        self.conv(ConvCmd::SetMeta {
            key: "pilot_speak_results".to_owned(),
            value: Some(if enabled { "1" } else { "0" }.to_owned()),
        });
        self.emit_pilot_session().await;
    }

    /// Load the persisted Speak results setting once on cold start.
    pub(super) async fn load_pilot_speak_results(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: "pilot_speak_results".to_owned(),
            reply,
        });
        if let Ok(Ok(Some(value))) = receiver.await {
            self.pilot_session.speak_results = matches!(value.trim(), "1" | "true");
        }
    }

    async fn emit_voice_test(&mut self) {
        let view = self.pilot_session.voice_view.clone();
        self.emit(DaemonBody::PilotVoiceTest(view)).await;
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
            ("check", SessionCommand::Check),
            ("retry", SessionCommand::Retry),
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
pub(super) fn pcm_samples(pcm: &[u8]) -> Option<Vec<i16>> {
    if pcm.len() > MAX_AUDIO_BYTES || !pcm.len().is_multiple_of(2) {
        return None;
    }
    Some(
        pcm.chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect(),
    )
}

/// Most time one Hands-free utterance may take to transcribe. An utterance is
/// at most 10 seconds long, so a longer wait is a stall. The wait is dropped
/// and its guest process is killed with it.
pub(super) const UTTERANCE_TRANSCRIBE_LIMIT: Duration = Duration::from_secs(45);

/// Transcribe one utterance: write it to a private WAV that only this job
/// names, run the shared transcriber and report the text for its run. The host
/// file is removed on every path, and a stalled engine is a failure, not a wait.
async fn transcribe_utterance(
    tx: UnboundedSender<AuxEvent>,
    backend: Option<Backend>,
    launcher: Option<ShellLauncher>,
    data_dir: PathBuf,
    job: UtteranceJob,
) {
    let result = match tokio::time::timeout(
        UTTERANCE_TRANSCRIBE_LIMIT,
        transcribe_job(backend, launcher, &data_dir, &job.speech),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err("The speech engine took too long".to_owned()),
    };
    let _ = tx.send(AuxEvent::PilotUtterance {
        run_id: job.run_id,
        id: job.id,
        generation: job.generation,
        result,
    });
}

/// The transcription of one utterance, without its time bound.
pub(super) async fn transcribe_job(
    backend: Option<Backend>,
    launcher: Option<ShellLauncher>,
    data_dir: &Path,
    speech: &[i16],
) -> Result<String, String> {
    let voice_dir = data_dir.join("voice");
    match backend {
        None => Err("Speech is not ready. Set it up in Settings.".to_owned()),
        Some(backend) => match write_private_wav(&voice_dir, speech) {
            Err(_) => Err("Could not save the recording".to_owned()),
            Ok(host_wav) => {
                // Removed when this scope ends, even if the job is aborted mid-run.
                let _cleanup = RemoveOnDrop(host_wav.clone());
                transcribe_with(&backend, launcher.as_ref(), data_dir, &host_wav).await
            }
        },
    }
}

/// Removes a private recording when it is dropped, so an aborted transcription
/// leaves no audio behind. A file that is already gone is not an error.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Write one utterance to a new file that no other recording can share. The
/// file is created exclusively and, on Unix, readable only by this user. A
/// partial write is removed before the error is returned.
fn write_private_wav(voice_dir: &Path, speech: &[i16]) -> std::io::Result<PathBuf> {
    use std::io::Write;

    std::fs::create_dir_all(voice_dir)?;
    let path = voice_dir.join(unique_wav_name());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    if let Err(err) = file.write_all(&encode_wav_16k_mono(speech)) {
        let _ = std::fs::remove_file(&path);
        return Err(err);
    }
    Ok(path)
}

/// A file name unique to this process and call. It carries no run id or
/// caller text, so nothing from the session can reach the path.
fn unique_wav_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let count = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("pilot-{}-{nanos:x}-{count}.wav", std::process::id())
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
        // A correction can arrive mid-outline and while suspended.
        assert!(phase_hears(PilotSessionPhase::Running));
        assert!(phase_hears(PilotSessionPhase::Paused));
        assert!(phase_hears(PilotSessionPhase::Transcribing));
        // Before the microphone starts, nothing can be heard.
        assert!(!phase_hears(PilotSessionPhase::Preparing));
        assert!(!phase_hears(PilotSessionPhase::WaitingForApp));
        assert!(!phase_hears(PilotSessionPhase::Ended));
    }

    #[test]
    fn speech_grants_no_press_except_stop_pause_and_the_failure_presses() {
        for allowed in [
            SessionCommand::Stop,
            SessionCommand::Pause,
            SessionCommand::PillFailed,
            SessionCommand::Locked,
            SessionCommand::MicFailed,
        ] {
            let live = allowed_during_speech(allowed);
            assert!(live, "{allowed:?} stays live");
        }
        for refused in [
            SessionCommand::Run,
            SessionCommand::Approve,
            SessionCommand::Share,
            SessionCommand::Use,
            SessionCommand::Resume,
            SessionCommand::Retry,
            SessionCommand::Again,
            SessionCommand::Replan,
        ] {
            let live = allowed_during_speech(refused);
            assert!(!live, "{refused:?} waits");
        }
    }

    #[test]
    fn an_explicit_pause_forgets_speech_and_any_transcript_in_flight() {
        let mut hearing = Hearing {
            detector: UtteranceDetector::new(),
            spoken: Arc::new(Mutex::new(None)),
            latest: 7,
            speaking: true,
            pcm_seen: true,
            nonzero_seen: true,
            was_open: true,
            quiet_since: Instant::now(),
            noted: None,
            inflight: Vec::new(),
        };
        hearing.reset_for_pause();
        assert!(!hearing.speaking, "speech cleared");
        assert_eq!(hearing.latest, 0, "stale");
        assert!(
            hearing.inflight.is_empty(),
            "no transcription survives a pause"
        );
    }

    #[test]
    fn a_microphone_chunk_is_whole_bounded_little_endian_samples() {
        assert_eq!(pcm_samples(&[1_u8, 0, 255, 255]), Some(vec![1, -1]));
        assert_eq!(pcm_samples(&[1_u8]), None, "an odd byte is not a sample");
        let oversized = [0_u8; MAX_AUDIO_BYTES + 2];
        assert_eq!(pcm_samples(&oversized), None, "a larger chunk is refused");
    }
}

#[cfg(test)]
mod microphone_tests {
    use super::*;

    #[test]
    fn a_pause_or_stop_makes_queued_audio_stale() {
        let mic = MicLink::default();
        let captured = mic.generation();
        // A pause advances the generation, so chunks stamped before it are stale.
        mic.advance();
        assert_ne!(captured, mic.generation());
        assert!(mic.generation() > captured);
    }

    #[test]
    fn a_minted_capture_is_the_only_one_heard_and_a_close_ends_it() {
        let mic = MicLink::default();
        assert_eq!(mic.capture(), 0, "nothing is heard before a mint");
        let first = mic.mint();
        assert_eq!(mic.capture(), first);
        let second = mic.mint();
        assert_ne!(first, second);
        assert_eq!(mic.capture(), second, "a newer capture replaces the older");
        mic.advance();
        assert_eq!(
            mic.capture(),
            0,
            "a close hears nothing until the next mint"
        );
    }

    #[test]
    fn a_lost_chunk_keeps_the_capture_but_closes_the_gap() {
        let mic = MicLink::default();
        let capture = mic.mint();
        let before = mic.generation();
        assert!(mic.mark_overflow());
        assert_eq!(
            mic.capture(),
            capture,
            "the recorder is still the same capture"
        );
        assert_ne!(before, mic.generation(), "chunks around the gap are stale");
    }

    #[test]
    fn the_heard_line_is_plain_text_and_bounded() {
        let line = heard_line(&format!("open\u{7}\n{}", "x".repeat(400)));
        assert!(!line.contains('\u{7}') && !line.contains('\n'));
        assert_eq!(line.chars().count(), HEARD_CHARS);
    }

    #[test]
    fn a_lost_chunk_is_reported_once_until_the_actor_clears_it() {
        let mic = MicLink::default();
        let before = mic.generation();
        assert!(mic.mark_overflow(), "the first loss is reported");
        // Every loss moves the generation so the chunks around the gap go stale.
        assert_ne!(before, mic.generation());
        assert!(!mic.mark_overflow(), "the same gap is not reported again");
        mic.clear_overflow();
        assert!(mic.mark_overflow(), "a new gap after the clear is reported");
    }

    #[test]
    fn each_utterance_file_is_new_plain_and_inside_the_voice_folder() {
        let first = unique_wav_name();
        let second = unique_wav_name();
        assert_ne!(first, second);
        assert!(
            first.starts_with("pilot-") && first.ends_with(".wav"),
            "{first}"
        );
        assert!(!first.contains('/') && !first.contains(".."), "{first}");
        let dir = std::env::temp_dir().join(format!("mesa-wav-{}", std::process::id()));
        let path = write_private_wav(&dir, &[0_i16; 16]).expect("write");
        assert!(path.starts_with(&dir));
        // A second write never reuses or clobbers the first file.
        let other = write_private_wav(&dir, &[1_i16; 16]).expect("write");
        assert_ne!(path, other);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod voice_test_tests {
    use super::*;

    #[test]
    fn a_new_voice_test_says_it_is_asking_for_the_microphone() {
        let view = voice_view_for(&VoiceTest::new("voicetest-1".to_owned()));
        assert_eq!(view.stage, VOICE_PREPARING);
        assert_eq!(view.run_id, "voicetest-1");
        assert!(view.message.contains("Nothing is sent"));
        assert!(view.note.is_empty());
        assert!(view.transcript.is_empty(), "no transcript before a result");
    }

    #[test]
    fn once_listening_it_asks_for_the_phrase_and_shows_no_fault_yet() {
        let mut test = VoiceTest::new("voicetest-2".to_owned());
        test.listening_since = Some(Instant::now());
        let view = voice_view_for(&test);
        assert_eq!(view.stage, VOICE_LISTENING);
        assert!(view.message.contains("Scroll down once"));
        assert!(
            view.note.is_empty(),
            "no quiet hint in the first two seconds"
        );
    }

    #[test]
    fn android_silencing_is_shown_only_when_it_was_reported() {
        let mut test = VoiceTest::new("voicetest-3".to_owned());
        test.listening_since = Some(Instant::now());
        test.silenced = true;
        assert_eq!(voice_view_for(&test).note, SILENCED_TEXT);
    }

    #[test]
    fn a_closed_test_is_checking_and_never_listens_again() {
        let mut test = VoiceTest::new("voicetest-4".to_owned());
        test.listening_since = Some(Instant::now());
        test.closed = true;
        let view = voice_view_for(&test);
        assert_eq!(view.stage, VOICE_CHECKING);
        assert!(view.note.is_empty());
    }
}

#[cfg(test)]
mod voice_actor_tests {
    use std::sync::{mpsc as std_mpsc, Arc};

    use mesa_core::pilot_speech::{fault_text, CaptureFault};
    use mesa_proto::{PilotSessionPhase, VOICE_FAILED, VOICE_HEARD};
    use tokio::sync::mpsc;

    use super::*;
    use crate::pilot::PilotService;
    use crate::session::loop_tests::connected_shizuku;
    use crate::shared::Shared;
    use crate::transport::RecordingTransport;

    /// Never called: these tests make no device calls.
    struct NoRunner;

    impl crate::pilot::rish::RishRunner for NoRunner {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a tokio_util::sync::CancellationToken,
        ) -> crate::pilot::rish::RishFuture<'a> {
            Box::pin(async move { Err("no device in this test".to_owned()) })
        }
    }

    fn session() -> (Session, Arc<RecordingTransport>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            crate::pilot::rish::DEFAULT_APP_ID,
            Arc::new(NoRunner),
        ));
        pilot.set_status(connected_shizuku());
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::with_pilot(
            transport.clone(),
            dir.path().to_path_buf(),
            pilot,
        ));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        (Session::new(shared, writer_tx, outbound_tx), transport, dir)
    }

    fn requests_of(transport: &RecordingTransport, kind: &str) -> Vec<String> {
        transport
            .host_requests()
            .into_iter()
            .filter(|(sent, _)| sent == kind)
            .map(|(_, payload)| payload)
            .collect()
    }

    #[tokio::test]
    async fn a_repeated_ready_or_started_is_ignored_and_a_lock_fails_the_test() {
        let (mut session, transport, _dir) = session();
        session.pilot_session.voice_test = Some(VoiceTest::new("voicetest-once".to_owned()));
        // Started before Ready is refused, so the recorder is never assumed.
        session.voice_test_answer("mic_started");
        let started = session
            .pilot_session
            .voice_test
            .as_ref()
            .is_some_and(|test| test.started_seen);
        assert!(!started, "Started before Ready is refused");
        session.voice_test_answer("mic_ready");
        session.voice_test_answer("mic_ready");
        assert_eq!(
            requests_of(&transport, HOST_SESSION_MIC_START).len(),
            1,
            "one recorder is started per test"
        );
        session.voice_test_answer("mic_started");
        session.voice_test_answer("mic_started");
        let started = session
            .pilot_session
            .voice_test
            .as_ref()
            .is_some_and(|test| test.started_seen);
        assert!(started, "the first Started counts");
        // A lock is a failure the timer ends the test with, and it reaches the test
        // even though the test has its own press route.
        session.voice_test_answer("locked");
        let failure = session
            .pilot_session
            .voice_test
            .as_ref()
            .and_then(|test| test.failure.clone());
        assert_eq!(failure.as_deref(), Some(VOICE_TEST_LOCKED));
    }

    #[tokio::test]
    async fn the_voice_test_is_refused_without_speech_and_takes_no_microphone() {
        let (mut session, transport, _dir) = session();
        session.voice_test_start().await;
        assert!(session.pilot_session.voice_test.is_none());
        assert_eq!(session.pilot_session.voice_view.stage, VOICE_FAILED);
        assert!(session
            .pilot_session
            .voice_view
            .message
            .contains("Speech is not ready"));
        assert!(transport.host_requests().is_empty(), "no mic request");
    }

    #[tokio::test]
    async fn the_voice_test_is_refused_while_chat_voice_listens() {
        let (mut session, transport, _dir) = session();
        session.voice.listening = true;
        session.voice_test_start().await;
        assert!(session.pilot_session.voice_test.is_none());
        assert!(session
            .pilot_session
            .voice_view
            .message
            .contains("Chat voice is listening"));
        assert!(transport.host_requests().is_empty());
    }

    #[tokio::test]
    async fn only_the_tests_own_microphone_answers_reach_it_and_a_phrase_ends_it() {
        let (mut session, transport, _dir) = session();
        session.pilot_session.voice_test = Some(VoiceTest::new("voicetest-one".to_owned()));
        session.pilot_session_press("voicetest-other", "session_mic_started", "");
        let test = session.pilot_session.voice_test.as_ref().expect("the test");
        assert!(
            test.listening_since.is_none(),
            "another run's answer is ignored"
        );

        session.pilot_session_press("voicetest-one", "session_mic_ready", "");
        let starts = requests_of(&transport, HOST_SESSION_MIC_START);
        assert_eq!(starts.len(), 1);
        let (run, capture) = starts[0].split_once('\t').expect("run and capture id");
        assert_eq!(run, "voicetest-one");
        assert!(capture.parse::<u64>().is_ok_and(|id| id > 0));
        session.pilot_session_press("voicetest-one", "session_mic_started", "");
        let test = session.pilot_session.voice_test.as_ref().expect("the test");
        assert!(
            test.listening_since.is_some(),
            "listening after the recorder starts"
        );

        session
            .on_voice_test_utterance(
                "voicetest-one".to_owned(),
                false,
                Ok("Scroll down once".to_owned()),
            )
            .await;
        assert!(
            session.pilot_session.voice_test.is_none(),
            "one phrase ends it"
        );
        assert_eq!(session.pilot_session.voice_view.stage, VOICE_HEARD);
        assert_eq!(
            session.pilot_session.voice_view.transcript,
            "Scroll down once"
        );
        assert!(session
            .pilot_session
            .voice_view
            .message
            .contains("Heard the phrase"));
        assert_eq!(
            requests_of(&transport, HOST_SESSION_MIC_STOP),
            ["voicetest-one"],
            "the microphone is released"
        );

        session.voice_test_stop().await;
        assert!(
            session.pilot_session.voice_view.transcript.is_empty(),
            "Stop erases the transcript"
        );
    }

    #[tokio::test]
    async fn an_engine_failure_or_an_empty_phrase_gives_a_reason_and_no_transcript() {
        let (mut session, _transport, _dir) = session();
        session.pilot_session.voice_test = Some(VoiceTest::new("voicetest-a".to_owned()));
        session
            .on_voice_test_utterance("voicetest-a".to_owned(), false, Err("boom".to_owned()))
            .await;
        assert_eq!(session.pilot_session.voice_view.stage, VOICE_FAILED);
        assert_eq!(
            session.pilot_session.voice_view.message,
            fault_text(CaptureFault::EngineFailure)
        );
        assert!(session.pilot_session.voice_view.transcript.is_empty());

        session.pilot_session.voice_test = Some(VoiceTest::new("voicetest-b".to_owned()));
        session
            .on_voice_test_utterance("voicetest-b".to_owned(), false, Ok(String::new()))
            .await;
        assert_eq!(
            session.pilot_session.voice_view.message,
            fault_text(CaptureFault::EmptyTranscript)
        );
    }

    #[tokio::test]
    async fn a_result_for_another_test_is_dropped() {
        let (mut session, _transport, _dir) = session();
        session.pilot_session.voice_test = Some(VoiceTest::new("voicetest-now".to_owned()));
        session
            .on_voice_test_utterance(
                "voicetest-old".to_owned(),
                false,
                Ok("Scroll down once".to_owned()),
            )
            .await;
        assert!(session.pilot_session.voice_test.is_some(), "still running");
        assert!(session.pilot_session.voice_view.transcript.is_empty());
    }

    #[tokio::test]
    async fn a_verified_outcome_is_spoken_once_and_held_until_the_shim_answers() {
        let (mut session, transport, _dir) = session();
        session.pilot_session.speak_results = true;
        session.pilot_session.view = PilotSessionView {
            run_id: "run1".to_owned(),
            phase: PilotSessionPhase::Finished,
            speak_outcome: "“Trip notes” is visible on this screen.".to_owned(),
            ..PilotSessionView::default()
        };
        session.maybe_speak("run1");
        assert_eq!(session.pilot_session.speaking.as_deref(), Some("run1"));
        assert_eq!(requests_of(&transport, HOST_SESSION_SPEAK).len(), 1);

        session.maybe_speak("run1");
        assert_eq!(requests_of(&transport, HOST_SESSION_SPEAK).len(), 1, "once");

        session.pilot_session_press("run1", "session_speak_done", "");
        assert!(session.pilot_session.speaking.is_none(), "the hold ends");
    }

    #[tokio::test]
    async fn a_stopped_end_or_speak_results_off_never_speaks() {
        let (mut session, transport, _dir) = session();
        session.pilot_session.view = PilotSessionView {
            run_id: "run1".to_owned(),
            phase: PilotSessionPhase::Finished,
            speak_outcome: String::new(),
            ..PilotSessionView::default()
        };
        session.pilot_session.speak_results = true;
        session.maybe_speak("run1");
        session.pilot_session.speak_results = false;
        session.pilot_session.view.speak_outcome = "Done.".to_owned();
        session.maybe_speak("run1");
        assert!(session.pilot_session.speaking.is_none());
        assert!(requests_of(&transport, HOST_SESSION_SPEAK).is_empty());
    }

    #[tokio::test]
    async fn pause_or_stop_ends_the_speech_of_its_own_run_only() {
        let (mut session, transport, _dir) = session();
        session.pilot_session.speaking = Some("run1".to_owned());
        session.stop_speaking("run2");
        assert_eq!(session.pilot_session.speaking.as_deref(), Some("run1"));
        session.stop_speaking("run1");
        assert!(session.pilot_session.speaking.is_none());
        assert_eq!(requests_of(&transport, HOST_SESSION_SPEAK_STOP), ["run1"]);
    }

    /// The provider matrix the tests can reach without a stored provider config:
    /// the model check, the CLI refusals and the key rule. Each remote route is
    /// bound from its saved config, which these tests do not write.
    #[tokio::test]
    async fn an_empty_model_is_refused_before_any_route_is_opened() {
        let (session, transport, _dir) = session();
        let refused = session
            .pilot_session_bind(LOCAL_GGUF_PROVIDER_ID, "  ", mesa_proto::ThinkingLevel::Off)
            .await
            .err();
        assert_eq!(refused.as_deref(), Some("Pick a model first."));
        assert!(transport.host_requests().is_empty());
    }

    #[test]
    fn every_cli_harness_is_refused_with_its_own_name() {
        for harness in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            let text = cli_route_refusal(harness);
            assert!(text.starts_with(harness.picker_label()), "{text}");
            assert!(text.contains("cannot run a Live session yet"), "{text}");
            assert!(
                text.contains("Pick an API model or the local model"),
                "{text}"
            );
        }
    }

    #[test]
    fn only_the_custom_and_local_routes_need_no_key() {
        assert!(!mesa_proto::provider_needs_api_key("custom"));
        assert!(!mesa_proto::provider_needs_api_key(LOCAL_GGUF_PROVIDER_ID));
        for remote in ["anthropic", "openai", "gemini", "opencode-go"] {
            assert!(mesa_proto::provider_needs_api_key(remote), "{remote}");
        }
    }
}
