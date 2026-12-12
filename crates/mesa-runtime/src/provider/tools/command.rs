//! The `run_command` tool and the guest process plumbing under it.

use super::*;

/// Apply the set's Quota Saver cap: ANSI-stripped head+tail compaction with
/// the omitted-line marker (see `provider::quota::head_tail_truncate`).
pub(super) fn cap_output(text: &str, cap: usize) -> String {
    crate::provider::quota::head_tail_truncate(text, cap.max(1))
}

/// Launch options shared by the synchronous guest helper and the async
/// `run_command` path: same fixed environment, workspace bind and cwd.
pub(super) fn exec_options(workspace: &ToolWorkspace) -> LaunchOptions {
    LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: Some(workspace.workspace.clone()),
        guest_cwd: Some(workspace.guest_cwd()),
        exec: None,
        extra_env: workspace.extra_env.clone(),
    }
}

/// Run one guest script synchronously, returning its in-band exit code and
/// combined output.
///
/// Kept for the remaining blocking callers (notably the pilot burst
/// `ffmpeg` extraction); the file tools no longer use it. The exec plan
/// supplies argv and environment via [`crate::shell::ExecPlan::into_std_command`]
/// and the script rides the trailing `-c`, so the Direct (host test)
/// launcher takes the same path as PRoot.
pub(crate) fn run_guest(
    workspace: &ToolWorkspace,
    script: &str,
) -> Result<(Option<i32>, String), String> {
    let launcher = workspace
        .launcher
        .as_ref()
        .ok_or_else(|| "guest shell launcher unavailable".to_owned())?;
    let plan =
        build_exec_plan(launcher, &exec_options(workspace)).map_err(|err| err.to_string())?;
    let mut command = plan.into_std_command(&["-c", script]);
    let output = command.output().map_err(|err| err.to_string())?;
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    let (clean, code) = strip_exit_marker(&combined);
    Ok((code, clean))
}

/// Tool-error text for a non-zero guest exit (detail trimmed, never empty).
pub(super) fn exit_error_text(code: Option<i32>, clean: &str) -> String {
    let detail = clean.trim();
    if detail.is_empty() {
        format!("exit {}", code.unwrap_or(-1))
    } else {
        format!("exit {}: {}", code.unwrap_or(-1), detail)
    }
}

/// Run a confined body and map a non-zero guest exit to a tool error.
///
/// Only the synchronous `run_command` fallback below still uses this; the
/// production path is [`run_command_async`].
pub(super) fn run_checked(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    body: &str,
) -> Result<String, ToolResultData> {
    let script = confined_script(workspace, body);
    let (code, clean) = run_guest(workspace, &script)
        .map_err(|reason| err(call, format!("guest execution failed: {reason}")))?;
    if code == Some(0) {
        Ok(clean)
    } else {
        Err(err(call, exit_error_text(code, &clean)))
    }
}

/// `run_command` (synchronous fallback): bounded guest shell at the project
/// root, kept for non-async callers of [`execute_builtin`]. The tool loop
/// never reaches this arm — it routes `run_command` to
/// [`run_command_async`], which is immediately cancellable. This tool is
/// never offered in read-only mode and both executors refuse it there.
pub(super) fn tool_run_command(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let command = match required_str(&call.arguments, "command") {
        Ok(command) => command,
        Err(reason) => return err(call, reason),
    };
    if command.trim().is_empty() {
        return err(call, "command must not be empty");
    }
    let body = format!("timeout 60 sh -c {}", shell_quote(&command));
    match run_checked(call, workspace, &body) {
        Ok(text) => ok(call, text),
        Err(result) => result,
    }
}

/// `run_command` on the async path: PRoot child raced against the turn
/// token and a 60 s deadline, so Stop aborts within ~500 ms with no
/// orphaned grandchildren (the whole process group is SIGKILLed).
/// Replace any injected GitHub token value echoed into a tool result
/// (`GH_TOKEN`/`GITHUB_TOKEN` from the workspace env) with `***`, so the
/// secret never reaches the UI pill, the persisted tool trace or a replay.
pub(super) fn redact_env_token(content: &str, workspace: Option<&ToolWorkspace>) -> String {
    let Some(workspace) = workspace else {
        return content.to_owned();
    };
    let mut redacted = content.to_owned();
    for (key, value) in &workspace.extra_env {
        if (key == "GH_TOKEN" || key == "GITHUB_TOKEN") && !value.is_empty() {
            redacted = redacted.replace(value.as_str(), "***");
        }
    }
    redacted
}

/// `[marker]` prefix line plus any partial output captured before the kill.
pub(super) fn marked_text(marker: &str, clean: &str) -> String {
    if clean.is_empty() {
        marker.to_owned()
    } else {
        format!("{marker}\n{clean}")
    }
}

/// Build the confined guest command for `run_command`: the exec-plan argv
/// plus `-c <script>` (cd + exit marker around an inner `sh -c`), stdin
/// closed, stdout/stderr piped, killed on drop, and — via `pre_exec` —
/// placed in its own process group so cancellation can `killpg` the whole
/// tree instead of only the shell leader.
pub(super) fn build_run_command(
    workspace: &ToolWorkspace,
    command: &str,
) -> Result<tokio::process::Command, String> {
    let launcher = workspace
        .launcher
        .as_ref()
        .ok_or_else(|| "guest shell launcher unavailable".to_owned())?;
    let plan =
        build_exec_plan(launcher, &exec_options(workspace)).map_err(|err| err.to_string())?;
    let body = format!("sh -c {}", shell_quote(command));
    let script = confined_script(workspace, &body);
    let mut tokio_command = plan.into_tokio_command(&["-c", &script]);
    tokio_command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: `pre_exec` runs this closure in the forked child before exec.
    // `setpgid(0, 0)` is async-signal-safe, takes only scalar arguments and
    // allocates nothing, so it is safe to call there; its result is ignored
    // because `kill_on_drop` plus `start_kill` still cover a failure.
    unsafe {
        tokio_command.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    Ok(tokio_command)
}

/// Spawn one bounded pipe-drain task over a taken child pipe (a missing
/// pipe — impossible with `Stdio::piped` — drains an empty stream instead).
pub(super) fn spawn_drain(
    pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
    buf: Arc<Mutex<Vec<u8>>>,
) -> tokio::task::JoinHandle<()> {
    match pipe {
        Some(pipe) => tokio::spawn(drain_bounded(pipe, buf, RUN_OUTPUT_CAP_BYTES)),
        None => tokio::spawn(drain_bounded(tokio::io::empty(), buf, RUN_OUTPUT_CAP_BYTES)),
    }
}

/// Move the captured bytes out of one drain buffer (empty if poisoned).
pub(super) fn take_buffer(buf: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    buf.lock()
        .map(|mut held| std::mem::take(&mut *held))
        .unwrap_or_default()
}

/// SIGKILL a spawned child's whole process group (best effort; an already
/// empty group simply errors and is ignored).
pub(super) fn kill_process_group(pgid: i32) {
    if pgid > 0 {
        // SAFETY: `pgid` is the spawned child's pid, which `pre_exec`
        // made its own process-group id; `killpg` takes scalars only.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
}
