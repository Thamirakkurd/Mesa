//! A live `git update-ref --stdin` transaction session with a two-way handshake.
//!
//! The one-shot helpers in [`super::checkpoint`] close stdin right after writing,
//! so they cannot wait for Git's `prepare: ok` acknowledgement. A [`RefSession`]
//! keeps the child open: the caller queues updates, waits (bounded) for Git to
//! hold the reference locks, inspects the world while the locks are held, and only
//! then sends `commit` (or `abort`).
//!
//! Safety properties:
//! - every wait is bounded; nothing here can block forever;
//! - the session is always opened with `start`, so Git aborts the transaction when
//!   its input ends without an explicit `commit`;
//! - [`Drop`] sends `abort` (unless a terminal command was already sent), closes
//!   stdin, waits briefly for Git to exit and only then kills the child.

use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::error_detail;

/// In-band exit marker printed by the guest script after Git exits.
const EXIT_MARKER: &str = "@@MESA_EXIT ";
/// Longest stdout line that is kept; Git acknowledgements are a few bytes.
const LINE_CAP: u64 = 4096;
/// Bytes of Git's stderr that are kept for diagnostics.
const STDERR_CAP: usize = 16 * 1024;
/// How long to wait for the stderr reader to settle once Git has ended.
const STDERR_SETTLE: Duration = Duration::from_millis(500);
const EXIT_POLL: Duration = Duration::from_millis(10);

/// Why a handshake step failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RefSessionError {
    /// Git was no longer reading its input.
    Write(String),
    /// Git ended (or closed its output) before sending the acknowledgement.
    Ended(String),
    /// No acknowledgement within the bound.
    TimedOut,
    /// Git printed something other than the expected acknowledgement.
    Unexpected(String),
}

impl fmt::Display for RefSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Write(detail) => write!(f, "Git stopped reading its input ({detail})"),
            Self::Ended(detail) => write!(f, "{detail}"),
            Self::TimedOut => write!(f, "timed out waiting for Git"),
            Self::Unexpected(line) => write!(f, "unexpected Git reply '{line}'"),
        }
    }
}

/// One live `git update-ref --stdin` child.
pub(crate) struct RefSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_done: Receiver<()>,
    stderr: Arc<Mutex<Vec<u8>>>,
    exit_code: Option<i32>,
    /// `true` once `commit` or `abort` was sent: closing stdin then needs no
    /// further `abort`.
    terminal_sent: bool,
    /// `true` once [`RefSession::shutdown`] ran, so `Drop` never re-runs it.
    closed: bool,
}

impl RefSession {
    /// Take ownership of a child spawned with piped stdin, stdout and stderr.
    pub(crate) fn new(mut child: Child) -> Self {
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let (line_tx, lines) = mpsc::channel::<String>();
        if let Some(out) = stdout {
            thread::spawn(move || {
                let mut reader = BufReader::new(out);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match reader.by_ref().take(LINE_CAP).read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf).trim().to_owned();
                            if line_tx.send(line).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }

        let stderr = Arc::new(Mutex::new(Vec::new()));
        let (done_tx, stderr_done) = mpsc::channel::<()>();
        if let Some(mut pipe) = stderr_pipe {
            let sink = Arc::clone(&stderr);
            thread::spawn(move || {
                let mut chunk = [0u8; 1024];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut kept) = sink.lock() {
                                let room = STDERR_CAP.saturating_sub(kept.len());
                                kept.extend_from_slice(&chunk[..n.min(room)]);
                            }
                        }
                    }
                }
                let _ = done_tx.send(());
            });
        }

        Self {
            child,
            stdin,
            lines,
            stderr_done,
            stderr,
            exit_code: None,
            terminal_sent: false,
            closed: false,
        }
    }

    /// Write raw protocol text (complete lines) to Git.
    pub(crate) fn send(&mut self, text: &str) -> Result<(), RefSessionError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(RefSessionError::Write("input already closed".to_owned()));
        };
        stdin
            .write_all(text.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|err| RefSessionError::Write(err.to_string()))
    }

    /// Ask Git to commit the prepared transaction. After this call the outcome
    /// is only known once Git acknowledges (or the caller inspects the refs).
    pub(crate) fn send_commit(&mut self) -> Result<(), RefSessionError> {
        self.terminal_sent = true;
        self.send("commit\n")
    }

    /// Wait up to `timeout` for the acknowledgement line `expected`. The
    /// `start: ok` acknowledgement is skipped.
    pub(crate) fn expect(
        &mut self,
        expected: &str,
        timeout: Duration,
    ) -> Result<(), RefSessionError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(remaining) {
                Ok(line) => {
                    if line == expected {
                        return Ok(());
                    }
                    if line.is_empty() || line == "start: ok" {
                        continue;
                    }
                    if let Some(code) = line.strip_prefix(EXIT_MARKER) {
                        self.exit_code = code.trim().parse().ok();
                        return Err(RefSessionError::Ended(self.end_detail()));
                    }
                    let shown: String = line.chars().take(120).collect();
                    return Err(RefSessionError::Unexpected(shown));
                }
                Err(RecvTimeoutError::Timeout) => return Err(RefSessionError::TimedOut),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(RefSessionError::Ended(self.end_detail()));
                }
            }
        }
    }

    /// Abort the transaction (releasing every lock Git took), close stdin and
    /// wait up to `limit` for Git to exit. Returns `true` when Git exited.
    pub(crate) fn abort(&mut self, limit: Duration) -> bool {
        self.shutdown(limit)
    }

    /// Close stdin (no `abort` is sent when `commit` was already requested) and
    /// wait up to `limit` for Git to exit. Returns `true` when Git exited.
    pub(crate) fn close(&mut self, limit: Duration) -> bool {
        self.shutdown(limit)
    }

    fn shutdown(&mut self, limit: Duration) -> bool {
        if self.closed {
            return true;
        }
        self.closed = true;
        if let Some(mut stdin) = self.stdin.take() {
            if !self.terminal_sent {
                let _ = stdin.write_all(b"abort\n");
                let _ = stdin.flush();
                self.terminal_sent = true;
            }
            drop(stdin);
        }
        if self.wait_exit(limit) {
            return true;
        }
        if let Ok(pid) = i32::try_from(self.child.id()) {
            if pid > 0 {
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        false
    }

    fn wait_exit(&mut self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return true,
                Err(err) if err.raw_os_error() == Some(libc::ECHILD) => {
                    return self.exit_code.is_some()
                        || matches!(
                            self.lines.try_recv(),
                            Err(std::sync::mpsc::TryRecvError::Disconnected)
                        );
                }
                Ok(None) => {}
                Err(_) => return false,
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(EXIT_POLL);
        }
    }

    /// Bounded, non-secret description of why Git ended.
    fn end_detail(&mut self) -> String {
        let _ = self.stderr_done.recv_timeout(STDERR_SETTLE);
        let text = self
            .stderr
            .lock()
            .map(|kept| String::from_utf8_lossy(&kept).into_owned())
            .unwrap_or_default();
        if let Some(detail) = error_detail(&text) {
            return detail;
        }
        let trimmed: String = text.trim().chars().take(400).collect();
        if !trimmed.is_empty() {
            return trimmed;
        }
        match self.exit_code {
            Some(code) => format!("git update-ref exited with code {code}"),
            None => "git update-ref ended without an acknowledgement".to_owned(),
        }
    }
}

impl Drop for RefSession {
    fn drop(&mut self) {
        let _ = self.shutdown(Duration::from_secs(5));
    }
}
