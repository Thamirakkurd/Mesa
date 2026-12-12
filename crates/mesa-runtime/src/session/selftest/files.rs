//! Files, scratch and port probes.

use super::*;

/// (e) Files/preview probes: scratch write via the Quick-Edit path, a
/// stale-mtime rejection, then the loopback-port detection against a
/// guest (or fallback host) listener. The scratch file is always
/// removed again, whatever the verdicts.
pub(super) async fn files_steps(ctx: &SelfTestContext) {
    run_step(
        &ctx.reporter,
        "files_scratch",
        Duration::from_secs(15),
        files_scratch_probe(ctx),
    )
    .await;
    run_step(
        &ctx.reporter,
        "files_preview_port",
        Duration::from_secs(20),
        preview_port_probe(ctx),
    )
    .await;
    cleanup_scratch(&ctx.project_id, &ctx.project_root);
}

/// (e1) Create → read → Quick-Edit save → external edit → stale save must
/// be refused, all through `files::tree` on a blocking thread.
pub(super) async fn files_scratch_probe(ctx: &SelfTestContext) -> StepOutcome {
    let project_id = ctx.project_id.clone();
    let root = ctx.project_root.clone();
    let joined = tokio::task::spawn_blocking(move || scratch_round_trip(&project_id, &root)).await;
    match joined {
        Ok(Ok(detail)) => StepOutcome::Pass(detail),
        Ok(Err(err)) => StepOutcome::Fail(err),
        Err(_) => StepOutcome::Fail("scratch probe task failed".to_owned()),
    }
}

/// Synchronous scratch round trip (see [`files_scratch_probe`]).
///
/// Deterministic via the Quick-Edit read path: create, open (capturing the
/// initial `mtime_ns` + `content_sha256` + size), save once through the
/// guarded path, then overwrite externally with distinct content/length —
/// all possibly inside one coarse filesystem timestamp tick — and assert
/// the stale expectation is *always* refused by fingerprint, while a save
/// after reloading the external content succeeds.
pub(super) fn scratch_round_trip(project_id: &str, root: &Path) -> Result<String, String> {
    let _created = tree::write_file(project_id, root, SCRATCH_REL, "mesa self-test\n", 0, "", 0)?;
    // Open through the real Quick-Edit read path so the fingerprint below is
    // exactly what the UI would capture (mtime + hash + size).
    let opened = tree::read_file(project_id, root, SCRATCH_REL)?;
    if opened.content_sha256.is_empty() {
        return Err("read path returned no content_sha256 fingerprint".to_owned());
    }
    let edited = tree::write_file(
        project_id,
        root,
        SCRATCH_REL,
        "mesa self-test (edited)\n",
        opened.mtime_ns,
        &opened.content_sha256,
        opened.size_bytes,
    )?;
    if edited.content_sha256.is_empty() || edited.content_sha256 == opened.content_sha256 {
        return Err("save did not rotate the content fingerprint".to_owned());
    }
    // External edit with distinct content and length. This may land in the
    // same coarse mtime tick as the saves above (the 4 ms on-device
    // failure), so detection must come from the fingerprint, not `mtime_ns`.
    let target = tree::safe_join(root, SCRATCH_REL)?;
    std::fs::write(&target, "external edit — longer than the stale draft\n")
        .map_err(|err| format!("cannot stage external edit: {err}"))?;
    match tree::write_file(
        project_id,
        root,
        SCRATCH_REL,
        "stale write\n",
        edited.mtime_ns,
        &edited.content_sha256,
        edited.size_bytes,
    ) {
        Ok(_) => Err("stale write was accepted".to_owned()),
        Err(err) if err.contains("changed on disk") => {
            // Reloading the external bytes captures the new fingerprint;
            // saving against it must succeed.
            let reloaded = tree::read_file(project_id, root, SCRATCH_REL)?;
            tree::write_file(
                project_id,
                root,
                SCRATCH_REL,
                "reloaded then saved\n",
                reloaded.mtime_ns,
                &reloaded.content_sha256,
                reloaded.size_bytes,
            )?;
            Ok(format!(
                "scratch saved via Quick-Edit path; stale fingerprint refused ({})",
                first_line(&err)
            ))
        }
        Err(err) => Err(format!("stale write refused for the wrong reason: {err}")),
    }
}

/// Remove the scratch file (best effort; already gone is fine).
pub(super) fn cleanup_scratch(project_id: &str, root: &Path) {
    let _ = project_id;
    if let Ok(target) = tree::safe_join(root, SCRATCH_REL) {
        let _ = std::fs::remove_file(target);
    }
}

/// (e2) Start a loopback listener — in the guest via `python3` when
/// present, otherwise a host `std` listener (PRoot shares the host
/// network namespace, so discovery is the same path) — and confirm
/// [`crate::files::discover_local_ports`] finds its port (direct table,
/// Shizuku own-uid table, or a hinted connect probe).
pub(super) async fn preview_port_probe(ctx: &SelfTestContext) -> StepOutcome {
    if let Some(launcher) = ctx.launcher.clone() {
        let workspace = ctx.shared.workspace_root();
        if let Some(detail) = guest_listener_probe(&launcher, &workspace, &ctx.pilot).await {
            return detail;
        }
    }
    host_listener_probe(&ctx.pilot).await
}

/// Verdict for one listener probe against a discovery result.
pub(super) fn port_outcome(
    port: u16,
    found: &crate::files::PortDiscovery,
    what: &str,
) -> StepOutcome {
    let text = format!("{what} on 127.0.0.1:{port}");
    if found.ports.contains(&port) {
        let hinted = if found.tier == crate::files::PortTier::ConnectProbe {
            " (hinted port)"
        } else {
            ""
        };
        StepOutcome::Pass(format!("{text}; found via {}{hinted}", found.describe()))
    } else {
        StepOutcome::Fail(format!(
            "{text}; NOT found (tier {}, ports {:?})",
            found.describe(),
            found.ports
        ))
    }
}

/// Guest `python3` listener on an ephemeral loopback port: read the
/// printed port, verify detection, then kill the group. `None` falls
/// back to the host listener (python3 absent or unparseable).
pub(super) async fn guest_listener_probe(
    launcher: &ShellLauncher,
    workspace: &Path,
    pilot: &Arc<PilotService>,
) -> Option<StepOutcome> {
    let script = concat!(
        "python3 -c 'import socket,time; s=socket.socket(); ",
        "s.bind((\"127.0.0.1\",0)); s.listen(1); ",
        "print(s.getsockname()[1], flush=True); time.sleep(30)'"
    );
    let mut child = spawn_guest(launcher, workspace, script).await.ok()?;
    let stdout = child.stdout.take()?;
    let mut lines = BufReader::new(stdout).lines();
    let port = match tokio::time::timeout(Duration::from_secs(6), lines.next_line()).await {
        Ok(Ok(Some(line))) => line.trim().parse::<u16>().ok(),
        _ => None,
    };
    let detail = match port {
        Some(port) => {
            let found = crate::files::discover_local_ports(Some(pilot), &[port]).await;
            Some(port_outcome(port, &found, "guest python3 listener"))
        }
        None => None,
    };
    kill_group(&mut child).await;
    detail
}

/// Host listener fallback: bind `127.0.0.1:0`, verify discovery finds it
/// (the listener stays bound until discovery finishes), then drop it.
pub(super) async fn host_listener_probe(pilot: &Arc<PilotService>) -> StepOutcome {
    match std::net::TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => {
            let port = listener
                .local_addr()
                .map(|addr| addr.port())
                .unwrap_or_default();
            let found = crate::files::discover_local_ports(Some(pilot), &[port]).await;
            port_outcome(
                port,
                &found,
                "loopback listener (host; same netns as guest)",
            )
        }
        Err(err) => StepOutcome::Fail(format!("cannot bind loopback listener: {err}")),
    }
}
