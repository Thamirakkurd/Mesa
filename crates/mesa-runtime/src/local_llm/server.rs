//! Managed `llama-server` process: argument builder, spawn, health poll,
//! idle shutdown and the pinned guest install script.
//!
//! The binary lives only inside the Ubuntu PRoot guest (apt `llama.cpp` or
//! the pinned download below in `/root/.local/bin`); nothing llama-sized is
//! bundled into the APK or `jniLibs`.

use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_core::now_ms;
use mesa_proto::LOCAL_LLM_PORT;
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;

use super::models::guest_model_path;
use crate::procmon::online_cpus;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

/// Health endpoint of the managed server.
pub const HEALTH_URL: &str = "http://127.0.0.1:9931/health";

/// How long startup may take before the health poll gives up.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(90);

/// Default idle window before the server is stopped to save battery/RAM.
pub const DEFAULT_IDLE_MINUTES: u64 = 10;

/// Context sizes offered by the UI (`-c` values).
pub const ALLOWED_CTX: [u32; 3] = [4096, 8192, 16384];

/// Success sentinel printed by [`install_script`].
pub const INSTALL_SENTINEL: &str = "MESA_LLAMA_OK";

/// Pinned fallback release archive (used only when apt has no `llama.cpp`).
pub const LLAMA_RELEASE_URL: &str = concat!(
    "https://github.com/ggml-org/llama.cpp/releases/download/",
    "b5200/llama-b5200-bin-ubuntu-arm64.zip"
);

/// SHA-256 of the pinned archive at [`LLAMA_RELEASE_URL`] (verified against
/// the published b5200 ubuntu-arm64 asset). Update both constants together.
pub const LLAMA_ARCHIVE_SHA256: &str =
    "f22e51f23f1882ca67791d719f06ced7ab0b8aae4eaf0834fd37b04d742d738b";

/// Guest paths of the `llama-server` binary (apt, then pinned download).
pub const BINARY_GUEST_PATHS: [&str; 2] =
    ["/usr/bin/llama-server", "/root/.local/bin/llama-server"];

/// Normalize a requested context size to one of [`ALLOWED_CTX`].
pub fn normalize_ctx(ctx: u32) -> u32 {
    if ctx <= ALLOWED_CTX[0] {
        ALLOWED_CTX[0]
    } else if ctx <= ALLOWED_CTX[1] {
        ALLOWED_CTX[1]
    } else {
        ALLOWED_CTX[2]
    }
}

/// Default thread count: `min(4, online_cpus)`, at least 1.
pub fn default_threads() -> u32 {
    let cpus = online_cpus() as u32;
    cpus.clamp(1, 4)
}

/// Normalize a requested thread count (0 means "use the default").
pub fn normalize_threads(threads: u32) -> u32 {
    if threads == 0 {
        default_threads()
    } else {
        threads.clamp(1, 16)
    }
}

/// Exact `llama-server` argv (without the binary name) for one launch.
///
/// `ctx` is normalized to 4096/8192/16384 and `threads` 0 resolves to
/// `min(4, cpus)`, so the returned vector always has the pinned shape
/// `--host 127.0.0.1 --port 9931 -m <model> -c <ctx> -t <threads>`.
pub fn server_args(model_guest_path: &str, ctx: u32, threads: u32) -> Vec<String> {
    vec![
        "--host".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        LOCAL_LLM_PORT.to_string(),
        "-m".to_owned(),
        model_guest_path.to_owned(),
        "-c".to_owned(),
        normalize_ctx(ctx).to_string(),
        "-t".to_owned(),
        normalize_threads(threads).to_string(),
    ]
}

/// Pure idle check evaluated on the session tick: stop when the server has
/// been unused for at least `idle_minutes` (saturating, clock-skew safe).
pub fn should_idle_stop(last_used_ms: u64, now_ms: u64, idle_minutes: u64) -> bool {
    if last_used_ms == 0 {
        return false;
    }
    let idle_ms = idle_minutes.saturating_mul(60_000);
    now_ms.saturating_sub(last_used_ms) >= idle_ms
}

/// Parse `VmRSS` (kB) out of `/proc/<pid>/status` text into whole megabytes.
pub fn parse_rss_mb(status_text: &str) -> u32 {
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            return (kb / 1024) as u32;
        }
    }
    0
}

/// Read the resident set size of a host pid from `/proc` (0 when unavailable).
fn rss_mb_for_pid(pid: i32) -> u32 {
    if pid <= 0 {
        return 0;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(text) => parse_rss_mb(&text),
        Err(_) => 0,
    }
}

/// Guest install script: apt first, pinned verified download as fallback.
///
/// Prints [`INSTALL_SENTINEL`] only after `llama-server` resolves on PATH.
pub fn install_script() -> String {
    format!(
        "set -eu\nexport DEBIAN_FRONTEND=noninteractive\n\
         if command -v llama-server >/dev/null 2>&1; then echo {INSTALL_SENTINEL}; exit 0; fi\n\
         apt-get -o DPkg::Lock::Timeout=60 update\n\
         if apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends llama.cpp; then\n\
         \x20 command -v llama-server >/dev/null 2>&1 && {{ echo {INSTALL_SENTINEL}; exit 0; }}\n\
         fi\n\
         apt-get -o DPkg::Lock::Timeout=60 install -y \\\n\x20 --no-install-recommends curl ca-certificates unzip\n\
         curl -fL -o /tmp/mesa-llama.zip '{LLAMA_RELEASE_URL}'\n\
         echo '{LLAMA_ARCHIVE_SHA256}  /tmp/mesa-llama.zip' | sha256sum -c -\n\
         rm -rf /tmp/mesa-llama && mkdir -p /tmp/mesa-llama\n\
         unzip -oq /tmp/mesa-llama.zip -d /tmp/mesa-llama\n\
         mkdir -p /root/.local/bin /root/.local/lib\n\
         cp /tmp/mesa-llama/build/bin/llama-server /root/.local/bin/llama-server\n\
         cp -P /tmp/mesa-llama/build/bin/*.so* /root/.local/lib/\n\
         chmod 0755 /root/.local/bin/llama-server\n\
         rm -rf /tmp/mesa-llama /tmp/mesa-llama.zip\n\
         hash -r\n\
         command -v llama-server >/dev/null\n\
         echo {INSTALL_SENTINEL}\n"
    )
}

/// Mutable runtime state of one managed server child.
struct ServerState {
    child: Option<Child>,
    pid: i32,
    model: String,
    ctx: u32,
    threads: u32,
    last_used_ms: u64,
    stderr_tail: String,
    /// Live runs holding the server. While any is held, idle shutdown waits and
    /// no other model may be started.
    holds: u32,
    held_model: String,
}

impl ServerState {
    fn new() -> Self {
        Self {
            child: None,
            pid: 0,
            model: String::new(),
            ctx: 0,
            threads: 0,
            last_used_ms: 0,
            stderr_tail: String::new(),
            holds: 0,
            held_model: String::new(),
        }
    }

    fn alive(&self) -> bool {
        self.pid > 0 && unsafe { libc::kill(self.pid, 0) } == 0
    }
}

/// Expensive one-time parameters for [`LocalLlmService::ensure_running`].
pub struct EnsureRequest {
    pub launcher: ShellLauncher,
    pub model_file: String,
    pub ctx: u32,
    pub threads: u32,
}

/// Handle shared by the session actor and generation tasks for the one
/// managed `llama-server` child. Serializes (re)starts behind a lock so a
/// chat turn and a table seat can never spawn competing servers.
pub struct LocalLlmService {
    state: Arc<Mutex<ServerState>>,
    start_lock: AsyncMutex<()>,
}

impl Default for LocalLlmService {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalLlmService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ServerState::new())),
            start_lock: AsyncMutex::new(()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ServerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Claim the managed server for one live run on `model_file`. Refused while
    /// a different model is held, so a run's model cannot be swapped out. The
    /// claim ends when the returned guard drops.
    pub fn hold(&self, model_file: &str) -> Result<LocalHold, String> {
        let mut state = self.lock_state();
        if state.holds > 0 && state.held_model != model_file {
            return Err(
                "Another live session is using a different local model. Finish it first."
                    .to_owned(),
            );
        }
        state.holds += 1;
        state.held_model = model_file.to_owned();
        Ok(LocalHold {
            state: Arc::clone(&self.state),
        })
    }

    /// Whether a live run holds the server, so idle shutdown must wait.
    pub fn is_held(&self) -> bool {
        self.lock_state().holds > 0
    }

    /// Record a generation through the local provider (idle timer input).
    pub fn touch(&self) {
        self.lock_state().last_used_ms = now_ms();
    }

    /// When the local provider was last used (0 = never).
    pub fn last_used_ms(&self) -> u64 {
        self.lock_state().last_used_ms
    }

    /// Whether a server child is currently alive.
    pub fn is_running(&self) -> bool {
        self.lock_state().alive()
    }

    /// Model file of the running server (empty when stopped).
    pub fn running_model(&self) -> String {
        let state = self.lock_state();
        if state.alive() {
            state.model.clone()
        } else {
            String::new()
        }
    }

    /// Resident set size of the server child in megabytes (0 when stopped).
    pub fn rss_mb(&self) -> u32 {
        let pid = self.lock_state().pid;
        rss_mb_for_pid(pid)
    }

    /// Bounded tail of the server's stderr, for startup failure reports.
    pub fn stderr_tail(&self) -> String {
        self.lock_state().stderr_tail.trim().to_owned()
    }

    /// Ensure the server is up with the requested model/context/threads.
    ///
    /// A matching running server is reused (and touched); a mismatched one
    /// is stopped and replaced. Startup polls `GET /health` for up to
    /// [`HEALTH_TIMEOUT`].
    pub async fn ensure_running(&self, request: EnsureRequest) -> Result<(), String> {
        let _guard = self.start_lock.lock().await;
        let ctx = normalize_ctx(request.ctx);
        let threads = normalize_threads(request.threads);
        {
            // A live run's model is held exactly: nothing is swapped under it.
            let state = self.lock_state();
            if state.holds > 0 && state.held_model != request.model_file {
                return Err(
                    "A live session holds a different local model. Nothing was changed."
                        .to_owned(),
                );
            }
        }
        {
            let state = self.lock_state();
            if state.alive()
                && state.model == request.model_file
                && state.ctx == ctx
                && state.threads == threads
            {
                drop(state);
                self.touch();
                return Ok(());
            }
        }
        self.stop_child().await;
        let model_guest_path = guest_model_path(&request.model_file);
        let mut child = spawn_server(&request.launcher, &model_guest_path, ctx, threads)?;
        let pid = child
            .id()
            .ok_or_else(|| "llama-server has no pid".to_owned())? as i32;
        if let Some(stderr) = child.stderr.take() {
            spawn_stderr_drain(stderr, Arc::clone(&self.state));
        }
        {
            let mut state = self.lock_state();
            state.child = Some(child);
            state.pid = pid;
            state.model = request.model_file.clone();
            state.ctx = ctx;
            state.threads = threads;
            state.last_used_ms = now_ms();
            state.stderr_tail.clear();
        }
        // A server that never answers the health probe must not be left
        // running: the next start would spawn a second llama-server on the
        // same port and leak the first one for the life of the app.
        if let Err(err) = wait_healthy(self).await {
            self.stop_child().await;
            return Err(err);
        }
        self.touch();
        Ok(())
    }

    /// Stop the managed server process group (`killpg` TERM, then KILL).
    pub async fn stop(&self) {
        let _guard = self.start_lock.lock().await;
        self.stop_child().await;
    }

    /// Stop without the start lock; caller must hold it (or be ensure).
    async fn stop_child(&self) {
        let (mut child, pid) = {
            let mut state = self.lock_state();
            (state.child.take(), std::mem::replace(&mut state.pid, 0))
        };
        if pid > 0 {
            // SAFETY: scalar signal calls on our own child process group.
            unsafe {
                libc::killpg(pid, libc::SIGTERM);
            }
        }
        if let Some(mut child) = child.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            if pid > 0 {
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            let _ = child.wait().await;
        }
        let mut state = self.lock_state();
        state.model.clear();
        state.ctx = 0;
        state.threads = 0;
    }

    /// Whether the spawned child has already exited (startup failure).
    fn child_exited(&self) -> bool {
        let mut state = self.lock_state();
        match state.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
            None => false,
        }
    }
}

/// Trim `s` down to its last `max` bytes, starting on a char boundary.
///
/// Draining at an arbitrary byte offset panics inside `String` when the
/// offset lands mid-character, which multi-byte (Kurdish/Arabic/emoji)
/// stderr output hits readily; advance to the next boundary instead.
pub(crate) fn trim_tail(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut start = s.len() - max;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s.drain(..start);
}

/// Decode the longest valid UTF-8 prefix of `carry`, keeping any incomplete
/// trailing sequence in `carry` for the next read.
///
/// A raw `from_utf8_lossy` per read turns a character split across two
/// reads into replacement characters; `valid_up_to` from the UTF-8 error
/// identifies the safe prefix, and a genuinely invalid sequence
/// (`error_len` present) falls back to lossy decoding of the whole buffer.
fn take_utf8_text(carry: &mut Vec<u8>) -> String {
    match std::str::from_utf8(carry) {
        Ok(text) => {
            let text = text.to_owned();
            carry.clear();
            text
        }
        Err(err) if err.error_len().is_some() => {
            let text = String::from_utf8_lossy(carry).into_owned();
            carry.clear();
            text
        }
        Err(err) => {
            let valid = err.valid_up_to();
            let text = std::str::from_utf8(&carry[..valid])
                .unwrap_or_default()
                .to_owned();
            carry.drain(..valid);
            text
        }
    }
}

/// Drain server stderr into the bounded tail kept in the shared state.
fn spawn_stderr_drain(mut stderr: tokio::process::ChildStderr, state: Arc<Mutex<ServerState>>) {
    tokio::spawn(async move {
        let mut buffer = [0_u8; 4096];
        let mut carry: Vec<u8> = Vec::new();
        loop {
            match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    carry.extend_from_slice(&buffer[..read]);
                    let text = take_utf8_text(&mut carry);
                    if text.is_empty() {
                        continue;
                    }
                    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.stderr_tail.push_str(&text);
                    trim_tail(&mut state.stderr_tail, 2048);
                }
            }
        }
    });
}

/// Spawn `llama-server` through the PRoot exec plan in its own process
/// group (via `exec "$@"`), ready for `killpg` teardown.
fn spawn_server(
    launcher: &ShellLauncher,
    model_guest_path: &str,
    ctx: u32,
    threads: u32,
) -> Result<Child, String> {
    let mut args = vec!["llama-server".to_owned()];
    args.extend(server_args(model_guest_path, ctx, threads));
    let plan = build_exec_plan(
        launcher,
        &LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace: None,
            guest_cwd: Some("/root".to_owned()),
            exec: Some(GuestExec {
                script: "unset ANTHROPIC_API_KEY; exec \"$@\"".to_owned(),
                args,
            }),
            extra_env: vec![(
                "LD_LIBRARY_PATH".to_owned(),
                "/root/.local/lib:/root/.local/bin".to_owned(),
            )],
        },
    )
    .map_err(|err| err.to_string())?;
    let mut cmd = plan.into_tokio_command(&[]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd.spawn().map_err(|err| err.to_string())
}

/// Poll `GET /health` until 200, the child dies, or the timeout elapses.
async fn wait_healthy(service: &LocalLlmService) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|err| err.to_string())?;
    let deadline = tokio::time::Instant::now() + HEALTH_TIMEOUT;
    loop {
        if service.child_exited() {
            let tail = service.stderr_tail();
            return Err(if tail.is_empty() {
                "llama-server exited during startup".to_owned()
            } else {
                format!("llama-server exited during startup: {tail}")
            });
        }
        if let Ok(response) = client.get(HEALTH_URL).send().await {
            if response.status().is_success() {
                return Ok(());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "llama-server did not become healthy within {}s",
                HEALTH_TIMEOUT.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A live run's claim on the managed server. Dropping it releases the claim.
pub struct LocalHold {
    state: Arc<Mutex<ServerState>>,
}

impl Drop for LocalHold {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.holds = state.holds.saturating_sub(1);
        if state.holds == 0 {
            state.held_model.clear();
        }
    }
}

/// One-shot ensure handle carried by a generation job: auto-starts the
/// server (and refreshes `last_used`) before the first local stream.
pub struct LocalLlmEnsure {
    pub service: Arc<LocalLlmService>,
    pub request: EnsureRequest,
}

impl LocalLlmEnsure {
    /// Start the server if needed, then mark it as just used.
    pub async fn ensure(&self) -> Result<(), String> {
        // EnsureRequest is not Clone (launcher), so rebuild it from fields.
        let request = EnsureRequest {
            launcher: self.request.launcher.clone(),
            model_file: self.request.model_file.clone(),
            ctx: self.request.ctx,
            threads: self.request.threads,
        };
        self.service.ensure_running(request).await?;
        self.service.touch();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_ctx, normalize_threads, parse_rss_mb, server_args, should_idle_stop,
        take_utf8_text, trim_tail, LocalLlmService, HEALTH_URL, INSTALL_SENTINEL,
    };

    #[test]
    fn a_live_run_holds_one_model_and_releases_it_on_drop() {
        let service = LocalLlmService::new();
        let first = service.hold("a.gguf").expect("first hold");
        let second = service.hold("a.gguf").expect("the same model again");
        assert!(service.hold("b.gguf").is_err(), "a second model is refused");
        drop(first);
        assert!(service.is_held(), "one hold is still active");
        drop(second);
        assert!(!service.is_held(), "released");
        assert!(service.hold("b.gguf").is_ok(), "then any model may run");
    }

    #[test]
    fn server_args_have_the_exact_pinned_shape() {
        assert_eq!(
            server_args("/root/.mesa/models/m.gguf", 8192, 4),
            [
                "--host",
                "127.0.0.1",
                "--port",
                "9931",
                "-m",
                "/root/.mesa/models/m.gguf",
                "-c",
                "8192",
                "-t",
                "4",
            ]
        );
        // Defaults: ctx snaps to the allowed ladder, threads 0 -> min(4, cpus).
        let args = server_args("/root/.mesa/models/m.gguf", 1000, 0);
        assert_eq!(args[7], "4096");
        let threads: u32 = args[9].parse().unwrap();
        assert!((1..=4).contains(&threads), "{threads}");
        assert_eq!(server_args("m", 99999, 99)[7], "16384");
        assert_eq!(server_args("m", 4097, 1)[7], "8192");
        assert_eq!(normalize_ctx(16384), 16384);
        assert_eq!(normalize_threads(0), super::default_threads());
    }

    #[test]
    fn idle_stop_uses_the_configured_window() {
        let start = 1_000_000_u64;
        let ten_minutes = 10 * 60_000;
        assert!(!should_idle_stop(start, start + ten_minutes - 1, 10));
        assert!(should_idle_stop(start, start + ten_minutes, 10));
        assert!(should_idle_stop(start, start + ten_minutes * 3, 10));
        assert!(!should_idle_stop(start, start + ten_minutes * 3 - 1, 30));
        assert!(should_idle_stop(start, start + ten_minutes * 3, 30));
        assert!(!should_idle_stop(0, u64::MAX, 10));
        assert!(should_idle_stop(start, u64::MAX, 10));
        // Clock skew (now before last use) never stops the server.
        assert!(!should_idle_stop(start + 5000, start, 10));
    }

    #[test]
    fn install_script_prefers_apt_and_pins_the_fallback() {
        let script = super::install_script();
        assert!(script.contains("apt-get"));
        assert!(script.contains("install -y --no-install-recommends llama.cpp"));
        assert!(script.contains(super::LLAMA_RELEASE_URL));
        assert!(script.contains(super::LLAMA_ARCHIVE_SHA256));
        assert!(script.contains("sha256sum -c"));
        assert!(script.contains("/root/.local/bin"));
        // Versioned shared libraries land beside the binary's lib dir.
        assert!(script.contains("cp -P /tmp/mesa-llama/build/bin/*.so* /root/.local/lib/"));
        assert!(script.contains("mkdir -p /root/.local/bin /root/.local/lib"));
        assert!(script.contains(INSTALL_SENTINEL));
        assert_eq!(super::LLAMA_ARCHIVE_SHA256.len(), 64);
        assert!(super::LLAMA_ARCHIVE_SHA256
            .chars()
            .all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn health_url_matches_the_server_port() {
        assert_eq!(HEALTH_URL, "http://127.0.0.1:9931/health");
        assert!(super::BINARY_GUEST_PATHS
            .iter()
            .all(|path| path.ends_with("/llama-server")));
    }

    #[test]
    fn trim_tail_never_panics_on_multibyte_text() {
        // 2000 × 'é' = 4000 bytes; an arbitrary byte-offset drain lands
        // mid-character for odd caps and used to panic in String::drain.
        let mut tail = "é".repeat(2000);
        trim_tail(&mut tail, 2048);
        assert!(tail.len() <= 2048, "len {}", tail.len());
        assert!(tail.ends_with('é'));
        let mut tail = "é".repeat(2000);
        trim_tail(&mut tail, 2047);
        assert!(tail.len() <= 2047, "len {}", tail.len());
        assert!(tail.ends_with('é'));
        assert!(std::str::from_utf8(tail.as_bytes()).is_ok());
        // Short strings and a zero cap are both safe.
        let mut short = "héllo".to_owned();
        trim_tail(&mut short, 2048);
        assert_eq!(short, "héllo");
        let mut one = "é".to_owned();
        trim_tail(&mut one, 0);
        assert!(one.is_empty());
    }

    #[test]
    fn utf8_carry_keeps_an_incomplete_tail_across_reads() {
        // 'é' is two bytes; feeding them one at a time must not lose or
        // mangle the character the way per-read lossy decoding did.
        let mut carry = Vec::new();
        carry.extend_from_slice(&"é".as_bytes()[..1]);
        assert_eq!(take_utf8_text(&mut carry), "");
        assert_eq!(carry.len(), 1);
        carry.extend_from_slice(&"é".as_bytes()[1..]);
        assert_eq!(take_utf8_text(&mut carry), "é");
        assert!(carry.is_empty());
        // A genuinely invalid sequence still decodes lossily, not stuck.
        carry.extend_from_slice(&[0xff, b'a']);
        assert_eq!(take_utf8_text(&mut carry), "\u{fffd}a");
        assert!(carry.is_empty());
    }

    #[test]
    fn rss_parsing_reads_vm_rss_megabytes() {
        let status = "Name:\tllama-server\nVmRSS:\t  204800 kB\nVmSize:\t 999 kB\n";
        assert_eq!(parse_rss_mb(status), 200);
        assert_eq!(parse_rss_mb("VmSize:\t 999 kB\n"), 0);
        assert_eq!(parse_rss_mb(""), 0);
    }
}
