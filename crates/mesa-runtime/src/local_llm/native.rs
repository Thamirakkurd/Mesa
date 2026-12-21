//! Android-native inference. One model is kept warm. Each turn owns the pipe
//! through its end marker. On interruption a separate task drains to that
//! boundary under the same exclusive lease, or retires the worker on failure.
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use mesa_core::now_ms;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, Mutex as AsyncMutex, OwnedMutexGuard as Lease};
use tokio_util::sync::CancellationToken;

use super::server::{rss_mb_for_pid, take_utf8_text, trim_tail};
use super::{normalize_ctx, normalize_threads, normalize_threads_batch, WORKER};
use crate::provider::ChunkSource;

const MAX_FRAME: usize = 16 * 1024 * 1024;
/// How long an interrupted turn may take to reach its end marker. The worker
/// can only stop between batches, and killing it costs a full model reload.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, PartialEq, Eq)]
pub struct EnsureRequest {
    pub path: PathBuf,
    /// Only set by Assistant. Part of the worker cache key.
    pub projector: Option<PathBuf>,
    /// Optional speculative decoding draft GGUF.
    pub draft_path: Option<PathBuf>,
    /// App-private cache directory for OpenCL compiled kernels and driver temp files.
    pub cache_dir: Option<PathBuf>,
    pub model_file: String,
    pub ctx: u32,
    pub threads: u32,
    pub threads_batch: u32,
    pub flash_attn: bool,
    pub cache_reuse: u32,
    pub cpu_only: bool,
}

pub struct LocalLlmEnsure {
    pub service: Arc<LocalLlmService>,
    pub request: EnsureRequest,
    /// Cancel any active local turn immediately before waiting on the worker lease.
    pub preempt: bool,
}

struct Worker {
    config: EnsureRequest,
    process: Child,
    input: ChildStdin,
    output: mpsc::Receiver<Vec<u8>>,
}

#[derive(Default)]
struct Status {
    model: String,
    backend: String,
    pid: i32,
    last_use: u64,
    error: String,
    stop: CancellationToken,
    model_path: Option<PathBuf>,
    draft_path: Option<PathBuf>,
    turn_cancel: CancellationToken,
    preempt_kill: bool,
}

#[derive(Default)]
pub struct LocalLlmService {
    worker: Arc<AsyncMutex<Option<Worker>>>,
    pub(crate) download: Arc<AsyncMutex<()>>,
    status: Mutex<Status>,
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
            if let Some(worker) = guard.as_mut() {
                if !matches!(worker.process.try_wait(), Ok(None)) {
                    *guard = None;
                    self.offline("Local engine stopped. Retry to reload the model.");
                }
            }
        }
        self.status().pid != 0
    }

    fn offline(&self, error: &str) {
        *self.status() = Status {
            error: error.to_owned(),
            ..Status::default()
        };
    }

    pub fn running_model(&self) -> String {
        self.status().model.clone()
    }

    pub fn backend(&self) -> String {
        self.status().backend.clone()
    }

    pub fn last_error(&self) -> String {
        self.status().error.clone()
    }

    pub fn rss_mb(&self) -> u32 {
        let pid = self.status().pid;
        rss_mb_for_pid(pid)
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

    /// Hint the kernel to re-populate mmap'd model pages after returning to the foreground.
    pub fn advise_resident(&self) {
        let paths: Vec<PathBuf> = {
            let status = self.status();
            if status.pid == 0 {
                return;
            }
            status
                .model_path
                .iter()
                .chain(status.draft_path.iter())
                .cloned()
                .collect()
        };
        if paths.is_empty() {
            return;
        }
        tokio::task::spawn_blocking(move || advise_files_willneed(&paths));
    }

    pub async fn stop(&self) {
        self.status().stop.cancel();
        let mut guard = self.worker.lock().await;
        if let Some(mut worker) = guard.take() {
            let _ = worker.process.kill().await;
        }
        self.offline("");
    }
}

fn advise_files_willneed(paths: &[PathBuf]) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        for path in paths {
            if let Ok(file) = std::fs::File::open(path) {
                // Best-effort hint so Android re-populates evicted model pages early.
                unsafe {
                    libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_WILLNEED);
                }
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = paths;
    }
}

fn worker_args(config: &EnsureRequest, safe: bool) -> Vec<String> {
    let mut args = vec![
        "-c".to_owned(),
        normalize_ctx(config.ctx).to_string(),
        "-t".to_owned(),
        normalize_threads(config.threads).to_string(),
        "-tb".to_owned(),
        normalize_threads_batch(config.threads_batch).to_string(),
        "-np".to_owned(),
        "1".to_owned(),
        // One physical batch per step, so an interruption never waits for more.
        "-b".to_owned(),
        "512".to_owned(),
        "-ub".to_owned(),
        "512".to_owned(),
        "-cram".to_owned(),
        "512".to_owned(),
        "--jinja".to_owned(),
        "--fit".to_owned(),
        "off".to_owned(),
        "-ngl".to_owned(),
        if safe { "0" } else { "99" }.to_owned(),
    ];
    if safe {
        args.push("--no-warmup".to_owned());
    }
    if let Some(file) = &config.projector {
        args.push("--mmproj".to_owned());
        args.push(file.to_string_lossy().into_owned());
        if safe {
            args.push("--no-mmproj-offload".to_owned());
        }
    } else {
        args.push("--no-mmproj".to_owned());
    }
    if let Some(draft) = &config.draft_path {
        args.push("--model-draft".to_owned());
        args.push(draft.to_string_lossy().into_owned());
        args.push("-ngld".to_owned());
        args.push(if safe { "0" } else { "99" }.to_owned());
    }
    if !safe && config.flash_attn {
        args.extend(["-fa", "on", "-ctk", "q8_0", "-ctv", "q8_0"].map(String::from));
    } else {
        args.extend(["-fa", "off"].map(String::from));
    }
    if config.cache_reuse > 0 {
        args.push("--cache-reuse".to_owned());
        args.push(config.cache_reuse.to_string());
    }
    args
}

async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>, String> {
    let len = reader.read_u32_le().await.map_err(|e| e.to_string())? as usize;
    if len > MAX_FRAME {
        return Err("Invalid local response length".to_owned());
    }
    let mut data = vec![0; len];
    reader
        .read_exact(&mut data)
        .await
        .map_err(|e| e.to_string())?;
    Ok(data)
}

async fn start(config: &EnsureRequest, safe: bool) -> Result<(Worker, String), String> {
    let binary = WORKER.get().ok_or("Native engine unavailable")?;
    let mut command = Command::new(binary);
    command
        .env_clear()
        .arg("-m")
        .arg(&config.path)
        .args(worker_args(config, safe))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = &config.cache_dir {
        let tmp = dir.join("tmp");
        let _ = tokio::fs::create_dir_all(dir).await;
        let _ = tokio::fs::create_dir_all(&tmp).await;
        command
            .env("MESA_CL_CACHE_DIR", dir)
            .env("TMPDIR", &tmp)
            .env("HOME", dir)
            .env("XDG_CACHE_HOME", dir);
    }
    if safe {
        command.env("MESA_CPU_ONLY", "1");
    }
    let mut process = command.spawn().map_err(|e| e.to_string())?;
    let input = process.stdin.take().ok_or("Missing model input")?;
    let mut output = process.stdout.take().ok_or("Missing model output")?;
    let mut stderr = process.stderr.take().ok_or("Missing model diagnostics")?;
    let log = tokio::spawn(async move {
        let mut tail = String::new();
        let mut carry = Vec::new();
        let mut buf = [0; 4096];
        while let Ok(len) = stderr.read(&mut buf).await {
            if len == 0 {
                break;
            }
            carry.extend_from_slice(&buf[..len]);
            tail.push_str(&take_utf8_text(&mut carry));
            trim_tail(&mut tail, 1536);
        }
        tail
    });
    let ready = tokio::time::timeout(Duration::from_secs(120), read_frame(&mut output)).await;
    let backend = match ready {
        Ok(Ok(frame)) if matches!(&frame[..], b"CPU" | b"GPU" | b"NPU") => {
            String::from_utf8_lossy(&frame).to_string()
        }
        Err(_) => return Err("Model preparation exceeded two minutes".to_owned()),
        _ => {
            let _ = process.start_kill();
            let status = process.wait().await.map_err(|e| e.to_string())?;
            let tail = log.await.unwrap_or_default();
            return Err(format!("Native engine exited ({status})\n{}", tail.trim()));
        }
    };
    // recv() is cancel safe. Keep the frame header and body together even
    // if an interrupt lands halfway through read_exact.
    let (tx, frames) = mpsc::channel(4);
    tokio::spawn(async move {
        while let Ok(frame) = read_frame(&mut output).await {
            if tx.send(frame).await.is_err() {
                break;
            }
        }
    });
    let worker = Worker {
        config: config.clone(),
        process,
        input,
        output: frames,
    };
    Ok((worker, backend))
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
            if worker.config == self.request && matches!(worker.process.try_wait(), Ok(None)) {
                self.service.touch();
                return Ok(guard);
            }
            let _ = worker.process.kill().await;
        }
        *guard = None;
        self.service.offline("");
        let stop = self.service.status().stop.clone();
        let load = async {
            let meta = tokio::fs::symlink_metadata(&self.request.path)
                .await
                .map_err(|_| "Model file missing. Import it again.")?;
            if !meta.is_file() || meta.len() < 32 {
                return Err("Invalid model file. Import a complete GGUF file.".to_owned());
            }
            if let Some(projector) = &self.request.projector {
                let meta = tokio::fs::symlink_metadata(projector)
                    .await
                    .map_err(|_| "Missing vision projector. Check Assistant screen capture.")?;
                if !meta.is_file() || meta.len() < 32 || projector == &self.request.path {
                    return Err("Invalid vision projector. Choose the matching GGUF.".into());
                }
            }
            let mut effective = self.request.clone();
            if let Some(draft) = &effective.draft_path {
                let valid = match tokio::fs::symlink_metadata(draft).await {
                    Ok(meta) => meta.is_file() && meta.len() >= 32 && draft != &effective.path,
                    Err(_) => false,
                };
                if !valid {
                    effective.draft_path = None;
                }
            }
            let (worker, backend) = match start(&effective, effective.cpu_only).await {
                Err(first) if effective.draft_path.is_some() => {
                    effective.draft_path = None;
                    match start(&effective, effective.cpu_only).await {
                        Ok(ok) => ok,
                        Err(no_draft) if !effective.cpu_only => {
                            start(&effective, true).await.map_err(|last| {
                                format!("{first}\nNo-draft retry: {no_draft}\nCPU retry: {last}")
                            })?
                        }
                        Err(no_draft) => {
                            return Err(format!("{first}\nNo-draft retry: {no_draft}"));
                        }
                    }
                }
                Err(first) if !effective.cpu_only => start(&effective, true)
                    .await
                    .map_err(|last| format!("{first}\nCPU retry: {last}"))?,
                result => result?,
            };
            Ok((worker, backend, effective.draft_path))
        };
        let result = tokio::select! {
            _ = stop.cancelled() => return Err("Local model load stopped".to_owned()),
            result = load => result,
        };
        match result {
            Ok((mut worker, backend, active_draft)) => {
                // Keep the requested config as the cache key so a degraded draft
                // fallback is not retried on every subsequent turn.
                worker.config = self.request.clone();
                let mut status = self.service.status();
                status.pid = worker.process.id().unwrap_or_default() as i32;
                status.model.clone_from(&self.request.model_file);
                status.backend = backend;
                status.last_use = now_ms();
                status.model_path = Some(self.request.path.clone());
                status.draft_path = active_draft;
                status.preempt_kill = false;
                *guard = Some(worker);
                Ok(guard)
            }
            Err(err) => {
                self.service.offline(&err);
                Err(err)
            }
        }
    }

    pub fn prewarm(&self, cancel: CancellationToken) {
        let engine = Self {
            service: self.service.clone(),
            request: self.request.clone(),
            preempt: false,
        };
        tokio::spawn(async move {
            // Do not evict another chat's warm model or queue behind a busy turn.
            let Ok(guard) = engine.service.worker.clone().try_lock_owned() else {
                return;
            };
            if guard.is_some() {
                return;
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                _ = engine.load(guard) => {}
            }
        });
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
            .is_some_and(|worker| worker.config != self.request)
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
        let input = &mut stream.worker()?.input;
        input
            .write_u32_le(payload.len() as u32)
            .await
            .map_err(io_error)?;
        input.write_all(payload).await.map_err(io_error)?;
        stream.submitted = true;
        Ok(stream)
    }
}

fn io_error(error: std::io::Error) -> String {
    format!("Local engine stopped: {error}")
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
            let drain = async {
                let worker = lease.as_mut()?;
                worker.input.write_u32_le(u32::MAX).await.ok()?;
                while let Some(frame) = worker.output.recv().await {
                    if frame.is_empty() {
                        return Some(());
                    }
                }
                None
            };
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
        let reader = &mut self.worker()?.output;
        let frame = tokio::select! {
            _ = stop.cancelled() => return Err("Local model stopped".to_owned()),
            _ = turn_cancel.cancelled() => return Err("Local model interrupted".to_owned()),
            frame = reader.recv() => frame.ok_or("Local engine stopped")?,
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
            if !reader
                .recv()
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

    #[tokio::test]
    async fn pipe_keeps_frames_separate_and_rejects_bad_lengths() {
        let mut valid = &b"\x03\0\0\0CPU\0\0\0\0"[..];
        assert_eq!(read_frame(&mut valid).await.unwrap(), b"CPU");
        assert!(read_frame(&mut valid).await.unwrap().is_empty());
        assert!(read_frame(&mut &b"\xff\xff\xff\xff"[..]).await.is_err());
        assert!(read_frame(&mut &b"\x04\0\0\0hi"[..]).await.is_err());
    }

    #[test]
    fn worker_args_configure_warmup_cache_ram_and_draft_model() {
        let mut request = EnsureRequest {
            projector: None,
            draft_path: None,
            cache_dir: None,
            path: PathBuf::from("/data/model.gguf"),
            model_file: "model.gguf".to_owned(),
            cpu_only: false,
            threads: 2,
            threads_batch: 4,
            ctx: 4096,
            flash_attn: true,
            cache_reuse: 128,
        };
        let cpu_args = worker_args(&request, true);
        assert!(cpu_args.iter().any(|arg| arg == "--no-mmproj"));
        assert!(cpu_args.windows(2).any(|pair| pair == ["-ngl", "0"]));
        assert!(cpu_args.windows(2).any(|pair| pair == ["-fa", "off"]));
        assert!(cpu_args.windows(2).any(|pair| pair == ["-cram", "512"]));
        assert!(cpu_args.iter().any(|arg| arg == "--no-warmup"));
        assert!(!cpu_args.iter().any(|arg| arg == "q8_0"));

        let gpu_args = worker_args(&request, false);
        assert!(gpu_args.iter().any(|arg| arg == "q8_0"));
        assert!(gpu_args.windows(2).any(|pair| pair == ["-cram", "512"]));
        assert!(!gpu_args.iter().any(|arg| arg == "--no-warmup"));

        request.draft_path = Some("/data/draft.gguf".into());
        let draft_gpu = worker_args(&request, false);
        assert!(draft_gpu
            .windows(2)
            .any(|pair| pair == ["--model-draft", "/data/draft.gguf"]));
        assert!(draft_gpu.windows(2).any(|pair| pair == ["-ngld", "99"]));
        assert!(worker_args(&request, true)
            .windows(2)
            .any(|pair| pair == ["-ngld", "0"]));

        request.projector = Some("/data/mmproj.gguf".into());
        let paired = worker_args(&request, true);
        assert!(paired
            .windows(2)
            .any(|pair| pair == ["--mmproj", "/data/mmproj.gguf"]));
        assert!(paired.iter().any(|arg| arg == "--no-mmproj-offload"));
        assert!(!paired.iter().any(|arg| arg == "--no-mmproj"));
        assert!(!worker_args(&request, false)
            .iter()
            .any(|arg| arg == "--no-mmproj-offload"));
    }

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
}
