//! Task 10A.1: the actor loop under a paused clock.
//!
//! These tests run [`Session::drive`], the post-initialization loop that
//! [`Session::run`] also runs, so every timer, guard, reset and dispatch here
//! is the production code. Only the cold-start probes are bypassed. Time is
//! paused, so a simulated minute costs no wall-clock time. Nothing reaches a
//! provider request or a device: the writer thread drops every database command
//! without replying, and no generation task is spawned. The one exception is
//! the quiet open shell test, which runs a local `/bin/sh` on real time and
//! stops it before it returns.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AckCredits, ClientBody, ClientFrame, DaemonBody,
    MessageRole, MessageStatus, TableRunStatus, TableRunSummary, TableSeatDelta, TableSeatRef,
    TableSeatStatus, TableSeatSummary, ToolCallDelta, SHELL_STREAM_ID,
};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::table_ops::{TableContext, TablePhase};
use super::{LiveGen, LoopProbe, Session, SessionCmd};
use crate::config::{
    CHAT_TICK, HOST_EVENT_PILOT_ACTIVE, PTY_CREDIT_WINDOW, PTY_MAX_CHUNK, PTY_REPLAY_TAIL,
    PTY_RING_CAPACITY, PTY_TICK,
};
use crate::conv_writer::ConvCmd;
use crate::generation::{GenEvent, GenEventKind};
use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use crate::pilot::{PilotService, AUTO_RETURN_TIMEOUT};
use crate::shared::Shared;
use crate::shell::ShellLauncher;
use crate::transport::RecordingTransport;
use crate::writer::WriterCmd;

/// Stream id the tests use for every PTY frame.
const STREAM: u32 = 9;
/// Chat-cadence steps in one simulated minute (1 819 x 33 ms, about 60 s).
const MINUTE_STEPS: u32 = 1_819;
/// Yields after each step: enough for the actor to finish its current arm.
const QUIESCE_YIELDS: usize = 64;
/// Checks in `settle_until` before the test reports a stuck actor.
const SETTLE_LIMIT: usize = 20_000;
/// Credit window in bytes, as `usize`.
const WINDOW: usize = PTY_CREDIT_WINDOW as usize;
/// Four full chunks: what one drain sends at most.
const QUAD: usize = 4 * PTY_MAX_CHUNK;
/// The Table run every seat in these tests belongs to.
const RUN: &str = "run-1";
/// Every way a generation can end. Its live tail must survive each one.
const ENDINGS: [(MessageStatus, Option<&str>); 3] = [
    (MessageStatus::Complete, None),
    (MessageStatus::Error, Some("boom")),
    (MessageStatus::Cancelled, None),
];

/// What the writer thread keeps. Every other command is dropped unanswered,
/// so the actor takes its failure path and never waits on the database.
#[derive(Default)]
struct Writes {
    progress: AtomicU64,
    seats: Mutex<Vec<(String, String)>>,
    /// User turns that reached the database: every turn start writes one.
    user_turns: AtomicU64,
}

fn spawn_writer(writes: Arc<Writes>) -> std_mpsc::Sender<WriterCmd> {
    let (tx, rx) = std_mpsc::channel::<WriterCmd>();
    std::thread::spawn(move || {
        while let Ok(cmd) = rx.recv() {
            let WriterCmd::Conv(cmd) = cmd else {
                continue;
            };
            match *cmd {
                ConvCmd::MessageProgress { .. } => {
                    writes.progress.fetch_add(1, Ordering::SeqCst);
                }
                ConvCmd::UpsertTableSeat { seat } => {
                    if let Ok(mut seats) = writes.seats.lock() {
                        seats.push((seat.id, seat.content));
                    }
                }
                ConvCmd::InsertMessage(message) if message.role == MessageRole::User => {
                    writes.user_turns.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
    });
    tx
}

/// One session under test. The loop runs on a spawned task. Observations come
/// from the outbound frames it emits and from the probe counters it bumps.
struct Rig {
    probe: Arc<LoopProbe>,
    writes: Arc<Writes>,
    shared: Arc<Shared>,
    transport: Arc<RecordingTransport>,
    cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    inbound_tx: mpsc::Sender<Vec<u8>>,
    gen_tx: mpsc::UnboundedSender<GenEvent>,
    outbound: mpsc::Receiver<Vec<u8>>,
    frames: Vec<DaemonBody>,
    task: JoinHandle<()>,
    _data: TempDir,
}

impl Rig {
    /// Build a session, let `setup` seed its state, then start the loop.
    fn start(setup: impl FnOnce(&mut Session)) -> Self {
        let data = tempfile::tempdir().expect("tempdir");
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::new(transport.clone(), data.path().to_path_buf()));
        Self::boot(data, shared, transport, setup)
    }

    /// Like [`Self::start`], with the Pilot service `make_pilot` builds under
    /// the rig's own data directory.
    fn start_with_pilot(
        make_pilot: impl FnOnce(&Path) -> Arc<PilotService>,
        setup: impl FnOnce(&mut Session),
    ) -> Self {
        let data = tempfile::tempdir().expect("tempdir");
        let pilot = make_pilot(data.path());
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::with_pilot(
            transport.clone(),
            data.path().to_path_buf(),
            pilot,
        ));
        Self::boot(data, shared, transport, setup)
    }

    fn boot(
        data: TempDir,
        shared: Arc<Shared>,
        transport: Arc<RecordingTransport>,
        setup: impl FnOnce(&mut Session),
    ) -> Self {
        let writes = Arc::new(Writes::default());
        let writer_tx = spawn_writer(Arc::clone(&writes));
        let (outbound_tx, outbound) = mpsc::channel(4096);
        let mut session = Session::new(Arc::clone(&shared), writer_tx, outbound_tx);
        setup(&mut session);
        let probe = Arc::clone(&session.probe);
        let gen_tx = session.gen_tx.clone();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (inbound_tx, inbound_rx) = mpsc::channel(256);
        let task = tokio::spawn(async move {
            session.drive(cmd_rx, inbound_rx).await;
        });
        Self {
            probe,
            writes,
            shared,
            transport,
            cmd_tx,
            inbound_tx,
            gen_tx,
            outbound,
            frames: Vec::new(),
            task,
            _data: data,
        }
    }

    /// Stop the loop. Aborting is deliberate: a shutdown would finalize the
    /// seats these tests leave running, and a settled Table run can spawn a
    /// Chair generation.
    fn stop(self) {
        self.task.abort();
    }

    /// Close the inbound channel while the control sender stays live. The
    /// replacement sender's receiver is dropped at once, so it is never used.
    fn close_inbound(&mut self) {
        self.inbound_tx = mpsc::channel(1).0;
    }

    /// Wait, bounded by `SETTLE_LIMIT`, for the loop to exit on its own (it
    /// is never aborted here). A panic inside the loop fails the test.
    async fn await_exit(&mut self) {
        self.settle_until(|rig| rig.task.is_finished()).await;
        (&mut self.task).await.expect("the actor loop panicked");
    }

    /// Pilot active edges the host has seen, in order: `1` when the first
    /// keep-alive starts, `0` when the last one ends.
    fn pilot_edges(&self) -> Vec<u32> {
        self.transport
            .host_events()
            .into_iter()
            .filter(|(kind, _)| *kind == HOST_EVENT_PILOT_ACTIVE)
            .map(|(_, value)| value)
            .collect()
    }

    /// Let the actor run through its pending arms. The clock does not move.
    async fn quiesce(&mut self) {
        for _ in 0..QUIESCE_YIELDS {
            tokio::task::yield_now().await;
        }
        self.pump();
    }

    /// Move the paused clock by `by`, then let the actor observe the step.
    async fn step(&mut self, by: Duration) {
        tokio::time::advance(by).await;
        self.quiesce().await;
    }

    /// One simulated second of chat-cadence steps, during which the PTY arm
    /// is expected to stay quiet.
    async fn idle_second(&mut self) {
        for _ in 0..30 {
            self.step(CHAT_TICK).await;
        }
    }

    /// Wait until `ready` holds. Yields and pauses briefly so the writer
    /// thread can answer any reply the actor is blocked on.
    async fn settle_until(&mut self, mut ready: impl FnMut(&Rig) -> bool) {
        for _ in 0..SETTLE_LIMIT {
            self.quiesce().await;
            if ready(&*self) {
                return;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        panic!("the actor did not reach the expected state");
    }

    /// Send one client frame through the inbound path, fenced by the epoch.
    async fn send(&mut self, body: ClientBody) {
        let frame = ClientFrame {
            client_epoch: self.shared.current_epoch(),
            seq: 0,
            body,
        };
        let bytes = encode_client_frame(&frame).expect("client frame encodes");
        self.inbound_tx.send(bytes).await.expect("open");
        self.quiesce().await;
    }

    /// Emit one generation event, as a spawned generation task would.
    fn gen_event(&self, message_id: &str, generation_id: u64, kind: GenEventKind) {
        let event = GenEvent {
            message_id: message_id.to_owned(),
            generation_id,
            kind,
        };
        self.gen_tx.send(event).expect("open");
    }

    /// Decode every frame emitted since the last call.
    fn pump(&mut self) {
        while let Ok(bytes) = self.outbound.try_recv() {
            let frame = decode_daemon_frame(&bytes).expect("daemon frame decodes");
            self.frames.push(frame.body);
        }
    }

    fn chat_ticks(&self) -> u64 {
        self.probe.chat_ticks.load(Ordering::SeqCst)
    }

    fn pty_ticks(&self) -> u64 {
        self.probe.pty_ticks.load(Ordering::SeqCst)
    }

    fn seat_builds(&self) -> u64 {
        self.probe.seat_map_builds.load(Ordering::SeqCst)
    }

    fn progress(&self) -> u64 {
        self.writes.progress.load(Ordering::SeqCst)
    }

    /// User turns written so far. A turn that starts writes its user row.
    fn user_starts(&self) -> u64 {
        self.writes.user_turns.load(Ordering::SeqCst)
    }

    /// Persisted `(seat id, content)` rows, in write order.
    fn persisted_seats(&self) -> Vec<(String, String)> {
        self.writes.seats.lock().expect("writes").clone()
    }
}

/// Chat-cadence steps covering one simulated minute, with a checkpoint every
/// second. A checkpoint that sees no new chat tick fails the test.
async fn simulate_minute(rig: &mut Rig) {
    let mut checkpoint = rig.chat_ticks();
    for step in 1..=MINUTE_STEPS {
        rig.step(CHAT_TICK).await;
        if step % 30 == 0 {
            assert!(rig.chat_ticks() > checkpoint, "chat ticks stalled");
            checkpoint = rig.chat_ticks();
        }
    }
}

/// Bytes of every `PtyChunk` in `frames`, one entry per frame in order.
fn pty_chunks(frames: &[DaemonBody]) -> Vec<Vec<u8>> {
    let mut chunks = Vec::new();
    for body in frames {
        if let DaemonBody::PtyChunk(chunk) = body {
            chunks.push(chunk.data.clone());
        }
    }
    chunks
}

fn pty_bytes(frames: &[DaemonBody]) -> usize {
    pty_chunks(frames).iter().map(Vec::len).sum()
}

/// Every `TableSeatDelta` in `frames`, in arrival order.
fn seat_deltas(frames: &[DaemonBody]) -> Vec<&TableSeatDelta> {
    let mut deltas = Vec::new();
    for body in frames {
        if let DaemonBody::TableSeatDelta(delta) = body {
            deltas.push(delta);
        }
    }
    deltas
}

/// The one `TableSeatDelta` for `seat_id`. Panics when there is none.
fn seat_frame(frames: &[DaemonBody], seat_id: &str) -> TableSeatDelta {
    let found = seat_deltas(frames)
        .into_iter()
        .find(|delta| delta.seat_id == seat_id);
    found.cloned().expect("seat frame")
}

/// Concatenated `text_delta` of every `StreamDelta` for one message.
fn stream_text(frames: &[DaemonBody], message_id: &str) -> String {
    let mut text = String::new();
    for body in frames {
        if let DaemonBody::StreamDelta(delta) = body {
            if delta.message_id == message_id {
                text.push_str(&delta.text_delta);
            }
        }
    }
    text
}

/// The status of the first `StreamFinished`, when one has been emitted.
fn stream_finished(frames: &[DaemonBody]) -> Option<MessageStatus> {
    frames.iter().find_map(|body| match body {
        DaemonBody::StreamFinished(done) => Some(done.status),
        _ => None,
    })
}

/// A chat turn is settled once its `StreamFinished` has been emitted.
fn chat_settled(rig: &Rig) -> bool {
    stream_finished(&rig.frames).is_some()
}

/// Whether the run has been announced again (`TableRunUpdated`).
fn run_announced(rig: &Rig) -> bool {
    rig.frames
        .iter()
        .any(|body| matches!(body, DaemonBody::TableRunUpdated(_)))
}

/// A seat is settled once its row is persisted and the run was announced.
fn seat_settled(rig: &Rig) -> bool {
    let persisted = rig.persisted_seats().iter().any(|(id, _)| id == "seat-a");
    persisted && run_announced(rig)
}

fn delta(text: &str) -> GenEventKind {
    GenEventKind::Delta {
        text: text.to_owned(),
        thinking: String::new(),
    }
}

fn tool(id: &str, name: &str, arguments: &str) -> GenEventKind {
    GenEventKind::ToolCall(ToolCallDelta {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments: arguments.to_owned(),
        result: None,
        failed: false,
    })
}

fn finished(status: MessageStatus, error: Option<&str>) -> GenEventKind {
    GenEventKind::Finished {
        status,
        error_text: error.map(str::to_owned),
    }
}

fn ack(bytes: u32) -> ClientBody {
    ClientBody::AckCredits(AckCredits {
        stream_id: STREAM,
        bytes,
    })
}

fn live_gen(generation_id: u64, session_id: &str, table_run: Option<&str>) -> LiveGen {
    LiveGen {
        generation_id,
        session_id: session_id.to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "model".to_owned(),
        prompt_hint: String::new(),
        checkpoint: None,
        target: None,
        section_run_id: None,
        section_attempt: 0,
        table_run_id: table_run.map(str::to_owned),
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
        token: CancellationToken::new(),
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

fn seat(id: &str, seat_index: u32, label: &str) -> TableSeatSummary {
    TableSeatSummary {
        id: id.to_owned(),
        run_id: RUN.to_owned(),
        session_id: "s-table".to_owned(),
        seat_index,
        label: label.to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "model".to_owned(),
        round: 1,
        status: TableSeatStatus::Running,
        ..TableSeatSummary::default()
    }
}

/// A Table run with two live seats, `seat-a` and `seat-b`, and a Chair id,
/// registered as `start_table_run` leaves them. `seat-b` stays live in every
/// test, so the run never settles and no Chair generation is spawned.
fn seed_table(session: &mut Session) {
    let run = TableRunSummary {
        id: RUN.to_owned(),
        session_id: "s-table".to_owned(),
        status: TableRunStatus::Running,
        seats: vec![seat("seat-a", 0, "Seat 1"), seat("seat-b", 1, "Seat 2")],
        ..TableRunSummary::default()
    };
    session.table.runs.insert(RUN.to_owned(), run);
    let context = TableContext {
        session_id: "s-table".to_owned(),
        prompt: "question".to_owned(),
        chair: TableSeatRef::default(),
        read_only_ctx: false,
        cross_critique: false,
        phase: TablePhase::Round1,
        r1_answers: Vec::new(),
        chair_gen_id: Some("chair-1".to_owned()),
    };
    session.table.contexts.insert(RUN.to_owned(), context);
    session
        .gens
        .insert("seat-a".to_owned(), live_gen(2, "s-table", Some(RUN)));
    session
        .gens
        .insert("seat-b".to_owned(), live_gen(3, "s-table", Some(RUN)));
}

#[tokio::test(start_paused = true)]
async fn no_shell_sleeps_through_a_simulated_minute() {
    let mut rig = Rig::start(|_| {});
    rig.quiesce().await;
    simulate_minute(&mut rig).await;
    assert!(rig.chat_ticks() >= 1_800, "too few chat ticks");
    assert_eq!(rig.pty_ticks(), 0, "PTY timer fired while idle");
    assert_eq!(rig.seat_builds(), 0, "seat map built without seats");
    assert_eq!(pty_bytes(&rig.frames), 0, "bytes sent while idle");
    rig.stop();
}

#[tokio::test(start_paused = true)]
async fn synthetic_flood_wakes_the_pty_timer_and_stop_returns_it_to_sleep() {
    let mut rig = Rig::start(|_| {});
    rig.quiesce().await;
    let start = ClientBody::StartPtyFlood { stream_id: STREAM };
    rig.send(start).await;
    for _ in 0..4 {
        rig.step(PTY_TICK).await;
    }
    // Positive control: a running flood ticks, and four ticks fill the window.
    assert_eq!(rig.pty_ticks(), 4, "a running flood must tick");
    assert_eq!(pty_bytes(&rig.frames), WINDOW, "window not filled");
    rig.send(ClientBody::StopFlood).await;
    rig.send(ack(PTY_CREDIT_WINDOW)).await;
    let parked = rig.pty_ticks();
    simulate_minute(&mut rig).await;
    assert_eq!(rig.pty_ticks(), parked, "a drained, stopped stream polled");
    rig.stop();
}

#[tokio::test(start_paused = true)]
async fn stalled_backlog_parks_and_resumes_on_ack_without_a_catch_up_tick() {
    let mut rig = Rig::start(|_| {});
    rig.quiesce().await;
    let start = ClientBody::StartPtyFlood { stream_id: STREAM };
    rig.send(start).await;
    // Four ticks spend the credit window. Eight more fill the 256 KiB ring.
    for _ in 0..12 {
        rig.step(PTY_TICK).await;
    }
    assert_eq!(rig.pty_ticks(), 12, "a full ring must park the timer");
    assert_eq!(pty_bytes(&rig.frames), WINDOW, "window not spent");
    rig.idle_second().await;
    assert_eq!(rig.pty_ticks(), 12, "a zero-credit backlog polled");

    rig.send(ClientBody::StopFlood).await;
    rig.send(ack(PTY_CREDIT_WINDOW)).await;
    // The ACK's own handler drains four chunks before any tick is due.
    assert_eq!(pty_bytes(&rig.frames), WINDOW + QUAD, "ACK did not drain");
    assert_eq!(rig.pty_ticks(), 12, "the ACK drain ticked");
    // The re-armed timer waits one full period: no stale catch-up tick.
    rig.step(Duration::from_millis(3)).await;
    assert_eq!(rig.pty_ticks(), 12, "a catch-up tick fired early");
    rig.step(Duration::from_millis(1)).await;
    assert_eq!(rig.pty_ticks(), 13, "the armed tick is one period out");
    assert_eq!(pty_bytes(&rig.frames), WINDOW + 2 * QUAD, "tick drain");

    rig.idle_second().await;
    assert_eq!(rig.pty_ticks(), 13, "zero credits must sleep again");
    rig.send(ack(PTY_CREDIT_WINDOW)).await;
    assert_eq!(pty_bytes(&rig.frames), WINDOW + 3 * QUAD, "second ACK");
    rig.step(PTY_TICK).await;
    assert_eq!(rig.pty_ticks(), 14, "the last backlog tick");
    // Every byte is sent exactly once: the window plus the whole ring.
    assert_eq!(pty_bytes(&rig.frames), WINDOW + PTY_RING_CAPACITY);
    rig.idle_second().await;
    assert_eq!(rig.pty_ticks(), 14, "an empty backlog must sleep");
    let chunks = pty_chunks(&rig.frames);
    let capped = chunks.iter().all(|c| c.len() <= PTY_MAX_CHUNK);
    assert!(capped, "a chunk exceeded the cap");
    rig.stop();
}

#[tokio::test(start_paused = true)]
async fn reattach_replays_the_sent_tail_then_resumes_pending_output() {
    let mut rig = Rig::start(|_| {});
    rig.quiesce().await;
    let start = ClientBody::StartPtyFlood { stream_id: STREAM };
    rig.send(start).await;
    // Nine ticks: 128 KiB sent, then the oldest sent bytes are evicted to
    // make room. 160 KiB stays unsent behind zero credits.
    for _ in 0..9 {
        rig.step(PTY_TICK).await;
    }
    rig.send(ClientBody::StopFlood).await;
    let sent = pty_chunks(&rig.frames).concat();
    assert_eq!(sent.len(), WINDOW, "window not spent before reattach");

    let mark = rig.frames.len();
    let reattach = SessionCmd::Reattach { epoch: 1 };
    rig.cmd_tx.send(reattach).expect("open");
    let replayed = |r: &Rig| pty_chunks(&r.frames[mark..]).len() == 1;
    rig.settle_until(replayed).await;
    // The replay is the bounded tail of sent history, never pending bytes.
    let replay = pty_chunks(&rig.frames[mark..]);
    assert_eq!(replay.len(), 1, "reattach sends only the replay frame");
    let tail = sent[WINDOW - PTY_REPLAY_TAIL..].to_vec();
    assert_eq!(replay[0], tail, "replay is not the sent tail");

    // The pending backlog resumes on the next tick, as new output.
    rig.step(PTY_TICK).await;
    let fresh = pty_chunks(&rig.frames[mark..]);
    assert_eq!(fresh.len(), 5, "replay plus four new chunks");
    let new_bytes: usize = fresh[1..].iter().map(Vec::len).sum();
    assert_eq!(new_bytes, QUAD, "new output after the replay");
    rig.idle_second().await;
    assert_eq!(rig.pty_ticks(), 10, "spent credits must sleep");
    rig.stop();
}

#[tokio::test(start_paused = true)]
async fn chat_and_seat_output_interleave_with_labels_and_one_final_progress() {
    let mut rig = Rig::start(|session| {
        session
            .gens
            .insert("m-chat".to_owned(), live_gen(1, "s-chat", None));
        seed_table(session);
        session
            .gens
            .insert("chair-1".to_owned(), live_gen(4, "s-table", Some(RUN)));
    });
    rig.quiesce().await;

    // Ordinary chat alone needs no seat map.
    rig.gen_event("m-chat", 1, delta("Hello "));
    rig.gen_event("m-chat", 1, delta("world"));
    rig.quiesce().await;
    rig.step(CHAT_TICK).await;
    assert_eq!(stream_text(&rig.frames, "m-chat"), "Hello world");
    assert_eq!(rig.seat_builds(), 0, "chat alone built a seat map");

    // Seat and Chair output with a tool line between the text.
    rig.gen_event("seat-a", 2, delta("Alpha "));
    rig.gen_event("chair-1", 4, delta("Synth"));
    let call = tool("t1", "Bash", r#"{"command":"ls -la"}"#);
    rig.gen_event("seat-a", 2, call);
    rig.gen_event("seat-a", 2, delta("beta"));
    rig.gen_event("m-chat", 1, delta("more"));
    rig.quiesce().await;
    rig.step(CHAT_TICK).await;

    let seat_a = seat_frame(&rig.frames, "seat-a");
    assert_eq!(seat_a.run_id, RUN);
    assert_eq!(seat_a.label, "Seat 1");
    assert_eq!(seat_a.seat_index, 0);
    assert_eq!(seat_a.round, 1);
    // Text after a tool call starts a new paragraph (`paragraph_break`).
    assert_eq!(seat_a.text_delta, "Alpha \n\nbeta", "seat text lost order");
    assert_eq!(seat_a.thinking_delta, "\n▸ Bash: ls -la\n", "tool line");
    let chair = seat_frame(&rig.frames, "chair-1");
    assert_eq!(chair.label, "Chair");
    assert_eq!(chair.round, 3);
    assert_eq!(chair.seat_index, 2);
    assert_eq!(chair.text_delta, "Synth");
    assert_eq!(seat_deltas(&rig.frames).len(), 2, "extra seat frames");
    assert_eq!(rig.seat_builds(), 1, "one flush, one seat map");
    assert_eq!(stream_text(&rig.frames, "m-chat"), "Hello worldmore");

    // No more input: one checkpoint after the last chat delta, then silence.
    for _ in 0..40 {
        rig.step(CHAT_TICK).await;
    }
    assert_eq!(rig.progress(), 1, "one checkpoint after the last delta");
    for _ in 0..5 {
        rig.idle_second().await;
    }
    assert_eq!(rig.progress(), 1, "checkpoints without input");
    assert_eq!(rig.seat_builds(), 1, "idle seats built a map");
    rig.stop();
}

#[tokio::test(start_paused = true)]
async fn seat_tail_is_delivered_before_settlement_for_every_ending() {
    for (status, error) in ENDINGS {
        let mut rig = Rig::start(seed_table);
        rig.quiesce().await;
        // Every event lands before the next 33 ms tick, so no flush runs first.
        rig.gen_event("seat-a", 2, delta("tail"));
        let read = tool("t2", "Read", r#"{"file_path":"/a.rs"}"#);
        rig.gen_event("seat-a", 2, read);
        rig.gen_event("seat-a", 2, finished(status, error));
        rig.settle_until(seat_settled).await;

        let tail = seat_frame(&rig.frames, "seat-a");
        assert_eq!(tail.text_delta, "tail", "live tail missing");
        // The tool line is the same sanitized label a 33 ms flush would send.
        assert_eq!(tail.thinking_delta, "\n▸ Read: /a.rs\n", "tool line");
        assert!(!tail.thinking_delta.contains('{'), "raw arguments shown");
        assert_eq!(seat_deltas(&rig.frames).len(), 1, "tail sent twice");
        let tail_at = rig
            .frames
            .iter()
            .position(|body| matches!(body, DaemonBody::TableSeatDelta(_)));
        let run_at = rig
            .frames
            .iter()
            .position(|body| matches!(body, DaemonBody::TableRunUpdated(_)));
        assert!(tail_at < run_at, "tail arrived after settlement");
        let saved = vec![("seat-a".to_owned(), "tail".to_owned())];
        assert_eq!(rig.persisted_seats(), saved, "saved answer changed");
        rig.stop();
    }
}

#[tokio::test(start_paused = true)]
async fn chair_tail_precedes_the_run_update_for_every_ending() {
    for (status, error) in ENDINGS {
        let mut rig = Rig::start(|session| {
            seed_table(session);
            session
                .gens
                .insert("chair-1".to_owned(), live_gen(4, "s-table", Some(RUN)));
        });
        rig.quiesce().await;
        rig.gen_event("chair-1", 4, delta("verdict"));
        rig.gen_event("chair-1", 4, finished(status, error));
        rig.settle_until(run_announced).await;

        let chair = seat_frame(&rig.frames, "chair-1");
        assert_eq!(chair.text_delta, "verdict", "chair tail missing");
        assert_eq!(chair.label, "Chair");
        assert_eq!(chair.round, 3);
        assert_eq!(seat_deltas(&rig.frames).len(), 1, "chair tail sent twice");
        let tail_at = rig
            .frames
            .iter()
            .position(|body| matches!(body, DaemonBody::TableSeatDelta(_)));
        let run_at = rig
            .frames
            .iter()
            .position(|body| matches!(body, DaemonBody::TableRunUpdated(_)));
        assert!(tail_at < run_at, "chair tail arrived after the run update");
        rig.stop();
    }
}

/// A `rish` runner whose command waits until the test opens its gate, so one
/// return to Mesa stays in flight for as long as the test needs. Nothing
/// touches a device: the runner only records what reached it. It honours
/// cancellation, so a teardown or Stop that cancels the return's call is
/// observable here as [`Self::cancelled`].
pub(super) struct GateRunner {
    entered: AtomicBool,
    calls: AtomicU32,
    cancelled: AtomicBool,
    /// Whether an opened gate fails the command instead of succeeding.
    fail_on_release: bool,
    gate: watch::Receiver<bool>,
}

impl GateRunner {
    /// A closed gate and the sender that opens it. Dropping the sender also
    /// releases a waiting command, so a failing test can never hang on it.
    pub(super) fn closed() -> (watch::Sender<bool>, Arc<Self>) {
        Self::with_outcome(false)
    }

    /// Like [`Self::closed`], but the opened gate fails the command: a worker
    /// error that still has to release its hold.
    pub(super) fn closed_failing() -> (watch::Sender<bool>, Arc<Self>) {
        Self::with_outcome(true)
    }

    fn with_outcome(fail_on_release: bool) -> (watch::Sender<bool>, Arc<Self>) {
        let (open, gate) = watch::channel(false);
        let runner = Self {
            entered: AtomicBool::new(false),
            calls: AtomicU32::new(0),
            cancelled: AtomicBool::new(false),
            fail_on_release,
            gate,
        };
        (open, Arc::new(runner))
    }

    /// Whether a command has reached the runner.
    pub(super) fn entered(&self) -> bool {
        self.entered.load(Ordering::SeqCst)
    }

    /// How many commands reached the runner.
    pub(super) fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }

    /// Whether a waiting command was released by cancellation, not the gate.
    pub(super) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl RishRunner for GateRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.entered.store(true, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut gate = self.gate.clone();
            tokio::select! {
                _ = cancel.cancelled() => {
                    self.cancelled.store(true, Ordering::SeqCst);
                    Err("the return was cancelled".to_owned())
                }
                _ = gate.wait_for(|open| *open) => {
                    if self.fail_on_release {
                        Err("rish refused the return".to_owned())
                    } else {
                        Ok(RishOutput {
                            code: 0,
                            stdout: b"returned".to_vec(),
                            stderr: String::new(),
                        })
                    }
                }
            }
        })
    }
}

/// A Shizuku status the Pilot service reports as connected.
pub(super) fn connected_shizuku() -> mesa_proto::ShizukuStatus {
    mesa_proto::ShizukuStatus {
        state: mesa_proto::ShizukuState::Connected,
        uid: 2000,
        message: String::new(),
        rish_path: String::new(),
        dex_path: String::new(),
    }
}

/// A Pilot service under `dir` that reports Shizuku connected and whose `rish`
/// commands run through `runner`.
fn connected_pilot(dir: &Path, runner: Arc<GateRunner>) -> Arc<PilotService> {
    let pilot = PilotService::with_runner(dir, DEFAULT_APP_ID, runner);
    pilot.set_status(connected_shizuku());
    Arc::new(pilot)
}

/// Health probes answered so far.
fn health_frames(frames: &[DaemonBody]) -> usize {
    frames
        .iter()
        .filter(|body| matches!(body, DaemonBody::ProcHealth(_)))
        .count()
}

/// Whether `message_id`'s terminal `StreamFinished` has been emitted.
fn stream_done(frames: &[DaemonBody], message_id: &str) -> bool {
    frames.iter().any(
        |body| matches!(body, DaemonBody::StreamFinished(done) if done.message_id == message_id),
    )
}

/// A turn that left Mesa finishes while its return to Mesa is held open on a
/// gated runner. The actor must keep serving: a command, another chat's
/// delta and its terminal frame all land before the return is released.
/// Before the return moved off the actor, finalize awaited it inline, so none
/// of these was handled until the gate opened.
#[tokio::test(start_paused = true)]
async fn a_held_return_to_mesa_leaves_the_actor_answering_other_work() {
    let (open, runner) = GateRunner::closed();
    let observed = Arc::clone(&runner);
    let mut rig = Rig::start_with_pilot(
        |dir| {
            let pilot = PilotService::with_runner(dir, DEFAULT_APP_ID, runner);
            pilot.set_status(connected_shizuku());
            Arc::new(pilot)
        },
        |session| {
            let _ = session.insert_live_gen("msg-1", "s-chat", "anthropic", "model");
            let _ = session.insert_live_gen("msg-2", "s-other", "anthropic", "model");
            if let Some(gen) = session.gens.get_mut("msg-1") {
                gen.pilot_left_mesa = true;
            }
            seed_table(session);
        },
    );

    // The first chat finishes with a return owed, so its command starts.
    rig.gen_event("msg-1", 1, finished(MessageStatus::Complete, None));
    rig.settle_until(|_| observed.entered()).await;

    // The actor answers a health probe while the return is held.
    let probes = health_frames(&rig.frames);
    assert!(rig.cmd_tx.send(SessionCmd::HealthNow).is_ok());
    rig.quiesce().await;
    assert!(
        health_frames(&rig.frames) > probes,
        "the actor did not answer a health probe while a return to Mesa was held"
    );

    // Another live chat streams and finishes behind the held return.
    rig.gen_event("msg-2", 2, delta("tail"));
    rig.step(CHAT_TICK).await;
    assert!(
        stream_text(&rig.frames, "msg-2").contains("tail"),
        "the other chat did not stream while the return was held"
    );
    rig.gen_event("msg-2", 2, finished(MessageStatus::Complete, None));
    rig.quiesce().await;
    assert!(
        stream_done(&rig.frames, "msg-2"),
        "the other chat did not reach its terminal frame"
    );
    assert!(
        rig.shared.pilot().is_stoppable(),
        "the return finished before the gate opened"
    );

    // Another session's Table seat streams while the return is still held.
    rig.gen_event("seat-a", 2, delta("seat words"));
    rig.step(CHAT_TICK).await;
    assert_eq!(
        seat_frame(&rig.frames, "seat-a").text_delta,
        "seat words",
        "the table seat did not stream while the return was held"
    );

    // An inbound ACK releases PTY bytes while the return is still held: twelve
    // ticks spend the credit window and fill the ring, and the ACK sends the next
    // chunks at once.
    rig.send(ClientBody::StartPtyFlood { stream_id: STREAM })
        .await;
    for _ in 0..12 {
        rig.step(PTY_TICK).await;
    }
    let spent = pty_bytes(&rig.frames);
    assert_eq!(spent, WINDOW, "the credit window was not spent");
    rig.send(ack(PTY_CREDIT_WINDOW)).await;
    assert!(
        pty_bytes(&rig.frames) > spent,
        "the ACK released no PTY bytes while the return was held"
    );
    assert!(
        observed.entered() && rig.shared.pilot().is_stoppable(),
        "the return finished during the ACK"
    );
    rig.send(ClientBody::StopFlood).await;

    // Opening the gate completes the return and the actor applies it.
    assert!(open.send(true).is_ok());
    rig.settle_until(|held| !held.shared.pilot().is_stoppable())
        .await;
    rig.quiesce().await;
    rig.stop();
}

#[tokio::test(start_paused = true)]
async fn chat_tail_precedes_stream_finished_for_every_ending() {
    for (status, error) in ENDINGS {
        let mut rig = Rig::start(|session| {
            session
                .gens
                .insert("m-chat".to_owned(), live_gen(1, "s-chat", None));
        });
        rig.quiesce().await;
        rig.gen_event("m-chat", 1, delta("tail"));
        rig.gen_event("m-chat", 1, finished(status, error));
        rig.settle_until(chat_settled).await;

        assert_eq!(stream_text(&rig.frames, "m-chat"), "tail", "tail once");
        let tail_at = rig
            .frames
            .iter()
            .position(|body| matches!(body, DaemonBody::StreamDelta(_)));
        let done_at = rig
            .frames
            .iter()
            .position(|body| matches!(body, DaemonBody::StreamFinished(_)));
        assert!(tail_at < done_at, "tail arrived after StreamFinished");
        assert_eq!(stream_finished(&rig.frames), Some(status), "ending");
        rig.stop();
    }
}

/// Seeds one chat turn that left Mesa, so finishing it owes a return.
fn left_mesa_chat(session: &mut Session) {
    let _ = session.insert_live_gen("msg-1", "s-chat", "anthropic", "model");
    if let Some(gen) = session.gens.get_mut("msg-1") {
        gen.pilot_left_mesa = true;
    }
}

/// Deleting the chat detaches its held return. The return keeps running and
/// keeps its slot, then shutdown cancels it once and balances the host edges.
#[tokio::test(start_paused = true)]
async fn deleting_a_chat_with_a_held_return_then_shutdown_cancels_it_once() {
    let (_open, runner) = GateRunner::closed();
    let mut rig = Rig::start_with_pilot(
        |dir| connected_pilot(dir, Arc::clone(&runner)),
        left_mesa_chat,
    );
    rig.gen_event("msg-1", 1, finished(MessageStatus::Complete, None));
    rig.settle_until(|_| runner.entered()).await;
    assert_eq!(
        rig.pilot_edges(),
        vec![1],
        "the held return must keep the host active",
    );

    rig.send(ClientBody::DeleteSession {
        session_id: "s-chat".to_owned(),
    })
    .await;
    assert!(
        rig.shared.pilot().is_stoppable(),
        "deleting the chat lost the return's registration"
    );
    assert_eq!(
        rig.pilot_edges(),
        vec![1],
        "deleting the chat released the slot early",
    );

    rig.cmd_tx.send(SessionCmd::Shutdown).expect("open");
    rig.await_exit().await;
    assert!(
        runner.cancelled(),
        "shutdown did not cancel the detached return",
    );
    assert_eq!(runner.calls(), 1, "a late command reached the device");
    assert_eq!(rig.user_starts(), 0, "a turn started during shutdown");
    assert_eq!(
        rig.pilot_edges(),
        vec![1, 0],
        "host active edges are unbalanced",
    );
}

/// Closing the inbound channel while the control sender stays live runs the
/// same teardown as `Shutdown`: the held return is cancelled and the loop exits.
#[tokio::test(start_paused = true)]
async fn closing_inbound_while_the_control_sender_is_live_runs_the_same_teardown() {
    let (_open, runner) = GateRunner::closed();
    let mut rig = Rig::start_with_pilot(
        |dir| connected_pilot(dir, Arc::clone(&runner)),
        left_mesa_chat,
    );
    rig.gen_event("msg-1", 1, finished(MessageStatus::Complete, None));
    rig.settle_until(|_| runner.entered()).await;

    rig.close_inbound();
    rig.await_exit().await;
    assert!(
        runner.cancelled(),
        "closing inbound did not cancel the return",
    );
    assert_eq!(runner.calls(), 1, "a late command reached the device");
    assert_eq!(rig.user_starts(), 0, "a turn started during teardown");
    assert_eq!(
        rig.pilot_edges(),
        vec![1, 0],
        "host active edges are unbalanced",
    );
}

/// A turn still live at shutdown that left Mesa is finalized as cancelled, and
/// finalizing it starts no return even though Shizuku is connected.
#[tokio::test(start_paused = true)]
async fn a_live_turn_that_left_mesa_during_shutdown_starts_no_return() {
    let (_open, runner) = GateRunner::closed();
    let mut rig = Rig::start_with_pilot(
        |dir| connected_pilot(dir, Arc::clone(&runner)),
        left_mesa_chat,
    );
    rig.quiesce().await;
    rig.cmd_tx.send(SessionCmd::Shutdown).expect("open");
    rig.await_exit().await;
    assert!(!runner.entered(), "a return started during shutdown");
    assert_eq!(runner.calls(), 0, "a command reached the device");
    assert_eq!(rig.user_starts(), 0, "a turn started during shutdown");
    assert_eq!(
        rig.pilot_edges(),
        vec![1, 0],
        "the turn's slot was not released once",
    );
}

/// Stop still reaches a return whose chat was deleted: it cancels the return,
/// which completes once and releases its slot exactly once.
#[tokio::test(start_paused = true)]
async fn user_stop_still_reaches_a_detached_return_and_releases_its_slot_once() {
    let (_open, runner) = GateRunner::closed();
    let mut rig = Rig::start_with_pilot(
        |dir| connected_pilot(dir, Arc::clone(&runner)),
        left_mesa_chat,
    );
    rig.gen_event("msg-1", 1, finished(MessageStatus::Complete, None));
    rig.settle_until(|_| runner.entered()).await;
    rig.send(ClientBody::DeleteSession {
        session_id: "s-chat".to_owned(),
    })
    .await;

    rig.cmd_tx
        .send(SessionCmd::PilotAction {
            action: "stop".to_owned(),
        })
        .expect("open");
    rig.settle_until(|r| r.pilot_edges() == vec![1, 0]).await;
    rig.quiesce().await;
    assert!(runner.cancelled(), "Stop did not reach the detached return");
    assert_eq!(runner.calls(), 1, "Stop started a second command");
    assert_eq!(
        rig.pilot_edges(),
        vec![1, 0],
        "the slot was released more than once",
    );
    assert_eq!(rig.user_starts(), 0, "a turn started after Stop");
    rig.stop();
}

/// A return that outlives its bounded timeout completes once with an error and
/// releases its slot once, with no queued start.
#[tokio::test(start_paused = true)]
async fn a_return_that_times_out_completes_once_and_releases_its_slot() {
    let (_open, runner) = GateRunner::closed();
    let mut rig = Rig::start_with_pilot(
        |dir| connected_pilot(dir, Arc::clone(&runner)),
        left_mesa_chat,
    );
    rig.gen_event("msg-1", 1, finished(MessageStatus::Complete, None));
    rig.settle_until(|_| runner.entered()).await;

    rig.step(AUTO_RETURN_TIMEOUT + Duration::from_secs(1)).await;
    rig.settle_until(|r| r.pilot_edges() == vec![1, 0]).await;
    rig.quiesce().await;
    assert_eq!(
        rig.pilot_edges(),
        vec![1, 0],
        "the timed-out return released its slot twice",
    );
    assert!(
        !rig.shared.pilot().is_stoppable(),
        "the timed-out return is still tracked",
    );
    assert_eq!(rig.user_starts(), 0, "a turn started after the timeout");
    rig.stop();
}

/// Every shell output byte the stream has sent, in order.
fn shell_output(frames: &[DaemonBody]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for body in frames {
        if let DaemonBody::PtyChunk(chunk) = body {
            if chunk.stream_id == SHELL_STREAM_ID {
                bytes.extend_from_slice(&chunk.data);
            }
        }
    }
    bytes
}

/// A quiet open shell: its initial output is sent and ACKed, the PTY timer then
/// sleeps, and new output wakes the stream. It uses the Linux Direct launcher
/// from `shell_ops`, so no device, PRoot or Shizuku is involved. Real time is
/// used so the shell's own process and reader thread run undisturbed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quiet_open_shell_sleeps_once_acked_and_wakes_on_new_output() {
    let mut rig = Rig::start(|session| {
        session.shared.set_launcher(ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-i".to_owned()],
        });
    });
    rig.quiesce().await;
    rig.send(ClientBody::SpawnShell {
        stream_id: SHELL_STREAM_ID,
        cols: 80,
        rows: 24,
        no_seccomp: false,
    })
    .await;

    // Let the initial output settle: stop once nothing new arrived in a poll.
    let mut last = 0;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        rig.quiesce().await;
        let now = shell_output(&rig.frames).len();
        if now > 0 && now == last {
            break;
        }
        last = now;
    }
    let sent = shell_output(&rig.frames);
    assert!(!sent.is_empty(), "the shell sent no initial output");

    // ACK everything sent: the credits return and nothing is pending.
    rig.send(ClientBody::AckCredits(AckCredits {
        stream_id: SHELL_STREAM_ID,
        bytes: sent.len() as u32,
    }))
    .await;

    // A quiet shell arms no PTY timer: the counter stays put across real time.
    let quiet = rig.pty_ticks();
    tokio::time::sleep(Duration::from_millis(300)).await;
    rig.quiesce().await;
    assert_eq!(rig.pty_ticks(), quiet, "a quiet shell polled its PTY timer");

    // New output wakes the stream: the command's output reaches it.
    rig.send(ClientBody::PtyInput {
        stream_id: SHELL_STREAM_ID,
        data: b"echo mesa-$((6*7))\n".to_vec(),
    })
    .await;
    rig.settle_until(|r| String::from_utf8_lossy(&shell_output(&r.frames)).contains("mesa-42"))
        .await;
    assert!(
        shell_output(&rig.frames).len() > sent.len(),
        "new output did not reach the stream"
    );

    // Clean up: the stop reports no surviving shell.
    let (done, reply) = std_mpsc::channel::<u32>();
    rig.cmd_tx
        .send(SessionCmd::StopSessions { done })
        .expect("open");
    let mut survivors = None;
    rig.settle_until(|_| {
        if let Ok(count) = reply.try_recv() {
            survivors = Some(count);
        }
        survivors.is_some()
    })
    .await;
    assert_eq!(survivors, Some(0), "the shell survived cleanup");
    rig.stop();
}
