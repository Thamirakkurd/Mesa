//! Persistent `rish` shell runner with self-healing timeout recovery.
//!
//! One long-lived `sh <rish>` child (spawned with `kill_on_drop(true)` in
//! its own process group) is warmed up while Mesa is still in the
//! foreground, so commands issued after `launch_app` backgrounds Mesa run
//! over the already-connected `uid=2000` shell: zero new `app_process`
//! spawns and zero new Binder handshakes on the background path. Each
//! command is framed with a unique sentinel ([`super::framing`]), and two
//! background reader tasks drain stdout and stderr concurrently into
//! unbounded channels, so the pipes are never left undrained and the
//! child is never `wait()`ed before they are read.
//!
//! Self-healing: a host-side timeout, a caller cancellation, a pipe EOF,
//! or the wrapper's own device-side `timeout` firing kills the whole
//! process group, drops the shell, and clears the slot. A sentinel 124
//! arriving *before* that device deadline can only be the command's own
//! inner `timeout` (e.g. `timeout 6 uiautomator dump` under a 10s host
//! bound), so it surfaces as a normal non-zero output and the healthy
//! shell stays connected. The next call respawns cleanly after a
//! recycle — the slot is a `tokio::sync::Mutex`, which can never be
//! poisoned, and its guard drops on every return path, so one stuck
//! call can never wedge the next one (including `return_to_mesa`).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::apps;
use super::framing::{
    chunk_b64, new_marker, split_stderr, split_stdout, wrap_command, PilotError, PilotPhase,
    DEFAULT_CHUNK_BYTES,
};
use super::rish::{
    kill_group_signal, parse_uid, HostRishRunner, RishFuture, RishOutput, RishRunner,
    CAPTURE_TIMEOUT,
};

/// Budget for the warm-up `id` handshake over a freshly spawned shell.
const WARM_TIMEOUT: Duration = Duration::from_secs(8);
/// Host-side grace past the caller's timeout before the shell is killed.
const HOST_GRACE: Duration = Duration::from_secs(2);
/// Sentinel exit code `timeout` reports when it kills its command.
const DEVICE_TIMEOUT_EXIT: i32 = 124;

/// Live host-state source installed by `PilotService` (fgs, ui foreground).
///
/// The runner trait reports failures as rendered `String`s, so annotating
/// structured [`PilotError`]s at this layer — before any `render()` — is
/// the wiring that needs the fewest signature changes: no trait method
/// changes type, and every render path below inherits real values.
pub(crate) type HostStateSource =
    Arc<dyn Fn() -> (Option<bool>, Option<bool>) + Send + Sync>;
/// Staging path on the Android host for chunk-uploaded APK installs.
#[cfg(not(test))]
const STAGING_PATH: &str = super::apps::INSTALL_STAGING_PATH;
/// Test-only staging path, so chunk tests never touch the Android path.
#[cfg(test)]
const STAGING_PATH: &str = "/tmp/mesa-pilot-install-test.apk";

/// Milliseconds elapsed since `started`, saturated for [`PilotError`].
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Build one structured failure with no foreground state known yet.
fn pilot_error(
    phase: PilotPhase,
    started: Instant,
    detail: String,
    stderr_tail: String,
) -> PilotError {
    PilotError {
        phase,
        elapsed_ms: elapsed_ms(started),
        fgs_active: None,
        ui_foreground: None,
        stderr_tail,
        detail,
    }
}

/// Whole seconds for the device-side `timeout`, rounded up (minimum 1).
fn ceil_secs(timeout: Duration) -> u32 {
    let secs = timeout.as_secs();
    let secs = if timeout.subsec_nanos() > 0 {
        secs.saturating_add(1)
    } else {
        secs
    };
    u32::try_from(secs).unwrap_or(u32::MAX).max(1)
}

/// Spawn one reader task pushing stdout/stderr chunks into its channel.
///
/// The task ends on EOF or read error, which drops the sender and closes
/// the channel — exactly the signal the framed read loop needs.
fn spawn_reader<R>(mut reader: R, sender: UnboundedSender<Vec<u8>>) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buf = vec![0_u8; 8192];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if sender.send(buf[..read].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

/// Whether `err` failed before the framed command ever ran (safe to
/// retry once through the per-call fallback runner).
fn is_warm_failure(err: &PilotError) -> bool {
    matches!(err.phase, PilotPhase::Spawn | PilotPhase::BinderHandshake)
}

/// `pm install` on an already-staged APK at `staging`, always removing it.
fn staged_command(staging: &str) -> String {
    format!("pm install -r -t {staging}; rc=$?; rm -f {staging}; exit $rc")
}

/// Pure chunk-upload command list for `bytes` staged at `staging`.
///
/// The first command truncates the staging file, each following command
/// appends one base64 chunk decoded by `base64 -d`, and the last command
/// installs and removes the staged file (see [`staged_command`]).
fn install_chunk_commands(bytes: &[u8], staging: &str) -> Vec<String> {
    let mut commands = vec![format!(": > {staging}")];
    for chunk in chunk_b64(bytes, DEFAULT_CHUNK_BYTES) {
        commands.push(format!("printf %s '{chunk}' | base64 -d >> {staging}"));
    }
    commands.push(staged_command(staging));
    commands
}

/// One live persistent shell: child process, its stdin, both reader
/// channels and their tasks, plus the verified `uid` once warmed.
struct ShellProc {
    child: Child,
    stdin: ChildStdin,
    stdout_rx: UnboundedReceiver<Vec<u8>>,
    stderr_rx: UnboundedReceiver<Vec<u8>>,
    stdout_task: JoinHandle<()>,
    stderr_task: JoinHandle<()>,
    spawned_at: Instant,
    uid: Option<u32>,
}

/// Write one framed line to the shell stdin and flush it.
async fn write_frame(
    stdin: &mut ChildStdin,
    line: &str,
    started: Instant,
) -> Result<(), PilotError> {
    if let Err(err) = stdin.write_all(line.as_bytes()).await {
        return Err(pilot_error(
            PilotPhase::ReadEof,
            started,
            format!("writing to the persistent rish shell failed: {err}"),
            String::new(),
        ));
    }
    if let Err(err) = stdin.flush().await {
        return Err(pilot_error(
            PilotPhase::ReadEof,
            started,
            format!("flushing the persistent rish shell failed: {err}"),
            String::new(),
        ));
    }
    Ok(())
}

impl ShellProc {
    /// Process id of the shell child (its process-group leader).
    fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Run `cmd` framed by a fresh sentinel; see the module docs.
    ///
    /// On `Err` the caller must recycle this shell via [`clear_slot`].
    /// A sentinel 124 before the wrapper's device deadline is the
    /// command's own inner `timeout` (healthy shell, plain output);
    /// at the deadline the wrapper fired, reported as
    /// [`PilotPhase::CommandTimeout`] just like the host deadline.
    async fn run_command(
        &mut self,
        cmd: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, PilotError> {
        let started = Instant::now();
        let marker = new_marker();
        let device_secs = ceil_secs(timeout);
        let line = format!("{}\n", wrap_command(cmd, &marker, device_secs));
        write_frame(&mut self.stdin, &line, started).await?;
        let mut stdout_buf: Vec<u8> = Vec::new();
        let mut stderr_buf: Vec<u8> = Vec::new();
        let sleep = tokio::time::sleep(timeout.saturating_add(HOST_GRACE));
        tokio::pin!(sleep);
        loop {
            if let Some(stderr) = split_stderr(&stderr_buf, &marker) {
                if let Some((stdout, code)) = split_stdout(&stdout_buf, &marker) {
                    if code == DEVICE_TIMEOUT_EXIT
                        && started.elapsed() >= Duration::from_secs(device_secs)
                    {
                        return Err(pilot_error(
                            PilotPhase::CommandTimeout,
                            started,
                            "device-side timeout killed the command".to_owned(),
                            stderr,
                        ));
                    }
                    return Ok(RishOutput {
                        code,
                        stdout,
                        stderr,
                    });
                }
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(pilot_error(
                        PilotPhase::Cancelled,
                        started,
                        "persistent rish command was cancelled".to_owned(),
                        String::from_utf8_lossy(&stderr_buf).into_owned(),
                    ));
                }
                _ = &mut sleep => {
                    return Err(pilot_error(
                        PilotPhase::CommandTimeout,
                        started,
                        "persistent rish command timed out".to_owned(),
                        String::from_utf8_lossy(&stderr_buf).into_owned(),
                    ));
                }
                chunk = self.stdout_rx.recv() => match chunk {
                    Some(bytes) => stdout_buf.extend_from_slice(&bytes),
                    None => {
                        return Err(pilot_error(
                            PilotPhase::ReadEof,
                            started,
                            "persistent rish stdout reached EOF before the sentinel".to_owned(),
                            String::from_utf8_lossy(&stderr_buf).into_owned(),
                        ));
                    }
                },
                chunk = self.stderr_rx.recv() => match chunk {
                    Some(bytes) => stderr_buf.extend_from_slice(&bytes),
                    None => {
                        return Err(pilot_error(
                            PilotPhase::ReadEof,
                            started,
                            "persistent rish stderr reached EOF before the sentinel".to_owned(),
                            String::from_utf8_lossy(&stderr_buf).into_owned(),
                        ));
                    }
                },
            }
        }
    }
}

/// Kill the shell in `slot` (whole process group), reap it, drop it.
///
/// The slot is left `None`, so the next call respawns a fresh shell.
async fn clear_slot(slot: &mut Option<ShellProc>) {
    let Some(mut proc) = slot.take() else {
        return;
    };
    log::debug!(
        "recycling persistent rish shell {:?} after {:?}",
        proc.pid(),
        proc.spawned_at.elapsed()
    );
    kill_group_signal(proc.pid(), libc::SIGKILL);
    let _ = tokio::time::timeout(Duration::from_millis(500), proc.child.wait()).await;
    proc.stdout_task.abort();
    proc.stderr_task.abort();
}

/// Long-lived `rish` shell behind a mutex, with a per-call fallback.
pub struct PersistentRishRunner {
    rish_path: PathBuf,
    shell: PathBuf,
    inner: tokio::sync::Mutex<Option<ShellProc>>,
    fallback: HostRishRunner,
    last_error: std::sync::Mutex<Option<PilotError>>,
    /// Optional live host-state getter (see [`HostStateSource`]).
    host_state_source: std::sync::Mutex<Option<HostStateSource>>,
}

impl PersistentRishRunner {
    /// Runner spawning the generated `rish` script via `/system/bin/sh`.
    pub fn new(rish_path: PathBuf) -> Self {
        Self::with_shell(rish_path, PathBuf::from("/system/bin/sh"))
    }

    /// Runner with an explicit shell binary/path (host tests).
    pub(crate) fn with_shell(rish_path: PathBuf, shell: PathBuf) -> Self {
        let fallback = HostRishRunner::new(rish_path.clone());
        Self {
            rish_path,
            shell,
            inner: tokio::sync::Mutex::new(None),
            fallback,
            last_error: std::sync::Mutex::new(None),
            host_state_source: std::sync::Mutex::new(None),
        }
    }

    /// Install the live host-state getter used to annotate failures.
    ///
    /// `PilotService` shares its host-state cell through this closure so
    /// rendered errors name the real fgs/foreground values without
    /// changing the `String`-typed [`RishRunner`] error channel.
    pub(crate) fn set_host_state_source(&self, source: HostStateSource) {
        *self
            .host_state_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    /// Current `(fgs_active, ui_foreground)` from the installed source.
    fn host_state(&self) -> (Option<bool>, Option<bool>) {
        let source = self
            .host_state_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match source {
            Some(source) => source(),
            None => (None, None),
        }
    }

    /// Record the latest failure for [`RishRunner::last_error`].
    ///
    /// The `std` mutex is only touched inside this call — never held
    /// across an `.await`.
    fn record_error(&self, err: &PilotError) {
        let mut slot = self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(err.clone());
    }

    /// Spawn a fresh persistent shell and hand out its stdio plumbing.
    fn spawn_proc(&self) -> Result<ShellProc, PilotError> {
        let started = Instant::now();
        let mut command = Command::new(&self.shell);
        command
            .arg(&self.rish_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command.process_group(0);
        let mut child = command.spawn().map_err(|err| {
            pilot_error(
                PilotPhase::Spawn,
                started,
                format!("cannot spawn the persistent rish shell: {err}"),
                String::new(),
            )
        })?;
        let pipe_err = |what: &str| {
            pilot_error(
                PilotPhase::Spawn,
                started,
                format!("persistent rish shell has no {what} pipe"),
                String::new(),
            )
        };
        let stdin = child.stdin.take().ok_or_else(|| pipe_err("stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| pipe_err("stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| pipe_err("stderr"))?;
        let (stdout_tx, stdout_rx) = mpsc::unbounded_channel();
        let (stderr_tx, stderr_rx) = mpsc::unbounded_channel();
        Ok(ShellProc {
            child,
            stdin,
            stdout_task: spawn_reader(Box::pin(stdout), stdout_tx),
            stderr_task: spawn_reader(Box::pin(stderr), stderr_tx),
            stdout_rx,
            stderr_rx,
            spawned_at: Instant::now(),
            uid: None,
        })
    }

    /// Warm the shell if needed and return its verified `uid`.
    ///
    /// A spawn failure is [`PilotPhase::Spawn`]; a stalled `id`
    /// handshake is [`PilotPhase::BinderHandshake`]. Cancellation keeps
    /// its own phase. Any failure recycles the half-warm shell.
    pub async fn warm(&self, cancel: &CancellationToken) -> Result<u32, PilotError> {
        // `tokio::sync::Mutex` cannot be poisoned, and the guard drops on
        // every return path below (including `?` early returns).
        let mut slot = self.inner.lock().await;
        let result = self.warm_locked(&mut slot, cancel).await;
        match result {
            Err(err) => {
                let (fgs, ui_fg) = self.host_state();
                let err = err.with_host_state(fgs, ui_fg);
                self.record_error(&err);
                Err(err)
            }
            ok @ Ok(_) => ok,
        }
    }

    /// [`Self::warm`] with `inner` already locked by the caller.
    async fn warm_locked(
        &self,
        slot: &mut Option<ShellProc>,
        cancel: &CancellationToken,
    ) -> Result<u32, PilotError> {
        if let Some(proc) = slot.as_ref() {
            if let Some(uid) = proc.uid {
                return Ok(uid);
            }
        }
        if slot.is_none() {
            *slot = Some(self.spawn_proc()?);
        }
        let started = Instant::now();
        let result = slot
            .as_mut()
            .expect("shell just spawned")
            .run_command("id", WARM_TIMEOUT, cancel)
            .await;
        match result {
            Ok(output) => {
                let text = format!("{}{}", output.stdout_text(), output.stderr);
                match parse_uid(&text) {
                    Some(uid) if output.code == 0 => {
                        slot.as_mut().expect("shell present").uid = Some(uid);
                        Ok(uid)
                    }
                    _ => {
                        let err = pilot_error(
                            PilotPhase::BinderHandshake,
                            started,
                            format!("rish `id` exited {} without a uid", output.code),
                            output.stderr,
                        );
                        clear_slot(slot).await;
                        Err(err)
                    }
                }
            }
            Err(err) if err.phase == PilotPhase::Cancelled => {
                clear_slot(slot).await;
                Err(err)
            }
            Err(err) => {
                let converted = PilotError {
                    phase: PilotPhase::BinderHandshake,
                    elapsed_ms: err.elapsed_ms,
                    fgs_active: err.fgs_active,
                    ui_foreground: err.ui_foreground,
                    stderr_tail: err.stderr_tail,
                    detail: format!("rish handshake did not complete `id`: {}", err.detail),
                };
                clear_slot(slot).await;
                Err(converted)
            }
        }
    }

    /// Run `cmd` over the persistent shell with a host-side deadline.
    ///
    /// Warms first when no shell is live. On timeout, cancellation or
    /// EOF the shell is killed and cleared, so the next call (for
    /// example `return_to_mesa`) gets a fresh, unblocked slot.
    pub async fn exec(
        &self,
        cmd: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, PilotError> {
        // `tokio::sync::Mutex` cannot be poisoned, and the guard drops on
        // every return path below.
        let mut slot = self.inner.lock().await;
        let result = self.exec_locked(&mut slot, cmd, timeout, cancel).await;
        match result {
            Err(err) => {
                let (fgs, ui_fg) = self.host_state();
                let err = err.with_host_state(fgs, ui_fg);
                self.record_error(&err);
                Err(err)
            }
            ok @ Ok(_) => ok,
        }
    }

    /// [`Self::exec`] with `inner` already locked by the caller.
    async fn exec_locked(
        &self,
        slot: &mut Option<ShellProc>,
        cmd: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, PilotError> {
        if slot.is_none() {
            self.warm_locked(slot, cancel).await?;
        }
        let result = slot
            .as_mut()
            .expect("warm shell present")
            .run_command(cmd, timeout, cancel)
            .await;
        match result {
            Ok(output) => Ok(output),
            Err(err) => {
                clear_slot(slot).await;
                Err(err)
            }
        }
    }

    /// Upload `bytes` to the staging path in chunks, then install it.
    ///
    /// Returns the staged install command's own output (its exit code is
    /// the `pm install` result); a failing intermediate chunk stops the
    /// upload and returns that chunk's output instead.
    async fn staged_install(
        &self,
        bytes: &[u8],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, PilotError> {
        let commands = install_chunk_commands(bytes, STAGING_PATH);
        let last = commands.len() - 1;
        for (index, command) in commands.iter().enumerate() {
            let output = self.exec(command, timeout, cancel).await?;
            if index == last || output.code != 0 {
                return Ok(output);
            }
        }
        Err(pilot_error(
            PilotPhase::ReadEof,
            Instant::now(),
            "staged install produced no commands".to_owned(),
            String::new(),
        ))
    }
}

impl RishRunner for PersistentRishRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            match self.exec(cmd, CAPTURE_TIMEOUT, cancel).await {
                Ok(output) => Ok(output),
                Err(err) if is_warm_failure(&err) => {
                    self.fallback
                        .run_shell(cmd, cancel)
                        .await
                        .map_err(|fb| format!("{}; fallback failed: {fb}", err.render()))
                }
                Err(err) => Err(err.render()),
            }
        })
    }

    fn run_shell_timeout<'a>(
        &'a self,
        cmd: &'a str,
        timeout: Duration,
        cancel: &'a CancellationToken,
    ) -> RishFuture<'a> {
        Box::pin(async move {
            match self.exec(cmd, timeout, cancel).await {
                Ok(output) => Ok(output),
                Err(err) if is_warm_failure(&err) => {
                    self.fallback
                        .run_shell_timeout(cmd, timeout, cancel)
                        .await
                        .map_err(|fb| format!("{}; fallback failed: {fb}", err.render()))
                }
                Err(err) => Err(err.render()),
            }
        })
    }

    fn run_shell_stdin<'a>(
        &'a self,
        cmd: &'a str,
        stdin: Vec<u8>,
        timeout: Duration,
        cancel: &'a CancellationToken,
    ) -> RishFuture<'a> {
        Box::pin(async move {
            if cmd != apps::install_apk_stdin_command() {
                return self.fallback
                    .run_shell_stdin(cmd, stdin, timeout, cancel)
                    .await;
            }
            match self.staged_install(&stdin, timeout, cancel).await {
                Ok(output) => Ok(output),
                Err(err) if is_warm_failure(&err) => {
                    self.fallback
                        .run_shell_stdin(cmd, stdin, timeout, cancel)
                        .await
                        .map_err(|fb| format!("{}; fallback failed: {fb}", err.render()))
                }
                Err(err) => Err(err.render()),
            }
        })
    }

    fn warm_up<'a>(
        &'a self,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move {
            match self.warm(cancel).await {
                Ok(uid) => Ok(uid),
                Err(err) if is_warm_failure(&err) => {
                    match self.fallback.run_shell("id", cancel).await {
                        Ok(output) if output.code == 0 => match parse_uid(&output.combined()) {
                            Some(uid) => Ok(uid),
                            None => Err(format!("{}; fallback `id` gave no uid", err.render())),
                        },
                        Ok(output) => Err(format!(
                            "{}; fallback `id` exited {}",
                            err.render(),
                            output.code
                        )),
                        Err(fb) => Err(format!("{}; fallback failed: {fb}", err.render())),
                    }
                }
                Err(err) => Err(err.render()),
            }
        })
    }

    fn last_error(&self) -> Option<String> {
        let slot = self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.clone().map(|err| err.render())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    use super::{
        install_chunk_commands, staged_command, PersistentRishRunner, STAGING_PATH,
    };
    use crate::pilot::apps;
    use crate::pilot::framing::PilotPhase;
    use crate::pilot::rish::RishRunner;

    /// Runner over a fake `rish` script that just execs `/bin/sh`.
    fn test_runner() -> (PersistentRishRunner, tempfile::TempDir) {
        let dir = tempdir().expect("tempdir");
        let script = dir.path().join("rish");
        std::fs::write(&script, "#!/bin/sh\nexec /bin/sh \"$@\"\n").expect("fake rish");
        let mut perms = std::fs::metadata(&script).expect("metadata").permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(&script, perms).expect("chmod script");
        let runner = PersistentRishRunner::with_shell(script, PathBuf::from("/bin/sh"));
        (runner, dir)
    }

    /// Pid of the live persistent shell, if any (same-process proof).
    async fn shell_pid(runner: &PersistentRishRunner) -> Option<u32> {
        runner
            .inner
            .lock()
            .await
            .as_ref()
            .and_then(|proc| proc.child.id())
    }

    #[tokio::test]
    async fn warm_returns_the_shell_uid() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let uid = runner.warm(&cancel).await.expect("warm parses `id`");
        assert!(runner.last_error().is_none());
        let again = runner.warm(&cancel).await.expect("warm again");
        assert_eq!(again, uid);
    }

    #[tokio::test]
    async fn two_sequential_commands_reuse_the_same_pid() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let first = runner
            .exec("echo one", Duration::from_secs(5), &cancel)
            .await
            .expect("first");
        assert_eq!(first.stdout_text(), "one\n");
        let pid = shell_pid(&runner).await.expect("live shell");
        let second = runner
            .exec("echo two", Duration::from_secs(5), &cancel)
            .await
            .expect("second");
        assert_eq!(second.stdout_text(), "two\n");
        assert_eq!(shell_pid(&runner).await, Some(pid), "shell must persist");
    }

    #[tokio::test]
    async fn exit_code_passes_through() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let out = runner
            .exec("exit 7", Duration::from_secs(5), &cancel)
            .await
            .expect("exit 7 is an output, not a transport error");
        assert_eq!(out.code, 7);
        // A non-zero command exit keeps the healthy shell alive.
        assert!(shell_pid(&runner).await.is_some());
    }

    #[tokio::test]
    async fn large_stdout_and_stderr_are_drained_concurrently() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let cmd = "head -c 1048576 /dev/zero | tr '\\0' 'x'; \
                   head -c 1048576 /dev/zero | tr '\\0' 'y' >&2";
        let out = runner
            .exec(cmd, Duration::from_secs(10), &cancel)
            .await
            .expect("1 MiB each way must not deadlock");
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.len(), 1024 * 1024);
        assert!(out.stdout.iter().all(|byte| *byte == b'x'));
        assert_eq!(out.stderr.len(), 1024 * 1024);
        assert!(out.stderr.bytes().all(|byte| byte == b'y'));
    }

    #[tokio::test]
    async fn binary_bytes_round_trip() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let out = runner
            .exec(r"printf '\0\1\n'", Duration::from_secs(5), &cancel)
            .await
            .expect("binary output");
        assert_eq!(out.stdout, vec![0_u8, 1, b'\n']);
        assert_eq!(out.code, 0);
    }

    #[tokio::test]
    async fn timeout_recycles_the_shell_without_poisoning_the_next_call() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let pid = {
            runner
                .warm(&cancel)
                .await
                .expect("warm before timeout");
            shell_pid(&runner).await.expect("warm pid")
        };
        let err = runner
            .exec("sleep 30", Duration::from_secs(1), &cancel)
            .await
            .expect_err("sleep 30 must time out at 1s");
        assert_eq!(err.phase, PilotPhase::CommandTimeout, "{err:?}");
        assert!(shell_pid(&runner).await.is_none(), "stuck shell cleared");
        assert!(
            runner.last_error().expect("recorded").contains("command_timeout"),
            "last_error renders the timeout phase"
        );
        let out = runner
            .exec("echo ok", Duration::from_secs(5), &cancel)
            .await
            .expect("next call succeeds on a fresh shell");
        assert_eq!(out.stdout_text(), "ok\n");
        let new_pid = shell_pid(&runner).await.expect("respawned shell");
        assert_ne!(new_pid, pid, "respawn must be a new process");
    }

    /// The command's own inner `timeout` fires well before the wrapper
    /// deadline (the `timeout 6 uiautomator dump` under a 10s host bound
    /// shape): exit 124 is a plain output and the same shell serves the
    /// next command.
    #[tokio::test]
    async fn inner_timeout_exit_124_keeps_the_same_shell_alive() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        runner.warm(&cancel).await.expect("warm before inner timeout");
        let pid = shell_pid(&runner).await.expect("warm pid");
        let out = runner
            .exec("timeout 1 sleep 5", Duration::from_secs(5), &cancel)
            .await
            .expect("inner timeout surfaces as exit 124, not a transport error");
        assert_eq!(out.code, 124);
        assert_eq!(shell_pid(&runner).await, Some(pid), "shell stays healthy");
        let next = runner
            .exec("echo ok", Duration::from_secs(5), &cancel)
            .await
            .expect("next command on the same shell");
        assert_eq!(next.stdout_text(), "ok\n");
        assert_eq!(shell_pid(&runner).await, Some(pid), "same pid throughout");
    }

    #[tokio::test]
    async fn errors_carry_host_state_from_the_installed_source() {
        let (runner, _dir) = test_runner();
        runner.set_host_state_source(Arc::new(|| (Some(true), Some(false))));
        let cancel = CancellationToken::new();
        let err = runner
            .exec("sleep 30", Duration::from_secs(1), &cancel)
            .await
            .expect_err("sleep 30 must time out at 1s");
        assert_eq!(err.fgs_active, Some(true));
        assert_eq!(err.ui_foreground, Some(false));
        let rendered = err.render();
        assert!(rendered.contains("(fgs=on, mesa=background)"), "{rendered}");
        let recorded = runner.last_error().expect("recorded after annotate");
        assert!(recorded.contains("(fgs=on, mesa=background)"), "{recorded}");
    }

    #[tokio::test]
    async fn cancel_gives_cancelled_and_the_next_call_recovers() {
        let (runner, _dir) = test_runner();
        let runner = Arc::new(runner);
        let token = CancellationToken::new();
        let task_token = token.clone();
        let task_runner = Arc::clone(&runner);
        let task = tokio::spawn(async move {
            task_runner
                .exec("sleep 30", Duration::from_secs(20), &task_token)
                .await
        });
        tokio::time::sleep(Duration::from_millis(250)).await;
        token.cancel();
        let err = task.await.expect("task").expect_err("cancelled exec");
        assert_eq!(err.phase, PilotPhase::Cancelled, "{err:?}");
        assert!(shell_pid(&runner).await.is_none(), "cancelled shell cleared");
        let out = runner
            .exec("echo ok", Duration::from_secs(5), &CancellationToken::new())
            .await
            .expect("next call succeeds after cancel");
        assert_eq!(out.stdout_text(), "ok\n");
    }

    #[test]
    fn staged_command_matches_the_apps_builder() {
        assert_eq!(
            staged_command(apps::INSTALL_STAGING_PATH),
            apps::install_staged_command()
        );
    }

    #[tokio::test]
    async fn staged_install_chunking_writes_exactly_the_input_bytes() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let bytes: Vec<u8> = (0..100_000_u32).map(|i| (i % 251) as u8).collect();
        let commands = install_chunk_commands(&bytes, STAGING_PATH);
        assert_eq!(commands.first().expect("truncate cmd"), &format!(": > {STAGING_PATH}"));
        assert_eq!(commands.last().expect("install cmd"), &staged_command(STAGING_PATH));
        assert!(commands.len() > 3, "100k bytes span several default chunks");
        // Execute every upload command (all but the prod `pm install`
        // tail) over the persistent shell; the staged file must then
        // hold exactly the input bytes.
        for command in &commands[..commands.len() - 1] {
            let out = runner
                .exec(command, Duration::from_secs(5), &cancel)
                .await
                .expect("chunk command");
            assert_eq!(out.code, 0, "chunk failed: {command} -> {out:?}");
        }
        let staged = std::fs::read(STAGING_PATH).expect("staged file");
        assert_eq!(staged, bytes);
        let _ = std::fs::remove_file(STAGING_PATH);
    }

    #[tokio::test]
    async fn warm_up_and_trait_timeout_run_over_the_shell() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let uid = runner.warm_up(&cancel).await.expect("warm_up delegates to warm");
        assert_eq!(uid, runner.warm(&cancel).await.expect("warm again"));
        let out = runner
            .run_shell_timeout("echo trait", Duration::from_secs(5), &cancel)
            .await
            .expect("run_shell_timeout over the persistent shell");
        assert_eq!(out.stdout_text(), "trait\n");
    }
}
