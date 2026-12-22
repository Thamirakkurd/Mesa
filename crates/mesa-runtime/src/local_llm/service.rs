//! The one on-phone model that is kept loaded, and the turns that use it.
//!
//! A turn owns the engine until the end of its answer. When a turn is dropped, a
//! separate task first reads the rest of the answer, or retires the engine if that
//! fails, so the next turn never sees text that was meant for the last one.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use mesa_core::now_ms;
use mesa_proto::LocalProcessor;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard as Lease};
use tokio_util::sync::CancellationToken;

use super::worker::{EnsureRequest, Worker, MAX_FRAME};
use crate::provider::ChunkSource;

/// How long an interrupted turn may take to reach its end marker. The worker
/// can only stop between batches, and killing it costs a full model reload.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct LocalLlmEnsure {
    pub service: Arc<LocalLlmService>,
    pub request: EnsureRequest,
    /// Cancel any active local turn immediately before waiting on the worker lease.
    pub preempt: bool,
}

#[derive(Default)]
struct Status {
    model: String,
    backend: String,
    pid: i32,
    last_use: u64,
    error: String,
    stop: CancellationToken,
    /// The files in use, to keep them in memory.
    files: Vec<PathBuf>,
    boosted: bool,
    /// How long loading took, and where the model ended up.
    loaded: String,
    turn_cancel: CancellationToken,
    preempt_kill: bool,
}

#[derive(Default)]
pub struct LocalLlmService {
    pub(super) worker: Arc<AsyncMutex<Option<Worker>>>,
    pub(crate) download: Arc<AsyncMutex<()>>,
    status: Mutex<Status>,
    /// Whether a model answered sensibly on a chip. Asked once.
    checks: Mutex<Vec<(String, LocalProcessor, bool)>>,
}

impl LocalLlmService {
    pub fn new() -> Self {
        Self::default()
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_running(&self) -> bool {
        if let Ok(mut guard) = self.worker.try_lock() {
            if guard.as_mut().is_some_and(|worker| !worker.is_alive()) {
                *guard = None;
                self.offline("Local engine stopped. Retry to reload the model.");
            }
        }
        self.status().pid != 0
    }

    pub(super) fn offline(&self, error: &str) {
        *self.status() = Status {
            error: error.to_owned(),
            ..Status::default()
        };
    }

    pub fn remember_check(&self, model: &str, processor: LocalProcessor, sound: bool) {
        let mut checks = self.checks.lock().unwrap_or_else(PoisonError::into_inner);
        checks.retain(|(name, chip, _)| (name.as_str(), *chip) != (model, processor));
        checks.push((model.to_owned(), processor, sound));
    }

    fn check_result(&self, model: &str, processor: LocalProcessor) -> Option<bool> {
        let checks = self.checks.lock().unwrap_or_else(PoisonError::into_inner);
        let known = |(name, chip, _): &&(String, LocalProcessor, bool)| {
            (name.as_str(), *chip) == (model, processor)
        };
        checks.iter().find(known).map(|(.., sound)| *sound)
    }

    pub fn running_model(&self) -> String {
        self.status().model.clone()
    }

    /// Where the loaded model runs: `NPU`, `GPU` or `CPU`.
    pub fn backend(&self) -> String {
        self.status().backend.clone()
    }

    pub fn is_boosted(&self) -> bool {
        self.status().boosted
    }

    /// "Loaded in 9.4 s on the GPU." Empty while nothing is loaded.
    pub fn load_note(&self) -> String {
        self.status().loaded.clone()
    }

    pub fn last_error(&self) -> String {
        self.status().error.clone()
    }

    pub fn rss_mb(&self) -> u32 {
        let pid = self.status().pid;
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .map(|text| parse_rss_mb(&text))
            .unwrap_or(0)
    }

    pub fn touch(&self) {
        self.status().last_use = now_ms();
    }

    pub fn last_used_ms(&self) -> u64 {
        self.status().last_use
    }

    /// Interrupt the currently streaming local turn, optionally killing the worker on drop.
    pub fn preempt_active_turn(&self, kill_worker: bool) {
        let mut status = self.status();
        status.preempt_kill |= kill_worker;
        status.turn_cancel.cancel();
    }

    fn take_preempt_kill(&self) -> bool {
        std::mem::take(&mut self.status().preempt_kill)
    }

    /// Ask Android to bring the model back into memory. It quietly drops the pages of
    /// an app in the background, and the next answer would wait for all of them. The NPU
    /// and the GPU have their own copy: a second one would only push out other apps.
    pub fn advise_resident(&self) {
        let (files, backend) = {
            let status = self.status();
            (status.files.clone(), status.backend.clone())
        };
        if !files.is_empty() && backend == "CPU" {
            tokio::task::spawn_blocking(move || files.iter().for_each(|file| will_need(file)));
        }
    }

    pub async fn stop(&self) {
        self.status().stop.cancel();
        if let Some(mut worker) = self.worker.lock().await.take() {
            let _ = worker.process.kill().await;
        }
        self.offline("");
    }
}

fn will_need(path: &std::path::Path) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Ok(file) = std::fs::File::open(path) {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor stays open for the call, which only gives a hint.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_WILLNEED);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = path;
}

fn load_note(took: Duration, backend: &str, problems: &[String]) -> String {
    let mut note = format!("Loaded in {:.1} s on the {backend}.", took.as_secs_f32());
    if let Some(problem) = problems.first() {
        let reason = problem.lines().next().unwrap_or_default();
        note.push_str(&format!(" Tried first: {reason}"));
    }
    note
}

/// `VmRSS` out of `/proc/<pid>/status`, in megabytes.
fn parse_rss_mb(status: &str) -> u32 {
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<u32>().ok())
        .map_or(0, |kilobytes| kilobytes / 1024)
}

/// Check a file before handing it to the engine, which explains itself poorly.
async fn check_file(path: &std::path::Path, problem: &str) -> Result<(), String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_file() && meta.len() >= 32 => Ok(()),
        _ => Err(problem.to_owned()),
    }
}

impl LocalLlmEnsure {
    async fn acquire(&self) -> Result<Lease<Option<Worker>>, String> {
        if self.preempt && self.service.worker.try_lock().is_err() {
            let different_model = self.service.running_model() != self.request.model_file;
            self.service.preempt_active_turn(different_model);
        }
        let guard = self.service.worker.clone().lock_owned().await;
        self.load(guard).await
    }

    async fn load(
        &self,
        mut guard: Lease<Option<Worker>>,
    ) -> Result<Lease<Option<Worker>>, String> {
        if let Some(worker) = guard.as_mut() {
            if worker.request == self.request && worker.is_alive() {
                self.service.touch();
                return Ok(guard);
            }
            let _ = worker.process.kill().await;
        }
        *guard = None;
        self.service.offline("");
        let stop = self.service.status().stop.clone();
        let began = Instant::now();
        let started = tokio::select! {
            () = stop.cancelled() => return Err("Local model load stopped".to_owned()),
            started = self.start_somewhere() => started,
        };
        match started {
            Ok((worker, problems)) => {
                let loaded = load_note(began.elapsed(), &worker.backend, &problems);
                log::info!("{}: {loaded}", self.request.model_file);
                let mut status = self.service.status();
                status.loaded = loaded;
                status.pid = worker.process.id().unwrap_or_default() as i32;
                status.model.clone_from(&self.request.model_file);
                status.backend.clone_from(&worker.backend);
                status.boosted = worker.draft.is_some();
                status.last_use = now_ms();
                status.files = std::iter::once(self.request.path.clone())
                    .chain(worker.draft.clone())
                    .collect();
                status.preempt_kill = false;
                drop(status);
                *guard = Some(worker);
                Ok(guard)
            }
            Err(err) => {
                self.service.offline(&err);
                Err(err)
            }
        }
    }

    /// Try each processor in turn, first with the drafting file and then without.
    ///
    /// The worker remembers what was asked for, not what worked in the end, so a file
    /// that does not fit is not tried again on every turn.
    /// What went wrong before that comes along.
    async fn start_somewhere(&self) -> Result<(Worker, Vec<String>), String> {
        let request = &self.request;
        check_file(&request.path, "Model file missing. Import it again.").await?;
        if let Some(projector) = &request.projector {
            let problem = "Invalid vision projector. Choose the matching GGUF.";
            check_file(projector, problem).await?;
            if projector == &request.path {
                return Err(problem.to_owned());
            }
        }
        let has_draft = match &request.draft {
            Some(draft) => draft.path != request.path && check_file(&draft.path, "").await.is_ok(),
            None => false,
        };
        let mut problems = Vec::new();
        for processor in request.processors.iter().copied() {
            for with_draft in [true, false] {
                if with_draft && !has_draft {
                    continue;
                }
                match self.start_on(processor, with_draft).await {
                    Ok(worker) => return Ok((worker, problems)),
                    Err(err) => {
                        let extra = if with_draft { " with booster" } else { "" };
                        log::warn!("local model on {}{extra}: {err}", processor.label());
                        problems.push(format!("{}{extra}: {err}", processor.label()));
                    }
                }
            }
        }
        Err(problems.join("\n"))
    }

    /// Start on one processor. A chip that Mesa does not know yet for this model has to
    /// answer a simple question first: some drivers calculate wrongly.
    async fn start_on(
        &self,
        processor: LocalProcessor,
        with_draft: bool,
    ) -> Result<Worker, String> {
        let model = &self.request.model_file;
        let known = match processor {
            LocalProcessor::Cpu => Some(true),
            _ => self.service.check_result(model, processor),
        };
        if known == Some(false) {
            return Err("Gave a wrong answer before".to_owned());
        }
        let mut worker = Worker::start(&self.request, processor, with_draft).await?;
        if known.is_none() {
            let result = super::speed_test::check(&mut worker).await;
            self.service
                .remember_check(model, processor, result.is_ok());
            if let Err(err) = result {
                let _ = worker.process.kill().await;
                return Err(err);
            }
        }
        Ok(worker)
    }

    /// Load this model because the user is about to need it, in place of an idle one.
    /// `true` if it had to be loaded.
    pub async fn prepare(&self, cancel: &CancellationToken) -> bool {
        let work = async {
            let guard = self.service.worker.clone().lock_owned().await;
            let before = self.service.status().pid;
            self.load(guard).await.is_ok() && self.service.status().pid != before
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => false,
            loaded = work => loaded,
        }
    }

    pub async fn ensure(&self) -> Result<(), String> {
        drop(self.acquire().await?);
        Ok(())
    }

    pub async fn stream(&self, body: &serde_json::Value) -> Result<NativeStream<'_>, String> {
        let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        if payload.len() > MAX_FRAME {
            return Err("Local prompt too large. Try a shorter chat.".to_owned());
        }
        let guard = self.acquire().await?;
        self.submit(guard, &payload).await
    }

    /// Read a prompt into the engine's memory without writing an answer.
    ///
    /// Gives way to everyone: it never waits behind or interrupts another turn,
    /// and any real turn interrupts it. What was read so far stays usable.
    pub async fn read_ahead(
        &self,
        body: &serde_json::Value,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let Ok(guard) = self.service.worker.clone().try_lock_owned() else {
            return Err("engine busy".to_owned());
        };
        // Swapping models here would throw away a chat's warm engine.
        if guard
            .as_ref()
            .is_some_and(|worker| worker.request != self.request)
        {
            return Err("another model is loaded".to_owned());
        }
        let guard = self.load(guard).await?;
        let mut stream = self.submit(guard, &payload).await?;
        loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err("stopped".to_owned()),
                chunk = stream.next_chunk() => chunk?,
            };
            if chunk.is_none() {
                return Ok(());
            }
        }
    }

    async fn submit(
        &self,
        guard: Lease<Option<Worker>>,
        payload: &[u8],
    ) -> Result<NativeStream<'_>, String> {
        let turn_cancel = CancellationToken::new();
        let stop = {
            let mut status = self.service.status();
            status.preempt_kill = false;
            status.turn_cancel = turn_cancel.clone();
            status.stop.clone()
        };
        let mut stream = NativeStream {
            guard: Some(guard),
            submitted: false,
            service: &self.service,
            stop,
            turn_cancel,
            completed: false,
        };
        stream.worker()?.send(payload).await?;
        stream.submitted = true;
        Ok(stream)
    }
}

pub struct NativeStream<'a> {
    guard: Option<Lease<Option<Worker>>>,
    submitted: bool,
    service: &'a Arc<LocalLlmService>,
    stop: CancellationToken,
    turn_cancel: CancellationToken,
    completed: bool,
}

impl NativeStream<'_> {
    fn worker(&mut self) -> Result<&mut Worker, String> {
        self.guard
            .as_deref_mut()
            .and_then(Option::as_mut)
            .ok_or_else(|| "Engine stopped".to_owned())
    }
}

impl Drop for NativeStream<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let Some(mut lease) = self.guard.take() else {
            return;
        };
        let kill = !self.submitted
            || self.stop.is_cancelled()
            || (self.turn_cancel.is_cancelled() && self.service.take_preempt_kill());
        if kill {
            lease.take();
            self.service.offline("");
            return;
        }
        let service = self.service.clone();
        tokio::spawn(async move {
            let drain = async { lease.as_mut()?.interrupt().await };
            if !matches!(
                tokio::time::timeout(DRAIN_TIMEOUT, drain).await,
                Ok(Some(()))
            ) {
                lease.take();
                service.offline("");
            }
        });
    }
}

pub enum ProviderStream<'a, S> {
    Local(NativeStream<'a>),
    Remote(S),
}

impl ChunkSource for NativeStream<'_> {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        if self.completed {
            return Ok(None);
        }
        let stop = self.stop.clone();
        let turn_cancel = self.turn_cancel.clone();
        let worker = self.worker()?;
        let frame = tokio::select! {
            _ = stop.cancelled() => return Err("Local model stopped".to_owned()),
            _ = turn_cancel.cancelled() => return Err("Local model interrupted".to_owned()),
            frame = worker.receive() => frame.ok_or("Local engine stopped")?,
        };
        if frame.is_empty() {
            self.completed = true;
            return Ok(None);
        }
        if let Some(detail) = frame.strip_prefix(b"error ") {
            let text = String::from_utf8_lossy(detail);
            return Err(
                crate::provider::extract_error_message(&text).unwrap_or_else(|| text.into())
            );
        }
        if frame.as_slice() == b"data: [DONE]\n\n" {
            if !worker
                .receive()
                .await
                .ok_or("Missing local stream terminator")?
                .is_empty()
            {
                return Err("Invalid local stream terminator".to_owned());
            }
            self.completed = true;
        }
        Ok(Some(frame))
    }
}

impl<S: ChunkSource + Send> ChunkSource for ProviderStream<'_, S> {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        match self {
            Self::Remote(remote) => remote.next_chunk().await,
            Self::Local(stream) => stream.next_chunk().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preempt_active_turn_cancels_token_and_tracks_kill_flag() {
        let service = LocalLlmService::new();
        let token = CancellationToken::new();
        service.status().turn_cancel = token.clone();
        assert!(!token.is_cancelled());
        service.preempt_active_turn(false);
        assert!(token.is_cancelled());
        assert!(!service.take_preempt_kill());

        let token2 = CancellationToken::new();
        service.status().turn_cancel = token2.clone();
        service.preempt_active_turn(true);
        assert!(token2.is_cancelled());
        assert!(service.take_preempt_kill());
        assert!(!service.take_preempt_kill());
    }
    #[test]
    fn memory_use_is_read_in_megabytes() {
        let status = "Name:\tmesa_compute\nVmRSS:\t  204800 kB\nVmSize:\t 999 kB\n";
        assert_eq!(parse_rss_mb(status), 200);
        assert_eq!(parse_rss_mb("VmSize:\t 999 kB\n"), 0);
        assert_eq!(parse_rss_mb(""), 0);
    }

    #[tokio::test]
    async fn a_missing_model_is_explained() {
        let engine = LocalLlmEnsure {
            service: Arc::default(),
            request: crate::local_llm::worker::tests::request(),
            preempt: false,
        };
        let problem = engine.ensure().await.unwrap_err();
        assert!(problem.contains("Model file missing"), "{problem}");
        assert_eq!(engine.service.last_error(), problem);
    }
}
