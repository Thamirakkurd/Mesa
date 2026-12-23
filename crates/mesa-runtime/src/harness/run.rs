//! Headless `stream-json` execution of the hosted CLI binaries in PRoot.
//!
//! The NDJSON `result` event is authoritative: on Android the daemon's
//! `waitpid(-1)` reaper can collect a child's status first, so exit codes are
//! deliberately not used to decide success.

use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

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
    is_auth_error, is_init_line, AgyParser, ClaudeParser, DshParser, HarnessEvent, HarnessParser,
    Usage,
};
use crate::generation::{GenEvent, GenEventKind};
use crate::pilot::{LaunchProof, PilotService};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

const TAIL_LIMIT: usize = 2048;

/// `agy` reports the prompt itself as its first step. Without that, it did not get it.
const AGY_BEGINS_WITHIN: Duration = Duration::from_secs(25);

/// Prompt sent when a transient failure is retried through `--resume`: the
/// resumed CLI session already holds the original request.
const RESUME_PROMPT: &str = "Continue from where you left off and finish the previous request.";
const ERROR_LIMIT: usize = 600;

/// Mesa has a button for updates. Claude would otherwise look for one, and download it, in
/// the background of every turn.
const EXEC_SCRIPT: &str = "export DISABLE_AUTOUPDATER=1; unset ANTHROPIC_API_KEY; exec \"$@\"";

/// `agy` runs without spawning background auto-updaters inside PRoot and reads
/// its file-backed OAuth token directly instead of probing an absent D-Bus bus.
const AGY_EXEC_SCRIPT: &str = "export AGY_CLI_DISABLE_AUTO_UPDATE=1 \
     AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1; unset ANTHROPIC_API_KEY; exec \"$@\"";

/// `dsh` runs with its home/telemetry pinned; the API key itself comes from
/// the mode-0600 `.credentials.yaml` written from the vault, never argv/env.
const DSH_EXEC_SCRIPT: &str = "export DSH_HOME=/root/.dsh DSH_TELEMETRY_DISABLED=1; \
     unset ANTHROPIC_API_KEY; \"$@\"; rc=$?; printf '\\n@@MESA_EXIT %d\\n' \"$rc\"; exit \"$rc\"";

pub(super) fn exec_script(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => AGY_EXEC_SCRIPT,
        HarnessId::Claude => EXEC_SCRIPT,
        HarnessId::Deepseek => DSH_EXEC_SCRIPT,
    }
}

/// Environment variable carrying one spawn attempt's launch token into the
/// guest CLI. The MCP shim (`/usr/local/bin/mesa-pilot`) the running CLI
/// starts inherits it and presents it to the bridge as its acknowledgement.
pub const LAUNCH_TOKEN_ENV: &str = "MESA_PILOT_LAUNCH";

/// Guest script for one launch: a readable error when the CLI cannot be
/// resolved, then (for an attempt that may prove itself through the bridge)
/// the launch token, then `base`, which ends in `exec "$@"`.
///
/// Resolving the program proves nothing about starting it, and neither does
/// anything printed before the `exec`: the script only *prepares* evidence.
/// The token is exported immediately before `exec`, so it exists only in the
/// environment of a program that really replaced the script, and only a
/// child of that program can present it. When the `exec` fails (a bad
/// interpreter line, a missing loader) nothing ever holds the token.
fn guest_start_script(base: &str, token: Option<&str>) -> String {
    let export = token.map_or_else(String::new, |token| {
        format!("{LAUNCH_TOKEN_ENV}='{token}'; export {LAUNCH_TOKEN_ENV}; ")
    });
    format!(
        "command -v \"$1\" >/dev/null 2>&1 \
         || {{ printf 'mesa: %s: command not found\\n' \"$1\" >&2; exit 127; }}; \
         {export}{base}"
    )
}

/// How one spawn attempt reaches its CLI.
#[derive(Clone, Copy)]
enum LaunchKind<'a> {
    /// The spawned program is the CLI itself.
    Direct,
    /// The spawned program is an outer launcher (PRoot) that later runs the
    /// CLI. `token` is this attempt's launch token, when the pilot service
    /// issued one.
    Guest { token: Option<&'a str> },
}

/// Start evidence for one spawn attempt.
///
/// A direct launch spawns the intended child itself, so `spawn` succeeding is
/// its start. A guest (PRoot) launch spawns only the outer launcher: the CLI
/// is proven started only by what the running CLI itself produces, either its
/// own structured initialization record on stdout (Claude, agy) or the token
/// acknowledgement of the MCP child it started (every CLI, including plain
/// text ones). Lookup, a pre-`exec` marker, elapsed time, arbitrary output or
/// the absence of errors prove nothing. Nothing is granted provisionally:
/// without evidence nothing is reported, and the bridge stays as it was.
///
/// The gate belongs to one attempt. Dropping it (the attempt ended, failed or
/// is being retried) invalidates its token, so late evidence can never
/// authorize a later attempt.
struct StartGate {
    pilot: Option<Arc<PilotService>>,
    message_id: String,
    generation_id: u64,
    /// A guest launch that has not produced evidence yet.
    awaiting: bool,
    proof: Option<LaunchProof>,
}

impl StartGate {
    /// A direct launch: nothing to wait for.
    fn direct(run: &HarnessRun) -> Self {
        Self {
            pilot: run.pilot.clone(),
            message_id: run.message_id.clone(),
            generation_id: run.generation_id,
            awaiting: false,
            proof: None,
        }
    }

    /// A guest launch. The token exists only for a run the pilot service
    /// accepted for this attempt (explicit, pending, unstopped, uncancelled).
    fn guest(run: &HarnessRun) -> Self {
        let proof = run
            .pilot
            .as_ref()
            .and_then(|pilot| pilot.begin_launch_attempt(&run.message_id, run.generation_id));
        let mut gate = Self::direct(run);
        gate.awaiting = true;
        gate.proof = proof;
        gate
    }

    fn token(&self) -> Option<&str> {
        self.proof.as_ref().map(LaunchProof::nonce)
    }

    /// Whether the start is still unproven.
    fn awaiting(&self) -> bool {
        self.awaiting
    }

    /// Spend the one start of this attempt; `true` only the first time.
    fn take_start(&mut self) -> bool {
        std::mem::take(&mut self.awaiting)
    }

    /// Resolves once this attempt's own token was presented (`true`) or the
    /// attempt was invalidated first (`false`); pends forever when there is
    /// nothing left to wait for.
    async fn acknowledged(&mut self) -> bool {
        if !self.awaiting {
            return std::future::pending().await;
        }
        let Some(proof) = self.proof.as_mut() else {
            return std::future::pending().await;
        };
        let acked = proof.acknowledged().await;
        self.proof = None;
        acked
    }
}

impl Drop for StartGate {
    fn drop(&mut self) {
        if let (Some(pilot), Some(proof)) = (self.pilot.as_ref(), self.proof.as_ref()) {
            pilot.end_launch_attempt(&self.message_id, self.generation_id, proof.nonce());
        }
    }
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
    /// The prompt with what was said in this chat so far, for the case that the CLI has lost
    /// the session in `resume`.
    pub fresh_prompt: Option<String>,
    /// What the user says after this prompt. With it, a CLI that can stays open after its
    /// answer, for as long as the other end exists and [`STAYS_OPEN`].
    pub steer: Option<UnboundedReceiver<Steer>>,
    /// Extra guest environment (GitHub credentials) for the CLI process.
    pub extra_env: Vec<(String, String)>,
    /// Where a Claude run sends the approvals and questions it waits for. With
    /// `PermMode::Auto` only questions are left. `None`: nobody can answer.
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
    /// The pilot service the run was registered with, when it is Pilot-capable.
    /// A guest launch asks it for a per-attempt launch token (see
    /// [`StartGate`]); `None` runs never carry one.
    pub pilot: Option<Arc<PilotService>>,
}

/// How long a CLI stays open for the next message of its chat. Starting it again takes a
/// moment, and it is some hundred megabytes of memory.
const STAYS_OPEN: Duration = Duration::from_secs(5 * 60);

/// One thing the user says to a run after its prompt.
#[derive(Debug)]
pub enum Steer {
    /// More words while it works. It reads them after the tool calls that are running.
    Say {
        id: String,
        text: String,
        /// Pictures and videos for a service. A CLI finds the paths of its files in `text`.
        files: Vec<crate::attachments::StagedAttachment>,
    },
    /// Take them back, if Claude has not read them yet.
    Unsay { id: String },
    /// The next message, after the answer.
    Turn(Box<NextTurn>),
}

/// The next message of a chat, for the CLI that has answered the one before it.
#[derive(Debug)]
pub struct NextTurn {
    pub message_id: String,
    pub generation_id: u64,
    pub token: CancellationToken,
    pub prompt: String,
    /// See [`HarnessRun::fresh_prompt`].
    pub fresh_prompt: Option<String>,
}

impl HarnessRun {
    fn begin(&mut self, next: NextTurn, session: Option<String>) {
        self.message_id = next.message_id;
        self.generation_id = next.generation_id;
        self.token = next.token;
        self.prompt = next.prompt;
        self.fresh_prompt = next.fresh_prompt;
        self.resume = session;
    }
}

/// The other end of [`HarnessRun::steer`], with what the CLI has not read yet.
#[derive(Default)]
struct Steering {
    from_user: Option<UnboundedReceiver<Steer>>,
    unread: Vec<(String, String)>,
    /// A message that came when the CLI was already on its way out.
    missed: Option<Box<NextTurn>>,
}

impl Steering {
    /// Whether this CLI gets its prompts on stdin, one after the other.
    fn over_stdin(&self, id: HarnessId) -> bool {
        match id {
            HarnessId::Claude => true,
            HarnessId::Agy => self.from_user.is_some(),
            HarnessId::Deepseek => false,
        }
    }

    /// `None` once nobody can say anything any more.
    async fn next(&mut self) -> Option<Steer> {
        match self.from_user.as_mut() {
            Some(from_user) => {
                let next = from_user.recv().await;
                if next.is_none() {
                    self.from_user = None;
                }
                next
            }
            None => std::future::pending().await,
        }
    }

    /// The message that this CLI cannot take any more. Later ones go to a new one.
    fn missed(&mut self) -> Option<Box<NextTurn>> {
        for last in [false, true] {
            if let Some(from_user) = self.from_user.as_mut().filter(|_| self.missed.is_none()) {
                if last {
                    from_user.close();
                }
                while let Ok(steer) = from_user.try_recv() {
                    if let Steer::Turn(next) = steer {
                        self.missed = Some(next);
                    }
                }
            }
        }
        self.missed.take()
    }

    /// Pass one on to the running CLI. Without its stdin, the words stay in the chat's queue.
    fn apply(&mut self, steer: Steer, stdin: Option<&StdinWriter>) {
        match steer {
            Steer::Say { id, text, .. } => {
                if let Some(writer) = stdin {
                    writer.send_line(&user_frame(&text, Some(&id)));
                    self.unread.push((id, text));
                }
            }
            Steer::Turn(next) => self.missed = Some(next),
            Steer::Unsay { id } => {
                self.unread.retain(|(unread, _)| *unread != id);
                write_control(
                    stdin,
                    &serde_json::json!({
                        "type": "control_request",
                        "request_id": format!("unsay-{id}"),
                        "request": {"subtype": "cancel_async_message", "message_uuid": id},
                    }),
                );
            }
        }
    }

    fn read(&mut self, id: &str) -> bool {
        let before = self.unread.len();
        self.unread.retain(|(unread, _)| unread != id);
        self.unread.len() < before
    }
}

/// One prompt as a line for the stdin of a CLI.
fn prompt_frame(id: HarnessId, text: &str) -> serde_json::Value {
    match id {
        HarnessId::Agy => serde_json::json!({
            "event": "user",
            "message": {"content": text},
        }),
        _ => user_frame(text, None),
    }
}

/// One user message as a line for Claude's stdin.
fn user_frame(text: &str, id: Option<&str>) -> serde_json::Value {
    let mut frame = serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": text},
    });
    if let Some(id) = id {
        frame["uuid"] = id.into();
    }
    frame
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

/// Claude Code argv. The prompt is no part of it: it goes to stdin as a `stream-json` line,
/// where approvals, answers and [`Steer`] follow, and where it may be of any length.
pub fn claude_args(model: &str, mode: &str, read_only: bool, resume: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "claude",
        "--print",
        "--input-format",
        "stream-json",
        "--permission-prompt-tool",
        "stdio",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]
    .map(str::to_owned)
    .to_vec();
    push_model(&mut args, model);
    extend_permission_args(&mut args, HarnessId::Claude, mode, read_only);
    if let Some(id) = resume.filter(|id| !id.trim().is_empty()) {
        args.push("--resume".to_owned());
        args.push(id.to_owned());
    }
    args
}

/// Antigravity argv: verified `agy` 1.5.27 flags only. The prompt stays one
/// element immediately after `-p`; without one, `agy` reads prompts from stdin.
/// `read_only` (the Orchestrator safety switch) overrides `mode`.
pub fn agy_args(
    prompt: Option<&str>,
    model: &str,
    mode: &str,
    read_only: bool,
    resume: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["agy".to_owned()];
    match prompt {
        Some(prompt) => args.extend(["-p".to_owned(), prompt.to_owned()]),
        None => args.extend(["--input-format", "stream-json"].map(str::to_owned)),
    }
    args.extend(["--output-format", "stream-json"].map(str::to_owned));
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
    args.push("--".to_owned());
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
    let mut steering = Steering {
        from_user: run.steer.take(),
        ..Steering::default()
    };
    loop {
        let (outcome, stderr) = run_once(&mut run, &mut steering).await;
        if outcome.reported {
            // It has answered, and is gone now.
            match steering.missed() {
                Some(next) => run.begin(*next, outcome.cli_session_id),
                None => return,
            }
            attempt = 0;
            continue;
        }
        if outcome.not_read() {
            // It ended between two messages. The next one tells a new CLI.
            run.resume = outcome.cli_session_id;
            continue;
        }
        if steering.over_stdin(HarnessId::Agy) && refuses_stdin(run.id, &outcome, &stderr) {
            log::warn!("agy takes no prompts on stdin; starting it once per message");
            emit(&run, GenEventKind::OnePromptOnly);
            steering.from_user = None;
            continue;
        }
        if run.resume.is_some() && lost_session(&outcome, &stderr) {
            if let Some(prompt) = run.fresh_prompt.take() {
                run.resume = None;
                run.prompt = prompt;
                continue;
            }
        }
        let can_resume = outcome.cli_session_id.is_some();
        let should_retry = attempt < RETRY_DELAYS.len()
            && (!outcome.emitted_text || can_resume)
            && is_transient_harness_failure(&outcome, &stderr);
        if !should_retry {
            return finish(&run, outcome, &stderr);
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
                return finish(&run, cancelled, &stderr);
            }
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

async fn run_once(run: &mut HarnessRun, steering: &mut Steering) -> (Outcome, String) {
    #[cfg(test)]
    spawn_gate::pause_before_spawn(run).await;
    // A guest launch spawns the outer launcher, not the CLI, so a successful
    // spawn proves nothing about the CLI: it is proven only by evidence the
    // running CLI itself produces (see `StartGate`). A direct launch spawns
    // the intended child itself.
    let guest = matches!(run.launcher, ShellLauncher::Proot { .. });
    let mut gate = if guest {
        StartGate::guest(run)
    } else {
        StartGate::direct(run)
    };
    let kind = if guest {
        LaunchKind::Guest {
            token: gate.token(),
        }
    } else {
        LaunchKind::Direct
    };
    let mut child = match spawn_child(run, kind, steering.over_stdin(run.id)) {
        Ok(child) => child,
        Err(err) => {
            return (
                Outcome::failed(format!("CLI start failed: {err}")),
                String::new(),
            );
        }
    };
    if !guest {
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
    let mut outcome = pump(run, lines, stdin, &mut child, pgid, &mut gate, steering).await;
    // A guest CLI that never produced evidence of starting: remember it so a
    // launch failure (exit 126/127) reads as one.
    outcome.unproven_start = gate.awaiting();
    drop(gate);
    stdout_task.abort();
    let stderr = timeout(Duration::from_secs(2), stderr_task)
        .await
        .ok()
        .and_then(|joined| joined.ok())
        .unwrap_or_default();
    (outcome, stderr)
}

/// Build and spawn the launcher process for one attempt.
fn spawn_child(run: &HarnessRun, kind: LaunchKind<'_>, over_stdin: bool) -> Result<Child, String> {
    let mut cmd = command(run, kind, over_stdin)?;
    cmd.spawn().map_err(|err| err.to_string())
}

fn command(run: &HarnessRun, kind: LaunchKind<'_>, over_stdin: bool) -> Result<Command, String> {
    // Claude refuses `bypassPermissions` to root outside a sandbox.
    let auto_sandbox = run.id == HarnessId::Claude
        && super::permissions::effective_perm_mode(&run.permission_mode, run.read_only)
            == Some(PermMode::Auto);
    let args = match run.id {
        HarnessId::Agy => agy_args(
            (!over_stdin).then_some(run.prompt.as_str()),
            &run.model,
            &run.permission_mode,
            run.read_only,
            run.resume.as_deref(),
        ),
        HarnessId::Claude => {
            let mut args = claude_args(
                &run.model,
                &run.permission_mode,
                run.read_only,
                run.resume.as_deref(),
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
                script: match kind {
                    LaunchKind::Guest { token } => guest_start_script(exec_script(run.id), token),
                    LaunchKind::Direct => exec_script(run.id).to_owned(),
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
        .stdin(if over_stdin {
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
    usage: Usage,
    /// Human-readable wait result, captured even when `reap` stole the status.
    exit: Option<String>,
    /// Last non-JSON stdout lines, bounded to [`TAIL_LIMIT`] bytes.
    stdout_tail: String,
    saw_thinking: bool,
    saw_tool_since_thinking: bool,
    emitted_text: bool,
    cli_session_id: Option<String>,
    /// In-band exit code printed by the wrapper script (`@@MESA_EXIT <code>`).
    marker_exit_code: Option<i32>,
    /// A guest launch that never produced evidence its CLI started.
    unproven_start: bool,
    /// The session knows that this answer is finished. The CLI stayed open after it.
    reported: bool,
    /// The prompt went to a CLI that had answered another one before.
    went_on: bool,
    /// Lines that came back since the prompt.
    lines: usize,
    /// It never began with the prompt.
    deaf: bool,
}

impl Outcome {
    /// The CLI that was open is gone, and took no notice of the prompt.
    fn not_read(&self) -> bool {
        self.went_on && self.lines == 0 && !self.done && !self.cancelled
    }

    fn failed(text: String) -> Self {
        Self {
            error: Some(text),
            ..Self::default()
        }
    }
}

async fn pump(
    run: &mut HarnessRun,
    mut lines: UnboundedReceiver<String>,
    mut stdin: Option<StdinWriter>,
    child: &mut Child,
    pgid: libc::pid_t,
    gate: &mut StartGate,
    steering: &mut Steering,
) -> Outcome {
    if let Some(writer) = stdin.as_ref() {
        writer.send_line(&prompt_frame(run.id, &run.prompt));
        // The attempt before this one ended before it read them.
        for (id, text) in &steering.unread {
            writer.send_line(&user_frame(text, Some(id)));
        }
    }
    let mut parser: Box<dyn HarnessParser + Send> = match run.id {
        HarnessId::Agy => Box::new(AgyParser::default()),
        HarnessId::Claude => Box::new(ClaudeParser::default()),
        HarnessId::Deepseek => Box::new(DshParser::default()),
    };
    let mut outcome = Outcome::default();
    let mut background = BackgroundTracker::default();
    // Since the answer, the CLI waits for the next message until then.
    let mut open_until: Option<Instant> = None;
    // It should have begun by then.
    let reports_the_prompt = run.id == HarnessId::Agy;
    let begins = || reports_the_prompt.then(|| Instant::now() + AGY_BEGINS_WITHIN);
    let mut begins_by = begins().filter(|_| stdin.is_some());
    loop {
        let idle = open_until
            .or(begins_by)
            .or_else(|| background.idle_deadline());
        let action = pump_next(
            run, &mut lines, &mut stdin, child, pgid, idle, gate, steering,
        );
        let action = action.await;
        match action {
            PumpAction::Steer(Some(Steer::Turn(next)))
                if open_until.is_some() && stdin.is_some() =>
            {
                open_until = None;
                begins_by = begins();
                let session = outcome.cli_session_id.take();
                run.begin(*next, session.clone());
                outcome = Outcome {
                    cli_session_id: session,
                    went_on: true,
                    ..Outcome::default()
                };
                // The CLI that runs is the evidence.
                emit(run, GenEventKind::Started);
                if let Some(writer) = stdin.as_ref() {
                    writer.send_line(&prompt_frame(run.id, &run.prompt));
                }
            }
            PumpAction::Steer(Some(steer)) => steering.apply(steer, stdin.as_ref()),
            PumpAction::Steer(None) => {
                // Nobody will say anything any more.
                if open_until.take().is_some() {
                    drop(stdin.take());
                }
            }
            PumpAction::Cancelled => {
                outcome.cancelled = true;
                break;
            }
            PumpAction::Closed => break,
            PumpAction::Acknowledged(acked) => {
                // The CLI's own child presented this attempt's token (or the
                // attempt was invalidated first, which proves nothing).
                if acked && gate.take_start() {
                    emit(run, GenEventKind::Started);
                }
            }
            PumpAction::Idle if begins_by.is_some() => {
                outcome.deaf = true;
                stop(pgid, child).await;
                break;
            }
            PumpAction::Idle => {
                // Nobody came back, or outstanding background work went
                // silent for too long.
                open_until = None;
                background.stop_lingering();
                drop(stdin.take());
            }
            PumpAction::Line(line) => {
                if gate.awaiting() && is_init_line(run.id, &line) && gate.take_start() {
                    // The CLI printed its own structured initialization
                    // record: it is running. The line is still ordinary
                    // output for the parser below.
                    emit(run, GenEventKind::Started);
                }
                outcome.lines += 1;
                if line.contains("\"step_update\"") || line.contains("\"result\"") {
                    begins_by = None;
                }
                background.observe(&line);
                let end = pump_line(
                    run,
                    &mut *parser,
                    stdin.as_ref(),
                    &mut outcome,
                    steering,
                    &line,
                );
                let end = end.await;
                match end {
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
                        // needs stdin for its approvals, or while it has words
                        // of the user left to read.
                        if background.on_result() && steering.unread.is_empty() {
                            if steering.from_user.is_some() && stdin.is_some() {
                                emit_usage(run, std::mem::take(&mut outcome.usage));
                                emit(run, GenEventKind::StaysOpen);
                                emit(
                                    run,
                                    GenEventKind::Finished {
                                        status: MessageStatus::Complete,
                                        error_text: None,
                                    },
                                );
                                outcome.reported = true;
                                open_until = Some(Instant::now() + STAYS_OPEN);
                            } else {
                                drop(stdin.take());
                            }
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
    /// The attempt's launch token was presented (`true`) or invalidated.
    Acknowledged(bool),
    Steer(Option<Steer>),
    Line(String),
}

/// Read the next stdout line, racing cost-cancellation and the optional
/// background-linger deadline; on cancel, close stdin cleanly before
/// killing the group (the session clears this turn's prompts via
/// `finalize_gen`).
#[allow(clippy::too_many_arguments)]
async fn pump_next(
    run: &HarnessRun,
    lines: &mut UnboundedReceiver<String>,
    stdin: &mut Option<StdinWriter>,
    child: &mut Child,
    pgid: libc::pid_t,
    idle: Option<Instant>,
    gate: &mut StartGate,
    steering: &mut Steering,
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
        acked = gate.acknowledged() => PumpAction::Acknowledged(acked),
        steer = steering.next() => PumpAction::Steer(steer),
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
    steering: &mut Steering,
    line: &str,
) -> LineTerminal {
    // The wrapper's trailing exit marker is bookkeeping, not CLI output: it
    // would otherwise pollute the tail and be re-stripped by the caller.
    if run.id == HarnessId::Deepseek {
        if let Some(rest) = line.strip_prefix("@@MESA_EXIT ") {
            if let Ok(code) = rest.trim().parse::<i32>() {
                outcome.marker_exit_code = Some(code);
                return LineTerminal::None;
            }
        }
    }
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
        if let HarnessEvent::Read(id) = &event {
            if !steering.read(id) {
                continue;
            }
        }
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
        && (outcome.marker_exit_code == Some(0) || outcome.exit.as_deref() == Some("exit code 0"))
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
        HarnessEvent::Usage(usage) => outcome.usage = outcome.usage + usage,
        HarnessEvent::Plan(limits) => emit(run, GenEventKind::Plan(limits)),
        HarnessEvent::Steerable => emit(run, GenEventKind::Steerable),
        HarnessEvent::Read(id) => {
            // What it took until here belongs to the answer before these words.
            emit_usage(run, std::mem::take(&mut outcome.usage));
            outcome.done = false;
            emit(run, GenEventKind::SteerRead(id));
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

fn emit_usage(run: &HarnessRun, usage: Usage) {
    if usage == Usage::default() {
        return;
    }
    emit(
        run,
        GenEventKind::Usage {
            input_tokens: Some(usage.input),
            output_tokens: Some(usage.output),
            cached_input_tokens: usage.cached,
            thinking_tokens: usage.thinking,
        },
    );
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
                Some("Nobody is there to answer. Decide yourself, and say what you chose."),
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
    let exit = outcome.exit.as_deref().unwrap_or("status unknown");
    let mut text = if outcome.unproven_start && is_launch_failure_exit(exit) {
        // The shell could not run the program at all (not found, not
        // executable, bad interpreter): say so and what to do about it.
        format!(
            "{id} did not start inside the guest ({exit}); it may be missing, not \
             executable or have a broken interpreter. Reinstall or update it in Settings.",
            id = id.as_str()
        )
    } else {
        format!("{} exited ({exit}) without a result event.", id.as_str())
    };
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

/// Exit codes a POSIX shell uses when it cannot run the program at all.
fn is_launch_failure_exit(exit: &str) -> bool {
    matches!(exit, "exit code 126" | "exit code 127")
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

/// Whether the installed `agy` knows nothing of prompts on stdin.
fn refuses_stdin(id: HarnessId, outcome: &Outcome, stderr: &str) -> bool {
    let said = [stderr, &outcome.stdout_tail];
    id == HarnessId::Agy
        && !outcome.done
        && !outcome.cancelled
        && !outcome.emitted_text
        && (outcome.deaf || said.iter().any(|said| said.contains("input-format")))
}

/// Whether the CLI no longer knows the session it was asked to go on with: its files were
/// cleaned up, or the Ubuntu system is a new one. Every later turn would fail the same way.
fn lost_session(outcome: &Outcome, stderr: &str) -> bool {
    if outcome.done || outcome.cancelled || outcome.emitted_text {
        return false;
    }
    let error = outcome.error.as_deref().unwrap_or_default();
    let said = format!("{error}\n{stderr}\n{}", outcome.stdout_tail).to_ascii_lowercase();
    said.lines().any(|line| {
        (line.contains("conversation") || line.contains("session"))
            && ["no conversation found", "not found", "does not exist"]
                .iter()
                .any(|missing| line.contains(missing))
    })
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
/// so a test decides whether the inner program exists, whether it can execute
/// and what evidence (if any) it produces. Every signal is a plain file,
/// awaited with bounded waits.
#[cfg(test)]
pub(crate) mod fake_guest {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use crate::shell::ShellLauncher;

    /// What the guest's `agy` program does.
    pub(crate) enum GuestCli {
        /// No `agy` exists in the guest: lookup fails.
        Missing,
        /// `agy` is an executable file on the guest PATH, so lookup succeeds,
        /// but its interpreter line names a file that does not exist, so
        /// executing it fails.
        BadInterpreter,
        /// Runs and prints its own structured initialization record.
        InitRecord,
        /// Runs and starts the real MCP shim as its child, which presents the
        /// launch token it inherited (the shim is written by
        /// `ensure_guest_bridge` for `port` with the bridge `token`).
        ShimAck { port: u16, token: String },
        /// Runs, but prints its initialization record only after
        /// [`FakeGuest::release_evidence`].
        Withheld,
        /// Runs and stays alive without ever producing evidence of starting.
        Silent,
        /// The first attempt dies of a transient network error before any
        /// evidence; the automatic retry runs and prints its record.
        FlakyThenInitRecord,
    }

    pub(crate) struct FakeGuest {
        pub(crate) launcher: ShellLauncher,
        entered: PathBuf,
        go: PathBuf,
        evidence: PathBuf,
    }

    const INIT_RECORD: &str = r#"{"event":"init","conversation_id":"fixture-conv"}"#;

    fn write_executable(path: &Path, body: &str) {
        fs::write(path, body).expect("write fixture script");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod fixture");
    }

    impl FakeGuest {
        pub(crate) fn new(dir: &Path, cli: GuestCli) -> Self {
            let bin = dir.join("guest-bin");
            let rootfs = dir.join("guest-rootfs");
            fs::create_dir_all(&bin).expect("guest bin");
            fs::create_dir_all(&rootfs).expect("guest rootfs");
            let entered = dir.join("outer-entered");
            let go = dir.join("guest-go");
            let evidence = dir.join("guest-evidence");
            let attempted = dir.join("guest-first-attempt");
            let agy = bin.join("agy");
            match cli {
                GuestCli::Missing => {}
                GuestCli::BadInterpreter => {
                    let interpreter = dir.join("no-such-interpreter");
                    assert!(!interpreter.exists(), "the interpreter must not exist");
                    write_executable(&agy, &format!("#!{}\nexit 0\n", interpreter.display()));
                }
                GuestCli::InitRecord => write_executable(
                    &agy,
                    &format!("#!/bin/sh\nprintf '%s\\n' '{INIT_RECORD}'\nexec sleep 30\n"),
                ),
                GuestCli::ShimAck { port, token } => {
                    let shim = crate::pilot::bridge::ensure_guest_bridge(&rootfs, port, &token)
                        .expect("write the guest bridge shim");
                    write_executable(
                        &agy,
                        &format!(
                            "#!/bin/sh\n'{}' </dev/null >/dev/null 2>&1 &\nexec sleep 30\n",
                            shim.display()
                        ),
                    );
                }
                GuestCli::Withheld => write_executable(
                    &agy,
                    &format!(
                        "#!/bin/sh\n\
                         n=0\n\
                         while [ ! -e '{evidence}' ] && [ \"$n\" -lt 1500 ]; do\n\
                         sleep 0.02\n\
                         n=$((n + 1))\n\
                         done\n\
                         printf '%s\\n' '{INIT_RECORD}'\n\
                         exec sleep 30\n",
                        evidence = evidence.display()
                    ),
                ),
                GuestCli::Silent => write_executable(&agy, "#!/bin/sh\nexec sleep 30\n"),
                GuestCli::FlakyThenInitRecord => write_executable(
                    &agy,
                    &format!(
                        "#!/bin/sh\n\
                         if [ ! -e '{attempted}' ]; then\n\
                         : > '{attempted}'\n\
                         echo 'Error: read ECONNRESET' >&2\n\
                         exit 1\n\
                         fi\n\
                         printf '%s\\n' '{INIT_RECORD}'\n\
                         exec sleep 30\n",
                        attempted = attempted.display()
                    ),
                ),
            }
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
                    vroot: None,
                    rootfs,
                    tmp_dir: dir.join("fake-tmp"),
                },
                entered,
                go,
                evidence,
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

        /// Let the guest run its script (and its program, when it executes).
        pub(crate) fn run_guest(&self) {
            fs::write(&self.go, b"go").expect("release the guest");
        }

        /// Let a [`GuestCli::Withheld`] program print its initialization record.
        pub(crate) fn release_evidence(&self) {
            fs::write(&self.evidence, b"go").expect("release the evidence");
        }
    }
}

fn finish(run: &HarnessRun, outcome: Outcome, stderr: &str) {
    let (status, error_text) = classify(run.id, &outcome, stderr);
    emit_usage(run, outcome.usage);
    emit(run, GenEventKind::Finished { status, error_text });
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
