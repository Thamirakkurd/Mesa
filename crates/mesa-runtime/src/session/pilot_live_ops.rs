//! Pilot Live (Preview) session wiring: the Settings target and label, the
//! one-shot microphone that fills the target, and the single run that reads
//! a screen after Point here.
//!
//! The preview keeps its own draft. It never touches chat drafts,
//! attachments, sessions or queues, and it never refuses or disturbs an
//! ordinary chat: it only refuses to start beside other Pilot work. The run
//! itself lives in [`crate::pilot::live`]; this module admits it, forwards
//! host acknowledgements to it, and applies its one result.

use std::sync::Arc;

use mesa_proto::{
    describe_live_outcome, interpret_live_target, valid_live_run_id, ClientBody, DaemonBody,
    PilotLiveBlock, PilotLiveOutcome, PilotLivePhase, PilotLiveTone, PilotLiveView,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::pilot::live::{
    run_live_preview, LiveHostSink, LivePlan, LiveSignal, HOST_PILL_HIDE, PILL_HINT,
};
use crate::pilot::stage_server::new_stage_token;

/// Most characters kept in the target and label drafts, so a paste is bounded.
const MAX_DRAFT_CHARS: usize = 512;

/// Host requests for the one-shot microphone (see `MainActivity`).
const HOST_VOICE_START: &str = "pilot_live_voice_start";
const HOST_VOICE_STOP: &str = "pilot_live_voice_stop";

/// The one preview run this session knows about.
struct LiveRun {
    run_id: String,
    /// Cancels this run only: the Settings Stop, a host cancel (screen off,
    /// rotation) and teardown all use it. The pill's Stop instead goes through
    /// the existing user-stop policy, which cancels the same token.
    token: CancellationToken,
    signals: UnboundedSender<LiveSignal>,
    /// True from the pill's acknowledgement until the first Point here. Only
    /// then does a press count, so repeated presses are ignored.
    accepting_point: bool,
    /// The interpreted label this run looks for, fixed at start.
    label: String,
}

/// Preview state kept apart from every chat. Defaults to idle, empty drafts.
#[derive(Default)]
pub(super) struct PilotLiveState {
    /// The raw target field, exactly as typed (never trimmed on echo).
    target: String,
    /// Bumped whenever the runtime sets the target (speech), see
    /// [`PilotLiveView::target_revision`].
    target_revision: u64,
    /// The editable interpreted label, or a literal label typed by the user.
    label: String,
    label_error: String,
    phase: PilotLivePhase,
    message: String,
    tone: PilotLiveTone,
    run: Option<LiveRun>,
    /// Capture id of the one-shot microphone while it feeds Pilot Live.
    voice_capture: Option<String>,
    /// Monotonic generation for runs, so a replaced run never owns the tag.
    generation: u64,
}

impl PilotLiveState {
    /// Store the label as typed (bounded), and say whether Start would accept it.
    fn set_label(&mut self, label: &str) {
        self.label = label.chars().take(MAX_DRAFT_CHARS).collect();
        self.label_error = match interpret_live_target(&self.label) {
            Ok(_) => String::new(),
            Err(err) => err.message().to_owned(),
        };
    }

    /// Recompute the label from the target field. Empty and oversized targets
    /// leave the label empty and set the inline error.
    fn refresh_label_from_target(&mut self) {
        match interpret_live_target(&self.target) {
            Ok(label) => {
                self.label = label;
                self.label_error.clear();
            }
            Err(err) => {
                self.label.clear();
                self.label_error = err.message().to_owned();
            }
        }
    }
}

/// Delivers one run's result exactly once. Dropped unsent (a panicking task),
/// it still hides the pill and reports a failure, so a run can never strand
/// the session or leave its pill up.
struct LiveReporter {
    tx: UnboundedSender<AuxEvent>,
    host: LiveHostSink,
    run_id: String,
    sent: bool,
}

impl LiveReporter {
    fn send(mut self, outcome: PilotLiveOutcome) {
        self.sent = true;
        let _ = self.tx.send(AuxEvent::PilotLiveFinished {
            run_id: self.run_id.clone(),
            outcome,
        });
    }
}

impl Drop for LiveReporter {
    fn drop(&mut self) {
        if self.sent {
            return;
        }
        (self.host.as_ref())(HOST_PILL_HIDE, &self.run_id);
        let _ = self.tx.send(AuxEvent::PilotLiveFinished {
            run_id: self.run_id.clone(),
            outcome: PilotLiveOutcome::Blocked(PilotLiveBlock::ShellUnavailable),
        });
    }
}

impl Session {
    /// Dispatch the Pilot Live control bodies; other commands are ignored.
    pub(super) async fn on_pilot_live_command(&mut self, body: ClientBody) {
        match body {
            // Edits are stored, not echoed: the field is local to the UI, and an
            // echo of a keystroke could overwrite text typed since.
            ClientBody::PilotLiveEditTarget { target } => {
                self.pilot_live.target = target.chars().take(MAX_DRAFT_CHARS).collect();
                self.pilot_live.refresh_label_from_target();
            }
            ClientBody::PilotLiveEditLabel { label } => self.pilot_live.set_label(&label),
            ClientBody::PilotLiveStart => self.pilot_live_start().await,
            ClientBody::PilotLiveStop => {
                if let Some(run) = self.pilot_live.run.as_ref() {
                    run.token.cancel();
                }
                self.pilot_live_release_microphone();
                self.emit_pilot_live().await;
            }
            ClientBody::PilotLiveVoice { listen } => self.pilot_live_voice(listen).await,
            _ => {}
        }
    }

    /// Settle what Start needs, then run one preview on its own task. Every
    /// refusal says why; nothing is read or drawn on a refusal.
    async fn pilot_live_start(&mut self) {
        if self.pilot_live.run.is_some() {
            self.pilot_live_note(
                "A preview is already running. Stop it before starting another.",
                PilotLiveTone::Warning,
            )
            .await;
            return;
        }
        let label = match interpret_live_target(&self.pilot_live.label) {
            Ok(label) => label,
            Err(err) => {
                self.pilot_live_note(err.message(), PilotLiveTone::Warning)
                    .await;
                return;
            }
        };
        let pilot = self.shared.pilot();
        if !pilot.status().state.connected() {
            self.pilot_live_note(
                "Connect Shizuku first: use Check Shizuku or Install Shizuku above.",
                PilotLiveTone::Failure,
            )
            .await;
            return;
        }
        if !self.pilot.overlay {
            self.pilot_live_note(
                "Turn on Pill On first. Pilot Live shows its pill there.",
                PilotLiveTone::Failure,
            )
            .await;
            return;
        }
        if pilot.is_active() {
            self.pilot_live_note(
                "Pilot is busy with another task. Stop it, then start again.",
                PilotLiveTone::Warning,
            )
            .await;
            return;
        }
        // The microphone is released before the shell is armed.
        self.pilot_live_release_microphone();

        let run_id = new_stage_token();
        if !valid_live_run_id(&run_id) {
            self.pilot_live_note(
                "Pilot Live could not start. Try again.",
                PilotLiveTone::Failure,
            )
            .await;
            return;
        }
        self.pilot_live.generation = self.pilot_live.generation.wrapping_add(1);
        let generation_id = self.pilot_live.generation;
        let token = CancellationToken::new();
        let (signals, receiver) = unbounded_channel();
        let transport = self.shared.transport.clone();
        let host: LiveHostSink = Arc::new(move |kind: &str, payload: &str| {
            let _ = transport.host_request(kind, payload);
        });
        let reporter = LiveReporter {
            tx: self.aux_tx.clone(),
            host: host.clone(),
            run_id: run_id.clone(),
            sent: false,
        };
        let plan = LivePlan {
            run_id: run_id.clone(),
            generation_id,
            label: label.clone(),
        };
        let task_token = token.clone();
        tokio::spawn(async move {
            let outcome = run_live_preview(plan, pilot, host, receiver, task_token).await;
            reporter.send(outcome);
        });
        self.pilot_live.run = Some(LiveRun {
            run_id,
            token,
            signals,
            accepting_point: false,
            label,
        });
        self.pilot_live.phase = PilotLivePhase::Arming;
        self.pilot_live.tone = PilotLiveTone::Working;
        "Warming the shell in the foreground…".clone_into(&mut self.pilot_live.message);
        self.emit_pilot_live().await;
    }

    /// Apply one host acknowledgement or press. Every action names its run;
    /// anything for another run, or any repeat, is ignored.
    pub(super) async fn on_pilot_live_action(&mut self, action: &str) {
        let Some((verb, run_id)) = action.split_once(':') else {
            return;
        };
        if !valid_live_run_id(run_id) {
            return;
        }
        let changed = {
            let Some(run) = self.pilot_live.run.as_mut() else {
                log::debug!("ignoring a pilot live action with no run");
                return;
            };
            if run.run_id != run_id {
                log::debug!("ignoring a stale pilot live action");
                return;
            }
            match verb {
                "live_shown" => {
                    let _ = run.signals.send(LiveSignal::PillShown);
                    run.accepting_point = true;
                    true
                }
                "live_failed" => {
                    let _ = run.signals.send(LiveSignal::PillFailed);
                    false
                }
                "live_point" => {
                    if !run.accepting_point {
                        log::debug!("ignoring a repeated pilot live press");
                        return;
                    }
                    run.accepting_point = false;
                    let _ = run.signals.send(LiveSignal::Point);
                    true
                }
                "live_drawn" => {
                    let _ = run.signals.send(LiveSignal::OutlineDrawn);
                    true
                }
                "live_draw_failed" => {
                    let _ = run.signals.send(LiveSignal::OutlineFailed);
                    false
                }
                "live_cancel" => {
                    run.token.cancel();
                    false
                }
                _ => return,
            }
        };
        if changed {
            self.apply_pilot_live_phase(verb);
        }
        self.emit_pilot_live().await;
    }

    /// The phase and status line for one accepted acknowledgement.
    fn apply_pilot_live_phase(&mut self, verb: &str) {
        let (phase, tone, message) = match verb {
            "live_shown" => (
                PilotLivePhase::Waiting,
                PilotLiveTone::Working,
                PILL_HINT.to_owned(),
            ),
            "live_point" => (
                PilotLivePhase::Inspecting,
                PilotLiveTone::Working,
                "Reading one screen…".to_owned(),
            ),
            "live_drawn" => (
                PilotLivePhase::Showing,
                PilotLiveTone::Success,
                "Outline shown.".to_owned(),
            ),
            _ => return,
        };
        self.pilot_live.phase = phase;
        self.pilot_live.tone = tone;
        self.pilot_live.message = message;
    }

    /// Apply a run's single result. Only the current run may finish; a late
    /// result from any other run is dropped.
    pub(super) async fn on_pilot_live_finished(
        &mut self,
        run_id: String,
        outcome: PilotLiveOutcome,
    ) {
        let label = match self.pilot_live.run.as_ref() {
            Some(run) if run.run_id == run_id => run.label.clone(),
            _ => {
                log::debug!("ignoring a late pilot live result");
                return;
            }
        };
        self.pilot_live.run = None;
        let (tone, message) = describe_live_outcome(outcome, &label);
        self.pilot_live.phase = PilotLivePhase::Finished;
        self.pilot_live.tone = tone;
        self.pilot_live.message = message;
        self.emit_pilot_live().await;
    }

    /// Stop this session's preview when the daemon tears down.
    pub(super) fn cancel_pilot_live(&self) {
        if let Some(run) = self.pilot_live.run.as_ref() {
            run.token.cancel();
        }
    }

    /// Start or stop the one-shot microphone that fills the target.
    async fn pilot_live_voice(&mut self, listen: bool) {
        if !listen {
            self.pilot_live_release_microphone();
            self.emit_pilot_live().await;
            return;
        }
        if self.voice.listening || self.voice.recording.is_some() {
            self.pilot_live_note(
                "Voice is busy. Try again in a moment.",
                PilotLiveTone::Warning,
            )
            .await;
            return;
        }
        if self.pilot_live.voice_capture.is_some() {
            return;
        }
        let capture = new_stage_token();
        self.pilot_live.voice_capture = Some(capture.clone());
        let _ = self
            .shared
            .transport
            .host_request(HOST_VOICE_START, &capture);
        self.pilot_live_note("Listening. Say the control name.", PilotLiveTone::Working)
            .await;
    }

    /// Release the Pilot Live microphone, if it holds one. Clearing the
    /// capture id makes every later callback from it stale.
    fn pilot_live_release_microphone(&mut self) {
        if self.pilot_live.voice_capture.take().is_some() {
            let _ = self.shared.transport.host_request(HOST_VOICE_STOP, "");
        }
    }

    /// Relay one speech callback whose kind is `pilot_live:<capture>:<event>`.
    /// Only the current capture may fill the target; a final transcript never
    /// starts a preview.
    pub(super) async fn on_pilot_live_speech(&mut self, rest: &str, text: String) {
        let Some((capture, event)) = rest.split_once(':') else {
            return;
        };
        if self.pilot_live.voice_capture.as_deref() != Some(capture) {
            return;
        }
        match event {
            "partial" => {}
            "final" => {
                self.pilot_live.voice_capture = None;
                let heard: String = text.chars().take(MAX_DRAFT_CHARS).collect();
                if heard.trim().is_empty() {
                    self.pilot_live_note("Nothing was heard.", PilotLiveTone::Warning)
                        .await;
                    return;
                }
                self.pilot_live.target = heard;
                self.pilot_live.target_revision = self.pilot_live.target_revision.wrapping_add(1);
                self.pilot_live.refresh_label_from_target();
                self.pilot_live_note(
                    "Heard it. Check the label, then start the preview.",
                    PilotLiveTone::Neutral,
                )
                .await;
            }
            "error" => {
                self.pilot_live.voice_capture = None;
                self.pilot_live_note(
                    "Speech is unavailable. Type the target instead.",
                    PilotLiveTone::Warning,
                )
                .await;
            }
            _ => {}
        }
    }

    /// Set the status line and publish the whole view.
    async fn pilot_live_note(&mut self, message: &str, tone: PilotLiveTone) {
        message.clone_into(&mut self.pilot_live.message);
        self.pilot_live.tone = tone;
        self.emit_pilot_live().await;
    }

    /// Snapshot of the preview for the Settings panel.
    fn pilot_live_view(&self) -> PilotLiveView {
        PilotLiveView {
            target: self.pilot_live.target.clone(),
            target_revision: self.pilot_live.target_revision,
            label: self.pilot_live.label.clone(),
            label_error: self.pilot_live.label_error.clone(),
            phase: self.pilot_live.phase,
            run_id: self
                .pilot_live
                .run
                .as_ref()
                .map(|run| run.run_id.clone())
                .unwrap_or_default(),
            listening: self.pilot_live.voice_capture.is_some(),
            message: self.pilot_live.message.clone(),
            tone: self.pilot_live.tone,
        }
    }

    /// Publish the Pilot Live view. Sent on every change and on reattach.
    pub(super) async fn emit_pilot_live(&self) {
        self.emit(DaemonBody::PilotLive(self.pilot_live_view()))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{mpsc as std_mpsc, Arc};

    use mesa_proto::{ClientBody, PilotLiveOutcome, PilotLivePhase};
    use tokio::sync::mpsc;

    use super::{LiveRun, Session};
    use crate::pilot::live::LiveSignal;
    use crate::pilot::PilotService;
    use crate::session::loop_tests::connected_shizuku;
    use crate::shared::Shared;
    use crate::transport::RecordingTransport;

    /// A session over a Pilot service that reports Shizuku connected (or not),
    /// with the floating pill enabled or not, and a recording host.
    fn session(
        connected: bool,
        pill: bool,
    ) -> (Session, Arc<RecordingTransport>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            crate::pilot::rish::DEFAULT_APP_ID,
            Arc::new(NoRunner),
        ));
        if connected {
            pilot.set_status(connected_shizuku());
        }
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::with_pilot(
            transport.clone(),
            dir.path().to_path_buf(),
            pilot,
        ));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        session.pilot.overlay = pill;
        (session, transport, dir)
    }

    /// Never called: every refusal test stops before any device work.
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

    /// Install a run with no task behind it, so tests drive its signals.
    fn install_run(session: &mut Session, run_id: &str) -> mpsc::UnboundedReceiver<LiveSignal> {
        let (signals, receiver) = mpsc::unbounded_channel();
        session.pilot_live.run = Some(LiveRun {
            run_id: run_id.to_owned(),
            token: tokio_util::sync::CancellationToken::new(),
            signals,
            accepting_point: false,
            label: "Search".to_owned(),
        });
        receiver
    }

    const RUN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const RUN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[tokio::test]
    async fn start_refuses_without_shizuku_or_the_pill_and_reads_nothing() {
        let (mut session, transport, _dir) = session(false, true);
        session.pilot_live.target = "Search".to_owned();
        session.pilot_live.refresh_label_from_target();
        session
            .on_pilot_live_command(ClientBody::PilotLiveStart)
            .await;
        assert!(session.pilot_live.run.is_none());
        assert!(session.pilot_live.message.contains("Connect Shizuku"));

        let (mut session, _, _dir) = session_pill_off();
        session.pilot_live.target = "Search".to_owned();
        session.pilot_live.refresh_label_from_target();
        session
            .on_pilot_live_command(ClientBody::PilotLiveStart)
            .await;
        assert!(session.pilot_live.run.is_none());
        assert!(session.pilot_live.message.contains("Pill On"));
        assert!(transport.host_requests().is_empty());
    }

    fn session_pill_off() -> (Session, Arc<RecordingTransport>, tempfile::TempDir) {
        session(true, false)
    }

    #[tokio::test]
    async fn empty_and_oversized_targets_are_refused_with_a_reason() {
        let (mut session, _, _dir) = session(true, true);
        session
            .on_pilot_live_command(ClientBody::PilotLiveStart)
            .await;
        assert!(session.pilot_live.run.is_none());
        assert!(session.pilot_live.message.contains("Type or say"));

        let long = "x".repeat(65);
        session
            .on_pilot_live_command(ClientBody::PilotLiveEditTarget { target: long })
            .await;
        assert!(session.pilot_live.label.is_empty());
        assert!(session.pilot_live.label_error.contains("under 64"));
    }

    #[tokio::test]
    async fn a_second_start_is_rejected_while_a_run_is_live() {
        let (mut session, _, _dir) = session(true, true);
        session.pilot_live.target = "Search".to_owned();
        session.pilot_live.refresh_label_from_target();
        let _receiver = install_run(&mut session, RUN_A);
        session
            .on_pilot_live_command(ClientBody::PilotLiveStart)
            .await;
        assert!(session.pilot_live.message.contains("already running"));
        let current = session.pilot_live.run.as_ref();
        assert!(current.is_some_and(|run| run.run_id == RUN_A));
    }

    #[tokio::test]
    async fn a_stale_or_repeated_point_never_reaches_the_run() {
        let (mut session, _, _dir) = session(true, true);
        let mut receiver = install_run(&mut session, RUN_A);
        // Before the pill is confirmed, a press does nothing.
        session
            .on_pilot_live_action(&format!("live_point:{RUN_A}"))
            .await;
        assert!(receiver.try_recv().is_err());

        session
            .on_pilot_live_action(&format!("live_shown:{RUN_A}"))
            .await;
        assert_eq!(receiver.try_recv(), Ok(LiveSignal::PillShown));
        assert_eq!(session.pilot_live.phase, PilotLivePhase::Waiting);

        // A press from another run is ignored.
        session
            .on_pilot_live_action(&format!("live_point:{RUN_B}"))
            .await;
        assert!(receiver.try_recv().is_err());

        session
            .on_pilot_live_action(&format!("live_point:{RUN_A}"))
            .await;
        session
            .on_pilot_live_action(&format!("live_point:{RUN_A}"))
            .await;
        assert_eq!(receiver.try_recv(), Ok(LiveSignal::Point));
        assert!(receiver.try_recv().is_err(), "a repeat press is dropped");
        assert_eq!(session.pilot_live.phase, PilotLivePhase::Inspecting);
    }

    #[tokio::test]
    async fn a_late_result_from_another_run_never_clears_the_current_one() {
        let (mut session, _, _dir) = session(true, true);
        let _receiver = install_run(&mut session, RUN_B);
        session
            .on_pilot_live_finished(RUN_A.to_owned(), PilotLiveOutcome::Stopped)
            .await;
        let current = session.pilot_live.run.as_ref();
        assert!(
            current.is_some_and(|run| run.run_id == RUN_B),
            "the current run is untouched by a late result"
        );
        session
            .on_pilot_live_finished(RUN_B.to_owned(), PilotLiveOutcome::NoMatch)
            .await;
        assert!(session.pilot_live.run.is_none());
        assert_eq!(session.pilot_live.phase, PilotLivePhase::Finished);
        assert!(session.pilot_live.message.contains("No “Search”"));
    }

    #[tokio::test]
    async fn stale_voice_callbacks_are_ignored_and_only_the_live_capture_fills_the_target() {
        let (mut session, transport, _dir) = session(true, true);
        session.pilot_live.voice_capture = Some("cap1".to_owned());
        session
            .on_pilot_live_speech("old:final", "Wrong".to_owned())
            .await;
        assert!(
            session.pilot_live.target.is_empty(),
            "stale capture ignored"
        );
        assert_eq!(session.pilot_live.voice_capture.as_deref(), Some("cap1"));

        session
            .on_pilot_live_speech("cap1:final", "Find Search".to_owned())
            .await;
        assert_eq!(session.pilot_live.target, "Find Search");
        assert_eq!(session.pilot_live.label, "Search");
        assert!(session.pilot_live.voice_capture.is_none());
        assert!(
            transport.host_requests().is_empty(),
            "a transcript never starts a preview or a host action"
        );
    }

    #[tokio::test]
    async fn voice_refuses_to_overlap_a_normal_recording() {
        let (mut session, transport, _dir) = session(true, true);
        session.voice.listening = true;
        session
            .on_pilot_live_command(ClientBody::PilotLiveVoice { listen: true })
            .await;
        assert!(session.pilot_live.voice_capture.is_none());
        assert!(session.pilot_live.message.contains("Voice is busy"));
        assert!(transport
            .host_requests()
            .iter()
            .all(|(kind, _)| kind != "pilot_live_voice_start"));
    }
}
