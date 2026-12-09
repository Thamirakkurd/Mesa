//! Headless `stream-json` execution of the hosted CLI binaries in PRoot.
//!
//! The NDJSON `result` event is authoritative: on Android the daemon's
//! `waitpid(-1)` reaper can collect a child's status first, so exit codes are
//! deliberately not used to decide success.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use mesa_proto::{HarnessId, MessageStatus, AUTH_REQUIRED_PREFIX};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::ansi::strip_ansi;
use super::spec::AGY_PERMISSION_FLAG;
use super::stream::{is_auth_error, AgyParser, ClaudeParser, HarnessEvent, HarnessParser};
use crate::generation::{GenEvent, GenEventKind};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::cstrings_to_args;

const STDERR_LIMIT: usize = 4096;
const ERROR_LIMIT: usize = 320;
const EXEC_SCRIPT: &str = "unset ANTHROPIC_API_KEY; exec \"$@\"";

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
    pub resume: Option<String>,
}

/// Claude Code argv: the prompt is always one element, never shell text.
pub fn claude_args(prompt: &str, model: &str, mode: &str, resume: Option<&str>) -> Vec<String> {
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
    let mode = mode.trim();
    if !mode.is_empty() {
        args.push("--permission-mode".to_owned());
        args.push(mode.to_owned());
    }
    if let Some(id) = resume.filter(|id| !id.trim().is_empty()) {
        args.push("--resume".to_owned());
        args.push(id.to_owned());
    }
    args
}

/// Antigravity argv; the permission flag is isolated in `spec.rs`.
pub fn agy_args(prompt: &str, model: &str, mode: &str) -> Vec<String> {
    let mut args = vec![
        "agy".to_owned(),
        "-p".to_owned(),
        prompt.to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
    ];
    push_model(&mut args, model);
    let mode = mode.trim();
    if !mode.is_empty() {
        args.push(AGY_PERMISSION_FLAG.to_owned());
        args.push(mode.to_owned());
    }
    args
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
        HarnessId::Agy => agy_args(&run.prompt, &run.model, &run.permission_mode),
        HarnessId::Claude => claude_args(
            &run.prompt,
            &run.model,
            &run.permission_mode,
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
                script: EXEC_SCRIPT.to_owned(),
                args,
            }),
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
        HarnessId::Agy => Box::new(AgyParser),
        HarnessId::Claude => Box::new(ClaudeParser),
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
        for event in parser.on_line(&line) {
            apply_event(run, &mut outcome, event);
        }
    }
    if !outcome.cancelled {
        // ECHILD from the Android reaper is fine; the result event decides.
        let _ = timeout(Duration::from_secs(3), child.wait()).await;
    }
    outcome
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
    let mut tail = [0_u8; 4096];
    loop {
        match reader.read(&mut tail).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&tail[..n]);
                if buf.len() > STDERR_LIMIT {
                    let excess = buf.len() - STDERR_LIMIT;
                    buf.drain(..excess);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn short(text: &str) -> String {
    strip_ansi(text)
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(ERROR_LIMIT)
        .collect()
}

fn finish(run: &HarnessRun, outcome: Outcome, stderr: &str) {
    let (status, error_text) = if outcome.cancelled {
        (MessageStatus::Cancelled, None)
    } else if outcome.auth.is_some() || (!outcome.done && is_auth_error(stderr)) {
        let text = format!(
            "{}{} CLI sign-in expired; use Re-authenticate.",
            AUTH_REQUIRED_PREFIX,
            run.id.as_str()
        );
        (MessageStatus::Error, Some(text))
    } else if let Some(err) = outcome
        .error
        .or_else(|| (!outcome.done).then(|| "CLI exited without a result".to_owned()))
    {
        (MessageStatus::Error, Some(short(&err)))
    } else {
        if outcome.input.is_some() || outcome.output.is_some() {
            emit(
                run,
                GenEventKind::Usage {
                    input_tokens: outcome.input,
                    output_tokens: outcome.output,
                },
            );
        }
        (MessageStatus::Complete, None)
    };
    emit(
        run,
        GenEventKind::Finished {
            status,
            error_text,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{agy_args, claude_args, AGY_PERMISSION_FLAG};

    #[test]
    fn claude_args_add_model_and_resume_only_when_set() {
        let args = claude_args("hi", "default", "plan", None);
        assert_eq!(args[0], "claude");
        assert_eq!(args[2], "hi");
        assert!(!args.iter().any(|arg| arg == "--model"));
        assert!(!args.iter().any(|arg| arg == "--resume"));
        let args = claude_args("hi", "opus", "acceptEdits", Some("s-9"));
        assert!(args.iter().any(|arg| arg == "--model"));
        assert!(args.iter().any(|arg| arg == "opus"));
        assert!(args.iter().any(|arg| arg == "--resume"));
        assert!(args.iter().any(|arg| arg == "s-9"));
    }

    #[test]
    fn prompts_are_never_shell_parsed() {
        let prompt = "say \"hi\" $(id)\nnext";
        let args = agy_args(prompt, "hy4", "auto");
        let position = args.iter().position(|arg| arg == "-p").unwrap();
        assert_eq!(args[position + 1], prompt);
        assert!(args.iter().any(|arg| arg == AGY_PERMISSION_FLAG));
    }
}
