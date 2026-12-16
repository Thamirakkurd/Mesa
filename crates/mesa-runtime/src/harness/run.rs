//! Headless `stream-json` execution of the hosted CLI binaries in PRoot.
//!
//! The NDJSON `result` event is authoritative: on Android the daemon's
//! `waitpid(-1)` reaper can collect a child's status first, so exit codes are
//! deliberately not used to decide success.

use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mesa_proto::{HarnessId, MessageStatus, ThinkingLevel, AUTH_REQUIRED_PREFIX};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::{sleep_until, timeout, Instant};
use tokio_util::sync::CancellationToken;

use super::ansi::strip_ansi;
use super::background::BackgroundTracker;
use super::control::{decision_frame, error_frame, parse_control_line, ControlLine, PendingTool};
use super::permissions::{permission_args, PermMode};
use super::spec::AGY_RESUME_FLAG;
use super::stream::{
    is_auth_error, AgyParser, ClaudeParser, DshParser, HarnessEvent, HarnessParser,
};
use crate::generation::{GenEvent, GenEventKind};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

const TAIL_LIMIT: usize = 2048;

/// Prompt sent when a transient failure is retried through `--resume`: the
/// resumed CLI session already holds the original request.
const RESUME_PROMPT: &str = "Continue from where you left off and finish the previous request.";
const ERROR_LIMIT: usize = 600;
const EXEC_SCRIPT: &str = "unset ANTHROPIC_API_KEY; exec \"$@\"";

/// `agy` runs without spawning background auto-updaters inside PRoot and reads
/// its file-backed OAuth token directly instead of probing an absent D-Bus bus.
const AGY_EXEC_SCRIPT: &str = "export AGY_CLI_DISABLE_AUTO_UPDATE=1 \
     AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1; unset ANTHROPIC_API_KEY; exec \"$@\"";

/// `dsh` runs with its home/telemetry pinned; the API key itself comes from
/// the mode-0600 `.credentials.yaml` written from the vault, never argv/env.
const DSH_EXEC_SCRIPT: &str = "export DSH_HOME=/root/.dsh DSH_TELEMETRY_DISABLED=1; \
     unset ANTHROPIC_API_KEY; exec \"$@\"";

fn exec_script(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => AGY_EXEC_SCRIPT,
        HarnessId::Claude => EXEC_SCRIPT,
        HarnessId::Deepseek => DSH_EXEC_SCRIPT,
    }
}

static START_MARK_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Fresh one-shot line that proves a guest launch reached its CLI.
///
/// A PRoot launch spawns the outer launcher, not the CLI: the guest program
/// can still be missing or fail to execute after a successful spawn. The
/// guest script therefore prints this line right before it `exec`s the CLI.
/// The mark lives only in the script text, which `bash` consumes before the
/// `exec` replaces it, so the CLI never sees it in its argv or environment.
/// Uniqueness comes from the wall clock plus a process-wide counter (no
/// `rand`/`uuid` crate in this workspace); it is a one-shot proof for one
/// spawn, never a credential, and it is never logged.
fn new_start_mark() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
    let count = START_MARK_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("__MESA_CLI_START_{nanos:016x}{count:016x}__")
}

/// Guest script that checks the CLI resolves, prints `mark`, then runs `base`
/// (which ends in `exec "$@"`). A CLI that cannot be found exits 127 with a
/// readable error and never prints the mark.
fn guest_start_script(base: &str, mark: &str) -> String {
    format!(
        "command -v \"$1\" >/dev/null 2>&1 \
         || {{ printf 'mesa: %s: command not found\\n' \"$1\" >&2; exit 127; }}; \
         printf '%s\\n' '{mark}'; {base}"
    )
}

/// Everything needed to run one headless CLI turn. No API key is carried.
pub struct HarnessRun {
    pub id: HarnessId,
    pub message_id: String,
    /// Immutable generation id bound by the session actor before spawn.
    pub generation_id: u64,
    pub token: CancellationToken,
    pub events: UnboundedSender<GenEvent>,
    pub launcher: ShellLauncher,
    pub workspace: Option<PathBuf>,
    pub guest_cwd: Option<String>,
    pub prompt: String,
    pub model: String,
    pub permission_mode: String,
    /// Orchestrator Read-only safety switch; overrides `permission_mode`.
    pub read_only: bool,
    pub resume: Option<String>,
    /// Extra guest environment (GitHub credentials) for the CLI process.
    pub extra_env: Vec<(String, String)>,
    /// Interactive-approval plumbing. Set only for Claude runs that are
    /// not already auto-approved (`PermMode::Auto` = bypass): the run
    /// sends each pending prompt here and blocks on the reply channel.
    /// `None` keeps the legacy headless behaviour (stdin closed), which
    /// non-Claude harnesses require.
    pub permission_tx: Option<UnboundedSender<PermissionRequestMsg>>,
    /// Allowlist scope for this run: the owning chat session id. Session
    /// prompts keep `message_id` as the prompt's `session_id` (UI queue
    /// key); orchestrator/table runs use `chat_session_id` for the
    /// allowlist and `source_label` for the modal header.
    pub chat_session_id: String,
    /// Header label, e.g. `"Claude · opus"` or `"Orchestrator · Executor"`.
    pub source_label: String,
    /// Plan/read-only runs auto-deny `ExitPlanMode` instead of prompting.
    pub plan_mode: bool,
    /// Optional CLI reasoning effort (`--effort <level>` on Claude Code).
    pub effort: Option<String>,
}

/// One pending approval handed from a Claude run to the session actor.
pub struct PermissionRequestMsg {
    pub pending: PendingTool,
    /// Turn id; becomes the prompt's `session_id` (UI queue key).
    pub message_id: String,
    /// Immutable generation id of the task that emitted this request.
    pub generation_id: u64,
    /// Owning chat session id; scopes the allowlist.
    pub chat_session_id: String,
    /// Modal header, e.g. `"Claude · opus"` / `"Orchestrator · Executor"`.
    pub source_label: String,
    /// Stage label for orchestrator/table runs, when applicable.
    pub stage_label: Option<String>,
    /// Reply channel the run blocks on (kept off `GenEvent` on purpose).
    pub reply: tokio::sync::oneshot::Sender<PermissionReply>,
}

/// The session's answer to one [`PermissionRequestMsg`].
#[derive(Debug, Clone)]
pub struct PermissionReply {
    pub decision: mesa_proto::PermissionDecision,
    pub reason: Option<String>,
    pub answers: Vec<(String, String)>,
}

impl Default for PermissionReply {
    fn default() -> Self {
        Self {
            decision: mesa_proto::PermissionDecision::Deny,
            reason: Some("Denied by user".to_owned()),
            answers: Vec::new(),
        }
    }
}

/// Claude Code argv. Interactive modes keep stdin open and send the
/// prompt as a `stream-json` line, so `--permission-prompt-tool stdio`
/// approvals flow back over the same pipe. `Auto` (`bypassPermissions`),
/// or any run with no `permission_tx` wired, keeps the legacy `-p` argv
/// launch so the prompt is never left undelivered to a null stdin.
pub fn claude_args(
    prompt: &str,
    model: &str,
    mode: &str,
    read_only: bool,
    resume: Option<&str>,
) -> Vec<String> {
    let interactive =
        super::permissions::effective_perm_mode(mode, read_only) != Some(PermMode::Auto);
    claude_args_inner(prompt, model, mode, read_only, resume, interactive)
}

/// The one condition that decides interactive stdin for a Claude run:
/// the argv carries no prompt and stdin must be piped — or the legacy
/// `-p` argv is used and stdin stays closed. Deriving both decisions
/// from this single predicate makes the null-stdin-with-no-prompt
/// mismatch impossible: a non-`Auto` run without `permission_tx` is
/// not interactive, so neither side picks the interactive form.
fn claude_interactive(run: &HarnessRun) -> bool {
    run.id == HarnessId::Claude
        && run.permission_tx.is_some()
        && super::permissions::effective_perm_mode(&run.permission_mode, run.read_only)
            != Some(PermMode::Auto)
}

fn claude_args_inner(
    prompt: &str,
    model: &str,
    mode: &str,
    read_only: bool,
    resume: Option<&str>,
    interactive: bool,
) -> Vec<String> {
    let mut args = vec!["claude".to_owned(), "--print".to_owned()];
    if interactive {
        args.push("--input-format".to_owned());
        args.push("stream-json".to_owned());
        args.push("--permission-prompt-tool".to_owned());
        args.push("stdio".to_owned());
    } else {
        args.push("-p".to_owned());
        args.push(prompt.to_owned());
    }
    args.push("--output-format".to_owned());
    args.push("stream-json".to_owned());
    args.push("--verbose".to_owned());
    args.push("--include-partial-messages".to_owned());
    push_model(&mut args, model);
    extend_permission_args(&mut args, HarnessId::Claude, mode, read_only);
    if let Some(id) = resume.filter(|id| !id.trim().is_empty()) {
        args.push("--resume".to_owned());
        args.push(id.to_owned());
    }
    args
}

/// Antigravity argv: verified `agy` 1.5.27 flags only. The prompt stays one
/// element immediately after `-p`; no Claude-only flag is ever passed.
/// `read_only` (the Orchestrator safety switch) overrides `mode`.
pub fn agy_args(
    prompt: &str,
    model: &str,
    mode: &str,
    read_only: bool,
    resume: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "agy".to_owned(),
        "-p".to_owned(),
        prompt.to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
    ];
    push_model(&mut args, model);
    extend_permission_args(&mut args, HarnessId::Agy, mode, read_only);
    if let Some(id) = resume.filter(|id| !id.trim().is_empty()) {
        args.push(AGY_RESUME_FLAG.to_owned());
        args.push(id.to_owned());
    }
    args
}

/// DeepSeek argv: `dsh --profile headless "<prompt>"` in the guest cwd (the
/// launcher's `-w`), with Section 5's policy mapping wrapped as
/// `--permission-mode <policy>`. The prompt is always the final positional
/// element, never shell text. `dsh` has no known resume flag, so a stored
/// CLI session id is deliberately not passed. `read_only` overrides `mode`.
pub fn dsh_args(
    prompt: &str,
    model: &str,
    mode: &str,
    read_only: bool,
    _resume: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "dsh".to_owned(),
        "--profile".to_owned(),
        "headless".to_owned(),
    ];
    extend_permission_args(&mut args, HarnessId::Deepseek, mode, read_only);
    push_model(&mut args, model);
    args.push(prompt.to_owned());
    args
}

/// Append the harness's permission flags for a stored mode string.
///
/// Blank or unknown modes keep the historical CLI-default behaviour (no
/// flag) — except under Read-only, which always forces the plan flag so the
/// safety switch can never be bypassed by a stale stored mode.
fn extend_permission_args(args: &mut Vec<String>, id: HarnessId, mode: &str, read_only: bool) {
    match PermMode::from_mode_str(mode) {
        Some(mode) => args.extend(permission_args(id, mode, read_only)),
        None if read_only => args.extend(permission_args(id, PermMode::Plan, read_only)),
        None => {}
    }
}

fn push_model(args: &mut Vec<String>, model: &str) {
    let model = model.trim();
    if !model.is_empty() && model != "default" {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }
}

/// Map Mesa's thinking level to Claude Code's `--effort` flag value.
pub fn claude_effort_value(level: ThinkingLevel) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Low => Some("low"),
        ThinkingLevel::Medium => Some("medium"),
        ThinkingLevel::High => Some("high"),
        ThinkingLevel::XHigh => Some("xhigh"),
    }
}

fn push_effort(args: &mut Vec<String>, effort: Option<&str>) {
    if let Some(level) = effort.map(str::trim).filter(|value| !value.is_empty()) {
        args.push("--effort".to_owned());
        args.push(level.to_owned());
    }
}

/// Run one turn to completion, retrying up to twice on transient network
/// drops when no text was emitted yet or a CLI session id was captured.
pub async fn run(mut run: HarnessRun) {
    const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];
    let mut attempt = 0;
    let (outcome, stderr) = loop {
        let (outcome, stderr) = run_once(&run).await;
        let can_resume = outcome.cli_session_id.is_some();
        let should_retry = attempt < RETRY_DELAYS.len()
            && (!outcome.emitted_text || can_resume)
            && is_transient_harness_failure(&outcome, &stderr);
        if !should_retry {
            break (outcome, stderr);
        }
        if let Some(ref session_id) = outcome.cli_session_id {
            run.resume = Some(session_id.clone());
        }
        if run
            .resume
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        {
            // The resumed session already has the request; never resend it.
            RESUME_PROMPT.clone_into(&mut run.prompt);
        }
        let delay = RETRY_DELAYS[attempt];
        attempt += 1;
        tokio::select! {
            biased;
            _ = run.token.cancelled() => {
                let mut cancelled = outcome;
                cancelled.cancelled = true;
                break (cancelled, stderr);
            }
            _ = tokio::time::sleep(delay) => {}
        }
    };
    finish(&run, outcome, &stderr);
}

async fn run_once(run: &HarnessRun) -> (Outcome, String) {
    #[cfg(test)]
    spawn_gate::pause_before_spawn(run).await;
    // A guest launch spawns the outer launcher, not the CLI, so a successful
    // spawn proves nothing about the CLI: it is proven by the one-shot line
    // the guest script prints just before `exec` (consumed by the pump). A
    // direct launch spawns the intended child itself.
    let start_mark = matches!(run.launcher, ShellLauncher::Proot { .. }).then(new_start_mark);
    let mut child = match spawn_child(run, start_mark.as_deref()) {
        Ok(child) => child,
        Err(err) => {
            return (
                Outcome::failed(format!("CLI start failed: {err}")),
                String::new(),
            );
        }
    };
    if start_mark.is_none() {
        // The spawned program is the CLI: the only point where the session
        // may treat this run as started (and a Pilot-capable run may reopen
        // the bridge).
        emit(run, GenEventKind::Started);
    }
    let pgid = child.id().unwrap_or(0) as libc::pid_t;
    let stdout = child.stdout.take().expect("piped stdout");
    let stdin = child.stdin.take().map(StdinWriter::spawn);
    let stderr_task = tokio::spawn(read_stderr(child.stderr.take().expect("piped stderr")));
    // stdout is drained by its own task so a pump blocked on an approval,
    // a stdin write or a slow consumer can never fill the pipe and wedge
    // the CLI (which would in turn never read stdin: a classic deadlock).
    let (lines, stdout_task) = spawn_stdout_reader(stdout);
    let outcome = pump(run, lines, stdin, &mut child, pgid, start_mark).await;
    stdout_task.abort();
    let stderr = timeout(Duration::from_secs(2), stderr_task)
        .await
        .ok()
        .and_then(|joined| joined.ok())
        .unwrap_or_default();
    (outcome, stderr)
}

/// Build and spawn the launcher process for one attempt.
fn spawn_child(run: &HarnessRun, start_mark: Option<&str>) -> Result<Child, String> {
    let mut cmd = command(run, start_mark)?;
    cmd.spawn().map_err(|err| err.to_string())
}

fn command(run: &HarnessRun, start_mark: Option<&str>) -> Result<Command, String> {
    // Explicit Auto (`bypassPermissions`) keeps `IS_SANDBOX=1` exported so
    // the sandbox guard doesn't refuse bypass mode; interactive modes
    // never set it (approvals flow over the stdio control channel).
    let auto_sandbox = run.id == HarnessId::Claude
        && super::permissions::effective_perm_mode(&run.permission_mode, run.read_only)
            == Some(PermMode::Auto);
    let args = match run.id {
        HarnessId::Agy => agy_args(
            &run.prompt,
            &run.model,
            &run.permission_mode,
            run.read_only,
            run.resume.as_deref(),
        ),
        HarnessId::Claude => {
            let mut args = claude_args_inner(
                &run.prompt,
                &run.model,
                &run.permission_mode,
                run.read_only,
                run.resume.as_deref(),
                claude_interactive(run),
            );
            push_effort(&mut args, run.effort.as_deref());
            args
        }
        HarnessId::Deepseek => dsh_args(
            &run.prompt,
            &run.model,
            &run.permission_mode,
            run.read_only,
            run.resume.as_deref(),
        ),
    };
    let plan = build_exec_plan(
        &run.launcher,
        &LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace: run.workspace.clone(),
            guest_cwd: run.guest_cwd.clone(),
            exec: Some(GuestExec {
                script: match start_mark {
                    Some(mark) => guest_start_script(exec_script(run.id), mark),
                    None => exec_script(run.id).to_owned(),
                },
                args,
            }),
            extra_env: {
                let mut env = run.extra_env.clone();
                if auto_sandbox {
                    env.push(("IS_SANDBOX".to_owned(), "1".to_owned()));
                }
                env
            },
        },
    )
    .map_err(|err| err.to_string())?;
    let mut cmd = plan.into_tokio_command(&[]);
    cmd.process_group(0);
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if claude_interactive(run) {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    Ok(cmd)
}

/// Writes NDJSON lines to the CLI's stdin from a dedicated task, so the pump
/// never awaits a pipe write. Dropping the writer closes stdin after every
/// queued line has been flushed.
struct StdinWriter {
    tx: UnboundedSender<Vec<u8>>,
}

impl StdinWriter {
    fn spawn(mut stdin: ChildStdin) -> Self {
        let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        Self { tx }
    }

    fn send_line(&self, frame: &serde_json::Value) {
        let mut line = frame.to_string();
        line.push('\n');
        let _ = self.tx.send(line.into_bytes());
    }
}

/// Read stdout lines on their own task; the channel closes at EOF.
fn spawn_stdout_reader(
    stdout: ChildStdout,
) -> (UnboundedReceiver<String>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = unbounded_channel();
    let handle = tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    (rx, handle)
}

#[derive(Default)]
struct Outcome {
    /// Claude sent `control_cancel_request`: the run must be torn down.
    cancel_requested: bool,
    done: bool,
    error: Option<String>,
    auth: Option<String>,
    cancelled: bool,
    input: Option<u32>,
    output: Option<u32>,
    /// Human-readable wait result, captured even when `reap` stole the status.
    exit: Option<String>,
    /// Last non-JSON stdout lines, bounded to [`TAIL_LIMIT`] bytes.
    stdout_tail: String,
    saw_thinking: bool,
    saw_tool_since_thinking: bool,
    emitted_text: bool,
    cli_session_id: Option<String>,
}

impl Outcome {
    fn failed(text: String) -> Self {
        Self {
            error: Some(text),
            ..Self::default()
        }
    }
}

async fn pump(
    run: &HarnessRun,
    mut lines: UnboundedReceiver<String>,
    mut stdin: Option<StdinWriter>,
    child: &mut Child,
    pgid: libc::pid_t,
    mut start_mark: Option<String>,
) -> Outcome {
    send_initial_prompt(run, stdin.as_ref());
    let mut parser: Box<dyn HarnessParser + Send> = match run.id {
        HarnessId::Agy => Box::new(AgyParser::default()),
        HarnessId::Claude => Box::new(ClaudeParser::default()),
        HarnessId::Deepseek => Box::new(DshParser::default()),
    };
    let mut outcome = Outcome::default();
    let mut background = BackgroundTracker::default();
    loop {
        let idle = background.idle_deadline();
        match pump_next(run, &mut lines, &mut stdin, child, pgid, idle).await {
            PumpAction::Cancelled => {
                outcome.cancelled = true;
                break;
            }
            PumpAction::Closed => break,
            PumpAction::Idle => {
                // Outstanding background work went silent for too long.
                background.stop_lingering();
                drop(stdin.take());
            }
            PumpAction::Line(line) => {
                if start_mark.as_deref() == Some(line.trim_end()) {
                    // The guest script reached its CLI: the proof of start
                    // for this run, spent once and never parsed as output.
                    start_mark = None;
                    emit(run, GenEventKind::Started);
                    continue;
                }
                background.observe(&line);
                match pump_line(run, &mut *parser, stdin.as_ref(), &mut outcome, &line).await {
                    LineTerminal::Error => {
                        // Terminal errors always close stdin immediately so Claude
                        // cannot hang waiting for input even with pending tasks.
                        background.stop_lingering();
                        drop(stdin.take());
                    }
                    LineTerminal::Done => {
                        // Claude keeps waiting for more input in stream-json mode;
                        // closing stdin lets it exit instead of hanging — but not
                        // while background work will resume the turn and still
                        // needs stdin for its approvals.
                        if background.on_result() {
                            drop(stdin.take());
                        }
                    }
                    LineTerminal::None => {}
                }
                if outcome.cancel_requested {
                    // Tear the process group down with the standard helper.
                    drop(stdin.take());
                    stop(pgid, child).await;
                    outcome.cancelled = true;
                    break;
                }
            }
        }
    }
    finish_pump(run, child, pgid, &mut outcome).await;
    outcome
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineTerminal {
    None,
    Done,
    Error,
}

fn next_terminal(current: LineTerminal, event: &HarnessEvent) -> LineTerminal {
    match event {
        HarnessEvent::Error(_) | HarnessEvent::AuthRequired(_) => LineTerminal::Error,
        HarnessEvent::Done if current != LineTerminal::Error => LineTerminal::Done,
        _ => current,
    }
}

enum PumpAction {
    Cancelled,
    Closed,
    /// No output before the background-linger deadline.
    Idle,
    Line(String),
}

/// Write the interactive prompt as the first NDJSON line on live stdin;
/// the pipe stays open for the whole turn (closing it cancels pending
/// prompts). Flushed now; control replies flush per decision.
fn send_initial_prompt(run: &HarnessRun, stdin: Option<&StdinWriter>) {
    if let Some(writer) = stdin {
        writer.send_line(&serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": run.prompt},
        }));
    }
}

/// Read the next stdout line, racing cost-cancellation and the optional
/// background-linger deadline; on cancel, close stdin cleanly before
/// killing the group (the session clears this turn's prompts via
/// `finalize_gen`).
async fn pump_next(
    run: &HarnessRun,
    lines: &mut UnboundedReceiver<String>,
    stdin: &mut Option<StdinWriter>,
    child: &mut Child,
    pgid: libc::pid_t,
    idle: Option<Instant>,
) -> PumpAction {
    let idle_wait = async {
        match idle {
            Some(deadline) => sleep_until(deadline).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        biased;
        _ = run.token.cancelled() => {
            drop(stdin.take());
            stop(pgid, child).await;
            PumpAction::Cancelled
        }
        line = lines.recv() => match line {
            Some(line) => PumpAction::Line(line),
            None => PumpAction::Closed,
        },
        _ = idle_wait => PumpAction::Idle,
    }
}

/// Fold one stdout line into `outcome`; interactive Claude approvals
/// ride the same stdout pipe and are consumed before parsing. Returns
/// the terminal state observed on this line (`Done`, `Error`, or `None`).
async fn pump_line(
    run: &HarnessRun,
    parser: &mut (dyn HarnessParser + Send),
    stdin: Option<&StdinWriter>,
    outcome: &mut Outcome,
    line: &str,
) -> LineTerminal {
    // Keep CLI diagnostics that were not NDJSON so a failed turn can show
    // the real reason instead of a generic "no result" message.
    if !line.trim_start().starts_with('{') {
        push_tail(&mut outcome.stdout_tail, line);
    }
    // Interactive Claude approvals ride the same stdout pipe.
    if pump_control_line(run, stdin, outcome, line).await {
        return LineTerminal::None;
    }
    let mut terminal = LineTerminal::None;
    for event in parser.on_line(line) {
        terminal = next_terminal(terminal, &event);
        apply_event(run, outcome, event);
    }
    terminal
}

/// Wait briefly for the child to exit unless cancelled; kill and reap the
/// process group if it does not exit within the grace window. ECHILD from
/// the Android reaper is fine — the result event decides success.
async fn finish_pump(
    run: &HarnessRun,
    child: &mut Child,
    pgid: libc::pid_t,
    outcome: &mut Outcome,
) {
    if outcome.cancelled {
        return;
    }
    let waited = match timeout(Duration::from_secs(3), child.wait()).await {
        Ok(status) => Some(status),
        Err(_) => {
            stop(pgid, child).await;
            None
        }
    };
    outcome.exit = Some(describe_exit(waited));
    mark_clean_exit_done(run.id, outcome);
}

/// `dsh --profile headless` streams plain text and may never emit a result
/// event, so a clean exit with no error is its completion signal. The other
/// harnesses keep requiring their authoritative NDJSON result.
fn mark_clean_exit_done(id: HarnessId, outcome: &mut Outcome) {
    if id == HarnessId::Deepseek
        && outcome.exit.as_deref() == Some("exit code 0")
        && outcome.error.is_none()
        && outcome.auth.is_none()
    {
        outcome.done = true;
    }
}

fn apply_event(run: &HarnessRun, outcome: &mut Outcome, event: HarnessEvent) {
    match event {
        HarnessEvent::Text(text) => {
            if !text.is_empty() {
                outcome.emitted_text = true;
            }
            emit(
                run,
                GenEventKind::Delta {
                    text,
                    thinking: String::new(),
                },
            );
        }
        HarnessEvent::Thinking(text) => {
            let thinking = if outcome.saw_thinking && outcome.saw_tool_since_thinking {
                format!("\n\n{text}")
            } else {
                text
            };
            outcome.saw_thinking = true;
            outcome.saw_tool_since_thinking = false;
            emit(
                run,
                GenEventKind::Delta {
                    text: String::new(),
                    thinking,
                },
            );
        }
        HarnessEvent::ToolCall(delta) => {
            outcome.saw_tool_since_thinking = true;
            emit(run, GenEventKind::ToolCall(delta));
        }
        HarnessEvent::Activity(text) => {
            emit(
                run,
                GenEventKind::Delta {
                    text: String::new(),
                    thinking: format!("{text}\n"),
                },
            );
        }
        HarnessEvent::SessionId(id) => {
            outcome.cli_session_id = Some(id.clone());
            emit(run, GenEventKind::CliSession(id));
        }
        HarnessEvent::Usage { input, output } => {
            outcome.input = input;
            outcome.output = output;
        }
        HarnessEvent::Done => outcome.done = true,
        HarnessEvent::Error(text) => outcome.error = Some(text),
        HarnessEvent::AuthRequired(text) => outcome.auth = Some(text),
    }
}

fn emit(run: &HarnessRun, kind: GenEventKind) {
    let _ = run.events.send(GenEvent {
        message_id: run.message_id.clone(),
        generation_id: run.generation_id,
        kind,
    });
}

/// Handle one stdout line as a Claude control line. Returns `true` when
/// the line was consumed (approval handled / error replied / cancel noted)
/// so the pump skips the ordinary parser for it.
async fn pump_control_line(
    run: &HarnessRun,
    stdin: Option<&StdinWriter>,
    outcome: &mut Outcome,
    line: &str,
) -> bool {
    if run.id != HarnessId::Claude {
        return false;
    }
    match parse_control_line(line) {
        ControlLine::CanUseTool(pending) => {
            handle_can_use_tool(run, stdin, *pending).await;
            true
        }
        ControlLine::Unsupported {
            request_id,
            subtype,
        } => {
            write_control(stdin, &error_frame(&request_id, &subtype));
            true
        }
        ControlLine::Cancel { .. } => {
            cancel_pending(outcome);
            true
        }
        ControlLine::NotControl => false,
    }
}

/// Write one control frame + newline to Claude's stdin and flush.
fn write_control(writer: Option<&StdinWriter>, frame: &serde_json::Value) {
    if let Some(writer) = writer {
        writer.send_line(frame);
    }
}

/// Block on the session decision for one `can_use_tool` request, then
/// write the exact reply frame. Plan/read-only `ExitPlanMode` is denied
/// here without ever prompting. Cancellation of the turn token resolves
/// as a deny so the pump loop can unwind through its Stop branch.
async fn handle_can_use_tool(run: &HarnessRun, writer: Option<&StdinWriter>, pending: PendingTool) {
    if run.plan_mode && pending.tool_name == "ExitPlanMode" {
        write_control(
            writer,
            &decision_frame(
                &pending,
                mesa_proto::PermissionDecision::Deny,
                Some("Plan mode: stay in plan mode"),
                &[],
            ),
        );
        return;
    }
    let Some(tx) = run.permission_tx.as_ref() else {
        write_control(
            writer,
            &decision_frame(
                &pending,
                mesa_proto::PermissionDecision::Deny,
                Some("Denied by user"),
                &[],
            ),
        );
        return;
    };
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    if tx
        .send(PermissionRequestMsg {
            pending: pending.clone(),
            message_id: run.message_id.clone(),
            generation_id: run.generation_id,
            chat_session_id: run.chat_session_id.clone(),
            source_label: run.source_label.clone(),
            stage_label: (!run.source_label.starts_with("Claude"))
                .then(|| run.source_label.clone()),
            reply: reply_tx,
        })
        .is_err()
    {
        write_control(
            writer,
            &decision_frame(
                &pending,
                mesa_proto::PermissionDecision::Deny,
                Some("Denied by user"),
                &[],
            ),
        );
        return;
    }
    let reply = tokio::select! {
        biased;
        _ = run.token.cancelled() => PermissionReply::default(),
        reply = reply_rx => reply.unwrap_or_default(),
    };
    write_control(
        writer,
        &decision_frame(
            &pending,
            reply.decision,
            reply.reason.as_deref(),
            &reply.answers,
        ),
    );
}

/// A `control_cancel_request` from Claude means the run is being aborted.
/// Flag it so the pump closes stdin and kills the process group through
/// [`stop`] (SIGINT → SIGTERM → SIGKILL on the group) instead of ignoring it.
fn cancel_pending(outcome: &mut Outcome) {
    outcome.cancel_requested = true;
}

async fn stop(pgid: libc::pid_t, child: &mut Child) {
    signal(pgid, libc::SIGINT);
    if timeout(Duration::from_secs(3), child.wait()).await.is_ok() {
        return;
    }
    signal(pgid, libc::SIGTERM);
    if timeout(Duration::from_secs(2), child.wait()).await.is_ok() {
        return;
    }
    signal(pgid, libc::SIGKILL);
    let _ = child.wait().await;
}

fn signal(pgid: libc::pid_t, sig: libc::c_int) {
    if pgid <= 0 {
        return;
    }
    // SAFETY: `process_group(0)` gave this child its own group, so killpg only
    // signals the harness and its descendants, never the daemon or its parent.
    unsafe {
        libc::killpg(pgid, sig);
    }
}

async fn read_stderr(mut reader: ChildStderr) -> String {
    let mut buf = Vec::new();
    let mut tail = [0_u8; 2048];
    loop {
        match reader.read(&mut tail).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&tail[..n]);
                if buf.len() > TAIL_LIMIT {
                    let excess = buf.len() - TAIL_LIMIT;
                    buf.drain(..excess);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Human-readable outcome of `wait()`, including the reaper-stole-status case.
fn describe_exit(waited: Option<std::io::Result<ExitStatus>>) -> String {
    match waited {
        Some(Ok(status)) => {
            if let Some(code) = status.code() {
                format!("exit code {code}")
            } else if let Some(signal) = status.signal() {
                format!("signal {signal}")
            } else {
                "exit status already reaped".to_owned()
            }
        }
        Some(Err(_)) => "exit status already reaped".to_owned(),
        None => "still running after stdout closed".to_owned(),
    }
}

/// Last `limit` bytes, advancing past a split UTF-8 sequence if necessary.
fn last_bytes(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut cut = text.len() - limit;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    &text[cut..]
}

fn push_tail(tail: &mut String, line: &str) {
    tail.push_str(line);
    tail.push('\n');
    let keep = last_bytes(tail, TAIL_LIMIT).len();
    tail.drain(..tail.len() - keep);
}

/// A missing `result` event is never reported bare: attach the exit status and
/// the last 2 KB of sanitised stderr/stdout so the real CLI error is visible.
fn failure_text(id: HarnessId, outcome: &Outcome, stderr: &str) -> String {
    let mut text = format!(
        "{} exited ({}) without a result event.",
        id.as_str(),
        outcome.exit.as_deref().unwrap_or("status unknown")
    );
    for (label, source) in [("stderr", stderr), ("stdout", outcome.stdout_tail.as_str())] {
        let cleaned = strip_ansi(source);
        let tail = last_bytes(cleaned.trim(), TAIL_LIMIT);
        if !tail.is_empty() {
            text.push('\n');
            text.push_str(label);
            text.push_str(":\n");
            text.push_str(tail);
        }
    }
    text
}

fn short(text: &str) -> String {
    strip_ansi(text).trim().chars().take(ERROR_LIMIT).collect()
}

/// Decide the terminal state without emitting anything; a SUCCESS result wins
/// over a non-zero teardown exit because the NDJSON event is authoritative.
fn classify(id: HarnessId, outcome: &Outcome, stderr: &str) -> (MessageStatus, Option<String>) {
    if outcome.cancelled {
        return (MessageStatus::Cancelled, None);
    }
    if outcome.auth.is_some() || (!outcome.done && is_auth_error(stderr)) {
        return (
            MessageStatus::Error,
            Some(format!(
                "{}{} CLI sign-in expired; use Re-authenticate.",
                AUTH_REQUIRED_PREFIX,
                id.as_str()
            )),
        );
    }
    if let Some(err) = &outcome.error {
        return (MessageStatus::Error, Some(short(err)));
    }
    if !outcome.done {
        return (
            MessageStatus::Error,
            Some(failure_text(id, outcome, stderr)),
        );
    }
    (MessageStatus::Complete, None)
}

/// Whether a failed CLI run looks like a transient network drop that
/// warrants a short automatic retry.
fn is_transient_harness_failure(outcome: &Outcome, stderr: &str) -> bool {
    if outcome.done || outcome.cancelled || outcome.auth.is_some() {
        return false;
    }
    let mut combined = String::new();
    if let Some(err) = &outcome.error {
        combined.push_str(err);
        combined.push('\n');
    }
    combined.push_str(stderr);
    combined.push('\n');
    combined.push_str(&outcome.stdout_tail);
    let lower = combined.to_ascii_lowercase();
    [
        "econnreset",
        "econnaborted",
        "etimedout",
        "enetunreach",
        "eai_again",
        "fetch failed",
        "socket hang up",
        "connection reset",
        "network error",
        "timed out",
        "broken pipe",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || contains_word(&lower, "terminated")
}

/// Whether `word` occurs in `text` delimited by non-alphanumerics on both
/// sides, so `terminated` never matches `unterminated string`.
fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + word.len()..].chars().next();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
            && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// Test-only pause right before the child is spawned, keyed by the
/// launcher's program path (unique per test), so a test can observe the
/// bridge while a launch is pending and then let the real spawn proceed.
#[cfg(test)]
pub(crate) mod spawn_gate {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, PoisonError};

    use tokio::sync::{watch, Notify};

    use super::HarnessRun;
    use crate::shell::ShellLauncher;

    type Gates = HashMap<PathBuf, Arc<SpawnGate>>;

    static GATES: Mutex<Option<Gates>> = Mutex::new(None);

    pub(crate) struct SpawnGate {
        reached: Notify,
        released: watch::Sender<bool>,
    }

    impl SpawnGate {
        /// Pause every run launched through `ShellLauncher::Direct { program }`.
        pub(crate) fn install(program: &Path) -> Arc<Self> {
            let (released, _) = watch::channel(false);
            let gate = Arc::new(Self {
                reached: Notify::new(),
                released,
            });
            GATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(HashMap::new)
                .insert(program.to_path_buf(), Arc::clone(&gate));
            gate
        }

        /// Resolves once a run is paused right before its spawn.
        pub(crate) async fn reached(&self) {
            self.reached.notified().await;
        }

        /// Let the paused run (and any later one) spawn for real.
        pub(crate) fn release(&self) {
            self.released.send_replace(true);
        }
    }

    pub(super) async fn pause_before_spawn(run: &HarnessRun) {
        let ShellLauncher::Direct { program, .. } = &run.launcher else {
            return;
        };
        let gate = GATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|gates| gates.get(program).cloned());
        let Some(gate) = gate else {
            return;
        };
        let mut released = gate.released.subscribe();
        gate.reached.notify_one();
        while !*released.borrow_and_update() {
            if released.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Test-only two-layer guest launcher: a fake `proot` (the outer launcher,
/// which spawns fine) that waits for the test, then runs the guest script with
/// the host shell. The guest CLI resolves through a fixture `bin` directory,
/// so a test decides whether the inner program exists. Both signals are plain
/// files, awaited with bounded waits.
#[cfg(test)]
pub(crate) mod fake_guest {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use crate::shell::ShellLauncher;

    pub(crate) struct FakeGuest {
        pub(crate) launcher: ShellLauncher,
        entered: PathBuf,
        go: PathBuf,
    }

    fn write_executable(path: &Path, body: &str) {
        fs::write(path, body).expect("write fixture script");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod fixture");
    }

    impl FakeGuest {
        /// `guest_cli`: whether an `agy` program exists inside the guest.
        pub(crate) fn new(dir: &Path, guest_cli: bool) -> Self {
            let bin = dir.join("guest-bin");
            let rootfs = dir.join("guest-rootfs");
            fs::create_dir_all(&bin).expect("guest bin");
            fs::create_dir_all(&rootfs).expect("guest rootfs");
            if guest_cli {
                write_executable(&bin.join("agy"), "#!/bin/sh\nexec sleep 30\n");
            }
            let entered = dir.join("outer-entered");
            let go = dir.join("guest-go");
            let proot = dir.join("fake-proot");
            let script = format!(
                "#!/bin/sh\n\
                 : > '{entered}'\n\
                 n=0\n\
                 while [ ! -e '{go}' ] && [ \"$n\" -lt 1500 ]; do\n\
                 sleep 0.02\n\
                 n=$((n + 1))\n\
                 done\n\
                 while [ \"$#\" -gt 0 ]; do\n\
                 case \"$1\" in /bin/sh|/bin/bash) break ;; esac\n\
                 shift\n\
                 done\n\
                 shift\n\
                 PATH='{bin}':/usr/bin:/bin\n\
                 export PATH\n\
                 exec /bin/sh \"$@\"\n",
                entered = entered.display(),
                go = go.display(),
                bin = bin.display(),
            );
            write_executable(&proot, &script);
            Self {
                launcher: ShellLauncher::Proot {
                    proot,
                    loader: dir.join("fake-loader"),
                    rootfs,
                    tmp_dir: dir.join("fake-tmp"),
                },
                entered,
                go,
            }
        }

        /// Resolves once the outer launcher is running: its spawn succeeded
        /// and the guest program has not started yet.
        pub(crate) async fn outer_spawned(&self) {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !self.entered.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the outer launcher started in time");
        }

        /// Let the guest run its script (and its program, when it exists).
        pub(crate) fn run_guest(&self) {
            fs::write(&self.go, b"go").expect("release the guest");
        }
    }
}

fn finish(run: &HarnessRun, outcome: Outcome, stderr: &str) {
    let (status, error_text) = classify(run.id, &outcome, stderr);
    if status == MessageStatus::Complete && (outcome.input.is_some() || outcome.output.is_some()) {
        emit(
            run,
            GenEventKind::Usage {
                input_tokens: outcome.input,
                output_tokens: outcome.output,
                cached_input_tokens: 0,
                thinking_tokens: 0,
            },
        );
    }
    emit(run, GenEventKind::Finished { status, error_text });
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use mesa_proto::{HarnessId, MessageStatus, ThinkingLevel, AUTH_REQUIRED_PREFIX};

    use super::{
        agy_args, cancel_pending, classify, claude_args, claude_effort_value, describe_exit,
        dsh_args, exec_script, failure_text, guest_start_script, is_transient_harness_failure,
        mark_clean_exit_done, new_start_mark, next_terminal, push_effort, LineTerminal, Outcome,
        TAIL_LIMIT,
    };
    use crate::harness::HarnessEvent;

    #[test]
    fn claude_args_add_model_and_resume_only_when_set() {
        // Interactive (plan): prompt rides stdin, never argv.
        let args = claude_args("hi", "default", "plan", false, None);
        assert_eq!(args[0], "claude");
        assert!(args.iter().any(|arg| arg == "--input-format"));
        assert!(args.iter().any(|arg| arg == "--permission-prompt-tool"));
        assert!(!args.iter().any(|arg| arg == "hi"));
        assert!(!args.iter().any(|arg| arg == "--model"));
        assert!(!args.iter().any(|arg| arg == "--resume"));
        let args = claude_args("hi", "opus", "acceptEdits", false, Some("s-9"));
        assert!(args.iter().any(|arg| arg == "--model"));
        assert!(args.iter().any(|arg| arg == "opus"));
        assert!(args.iter().any(|arg| arg == "--resume"));
        assert!(args.iter().any(|arg| arg == "s-9"));
        // Explicit Auto (bypassPermissions) keeps the legacy `-p` launch.
        let args = claude_args("hi", "default", "bypassPermissions", false, None);
        assert!(args.iter().any(|arg| arg == "-p"));
        assert!(args.iter().any(|arg| arg == "hi"));
        assert!(!args.iter().any(|arg| arg == "--input-format"));
    }

    #[test]
    fn agy_args_match_verified_cli() {
        let args = agy_args("Hi", "default", "plan", false, None);
        assert_eq!(
            args,
            [
                "agy",
                "-p",
                "Hi",
                "--output-format",
                "stream-json",
                "--mode=plan",
            ]
        );
        for model in ["", "default"] {
            let args = agy_args("Hi", model, "plan", false, None);
            assert!(!args.iter().any(|arg| arg == "--model"), "{model:?}");
        }
        let args = agy_args("Hi", "default", "accept-edits", false, None);
        assert!(args.iter().any(|arg| arg == "--mode=accept-edits"));
        let args = agy_args("Hi", "default", "auto", false, None);
        assert!(args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions"));
        assert!(!args.iter().any(|arg| arg == "--mode=auto"));
        let args = agy_args("Hi", "default", "", false, None);
        assert!(!args.iter().any(|arg| arg.starts_with("--mode=")));
        assert!(!args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions"));
        let args = agy_args("Hi", "gemini-3-pro", "plan", false, None);
        let position = args.iter().position(|arg| arg == "--model").unwrap();
        assert_eq!(args[position + 1], "gemini-3-pro");
        let args = agy_args("Hi", "default", "plan", false, Some("aac7-570"));
        let position = args.iter().position(|arg| arg == "--conversation").unwrap();
        assert_eq!(args[position + 1], "aac7-570");
        for mode in ["plan", "accept-edits", "auto", ""] {
            let args = agy_args("Hi", "default", mode, false, None);
            for forbidden in [
                "--verbose",
                "--permission-mode",
                "--include-partial-messages",
                "--approval-mode",
            ] {
                assert!(
                    !args.iter().any(|arg| arg == forbidden),
                    "{mode:?} must not pass {forbidden}"
                );
            }
        }
    }

    #[test]
    fn read_only_overrides_mode_in_both_argv_builders() {
        for mode in ["plan", "accept-edits", "auto", ""] {
            let args = agy_args("Hi", "default", mode, true, None);
            assert!(args.iter().any(|arg| arg == "--mode=plan"), "agy {mode:?}");
            assert!(
                !args
                    .iter()
                    .any(|arg| arg == "--dangerously-skip-permissions"),
                "agy {mode:?} must not skip permissions under read-only"
            );
            assert!(
                !args.iter().any(|arg| arg == "--mode=accept-edits"),
                "agy {mode:?}"
            );
        }
        for mode in ["plan", "acceptEdits", "bypassPermissions", ""] {
            let args = claude_args("hi", "default", mode, true, None);
            let position = args
                .iter()
                .position(|arg| arg == "--permission-mode")
                .unwrap();
            assert_eq!(args[position + 1], "plan", "claude {mode:?}");
        }
        // Without read-only, a blank Claude mode still passes no flag.
        let args = claude_args("hi", "default", "", false, None);
        assert!(!args.iter().any(|arg| arg == "--permission-mode"));
    }

    #[test]
    fn dsh_args_are_headless_with_the_section5_policy_mapping() {
        let args = dsh_args("hi", "default", "plan", false, None);
        assert_eq!(
            args,
            [
                "dsh",
                "--profile",
                "headless",
                "--permission-mode",
                "read-only",
                "hi",
            ]
        );
        let args = dsh_args(
            "hi",
            "deepseek-v4-pro",
            "accept-edits",
            false,
            Some("ignored"),
        );
        assert_eq!(args[0], "dsh");
        assert_eq!(&args[1..3], ["--profile", "headless"]);
        assert!(args.iter().any(|arg| arg == "workspace-write"));
        let position = args.iter().position(|arg| arg == "--model").unwrap();
        assert_eq!(args[position + 1], "deepseek-v4-pro");
        assert_eq!(args.last().map(String::as_str), Some("hi"));
        assert!(
            !args.iter().any(|arg| arg == "ignored"),
            "no resume flag is known"
        );
        let args = dsh_args("hi", "default", "auto", false, None);
        assert!(args.iter().any(|arg| arg == "danger-full-access"));
        let args = dsh_args("hi", "default", "", false, None);
        assert!(!args.iter().any(|arg| arg == "--permission-mode"));
    }

    #[test]
    fn read_only_forces_the_dsh_read_only_policy() {
        for mode in ["plan", "accept-edits", "auto", ""] {
            let args = dsh_args("hi", "default", mode, true, None);
            let position = args
                .iter()
                .position(|arg| arg == "--permission-mode")
                .unwrap();
            assert_eq!(args[position + 1], "read-only", "dsh {mode:?}");
            assert!(
                !args.iter().any(|arg| arg == "danger-full-access"),
                "dsh {mode:?}"
            );
        }
        assert!(exec_script(HarnessId::Deepseek).contains("DSH_HOME=/root/.dsh"));
        assert!(exec_script(HarnessId::Deepseek).contains("DSH_TELEMETRY_DISABLED=1"));
        assert!(!exec_script(HarnessId::Deepseek).contains("DEEPSEEK_API_KEY"));
    }

    #[test]
    fn dsh_clean_exit_counts_as_done_but_other_harnesses_do_not() {
        let mut outcome = Outcome {
            exit: Some("exit code 0".to_owned()),
            ..Outcome::default()
        };
        mark_clean_exit_done(HarnessId::Deepseek, &mut outcome);
        assert!(outcome.done);
        assert_eq!(
            classify(HarnessId::Deepseek, &outcome, ""),
            (MessageStatus::Complete, None)
        );
        let mut outcome = Outcome {
            exit: Some("exit code 0".to_owned()),
            ..Outcome::default()
        };
        mark_clean_exit_done(HarnessId::Agy, &mut outcome);
        assert!(!outcome.done);
        let mut failed = Outcome {
            exit: Some("exit code 1".to_owned()),
            ..Outcome::default()
        };
        mark_clean_exit_done(HarnessId::Deepseek, &mut failed);
        assert!(!failed.done);
    }

    #[test]
    fn prompts_are_never_shell_parsed() {
        let prompt = "say \"hi\" $(id)\nnext";
        let args = agy_args(prompt, "hy4", "auto", false, None);
        let position = args.iter().position(|arg| arg == "-p").unwrap();
        assert_eq!(args[position + 1], prompt);
        assert!(args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions"));
    }

    #[test]
    fn missing_result_surfaces_exit_code_and_stderr() {
        let outcome = Outcome {
            exit: Some("exit code 1".to_owned()),
            stdout_tail: "Error: unknown flag: --approval-mode\n".to_owned(),
            ..Outcome::default()
        };
        let (status, text) = classify(HarnessId::Agy, &outcome, "fatal: boom");
        assert_eq!(status, MessageStatus::Error);
        let text = text.unwrap();
        assert!(text.contains("exit code 1"), "{text}");
        assert!(text.contains("fatal: boom"), "{text}");
        assert!(text.contains("unknown flag"), "{text}");
        assert!(!text.contains("CLI exited without a result"), "{text}");
    }

    #[test]
    fn success_result_wins_over_nonzero_exit() {
        let outcome = Outcome {
            done: true,
            exit: Some("exit code 1".to_owned()),
            ..Outcome::default()
        };
        assert_eq!(
            classify(HarnessId::Agy, &outcome, ""),
            (MessageStatus::Complete, None)
        );
    }

    #[test]
    fn failure_tail_is_bounded() {
        let stderr = "x".repeat(10_000);
        let text = failure_text(HarnessId::Agy, &Outcome::default(), &stderr);
        assert!(text.len() < 2 * TAIL_LIMIT + 200, "{}", text.len());
    }

    #[test]
    fn stderr_auth_maps_to_reauth() {
        let (status, text) = classify(HarnessId::Agy, &Outcome::default(), "Not logged in");
        assert_eq!(status, MessageStatus::Error);
        assert!(text.unwrap().starts_with(AUTH_REQUIRED_PREFIX));
    }

    #[test]
    fn describe_exit_reports_code_signal_and_timeout() {
        assert_eq!(
            describe_exit(Some(Ok(ExitStatus::from_raw(256)))),
            "exit code 1"
        );
        assert_eq!(describe_exit(Some(Ok(ExitStatus::from_raw(9)))), "signal 9");
        assert_eq!(
            describe_exit(Some(Err(std::io::Error::other("ECHILD")))),
            "exit status already reaped"
        );
        assert_eq!(describe_exit(None), "still running after stdout closed");
    }

    #[test]
    fn agy_exec_script_disables_auto_update_and_dbus_keyring_probes() {
        let script = exec_script(HarnessId::Agy);
        assert!(script.contains("AGY_CLI_DISABLE_AUTO_UPDATE=1"));
        assert!(script.contains("AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1"));
        assert!(script.contains("unset ANTHROPIC_API_KEY"));
    }

    #[test]
    fn claude_effort_maps_thinking_levels_and_appends_flag() {
        assert_eq!(claude_effort_value(ThinkingLevel::Off), None);
        assert_eq!(claude_effort_value(ThinkingLevel::Low), Some("low"));
        assert_eq!(claude_effort_value(ThinkingLevel::Medium), Some("medium"));
        assert_eq!(claude_effort_value(ThinkingLevel::High), Some("high"));
        assert_eq!(claude_effort_value(ThinkingLevel::XHigh), Some("xhigh"));
        let mut args = vec!["claude".to_owned()];
        push_effort(&mut args, claude_effort_value(ThinkingLevel::Off));
        assert_eq!(args, ["claude"]);
        push_effort(&mut args, claude_effort_value(ThinkingLevel::High));
        assert_eq!(args, ["claude", "--effort", "high"]);
    }

    #[test]
    fn transient_harness_failure_matches_network_markers_only() {
        let mut outcome = Outcome {
            error: Some("TypeError: fetch failed".to_owned()),
            ..Outcome::default()
        };
        assert!(is_transient_harness_failure(&outcome, ""));

        outcome.error = None;
        assert!(is_transient_harness_failure(
            &outcome,
            "Error: read ECONNRESET"
        ));
        outcome.stdout_tail = "socket hang up\n".to_owned();
        assert!(is_transient_harness_failure(&outcome, ""));

        outcome.stdout_tail.clear();
        assert!(!is_transient_harness_failure(&outcome, "syntax error"));

        // Completed, cancelled, or auth-required runs never retry.
        outcome.error = Some("ETIMEDOUT".to_owned());
        outcome.done = true;
        assert!(!is_transient_harness_failure(&outcome, ""));
        outcome.done = false;
        outcome.cancelled = true;
        assert!(!is_transient_harness_failure(&outcome, ""));
        outcome.cancelled = false;
        outcome.auth = Some("login".to_owned());
        assert!(!is_transient_harness_failure(&outcome, ""));
    }

    #[test]
    fn terminated_marker_needs_a_word_boundary() {
        let mut outcome = Outcome::default();
        assert!(is_transient_harness_failure(
            &outcome,
            "connection terminated"
        ));
        assert!(is_transient_harness_failure(
            &outcome,
            "Process Terminated."
        ));
        assert!(!is_transient_harness_failure(
            &outcome,
            "SyntaxError: unterminated string"
        ));
        outcome.error = Some("unterminated JSON at line 3".to_owned());
        assert!(!is_transient_harness_failure(&outcome, ""));
    }

    #[test]
    fn control_cancel_request_flags_the_run_for_teardown() {
        let mut outcome = Outcome::default();
        cancel_pending(&mut outcome);
        assert!(outcome.cancel_requested);
    }

    #[test]
    fn terminal_error_closes_stdin_even_after_done_or_text() {
        let mut state = LineTerminal::None;
        state = next_terminal(state, &HarnessEvent::Text("hi".to_owned()));
        assert_eq!(state, LineTerminal::None);
        state = next_terminal(state, &HarnessEvent::Done);
        assert_eq!(state, LineTerminal::Done);
        state = next_terminal(state, &HarnessEvent::Error("boom".to_owned()));
        assert_eq!(state, LineTerminal::Error);
        // Subsequent Done does not downgrade Error.
        state = next_terminal(state, &HarnessEvent::Done);
        assert_eq!(state, LineTerminal::Error);
        assert_eq!(
            next_terminal(
                LineTerminal::None,
                &HarnessEvent::AuthRequired("401".to_owned())
            ),
            LineTerminal::Error
        );
    }

    #[test]
    fn guest_start_script_proves_the_cli_resolved_before_its_exec() {
        let mark = new_start_mark();
        for id in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            let script = guest_start_script(exec_script(id), &mark);
            let resolve = script.find("command -v \"$1\"").expect("resolution check");
            let print = script.find(&mark).expect("start mark");
            let exec = script.rfind("exec \"$@\"").expect("exec");
            assert!(resolve < print && print < exec, "{script}");
            assert!(script.contains("exit 127"), "{script}");
            assert!(script.ends_with(exec_script(id)), "{script}");
        }
    }

    #[test]
    fn start_marks_are_unique_and_shell_inert() {
        let first = new_start_mark();
        let second = new_start_mark();
        assert_ne!(first, second);
        assert!(first.starts_with("__MESA_CLI_START_"));
        assert!(first
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_'));
    }
}
