//! Continuous local EN transcription for the Planner. One isolated `:speech`
//! worker stays warm across mic sessions with fresh transducer state at each
//! utterance boundary, and shuts down when idle, stopped or changing packs.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

mod crowd;
mod diagnostics;
mod engine;
pub mod speaker;

use super::{packs, voice, AssistantWorkerEvent as Event};
use crate::transport::Transport;
use crowd::Crowd;
use engine::Engine;
use speaker::{Ears, Gate, Sample, Verdict};

/// Keep an idle warm CPU speech engine alive for this long between mic sessions.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Shorter idle timeout for QNN because `htp_perf_mode` pins HTP clocks.
pub const QNN_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// Shown while voice runs on the NPU.
pub const ON_NPU: &str = "English · NPU";
const FLUSH_TIMEOUT: Duration = Duration::from_secs(4);
const QUEUE_CAPACITY: usize = 1600;
const MIN_ONSET_RMS: f32 = 0.007;
const MIN_HOLD_RMS: f32 = 0.0045;
const MAX_NOISE_FLOOR: f32 = 0.020;
const INITIAL_NOISE_FLOOR: f32 = 0.0025;
const PRE_ROLL_FRAMES: usize = 15;
/// 16 kHz with two bytes for each sample.
const BYTES_PER_MS: usize = 32;
/// Less of a voice than this is a click or a cough, not a word.
const MIN_SPOKEN_MS: usize = 160;
/// After so much sound without a voice, nobody is speaking.
const NOBODY_MS: usize = 800;
/// How far the voice detector may be behind before only loudness counts.
const MAX_LAG_MS: usize = 400;
/// In place of a length: the engine forgets this utterance.
const FORGET: u32 = u32::MAX;

struct Frame {
    pcm: Vec<u8>,
    guard: Guard,
}

/// Why words may not count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Guard {
    #[default]
    None,
    /// Mesa reads something aloud, and the microphone may hear that.
    Reading,
    /// Mesa asks for a decision. Nobody says yes to that with the voice.
    Asking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedOutcome {
    Sent,
    Full,
    Closed,
}

struct QueueState {
    frames: VecDeque<Frame>,
    ready: bool,
    /// The user has stopped speaking, and `frames` are the last.
    over: bool,
    closed: bool,
}

enum Next {
    Frame(Frame),
    Over,
    Closed,
}

struct FrameQueue {
    state: Mutex<QueueState>,
    notify: Notify,
}

impl FrameQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(QueueState {
                frames: VecDeque::new(),
                ready: false,
                over: false,
                closed: false,
            }),
            notify: Notify::new(),
        })
    }

    fn push(&self, frame: Frame) -> FeedOutcome {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return FeedOutcome::Closed;
        }
        if state.frames.len() >= QUEUE_CAPACITY {
            if state.ready {
                return FeedOutcome::Full;
            }
            // While starting up, keep the newest audio window so cold QNN/CPU
            // startup never trips a false "could not keep up" error.
            state.frames.pop_front();
        }
        state.frames.push_back(frame);
        drop(state);
        self.notify.notify_one();
        FeedOutcome::Sent
    }

    fn mark_ready(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.ready = true;
    }

    fn clear_queued(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.frames.clear();
        state.ready = false;
    }

    fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.over = true;
        drop(state);
        self.notify.notify_one();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        drop(state);
        self.notify.notify_waiters();
    }

    async fn recv(&self) -> Next {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(frame) = state.frames.pop_front() {
                    return Next::Frame(frame);
                }
                if std::mem::take(&mut state.over) {
                    return Next::Over;
                }
                if state.closed {
                    return Next::Closed;
                }
            }
            notified.await;
        }
    }
}

struct CloseOnDrop(Arc<FrameQueue>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct WarmEntry {
    id: u64,
    backend: &'static str,
    engine: Engine,
    returned_at: Instant,
    timer: Option<AbortOnDrop>,
}

struct PoolState {
    generation: u64,
    next_id: u64,
    warm: Option<WarmEntry>,
    warm_cancel: Option<(u64, CancellationToken)>,
}

/// Holds at most one warm speech [`Engine`], tagged by backend (`qnn`/`cpu`).
///
/// The pool is owned by `AssistantActor` and cloned into mic / prewarm tasks.
/// Calling [`SpeechPool::clear`] bumps the generation so an in-flight session
/// or prewarm can never return a stale engine after stop, pack change or test.
#[derive(Clone)]
pub struct SpeechPool {
    state: Arc<Mutex<PoolState>>,
    open_lock: Arc<tokio::sync::Mutex<()>>,
    idle_timeout: Duration,
    /// Whom every microphone listens to.
    pub ears: Ears,
}

impl Default for SpeechPool {
    fn default() -> Self {
        Self::with_idle_timeout(IDLE_TIMEOUT)
    }
}

struct WarmCancelGuard {
    pool: SpeechPool,
    id: u64,
}

impl Drop for WarmCancelGuard {
    fn drop(&mut self) {
        let mut state = self.pool.lock();
        if state
            .warm_cancel
            .as_ref()
            .is_some_and(|(id, _)| *id == self.id)
        {
            state.warm_cancel = None;
        }
    }
}

impl SpeechPool {
    pub fn with_idle_timeout(idle_timeout: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(PoolState {
                generation: 0,
                next_id: 1,
                warm: None,
                warm_cancel: None,
            })),
            open_lock: Arc::new(tokio::sync::Mutex::new(())),
            idle_timeout,
            ears: Ears::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_current(&self, generation: u64) -> bool {
        self.lock().generation == generation
    }

    pub fn is_warm(&self) -> bool {
        self.lock().warm.is_some()
    }

    #[cfg(test)]
    pub(crate) fn seed_for_test(&self, backend: &'static str) {
        let (eng_data, _peer_data) = tokio::net::UnixStream::pair().expect("data pair");
        let (eng_err, _peer_err) = tokio::net::UnixStream::pair().expect("err pair");
        let transport = Arc::new(crate::transport::RecordingTransport::new());
        let engine = Engine::from_pair(eng_data, eng_err, transport);
        let generation = self.lock().generation;
        assert!(self.put(backend, engine, generation));
    }

    /// Synchronously invalidate and drop any warm engine or in-flight prewarm.
    pub fn clear(&self) {
        let (entry, cancel) = {
            let mut state = self.lock();
            state.generation = state.generation.wrapping_add(1);
            (state.warm.take(), state.warm_cancel.take())
        };
        if let Some((_, token)) = cancel {
            token.cancel();
        }
        drop(entry);
    }

    /// Invalidate and wait for any warm engine and cancelled prewarm to exit.
    ///
    /// Used before **Test NPU** and pack changes so benchmarks always measure
    /// a cold start and never race an exiting `:speech` process.
    pub async fn clear_and_wait(&self) {
        let (entry, cancel) = {
            let mut state = self.lock();
            state.generation = state.generation.wrapping_add(1);
            (state.warm.take(), state.warm_cancel.take())
        };
        if let Some((_, token)) = cancel {
            token.cancel();
        }
        if let Some(entry) = entry {
            drop(entry.timer);
            entry.engine.shutdown_quiet().await;
        }
        let _ = self.open_lock.lock().await;
    }

    fn idle_limit_for(&self, backend: &'static str) -> Duration {
        if backend == "qnn" {
            self.idle_timeout.min(QNN_IDLE_TIMEOUT)
        } else {
            self.idle_timeout
        }
    }

    fn take(&self, backend: &'static str) -> (Option<Engine>, u64) {
        let (entry, generation) = {
            let mut state = self.lock();
            (state.warm.take(), state.generation)
        };
        let Some(entry) = entry else {
            return (None, generation);
        };
        if entry.backend == backend && entry.returned_at.elapsed() < self.idle_limit_for(backend) {
            (Some(entry.engine), generation)
        } else {
            drop(entry);
            (None, generation)
        }
    }

    fn put(&self, backend: &'static str, engine: Engine, generation: u64) -> bool {
        let (accepted, stale) = {
            let mut state = self.lock();
            if state.generation != generation || state.warm.is_some() {
                (false, Some(engine))
            } else {
                let id = state.next_id;
                state.next_id = state.next_id.wrapping_add(1).max(1);
                let timer = if tokio::runtime::Handle::try_current().is_ok() {
                    let pool = self.clone();
                    let wait = self.idle_limit_for(backend);
                    let handle = tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        pool.evict(id).await;
                    })
                    .abort_handle();
                    Some(AbortOnDrop(handle))
                } else {
                    None
                };
                state.warm = Some(WarmEntry {
                    id,
                    backend,
                    engine,
                    returned_at: Instant::now(),
                    timer,
                });
                (true, None)
            }
        };
        drop(stale);
        accepted
    }

    async fn evict(&self, id: u64) {
        let entry = {
            let mut state = self.lock();
            if state.warm.as_ref().is_some_and(|w| w.id == id) {
                state.warm.take()
            } else {
                None
            }
        };
        if let Some(entry) = entry {
            drop(entry.timer);
            entry.engine.shutdown_quiet().await;
        }
    }

    /// Start the recognizer before anybody speaks. `report` hears about an NPU that does
    /// not start; the CPU then takes over.
    pub fn prewarm(
        &self,
        data: PathBuf,
        transport: Arc<dyn Transport>,
        npu: bool,
        run: &CancellationToken,
        report: Option<(u64, mpsc::Sender<Event>)>,
    ) {
        if self.is_warm() || !packs::installed(&data, false) {
            return;
        }
        let pool = self.clone();
        let run = run.clone();
        tokio::spawn(async move {
            let Ok(_open_guard) = pool.open_lock.clone().try_lock_owned() else {
                return;
            };
            let cancel = run.child_token();
            let (generation, cancel_id) = {
                let mut state = pool.lock();
                if state.warm.is_some() || run.is_cancelled() {
                    return;
                }
                let cancel_id = state.next_id;
                state.next_id = state.next_id.wrapping_add(1).max(1);
                if let Some((_, prev)) = state.warm_cancel.replace((cancel_id, cancel.clone())) {
                    prev.cancel();
                }
                (state.generation, cancel_id)
            };
            let _cancel_guard = WarmCancelGuard {
                pool: pool.clone(),
                id: cancel_id,
            };
            let backends: &[bool] = if npu && packs::installed(&data, true) {
                &[true, false]
            } else {
                &[false]
            };
            for &npu in backends {
                let opened = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    res = Engine::open(&data, npu, false, transport.clone()) => res,
                };
                match (opened, &report) {
                    (Ok(engine), _) => {
                        pool.put(if npu { "qnn" } else { "cpu" }, engine, generation);
                        return;
                    }
                    (Err(reason), Some((run_id, output))) if npu => {
                        let failed = Event::NpuFailed {
                            run_id: *run_id,
                            reason,
                            started: false,
                        };
                        let _ = output.send(failed.scoped(&run)).await;
                    }
                    (Err(reason), _) => log::warn!("speech: not started ahead: {reason}"),
                }
            }
        });
    }
}

pub struct Microphone {
    queue: Arc<FrameQueue>,
    stop: CancellationToken,
}

/// Active live streaming recognizer fed 16 kHz PCM frames (Nemotron or TinyASR).
pub enum LiveMic {
    Nemotron(Microphone),
    TinyAsr(crate::tinyasr::TinyAsrMic),
}

impl LiveMic {
    pub fn feed(&self, pcm: Vec<u8>, guard: Guard) -> FeedOutcome {
        match self {
            Self::Nemotron(mic) => mic.feed(pcm, guard),
            Self::TinyAsr(mic) => mic.feed(pcm, guard),
        }
    }

    pub fn finish(&self) {
        match self {
            Self::Nemotron(mic) => mic.finish(),
            Self::TinyAsr(mic) => mic.finish(),
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

struct FlushState {
    utterance_open: bool,
    pending_finals: usize,
}

impl Microphone {
    pub fn feed(&self, pcm: Vec<u8>, guard: Guard) -> FeedOutcome {
        self.queue.push(Frame { pcm, guard })
    }

    /// Nothing more follows. `SpeechOver` comes when all of it has become text.
    pub fn finish(&self) {
        self.queue.finish();
    }

    pub fn open(
        data: PathBuf,
        transport: Arc<dyn Transport>,
        pool: SpeechPool,
        run_id: u64,
        output: mpsc::Sender<Event>,
        run: &CancellationToken,
        try_npu: bool,
    ) -> Self {
        let queue = FrameQueue::new();
        let frames = Arc::clone(&queue);
        let stop = run.child_token();
        let cancel = stop.clone();
        let run_cancel = run.clone();
        tokio::spawn(async move {
            let _close_guard = CloseOnDrop(Arc::clone(&frames));
            let tx = Reporter {
                run_id,
                output,
                cancel: cancel.clone(),
                ears: pool.ears.clone(),
            };
            if try_npu && packs::installed(&data, true) {
                let acquired = acquire_engine(&data, true, &transport, &pool, &cancel).await;
                let (reason, started) = match acquired {
                    Acquire::Cancelled => return,
                    Acquire::Ready {
                        mut engine,
                        generation,
                    } => {
                        frames.mark_ready();
                        tx.status(ON_NPU).await;
                        match live(&mut engine, &frames, &tx, &cancel).await {
                            Ok(flush) => {
                                finish_clean(engine, "qnn", flush, &pool, generation, &run_cancel)
                                    .await;
                                return;
                            }
                            Err(reason) => (engine.failure(reason).await, true),
                        }
                    }
                    Acquire::Failed(reason) => (reason, false),
                };
                // Before ready, the engine has consumed no frames. Keep the
                // complete first command. Never replay a split utterance.
                if started {
                    frames.clear_queued();
                }
                tx.send(Event::NpuFailed {
                    run_id,
                    reason,
                    started,
                })
                .await;
            }
            let acquired = acquire_engine(&data, false, &transport, &pool, &cancel).await;
            match acquired {
                Acquire::Cancelled => {}
                Acquire::Ready {
                    mut engine,
                    generation,
                } => {
                    frames.mark_ready();
                    tx.status("English · CPU").await;
                    match live(&mut engine, &frames, &tx, &cancel).await {
                        Ok(flush) => {
                            finish_clean(engine, "cpu", flush, &pool, generation, &run_cancel)
                                .await;
                        }
                        Err(reason) => {
                            let reason = engine.failure(reason).await;
                            tx.send(Event::VoiceFailed { run_id, reason }).await;
                        }
                    }
                }
                Acquire::Failed(reason) => {
                    tx.send(Event::VoiceFailed { run_id, reason }).await;
                }
            }
        });
        Self { queue, stop }
    }
}

enum Acquire {
    Cancelled,
    Ready { engine: Engine, generation: u64 },
    Failed(String),
}

async fn acquire_engine(
    data: &Path,
    npu: bool,
    transport: &Arc<dyn Transport>,
    pool: &SpeechPool,
    cancel: &CancellationToken,
) -> Acquire {
    let backend = if npu { "qnn" } else { "cpu" };
    let _open_guard = tokio::select! {
        biased;
        () = cancel.cancelled() => return Acquire::Cancelled,
        guard = pool.open_lock.lock() => guard,
    };
    let (warm, generation) = pool.take(backend);
    if let Some(engine) = warm {
        return Acquire::Ready { engine, generation };
    }
    let opened = tokio::select! {
        biased;
        () = cancel.cancelled() => return Acquire::Cancelled,
        res = Engine::open(data, npu, false, transport.clone()) => res,
    };
    match opened {
        Ok(engine) => Acquire::Ready { engine, generation },
        Err(reason) => Acquire::Failed(reason),
    }
}

async fn finish_clean(
    engine: Engine,
    backend: &'static str,
    flush: FlushState,
    pool: &SpeechPool,
    generation: u64,
    run_cancel: &CancellationToken,
) {
    if run_cancel.is_cancelled() || !pool.is_current(generation) {
        engine.shutdown_quiet().await;
        return;
    }
    let _ = flush_and_return(
        engine,
        backend,
        flush.utterance_open,
        flush.pending_finals,
        pool,
        generation,
    )
    .await;
}

async fn flush_and_return(
    mut engine: Engine,
    backend: &'static str,
    utterance_open: bool,
    mut pending_finals: usize,
    pool: &SpeechPool,
    generation: u64,
) -> bool {
    if !pool.is_current(generation) {
        engine.shutdown_quiet().await;
        return false;
    }
    if utterance_open {
        match timeout(FLUSH_TIMEOUT, write_pcm(&mut engine.input, &[])).await {
            Ok(Ok(())) => pending_finals += 1,
            _ => {
                engine.shutdown_quiet().await;
                return false;
            }
        }
    }
    while pending_finals > 0 {
        let next = timeout(FLUSH_TIMEOUT, read(&mut engine.output, &mut engine.reader)).await;
        match next {
            Ok(Ok((b'F', _))) => pending_finals -= 1,
            Ok(Ok((b'P' | b'V' | b'S', _))) => {}
            _ => {
                engine.shutdown_quiet().await;
                return false;
            }
        }
    }
    pool.put(backend, engine, generation)
}

/// A diagnostic has no microphone, planner or command sender. The actor
/// serializes it with pack changes and waits for cancellation before reuse.
pub struct SpeechTest(CancellationToken);

impl Drop for SpeechTest {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl SpeechTest {
    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    pub fn start(
        data: PathBuf,
        transport: Arc<dyn Transport>,
        output: mpsc::Sender<Event>,
    ) -> Self {
        let cancel = CancellationToken::new();
        let signal = cancel.clone();
        tokio::spawn(async move {
            let work = async {
                let npu = engine::benchmark(&data, true, transport.clone()).await;
                let cpu = engine::benchmark(&data, false, transport).await;
                (npu, cpu)
            };
            let results = tokio::select! {
                biased;
                () = signal.cancelled() => None,
                results = work => Some(results),
            };
            let _ = output.send(Event::SpeechTest { results }).await;
        });
        Self(cancel)
    }
}

pub type TestResults = (Result<String, String>, Result<String, String>);

pub fn test_report((npu, cpu): TestResults) -> (bool, String) {
    let npu_warm = npu.as_deref().ok().and_then(parse_warm_ms);
    let cpu_warm = cpu.as_deref().ok().and_then(parse_warm_ms);
    let cpu_faster = matches!((npu_warm, cpu_warm), (Some(n), Some(c)) if c <= n);
    let passed = npu.is_ok() && !cpu_faster;
    let outcome = |result| match result {
        Ok(times) => format!("passed · {times}"),
        Err(reason) => format!("failed · {reason}"),
    };
    let mut report = format!("NPU {}\nCPU {}", outcome(npu), outcome(cpu));
    if cpu_faster {
        report.push_str("\nKeeping CPU (faster on this device)");
    }
    (passed, report)
}

fn parse_warm_ms(summary: &str) -> Option<u64> {
    let prefix = summary.split(" ms warm").next()?;
    prefix.split_whitespace().next_back()?.parse().ok()
}

struct Reporter {
    run_id: u64,
    output: mpsc::Sender<Event>,
    cancel: CancellationToken,
    /// Whom Mesa listens to.
    ears: Ears,
}

impl Reporter {
    async fn send(&self, event: Event) {
        let _ = self.output.send(event.scoped(&self.cancel)).await;
    }

    async fn words(&self, text: String, done: bool, guard: Guard) {
        self.send(Event::SpeechText {
            run_id: self.run_id,
            text,
            done,
            over: guard == Guard::Reading,
        })
        .await;
    }

    async fn over(&self) {
        let run_id = self.run_id;
        self.send(Event::SpeechOver { run_id }).await;
    }

    async fn status(&self, text: &str) {
        self.send(Event::SpeechStatus {
            run_id: self.run_id,
            text: text.into(),
        })
        .await;
    }
}

fn failure(_: std::io::Error) -> String {
    "The English recognizer stopped. Try again, or reinstall it in Settings, under Voice input."
        .into()
}

/// Cancel-safe frame reader preserving partial header/body bytes across
/// `tokio::select!` wakeups so warm engines never lose stream alignment.
#[derive(Default)]
pub(super) struct FrameBuf {
    header: [u8; 4],
    header_len: usize,
    body: Vec<u8>,
    body_len: usize,
    body_target: usize,
}

pub(super) async fn read(
    reader: &mut (impl AsyncRead + Unpin),
    buf: &mut FrameBuf,
) -> Result<(u8, String), String> {
    while buf.header_len < 4 {
        let n = reader
            .read(&mut buf.header[buf.header_len..])
            .await
            .map_err(failure)?;
        if n == 0 {
            return Err(failure(std::io::Error::from(
                std::io::ErrorKind::UnexpectedEof,
            )));
        }
        buf.header_len += n;
    }
    if buf.body_target == 0 {
        let size = u32::from_le_bytes(buf.header);
        if !(1..=32769).contains(&size) {
            buf.header_len = 0;
            return Err("Invalid speech result".into());
        }
        buf.body_target = size as usize;
        buf.body.resize(buf.body_target, 0);
        buf.body_len = 0;
    }
    while buf.body_len < buf.body_target {
        let n = reader
            .read(&mut buf.body[buf.body_len..buf.body_target])
            .await
            .map_err(failure)?;
        if n == 0 {
            return Err(failure(std::io::Error::from(
                std::io::ErrorKind::UnexpectedEof,
            )));
        }
        buf.body_len += n;
    }
    let kind = buf.body[0];
    let text = String::from_utf8_lossy(&buf.body[1..buf.body_target])
        .trim()
        .to_owned();
    buf.header_len = 0;
    buf.body_len = 0;
    buf.body_target = 0;
    Ok((kind, text))
}

/// An utterance that is over, and waits for its text.
struct Closing {
    by: tokio::time::Instant,
    guard: Guard,
}

async fn live(
    engine: &mut Engine,
    frames: &FrameQueue,
    tx: &Reporter,
    cancel: &CancellationToken,
) -> Result<FlushState, String> {
    const LIMIT: Duration = Duration::from_secs(6);
    let mut voice = Endpoint::default();
    let mut closing: VecDeque<Closing> = VecDeque::new();
    // How much of the utterance that is closing was a voice.
    let mut spoken = 0;
    let mut partial = String::new();
    let mut gate = Gate::new(tx.ears.clone());
    let mut is_last = false;
    loop {
        let over = |voice: &Endpoint, closing: &VecDeque<Closing>| FlushState {
            utterance_open: voice.sent > 0,
            pending_finals: closing.len(),
        };
        let (kind, text) = loop {
            let deadline = closing
                .front()
                .map(|next| next.by)
                .unwrap_or_else(tokio::time::Instant::now);
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(over(&voice, &closing)),
                () = tokio::time::sleep_until(deadline), if !closing.is_empty() => {
                    return Err("Speech engine timed out".into());
                }
                message = read(&mut engine.output, &mut engine.reader) => break message?,
                next = frames.recv() => {
                    let ended = match next {
                        Next::Closed => return Ok(over(&voice, &closing)),
                        Next::Over => {
                            is_last = true;
                            voice.finish(&mut engine.input).await?
                        }
                        Next::Frame(frame) => {
                            voice.only = tx.ears.is_one();
                            let push = voice.push(&mut engine.input, frame, &partial);
                            timeout(LIMIT, push).await.map_err(|_| "Speech input stalled")??
                        }
                    };
                    if is_last && !ended && closing.is_empty() {
                        tx.over().await;
                    }
                    if ended {
                        closing.push_back(Closing {
                            by: tokio::time::Instant::now() + LIMIT,
                            guard: std::mem::take(&mut voice.guard),
                        });
                        partial.clear();
                    }
                }
            }
        };
        match kind {
            // The engine works in order, so this is about the oldest utterance.
            b'V' => {
                let heard = Heard::parse(&text).ok_or("Invalid speech result")?;
                match closing.is_empty() {
                    true => voice.heard = heard,
                    false => spoken = heard.spoken,
                }
            }
            b'F' => {
                // Check capture time too. Playback may have ended by the time
                // the engine finalizes an echo or a confirmation dialog closes.
                let ended = closing
                    .pop_front()
                    .ok_or("Unexpected final speech result")?;
                let spoken = std::mem::take(&mut spoken);
                let noise = spoken < MIN_SPOKEN_MS;
                partial.clear();
                let lesson = gate.is_lesson();
                let (counts, sample) = gate.finish(spoken);
                if lesson {
                    let text = if noise { String::new() } else { text };
                    let run_id = tx.run_id;
                    tx.send(Event::Lesson {
                        run_id,
                        text,
                        sample,
                    })
                    .await;
                    continue;
                }
                // Everybody may stop Mesa, whoever it listens to.
                let unwanted =
                    (ended.guard == Guard::Asking || !counts) && !voice::is_spoken_stop(&text);
                let text = if noise || unwanted {
                    String::new()
                } else {
                    text
                };
                tx.words(text, true, ended.guard).await;
                if is_last && closing.is_empty() {
                    tx.over().await;
                }
            }
            b'S' => {
                let sample = Sample::parse(&text).ok_or("Invalid speech result")?;
                match gate.sample(sample) {
                    Verdict::Go(Some(text))
                        if closing.is_empty() && voice.guard != Guard::Asking =>
                    {
                        tx.words(text, false, voice.guard).await;
                    }
                    Verdict::Stranger if closing.is_empty() => {
                        voice.crowd.was_theirs();
                        voice.forget(&mut engine.input).await?;
                        closing.push_back(Closing {
                            by: tokio::time::Instant::now() + LIMIT,
                            guard: std::mem::take(&mut voice.guard),
                        });
                        partial.clear();
                    }
                    _ => {}
                }
            }
            b'P' if closing.is_empty()
                && voice.guard != Guard::Asking
                && voice.heard.spoken >= MIN_SPOKEN_MS =>
            {
                partial.clone_from(&text);
                if gate.may_begin(&text) || voice::is_spoken_stop(&text) {
                    tx.words(text, false, voice.guard).await;
                }
            }
            _ => {}
        }
    }
}

/// What the engine's voice detector says about the utterance so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Heard {
    /// There is a voice now.
    voice: bool,
    /// Milliseconds it has listened to.
    total: usize,
    /// How much of that was a voice.
    spoken: usize,
}

impl Heard {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(' ');
        Some(Self {
            voice: parts.next()? == "1",
            total: parts.next()?.parse().ok()?,
            spoken: parts.next()?.parse().ok()?,
        })
    }
}

/// Decides when somebody begins and stops to speak. Loudness opens an utterance at once,
/// so that no word is lost. Only a voice keeps it open.
struct Endpoint {
    /// The newest frames. The first consonants are too quiet to be noticed in time.
    lead: VecDeque<Vec<u8>>,
    /// Bytes given to the engine for this utterance.
    sent: usize,
    silence: usize,
    guard: Guard,
    noise_floor: f32,
    heard: Heard,
    /// Only one person counts, and others may go on talking.
    only: bool,
    crowd: Crowd,
}

impl Default for Endpoint {
    fn default() -> Self {
        Self {
            lead: VecDeque::new(),
            sent: 0,
            silence: 0,
            guard: Guard::None,
            noise_floor: INITIAL_NOISE_FLOOR,
            heard: Heard::default(),
            only: false,
            crowd: Crowd::default(),
        }
    }
}

/// How long a silence ends an utterance. The recognizer is up to a second behind, so the
/// newest words may be missing in `partial`.
fn trailing_ms(partial: &str) -> usize {
    /// Nobody ends a sentence with one of these.
    const UNFINISHED: [&str; 32] = [
        "a", "actually", "an", "and", "at", "by", "call", "draw", "find", "for", "from", "her",
        "his", "is", "my", "of", "open", "or", "picture", "play", "search", "send", "show", "some",
        "tell", "the", "then", "to", "type", "with", "write", "your",
    ];
    let trimmed = partial
        .trim_end_matches(['.', '!', '?', ','])
        .to_ascii_lowercase();
    let last = trimmed.split_whitespace().next_back().unwrap_or_default();
    match trimmed.as_str() {
        "stop" | "pause" | "wait" | "go back" | "scroll down" | "scroll up" | "faster"
        | "continue" => 220,
        _ if UNFINISHED.contains(&last) => 1300,
        _ => 600,
    }
}

async fn write_pcm(writer: &mut (impl AsyncWrite + Unpin), pcm: &[u8]) -> Result<(), String> {
    writer
        .write_u32_le((pcm.len() / 2) as u32)
        .await
        .map_err(failure)?;
    writer.write_all(pcm).await.map_err(failure)
}

impl Endpoint {
    /// Take one frame of the microphone. `true` when the utterance is over.
    async fn push(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
        frame: Frame,
        partial: &str,
    ) -> Result<bool, String> {
        let Frame { pcm, guard } = frame;
        if pcm.is_empty() || pcm.len() > 32000 || !pcm.len().is_multiple_of(2) {
            return Err("Invalid microphone frame".into());
        }
        let rms = voice::pcm16_rms(&pcm);
        let onset = (self.noise_floor * 2.4).clamp(MIN_ONSET_RMS, 0.045);
        let hold = (self.noise_floor * 1.6).clamp(MIN_HOLD_RMS, 0.030);
        let mut loud = rms >= if self.sent == 0 { onset } else { hold };
        if self.only {
            let heard = self.crowd.hear(rms, self.sent > 0);
            loud = loud && heard != crowd::Heard::Others;
            if heard == crowd::Heard::Louder {
                // Somebody begins to speak over the others. This may be the owner: a fresh
                // start, without the words of the others.
                self.remember(pcm);
                self.forget(writer).await?;
                return Ok(true);
            }
        }
        // The detector may lag behind, for example while the engine still starts.
        let behind = (self.sent / BYTES_PER_MS).saturating_sub(self.heard.total);
        let nobody = self.sent > 0 && behind < MAX_LAG_MS && !self.heard.voice;
        if rms < self.noise_floor {
            self.noise_floor = self.noise_floor * 0.90 + rms * 0.10;
        } else if !loud {
            self.noise_floor = (self.noise_floor * 0.97 + rms * 0.03).min(MAX_NOISE_FLOOR);
        } else if nobody || rms < hold * 1.5 {
            // Slowly, so that a fan or a street does not open one utterance after another.
            self.noise_floor = (self.noise_floor * 0.995 + rms * 0.005).min(MAX_NOISE_FLOOR);
        }
        let length = pcm.len();
        if self.sent == 0 {
            self.remember(pcm);
            if !loud {
                return Ok(false);
            }
            for frame in &self.lead {
                write_pcm(writer, frame).await?;
                self.sent += frame.len();
            }
        } else {
            write_pcm(writer, &pcm).await?;
            self.sent += length;
            self.remember(pcm);
        }
        let voiced = loud && !nobody;
        if loud {
            self.guard = self.guard.max(guard);
        }
        self.silence = if voiced { 0 } else { self.silence + length };
        // The cap fails closed. Never run a truncated command.
        if self.sent > 60 * 1000 * BYTES_PER_MS {
            return Err("Long recording. Try a shorter command.".into());
        }
        if self.heard.spoken < MIN_SPOKEN_MS && self.heard.total >= NOBODY_MS {
            // Only noise.
            self.forget(writer).await?;
            return Ok(true);
        }
        if self.silence >= trailing_ms(partial) * BYTES_PER_MS {
            return self.finish(writer).await;
        }
        Ok(false)
    }

    /// The engine writes down what it has heard. False: nobody was speaking.
    async fn finish(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<bool, String> {
        if self.sent == 0 {
            return Ok(false);
        }
        write_pcm(writer, &[]).await?;
        self.begin_again();
        self.lead.clear();
        Ok(true)
    }

    /// Nothing of this utterance counts. The newest frames stay, in case somebody else
    /// begins to speak now.
    async fn forget(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), String> {
        writer.write_u32_le(FORGET).await.map_err(failure)?;
        self.begin_again();
        Ok(())
    }

    fn remember(&mut self, pcm: Vec<u8>) {
        self.lead.push_back(pcm);
        if self.lead.len() > PRE_ROLL_FRAMES {
            self.lead.pop_front();
        }
    }

    fn begin_again(&mut self) {
        self.crowd.begin_again();
        self.sent = 0;
        self.silence = 0;
        self.heard = Heard::default();
    }
}

#[cfg(test)]
#[path = "speech_tests.rs"]
mod tests;
