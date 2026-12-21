use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::{diagnostics, packs, read, FrameBuf};
use crate::config::HOST_EVENT_SPEECH_WORKER;
use crate::transport::Transport;

const SUN_PATH_LIMIT: usize = 108;
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
/// First-time QNN startup compiles graphs and writes context binaries (~14 s on SM8750).
const COLD_QNN_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_WAIT: Duration = Duration::from_millis(80);
const REAP_WAIT: Duration = Duration::from_millis(70);

static NEXT_SOCK: AtomicU64 = AtomicU64::new(1);

pub(super) struct Engine {
    pub input: OwnedWriteHalf,
    pub output: OwnedReadHalf,
    pub reader: FrameBuf,
    diagnostics: Option<JoinHandle<diagnostics::Diagnostics>>,
    pid: Option<i32>,
    transport: Arc<dyn Transport>,
    host_active: bool,
}

struct OpenGuard {
    sock_path: Option<PathBuf>,
    transport: Arc<dyn Transport>,
    host_active: bool,
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        if let Some(path) = self.sock_path.take() {
            let _ = fs::remove_file(path);
        }
        if self.host_active {
            let _ = self.transport.host_event(HOST_EVENT_SPEECH_WORKER, 0);
            self.host_active = false;
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(diag) = self.diagnostics.take() {
            diag.abort();
        }
        if self.host_active {
            if let Some(pid) = self.pid.take() {
                kill_worker(pid);
            }
            let _ = self.transport.host_event(HOST_EVENT_SPEECH_WORKER, 0);
            self.host_active = false;
        }
    }
}

fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

fn kill_worker(pid: i32) {
    if pid > 1 {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

fn process_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

async fn wait_pid_gone(pid: i32, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while process_alive(pid) {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

fn random_hex() -> String {
    let mut bytes = [0u8; 8];
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        if file.read_exact(&mut bytes).is_ok() {
            return bytes.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    let seq = NEXT_SOCK.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!("{:08x}{:08x}", nanos ^ std::process::id(), seq as u32)
}

fn prepare_dir(data: &Path) -> Result<PathBuf, String> {
    let root = data.join("speech");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .map_err(|e| format!("Cannot create speech directory ({})", e.kind()))?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("Cannot secure speech directory ({})", e.kind()))?;
    Ok(root)
}

fn write_request(
    root: &Path,
    sock_path: &Path,
    dir: &Path,
    backend: &str,
    test: bool,
) -> Result<(), String> {
    let tmp = root.join("request.tmp");
    let final_path = root.join("request");
    let body = format!(
        "{}\n{}\n{}\n{}\n",
        sock_path.display(),
        dir.display(),
        backend,
        if test { "1" } else { "0" },
    );
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("Cannot write speech request ({})", e.kind()))?;
    file.write_all(body.as_bytes())
        .map_err(|e| format!("Cannot write speech request ({})", e.kind()))?;
    drop(file);
    fs::rename(&tmp, &final_path)
        .map_err(|e| format!("Cannot publish speech request ({})", e.kind()))
}

async fn accept_pair(
    listener: &UnixListener,
    expected_uid: u32,
    limit: Duration,
) -> Result<(UnixStream, UnixStream), String> {
    let deadline = tokio::time::Instant::now() + limit;
    let mut data: Option<UnixStream> = None;
    let mut err: Option<UnixStream> = None;
    while data.is_none() || err.is_none() {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Err("Speech service did not start (10 s)".into());
        }
        let (mut stream, _) = timeout(left, listener.accept())
            .await
            .map_err(|_| "Speech service did not start (10 s)")?
            .map_err(|e| format!("Cannot accept speech worker ({})", e.kind()))?;
        let cred = stream
            .peer_cred()
            .map_err(|_| "Cannot verify speech worker")?;
        if cred.uid() != expected_uid {
            return Err("Rejected unauthorized speech connection".into());
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Err("Speech service did not start (10 s)".into());
        }
        let mut tag = [0u8; 1];
        timeout(left, stream.read_exact(&mut tag))
            .await
            .map_err(|_| "Speech service did not start (10 s)")?
            .map_err(|_| "Speech worker disconnected during startup")?;
        match tag[0] {
            b'O' if data.is_none() => data = Some(stream),
            b'E' if err.is_none() => err = Some(stream),
            _ => return Err("Unexpected speech worker channel".into()),
        }
    }
    match (data, err) {
        (Some(data), Some(err)) => Ok((data, err)),
        _ => Err("Speech service did not start (10 s)".into()),
    }
}

impl Engine {
    #[cfg(test)]
    pub(super) fn from_pair(
        data: UnixStream,
        err: UnixStream,
        transport: Arc<dyn Transport>,
    ) -> Self {
        let (output, input) = data.into_split();
        Self {
            input,
            output,
            reader: FrameBuf::default(),
            diagnostics: Some(tokio::spawn(diagnostics::drain(err))),
            pid: None,
            transport,
            host_active: false,
        }
    }

    pub async fn open(
        data: &Path,
        npu: bool,
        test: bool,
        transport: Arc<dyn Transport>,
    ) -> Result<Self, String> {
        let root = prepare_dir(data)?;
        let sock_path = root.join(format!("{}.sock", random_hex()));
        if sock_path.as_os_str().as_bytes().len() >= SUN_PATH_LIMIT {
            return Err("Speech socket path too long".into());
        }
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| format!("Cannot create speech socket ({})", e.kind()))?;
        let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
        let mut guard = OpenGuard {
            sock_path: Some(sock_path.clone()),
            transport: transport.clone(),
            host_active: false,
        };
        let dir = packs::directory(data, npu);
        let backend = if npu { "qnn" } else { "cpu" };
        write_request(&root, &sock_path, &dir, backend, test)?;
        guard.host_active = true;
        transport
            .host_event(HOST_EVENT_SPEECH_WORKER, 1)
            .map_err(|_| "Cannot start speech service")?;
        let (data_stream, err_stream) =
            accept_pair(&listener, current_uid(), ACCEPT_TIMEOUT).await?;
        if let Some(path) = guard.sock_path.take() {
            let _ = fs::remove_file(path);
        }
        drop(listener);
        let (output, input) = data_stream.into_split();
        let mut engine = Self {
            input,
            output,
            reader: FrameBuf::default(),
            diagnostics: Some(tokio::spawn(diagnostics::drain(err_stream))),
            pid: None,
            transport,
            host_active: true,
        };
        guard.host_active = false;
        let startup_timeout = if npu && !dir.join("cache").join(".ready").is_file() {
            COLD_QNN_STARTUP_TIMEOUT
        } else {
            STARTUP_TIMEOUT
        };
        let timeout_msg = if startup_timeout == COLD_QNN_STARTUP_TIMEOUT {
            "English recognizer startup timed out (30 s)"
        } else {
            "English recognizer startup timed out (15 s)"
        };
        let deadline = tokio::time::Instant::now() + startup_timeout;
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let first = timeout(left, read(&mut engine.output, &mut engine.reader)).await;
        let reason = match first {
            Ok(Ok((b'H', pid_text))) => {
                engine.pid = pid_text.parse::<i32>().ok().filter(|&p| p > 1);
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                match timeout(left, read(&mut engine.output, &mut engine.reader)).await {
                    Ok(Ok((b'R', name))) if name == backend => return Ok(engine),
                    Ok(Ok(_)) => "Unexpected speech backend",
                    Ok(Err(_)) => "Worker stopped during startup",
                    Err(_) => timeout_msg,
                }
            }
            Ok(Ok(_)) => "Unexpected speech backend",
            Ok(Err(_)) => "Worker stopped during startup",
            Err(_) => timeout_msg,
        };
        Err(engine.failure(reason.into()).await)
    }

    async fn wait_eof(&mut self, limit: Duration) -> Result<(), ()> {
        let mut scratch = [0u8; 64];
        match timeout(limit, async {
            loop {
                match self.output.read(&mut scratch).await {
                    Ok(0) => return Ok(()),
                    Ok(_) => continue,
                    Err(_) => return Err(()),
                }
            }
        })
        .await
        {
            Ok(result) => result,
            Err(_) => Err(()),
        }
    }

    async fn stop_process(&mut self) {
        let _ = self.input.shutdown().await;
        let eof = self.wait_eof(EXIT_WAIT).await.is_ok();
        if let Some(pid) = self.pid.take() {
            if !eof || !wait_pid_gone(pid, EXIT_WAIT).await {
                kill_worker(pid);
                let _ = wait_pid_gone(pid, REAP_WAIT).await;
            }
        }
        if self.host_active {
            let _ = self.transport.host_event(HOST_EVENT_SPEECH_WORKER, 0);
            self.host_active = false;
        }
    }

    pub async fn shutdown_quiet(mut self) {
        self.stop_process().await;
        if let Some(diag) = self.diagnostics.take() {
            diag.abort();
        }
    }

    pub async fn failure(mut self, reason: String) -> String {
        // Wait briefly for the last diagnostic bytes after exit, but never
        // stall fallback on a hung driver.
        self.stop_process().await;
        let Some(mut diag) = self.diagnostics.take() else {
            return reason;
        };
        match timeout(Duration::from_millis(200), &mut diag).await {
            Ok(Ok(report)) => report.describe(reason),
            _ => {
                diag.abort();
                reason
            }
        }
    }

    async fn measure(&mut self) -> Result<(u64, u64), String> {
        let frame = timeout(
            Duration::from_secs(20),
            read(&mut self.output, &mut self.reader),
        )
        .await
        .map_err(|_| "Sample decode timed out (20 s)")?
        .map_err(|_| "Worker stopped during sample decode")?;
        timing(frame).ok_or_else(|| "Invalid speech benchmark result".into())
    }
}

fn timing((kind, value): (u8, String)) -> Option<(u64, u64)> {
    let (audio, elapsed) = value.split_once(' ')?;
    let audio = audio.parse().ok()?;
    let elapsed = elapsed.parse().ok()?;
    (kind == b'B' && (1000..=8000).contains(&audio) && elapsed > 0).then_some((audio, elapsed))
}

pub(super) async fn benchmark(
    data: &Path,
    npu: bool,
    transport: Arc<dyn Transport>,
) -> Result<String, String> {
    let started = Instant::now();
    let mut engine = Engine::open(data, npu, true, transport).await?;
    let setup = started.elapsed().as_millis();
    let result = async {
        let (audio, first) = engine.measure().await?;
        let (repeat, warm) = engine.measure().await?;
        if repeat != audio {
            return Err("Mismatched speech samples".into());
        }
        let mut tail = [0u8; 16];
        let eof = timeout(Duration::from_secs(3), engine.output.read(&mut tail))
            .await
            .map_err(|_| "Speech worker shutdown timed out")?
            .map_err(|_| "Speech worker shutdown failed")?;
        if eof != 0 {
            return Err("Speech worker shutdown failed".into());
        }
        Ok(format!(
            "{setup} ms startup · {first} ms first · {warm} ms warm ({audio} ms audio)"
        ))
    }
    .await;
    match result {
        Ok(report) => {
            engine.shutdown_quiet().await;
            Ok(report)
        }
        Err(reason) => Err(engine.failure(reason).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_listener() -> (tempfile::TempDir, UnixListener, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("speech.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        (dir, listener, path)
    }

    async fn connect_tag(path: &Path, tag: u8) -> UnixStream {
        let mut stream = UnixStream::connect(path).await.expect("connect");
        stream.write_all(&[tag]).await.expect("tag");
        stream
    }

    #[test]
    fn a_ready_signal_or_a_transcript_can_never_pass_the_benchmark() {
        for kind in [b'R', b'P', b'F'] {
            assert_eq!(timing((kind, "3000 42".into())), None);
        }
        assert_eq!(timing((b'B', "3000 0".into())), None);
        assert_eq!(timing((b'B', "3000 42".into())), Some((3000, 42)));
    }

    #[tokio::test]
    async fn accept_pair_accepts_both_orders_for_same_uid() {
        for (first, second) in [(b'O', b'E'), (b'E', b'O')] {
            let (_dir, listener, path) = temp_listener();
            let p = path.clone();
            let client = tokio::spawn(async move {
                let a = connect_tag(&p, first).await;
                let b = connect_tag(&p, second).await;
                (a, b)
            });
            let pair = accept_pair(&listener, current_uid(), Duration::from_secs(2)).await;
            assert!(pair.is_ok());
            let _ = client.await;
        }
    }

    #[tokio::test]
    async fn accept_pair_rejects_wrong_tag_duplicate_and_missing_channel() {
        // Wrong tag
        let (_dir, listener, path) = temp_listener();
        let p = path.clone();
        let client = tokio::spawn(async move { connect_tag(&p, b'X').await });
        assert!(
            accept_pair(&listener, current_uid(), Duration::from_secs(1))
                .await
                .is_err()
        );
        let _ = client.await;

        // Duplicate 'O' (missing 'E')
        let (_dir, listener, path) = temp_listener();
        let p = path.clone();
        let client = tokio::spawn(async move {
            let a = connect_tag(&p, b'O').await;
            let b = connect_tag(&p, b'O').await;
            (a, b)
        });
        assert!(
            accept_pair(&listener, current_uid(), Duration::from_secs(1))
                .await
                .is_err()
        );
        let _ = client.await;

        // Only 'O' arrives within timeout (missing 'E')
        let (_dir, listener, path) = temp_listener();
        let p = path.clone();
        let client = tokio::spawn(async move { connect_tag(&p, b'O').await });
        let err = accept_pair(&listener, current_uid(), Duration::from_millis(120))
            .await
            .unwrap_err();
        assert_eq!(err, "Speech service did not start (10 s)");
        let _ = client.await;
    }

    #[tokio::test]
    async fn accept_pair_rejects_mismatched_uid() {
        let (_dir, listener, path) = temp_listener();
        let p = path.clone();
        let client = tokio::spawn(async move { connect_tag(&p, b'O').await });
        let wrong_uid = current_uid().wrapping_add(1);
        let err = accept_pair(&listener, wrong_uid, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(err, "Rejected unauthorized speech connection");
        let _ = client.await;
    }
}
