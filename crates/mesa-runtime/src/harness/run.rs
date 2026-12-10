//! Headless `stream-json` execution of the hosted CLI binaries in PRoot.
//!
//! The NDJSON `result` event is authoritative: on Android the daemon's
//! `waitpid(-1)` reaper can collect a child's status first, so exit codes are
//! deliberately not used to decide success.

use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use mesa_proto::{HarnessId, MessageStatus, AUTH_REQUIRED_PREFIX};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::ansi::strip_ansi;
use super::permissions::{permission_args, PermMode};
use super::spec::AGY_RESUME_FLAG;
use super::stream::{
    is_auth_error, AgyParser, ClaudeParser, DshParser, HarnessEvent, HarnessParser,
};
use crate::generation::{GenEvent, GenEventKind};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::cstrings_to_args;

const TAIL_LIMIT: usize = 2048;
const ERROR_LIMIT: usize = 600;
const EXEC_SCRIPT: &str = "unset ANTHROPIC_API_KEY; exec \"$@\"";

/// `dsh` runs with its home/telemetry pinned; the API key itself comes from
/// the mode-0600 `.credentials.yaml` written from the vault, never argv/env.
const DSH_EXEC_SCRIPT: &str = "export DSH_HOME=/root/.dsh DSH_TELEMETRY_DISABLED=1; \
     unset ANTHROPIC_API_KEY; exec \"$@\"";

fn exec_script(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Deepseek => DSH_EXEC_SCRIPT,
        HarnessId::Agy | HarnessId::Claude => EXEC_SCRIPT,
    }
}

/// Everything needed to run one headless CLI turn. No API key is carried.
pub struct HarnessRun {
    pub id: HarnessId,
    pub message_id: String,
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
}

/// Claude Code argv: the prompt is always one element, never shell text.
/// `read_only` (the Orchestrator safety switch) overrides `mode`.
pub fn claude_args(
    prompt: &str,
    model: &str,
    mode: &str,
    read_only: bool,
    resume: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "claude".to_owned(),
        "-p".to_owned(),
        prompt.to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--include-partial-messages".to_owned(),
    ];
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

/// Run one turn to completion, emitting exactly one `Finished` event.
pub async fn run(run: HarnessRun) {
    let mut child = match command(&run).and_then(|mut cmd| cmd.spawn().map_err(|e| e.to_string())) {
        Ok(child) => child,
        Err(err) => {
            finish(
                &run,
                Outcome::failed(format!("CLI start failed: {err}")),
                "",
            );
            return;
        }
    };
    let pgid = child.id().unwrap_or(0) as libc::pid_t;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr_task = tokio::spawn(read_stderr(child.stderr.take().expect("piped stderr")));
    let outcome = pump(&run, stdout, &mut child, pgid).await;
    let stderr = timeout(Duration::from_secs(2), stderr_task)
        .await
        .ok()
        .and_then(|joined| joined.ok())
        .unwrap_or_default();
    finish(&run, outcome, &stderr);
}

fn command(run: &HarnessRun) -> Result<Command, String> {
    let args = match run.id {
        HarnessId::Agy => agy_args(
            &run.prompt,
            &run.model,
            &run.permission_mode,
            run.read_only,
            run.resume.as_deref(),
        ),
        HarnessId::Claude => claude_args(
            &run.prompt,
            &run.model,
            &run.permission_mode,
            run.read_only,
            run.resume.as_deref(),
        ),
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
                script: exec_script(run.id).to_owned(),
                args,
            }),
            extra_env: run.extra_env.clone(),
        },
    )
    .map_err(|err| err.to_string())?;
    let mut cmd = Command::new(plan.program.to_string_lossy().as_ref());
    cmd.args(cstrings_to_args(&plan.argv).iter().skip(1));
    cmd.env_clear();
    for pair in cstrings_to_args(&plan.envp) {
        if let Some((key, value)) = pair.split_once('=') {
            cmd.env(key, value);
        }
    }
    cmd.process_group(0);
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    Ok(cmd)
}

#[derive(Default)]
struct Outcome {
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
    stdout: ChildStdout,
    child: &mut Child,
    pgid: libc::pid_t,
) -> Outcome {
    let mut parser: Box<dyn HarnessParser + Send> = match run.id {
        HarnessId::Agy => Box::new(AgyParser::default()),
        HarnessId::Claude => Box::new(ClaudeParser),
        HarnessId::Deepseek => Box::new(DshParser),
    };
    let mut lines = BufReader::new(stdout).lines();
    let mut outcome = Outcome::default();
    loop {
        let line = tokio::select! {
            biased;
            _ = run.token.cancelled() => {
                stop(pgid, child).await;
                outcome.cancelled = true;
                break;
            }
            line = lines.next_line() => match line {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(_) => break,
            },
        };
        // Keep CLI diagnostics that were not NDJSON so a failed turn can show
        // the real reason instead of a generic "no result" message.
        if !line.trim_start().starts_with('{') {
            push_tail(&mut outcome.stdout_tail, &line);
        }
        for event in parser.on_line(&line) {
            apply_event(run, &mut outcome, event);
        }
    }
    if !outcome.cancelled {
        // ECHILD from the Android reaper is fine; the result event decides.
        let waited = timeout(Duration::from_secs(3), child.wait()).await.ok();
        outcome.exit = Some(describe_exit(waited));
        mark_clean_exit_done(run.id, &mut outcome);
    }
    outcome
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
            emit(
                run,
                GenEventKind::Delta {
                    text,
                    thinking: String::new(),
                },
            );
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
        HarnessEvent::SessionId(id) => emit(run, GenEventKind::CliSession(id)),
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
        kind,
    });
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

    use mesa_proto::{HarnessId, MessageStatus, AUTH_REQUIRED_PREFIX};

    use super::{
        agy_args, classify, claude_args, describe_exit, dsh_args, exec_script, failure_text,
        mark_clean_exit_done, Outcome, TAIL_LIMIT,
    };

    #[test]
    fn claude_args_add_model_and_resume_only_when_set() {
        let args = claude_args("hi", "default", "plan", false, None);
        assert_eq!(args[0], "claude");
        assert_eq!(args[2], "hi");
        assert!(!args.iter().any(|arg| arg == "--model"));
        assert!(!args.iter().any(|arg| arg == "--resume"));
        let args = claude_args("hi", "opus", "acceptEdits", false, Some("s-9"));
        assert!(args.iter().any(|arg| arg == "--model"));
        assert!(args.iter().any(|arg| arg == "opus"));
        assert!(args.iter().any(|arg| arg == "--resume"));
        assert!(args.iter().any(|arg| arg == "s-9"));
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
}
