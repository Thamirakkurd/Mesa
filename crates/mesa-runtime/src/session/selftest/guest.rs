//! PRoot and guest-process probes.

use super::*;

/// (b) PRoot probes: environment (page size / DNS / GIT_ASKPASS), the
/// killpg teardown, and the 20-process parallel burst under the PPK
/// `/proc` scanner. No launcher → one skip row for the whole group.
pub(super) async fn proot_steps(ctx: &SelfTestContext) {
    let Some(launcher) = ctx.launcher.clone() else {
        run_step(
            &ctx.reporter,
            "proot_env",
            Duration::from_secs(1),
            std::future::ready(StepOutcome::Skip(
                "Ubuntu guest not ready (no PRoot launcher)".to_owned(),
            )),
        )
        .await;
        return;
    };
    let workspace = ctx.shared.workspace_root();
    run_step(
        &ctx.reporter,
        "proot_env",
        Duration::from_secs(20),
        proot_env_probe(&launcher, &workspace),
    )
    .await;
    run_step(
        &ctx.reporter,
        "proot_killpg",
        Duration::from_secs(15),
        proot_killpg_probe(&launcher, &workspace),
    )
    .await;
    run_step(
        &ctx.reporter,
        "proot_parallel",
        Duration::from_secs(30),
        proot_parallel_probe(&launcher, &workspace),
    )
    .await;
}

/// Parse the `PAGESIZE=` line out of the environment probe output.
pub(super) fn parse_pagesize(output: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("PAGESIZE=")
            .and_then(|value| value.trim().parse().ok())
    })
}

/// Guest page size must equal the host kernel's and be 4 KiB or 16 KiB
/// (PRoot reports the host value; 16 KB ELF alignment is a CI gate).
pub(super) fn page_size_verdict(guest: Option<u32>, host: u32) -> (bool, String) {
    let supported = matches!(host, 4096 | 16384);
    match (guest, supported) {
        (Some(value), true) if value == host => {
            (true, format!("PAGESIZE={value} (matches host {host})"))
        }
        (Some(value), true) => (false, format!("PAGESIZE={value} (host {host} mismatch)")),
        (Some(value), false) => (
            false,
            format!("PAGESIZE={value} (unsupported; expect 4096 or 16384)"),
        ),
        (None, _) => (false, format!("PAGESIZE=unknown (host {host})")),
    }
}

/// Whether the environment probe resolved `github.com` by any route.
pub(super) fn dns_ok(output: &str) -> bool {
    output.contains("DNS_OK")
}

/// Whether a usable GIT_ASKPASS helper (or env pointer) exists. Only the
/// boolean crosses here — the helper reads tokens from the environment.
pub(super) fn askpass_ready(output: &str) -> bool {
    output.contains("ASKPass_OK")
}

/// (b1) Guest page size must match the host kernel's (4 KiB or 16 KiB),
/// DNS must resolve, and GIT_ASKPASS must be ready; the detail names each
/// measured result.
pub(super) async fn proot_env_probe(launcher: &ShellLauncher, workspace: &Path) -> StepOutcome {
    let outcome = guest_exec(
        launcher,
        workspace,
        PROOT_ENV_SCRIPT,
        Duration::from_secs(15),
    )
    .await;
    let output = match outcome {
        Ok((_, stdout, _)) => stdout,
        Err(reason) => return StepOutcome::Fail(format!("guest exec failed: {reason}")),
    };
    let (page_ok, page_text) = page_size_verdict(parse_pagesize(&output), host_page_size());
    let dns = dns_ok(&output);
    let askpass = askpass_ready(&output);
    let detail = format!(
        "{page_text}, DNS {}, GIT_ASKPASS {}",
        if dns { "ok" } else { "failed" },
        if askpass { "ready" } else { "missing" }
    );
    if page_ok && dns && askpass {
        StepOutcome::Pass(detail)
    } else {
        StepOutcome::Fail(detail)
    }
}

/// Build the shared guest exec plan (workspace bind, `/root` cwd).
pub(super) fn guest_plan(launcher: &ShellLauncher, workspace: &Path) -> Result<ExecPlan, String> {
    build_exec_plan(
        launcher,
        &LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace: Some(workspace.to_path_buf()),
            guest_cwd: Some("/root".to_owned()),
            exec: None,
            extra_env: Vec::new(),
        },
    )
    .map_err(|err| err.to_string())
}

/// Run one guest script to completion under a bound, returning
/// `(exit_code, stdout, stderr)` (children die on drop).
pub(super) async fn guest_exec(
    launcher: &ShellLauncher,
    workspace: &Path,
    script: &str,
    timeout: Duration,
) -> Result<(Option<i32>, String, String), String> {
    let plan = guest_plan(launcher, workspace)?;
    let mut cmd = plan.into_tokio_command(&["-c", script]);
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| format!("guest script timed out after {}s", timeout.as_secs()))?
        .map_err(|err| err.to_string())?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Spawn one long-lived guest script in its own process group (stdout
/// piped, stderr null) so the caller can `killpg` the whole tree.
pub(super) async fn spawn_guest(
    launcher: &ShellLauncher,
    workspace: &Path,
    script: &str,
) -> Result<tokio::process::Child, String> {
    let plan = guest_plan(launcher, workspace)?;
    let mut cmd = plan.into_tokio_command(&["-c", script]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // SAFETY: `setpgid(0, 0)` in the forked child is async-signal-safe,
    // scalar-only and allocation-free (same pattern as `run_command`).
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    cmd.spawn().map_err(|err| err.to_string())
}

/// Whether `pid` exists and is not a zombie (host `/proc` view).
pub(super) fn pid_alive_non_zombie(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(rest) = stat.rsplit(')').next() else {
        return false;
    };
    let state = rest.split_whitespace().next().unwrap_or("");
    state != "Z" && !state.is_empty()
}

/// Kill one spawned guest child's whole process group and wait it out.
pub(super) async fn kill_group(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        // SAFETY: scalar pid/direction arguments only; best effort.
        unsafe {
            libc::killpg(pid as i32, libc::SIGKILL);
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
}

/// (b2) Spawn a guest `sleep` group, `killpg` it, and verify the host
/// `/proc` shows zero survivors (no live pid, no zombie).
pub(super) async fn proot_killpg_probe(launcher: &ShellLauncher, workspace: &Path) -> StepOutcome {
    let mut child = match spawn_guest(launcher, workspace, "sleep 60").await {
        Ok(child) => child,
        Err(reason) => return StepOutcome::Fail(format!("cannot spawn guest sleep: {reason}")),
    };
    let Some(pid) = child.id() else {
        return StepOutcome::Fail("guest sleep spawned without a pid".to_owned());
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    if child.try_wait().ok().flatten().is_some() {
        return StepOutcome::Fail("guest sleep exited before killpg".to_owned());
    }
    kill_group(&mut child).await;
    let mut survivors = 1u32;
    for _ in 0..20 {
        if !pid_alive_non_zombie(pid as i32) {
            survivors = 0;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if survivors == 0 {
        StepOutcome::Pass("killpg(SIGKILL) left 0 survivors / 0 zombies".to_owned())
    } else {
        StepOutcome::Fail(format!("pid {pid} still present after killpg"))
    }
}

/// (b3) Twenty parallel guest `true` processes, sampled by the PPK
/// `/proc` scanner while they run (peak descendant count is reported;
/// the verdict rides the 20/20 exit codes).
pub(super) async fn proot_parallel_probe(
    launcher: &ShellLauncher,
    workspace: &Path,
) -> StepOutcome {
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let launcher = launcher.clone();
        let workspace = workspace.to_path_buf();
        set.spawn(async move {
            guest_exec(&launcher, &workspace, "true", Duration::from_secs(20)).await
        });
    }
    let mut scanner = ProcScanner::system();
    let mut peak = 0u32;
    let mut done = 0u32;
    while !set.is_empty() {
        tokio::select! {
            joined = set.join_next() => {
                if let Some(Ok(Ok((Some(0), _, _)))) = joined {
                    done += 1;
                }
            }
            () = tokio::time::sleep(Duration::from_millis(15)) => {
                let summary = summarize(scanner.scan(), daemon_pid());
                peak = peak.max(summary.descendants);
            }
        }
    }
    let detail = format!("{done}/20 parallel true exited 0; PPK peak descendants {peak}");
    if done == 20 {
        StepOutcome::Pass(detail)
    } else {
        StepOutcome::Fail(detail)
    }
}
