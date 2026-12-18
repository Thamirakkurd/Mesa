//! The Android assistant controller (Mesa 16.1, `ARCHITECTURE.md` §26).
//!
//! One controller serves every way a person gives a command: the compact typed
//! surface, the floating mic and the assistant role. It owns the whole path from
//! the final command to one launcher intent, and it never touches the Pilot
//! session machinery:
//!
//! - It does not call `pilot_session_start`, `GenerationPlanner` or
//!   `SessionWorker::bind`, so no Shizuku, provider, network, screen read or
//!   Share is involved. Every §25 check stays where it was.
//! - The phone answers one bounded launcher query per ask. The match and every
//!   decision happen here, in `mesa_core::assistant_launch`. The list of apps
//!   never leaves this actor: it is not sent to a model and not logged.
//! - A launch is sent once. The apps are queried again right before the send,
//!   the package and its exact launcher component are checked again, and a
//!   single-use request id is consumed before the host is asked.
//! - Voice shares the Hands-free microphone path: Rust mints the capture id
//!   before the recorder starts, audio carries it back, and the recorder is
//!   released at the end of the phrase.
//!
//! Speech, commands and app names are shown to the person and never logged.

use std::time::Duration;

use mesa_core::assistant_launch::{
    self, Dispatch, InstalledApp, LaunchRequest, Planned, Resolution,
};
use mesa_core::pilot_speech::{SpeechEvent, UtteranceDetector};
use mesa_proto::{
    assistant_lines, AssistantView, ClientBody, DaemonBody, ASSISTANT_ALLOWED, ASSISTANT_NEEDED,
    FIX_MIC, FIX_OVERLAY, FIX_ROLE, ROLE_HELD, ROLE_NOT_HELD, ROLE_UNAVAILABLE,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

use super::assistant_agent_ops::AgentState;
use super::pilot_session_ops::{pcm_samples, transcribe_job, UTTERANCE_TRANSCRIBE_LIMIT};
use super::{AuxEvent, Session};
use crate::assistant_agent::Opened;
use crate::conv_writer::ConvCmd;
use crate::pilot::session_run::{
    HOST_SESSION_MIC_PREPARE, HOST_SESSION_MIC_START, HOST_SESSION_MIC_STOP,
};

/// Host requests the assistant makes. Android answers each through
/// `nativeAssistantEvent`, keyed to the invocation.
pub(crate) const HOST_ASSISTANT_INVENTORY: &str = "assistant_inventory";
pub(crate) const HOST_ASSISTANT_LAUNCH: &str = "assistant_launch";
/// The model's own `open`: sent once whether or not a surface is on screen.
pub(crate) const HOST_ASSISTANT_AGENT_LAUNCH: &str = "assistant_agent_launch";
pub(crate) const HOST_ASSISTANT_UI: &str = "assistant_ui";
pub(crate) const HOST_ASSISTANT_ENV: &str = "assistant_env";
pub(crate) const HOST_ASSISTANT_TRY: &str = "assistant_try";
pub(crate) const HOST_ASSISTANT_FIX: &str = "assistant_fix";
pub(crate) const HOST_ASSISTANT_FLOATING: &str = "assistant_floating";
/// The assistant has work running (`1`) or has none (`0`): the phone shows its
/// visible indicator and Stop while it is `1`, whether or not a surface is open.
pub(crate) const HOST_ASSISTANT_ACTIVE: &str = "assistant_active";

/// The app meta key that keeps the floating mic on across restarts.
const META_FLOATING: &str = "assistant_floating_mic";
/// Every invocation id the phone mints starts with this.
const INVOCATION_PREFIX: &str = "assist-";

/// Most the phone's answer may hold, and the most apps one answer may list.
const INVENTORY_MAX_BYTES: usize = 1_000_000;
const INVENTORY_MAX_APPS: usize = 2_000;
/// Longest command text taken, in characters.
const MAX_COMMAND_CHARS: usize = 300;
/// Longest label, package or class kept, in characters.
const MAX_FIELD_CHARS: usize = 160;

const INVENTORY_WAIT: Duration = Duration::from_secs(5);
const LAUNCH_WAIT: Duration = Duration::from_secs(5);
const SPEECH_WAIT: Duration = Duration::from_secs(8);
const MIC_START_WAIT: Duration = Duration::from_secs(8);
const LISTEN_LIMIT: Duration = Duration::from_secs(12);

const SPEECH_NOT_READY: &str =
    "Speech is not ready on this phone. Set it up in Settings, or type your command.";
const MIC_DENIED: &str =
    "Microphone access is off for Mesa. Type your command, or allow the microphone.";
const MIC_NOT_STARTED: &str = "The microphone did not start. Type your command instead.";
const LOCKED: &str = "The phone is locked, so I stopped. Unlock it and ask again.";
const NOT_AN_APP: &str = "I could not tell which app to open. Say \"open\" and the app's name.";

/// One app's launcher activity as the phone reported it.
#[derive(Debug, Clone, Deserialize)]
struct WireLauncher {
    class: String,
    #[serde(default)]
    exported: bool,
    #[serde(default)]
    enabled: bool,
}

/// One package as the phone reported it, with every launcher activity it has.
#[derive(Debug, Clone, Deserialize)]
struct WireApp {
    package: String,
    label: String,
    #[serde(default)]
    app_label: String,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    launchers: Vec<WireLauncher>,
}

/// The phone's launcher query answer: the ask it belongs to and the apps.
#[derive(Debug, Deserialize)]
struct WireInventory {
    query: u64,
    #[serde(default)]
    apps: Vec<WireApp>,
}

/// The launchable apps of the current profile, grouped by package.
struct Inventory {
    apps: Vec<InstalledApp>,
    /// The launcher component each app is opened through, when it has a usable one.
    classes: Vec<Option<String>>,
    /// Every launcher activity reported, for the component check at dispatch.
    launchers: Vec<Vec<WireLauncher>>,
}

impl Inventory {
    /// Group the phone's answer. A name with a tab or newline in it cannot be a
    /// package or class, and is dropped.
    fn from_wire(wire: Vec<WireApp>) -> Self {
        let mut inventory = Self {
            apps: Vec::new(),
            classes: Vec::new(),
            launchers: Vec::new(),
        };
        for app in wire.into_iter().take(INVENTORY_MAX_APPS) {
            if !plain_name(&app.package) {
                continue;
            }
            let launchers: Vec<WireLauncher> = app
                .launchers
                .into_iter()
                .filter(|launcher| plain_name(&launcher.class))
                .collect();
            if let Some(index) = inventory
                .apps
                .iter()
                .position(|known| known.package == app.package)
            {
                inventory.launchers[index].extend(launchers);
                continue;
            }
            let usable = launchers
                .iter()
                .find(|launcher| launcher.exported && launcher.enabled)
                .map(|launcher| launcher.class.clone());
            let label = bounded(&app.label);
            let other_labels = if app.app_label.is_empty() || app.app_label == app.label {
                Vec::new()
            } else {
                vec![bounded(&app.app_label)]
            };
            inventory.apps.push(InstalledApp {
                package: app.package,
                label,
                other_labels,
                launchable: usable.is_some(),
                enabled: app.enabled,
            });
            inventory.classes.push(usable);
            inventory.launchers.push(launchers);
        }
        inventory
    }

    fn index_of(&self, package: &str) -> Option<usize> {
        self.apps.iter().position(|app| app.package == package)
    }

    /// The target for a package, when it has a launcher component to send.
    fn target(&self, package: &str) -> Option<Target> {
        let index = self.index_of(package)?;
        Some(Target {
            package: self.apps[index].package.clone(),
            class: self.classes[index].clone()?,
            label: self.apps[index].label.clone(),
        })
    }

    /// Whether `class` of `package` is still an exported, enabled launcher.
    fn component_usable(&self, package: &str, class: &str) -> bool {
        self.index_of(package).is_some_and(|index| {
            self.launchers[index]
                .iter()
                .any(|launcher| launcher.class == class && launcher.exported && launcher.enabled)
        })
    }
}

/// A name a package or class can be: no control or space characters, bounded.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 255
        && !name
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\u{7f}')
}

/// A label bounded for display and matching, with control characters removed.
fn bounded(label: &str) -> String {
    label
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_FIELD_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// An app the person asked to open, with the exact component to send.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    package: String,
    class: String,
    label: String,
}

/// What a launcher query is for.
#[derive(Debug, Clone)]
enum Then {
    /// Match the command against the apps.
    Plan(String),
    /// Check the target again and send it.
    Dispatch { target: Target, second_try: bool },
}

/// One utterance being heard by the detector.
struct Capture {
    id: u64,
    detector: UtteranceDetector,
    level: u8,
    sent_level: u8,
    speaking: bool,
}

/// Where the live invocation is. Exactly one at a time.
enum Step {
    Idle,
    /// Waiting for the speech probe to answer, with a deadline.
    WaitSpeech,
    /// The microphone is being prepared. `capture` is minted at `mic_ready`.
    Preparing {
        capture: Option<u64>,
    },
    Listening(Capture),
    /// The recorder is released and one utterance is being transcribed.
    Transcribing {
        capture: u64,
    },
    /// A launcher query is out for this command or dispatch.
    Query {
        query: u64,
        then: Then,
    },
    /// Duplicate apps: waiting for the person to pick one.
    Choose {
        options: Vec<Target>,
    },
    /// The single launch request is out, waiting for the phone's answer.
    Dispatching {
        request: u64,
        target: Target,
        second_try: bool,
    },
    /// Android blocked the start. One explicit "Open" press may try once more.
    Offer {
        target: Target,
    },
}

/// The one surface that is live now.
struct Live {
    id: String,
    locked: bool,
    /// The command surface for this invocation is on screen. The session can
    /// outlive it.
    surface: bool,
    step: Step,
    /// The deadline that may end the current step. Zero means none.
    deadline: u64,
    transcription: Option<AbortHandle>,
}

/// The assistant's state in the actor.
#[derive(Default)]
pub(super) struct AssistantState {
    view: AssistantView,
    live: Option<Live>,
    next_query: u64,
    next_request: u64,
    token_seq: u64,
    /// The model session and the selection mirrored from the chat.
    pub(super) agent: AgentState,
    /// A launcher query made for the model's `open` action.
    open: Option<AgentOpen>,
    /// The one launch request made for the model's `open` action.
    launching: Option<AgentLaunch>,
}

/// An `open` the model asked for, waiting for the phone's app list.
struct AgentOpen {
    query: u64,
    name: String,
    reply: oneshot::Sender<Result<Opened, String>>,
}

/// An `open` whose launch request is out, waiting for the phone's verdict.
struct AgentLaunch {
    request: u64,
    target: Target,
    reply: oneshot::Sender<Result<Opened, String>>,
}

impl Session {
    /// Whether this id is the live invocation, in any step.
    pub(super) fn assistant_live_is(&self, run_id: &str) -> bool {
        self.assistant
            .live
            .as_ref()
            .is_some_and(|live| live.id == run_id)
    }

    /// Whether the live invocation holds the microphone: preparing or listening.
    pub(super) fn assistant_holds_mic(&self) -> bool {
        self.assistant
            .live
            .as_ref()
            .is_some_and(|live| matches!(live.step, Step::Preparing { .. } | Step::Listening(_)))
    }

    /// Whether this chunk's run is the invocation that holds the microphone.
    pub(super) fn assistant_owns(&self, run_id: &str) -> bool {
        self.assistant_live_is(run_id) && self.assistant_holds_mic()
    }

    /// Whether the actor's timer has the assistant's meter to refresh.
    pub(super) fn assistant_capturing(&self) -> bool {
        self.assistant
            .live
            .as_ref()
            .is_some_and(|live| matches!(live.step, Step::Listening(_)))
    }

    /// Settings commands for the assistant.
    pub(super) async fn on_assistant_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::AssistantRefresh => {
                let _ = self.shared.transport.host_request(HOST_ASSISTANT_ENV, "");
                self.emit_assistant().await;
            }
            ClientBody::AssistantTry => {
                let _ = self.shared.transport.host_request(HOST_ASSISTANT_TRY, "");
            }
            ClientBody::AssistantSetFloatingMic { enabled } => {
                self.assistant.view.floating_mic = enabled;
                self.conv(ConvCmd::SetMeta {
                    key: META_FLOATING.to_owned(),
                    value: Some(if enabled { "1" } else { "0" }.to_owned()),
                });
                let _ = self
                    .shared
                    .transport
                    .host_request(HOST_ASSISTANT_FLOATING, if enabled { "1" } else { "0" });
                self.emit_assistant().await;
            }
            ClientBody::AssistantSelection {
                provider_id,
                model_id,
                effort,
            } => self.on_assistant_selection(&provider_id, &model_id, &effort),
            ClientBody::AssistantFix { what } => {
                if matches!(what.as_str(), FIX_OVERLAY | FIX_MIC | FIX_ROLE) {
                    let _ = self
                        .shared
                        .transport
                        .host_request(HOST_ASSISTANT_FIX, &what);
                }
            }
            _ => {}
        }
    }

    /// Publish the assistant state for Settings. Speech readiness is read now.
    pub(super) async fn emit_assistant(&mut self) {
        let view = &mut self.assistant.view;
        view.speech_ready = self.voice.speech.ready();
        let (message, fix) = assistant_lines(view);
        view.message = message;
        view.fix = fix;
        view.wake_note = "\"Hey Mesa\" is not available in this build: it needs an on-device \
                          keyword model that has not been added. Tap the floating mic instead."
            .to_owned();
        let view = self.assistant.view.clone();
        self.emit(DaemonBody::Assistant(view)).await;
    }

    /// Load the saved floating-mic setting once on cold start, and ask the phone
    /// to show the mic again when it was left on.
    pub(super) async fn load_assistant_settings(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: META_FLOATING.to_owned(),
            reply,
        });
        if let Ok(Ok(Some(value))) = receiver.await {
            let enabled = matches!(value.trim(), "1" | "true");
            self.assistant.view.floating_mic = enabled;
            if enabled {
                let _ = self
                    .shared
                    .transport
                    .host_request(HOST_ASSISTANT_FLOATING, "1");
            }
        }
        let _ = self.shared.transport.host_request(HOST_ASSISTANT_ENV, "");
        self.load_assistant_selection().await;
    }

    /// One event from the phone's assistant surfaces: `kind`, the invocation it
    /// belongs to and a bounded payload. Events for any surface but the live one
    /// are dropped, which is what makes a late or repeated event harmless.
    pub(super) async fn on_assistant_event(
        &mut self,
        kind: String,
        invocation: String,
        payload: String,
    ) {
        match kind.as_str() {
            "env" => {
                self.assistant_env(&payload);
                self.emit_assistant().await;
                return;
            }
            "open" => {
                self.assistant_open(invocation);
                return;
            }
            // The close action on the floating mic: the phone already removed it,
            // so only the saved choice changes.
            // Stop on the visible indicator works with or without a surface.
            "stop_agent" => {
                self.agent_stop();
                self.assistant_end_step("Stopped.");
                return;
            }
            "floating_off" => {
                self.assistant.view.floating_mic = false;
                self.conv(ConvCmd::SetMeta {
                    key: META_FLOATING.to_owned(),
                    value: Some("0".to_owned()),
                });
                self.emit_assistant().await;
                return;
            }
            _ => {}
        }
        // The model's own `open` is keyed to the invocation it started under, which
        // a newer surface may have replaced. Its answers are matched by number.
        let agent_waiting = matches!(kind.as_str(), "inventory" | "launch_result")
            && (self.assistant.open.is_some() || self.assistant.launching.is_some());
        if !self.assistant_live_is(&invocation) && !agent_waiting {
            log::debug!("ignoring an assistant event for a surface that is not live");
            return;
        }
        match kind.as_str() {
            "submit" => self.assistant_submit(&payload).await,
            "mic_tap" => self.assistant_mic_tap(),
            "mic_denied" => self.assistant_end_step(MIC_DENIED),
            "stop" => {
                self.agent_stop();
                self.assistant_end_step("Stopped.");
            }
            "revoke" => self.agent_revoke(payload.trim()),
            "locked" => {
                if let Some(live) = self.assistant.live.as_mut() {
                    live.locked = true;
                }
                self.assistant_end_step(LOCKED);
            }
            "closed" => self.assistant_surface_closed(),
            "choose" => {
                if !self.agent_consent_answer(payload.trim() == "0") {
                    self.assistant_choose(&payload);
                }
            }
            "open_offer" => self.assistant_open_offer(),
            "inventory" => self.assistant_inventory(&payload),
            "launch_result" => self.assistant_launch_result(&payload),
            _ => log::debug!("ignoring an unknown assistant event"),
        }
    }

    /// The phone's permission answer. Plain flags only.
    fn assistant_env(&mut self, payload: &str) {
        #[derive(Deserialize)]
        struct Env {
            #[serde(default)]
            overlay: bool,
            #[serde(default)]
            mic: bool,
            #[serde(default)]
            role: String,
        }
        let Ok(env) = serde_json::from_str::<Env>(payload) else {
            return;
        };
        let allowed = |on: bool| {
            if on {
                ASSISTANT_ALLOWED
            } else {
                ASSISTANT_NEEDED
            }
        };
        let view = &mut self.assistant.view;
        view.overlay = allowed(env.overlay).to_owned();
        view.mic = allowed(env.mic).to_owned();
        view.role = match env.role.as_str() {
            ROLE_HELD => ROLE_HELD,
            ROLE_UNAVAILABLE => ROLE_UNAVAILABLE,
            _ => ROLE_NOT_HELD,
        }
        .to_owned();
    }

    /// A surface opened. It replaces any earlier one, which is cancelled first.
    fn assistant_open(&mut self, invocation: String) {
        if !invocation.starts_with(INVOCATION_PREFIX) || invocation.len() > 80 || self.tearing_down
        {
            return;
        }
        if self.assistant_live_is(&invocation) {
            return;
        }
        // The model session, if one runs, is not part of the surface: it carries on
        // under the new invocation.
        self.assistant_close();
        self.assistant.live = Some(Live {
            id: invocation,
            locked: false,
            surface: true,
            step: Step::Idle,
            deadline: 0,
            transcription: None,
        });
        self.assistant_ui("ready", "", json!({}));
        self.agent_show_pending_consent();
    }

    /// The surface went away, or the daemon is shutting down. Nothing stays live,
    /// and nothing it was waiting for can still act.
    pub(super) fn assistant_close(&mut self) {
        self.assistant_stop_capture();
        self.assistant.live = None;
    }

    /// The command surface closed. A model session that is running is not the
    /// surface: it keeps going, and only the recorder is released. Speech the
    /// person already gave is kept: a transcript still being produced is routed
    /// after the input is gone.
    fn assistant_surface_closed(&mut self) {
        if let Some(live) = self.assistant.live.as_mut() {
            live.surface = false;
        }
        if matches!(
            self.assistant.live.as_ref().map(|live| &live.step),
            Some(Step::Transcribing { .. })
        ) {
            // The recorder was released when the utterance ended; aborting here
            // would drop the one thing worth keeping.
            return;
        }
        if !self.assistant.agent.active() {
            self.assistant_close();
            return;
        }
        self.assistant_stop_capture();
    }

    /// Whether the command surface is on screen.
    pub(super) fn assistant_surface_open(&self) -> bool {
        self.assistant
            .live
            .as_ref()
            .is_some_and(|live| live.surface)
    }

    /// The live invocation id, surface open or not.
    pub(super) fn assistant_live_id(&self) -> Option<String> {
        self.assistant.live.as_ref().map(|live| live.id.clone())
    }

    /// The session ended: with no surface left, nothing stays live.
    pub(super) fn assistant_session_over(&mut self) {
        if !self.assistant_surface_open() {
            self.assistant.live = None;
        }
    }

    /// Answer every request the model made so nothing waits on a dead session.
    pub(super) fn assistant_abandon_agent_requests(&mut self) {
        if let Some(open) = self.assistant.open.take() {
            let _ = open.reply.send(Err("Stopped.".to_owned()));
        }
        if let Some(launch) = self.assistant.launching.take() {
            let _ = launch.reply.send(Err("Stopped.".to_owned()));
        }
    }

    /// Stop everything the assistant has pending and say why. The surface stays.
    pub(super) fn assistant_end_step(&mut self, text: &str) {
        self.assistant_stop_capture();
        if let Some(live) = self.assistant.live.as_mut() {
            live.step = Step::Idle;
            live.deadline = 0;
        }
        self.assistant_ui("idle", text, json!({}));
    }

    /// Release the recorder if the assistant holds it, close its capture so late
    /// audio is stale and abort any transcription. Safe to call when idle.
    pub(super) fn assistant_stop_capture(&mut self) {
        let Some(live) = self.assistant.live.as_mut() else {
            return;
        };
        if let Some(handle) = live.transcription.take() {
            handle.abort();
        }
        let held = matches!(live.step, Step::Preparing { .. } | Step::Listening(_));
        live.deadline = 0;
        if held {
            let id = live.id.clone();
            let _ = self
                .shared
                .transport
                .host_request(HOST_SESSION_MIC_STOP, &id);
            self.mic.advance();
        }
        if let Some(live) = self.assistant.live.as_mut() {
            if held || matches!(live.step, Step::Transcribing { .. }) {
                live.step = Step::Idle;
            }
        }
    }

    /// Daemon shutdown: end the invocation and everything it holds.
    pub(super) fn assistant_teardown(&mut self) {
        self.agent_stop();
        self.assistant_close();
    }

    /// Send one UI state to the surface and the floating mic. Text is shown to the
    /// person and is never logged.
    pub(super) fn assistant_ui(&self, phase: &str, text: &str, extra: serde_json::Value) {
        let Some(live) = self.assistant.live.as_ref() else {
            return;
        };
        let mut body = json!({"invocation": live.id, "phase": phase, "text": text});
        if let (Some(target), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                target.insert(key.clone(), value.clone());
            }
        }
        let _ = self
            .shared
            .transport
            .host_request(HOST_ASSISTANT_UI, &body.to_string());
    }

    /// Start the deadline for the current step. Its token is the only one that
    /// may end the step, so an older or later one changes nothing.
    fn assistant_arm(&mut self, after: Duration) {
        self.assistant.token_seq += 1;
        let token = self.assistant.token_seq;
        let Some(live) = self.assistant.live.as_mut() else {
            return;
        };
        live.deadline = token;
        let invocation = live.id.clone();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(AuxEvent::AssistantDeadline { invocation, token });
        });
    }

    /// A deadline fired. It ends the step it was armed for, and only that one.
    pub(super) fn on_assistant_deadline(&mut self, invocation: &str, token: u64) {
        let step_text = match self.assistant.live.as_ref() {
            Some(live) if live.id == invocation && live.deadline == token => match &live.step {
                Step::WaitSpeech => SPEECH_NOT_READY,
                Step::Preparing { .. } => MIC_NOT_STARTED,
                Step::Listening(_) => "I did not hear a command. Tap the mic and try again.",
                Step::Query { .. } => "I could not read the installed apps. Try again.",
                Step::Dispatching { .. } => {
                    "I could not confirm the open request, and I did not try again."
                }
                _ => return,
            },
            _ => return,
        };
        self.assistant_end_step(step_text);
    }

    /// A final typed command from the compact surface.
    async fn assistant_submit(&mut self, payload: &str) {
        let text: String = payload.trim().chars().take(MAX_COMMAND_CHARS).collect();
        if text.is_empty() {
            return;
        }
        let ready = self.assistant.live.as_ref().is_some_and(|live| {
            matches!(
                live.step,
                Step::Idle
                    | Step::Choose { .. }
                    | Step::Offer { .. }
                    | Step::WaitSpeech
                    | Step::Preparing { .. }
                    | Step::Listening(_)
            )
        });
        if !ready {
            log::debug!("ignoring a command while another step is running");
            return;
        }
        // A typed command replaces a half-heard one: the recorder is released first.
        self.assistant_stop_capture();
        self.assistant_route(text, false).await;
    }

    /// A standalone "open <app>": the local fast path. It needs no model, no
    /// Shizuku and no screen, and begins with one launcher query.
    pub(super) fn assistant_begin_launch(&mut self, text: String) {
        match assistant_launch::parse_launch(&text) {
            LaunchRequest::Launch { .. } => self.assistant_begin_query(Then::Plan(text)),
            LaunchRequest::Refused(reason) => {
                let text = assistant_launch::explain(&Planned::Refused(reason));
                self.assistant_end_step(&text.unwrap_or_default());
            }
            LaunchRequest::NotLaunch => self.assistant_end_step(NOT_AN_APP),
        }
    }

    /// The model asked to open a named app. One launcher query answers it, and
    /// the same answer decides the match and checks the component.
    pub(super) fn agent_open_begin(
        &mut self,
        name: String,
        reply: oneshot::Sender<Result<Opened, String>>,
    ) {
        let Some(id) = self.assistant_live_id() else {
            let _ = reply.send(Err("There is no surface to open an app from.".to_owned()));
            return;
        };
        if let Some(earlier) = self.assistant.open.take() {
            let _ = earlier
                .reply
                .send(Err("Another open replaced this one.".to_owned()));
        }
        self.assistant.next_query += 1;
        let query = self.assistant.next_query;
        self.assistant.open = Some(AgentOpen { query, name, reply });
        let _ = self
            .shared
            .transport
            .host_request(HOST_ASSISTANT_INVENTORY, &format!("{id}\t{query}"));
    }

    /// The phone's app list for the model's `open`: match, check and send once.
    fn agent_inventory(&mut self, open: AgentOpen, wire: Vec<WireApp>) {
        let inventory = Inventory::from_wire(wire);
        let planned = assistant_launch::plan(&format!("open {}", open.name), &inventory.apps);
        let target = match &planned {
            Planned::Launch { package, .. } => inventory.target(package),
            _ => None,
        };
        let Some(target) = target else {
            let text = assistant_launch::explain(&planned)
                .unwrap_or_else(|| "I cannot open that app from here.".to_owned());
            let _ = open.reply.send(Err(text));
            return;
        };
        let locked = self.assistant.live.as_ref().is_some_and(|live| live.locked);
        let usable = inventory.component_usable(&target.package, &target.class);
        if locked || !usable {
            let text = if locked {
                LOCKED.to_owned()
            } else {
                format!("{} changed, so I did not open it.", target.label)
            };
            let _ = open.reply.send(Err(text));
            return;
        }
        let Some(id) = self.assistant_live_id() else {
            let _ = open
                .reply
                .send(Err("There is no surface to open an app from.".to_owned()));
            return;
        };
        // The request id is consumed before the host is asked, as for a launch.
        self.assistant.next_request += 1;
        let request = self.assistant.next_request;
        let payload = format!("{id}\t{request}\t{}\t{}", target.package, target.class);
        self.assistant.launching = Some(AgentLaunch {
            request,
            target,
            reply: open.reply,
        });
        let _ = self
            .shared
            .transport
            .host_request(HOST_ASSISTANT_AGENT_LAUNCH, &payload);
    }

    /// The phone's answer to the model's launch request. It says only that the
    /// intent was sent: the session verifies the foreground itself.
    fn agent_launch_result(&mut self, launch: AgentLaunch, result: &str) {
        let label = launch.target.label.clone();
        let answer = match result {
            "sent" => Ok(Opened {
                package: launch.target.package,
                label: launch.target.label,
            }),
            "locked" => Err(LOCKED.to_owned()),
            "blocked" => Err(format!(
                "Android would not let Mesa open {label} from here. Ask the person to tap it."
            )),
            _ => Err(format!("Android did not open {label}.")),
        };
        let _ = launch.reply.send(answer);
    }

    fn assistant_begin_query(&mut self, then: Then) {
        self.assistant.next_query += 1;
        let query = self.assistant.next_query;
        let Some(live) = self.assistant.live.as_mut() else {
            return;
        };
        let id = live.id.clone();
        live.step = Step::Query { query, then };
        self.assistant_arm(INVENTORY_WAIT);
        self.assistant_ui("working", "Looking for the app…", json!({}));
        let _ = self
            .shared
            .transport
            .host_request(HOST_ASSISTANT_INVENTORY, &format!("{id}\t{query}"));
    }

    /// The phone's launcher answer. Only the query that is waiting takes it.
    fn assistant_inventory(&mut self, payload: &str) {
        if payload.len() > INVENTORY_MAX_BYTES {
            self.assistant_end_step("The app list was too large to read. Try again.");
            return;
        }
        let Ok(wire) = serde_json::from_str::<WireInventory>(payload) else {
            self.assistant_end_step("I could not read the installed apps. Try again.");
            return;
        };
        if self
            .assistant
            .open
            .as_ref()
            .is_some_and(|open| open.query == wire.query)
        {
            if let Some(open) = self.assistant.open.take() {
                self.agent_inventory(open, wire.apps);
            }
            return;
        }
        let then = match self.assistant.live.as_mut() {
            Some(live) => match std::mem::replace(&mut live.step, Step::Idle) {
                Step::Query { query, then } if query == wire.query => then,
                other => {
                    // Not the query being waited for: put the step back untouched.
                    live.step = other;
                    return;
                }
            },
            None => return,
        };
        if let Some(live) = self.assistant.live.as_mut() {
            live.deadline = 0;
        }
        let inventory = Inventory::from_wire(wire.apps);
        match then {
            Then::Plan(utterance) => self.assistant_decide(&utterance, &inventory),
            Then::Dispatch { target, second_try } => {
                self.assistant_dispatch(target, second_try, &inventory);
            }
        }
    }

    /// Match the command against the installed apps and act on the decision.
    fn assistant_decide(&mut self, utterance: &str, inventory: &Inventory) {
        let planned = assistant_launch::plan(utterance, &inventory.apps);
        match planned {
            Planned::NotLaunch => self.assistant_end_step(NOT_AN_APP),
            Planned::Refused(_) | Planned::Missing(_) | Planned::Disabled(_) => {
                let text = assistant_launch::explain(&planned).unwrap_or_default();
                self.assistant_end_step(&text);
            }
            Planned::Launch { package, .. } => match inventory.target(&package) {
                // The match is only a decision. The apps are asked for again, and the
                // package and component checked again, right before the send.
                Some(target) => self.assistant_begin_query(Then::Dispatch {
                    target,
                    second_try: false,
                }),
                None => self.assistant_end_step("I cannot open that app from here."),
            },
            Planned::Choose(names) => self.assistant_offer_choice(utterance, inventory, &names),
        }
    }

    /// Duplicate apps: show each as a button. Nothing opens until one is picked.
    fn assistant_offer_choice(&mut self, utterance: &str, inventory: &Inventory, names: &[String]) {
        let mut options = Vec::new();
        if let LaunchRequest::Launch { app, .. } = assistant_launch::parse_launch(utterance) {
            if let Resolution::Ambiguous(ids) = assistant_launch::resolve(&app, &inventory.apps) {
                for index in ids {
                    if let Some(target) = inventory.target(&inventory.apps[index].package) {
                        options.push(target);
                    }
                }
            }
        }
        if options.len() != names.len() || options.is_empty() {
            let text = assistant_launch::explain(&Planned::Choose(names.to_vec()));
            self.assistant_end_step(&text.unwrap_or_default());
            return;
        }
        if let Some(live) = self.assistant.live.as_mut() {
            live.step = Step::Choose {
                options: options.clone(),
            };
        }
        let text = assistant_launch::explain(&Planned::Choose(names.to_vec())).unwrap_or_default();
        self.assistant_ui("choose", &text, json!({"choices": names}));
    }

    /// The person picked one of the duplicates by its position.
    fn assistant_choose(&mut self, payload: &str) {
        let Ok(index) = payload.trim().parse::<usize>() else {
            return;
        };
        let target = match self.assistant.live.as_ref().map(|live| &live.step) {
            Some(Step::Choose { options }) => options.get(index).cloned(),
            _ => None,
        };
        if let Some(target) = target {
            self.assistant_begin_query(Then::Dispatch {
                target,
                second_try: false,
            });
        }
    }

    /// The one explicit "Open" press after Android blocked a start.
    fn assistant_open_offer(&mut self) {
        let target = match self.assistant.live.as_ref().map(|live| &live.step) {
            Some(Step::Offer { target }) => Some(target.clone()),
            _ => None,
        };
        if let Some(target) = target {
            self.assistant_begin_query(Then::Dispatch {
                target,
                second_try: true,
            });
        }
    }

    /// Check the target against a fresh query, then consume a single-use request
    /// id and ask the phone to send the launcher intent once.
    fn assistant_dispatch(&mut self, target: Target, second_try: bool, inventory: &Inventory) {
        let locked = self.assistant.live.as_ref().is_some_and(|live| live.locked);
        if locked {
            self.assistant_end_step(LOCKED);
            return;
        }
        let still = assistant_launch::still_launchable(&target.package, &inventory.apps)
            && inventory.component_usable(&target.package, &target.class);
        if !still {
            let text = format!(
                "{} changed since I looked, so I did not open it. Ask again.",
                target.label
            );
            self.assistant_end_step(&text);
            return;
        }
        // The request id is consumed here, before the host is asked. A repeat of
        // the answer finds no waiting request and does nothing.
        self.assistant.next_request += 1;
        let request = self.assistant.next_request;
        let Some(live) = self.assistant.live.as_mut() else {
            return;
        };
        let id = live.id.clone();
        let payload = format!("{id}\t{request}\t{}\t{}", target.package, target.class);
        let label = target.label.clone();
        live.step = Step::Dispatching {
            request,
            target,
            second_try,
        };
        self.assistant_arm(LAUNCH_WAIT);
        self.assistant_ui("opening", &format!("Opening {label}…"), json!({}));
        let _ = self
            .shared
            .transport
            .host_request(HOST_ASSISTANT_LAUNCH, &payload);
    }

    /// The phone's answer to the one launch request. A request id answers once.
    fn assistant_launch_result(&mut self, payload: &str) {
        let Some((request, result)) = payload.split_once('\t') else {
            return;
        };
        let Ok(request) = request.parse::<u64>() else {
            return;
        };
        if self
            .assistant
            .launching
            .as_ref()
            .is_some_and(|launch| launch.request == request)
        {
            if let Some(launch) = self.assistant.launching.take() {
                self.agent_launch_result(launch, result);
            }
            return;
        }
        let (target, second_try) = match self.assistant.live.as_mut() {
            Some(live) => match std::mem::replace(&mut live.step, Step::Idle) {
                Step::Dispatching {
                    request: waiting,
                    target,
                    second_try,
                } if waiting == request => (target, second_try),
                other => {
                    live.step = other;
                    return;
                }
            },
            None => return,
        };
        if let Some(live) = self.assistant.live.as_mut() {
            live.deadline = 0;
        }
        if result == "locked" {
            self.assistant_end_step(LOCKED);
            return;
        }
        let dispatch = match result {
            "sent" => Dispatch::Sent,
            "blocked" => Dispatch::Blocked,
            _ => Dispatch::Error,
        };
        // Android does not tell Mesa which app is in front, so the foreground is
        // unknown and a sent request is only ever "sent", never "opened".
        let mut verdict = assistant_launch::verdict(dispatch, None, &target.package);
        if verdict == assistant_launch::Verdict::OfferOpen && second_try {
            // The one explicit retry was already used: it is a failure now.
            verdict = assistant_launch::Verdict::Failed;
        }
        let text = assistant_launch::verdict_text(verdict, &target.label);
        match verdict {
            assistant_launch::Verdict::OfferOpen => {
                let open = format!("Open {}", target.label);
                if let Some(live) = self.assistant.live.as_mut() {
                    live.step = Step::Offer { target };
                }
                self.assistant_ui("blocked", &text, json!({"open_label": open}));
            }
            assistant_launch::Verdict::Failed => self.assistant_ui("error", &text, json!({})),
            _ => {
                // The next "tap it" may mean this app, for a few minutes.
                self.assistant
                    .agent
                    .remember_launch(&target.package, &target.label);
                self.assistant_ui("dispatched", &text, json!({"dismiss": true}));
            }
        }
    }

    /// The mic button on the surface. The surface already holds the permission.
    pub(super) fn assistant_mic_tap(&mut self) {
        let free = self.assistant.live.as_ref().is_some_and(|live| {
            matches!(
                live.step,
                Step::Idle | Step::Choose { .. } | Step::Offer { .. }
            )
        });
        if !free {
            return;
        }
        if let Some(owner) = self.assistant_mic_conflict() {
            self.assistant_end_step(&format!("{owner} is using the microphone. Stop it first."));
            return;
        }
        if self.voice.speech.backend().is_some() {
            self.assistant_prepare_mic();
        } else if self.voice.speech.pending() {
            if let Some(live) = self.assistant.live.as_mut() {
                live.step = Step::WaitSpeech;
            }
            self.assistant_arm(SPEECH_WAIT);
            self.assistant_ui("working", "Getting speech ready…", json!({}));
        } else {
            self.assistant_end_step(SPEECH_NOT_READY);
        }
    }

    /// Which other feature holds the microphone, if any.
    fn assistant_mic_conflict(&self) -> Option<&'static str> {
        if let Some(holder) = self.pilot_mic_holder() {
            Some(holder)
        } else if self.voice.listening || self.voice.recording.is_some() {
            Some("Chat voice")
        } else if self.pilot_live.voice_capture.is_some() {
            Some("Preview voice")
        } else {
            None
        }
    }

    /// The speech probe answered. A command waiting for it goes on or ends.
    pub(super) fn assistant_speech_changed(&mut self) {
        let waiting = self
            .assistant
            .live
            .as_ref()
            .is_some_and(|live| matches!(live.step, Step::WaitSpeech));
        if !waiting {
            return;
        }
        if self.voice.speech.backend().is_some() {
            self.assistant_prepare_mic();
        } else if !self.voice.speech.pending() {
            self.assistant_end_step(SPEECH_NOT_READY);
        }
    }

    /// Ask the phone to prepare the microphone. Nothing records until `mic_ready`.
    fn assistant_prepare_mic(&mut self) {
        let Some(live) = self.assistant.live.as_mut() else {
            return;
        };
        let id = live.id.clone();
        live.step = Step::Preparing { capture: None };
        self.assistant_arm(MIC_START_WAIT);
        self.assistant_ui("working", "Starting the microphone…", json!({}));
        let _ = self
            .shared
            .transport
            .host_request(HOST_SESSION_MIC_PREPARE, &id);
    }

    /// The phone's microphone answers for the live invocation. Late ones are ignored.
    pub(super) fn assistant_mic_answer(&mut self, verb: &str) {
        let Some(live) = self.assistant.live.as_mut() else {
            return;
        };
        let id = live.id.clone();
        match (verb, &mut live.step) {
            ("mic_ready", Step::Preparing { capture }) if capture.is_none() => {
                // The id is minted here, before the recorder starts.
                let minted = self.mic.mint();
                *capture = Some(minted);
                let _ = self
                    .shared
                    .transport
                    .host_request(HOST_SESSION_MIC_START, &format!("{id}\t{minted}"));
            }
            (
                "mic_started",
                Step::Preparing {
                    capture: Some(minted),
                },
            ) => {
                let capture = Capture {
                    id: *minted,
                    detector: UtteranceDetector::new(),
                    level: 0,
                    sent_level: 0,
                    speaking: false,
                };
                live.step = Step::Listening(capture);
                self.assistant_arm(LISTEN_LIMIT);
                self.assistant_ui("listening", "Listening…", json!({"level": 0}));
            }
            ("mic_denied", Step::Preparing { .. } | Step::Listening(_)) => {
                self.assistant_end_step(MIC_DENIED);
            }
            ("mic_failed", Step::Preparing { .. } | Step::Listening(_)) => {
                self.assistant_end_step(MIC_NOT_STARTED);
            }
            ("locked", Step::Preparing { .. } | Step::Listening(_)) => {
                live.locked = true;
                self.assistant_end_step(LOCKED);
            }
            ("mic_silenced", Step::Listening(_)) => {
                self.assistant_ui(
                    "listening",
                    "Android has muted the microphone for Mesa.",
                    json!({}),
                );
            }
            _ => {}
        }
    }

    /// One chunk of the live capture. The recorder is released at the end of the
    /// phrase, and the one utterance goes to transcription.
    pub(super) fn on_assistant_audio(&mut self, pcm: &[u8]) {
        let Some(samples) = pcm_samples(pcm) else {
            return;
        };
        let Some(Live {
            step: Step::Listening(capture),
            ..
        }) = self.assistant.live.as_mut()
        else {
            return;
        };
        let Ok(events) = capture.detector.push(&samples) else {
            return;
        };
        capture.level = capture.detector.level();
        let mut utterance = None;
        let mut onset = false;
        for event in events {
            match event {
                SpeechEvent::Onset => {
                    capture.speaking = true;
                    onset = true;
                }
                SpeechEvent::Discarded => capture.speaking = false,
                SpeechEvent::Utterance {
                    samples, capped, ..
                } => {
                    capture.speaking = false;
                    utterance = Some((samples, capped));
                    break;
                }
            }
        }
        let level = capture.level;
        if onset {
            capture.sent_level = level;
            self.assistant_ui("speaking", "Listening…", json!({"level": level}));
        }
        match utterance {
            Some((_, true)) => {
                self.assistant_end_step(
                    "That was too long for one command. Try something shorter.",
                );
            }
            Some((speech, false)) => self.assistant_finish_capture(speech),
            None => {}
        }
    }

    /// A chunk was lost: what was half-heard is not a command.
    pub(super) fn on_assistant_dropped(&mut self) {
        self.assistant_end_step("I lost part of that. Tap the mic and try again.");
    }

    /// The coarse level, sent only when it changes, on the actor's timer.
    pub(super) fn assistant_tick(&mut self) {
        let Some(Live {
            step: Step::Listening(capture),
            ..
        }) = self.assistant.live.as_mut()
        else {
            return;
        };
        if capture.level == capture.sent_level {
            return;
        }
        capture.sent_level = capture.level;
        let (level, speaking) = (capture.level, capture.speaking);
        let phase = if speaking { "speaking" } else { "listening" };
        self.assistant_ui(phase, "Listening…", json!({"level": level}));
    }

    /// The phrase ended: release the recorder, close the capture and transcribe.
    fn assistant_finish_capture(&mut self, speech: Vec<i16>) {
        let (id, capture) = match self.assistant.live.as_ref() {
            Some(Live {
                id,
                step: Step::Listening(capture),
                ..
            }) => (id.clone(), capture.id),
            _ => return,
        };
        let _ = self
            .shared
            .transport
            .host_request(HOST_SESSION_MIC_STOP, &id);
        // Anything the recorder still sends belongs to a closed capture.
        self.mic.advance();
        let backend = self.voice.speech.backend();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        let invocation = id.clone();
        let handle = tokio::spawn(async move {
            let result = match tokio::time::timeout(
                UTTERANCE_TRANSCRIBE_LIMIT,
                transcribe_job(backend, launcher, &data_dir, &speech),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err("The speech engine took too long".to_owned()),
            };
            let _ = tx.send(AuxEvent::AssistantHeard {
                invocation,
                capture,
                result,
            });
        });
        if let Some(live) = self.assistant.live.as_mut() {
            live.step = Step::Transcribing { capture };
            live.deadline = 0;
            live.transcription = Some(handle.abort_handle());
        }
        self.assistant_ui("working", "Understanding…", json!({}));
    }

    /// The transcript of the one utterance. It counts once, for the live
    /// invocation and the capture still being waited for. A repeat, a late result
    /// after Stop, or a result for an older capture is dropped.
    pub(super) async fn on_assistant_heard(
        &mut self,
        invocation: &str,
        capture: u64,
        result: Result<String, String>,
    ) {
        let waiting = match self.assistant.live.as_mut() {
            Some(live) if live.id == invocation => match live.step {
                Step::Transcribing { capture: waiting } if waiting == capture => {
                    live.step = Step::Idle;
                    live.transcription = None;
                    true
                }
                _ => false,
            },
            _ => false,
        };
        if !waiting {
            log::debug!("dropping a transcript nothing is waiting for");
            return;
        }
        match result {
            Ok(text) if !text.trim().is_empty() => {
                let heard: String = text.trim().chars().take(MAX_COMMAND_CHARS).collect();
                self.assistant_ui("heard", &heard, json!({"heard": heard}));
                self.assistant_route(heard, true).await;
            }
            Ok(_) => self.assistant_end_step("I did not catch that. Tap the mic and try again."),
            Err(message) => self.assistant_end_step(&message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(package: &str, label: &str, class: &str, enabled: bool) -> WireApp {
        WireApp {
            package: package.to_owned(),
            label: label.to_owned(),
            app_label: String::new(),
            enabled,
            launchers: vec![WireLauncher {
                class: class.to_owned(),
                exported: true,
                enabled: true,
            }],
        }
    }

    #[test]
    fn duplicate_packages_merge_and_bad_names_are_dropped() {
        let inventory = Inventory::from_wire(vec![
            wire("com.a", "A", "com.a.Main", true),
            wire("com.a", "A", "com.a.Other", true),
            wire("bad pkg", "B", "x.Y", true),
            wire("com.c", "C", "bad\tclass", true),
        ]);
        assert_eq!(inventory.apps.len(), 2, "one com.a and one com.c");
        assert!(inventory.component_usable("com.a", "com.a.Other"));
        assert!(!inventory.component_usable("com.a", "com.a.Missing"));
        assert!(!inventory.apps[1].launchable, "its only class was invalid");
    }

    #[test]
    fn a_component_that_is_not_exported_or_enabled_is_not_usable() {
        let mut app = wire("com.a", "A", "com.a.Main", true);
        app.launchers[0].exported = false;
        let inventory = Inventory::from_wire(vec![app]);
        assert!(!inventory.component_usable("com.a", "com.a.Main"));
        assert!(!inventory.apps[0].launchable);
        assert!(inventory.target("com.a").is_none());
    }

    #[test]
    fn the_inventory_is_bounded() {
        let many = (0..INVENTORY_MAX_APPS + 50)
            .map(|n| wire(&format!("com.app{n}"), "App", "com.app.Main", true))
            .collect();
        assert_eq!(Inventory::from_wire(many).apps.len(), INVENTORY_MAX_APPS);
    }

    #[test]
    fn labels_lose_control_characters_and_stay_bounded() {
        let label = bounded(&format!("Cam\u{7}era{}", "x".repeat(400)));
        assert!(!label.contains('\u{7}'));
        assert_eq!(label.chars().count(), MAX_FIELD_CHARS);
    }

    #[test]
    fn the_application_label_is_kept_as_another_name() {
        let mut app = wire("com.a", "Mail", "com.a.Main", true);
        app.app_label = "Mail Pro".to_owned();
        let inventory = Inventory::from_wire(vec![app]);
        assert_eq!(inventory.apps[0].other_labels, ["Mail Pro"]);
    }
}
