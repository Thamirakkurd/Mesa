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

mod diagnostics;
mod engine;

use super::{packs, voice, AssistantWorkerEvent as Event};
use crate::transport::Transport;
use engine::Engine;

/// Keep an idle warm CPU speech engine alive for this long between mic sessions.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Shorter idle timeout for QNN because `htp_perf_mode` pins HTP clocks.
pub const QNN_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

const FLUSH_TIMEOUT: Duration = Duration::from_secs(4);
const QUEUE_CAPACITY: usize = 1600;
const MIN_ONSET_RMS: f32 = 0.007;
const MIN_HOLD_RMS: f32 = 0.0045;
const MAX_NOISE_FLOOR: f32 = 0.020;
const INITIAL_NOISE_FLOOR: f32 = 0.0025;
const PRE_ROLL_FRAMES: usize = 15;

struct Frame {
    pcm: Vec<u8>,
    protected: bool,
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
    closed: bool,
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

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        drop(state);
        self.notify.notify_waiters();
    }

    async fn recv(&self) -> Option<Frame> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(frame) = state.frames.pop_front() {
                    return Some(frame);
                }
                if state.closed {
                    return None;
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

    /// Best-effort background warmup when the Assistant starts in Planner mode.
    pub fn prewarm(
        &self,
        data: PathBuf,
        transport: Arc<dyn Transport>,
        run_id: u64,
        output: mpsc::Sender<Event>,
        run: &CancellationToken,
        try_npu: bool,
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
            if try_npu && packs::installed(&data, true) {
                let opened = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    res = Engine::open(&data, true, false, transport.clone()) => res,
                };
                match opened {
                    Ok(engine) => {
                        pool.put("qnn", engine, generation);
                        return;
                    }
                    Err(reason) => {
                        let _ = output
                            .send(
                                Event::NpuFailed {
                                    run_id,
                                    reason,
                                    started: false,
                                }
                                .scoped(&run),
                            )
                            .await;
                    }
                }
            }
            let opened = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                res = Engine::open(&data, false, false, transport) => res,
            };
            if let Ok(engine) = opened {
                pool.put("cpu", engine, generation);
            }
        });
    }

    /// Silent background CPU warmup triggered when Mesa starts or enters the
    /// foreground, so Nemotron 0.6B CPU is already hot before the first tap.
    pub fn prewarm_cpu(&self, data: PathBuf, transport: Arc<dyn Transport>) {
        if self.is_warm() || !packs::installed(&data, false) {
            return;
        }
        let pool = self.clone();
        tokio::spawn(async move {
            let Ok(_open_guard) = pool.open_lock.clone().try_lock_owned() else {
                return;
            };
            let cancel = CancellationToken::new();
            let (generation, cancel_id) = {
                let mut state = pool.lock();
                if state.warm.is_some() {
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
            let opened = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                res = Engine::open(&data, false, false, transport) => res,
            };
            if let Ok(engine) = opened {
                pool.put("cpu", engine, generation);
            }
        });
    }
}

pub struct Microphone {
    queue: Arc<FrameQueue>,
    stop: CancellationToken,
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
    pub fn feed(&self, pcm: Vec<u8>, protected: bool) -> FeedOutcome {
        self.queue.push(Frame { pcm, protected })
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
                        tx.status("English · NPU").await;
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
            Ok(Ok((b'P', _))) => {}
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
}

impl Reporter {
    async fn send(&self, event: Event) {
        let _ = self.output.send(event.scoped(&self.cancel)).await;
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
    "The English recognizer stopped. Retry or reinstall it in Voice & safety.".into()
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

async fn live(
    engine: &mut Engine,
    frames: &FrameQueue,
    tx: &Reporter,
    cancel: &CancellationToken,
) -> Result<FlushState, String> {
    let mut voice = Endpoint::default();
    let mut deadlines: VecDeque<(tokio::time::Instant, bool)> = VecDeque::new();
    let mut partial = String::new();
    let mut utterance_open = false;
    loop {
        let (kind, text) = loop {
            let deadline = deadlines
                .front()
                .map(|d| d.0)
                .unwrap_or_else(tokio::time::Instant::now);
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    return Ok(FlushState {
                        utterance_open,
                        pending_finals: deadlines.len(),
                    });
                }
                () = tokio::time::sleep_until(deadline), if !deadlines.is_empty() => {
                    return Err("Speech engine timed out".into());
                }
                message = read(&mut engine.output, &mut engine.reader) => break message?,
                pcm = frames.recv() => {
                    let Some(frame) = pcm else {
                        return Ok(FlushState {
                            utterance_open,
                            pending_finals: deadlines.len(),
                        });
                    };
                    let limit = Duration::from_secs(6);
                    let push = voice.push(&mut engine.input, frame, &partial);
                    if timeout(limit, push).await.map_err(|_| "Speech input stalled")?? {
                        utterance_open = false;
                        let protected = std::mem::take(&mut voice.protected);
                        deadlines.push_back((tokio::time::Instant::now() + limit, protected));
                        partial.clear();
                    } else if voice.active > 0 {
                        utterance_open = true;
                    }
                }
            }
        };
        if kind == b'F' {
            // Check capture time too. Playback may have ended by the time
            // the engine finalizes an echo or a confirmation dialog closes.
            let (_, protected) = deadlines
                .pop_front()
                .ok_or("Unexpected final speech result")?;
            let text = if protected && !voice::is_spoken_stop(&text) {
                String::new()
            } else {
                text
            };
            partial.clear();
            tx.send(Event::SpeechText {
                run_id: tx.run_id,
                text,
                done: true,
            })
            .await;
        } else if kind == b'P' && deadlines.is_empty() && !voice.protected {
            partial.clone_from(&text);
            tx.send(Event::SpeechText {
                run_id: tx.run_id,
                text,
                done: false,
            })
            .await;
        }
    }
}

struct Endpoint {
    lead: VecDeque<Vec<u8>>,
    active: usize,
    silence: usize,
    protected: bool,
    noise_floor: f32,
}

impl Default for Endpoint {
    fn default() -> Self {
        Self {
            lead: VecDeque::new(),
            active: 0,
            silence: 0,
            protected: false,
            noise_floor: INITIAL_NOISE_FLOOR,
        }
    }
}

fn trailing_ms(partial: &str) -> usize {
    let trimmed = partial
        .trim_end_matches(['.', '!', '?', ','])
        .to_ascii_lowercase();
    if matches!(
        trimmed.as_str(),
        "stop" | "pause" | "wait" | "go back" | "scroll down" | "scroll up" | "faster" | "continue"
    ) {
        220
    } else if matches!(
        trimmed.split_whitespace().next_back(),
        Some("and" | "for" | "to" | "the" | "actually" | "open" | "search")
    ) {
        820
    } else {
        520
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
    async fn push(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
        frame: Frame,
        partial: &str,
    ) -> Result<bool, String> {
        let Frame { pcm, protected } = frame;
        if pcm.is_empty() || pcm.len() > 32000 || !pcm.len().is_multiple_of(2) {
            return Err("Invalid microphone frame".into());
        }
        let rms = voice::pcm16_rms(&pcm);
        let onset = (self.noise_floor * 2.4).clamp(MIN_ONSET_RMS, 0.045);
        let hold = (self.noise_floor * 1.6).clamp(MIN_HOLD_RMS, 0.030);
        let threshold = if self.active == 0 { onset } else { hold };
        let voiced = rms >= threshold;
        if rms < self.noise_floor {
            self.noise_floor = self.noise_floor * 0.90 + rms * 0.10;
        } else if !voiced {
            self.noise_floor = (self.noise_floor * 0.97 + rms * 0.03).min(MAX_NOISE_FLOOR);
        } else if rms < hold * 1.5 {
            // Very slow drift so steady fan/AC noise cannot hold an utterance open forever.
            self.noise_floor = (self.noise_floor * 0.995 + rms * 0.005).min(MAX_NOISE_FLOOR);
        }
        if !voiced && self.active == 0 {
            // Pre-roll keeps initial quiet consonants without waking the recognizer on idle audio.
            self.lead.push_back(pcm);
            if self.lead.len() > PRE_ROLL_FRAMES {
                self.lead.pop_front();
            }
            return Ok(false);
        }
        self.protected |= protected && voiced;
        while let Some(lead) = self.lead.pop_front() {
            write_pcm(writer, &lead).await?;
        }
        write_pcm(writer, &pcm).await?;
        self.active += pcm.len();
        self.silence = if voiced { 0 } else { self.silence + pcm.len() };
        // The cap fails closed. Never run a truncated command.
        if self.active > 60 * 32000 {
            return Err("Long recording. Try a shorter command.".into());
        }
        if self.silence >= trailing_ms(partial) * 32 {
            write_pcm(writer, &[]).await?;
            self.active = 0;
            self.silence = 0;
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::RecordingTransport;
    use tokio::net::UnixStream;

    async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), kind: u8, payload: &str) {
        let size = (1 + payload.len()) as u32;
        writer.write_u32_le(size).await.expect("size");
        writer.write_u8(kind).await.expect("kind");
        writer.write_all(payload.as_bytes()).await.expect("payload");
    }

    fn pair_engine() -> (Engine, UnixStream, UnixStream) {
        let (eng_data, peer_data) = UnixStream::pair().expect("data pair");
        let (eng_err, peer_err) = UnixStream::pair().expect("err pair");
        let transport = Arc::new(RecordingTransport::new());
        let engine = Engine::from_pair(eng_data, eng_err, transport);
        (engine, peer_data, peer_err)
    }

    #[test]
    fn cpu_success_does_not_mask_npu_failure() {
        let fail = Err("QNN deviceCreate · code 14001".into());
        let ok = Ok("120 ms warm".into());
        let (passed, report) = test_report((fail.clone(), ok.clone()));
        assert!(!passed);
        assert!(report.contains("14001"));
        assert!(report.contains("CPU passed"));
        assert!(test_report((ok, fail)).0);
    }

    #[test]
    fn test_report_prefers_cpu_when_cpu_is_faster_than_npu() {
        let npu = Ok("11030 ms startup · 4900 ms first · 4530 ms warm (3200 ms audio)".into());
        let cpu = Ok("4460 ms startup · 2100 ms first · 1910 ms warm (3200 ms audio)".into());
        let (use_npu, report) = test_report((npu, cpu));
        assert!(!use_npu, "slower NPU must not replace faster CPU");
        assert!(report.contains("Keeping CPU"));

        let fast_npu = Ok("1200 ms startup · 400 ms first · 350 ms warm (3200 ms audio)".into());
        let slow_cpu = Ok("4460 ms startup · 2100 ms first · 1910 ms warm (3200 ms audio)".into());
        let (use_npu, report) = test_report((fast_npu, slow_cpu));
        assert!(use_npu, "faster NPU may be enabled");
        assert!(!report.contains("Keeping CPU"));
    }

    #[test]
    fn a_pause_inside_a_sentence_gets_more_time_than_an_explicit_control() {
        assert!(trailing_ms("Go back.") < trailing_ms("Go back to"));
        assert!(trailing_ms("Search for") > trailing_ms("Search for cats"));
        assert_eq!(trailing_ms("Stop!"), 220);
    }

    #[tokio::test]
    async fn frames_round_trip_for_all_protocol_kinds_over_unix_stream() {
        let (mut server, mut client) = UnixStream::pair().expect("pair");
        let mut buf = FrameBuf::default();
        let cases = [
            (b'H', "12345"),
            (b'R', "qnn"),
            (b'P', "open you"),
            (b'F', "open youtube"),
            (b'B', "3650 142"),
        ];
        for (kind, payload) in cases {
            write_frame(&mut client, kind, payload).await;
            let got = read(&mut server, &mut buf).await.expect("read frame");
            assert_eq!(got, (kind, payload.into()));
        }
    }

    #[tokio::test]
    async fn frame_reader_preserves_partial_header_and_body_bytes() {
        let (mut server, mut client) = UnixStream::pair().expect("pair");
        let mut buf = FrameBuf::default();
        let full = {
            let mut out = Vec::new();
            out.extend_from_slice(&4u32.to_le_bytes());
            out.extend_from_slice(b"Rqnn");
            out
        };
        // Feed 2 header bytes, cancel a read, then feed remaining bytes.
        client.write_all(&full[..2]).await.expect("partial header");
        let paused = timeout(Duration::from_millis(20), read(&mut server, &mut buf)).await;
        assert!(paused.is_err());
        client.write_all(&full[2..6]).await.expect("partial body");
        let paused = timeout(Duration::from_millis(20), read(&mut server, &mut buf)).await;
        assert!(paused.is_err());
        client.write_all(&full[6..]).await.expect("tail");
        assert_eq!(
            read(&mut server, &mut buf).await.expect("complete frame"),
            (b'R', "qnn".into())
        );
    }

    #[tokio::test]
    async fn pool_drops_engine_on_idle_expiry_and_clear() {
        let pool = SpeechPool::with_idle_timeout(Duration::from_millis(40));
        let (engine, _peer, _err) = pair_engine();
        let generation = pool.take("qnn").1;
        assert!(pool.put("qnn", engine, generation));
        assert!(pool.is_warm());
        tokio::time::sleep(Duration::from_millis(90)).await;
        assert!(!pool.is_warm());

        let (engine, _peer, _err) = pair_engine();
        let generation = pool.take("cpu").1;
        assert!(pool.put("cpu", engine, generation));
        pool.clear();
        assert!(!pool.is_warm());
        // Returning an engine with a stale generation is rejected.
        let (stale, _peer, _err) = pair_engine();
        assert!(!pool.put("cpu", stale, generation));
        assert!(!pool.is_warm());
    }

    #[tokio::test]
    async fn in_progress_utterance_is_flushed_and_discarded_before_reuse() {
        let pool = SpeechPool::with_idle_timeout(Duration::from_secs(60));
        let (engine, mut peer, _err) = pair_engine();
        let generation = pool.take("qnn").1;
        let server = tokio::spawn(async move {
            // Expect end marker (count = 0), then emit a partial and final.
            let count = peer.read_u32_le().await.expect("end marker");
            assert_eq!(count, 0);
            write_frame(&mut peer, b'P', "partial").await;
            write_frame(&mut peer, b'F', "discard me").await;
            peer
        });
        assert!(flush_and_return(engine, "qnn", true, 0, &pool, generation).await);
        let _peer = server.await.expect("peer task");
        assert!(pool.is_warm());
        let (reused, _) = pool.take("qnn");
        assert!(reused.is_some());
        if let Some(engine) = reused {
            engine.shutdown_quiet().await;
        }
    }

    #[tokio::test]
    async fn failed_flush_never_returns_engine_to_pool() {
        let pool = SpeechPool::with_idle_timeout(Duration::from_secs(60));
        let (engine, peer, _err) = pair_engine();
        let generation = pool.take("qnn").1;
        // Close peer immediately so reading the final frame hits EOF.
        drop(peer);
        assert!(!flush_and_return(engine, "qnn", true, 0, &pool, generation).await);
        assert!(!pool.is_warm());
    }

    #[test]
    fn frame_queue_drops_oldest_before_ready_and_reports_full_after_ready() {
        let queue = FrameQueue::new();
        for i in 0..(QUEUE_CAPACITY + 5) {
            let outcome = queue.push(Frame {
                pcm: vec![i as u8; 2],
                protected: false,
            });
            assert_eq!(outcome, FeedOutcome::Sent);
        }
        queue.mark_ready();
        assert_eq!(
            queue.push(Frame {
                pcm: vec![0, 0],
                protected: false,
            }),
            FeedOutcome::Full
        );
        queue.close();
        assert_eq!(
            queue.push(Frame {
                pcm: vec![0, 0],
                protected: false,
            }),
            FeedOutcome::Closed
        );
    }

    #[tokio::test]
    async fn endpoint_captures_quiet_speech_and_endpoints_cleanly() {
        let mut endpoint = Endpoint::default();
        let mut sink = Vec::new();
        let quiet_speech: Vec<u8> = (0..320)
            .flat_map(|i| {
                let phase = (i as f32) * std::f32::consts::TAU / 32.0;
                ((phase.sin() * 450.0) as i16).to_le_bytes()
            })
            .collect();
        let silence = vec![0u8; 640];
        // A few silent frames stay buffered in pre-roll without writing.
        for _ in 0..3 {
            let ended = endpoint
                .push(
                    &mut sink,
                    Frame {
                        pcm: silence.clone(),
                        protected: false,
                    },
                    "",
                )
                .await
                .unwrap();
            assert!(!ended);
        }
        assert!(sink.is_empty());
        // Quiet conversational speech wakes the endpoint immediately.
        let ended = endpoint
            .push(
                &mut sink,
                Frame {
                    pcm: quiet_speech,
                    protected: false,
                },
                "",
            )
            .await
            .unwrap();
        assert!(!ended);
        assert!(!sink.is_empty());
        // 520 ms (26 frames of 20 ms) of silence finishes the utterance.
        let mut ended = false;
        for _ in 0..26 {
            ended = endpoint
                .push(
                    &mut sink,
                    Frame {
                        pcm: silence.clone(),
                        protected: false,
                    },
                    "",
                )
                .await
                .unwrap();
        }
        assert!(ended);
    }
}
