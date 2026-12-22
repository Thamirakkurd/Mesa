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
//! a dropped `exec`/`warm` future (an outer deadline discarding the
//! future mid-command leaves the framed output unread in the channels),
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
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
use super::stage_server::{
    parse_stage_verify, sha256_hex, stage_download_command, StageServer, STAGE_ACCEPT_TIMEOUT,
};
use super::PilotStatusUpdate;
use crate::util::process;

/// Budget for the warm-up `id` handshake over a freshly spawned shell.
#[cfg(not(test))]
const WARM_TIMEOUT: Duration = Duration::from_secs(8);
/// Test warm budget: short enough to exercise the stall path quickly.
#[cfg(test)]
const WARM_TIMEOUT: Duration = Duration::from_millis(1200);
/// How long a warm-up failure is replayed from cache instead of paying
/// another full handshake (with Shizuku down, every tool call would
/// otherwise burn two handshake timeouts before the per-call fallback).
#[cfg(not(test))]
const WARM_FAILURE_BACKOFF: Duration = Duration::from_secs(30);
/// Test backoff: short enough to observe the retry after expiry.
#[cfg(test)]
const WARM_FAILURE_BACKOFF: Duration = Duration::from_millis(300);
/// Host-side grace past the caller's timeout before the shell is killed.
const HOST_GRACE: Duration = Duration::from_secs(2);
/// Cap on captured stdout/stderr per framed command: a runaway command
/// must fail the call (and recycle the shell) instead of growing the
/// buffer until the host OOMs.
const MAX_CAPTURE_BUF_BYTES: usize = 16 * 1024 * 1024;
/// Sentinel exit code `timeout` reports when it kills its command.
const DEVICE_TIMEOUT_EXIT: i32 = 124;
/// Exit code when the wrapper's `timeout -s KILL` actually lands the
/// kill: coreutils/toybox `timeout` then reports 128+9 instead of
/// 124. 137 always means a wrapper kill (SIGKILL), so the shell is
/// recycled regardless of elapsed time; an inner `timeout` reports
/// plain 124 well before the deadline.
const DEVICE_KILL_EXIT: i32 = 137;

/// Live host-state source installed by `PilotService` (fgs, ui foreground).
///
/// The runner trait reports failures as rendered `String`s, so annotating
/// structured [`PilotError`]s at this layer — before any `render()` — is
/// the wiring that needs the fewest signature changes: no trait method
/// changes type, and every render path below inherits real values.
pub(crate) type HostStateSource = Arc<dyn Fn() -> (Option<bool>, Option<bool>) + Send + Sync>;
/// Live staged-upload progress sink, mirrored from the `PilotService`
/// status sink by `PilotService::set_status_sink` (see `pilot/mod.rs`).
/// Carries the caller's cancellation token and starting stop epoch so
/// stale upload ticks cannot land after Stop.
pub(crate) type StageProgressSink =
    Arc<dyn Fn(&CancellationToken, u64, PilotStatusUpdate) + Send + Sync>;
/// Shared cell holding the optional [`StageProgressSink`].
type StageProgressCell = Arc<Mutex<Option<StageProgressSink>>>;
/// Fresh private staging path for one APK install.
///
/// Every install stages under a new random name created with `umask 077`,
/// so nothing already sitting in the shared `/data/local/tmp` can be
/// installed in its place (TOCTOU). Tests use a scratch directory so the
/// chunk upload never touches the Android path.
fn new_staging_path() -> String {
    if cfg!(test) {
        format!(
            "{}/mesa-pilot-{}.apk",
            std::env::temp_dir().display(),
            super::stage_server::new_stage_token()
        )
    } else {
        super::apps::install_staging_path()
    }
}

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

/// Error for a call Stop reached before anything was written to the shell.
///
/// Returned *before* the shell is touched, so unlike a mid-command
/// cancellation it does not recycle a healthy shell.
fn not_sent_error() -> PilotError {
    pilot_error(
        PilotPhase::Cancelled,
        Instant::now(),
        super::rish::NOT_SENT.to_owned(),
        String::new(),
    )
}

/// Publish one staged-upload progress tick (`0%`, mid-transfer, `100%`)
/// to the shared sink, mirroring the `burst_progress` pattern: percent
/// rides both the step label and the `(current, total)` progress pair.
fn emit_stage_tick(
    cell: &StageProgressCell,
    cancel: &CancellationToken,
    expected_epoch: u64,
    sent: u64,
    total: u64,
) {
    if cancel.is_cancelled() {
        return;
    }
    let pct = if total == 0 {
        100
    } else {
        u32::try_from(sent.saturating_mul(100) / total)
            .unwrap_or(100)
            .min(100)
    };
    let sink = {
        let guard = cell.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    };
    if let Some(sink) = sink {
        sink(
            cancel,
            expected_epoch,
            PilotStatusUpdate::progress(format!("Pilot: Installing APK ({pct}%)"), pct, 100),
        );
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
/// installs and removes the staged file (see [`staged_command`]). The
/// chunk payload travels base64 inside the command text (decoded once on
/// device by `base64 -d`); `wrap_command` additionally base64-wraps the
/// whole framed line for shell safety, which is framing, not a second
/// payload encoding the fallback can remove. At the raised 512 KiB raw
/// chunk size a 13 MB APK needs ~26 chunk round-trips instead of ~278.
/// [`PersistentRishRunner::chunked_stage`] additionally verifies the
/// staged size with `stat` between the chunks and the install command.
fn install_chunk_commands(bytes: &[u8], staging: &str) -> Vec<String> {
    install_chunk_commands_sized(bytes, staging, DEFAULT_CHUNK_BYTES)
}

/// Same layout with an explicit raw chunk size (tests use a small one so the
/// hand-written `wrap_command` payload stays shell-friendly).
fn install_chunk_commands_sized(bytes: &[u8], staging: &str, chunk_bytes: usize) -> Vec<String> {
    let mut commands = vec![super::apps::staging_truncate_command(staging)];
    for chunk in chunk_b64(bytes, chunk_bytes) {
        commands.push(format!("printf %s '{chunk}' | base64 -d >> {staging}"));
    }
    commands.push(staged_command(staging));
    commands
}

/// Raw bytes uploaded once chunk command `command_index` has landed
/// (`commands[0]` is the truncate, `commands[1]` the first chunk).
fn uploaded_bytes(command_index: usize, total: u64) -> u64 {
    u64::try_from(command_index)
        .unwrap_or(u64::MAX)
        .saturating_mul(DEFAULT_CHUNK_BYTES as u64)
        .min(total)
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
    /// Set for the duration of one framed command and cleared only when
    /// that command's future completes normally. Still set when the
    /// next call acquires the slot means the previous future was
    /// dropped mid-command: its unread output is still queued in the
    /// channels, so the shell must be recycled before reuse.
    in_flight: bool,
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
                    let wrapper_fired = code == DEVICE_TIMEOUT_EXIT || code == DEVICE_KILL_EXIT;
                    if wrapper_fired
                        && (code == DEVICE_KILL_EXIT
                            || started.elapsed() >= Duration::from_secs(u64::from(device_secs)))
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
                    Some(bytes) => {
                        if stdout_buf.len().saturating_add(bytes.len()) > MAX_CAPTURE_BUF_BYTES {
                            return Err(pilot_error(
                                PilotPhase::ReadEof,
                                started,
                                "persistent rish output exceeded 16 MiB buffer cap".to_owned(),
                                String::new(),
                            ));
                        }
                        stdout_buf.extend_from_slice(&bytes);
                    }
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
                    Some(bytes) => {
                        if stderr_buf.len().saturating_add(bytes.len()) > MAX_CAPTURE_BUF_BYTES {
                            return Err(pilot_error(
                                PilotPhase::ReadEof,
                                started,
                                "persistent rish output exceeded 16 MiB buffer cap".to_owned(),
                                String::new(),
                            ));
                        }
                        stderr_buf.extend_from_slice(&bytes);
                    }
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

/// Recycle a shell whose previous framed command never completed.
///
/// Normal completions clear `in_flight` before releasing the slot lock,
/// so a still-set flag can only mean the earlier `exec`/`warm` future
/// was dropped mid-command (an outer deadline won): the rest of that
/// command's output is still queued in the pipes and would otherwise
/// be prepended to the next command's result.
async fn recycle_if_dirty(slot: &mut Option<ShellProc>) {
    if slot.as_ref().is_some_and(|proc| proc.in_flight) {
        clear_slot(slot).await;
    }
}

/// Long-lived `rish` shell behind a mutex, with a per-call fallback.
pub struct PersistentRishRunner {
    rish_path: PathBuf,
    shell: PathBuf,
    inner: tokio::sync::Mutex<Option<ShellProc>>,
    fallback: HostRishRunner,
    last_error: std::sync::Mutex<Option<PilotError>>,
    /// Latest warm-up failure and when it happened, replayed for
    /// [`WARM_FAILURE_BACKOFF`] so a down Shizuku costs one handshake
    /// per backoff window, not one per tool call.
    warm_failure: std::sync::Mutex<Option<(Instant, PilotError)>>,
    /// Optional live host-state getter (see [`HostStateSource`]).
    host_state_source: std::sync::Mutex<Option<HostStateSource>>,
    /// Shared staged-upload progress cell; `PilotService` mirrors its
    /// status sink into this cell (see [`Self::stage_progress_cell`]).
    stage_progress: StageProgressCell,
    /// Shared user-stop counter from `PilotService`, bound into upload ticks
    /// so a stale staging callback can never land after Stop.
    stop_epoch_source: Mutex<Arc<AtomicU64>>,
    /// Set by [`RishRunner::reset`] when the slot was busy: the next
    /// warm/exec recycles the shell via `clear_slot` before any reuse.
    recycle_pending: AtomicBool,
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
            warm_failure: std::sync::Mutex::new(None),
            host_state_source: std::sync::Mutex::new(None),
            stage_progress: Arc::new(Mutex::new(None)),
            stop_epoch_source: Mutex::new(Arc::new(AtomicU64::new(0))),
            recycle_pending: AtomicBool::new(false),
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

    /// Share `PilotService`'s `stop_epoch` counter with upload progress ticks.
    pub(crate) fn set_stop_epoch_source(&self, source: Arc<AtomicU64>) {
        *self
            .stop_epoch_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = source;
    }

    fn current_stop_epoch(&self) -> u64 {
        self.stop_epoch_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .load(Ordering::SeqCst)
    }

    /// Shared staged-upload progress cell, handed to `PilotService` at
    /// construction so its status sink can be mirrored into this runner.
    pub(crate) fn stage_progress_cell(&self) -> StageProgressCell {
        Arc::clone(&self.stage_progress)
    }

    /// Publish one staged-upload tick through the shared progress cell.
    fn emit_stage_progress(
        &self,
        cancel: &CancellationToken,
        expected_epoch: u64,
        sent: u64,
        total: u64,
    ) {
        emit_stage_tick(&self.stage_progress, cancel, expected_epoch, sent, total);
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

    /// The cached warm-up failure while it is still inside the backoff
    /// window (`std` mutex only held inside this sync call).
    fn cached_warm_failure(&self) -> Option<PilotError> {
        let slot = self
            .warm_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (at, err) = slot.as_ref()?;
        if at.elapsed() < WARM_FAILURE_BACKOFF {
            Some(err.clone())
        } else {
            None
        }
    }

    /// Stamp a warm-up failure for [`Self::cached_warm_failure`].
    fn record_warm_failure(&self, err: &PilotError) {
        let mut slot = self
            .warm_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some((Instant::now(), err.clone()));
    }

    /// Recycle the slot when [`RishRunner::reset`] queued a recycle while
    /// the shell was busy, otherwise a shell left dirty by a dropped
    /// earlier future (see [`recycle_if_dirty`]).
    async fn recycle_if_stale(&self, slot: &mut Option<ShellProc>) {
        if self.recycle_pending.swap(false, Ordering::SeqCst) {
            clear_slot(slot).await;
        } else {
            recycle_if_dirty(slot).await;
        }
    }

    /// Spawn a fresh persistent shell and hand out its stdio plumbing.
    async fn spawn_proc(&self) -> Result<ShellProc, PilotError> {
        let started = Instant::now();
        let mut command = Command::new(&self.shell);
        command
            .arg(&self.rish_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.process_group(0);
        let mut child = process::start(command).await.map_err(|err| {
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
            in_flight: false,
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
        if cancel.is_cancelled() {
            return Err(not_sent_error());
        }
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
    ///
    /// A shell left dirty by a dropped earlier future is recycled
    /// first; with no shell live, a warm-up failure still inside its
    /// backoff window is replayed from cache instead of paying another
    /// handshake. Fresh failures are stamped for the cache here, so
    /// both [`Self::warm`] and the `exec` path share the behaviour.
    async fn warm_locked(
        &self,
        slot: &mut Option<ShellProc>,
        cancel: &CancellationToken,
    ) -> Result<u32, PilotError> {
        self.recycle_if_stale(slot).await;
        if slot.is_none() {
            if let Some(err) = self.cached_warm_failure() {
                return Err(err);
            }
        }
        let result = self.warm_inner(slot, cancel).await;
        if let Err(err) = &result {
            if is_warm_failure(err) {
                self.record_warm_failure(err);
            }
        }
        result
    }

    /// The handshake itself: spawn when needed, then prove `uid`.
    async fn warm_inner(
        &self,
        slot: &mut Option<ShellProc>,
        cancel: &CancellationToken,
    ) -> Result<u32, PilotError> {
        if let Some(proc) = slot.as_ref() {
            if let Some(uid) = proc.uid {
                return Ok(uid);
            }
        }
        if cancel.is_cancelled() {
            return Err(not_sent_error());
        }
        if slot.is_none() {
            *slot = Some(self.spawn_proc().await?);
        }
        let started = Instant::now();
        let proc = slot.as_mut().expect("shell just spawned");
        proc.in_flight = true;
        let result = proc.run_command("id", WARM_TIMEOUT, cancel).await;
        if let Some(proc) = slot.as_mut() {
            proc.in_flight = false;
        }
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
        // Waiting for the slot may have outlived the caller: a stopped call
        // never writes a frame, and the healthy shell is left alone.
        if cancel.is_cancelled() {
            return Err(not_sent_error());
        }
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
    ///
    /// A shell left dirty by a dropped earlier future is recycled
    /// before anything else runs on it, and this command marks the
    /// shell in-flight until its future completes normally.
    async fn exec_locked(
        &self,
        slot: &mut Option<ShellProc>,
        cmd: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, PilotError> {
        self.recycle_if_stale(slot).await;
        if slot.is_none() {
            self.warm_locked(slot, cancel).await?;
        }
        // Warming can take seconds; recheck before the frame is written.
        if cancel.is_cancelled() {
            return Err(not_sent_error());
        }
        let proc = slot.as_mut().expect("warm shell present");
        proc.in_flight = true;
        let result = proc.run_command(cmd, timeout, cancel).await;
        match result {
            Ok(output) => {
                if let Some(proc) = slot.as_mut() {
                    proc.in_flight = false;
                }
                Ok(output)
            }
            Err(err) => {
                clear_slot(slot).await;
                Err(err)
            }
        }
    }

    /// Remove a partially uploaded staging file, best effort.
    ///
    /// Runs on a fresh token so a caller cancellation cannot strand
    /// the partial APK in `/data/local/tmp`; the budget is capped so
    /// cleanup never doubles the failing call's wait. Its own result
    /// is ignored — the original failure is what gets returned.
    async fn cleanup_staging(&self, staging: &str, timeout: Duration) {
        let budget = timeout.min(Duration::from_secs(10));
        let fresh = CancellationToken::new();
        let remove = format!("rm -f {staging}");
        let _ = self.exec(&remove, budget, &fresh).await;
    }

    /// Stage `bytes` at the staging path, then run `pm install` on it.
    ///
    /// First tries the single-shot loopback pull ([`Self::try_fast_stage`]):
    /// one device command instead of ~280 chunk round-trips for a 13 MB
    /// APK. Any fast-path miss (no `nc`, wrong-token timeout, size or
    /// SHA-256 mismatch) falls back to the chunk upload
    /// ([`Self::chunked_stage`]). Returns the install command's own
    /// output (its exit code is the `pm install` result, so the
    /// `INSTALL_FAILED_UPDATE_INCOMPATIBLE` handling upstream is
    /// unchanged); transport errors clean up the partial staging file
    /// before propagating.
    async fn staged_install(
        &self,
        bytes: &[u8],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, PilotError> {
        // Nothing is staged yet, so a stopped install has nothing to clean up.
        if cancel.is_cancelled() {
            return Err(not_sent_error());
        }
        // A fresh private path per install: never trust an existing file.
        let staging = new_staging_path();
        match self.try_fast_stage(bytes, &staging, timeout, cancel).await {
            Ok(Some(output)) => return Ok(output),
            Ok(None) => {
                if cancel.is_cancelled() {
                    return Err(not_sent_error());
                }
                log::debug!("mesa-pilot fast APK staging missed; using the chunk upload");
            }
            Err(err) => {
                self.cleanup_staging(&staging, timeout).await;
                return Err(err);
            }
        }
        self.chunked_stage(bytes, &staging, timeout, cancel).await
    }

    /// Fast path: device `nc` pulls the APK from the single-use loopback
    /// staging socket in one command, verified by size + SHA-256 parsed
    /// from that same command's output before `pm install` runs.
    ///
    /// `Ok(Some(_))` is the finished install output, `Ok(None)` asks the
    /// caller to fall back to chunks, and `Err` is a transport failure
    /// (timeout/cancel/warm failure) the caller must not mask by retrying
    /// the same upload over a recycled shell.
    async fn try_fast_stage(
        &self,
        bytes: &[u8],
        staging: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<RishOutput>, PilotError> {
        let server = match StageServer::bind().await {
            Ok(server) => server,
            Err(err) => {
                log::debug!("mesa-pilot staging socket unavailable: {err}");
                return Ok(None);
            }
        };
        let expected_hash = sha256_hex(bytes);
        let command = stage_download_command(server.token(), server.port(), staging);
        let cell = Arc::clone(&self.stage_progress);
        let progress_cancel = cancel.clone();
        let expected_epoch = self.current_stop_epoch();
        let progress: Arc<dyn Fn(u64, u64) + Send + Sync> = Arc::new(move |sent, total| {
            emit_stage_tick(&cell, &progress_cancel, expected_epoch, sent, total)
        });
        let owned = bytes.to_vec();
        let stage_cancel = cancel.clone();
        let served = tokio::spawn(async move {
            server
                .serve_once(owned, STAGE_ACCEPT_TIMEOUT, &stage_cancel, &progress)
                .await
        });
        let output = match self.exec(&command, timeout, cancel).await {
            Ok(output) => output,
            Err(err) => {
                served.abort();
                return Err(err);
            }
        };
        if output.code != 0 {
            // `nc` missing (127) or the pull failed: drop the listener
            // task (its socket closes with it) and fall back to chunks.
            served.abort();
            return Ok(None);
        }
        let sent = match served.await {
            Ok(Ok(sent)) => sent,
            _ => return Ok(None),
        };
        if sent != bytes.len() as u64 {
            return Ok(None);
        }
        match parse_stage_verify(&output.stdout_text()) {
            Some((size, hash)) if size == bytes.len() as u64 && hash == expected_hash => {}
            _ => return Ok(None),
        }
        let install = staged_command(staging);
        match self.exec(&install, timeout, cancel).await {
            Ok(output) => Ok(Some(output)),
            Err(err) => Err(err),
        }
    }

    /// Fallback: upload in 512 KiB base64 chunks over the persistent
    /// shell, verify the staged size with `stat`, then install.
    ///
    /// A failing chunk stops the upload, removes the partial staging
    /// file, and returns that chunk's output; a transport error likewise
    /// cleans up before propagating.
    async fn chunked_stage(
        &self,
        bytes: &[u8],
        staging: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, PilotError> {
        if cancel.is_cancelled() {
            return Err(not_sent_error());
        }
        let expected_epoch = self.current_stop_epoch();
        let total = bytes.len() as u64;
        self.emit_stage_progress(cancel, expected_epoch, 0, total);
        let commands = install_chunk_commands(bytes, staging);
        let last = commands.len() - 1;
        let mut mid_emitted = false;
        for (index, command) in commands.iter().enumerate() {
            if index == last {
                break;
            }
            let output = match self.exec(command, timeout, cancel).await {
                Ok(output) => output,
                Err(err) => {
                    self.cleanup_staging(staging, timeout).await;
                    return Err(err);
                }
            };
            if output.code != 0 {
                self.cleanup_staging(staging, timeout).await;
                return Ok(output);
            }
            if index >= 1 && !mid_emitted {
                let sent = uploaded_bytes(index, total);
                if sent > 0 && sent < total && sent.saturating_mul(2) >= total {
                    mid_emitted = true;
                    self.emit_stage_progress(cancel, expected_epoch, sent, total);
                }
            }
        }
        let stat_command = format!("stat -c %s {staging}");
        let verified = match self.exec(&stat_command, timeout, cancel).await {
            Ok(output) => output,
            Err(err) => {
                self.cleanup_staging(staging, timeout).await;
                return Err(err);
            }
        };
        let staged_size = verified.stdout_text();
        if verified.code != 0 || staged_size.trim().parse::<u64>().ok() != Some(total) {
            self.cleanup_staging(staging, timeout).await;
            return Ok(RishOutput {
                code: 1,
                stdout: verified.stdout,
                stderr: format!(
                    "staged APK size mismatch: expected {total} bytes, \
                     stat said `{}`",
                    staged_size.trim()
                ),
            });
        }
        self.emit_stage_progress(cancel, expected_epoch, total, total);
        match self.exec(&commands[last], timeout, cancel).await {
            Ok(output) => Ok(output),
            Err(err) => {
                self.cleanup_staging(staging, timeout).await;
                Err(err)
            }
        }
    }
}

impl RishRunner for PersistentRishRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            match self.exec(cmd, CAPTURE_TIMEOUT, cancel).await {
                Ok(output) => Ok(output),
                Err(err) if is_warm_failure(&err) && !cancel.is_cancelled() => self
                    .fallback
                    .run_shell(cmd, cancel)
                    .await
                    .map_err(|fb| format!("{}; fallback failed: {fb}", err.render())),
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
                Err(err) if is_warm_failure(&err) && !cancel.is_cancelled() => self
                    .fallback
                    .run_shell_timeout(cmd, timeout, cancel)
                    .await
                    .map_err(|fb| format!("{}; fallback failed: {fb}", err.render())),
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
                return self
                    .fallback
                    .run_shell_stdin(cmd, stdin, timeout, cancel)
                    .await;
            }
            match self.staged_install(&stdin, timeout, cancel).await {
                Ok(output) => Ok(output),
                Err(err) if is_warm_failure(&err) && !cancel.is_cancelled() => self
                    .fallback
                    .run_shell_stdin(cmd, stdin, timeout, cancel)
                    .await
                    .map_err(|fb| format!("{}; fallback failed: {fb}", err.render())),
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
                Err(err) if is_warm_failure(&err) && !cancel.is_cancelled() => {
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

    fn reset(&self) {
        // The application id changed: any live shell was spawned under the
        // old `rish` script and must not serve another command. When the
        // slot is idle, recycle it right here (kill the process group and
        // drop the shell via the same teardown `clear_slot` performs);
        // when a command holds the slot, queue the recycle so the next
        // warm/exec clears it through `clear_slot` before reuse.
        *self
            .warm_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.recycle_pending.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.inner.try_lock() {
            if let Some(proc) = slot.take() {
                self.recycle_pending.store(false, Ordering::SeqCst);
                kill_group_signal(proc.pid(), libc::SIGKILL);
                proc.stdout_task.abort();
                proc.stderr_task.abort();
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    use super::{
        install_chunk_commands_sized, new_staging_path, staged_command, PersistentRishRunner,
    };
    use crate::pilot::apps;
    use crate::pilot::framing::PilotPhase;
    use crate::pilot::rish::RishRunner;

    /// Runner over a fake `rish` script that just execs `/bin/sh`.
    fn test_runner() -> (PersistentRishRunner, tempfile::TempDir) {
        script_runner("#!/bin/sh\nexec /bin/sh \"$@\"\n")
    }

    /// Runner whose fake `rish` script is `body` (e.g. a stalling one).
    fn script_runner(body: &str) -> (PersistentRishRunner, tempfile::TempDir) {
        let dir = tempdir().expect("tempdir");
        let script = dir.path().join("rish");
        std::fs::write(&script, body).expect("fake rish");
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
    async fn reset_recycles_an_idle_shell_before_reuse() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        runner.warm(&cancel).await.expect("initial warm");
        let pid = shell_pid(&runner).await.expect("live shell before reset");

        // Idle shell: `reset` takes the slot directly, so no recycle is
        // left queued for the next warm/exec.
        runner.reset();
        assert!(shell_pid(&runner).await.is_none(), "idle shell was dropped");

        runner.warm(&cancel).await.expect("warm after reset");
        assert_ne!(
            shell_pid(&runner).await,
            Some(pid),
            "a fresh shell was spawned"
        );
    }

    #[tokio::test]
    async fn reset_while_busy_queues_recycle_for_the_next_warm() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        runner.warm(&cancel).await.expect("initial warm");
        let pid = shell_pid(&runner).await.expect("live shell before reset");

        // Holding the async mutex emulates an in-flight command: `try_lock`
        // fails, so `reset` must defer the recycle instead of dropping it.
        let guard = runner.inner.lock().await;
        runner.reset();
        drop(guard);

        // The next warm honors the queued recycle before reusing the slot.
        runner
            .warm(&cancel)
            .await
            .expect("warm after queued recycle");
        assert_ne!(
            shell_pid(&runner).await,
            Some(pid),
            "stale shell was recycled"
        );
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
            runner.warm(&cancel).await.expect("warm before timeout");
            shell_pid(&runner).await.expect("warm pid")
        };
        let err = runner
            .exec("sleep 30", Duration::from_secs(1), &cancel)
            .await
            .expect_err("sleep 30 must time out at 1s");
        assert_eq!(err.phase, PilotPhase::CommandTimeout, "{err:?}");
        assert!(shell_pid(&runner).await.is_none(), "stuck shell cleared");
        assert!(
            runner
                .last_error()
                .expect("recorded")
                .contains("command_timeout"),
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
        runner
            .warm(&cancel)
            .await
            .expect("warm before inner timeout");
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
    async fn a_call_cancelled_before_it_starts_writes_no_frame_and_keeps_the_shell() {
        let (runner, dir) = test_runner();
        let live = CancellationToken::new();
        runner.warm(&live).await.expect("warm");
        let pid = shell_pid(&runner).await;
        let marker = dir.path().join("ran");
        let stopped = CancellationToken::new();
        stopped.cancel();
        let command = format!("touch {}", marker.display());
        let err = runner
            .exec(&command, Duration::from_secs(5), &stopped)
            .await
            .expect_err("a pre-cancelled call is refused");
        assert_eq!(err.phase, PilotPhase::Cancelled, "{err:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!marker.exists(), "no frame may reach the shell");
        assert_eq!(
            shell_pid(&runner).await,
            pid,
            "a call that never wrote must not recycle a healthy shell"
        );
        let out = runner
            .exec("echo ok", Duration::from_secs(5), &live)
            .await
            .expect("the shell is still reusable");
        assert_eq!(out.stdout_text(), "ok\n");
    }

    #[tokio::test]
    async fn a_pre_cancelled_staged_install_stages_nothing() {
        let (runner, _dir) = test_runner();
        let stopped = CancellationToken::new();
        stopped.cancel();
        let err = runner
            .staged_install(b"apk-bytes", Duration::from_secs(5), &stopped)
            .await
            .expect_err("stopped install is refused");
        assert_eq!(err.phase, PilotPhase::Cancelled, "{err:?}");
        assert!(
            shell_pid(&runner).await.is_none(),
            "no shell was spawned just to clean up nothing"
        );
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
        assert!(
            shell_pid(&runner).await.is_none(),
            "cancelled shell cleared"
        );
        let out = runner
            .exec("echo ok", Duration::from_secs(5), &CancellationToken::new())
            .await
            .expect("next call succeeds after cancel");
        assert_eq!(out.stdout_text(), "ok\n");
    }

    #[test]
    fn staged_command_matches_the_apps_builder() {
        let staging = apps::install_staging_path();
        assert_eq!(
            staged_command(&staging),
            apps::install_staged_command(&staging)
        );
        // Per-install random name under the shared tmp dir, never fixed.
        assert!(staging.starts_with("/data/local/tmp/mesa-pilot-"));
        assert!(staging.ends_with(".apk"));
        assert_ne!(staging, apps::install_staging_path());
        // Created privately, and never left behind by the install chain.
        let commands = install_chunk_commands_sized(b"apk", &staging, 32 * 1024);
        assert_eq!(commands[0], format!("umask 077; : > {staging}"));
        let tail = commands.last().unwrap();
        assert!(tail.contains(&format!("pm install -r -t {staging}")));
        assert!(tail.contains(&format!("rm -f {staging}")));
    }

    #[tokio::test]
    async fn staged_install_chunking_writes_exactly_the_input_bytes() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        // Small chunks keep each double-wrapped command shell-friendly; the
        // production 512 KiB size is covered by framing's own unit test.
        let bytes: Vec<u8> = (0..100_000_u32).map(|i| (i % 251) as u8).collect();
        let staging = new_staging_path();
        let commands = install_chunk_commands_sized(&bytes, &staging, 32 * 1024);
        assert_eq!(
            commands.first().expect("truncate cmd"),
            &format!("umask 077; : > {staging}")
        );
        assert_eq!(
            commands.last().expect("install cmd"),
            &staged_command(&staging)
        );
        assert!(commands.len() > 3, "100k bytes span several chunks");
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
        let staged = std::fs::read(&staging).expect("staged file");
        assert_eq!(staged, bytes);
        let _ = std::fs::remove_file(&staging);
    }

    #[tokio::test]
    async fn warm_up_and_trait_timeout_run_over_the_shell() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        let uid = runner
            .warm_up(&cancel)
            .await
            .expect("warm_up delegates to warm");
        assert_eq!(uid, runner.warm(&cancel).await.expect("warm again"));
        let out = runner
            .run_shell_timeout("echo trait", Duration::from_secs(5), &cancel)
            .await
            .expect("run_shell_timeout over the persistent shell");
        assert_eq!(out.stdout_text(), "trait\n");
    }

    /// An outer deadline dropping the `exec` future mid-command must
    /// not leak that command's output into the next call: the dirty
    /// shell is recycled and the next result is exactly its own.
    #[tokio::test]
    async fn dropped_exec_future_recycles_the_dirty_shell() {
        let (runner, _dir) = test_runner();
        let cancel = CancellationToken::new();
        runner.warm(&cancel).await.expect("warm before drop");
        let pid = shell_pid(&runner).await.expect("warm pid");
        let dropped = tokio::time::timeout(
            Duration::from_millis(300),
            runner.exec(
                "printf 'STALE\\n'; sleep 5",
                Duration::from_secs(20),
                &cancel,
            ),
        )
        .await;
        assert!(dropped.is_err(), "outer deadline drops the exec future");
        let out = runner
            .exec("echo ok", Duration::from_secs(5), &cancel)
            .await
            .expect("next call succeeds on a recycled shell");
        assert_eq!(out.stdout_text(), "ok\n", "no stale output may leak");
        let new_pid = shell_pid(&runner).await.expect("respawned shell");
        assert_ne!(new_pid, pid, "dirty shell must be a new process");
    }

    /// With the handshake stalling, the first failure is paid in full
    /// but immediate retries replay the cached error at once; after
    /// the backoff window a fresh handshake is attempted again.
    #[tokio::test]
    async fn warm_failure_is_cached_for_the_backoff_window() {
        let (runner, _dir) = script_runner("#!/bin/sh\nsleep 30\n");
        let cancel = CancellationToken::new();
        let started = Instant::now();
        let err = runner.warm(&cancel).await.expect_err("stalled handshake");
        assert_eq!(err.phase, PilotPhase::BinderHandshake, "{err:?}");
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        let started = Instant::now();
        let cached = runner.warm(&cancel).await.expect_err("cached failure");
        assert_eq!(cached.phase, PilotPhase::BinderHandshake, "{cached:?}");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(350)).await;
        let started = Instant::now();
        let retried = runner.warm(&cancel).await.expect_err("retry after backoff");
        assert_eq!(retried.phase, PilotPhase::BinderHandshake, "{retried:?}");
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
    }

    /// The failure-path cleanup removes a partially uploaded file and
    /// leaves the shell healthy for the next command.
    #[tokio::test]
    async fn cleanup_staging_removes_a_partial_upload() {
        let (runner, dir) = test_runner();
        let cancel = CancellationToken::new();
        let staging = dir.path().join("partial.apk");
        std::fs::write(&staging, b"partial").expect("write partial staging");
        let staging_text = staging.to_str().expect("utf8 staging path");
        runner
            .cleanup_staging(staging_text, Duration::from_secs(5))
            .await;
        assert!(!staging.exists(), "partial staging file removed");
        let out = runner
            .exec("echo ok", Duration::from_secs(5), &cancel)
            .await
            .expect("shell healthy after cleanup");
        assert_eq!(out.stdout_text(), "ok\n");
    }
}
