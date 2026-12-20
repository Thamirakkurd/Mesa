//! Managed persistent `whisper-server` (loopback `127.0.0.1:9932`) so
//! local voice-to-text keeps the selected GGML model warm in RAM instead of
//! cold-starting `whisper-cli` in PRoot on every utterance.

use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_core::now_ms;
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;

use crate::procmon::online_cpus;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

/// Loopback port for the managed `whisper-server`.
pub const WHISPER_SERVER_PORT: u16 = 9932;
/// Base health check URL.
pub const WHISPER_HEALTH_URL: &str = "http://127.0.0.1:9932/";
/// Inference endpoint accepting multipart/form-data WAV uploads.
pub const WHISPER_INFER_URL: &str = "http://127.0.0.1:9932/inference";
/// Startup health poll timeout.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(45);
/// Idle shutdown window (minutes).
pub const WHISPER_IDLE_MINUTES: u64 = 10;

struct WhisperState {
    child: Option<Child>,
    pid: i32,
    model_path: String,
    last_used_ms: u64,
}

impl WhisperState {
    fn new() -> Self {
        Self {
            child: None,
            pid: 0,
            model_path: String::new(),
            last_used_ms: 0,
        }
    }

    fn alive(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            self.pid = 0;
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.child = None;
                self.pid = 0;
                false
            }
        }
    }
}

/// Shared handle to the managed persistent `whisper-server`.
pub struct WhisperServerService {
    state: Arc<Mutex<WhisperState>>,
    start_lock: AsyncMutex<()>,
}

impl Default for WhisperServerService {
    fn default() -> Self {
        Self::new()
    }
}

impl WhisperServerService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(WhisperState::new())),
            start_lock: AsyncMutex::new(()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, WhisperState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_running(&self) -> bool {
        self.lock_state().alive()
    }

    pub fn last_used_ms(&self) -> u64 {
        self.lock_state().last_used_ms
    }

    pub fn touch(&self) {
        self.lock_state().last_used_ms = now_ms();
    }

    /// Ensure `whisper-server` is running with `model_guest_path`, then POST
    /// the WAV bytes to `/inference` (loopback, `no_proxy`).
    pub async fn transcribe_wav(
        &self,
        launcher: &ShellLauncher,
        model_guest_path: &str,
        wav_bytes: Vec<u8>,
    ) -> Result<String, String> {
        self.ensure_running(launcher, model_guest_path).await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|err| err.to_string())?;
        let boundary = "----MesaWhisperBoundary9f3a";
        let mut body = Vec::with_capacity(wav_bytes.len() + 512);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            b"Content-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n",
        );
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            b"Content-Disposition: form-data; name=\"temperature\"\r\n\r\n0.0\r\n",
        );
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n\
              Content-Type: audio/wav\r\n\r\n",
        );
        body.extend_from_slice(&wav_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let resp = client
            .post(WHISPER_INFER_URL)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|err| format!("whisper-server request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!("whisper-server HTTP {}", resp.status().as_u16()));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|err| format!("whisper-server bad JSON: {err}"))?;
        self.touch();
        Ok(body
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned())
    }

    /// Start (or restart) `whisper-server` if missing, dead, or model changed.
    async fn ensure_running(
        &self,
        launcher: &ShellLauncher,
        model_guest_path: &str,
    ) -> Result<(), String> {
        let _guard = self.start_lock.lock().await;
        let matches = {
            let mut state = self.lock_state();
            state.alive() && state.model_path == model_guest_path
        };
        if matches && probe_alive().await {
            self.touch();
            return Ok(());
        }
        self.stop_child().await;
        let threads = (online_cpus() as u32).clamp(1, 6);
        let plan = build_exec_plan(
            launcher,
            &LaunchOptions {
                no_seccomp: false,
                cols: 80,
                rows: 24,
                workspace: None,
                guest_cwd: Some("/root".to_owned()),
                exec: Some(GuestExec {
                    script: "exec \"$@\"".to_owned(),
                    args: vec![
                        "whisper-server".to_owned(),
                        "--host".to_owned(),
                        "127.0.0.1".to_owned(),
                        "--port".to_owned(),
                        WHISPER_SERVER_PORT.to_string(),
                        "-m".to_owned(),
                        model_guest_path.to_owned(),
                        "-t".to_owned(),
                        threads.to_string(),
                    ],
                }),
                extra_env: Vec::new(),
            },
        )
        .map_err(|err| err.to_string())?;
        let mut child = plan
            .into_tokio_command(&[])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| format!("whisper-server spawn failed: {err}"))?;
        let pid = child.id().unwrap_or(0) as i32;
        {
            let mut state = self.lock_state();
            state.child = Some(child);
            state.pid = pid;
            state.model_path = model_guest_path.to_owned();
            state.last_used_ms = now_ms();
        }
        let deadline = tokio::time::Instant::now() + STARTUP_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if !self.is_running() {
                self.stop_child().await;
                return Err("whisper-server exited during startup".to_owned());
            }
            if probe_alive().await {
                self.touch();
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        self.stop_child().await;
        Err("whisper-server timed out during startup".to_owned())
    }

    /// Stop `whisper-server` cleanly (`killpg` TERM then KILL).
    pub async fn stop(&self) {
        let _guard = self.start_lock.lock().await;
        self.stop_child().await;
    }

    async fn stop_child(&self) {
        let (mut child, pid) = {
            let mut state = self.lock_state();
            (state.child.take(), std::mem::replace(&mut state.pid, 0))
        };
        if pid > 0 {
            unsafe {
                libc::killpg(pid, libc::SIGTERM);
            }
        }
        if let Some(mut child) = child.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            if pid > 0 {
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            let _ = child.wait().await;
        }
        self.lock_state().model_path.clear();
    }
}

async fn probe_alive() -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
    else {
        return false;
    };
    client.get(WHISPER_HEALTH_URL).send().await.is_ok()
}
