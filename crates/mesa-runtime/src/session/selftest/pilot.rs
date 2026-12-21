//! Pilot (Shizuku) probes.

use super::*;

/// (d) Background `mesa-pilot` suite. Without Shizuku it records one skip
/// (`Shizuku not connected`) instead of failing; with it, the sequence
/// mirrors the background self-test plus ui_snapshot, a 2 s burst,
/// watch_logs and the protected-package refusal. `return_to_mesa`
/// always runs last so the user is never stranded in Settings.
pub(super) async fn pilot_steps(ctx: &SelfTestContext) {
    if !ctx.pilot.status().state.connected() {
        run_step(
            &ctx.reporter,
            "pilot",
            Duration::from_secs(1),
            std::future::ready(StepOutcome::Skip("Shizuku not connected".to_owned())),
        )
        .await;
        return;
    }
    let reporter = &ctx.reporter;
    let call = ctx.pilot.begin_call();
    run_step(
        reporter,
        "pilot_fgs",
        Duration::from_secs(1),
        std::future::ready(if ctx.fgs_active {
            StepOutcome::Pass("foreground service on".to_owned())
        } else {
            StepOutcome::Fail("foreground service off".to_owned())
        }),
    )
    .await;
    run_step(reporter, "pilot_warmup", Duration::from_secs(15), async {
        match ctx.pilot.warm_up().await {
            Ok(2000) => StepOutcome::Pass("uid=2000".to_owned()),
            Ok(uid) => StepOutcome::Fail(format!("expected uid=2000, got uid={uid}")),
            Err(err) => StepOutcome::Fail(err),
        }
    })
    .await;
    run_step(
        reporter,
        "pilot_launch_settings",
        Duration::from_secs(8),
        pilot_command_text(
            &ctx.pilot,
            &call,
            crate::pilot::selftest::LAUNCH_SETTINGS_COMMAND,
        ),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    run_step(
        reporter,
        "pilot_screenshot",
        Duration::from_secs(20),
        pilot_screenshot(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_ui_snapshot",
        Duration::from_secs(15),
        pilot_ui_snapshot(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_burst",
        Duration::from_secs(30),
        pilot_burst(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_watch_logs",
        Duration::from_secs(20),
        pilot_watch_logs(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_protected_uninstall",
        Duration::from_secs(1),
        std::future::ready(protected_uninstall_probe()),
    )
    .await;
    run_step(reporter, "pilot_return", Duration::from_secs(10), async {
        match ctx
            .pilot
            .return_to_mesa(crate::pilot::AUTO_RETURN_TIMEOUT)
            .await
        {
            Ok(detail) => StepOutcome::Pass(first_line(&detail)),
            Err(err) => StepOutcome::Fail(err),
        }
    })
    .await;
}

/// Run one host command through the pilot lane and map its exit to a
/// step verdict (real stderr tail kept on failure).
pub(super) async fn pilot_command_text(
    service: &PilotService,
    call: &crate::pilot::PilotCall,
    command: &str,
) -> StepOutcome {
    match service
        .run_with_timeout(call, command, Duration::from_secs(5))
        .await
    {
        Ok(output) if output.ok() => {
            let text = output.combined();
            let text = text.trim();
            StepOutcome::Pass(if text.is_empty() {
                "exit 0".to_owned()
            } else {
                first_line(text)
            })
        }
        Ok(output) => StepOutcome::Fail(format!(
            "exit {}: {}",
            output.code,
            first_line(output.combined().trim())
        )),
        Err(err) => StepOutcome::Fail(err),
    }
}

/// Background screenshot: non-empty staged JPEG (size + dimensions).
pub(super) async fn pilot_screenshot(
    service: &PilotService,
    call: &crate::pilot::PilotCall,
) -> StepOutcome {
    service.begin_capture().await;
    let guard = service.capture_guard();
    let shot = vision::capture_screenshot(service, call, None, None, None).await;
    drop(guard);
    match shot {
        Ok(shot) => {
            let bytes = std::fs::metadata(&shot.staged_path)
                .map(|meta| meta.len())
                .unwrap_or(0);
            if bytes == 0 {
                StepOutcome::Fail("screencap produced an empty JPEG".to_owned())
            } else {
                StepOutcome::Pass(format!(
                    "{bytes} JPEG bytes ({}x{})",
                    shot.width, shot.height
                ))
            }
        }
        Err(err) => StepOutcome::Fail(err),
    }
}

/// Bounded `uiautomator dump`: pass when a hierarchy (or parsed elements)
/// comes back; the cached snapshot is refreshed for later pilot calls.
pub(super) async fn pilot_ui_snapshot(
    service: &PilotService,
    call: &crate::pilot::PilotCall,
) -> StepOutcome {
    if let Some(screen) = service.read_screen().await {
        let count = screen.elements.len();
        service.cache_snapshot(screen.elements);
        return StepOutcome::Pass(format!("{count} elements"));
    }
    match service
        .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, Duration::from_secs(10))
        .await
    {
        Ok(output) => {
            let xml = output.stdout_text();
            let elements = ui_tree::parse_ui_xml(&xml);
            if !elements.is_empty() {
                service.cache_snapshot(elements.clone());
                StepOutcome::Pass(format!("{} elements", elements.len()))
            } else if xml.contains("<hierarchy") {
                StepOutcome::Pass("hierarchy dumped (0 elements)".to_owned())
            } else {
                StepOutcome::Fail(format!(
                    "ui dump returned no hierarchy (exit {}): {}",
                    output.code,
                    first_line(output.combined().trim())
                ))
            }
        }
        Err(err) => StepOutcome::Fail(err),
    }
}

/// Two-second burst at 2 fps through the screencap fallback/video path.
pub(super) async fn pilot_burst(
    service: &PilotService,
    call: &crate::pilot::PilotCall,
) -> StepOutcome {
    let params = burst::BurstParams {
        duration_sec: 2.0,
        fps: 2.0,
        max_width: vision::DEFAULT_MAX_WIDTH,
        grid: true,
    };
    match burst::capture_burst(service, call, None, &params, &[]).await {
        Ok(result) if !result.images.is_empty() => StepOutcome::Pass(format!(
            "{} image(s); {}",
            result.images.len(),
            first_line(&result.text)
        )),
        Ok(_) => StepOutcome::Fail("burst produced no images".to_owned()),
        Err(err) => StepOutcome::Fail(err),
    }
}

/// `watch_logs` for Mesa's own package: resolve PIDs in Rust, then read
/// each PID's logcat (the 0-PID crash-buffer path is covered by unit
/// tests in `pilot::apps`).
pub(super) async fn pilot_watch_logs(
    service: &PilotService,
    call: &crate::pilot::PilotCall,
) -> StepOutcome {
    let package = service.app_id();
    let pidof = match apps::pidof_command(&package) {
        Ok(command) => command,
        Err(err) => return StepOutcome::Fail(err),
    };
    let output = match service.run(call, &pidof).await {
        Ok(output) => output,
        Err(err) => return StepOutcome::Fail(err),
    };
    let pids = apps::parse_pids(&output.stdout_text());
    let command = apps::watch_logs_command(&package, &pids, 50);
    match service.run(call, &command).await {
        Ok(output) if output.ok() => StepOutcome::Pass(format!(
            "{} log bytes across {} pid(s)",
            apps::log_output(&output).len(),
            pids.len()
        )),
        Ok(output) => StepOutcome::Fail(format!(
            "logcat exit {}: {}",
            output.code,
            first_line(apps::log_output(&output).trim())
        )),
        Err(err) => StepOutcome::Fail(err),
    }
}

/// The protected-package refusal must trigger locally, before any host
/// command is built or sent (builder + `pilot_safety` belt and braces).
pub(super) fn protected_uninstall_probe() -> StepOutcome {
    let reason = mesa_core::pilot_safety::protected_reason(PROTECTED_PACKAGE);
    let refused = apps::uninstall_command(PROTECTED_PACKAGE);
    match (reason, refused) {
        (Some(reason), Err(err)) if err.contains("refused") => StepOutcome::Pass(format!(
            "uninstall of {PROTECTED_PACKAGE} refused ({reason}); no host call made"
        )),
        (reason, refused) => StepOutcome::Fail(format!(
            "expected refusal, got reason={reason:?} result={refused:?}"
        )),
    }
}
