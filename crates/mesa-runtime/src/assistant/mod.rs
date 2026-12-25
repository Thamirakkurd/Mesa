//! Assistant (Skydive) runtime: capture, grounding, planning and live backends.
//!
//! Every running Assistant session owns an isolated [`FrameRing`], task channel,
//! cancellation token and worker-event sender. Nothing in this module holds
//! process-global mutable session state or pushes `DaemonBody` frames through
//! Android host requests.

mod background;
pub mod capture;
pub mod control;
pub mod device;
pub mod frame_ring;
pub mod grounder;
pub mod lens;
pub mod live;
pub mod model;
pub mod own_voice;
pub mod packs;
pub mod planner;
pub mod screen;
pub mod som_render;
pub mod speech;
mod speed;
pub mod voice;

use std::sync::Arc;

pub use background::take_over;
pub use capture::{capture_frame, push_external_frame, spawn_shizuku_capture_loop};
pub use device::PilotPlannerDevice;
pub use frame_ring::{FrameRing, ScreenFrame};
pub use planner::{
    run_planner, PlannerContext, PlannerEvent, PlannerState, RunOutcome, GUIDE_MODE_REFUSAL,
    LISTENING_FALLBACK, REPLACES, SETTLE_TIMEOUT, WALL_CAP,
};
#[cfg(test)]
mod mod_tests;

/// Bounded buffer for typed worker-to-session events.
pub const ASSISTANT_WORKER_CAPACITY: usize = 64;
/// Bounded buffer for queued user tasks inside one active run.
pub const ASSISTANT_TASK_CAPACITY: usize = 16;
/// Bounded Recent transcript entries kept in the session actor for replay.
pub const MAX_RECENT_TRANSCRIPT: usize = 50;

/// Which model a run uses, for the `assistant: started ...` line only.
///
/// Names and ids only: never a key or token.
#[derive(Debug, Clone, Default)]
pub struct RunLabels {
    pub backend: String,
    pub provider: String,
    pub model: String,
}

/// Typed events sent from an Assistant worker task back to `Session`.
///
/// Every event carries `run_id` so the session can drop stale events produced
/// by a stopped or replaced run without letting them mutate the current run.
#[derive(Debug)]
pub enum AssistantWorkerEvent {
    /// A queued message can outlive the instruction that produced it.
    Scoped {
        epoch: tokio_util::sync::CancellationToken,
        event: Box<AssistantWorkerEvent>,
    },
    Pack {
        busy: bool,
        note: String,
    },
    SpeechTest {
        results: Option<speech::TestResults>,
    },
    /// A picture of the background display, for the user.
    Preview {
        run_id: u64,
        display: u32,
        jpeg: Vec<u8>,
    },
    /// News from a live conversation.
    Live {
        run_id: u64,
        update: live::session::LiveUpdate,
    },
    NpuFailed {
        run_id: u64,
        reason: String,
        started: bool,
    },
    /// A sentence was read aloud, to teach Mesa the voice of its owner.
    Lesson {
        run_id: u64,
        text: String,
        sample: Option<speech::speaker::Sample>,
    },
    SpeechText {
        run_id: u64,
        text: String,
        done: bool,
        /// Mesa was reading aloud meanwhile, so some of it may be Mesa itself.
        over: bool,
    },
    /// Mesa plays a game by itself.
    Game {
        run_id: u64,
        news: planner::GameNews,
    },
    /// After `Microphone::finish`: all of it has become text.
    SpeechOver {
        run_id: u64,
    },
    SpeechStatus {
        run_id: u64,
        text: String,
    },
    /// Background initialization finished and the backend is ready.
    Initialized {
        run_id: u64,
    },
    /// Background initialization failed before the run could accept tasks.
    InitFailed {
        run_id: u64,
        error: String,
    },
    /// A queued task started executing.
    TaskStarted {
        run_id: u64,
        task_id: u64,
    },
    /// One user-visible reply line from the assistant or system.
    Reply {
        run_id: u64,
        task_id: u64,
        text: String,
        final_turn: bool,
    },
    /// What the assistant is doing right now, in words.
    Step {
        run_id: u64,
        text: String,
    },
    /// A non-fatal operational notice from the worker.
    Notice {
        run_id: u64,
        task_id: u64,
        text: String,
    },
    /// A recoverable error during a task; the session returns to Ready.
    RecoverableError {
        run_id: u64,
        task_id: u64,
        error: String,
    },
    /// An unrecoverable session error that ends the run.
    FatalError {
        run_id: u64,
        error: String,
    },
    /// A task finished; `keeps_ready` distinguishes staying alive from stopping.
    TaskCompleted {
        run_id: u64,
        task_id: u64,
        summary: String,
        label: String,
        error: String,
        keeps_ready: bool,
        timing: String,
    },
    /// A risky action needs explicit user approval via the session actor.
    ConfirmRequested {
        run_id: u64,
        confirm_id: String,
        summary: String,
        reason: String,
        countdown_s: u64,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    /// Overlay annotations to publish to both the UI and Android overlay.
    DrawRequested {
        run_id: u64,
        items: Vec<mesa_proto::AssistantDrawItem>,
    },
    /// Planner push-to-talk transcription completed.
    VoiceTranscribed {
        run_id: u64,
        text: String,
    },
    /// Planner push-to-talk transcription failed or produced no usable speech.
    VoiceFailed {
        run_id: u64,
        reason: String,
    },
    /// Safety timeout when Android TTS did not emit `tts_done` in time.
    TtsTimeout {
        run_id: u64,
    },
    /// News from the work on the words of the screen.
    Lens {
        run_id: u64,
        news: lens::News,
    },
    /// The worker task exited (never overwrites an already published result).
    WorkerExited {
        run_id: u64,
    },
}

impl AssistantWorkerEvent {
    pub fn scoped(self, epoch: &tokio_util::sync::CancellationToken) -> Self {
        Self::Scoped {
            epoch: epoch.clone(),
            event: Box::new(self),
        }
    }

    /// The run identity carried by this event.
    pub fn run_id(&self) -> u64 {
        match self {
            Self::Scoped { event, .. } => event.run_id(),
            Self::Pack { .. } | Self::SpeechTest { .. } => 0,
            Self::Preview { run_id, .. }
            | Self::Live { run_id, .. }
            | Self::NpuFailed { run_id, .. }
            | Self::Lesson { run_id, .. }
            | Self::SpeechText { run_id, .. }
            | Self::Game { run_id, .. }
            | Self::SpeechOver { run_id }
            | Self::SpeechStatus { run_id, .. }
            | Self::Initialized { run_id }
            | Self::InitFailed { run_id, .. }
            | Self::TaskStarted { run_id, .. }
            | Self::Reply { run_id, .. }
            | Self::Step { run_id, .. }
            | Self::Notice { run_id, .. }
            | Self::RecoverableError { run_id, .. }
            | Self::FatalError { run_id, .. }
            | Self::TaskCompleted { run_id, .. }
            | Self::ConfirmRequested { run_id, .. }
            | Self::DrawRequested { run_id, .. }
            | Self::VoiceTranscribed { run_id, .. }
            | Self::VoiceFailed { run_id, .. }
            | Self::Lens { run_id, .. }
            | Self::TtsTimeout { run_id }
            | Self::WorkerExited { run_id } => *run_id,
        }
    }
}

/// SQLite-backed [`planner::ActionMemoryStore`] routed through the daemon's
/// non-blocking conversation writer thread.
pub struct ConvActionMemory {
    writer_tx: std::sync::Mutex<std::sync::mpsc::Sender<crate::writer::WriterCmd>>,
}

impl ConvActionMemory {
    pub fn new(writer_tx: std::sync::mpsc::Sender<crate::writer::WriterCmd>) -> Self {
        Self {
            writer_tx: std::sync::Mutex::new(writer_tx),
        }
    }

    fn send(&self, cmd: crate::conv_writer::ConvCmd) {
        if let Ok(tx) = self.writer_tx.lock() {
            let _ = tx.send(crate::writer::WriterCmd::Conv(Box::new(cmd)));
        }
    }
}

impl planner::ActionMemoryStore for ConvActionMemory {
    fn find_edges(
        &self,
        package: String,
        screen_sig: String,
    ) -> planner::BoxFuture<'_, Vec<mesa_core::assistant::ActionEdge>> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        self.send(crate::conv_writer::ConvCmd::FindActionEdges {
            package,
            screen_sig,
            reply: reply_tx,
        });
        Box::pin(async move {
            match tokio::time::timeout(std::time::Duration::from_millis(200), reply_rx).await {
                Ok(Ok(Ok(edges))) => edges,
                _ => Vec::new(),
            }
        })
    }

    fn record_edge(&self, edge: mesa_core::assistant::ActionEdge) -> planner::BoxFuture<'_, ()> {
        self.send(crate::conv_writer::ConvCmd::UpsertActionEdge(edge));
        Box::pin(async {})
    }

    fn bump_edge(&self, id: String, now_ms: i64) -> planner::BoxFuture<'_, ()> {
        self.send(crate::conv_writer::ConvCmd::BumpActionEdge { id, now_ms });
        Box::pin(async {})
    }

    fn delete_edge(&self, id: String) -> planner::BoxFuture<'_, ()> {
        self.send(crate::conv_writer::ConvCmd::DeleteActionEdge { id });
        Box::pin(async {})
    }
}

/// Parameters for spawning one per-run planner worker.
pub struct PlannerSpawnArgs {
    pub run_id: u64,
    pub pilot: Arc<crate::pilot::PilotService>,
    pub mode: mesa_proto::AssistantMode,
    pub cancel: tokio_util::sync::CancellationToken,
    pub initial_task: Option<String>,
    pub model: Box<dyn planner::PlannerModel>,
    pub width: i32,
    pub height: i32,
    pub labels: RunLabels,
    pub ring: FrameRing,
    pub task_rx: tokio::sync::mpsc::Receiver<control::Task>,
    pub playback: control::Playback,
    pub worker_tx: tokio::sync::mpsc::Sender<AssistantWorkerEvent>,
    pub confirmations: bool,
    pub show_numbers: bool,
    pub background_display: bool,
    pub action_memory_enabled: bool,
    pub memory: Option<Arc<dyn planner::ActionMemoryStore>>,
    pub screen: screen::ScreenInput,
}

/// Send one worker event unless the run has been cancelled or the receiver dropped.
pub async fn send_worker_event(
    worker_tx: &tokio::sync::mpsc::Sender<AssistantWorkerEvent>,
    cancel: &tokio_util::sync::CancellationToken,
    event: AssistantWorkerEvent,
) -> bool {
    tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        res = worker_tx.send(event) => res.is_ok(),
    }
}

/// Entry point for the session: run a planner worker on its own Tokio task.
///
/// The worker owns its own `task_rx`, `ring`, `cancel` and `worker_tx`, so a
/// second run can never consume queued tasks, confirmations, frames or replies
/// from an earlier run.
pub fn spawn_planner_task(args: PlannerSpawnArgs) -> tokio::task::JoinHandle<()> {
    let PlannerSpawnArgs {
        run_id,
        pilot,
        mode,
        cancel,
        initial_task,
        model,
        width,
        height,
        labels,
        ring,
        mut task_rx,
        playback,
        worker_tx,
        confirmations,
        show_numbers,
        background_display,
        action_memory_enabled,
        memory,
        screen,
    } = args;
    let RunLabels {
        backend,
        provider,
        model: model_id,
    } = labels;
    tokio::spawn(async move {
        let pilot_for_vd = Arc::clone(&pilot);
        let mut device = PilotPlannerDevice::new(pilot).with_run(
            run_id,
            ring.clone(),
            worker_tx.clone(),
            cancel.clone(),
        );
        device.fast = playback.fast.clone();
        let mut background = None;
        if background_display {
            let opened = background::Background::open(pilot_for_vd, (width, height)).await;
            let text = match opened {
                Ok(opened) => {
                    device.set_display(opened.display);
                    opened.show(run_id, worker_tx.clone());
                    background = Some(opened);
                    "Working in the background. You can keep using the phone.".to_owned()
                }
                Err(err) => format!("No background display, {err}. Using the screen."),
            };
            let _ = worker_tx.try_send(AssistantWorkerEvent::Notice {
                run_id,
                task_id: 0,
                text,
            });
        }
        let mut state = PlannerState::with_screen(screen);
        state.confirmations_enabled = confirmations;
        state.show_numbers = show_numbers;
        state.action_memory_enabled = action_memory_enabled;
        state.memory = memory;
        let mode_label = mode.label();
        log::info!(
            "assistant: started run={run_id} mode={mode_label} backend={backend} provider={provider} model={model_id}"
        );
        // Never plan from the Android consent dialog. Stop and denial cancel
        // this wait, including when a task was supplied together with Start.
        if ring.projection_only() {
            let first = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                frame = ring.wait_first(std::time::Duration::from_secs(90)) => frame,
            };
            if first.is_none() {
                let _ = send_worker_event(
                    &worker_tx,
                    &cancel,
                    AssistantWorkerEvent::FatalError {
                        run_id,
                        error: "Screen sharing did not start. Start again to retry.".into(),
                    },
                )
                .await;
                return;
            }
        }
        // Empty Start has no initial task: wait until a task arrives with zero
        // LLM generation calls.
        let mut pending_initial = initial_task.and_then(|raw| {
            let trimmed = raw.trim().to_owned();
            (!trimmed.is_empty()).then(|| playback.queued(trimmed))
        });
        let mut next_task_id: u64 = 1;
        loop {
            let next = tokio::select! {
                biased;
                next = wait_for_task(&cancel, &mut task_rx, pending_initial.take()) => next,
                () = get_ahead(
                    &device,
                    planner::Idle {
                        mode,
                        device: &device,
                        model: &model,
                        size: (width, height),
                    },
                    &mut state,
                    &playback,
                ) => continue,
            };
            let Some(control::Task(text, epoch, part)) = next else {
                break;
            };
            if epoch.is_cancelled() {
                continue;
            }
            device.bind_task(&epoch);
            let task_id = next_task_id;
            next_task_id = next_task_id.saturating_add(1);
            // Fresh per-task turn/repeat/drawing budget state; session-wide
            // vision capability and history carry over.
            state.reset_for_task();
            let _ = send_worker_event(
                &worker_tx,
                &cancel,
                AssistantWorkerEvent::TaskStarted { run_id, task_id }.scoped(&epoch),
            )
            .await;
            let ctx = PlannerContext {
                mode,
                device: &device,
                model: &model,
                ring: Some(&ring),
                cancel: epoch.clone(),
                width,
                height,
                task: Some(text.as_str()),
            };
            // While the user goes on talking, answers would only interrupt.
            let quiet = part.as_ref().is_some_and(|part| !part.last)
                && !mesa_core::assistant::compact::is_question(&text);
            let mut last_emitted = String::new();
            let mut said_reply = false;
            let mut overflow: Vec<AssistantWorkerEvent> = Vec::new();
            let mut emit_now = |ev: AssistantWorkerEvent| {
                let ev = ev.scoped(&epoch);
                if !overflow.is_empty() {
                    overflow.push(ev);
                    return;
                }
                if let Err(tokio::sync::mpsc::error::TrySendError::Full(ev)) =
                    worker_tx.try_send(ev)
                {
                    overflow.push(ev);
                }
            };
            let mut sink = |event: PlannerEvent| {
                log::debug!("assistant event run={run_id} task={task_id}: {event:?}");
                use PlannerEvent as E;
                match event {
                    E::Say(text) | E::Done(text) if quiet => {
                        let text = text.trim().to_owned();
                        if !text.is_empty() {
                            emit_now(AssistantWorkerEvent::Notice {
                                run_id,
                                task_id,
                                text,
                            });
                        }
                    }
                    E::Say(ref text) => {
                        let cleaned = text.trim().to_owned();
                        if !cleaned.is_empty() && cleaned != last_emitted {
                            said_reply = true;
                            last_emitted = cleaned.clone();
                            emit_now(AssistantWorkerEvent::Reply {
                                run_id,
                                task_id,
                                text: cleaned,
                                final_turn: true,
                            });
                        }
                    }
                    E::Done(ref text) => {
                        let cleaned = text.trim().to_owned();
                        // When the model already emitted `say "..."` in this
                        // task, skip a redundant meta-summary bubble so Recent
                        // and TTS speak the real answer once.
                        if !said_reply && !cleaned.is_empty() && cleaned != last_emitted {
                            last_emitted = cleaned.clone();
                            emit_now(AssistantWorkerEvent::Reply {
                                run_id,
                                task_id,
                                text: cleaned,
                                final_turn: true,
                            });
                        }
                    }
                    E::Reply(ref text) | E::Finished(ref text) => {
                        let cleaned = text.trim().to_owned();
                        if !cleaned.is_empty() && cleaned != last_emitted {
                            last_emitted = cleaned.clone();
                            emit_now(AssistantWorkerEvent::Reply {
                                run_id,
                                task_id,
                                text: cleaned,
                                final_turn: true,
                            });
                        }
                    }
                    E::Notice(text) => {
                        let cleaned = text.trim().to_owned();
                        if !cleaned.is_empty() {
                            emit_now(AssistantWorkerEvent::Notice {
                                run_id,
                                task_id,
                                text: cleaned,
                            });
                        }
                    }
                    E::Command(ref step) => {
                        if let Some(text) = mesa_core::assistant::in_words(step) {
                            emit_now(AssistantWorkerEvent::Step { run_id, text });
                        }
                    }
                    E::Draw(items) => {
                        if !items.is_empty() {
                            emit_now(AssistantWorkerEvent::DrawRequested { run_id, items });
                        }
                    }
                    _ => {}
                }
            };
            let skipped = part.as_ref().is_some_and(|part| part.sentence.failed());
            let work = async {
                if skipped {
                    return RunOutcome::Listening(mesa_proto::AssistantStatus::default());
                }
                run_planner(ctx, &mut state, &mut sink).await
            };
            let Some(outcome) = control::drive(work, &epoch, &playback.paused).await else {
                if cancel.is_cancelled() {
                    break;
                }
                continue;
            };
            // Flush any events that overflowed try_send before TaskCompleted.
            for ev in overflow {
                let _ = send_worker_event(&worker_tx, &cancel, ev).await;
            }
            if cancel.is_cancelled() {
                break;
            }
            if epoch.is_cancelled() {
                // The user said no, or something else, in the very moment the task ended.
                // That ends the task and not the assistant.
                continue;
            }
            let (status, summary) = outcome.end_status();
            if let Some(part) = part.filter(|_| !status.error.is_empty()) {
                part.sentence.fail();
            }
            let keeps_ready = outcome.keeps_listening();
            let summary = if summary.trim().is_empty() {
                last_emitted
            } else {
                summary
            };
            let _ = send_worker_event(
                &worker_tx,
                &cancel,
                AssistantWorkerEvent::TaskCompleted {
                    run_id,
                    task_id,
                    summary,
                    label: status.label,
                    error: status.error,
                    keeps_ready,
                    timing: state.timing.clone(),
                }
                .scoped(&epoch),
            )
            .await;
            if !keeps_ready {
                break;
            }
        }
        if let Some(background) = background {
            background.close().await;
        }
        log::info!("assistant: worker exited run={run_id}");
        // Notify the session without overwriting the published result label.
        let _ = worker_tx.try_send(AssistantWorkerEvent::WorkerExited { run_id });
    })
}

/// How often an idle assistant looks for a new screen to read ahead.
const READ_AHEAD_EVERY: std::time::Duration = std::time::Duration::from_millis(1200);
/// Longest time between two looks at a screen that reports no change.
const READ_AHEAD_STILL: std::time::Duration = std::time::Duration::from_secs(20);
/// Looks without a word from the user before it only waits to be spoken to.
const READ_AHEAD_LOOKS: u32 = 75;

/// A pause this long in the user's speech is worth answering ahead of time.
const SPEECH_PAUSE: std::time::Duration = std::time::Duration::from_millis(250);

/// While nothing is asked, let an on-phone model get ahead: read the screen, and when
/// the user pauses, work out what they have said so far. Dropping this future stops the
/// engine at once, and it keeps whatever it already read.
async fn get_ahead(
    device: &PilotPlannerDevice,
    idle: planner::Idle<'_>,
    state: &mut PlannerState,
    playback: &control::Playback,
) {
    let mut speech = playback.speech.subscribe();
    let mut answered = String::new();
    let mut looks = 0;
    loop {
        state.read_ahead(&idle).await;
        // Without a fast reader, looking around costs seconds of shell work.
        let slow = !device.reads_quickly();
        let resting = slow || looks >= READ_AHEAD_LOOKS;
        let quick_again = async {
            while !device.reads_quickly() {
                tokio::time::sleep(READ_AHEAD_EVERY).await;
            }
        };
        let next_look = async {
            tokio::time::sleep(READ_AHEAD_EVERY).await;
            // A screen that stays the same does not have to be read again.
            device.next_change(READ_AHEAD_STILL).await;
        };
        tokio::select! {
            () = playback.heard.notified() => looks = 0,
            words = pause_in(&mut speech, &answered) => {
                // More speech makes this reply useless, so stop at the next word.
                let thought = tokio::select! {
                    () = state.think_ahead(&idle, &words) => true,
                    _ = speech.changed() => false,
                };
                if thought {
                    state.open_early(&idle, &words).await;
                }
                answered = words;
            }
            () = next_look, if !resting => looks += 1,
            () = quick_again, if slow => {}
        }
    }
}

/// Wait until the user pauses after at least two words that were not answered yet.
async fn pause_in(speech: &mut tokio::sync::watch::Receiver<String>, answered: &str) -> String {
    loop {
        let words = speech.borrow_and_update().trim().to_owned();
        let changed = if words != answered && words.contains(' ') {
            match tokio::time::timeout(SPEECH_PAUSE, speech.changed()).await {
                Err(_) => return words,
                Ok(changed) => changed,
            }
        } else {
            speech.changed().await
        };
        if changed.is_err() {
            // The run is over. Its worker ends by itself.
            std::future::pending::<()>().await;
        }
    }
}

/// Wait until a task exists: the initial prompt, or the next task on `task_rx`.
///
/// Returns `None` when the run is cancelled or the task sender closes.
pub async fn wait_for_task(
    cancel: &tokio_util::sync::CancellationToken,
    task_rx: &mut tokio::sync::mpsc::Receiver<control::Task>,
    initial: Option<control::Task>,
) -> Option<control::Task> {
    if let Some(task) = initial {
        let trimmed = task.trim().to_owned();
        if !trimmed.is_empty() {
            return Some(control::Task(trimmed, task.1, task.2));
        }
    }
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            next = task_rx.recv() => match next {
                Some(text) => {
                    let trimmed = text.trim().to_owned();
                    if !trimmed.is_empty() {
                        return Some(control::Task(trimmed, text.1, text.2));
                    }
                }
                None => return None,
            }
        }
    }
}
