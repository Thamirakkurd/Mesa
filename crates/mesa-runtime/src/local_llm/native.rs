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

#[derive(Clone, PartialEq, Eq)]
pub struct EnsureRequest {
    pub path: PathBuf,
    /// Only set by Assistant. Part of the worker cache key.
    pub projector: Option<PathBuf>,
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

    pub async fn stop(&self) {
        self.status().stop.cancel();
        let mut guard = self.worker.lock().await;
        if let Some(mut worker) = guard.take() {
            let _ = worker.process.kill().await;
        }
        self.offline("");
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
        "--jinja".to_owned(),
        "--fit".to_owned(),
        "off".to_owned(),
        "-ngl".to_owned(),
        if safe { "0" } else { "99" }.to_owned(),
    ];
    if let Some(file) = &config.projector {
        args.push("--mmproj".to_owned());
        args.push(file.to_string_lossy().into_owned());
        if safe {
            args.push("--no-mmproj-offload".to_owned());
        }
    } else {
        args.push("--no-mmproj".to_owned());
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
        Ok(Ok(frame)) if frame == b"CPU" || frame == b"GPU + CPU" => {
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
            match start(&self.request, self.request.cpu_only).await {
                Err(first) if !self.request.cpu_only => start(&self.request, true)
                    .await
                    .map_err(|last| format!("{first}\nCPU retry: {last}")),
                result => result,
            }
        };
        let result = tokio::select! {
            _ = stop.cancelled() => return Err("Local model load stopped".to_owned()),
            result = load => result,
        };
        match result {
            Ok((worker, backend)) => {
                let mut status = self.service.status();
                status.pid = worker.process.id().unwrap_or_default() as i32;
                status.model.clone_from(&self.request.model_file);
                status.backend = backend;
                status.last_use = now_ms();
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
        let mut stream = NativeStream {
            guard: Some(guard),
            submitted: false,
            service: &self.service,
            stop: self.service.status().stop.clone(),
            completed: false,
        };
        let input = &mut stream.worker()?.input;
        input
            .write_u32_le(payload.len() as u32)
            .await
            .map_err(io_error)?;
        input.write_all(&payload).await.map_err(io_error)?;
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
        if !self.submitted || self.stop.is_cancelled() {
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
                tokio::time::timeout(Duration::from_secs(2), drain).await,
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

impl<S: ChunkSource + Send> ChunkSource for ProviderStream<'_, S> {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        let stream = match self {
            Self::Remote(remote) => return remote.next_chunk().await,
            Self::Local(stream) => stream,
        };
        if stream.completed {
            return Ok(None);
        }
        let stop = stream.stop.clone();
        let reader = &mut stream.worker()?.output;
        let frame = tokio::select! {
            _ = stop.cancelled() => return Err("Local model stopped".to_owned()),
            frame = reader.recv() => frame.ok_or("Local engine stopped")?,
        };
        if frame.is_empty() {
            stream.completed = true;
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
            stream.completed = true;
        }
        Ok(Some(frame))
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
    fn cpu_fallback_disables_accelerated_kernels_without_disabling_warmup() {
        let mut request = EnsureRequest {
            projector: None,
            path: PathBuf::from("/data/model.gguf"),
            model_file: "model.gguf".to_owned(),
            cpu_only: false,
            threads: 2,
            threads_batch: 4,
            ctx: 4096,
            flash_attn: true,
            cache_reuse: 128,
        };
        let args = worker_args(&request, true);
        assert!(args.iter().any(|arg| arg == "--no-mmproj"));
        assert!(args.windows(2).any(|pair| pair == ["-ngl", "0"]));
        assert!(args.windows(2).any(|pair| pair == ["-fa", "off"]));
        assert!(!args.iter().any(|arg| arg == "q8_0" || arg == "--no-warmup"));
        assert!(worker_args(&request, false).iter().any(|arg| arg == "q8_0"));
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
}
