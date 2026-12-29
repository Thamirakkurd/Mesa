//! Managed persistent Vekol Kurdish TTS worker (loopback `127.0.0.1:9933`) so
//! Sorani speech synthesis keeps `vekol-edge-v4.onnx` warm in RAM (~0.4 s per
//! sentence instead of ~2.5 s cold Python + ONNX load on every reply).

use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_core::now_ms;
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;

use super::{TTS_VOICES_DIR, VEKOL_VENV, VEKOL_VOICE_ID};
use crate::procmon::online_cpus;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

/// Loopback port for the managed Vekol TTS HTTP worker.
pub const VEKOL_SERVER_PORT: u16 = 9933;
const VEKOL_HEALTH_URL: &str = "http://127.0.0.1:9933/health";
const VEKOL_SPEAK_URL: &str = "http://127.0.0.1:9933/speak";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Minimal loopback-only HTTP server keeping `VekolEdge` warm in memory.
/// Exits automatically after 10 minutes without a request to free RAM.
const VEKOL_SERVER_PY: &str = r#"
import io, os, sys, threading, time, wave
from http.server import BaseHTTPRequestHandler, HTTPServer
import numpy as np

voice_dir = sys.argv[1]
port = int(sys.argv[2])
threads = int(sys.argv[3])
sys.path.insert(0, voice_dir)
from vekol_edge import VekolEdge, SR

tts = VekolEdge(model_dir=voice_dir, threads=threads)
lock = threading.Lock()
last_used = [time.monotonic()]

class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass
    def do_GET(self):
        if self.path == "/health":
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"ok")
        else:
            self.send_response(404)
            self.end_headers()
    def do_POST(self):
        if self.path != "/speak":
            self.send_response(404)
            self.end_headers()
            return
        n = int(self.headers.get("Content-Length", "0"))
        text = self.rfile.read(n).decode("utf-8", errors="ignore").strip()
        if not text:
            self.send_response(400)
            self.end_headers()
            return
        with lock:
            last_used[0] = time.monotonic()
            audio = tts.speak(text)
            buf = io.BytesIO()
            with wave.open(buf, "wb") as w:
                w.setnchannels(1)
                w.setsampwidth(2)
                w.setframerate(SR)
                w.writeframes((np.clip(audio, -1, 1) * 32767).astype("<i2").tobytes())
            data = buf.getvalue()
        self.send_response(200)
        self.send_header("Content-Type", "audio/wav")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

srv = HTTPServer(("127.0.0.1", port), Handler)

def watchdog():
    while True:
        time.sleep(30)
        if time.monotonic() - last_used[0] > 600:
            os._exit(0)

threading.Thread(target=watchdog, daemon=True).start()
srv.serve_forever()
"#;

struct VekolState {
    child: Option<Child>,
    pid: i32,
    last_used_ms: u64,
}

impl VekolState {
    fn new() -> Self {
        Self {
            child: None,
            pid: 0,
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

/// Shared handle to the managed persistent Vekol Sorani TTS worker.
pub struct VekolServerService {
    state: Arc<Mutex<VekolState>>,
    start_lock: AsyncMutex<()>,
}

impl Default for VekolServerService {
    fn default() -> Self {
        Self::new()
    }
}

impl VekolServerService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(VekolState::new())),
            start_lock: AsyncMutex::new(()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, VekolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_running(&self) -> bool {
        self.lock_state().alive()
    }

    fn touch(&self) {
        self.lock_state().last_used_ms = now_ms();
    }

    /// Start the warm Vekol worker in the background ahead of the first reply.
    pub async fn prewarm(&self, launcher: &ShellLauncher) {
        if let Err(err) = self.ensure_running(launcher).await {
            log::debug!("vekol-server prewarm skipped: {err}");
        }
    }

    /// Synthesize Sorani Kurdish `text` into 24 kHz WAV bytes via the warm worker.
    pub async fn synthesize_wav(
        &self,
        launcher: &ShellLauncher,
        text: &str,
    ) -> Result<Vec<u8>, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("Empty TTS text".to_owned());
        }
        self.ensure_running(launcher).await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| err.to_string())?;
        let resp = client
            .post(VEKOL_SPEAK_URL)
            .header("content-type", "text/plain; charset=utf-8")
            .body(trimmed.to_owned())
            .send()
            .await
            .map_err(|err| format!("vekol-server request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!("vekol-server HTTP {}", resp.status().as_u16()));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| format!("vekol-server read failed: {err}"))?;
        if bytes.len() < 44 || &bytes[..4] != b"RIFF" {
            return Err("vekol-server returned invalid WAV".to_owned());
        }
        self.touch();
        Ok(bytes.to_vec())
    }

    async fn ensure_running(&self, launcher: &ShellLauncher) -> Result<(), String> {
        let _guard = self.start_lock.lock().await;
        if self.is_running() && probe_alive().await {
            self.touch();
            return Ok(());
        }
        self.stop_child().await;
        let threads = (online_cpus() as u32).clamp(2, 4);
        let voice_dir = format!("{TTS_VOICES_DIR}/{VEKOL_VOICE_ID}");
        let py_bin = format!("{VEKOL_VENV}/bin/python");
        let plan = build_exec_plan(
            launcher,
            &LaunchOptions {
                cols: 80,
                rows: 24,
                workspace: None,
                guest_cwd: Some("/root".to_owned()),
                exec: Some(GuestExec {
                    script: "OMP_NUM_THREADS=\"$1\" exec \"$2\" -c \"$3\" \"$4\" \"$5\" \"$1\""
                        .to_owned(),
                    args: vec![
                        threads.to_string(),
                        py_bin,
                        VEKOL_SERVER_PY.to_owned(),
                        voice_dir,
                        VEKOL_SERVER_PORT.to_string(),
                    ],
                }),
                extra_env: Vec::new(),
            },
        )
        .map_err(|err| err.to_string())?;
        let child = plan
            .into_tokio_command(&[])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| format!("vekol-server spawn failed: {err}"))?;
        let pid = child.id().unwrap_or(0) as i32;
        {
            let mut state = self.lock_state();
            state.child = Some(child);
            state.pid = pid;
            state.last_used_ms = now_ms();
        }
        let deadline = tokio::time::Instant::now() + STARTUP_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if !self.is_running() {
                self.stop_child().await;
                return Err("vekol-server exited during startup".to_owned());
            }
            if probe_alive().await {
                self.touch();
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        self.stop_child().await;
        Err("vekol-server timed out during startup".to_owned())
    }

    /// Stop the warm Vekol worker cleanly (`killpg` TERM then KILL).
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
    client
        .get(VEKOL_HEALTH_URL)
        .send()
        .await
        .is_ok_and(|resp| resp.status().is_success())
}
