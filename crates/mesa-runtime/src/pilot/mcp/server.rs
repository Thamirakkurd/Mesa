//! The `PilotServer` JSON-RPC loop and tool dispatch.

use super::*;

/// MCP `initialize` result.
pub(super) fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": "Mesa's Android control plane. The phone acts in milliseconds and \
                         your own turns take seconds, so do as much as you can in each call: \
                         run_actions opens an app, waits for a label, taps by visible text, \
                         types and draws, and screenshot_after shows the end. Use show_text for a phrase \
                         the user should say aloud. Look first with \
                         ui_snapshot or screenshot only when you do not know the screen. To \
                         draw a picture give draw_path a small svg and a box. For builds use \
                         the closed-loop CI tools instead of local JDK/Android SDK installs.",
    })
}

pub(super) fn success_response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub(super) fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message},
    })
}

pub(super) fn invalid_request(id: Value) -> Value {
    error_response(id, INVALID_REQUEST, "Invalid Request")
}

/// Settle delay before `launch_app`'s optional after-verify capture: a cold
/// launch needs a moment to draw its first frame.
const LAUNCH_SETTLE_MS: u32 = 1_500;

/// One-line before/after verdict for `verify_after: "diff"`.
fn screen_diff_verdict(before: &[u8], after: &[u8]) -> String {
    if before.is_empty() || after.is_empty() || before.len() != after.len() {
        return "screen diff unavailable".to_owned();
    }
    let mean = burst::mean_abs_diff(before, after);
    if mean < burst::DEFAULT_DEDUP_THRESHOLD {
        "screen changed 0% (nothing visibly changed; the action had no effect)".to_owned()
    } else {
        format!("screen changed ({mean:.1} of 255 average pixel difference)")
    }
}

/// Required signed integer argument.
pub(super) fn required_i32(args: &Value, key: &str) -> Result<i32, String> {
    optional_i32(args, key).ok_or_else(|| format!("missing required integer argument: {key}"))
}

/// Optional boolean argument.
pub(super) fn optional_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

impl PilotServer {
    /// Server exposing every built-in tool.
    pub fn new(service: Arc<PilotService>) -> Self {
        Self {
            service,
            tools: builtin_tool_specs(),
            guest_workspace: None,
            gen_tag: None,
            scope: CallScope::Direct,
        }
    }

    /// Attach the active guest workspace used for burst `ffmpeg` extraction.
    pub fn with_guest_workspace(mut self, workspace: Option<ToolWorkspace>) -> Self {
        self.guest_workspace = workspace;
        self
    }

    /// Tag left-Mesa records with the owning generation so only that
    /// turn's finalize auto-returns (harness turns).
    pub fn with_gen_tag(mut self, tag: Option<&str>) -> Self {
        self.gen_tag = tag.map(str::to_owned);
        self
    }

    /// Bind this server to the API request that owns its calls. The request
    /// is stopped for good by a user Stop, and its left-Mesa records use the
    /// owner's tag.
    pub fn with_owner(mut self, owner: PilotOwner) -> Self {
        self.gen_tag = Some(owner.tag().to_owned());
        self.scope = CallScope::Request(owner);
        self
    }

    /// Bind this server to one loopback bridge connection. A user Stop kills
    /// every lease minted before it; the bridge stays blocked until re-armed.
    pub fn with_bridge_lease(mut self, lease: BridgeLease) -> Self {
        self.scope = CallScope::Bridge(lease);
        self
    }

    /// Registered tool contracts.
    pub fn tools(&self) -> &[ToolSpec] {
        &self.tools
    }

    /// Handle one newline-delimited JSON-RPC message.
    ///
    /// Returns `None` for notifications, which never receive a response.
    pub async fn handle_line(&self, line: &str) -> Option<String> {
        let request: Value = match serde_json::from_str(line.trim()) {
            Ok(value) => value,
            Err(_) => {
                let error = error_response(Value::Null, PARSE_ERROR, "Parse error");
                return Some(error.to_string());
            }
        };
        self.handle_value(request).await
    }

    pub(super) async fn handle_value(&self, request: Value) -> Option<String> {
        let id = request.get("id").cloned();
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if method.is_empty() {
            return id.map(|id| invalid_request(id).to_string());
        }
        if method.starts_with("notifications/") || id.is_none() {
            return None;
        }
        let id = id?;
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let response = match method.as_str() {
            "initialize" => success_response(id, initialize_result()),
            "ping" => success_response(id, json!({})),
            "tools/list" => success_response(id, json!({"tools": self.tools_json()})),
            "tools/call" => self.call_tool_request(id, &params).await,
            other => error_response(id, METHOD_NOT_FOUND, &format!("Unknown method: {other}")),
        };
        Some(response.to_string())
    }

    /// MCP `tools/list` payload.
    pub(super) fn tools_json(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|spec| {
                json!({
                    "name": spec.name,
                    "description": spec.description,
                    "inputSchema": spec.input_schema,
                })
            })
            .collect()
    }

    /// Validate and dispatch one `tools/call`.
    pub(super) async fn call_tool_request(&self, id: Value, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() {
            return error_response(id, INVALID_PARAMS, "Missing tool name");
        }
        if !self.tools.iter().any(|spec| spec.name == name) {
            return error_response(id, INVALID_PARAMS, &format!("Unknown tool: {name}"));
        }
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        // Admission comes first: a stopped request is refused before this
        // call is marked as leaving Mesa, announced, or sent anywhere.
        let call = match self.service.admit(&self.scope) {
            Ok(call) => call,
            Err(text) => return success_response(id, ToolOutcome::error(text).to_json()),
        };
        // Live user progress: the session forwards this to the Android 16
        // Live Update notification (and the optional overlay pill), and
        // records whether this tool leaves Mesa so the finished turn can
        // bring the user back automatically.
        let app_id = self.service.app_id();
        if crate::pilot::leaves_mesa(name, &arguments, &app_id) {
            self.service
                .mark_left_mesa_for_call(&call, self.gen_tag.as_deref());
        }
        self.service.emit_call_status(
            &call,
            crate::pilot::PilotStatusUpdate::active(crate::pilot::step_label(name, &arguments)),
        );
        let outcome = self.dispatch(name, &arguments, &call).await;
        if name == "return_to_mesa" && !outcome.is_error {
            // The agent already came back; the turn finalize must not
            // run the return command a second time.
            self.service.clear_left_mesa_for(self.gen_tag.as_deref());
        }
        success_response(id, outcome.to_json())
    }

    /// Route a tool name to its group implementation.
    pub(super) async fn dispatch(&self, name: &str, args: &Value, call: &PilotCall) -> ToolOutcome {
        if matches!(name, "tap" | "swipe" | "draw_path" | "screenshot")
            || (name == "run_actions" && !prompt::display_only_batch(args))
        {
            self.service.wake_driver(call).await;
        }
        let result = match name {
            "install_apk" | "launch_app" | "force_stop" | "uninstall_app" | "list_packages"
            | "watch_logs" => self.call_app_tool(name, args, call).await,
            "ui_snapshot" | "screenshot" | "capture_burst" | "wait_for_stable" => {
                self.call_vision_tool(name, args, call).await
            }
            "show_text" => match prompt::Prompt::parse(args) {
                Ok(text) => text.show(call).await.map(ToolOutcome::text),
                Err(err) => Err(err),
            },
            "run_actions" => self.run_actions_tool(args, call).await,
            "measure_smoothness" => self.measure_smoothness_tool(args, call).await,
            "get_current_activity" | "wait_for_ui" | "return_to_mesa" => {
                self.call_nav_tool(name, args, call).await
            }
            "ci_trigger_or_watch" | "ci_create_release" | "ci_download_and_install_apk" => {
                self.call_ci_tool(name, args, call).await
            }
            _ => self.call_input_tool(name, args, call).await,
        };
        match result {
            Ok(outcome) => outcome,
            Err(err) if name == "wait_for_ui" || self.waited_for_label(name, args) => {
                self.failure(err, args, call).await
            }
            Err(err) => ToolOutcome::error(err),
        }
    }

    /// Whether this call looks for a label by itself.
    fn waited_for_label(&self, name: &str, args: &Value) -> bool {
        matches!(name, "tap" | "long_press") && optional_str(args, "text").is_some()
    }

    /// A failure together with what is on the screen, so that the next call can already be
    /// the right one. Without a picture (a stop, a locked app) only the reason is told.
    async fn failure(&self, reason: String, args: &Value, call: &PilotCall) -> ToolOutcome {
        if call.is_cancelled() {
            return ToolOutcome::error(reason);
        }
        let shot = async {
            let _guard = self.service.begin_capture_for(call).await?;
            let width = optional_u32(args, "max_width").unwrap_or(FAILURE_WIDTH);
            vision::capture_screenshot_opts(
                &self.service,
                call,
                optional_u32(args, "display_id"),
                Some(vision::screenshot_width(Some(width), false)),
                None,
                false,
            )
            .await
        };
        match shot.await {
            Ok(shot) => {
                self.service.remember_screen_geometry(shot.geometry());
                let text = format!("{reason}\nthe screen now: {}", shot.describe());
                ToolOutcome {
                    is_error: true,
                    ..ToolOutcome::image(shot.mime_type, shot.base64, text)
                }
            }
            Err(_) => ToolOutcome::error(reason),
        }
    }

    /// Build, install and log tools.
    pub(super) async fn call_app_tool(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        let text = match name {
            "install_apk" => self.install_apk_tool(args, call).await?,
            "launch_app" => {
                let package = required_str(args, "package")?;
                let activity = optional_str(args, "activity");
                let command = apps::launch_app_command(
                    &package,
                    activity.as_deref(),
                    optional_u32(args, "display_id"),
                )?;
                // Warm the persistent shell explicitly while Mesa is still
                // foregrounded: launching backgrounds Mesa, and every later
                // command must reuse the already-connected shell (zero new
                // Binder handshakes in the background). Best-effort — the
                // launch command itself still runs when warming fails, unless
                // user Stop cancelled the call during warm-up.
                match self.service.warm_up_for(call).await {
                    Ok(_) => {}
                    Err(_) if call.is_cancelled() => return Err(rish::CANCELLED.to_owned()),
                    Err(err) => {
                        log::warn!("mesa-pilot warm-up before launch_app failed: {err}");
                    }
                }
                call.ensure_live()?;
                // Optional after-verify (snapshot/screenshot/diff) happens with
                // the pill hidden, exactly like a standalone capture; a cold
                // launch needs longer to draw its first frame.
                let after_verify = optional_bool(args, "screenshot_after").unwrap_or(false)
                    || optional_bool(args, "snapshot_after").unwrap_or(false)
                    || optional_str(args, "verify_after").as_deref() == Some("diff");
                let guard = if after_verify {
                    Some(self.service.begin_capture_for(call).await?)
                } else {
                    None
                };
                // Preserve the user's pre-Pilot rotation lock: snapshot
                // now (while still foregrounded), restore on return.
                self.service.capture_rotation_for(call).await?;
                let output = self.service.run(call, &command).await?;
                if output.code != 0 || apps::launch_output_failed(&output.combined()) {
                    return Err(render_output(&output));
                }
                let outcome = self
                    .finish_after(render_output(&output), args, call, LAUNCH_SETTLE_MS, None)
                    .await;
                drop(guard);
                return outcome;
            }
            "force_stop" => {
                let command = required_str(args, "package")
                    .and_then(|package| apps::force_stop_command(&package));
                self.command_text(call, command).await?
            }
            "uninstall_app" => {
                let package = required_str(args, "package")?;
                let package = package.trim();
                // Refuse protected packages before any host call; the
                // command builder repeats the check as defence in depth.
                if let Some(reason) = mesa_core::pilot_safety::protected_reason(package) {
                    return Err(format!("refused: {package} is protected ({reason})"));
                }
                let command = apps::uninstall_command(package);
                self.command_text(call, command).await?
            }
            "list_packages" => {
                let filter = optional_str(args, "filter");
                let output = self.service.run(call, "pm list packages").await?;
                let packages = apps::parse_packages(&output.stdout_text(), filter.as_deref());
                if packages.is_empty() {
                    "no packages matched".to_owned()
                } else {
                    packages.join("\n")
                }
            }
            "watch_logs" => {
                let package = required_str(args, "package")?;
                let lines = optional_u32(args, "lines")
                    .map_or(apps::DEFAULT_LOG_LINES, |lines| lines as usize);
                // Resolve the package's pids in Rust first (one, several, or zero when it
                // already crashed), then build the bounded logcat read for exactly those
                // pids. Building the pidof command also validates the package.
                let pidof = apps::pidof_command(&package)?;
                let pid_output = self.service.run(call, &pidof).await?;
                let pids = apps::parse_pids(&pid_output.stdout_text());
                let log = if optional_bool(args, "crash_only").unwrap_or(false) {
                    None
                } else {
                    let command = apps::watch_logs_command(&package, &pids, lines);
                    Some(self.service.run(call, &command).await?)
                };
                let crashes = self.service.run(call, apps::CRASHES_COMMAND).await?;
                apps::log_report(log.as_ref(), &crashes, &package, &pids, lines)
            }
            other => return Err(format!("unknown app tool: {other}")),
        };
        Ok(ToolOutcome::text(text))
    }

    /// Stream an APK from the Mesa host into `pm install` over `rish` stdin.
    ///
    /// The guest path is translated to its host path, the bytes are read here
    /// (bounded), and `pm` only ever sees the shell-owned staging path. The
    /// installed version is then verified with `dumpsys package` when the
    /// package can be determined. On `INSTALL_FAILED_UPDATE_INCOMPATIBLE`
    /// with `replace_on_signature_mismatch=true`, the conflicting package
    /// (protected packages refused) is uninstalled and the install retried
    /// once against the same staging path.
    pub(super) async fn install_apk_tool(
        &self,
        args: &Value,
        call: &PilotCall,
    ) -> Result<String, String> {
        let raw_path = required_str(args, "path")?;
        let guest_path = apps::validate_apk_path(&raw_path)?;
        let host_path = paths::guest_to_host(self.service.data_dir(), guest_path)?;
        // An agent could plant a link here that leads to Mesa's own private files.
        paths::verify_confined(self.service.data_dir(), &host_path)?;
        let metadata = tokio::fs::metadata(&host_path)
            .await
            .map_err(|err| format!("cannot read APK {}: {err}", host_path.display()))?;
        if metadata.len() > apps::MAX_APK_BYTES {
            return Err(format!(
                "APK {} exceeds the 512 MiB mesa-pilot install limit",
                host_path.display()
            ));
        }
        let bytes = tokio::fs::read(&host_path)
            .await
            .map_err(|err| format!("cannot read APK {}: {err}", host_path.display()))?;
        if bytes.len() as u64 > apps::MAX_APK_BYTES {
            return Err(format!(
                "APK {} exceeds the 512 MiB mesa-pilot install limit",
                host_path.display()
            ));
        }
        let replace = optional_bool(args, "replace_on_signature_mismatch").unwrap_or(false);
        // A signature-mismatch retry re-streams the same bytes to the same
        // staging path, so keep a second copy when replace is on.
        let retry_bytes = replace.then(|| bytes.clone());
        let mut output = self
            .service
            .run_stdin(
                call,
                &apps::install_apk_stdin_command(),
                bytes,
                rish::INSTALL_TIMEOUT,
            )
            .await?;
        let mut replaced: Option<String> = None;
        if !output.ok() && replace && apps::is_update_incompatible(&output.combined()) {
            let conflicting = optional_str(args, "package")
                .map(|package| package.trim().to_owned())
                .filter(|package| !package.is_empty())
                .or_else(|| apps::parse_incompatible_package(&output.combined()));
            let Some(pkg) = conflicting else {
                return Err(format!(
                    "install_apk failed\n{}\nsignature mismatch, but the conflicting \
                     package could not be determined; pass package=... to retry",
                    render_output(&output)
                ));
            };
            if let Some(reason) = mesa_core::pilot_safety::protected_reason(&pkg) {
                return Err(format!(
                    "refused: {pkg} is protected ({reason})\ninstall_apk failed\n{}",
                    render_output(&output)
                ));
            }
            let uninstall = apps::uninstall_command(&pkg)?;
            call.ensure_live()?;
            let uninstall_output = self.service.run(call, &uninstall).await?;
            if !uninstall_output.ok() {
                return Err(format!(
                    "install_apk failed: could not uninstall conflicting package {pkg}\n{}",
                    render_output(&uninstall_output)
                ));
            }
            call.ensure_live()?;
            match retry_bytes {
                Some(retry) => {
                    output = self
                        .service
                        .run_stdin(
                            call,
                            &apps::install_apk_stdin_command(),
                            retry,
                            rish::INSTALL_TIMEOUT,
                        )
                        .await?;
                }
                None => return Err("install_apk retry lost its APK bytes".to_owned()),
            }
            replaced = Some(pkg);
        }
        let mut text = render_output(&output);
        if !output.ok() {
            // A failed install must not "verify" a pre-existing version:
            // dumpsys would happily report the old build as installed.
            let mut failed = format!("install_apk failed\n{text}");
            if !replace && apps::is_update_incompatible(&output.combined()) {
                failed.push_str(
                    "\nretry with replace_on_signature_mismatch=true or call uninstall_app",
                );
            }
            return Err(failed);
        }
        if let Some(pkg) = &replaced {
            text =
                format!("replaced {pkg} (signature mismatch): uninstalled and reinstalled\n{text}");
        }
        let package = apps::parse_installed_package(
            &output.combined(),
            optional_str(args, "package").as_deref(),
        );
        match package {
            Some(package) => {
                self.append_installed_version(call, &package, &mut text)
                    .await
            }
            None => text.push_str(
                "\ninstalled package unknown; pass package=... to verify \
                     versionName/versionCode",
            ),
        }
        Ok(text)
    }

    /// Append `versionName`/`versionCode` lines for `package` to `text`.
    pub(super) async fn append_installed_version(
        &self,
        call: &PilotCall,
        package: &str,
        text: &mut String,
    ) {
        let command = match apps::dumpsys_package_command(package) {
            Ok(command) => command,
            Err(err) => {
                text.push_str(&format!("\n{err}"));
                return;
            }
        };
        match self
            .service
            .run_with_timeout(call, &command, rish::CAPTURE_TIMEOUT)
            .await
        {
            Ok(verify) => {
                let raw = verify.stdout_text();
                if let Some((version_name, version_code)) = apps::parse_dumpsys_version(&raw) {
                    text.push_str(&format!(
                        "\nversionName={version_name}\nversionCode={version_code}"
                    ));
                } else if !raw.trim().is_empty() {
                    text.push_str(&format!("\n{}", raw.trim()));
                }
            }
            Err(err) => {
                text.push_str(&format!("\ndumpsys package {package} failed: {err}"));
            }
        }
    }

    /// Navigation tools: current activity, wait-for-UI and return-to-Mesa.
    pub(super) async fn call_nav_tool(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        match name {
            "get_current_activity" => {
                let output = self
                    .service
                    .run(call, apps::CURRENT_ACTIVITY_COMMAND)
                    .await?;
                match apps::parse_resumed_activity(&output.stdout_text()) {
                    Some(activity) => Ok(ToolOutcome::text(activity)),
                    None => Err(format!(
                        "could not determine current activity (exit {})\n{}",
                        output.code,
                        apps::bounded_log(output.combined().trim(), 4000)
                    )),
                }
            }
            "return_to_mesa" => {
                // Priority path: even with a stuck call holding the
                // serialized slot, this cancels the holder and still gets
                // Mesa back, while honoring this request's own Stop token.
                let text = self
                    .service
                    .return_to_mesa_for_call(call, rish::CAPTURE_TIMEOUT)
                    .await?;
                Ok(ToolOutcome::text(text))
            }
            "wait_for_ui" => {
                let needle = required_str(args, "text_or_id")?;
                let timeout_sec = optional_u32(args, "timeout_sec")
                    .unwrap_or(DEFAULT_WAIT_TIMEOUT_SEC)
                    .clamp(1, 30);
                let deadline = Instant::now() + Duration::from_secs(u64::from(timeout_sec));
                loop {
                    // Bound each dump by the remaining wait so `rish`
                    // latency cannot overrun `timeout_sec` by a full dump.
                    // An unavailable dump (animations starving
                    // `uiautomator` idle, exit 124 / command timeout)
                    // counts as "not yet visible" and polling continues
                    // until the deadline instead of erroring early.
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    self.service.refuse_locked(call, None).await?;
                    let dump = async {
                        if let Some(screen) = self.service.read_screen().await {
                            return Ok(screen.elements);
                        }
                        match self
                            .service
                            .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, remaining)
                            .await
                        {
                            Ok(output) => {
                                let xml = output.stdout_text();
                                Ok(if ui_dump_unavailable(output.code, &xml) {
                                    Vec::new()
                                } else {
                                    ui_tree::parse_ui_xml(&xml)
                                })
                            }
                            Err(err) if is_pilot_command_timeout(&err) => Ok(Vec::new()),
                            Err(err) => Err(err),
                        }
                    };
                    let elements = dump.await?;
                    if let Some(element) = ui_tree::find_element(&elements, &needle) {
                        let line = ui_tree::render_element(element);
                        self.service.cache_snapshot(elements);
                        return Ok(ToolOutcome::text(format!("found '{needle}':\n{line}")));
                    }
                    if Instant::now() >= deadline {
                        let hint = if elements.iter().any(ui_tree::is_web_page) {
                            "; words inside of a web page can be hidden from this tool: \
                             wait for something around the page, or tap by x and y"
                        } else {
                            ""
                        };
                        return Err(format!(
                            "timed out after {timeout_sec}s waiting for UI element \
                             matching '{needle}'{hint}"
                        ));
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let poll = self.poll_interval().min(remaining);
                    tokio::select! {
                        biased;
                        _ = call.token.cancelled() => {
                            return Err(rish::CANCELLED.to_owned());
                        }
                        _ = tokio::time::sleep(poll) => {}
                    }
                }
            }
            other => Err(format!("unknown nav tool: {other}")),
        }
    }

    /// Closed-loop GitHub CI tools (HTTP leg lives in `ci_tools`).
    pub(super) async fn call_ci_tool(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        match name {
            "ci_trigger_or_watch" => {
                let text = ci_tools::trigger_or_watch(
                    &self.service,
                    self.guest_workspace.as_ref(),
                    args,
                    call,
                )
                .await?;
                Ok(ToolOutcome::text(text))
            }
            "ci_create_release" => {
                let text =
                    ci_tools::create_release(&self.service, self.guest_workspace.as_ref(), args)
                        .await?;
                Ok(ToolOutcome::text(text))
            }
            "ci_download_and_install_apk" => self.download_and_install_tool(args, call).await,
            other => Err(format!("unknown ci tool: {other}")),
        }
    }

    /// Download a run/release APK, then install it through the regular
    /// stdin-streamed `install_apk` path (guest path `/workspace/.mesa/apks/`).
    pub(super) async fn download_and_install_tool(
        &self,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        let host_path = ci_tools::download_apk_to_workspace(
            &self.service,
            self.guest_workspace.as_ref(),
            args,
            call,
        )
        .await?;
        let file_name = host_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "downloaded APK has no file name".to_owned())?;
        let guest_path = format!("/workspace/.mesa/apks/{file_name}");
        // The download can outlast a Stop: the install leg must not start.
        call.ensure_live()?;
        self.service.emit_call_status(
            call,
            crate::pilot::PilotStatusUpdate::active(crate::pilot::step_label(
                "install_apk",
                &json!({}),
            )),
        );
        // The install leg installs a foreign APK just like a direct call.
        self.service
            .mark_left_mesa_for_call(call, self.gen_tag.as_deref());
        let mut install_args = json!({ "path": guest_path });
        if let Some(replace) = optional_bool(args, "replace_on_signature_mismatch") {
            install_args["replace_on_signature_mismatch"] = json!(replace);
        }
        if let Some(package) = optional_str(args, "package") {
            install_args["package"] = json!(package);
        }
        let install_text = self.install_apk_tool(&install_args, call).await?;
        Ok(ToolOutcome::text(format!(
            "downloaded to {guest_path}\n{install_text}"
        )))
    }

    /// UI tree and vision tools.
    pub(super) async fn call_vision_tool(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        match name {
            "ui_snapshot" => self.ui_snapshot_tool(call).await,
            "screenshot" => {
                let quality = optional_u32(args, "quality").map(|value| value.clamp(40, 90) as u8);
                // The overlay pill must never appear in the captured frame:
                // hide it and let the hide land before `screencap` runs.
                // The capture itself rides the serialized service lock.
                // The guard is created inside `begin_capture_for` so a
                // cancelled or timed-out capture stays safe.
                let _guard = self.service.begin_capture_for(call).await?;
                let grid = optional_bool(args, "grid").unwrap_or(false);
                let shot = vision::capture_screenshot_opts(
                    &self.service,
                    call,
                    optional_u32(args, "display_id"),
                    Some(vision::screenshot_width(
                        optional_u32(args, "max_width"),
                        optional_bool(args, "high_res").unwrap_or(false),
                    )),
                    quality,
                    grid,
                )
                .await?;
                self.service.remember_screen_geometry(shot.geometry());
                let mut text = shot.describe();
                if grid {
                    text.push_str(&format!(
                        "\ngrid: a line every {} device px, labelled in device pixels \
                         (tap those numbers directly, without from_screenshot)",
                        vision::grid_step(shot.screen_width)
                    ));
                }
                Ok(ToolOutcome::image(shot.mime_type, shot.base64, text))
            }
            "capture_burst" => {
                let params = burst::burst_params(args)?;
                let elements = self.service.cached_snapshot().unwrap_or_default();
                let trigger = burst::trigger_commands(args, &elements, None)?;
                let result = burst::capture_burst(
                    &self.service,
                    call,
                    self.guest_workspace.as_ref(),
                    &params,
                    &trigger,
                )
                .await?;
                Ok(ToolOutcome::with_images(result.images, result.text))
            }
            "wait_for_stable" => self.wait_for_stable_tool(args, call).await,
            other => Err(format!("unknown vision tool: {other}")),
        }
    }

    /// Dump and parse the current UI hierarchy, retrying once after 250ms
    /// when a bare `WebView` signals Chromium's lazy AXTree is still waking.
    async fn ui_snapshot_tool(&self, call: &PilotCall) -> Result<ToolOutcome, String> {
        Ok(ToolOutcome::text(self.snapshot_text(call).await?))
    }

    /// The `ui_snapshot` result text (an unavailable dump is a notice, not
    /// an error); a successful dump also refreshes the cached refs.
    async fn snapshot_text(&self, call: &PilotCall) -> Result<String, String> {
        // Bounded host-side at 10s over the device-side `timeout 6` dump: an
        // app whose animations keep `uiautomator` from reaching idle yields
        // exit 124 (or a command-timeout error), which is a non-fatal notice —
        // the cached snapshot is kept and inspection continues via
        // screenshot/capture_burst.
        self.service.refuse_locked(call, None).await?;
        if let Some(screen) = self.service.read_screen().await {
            let size = Some((screen.width, screen.height));
            return Ok(self.keep_snapshot(screen.elements, size));
        }
        let started = Instant::now();
        let output = match self
            .service
            .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, UI_SNAPSHOT_TIMEOUT)
            .await
        {
            Ok(output) => output,
            Err(err) if is_pilot_command_timeout(&err) => {
                return Ok(ui_dump_unavailable_notice(124, elapsed_ms(started)));
            }
            Err(err) => return Err(err),
        };
        let xml = output.stdout_text();
        if ui_dump_unavailable(output.code, &xml) {
            return Ok(ui_dump_notice(
                output.code,
                elapsed_ms(started),
                &output.combined(),
            ));
        }
        let mut elements = ui_tree::parse_ui_xml(&xml);
        if ui_tree::is_bare_webview_snapshot(&elements) {
            tokio::select! {
                biased;
                _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
            match self
                .service
                .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, UI_SNAPSHOT_TIMEOUT)
                .await
            {
                Ok(retry_output) => {
                    let retry_xml = retry_output.stdout_text();
                    if !ui_dump_unavailable(retry_output.code, &retry_xml) {
                        let retried = ui_tree::parse_ui_xml(&retry_xml);
                        if !retried.is_empty() {
                            elements = retried;
                        }
                    }
                }
                Err(err) if call.token.is_cancelled() => return Err(err),
                Err(_) => {}
            }
        }
        if elements.is_empty() {
            let detail = apps::bounded_log(output.combined().trim(), 4000);
            return Ok(format!("no elements (exit {})\n{detail}", output.code));
        }
        Ok(self.keep_snapshot(elements, ui_tree::screen_size(&xml)))
    }

    /// Remember a snapshot, so that its refs can be used, and describe it.
    fn keep_snapshot(&self, elements: Vec<ui_tree::UiElement>, size: Option<(i32, i32)>) -> String {
        let rendered = ui_tree::render_snapshot(&elements);
        let interactive = elements.iter().filter(|el| el.is_interactive()).count();
        let screen = match size {
            Some((width, height)) => format!("; screen {width}x{height} device px"),
            None => String::new(),
        };
        let text = format!(
            "{} elements ({interactive} interactive; 'text' = visible label{screen})\n{}",
            elements.len(),
            apps::bounded_log(&rendered, MAX_SNAPSHOT_BYTES)
        );
        self.service.cache_snapshot(elements);
        text
    }

    /// Input tools, with optional act+verify `screenshot_after` /
    /// `snapshot_after`.
    pub(super) async fn call_input_tool(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        let shot_after = optional_bool(args, "screenshot_after").unwrap_or(false);
        let verify_diff = optional_str(args, "verify_after").as_deref() == Some("diff");
        // Positional input must never land on the overlay pill (its Stop /
        // Mesa buttons sit over app toolbars): hide it for the injection and
        // restore it on drop, exactly like a capture. A follow-up screenshot
        // or diff capture needs it hidden as well.
        let _guard = if name == "press_key" && !shot_after && !verify_diff {
            None
        } else {
            Some(self.service.begin_capture_for(call).await?)
        };
        let display_id = optional_u32(args, "display_id");
        let before = if verify_diff {
            Some(vision::capture_thumbnail(&self.service, call, display_id).await?)
        } else {
            None
        };
        let lines = self.run_input_action(name, args, call).await?;
        self.finish_after(
            lines.join("\n"),
            args,
            call,
            DEFAULT_SETTLE_MS,
            before.as_deref(),
        )
        .await
    }

    /// Run one input action's command sequence, stopping at the first
    /// failed command (non-zero exit, `Error:` / exception output) so a
    /// broken step can never be reported as success — e.g. a clipboard
    /// write that did not stick never reaches the PASTE key.
    async fn run_input_action(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<Vec<String>, String> {
        let display_id = optional_u32(args, "display_id");
        let leaves = name == "press_key"
            && optional_str(args, "key").is_some_and(|key| crate::pilot::locks::is_leaving(&key));
        if !leaves {
            self.service.refuse_locked(call, display_id).await?;
        }
        if name == "draw_path" {
            if let Some(drawn) = self.draw(args, call, display_id).await? {
                return Ok(vec![drawn]);
            }
        }
        let resolved = self.resolve_text_target(name, args, call).await?;
        // Use the already connected Shizuku driver. The shell remains the path
        // for unsupported durations or when the driver is not available.
        let gesture = match name {
            "tap" => Some(reaction::Gesture::Tap(self.target_point(&resolved)?)),
            "swipe" => {
                let point =
                    |x, y| self.screen_point(args, required_i32(args, x)?, required_i32(args, y)?);
                Some(reaction::Gesture::Swipe(
                    point("x1", "y1")?,
                    point("x2", "y2")?,
                    optional_u32(args, "duration_ms"),
                ))
            }
            _ => None,
        };
        let commands = if let Some(gesture) = gesture {
            let command = gesture.command(display_id);
            if gesture.direct() && self.service.driver().is_connected() {
                let _slot = self.service.lock_shell(call).await?;
                if let Some(hands) = self
                    .service
                    .hands_on(display_id)
                    .filter(|h| h.has_shizuku())
                {
                    // Never replay a gesture after a lost or refused answer.
                    let start = Instant::now();
                    gesture.send(&hands, display_id, call).await?;
                    return Ok(vec![format!(
                        "{command} -> driver ({} ms)",
                        start.elapsed().as_millis()
                    )]);
                }
            }
            vec![command]
        } else {
            self.input_commands(name, &resolved, display_id)?
        };
        let mut lines: Vec<String> = Vec::new();
        for (index, command) in commands.iter().enumerate() {
            let result = self.run_input_command(call, command).await?;
            let shown = if name == "draw_path" {
                let points = command.matches("motionevent").count().saturating_sub(1);
                format!("stroke {} ({points} points)", index + 1)
            } else {
                clip_command(command)
            };
            lines.push(describe(&shown, &result));
            if input::input_failed(&result) {
                let skipped = commands.len() - index - 1;
                let note = if skipped > 0 {
                    format!("; {skipped} later command(s) were not run")
                } else {
                    String::new()
                };
                let hint = input_failure_hint(name, &result);
                return Err(format!("{name} failed{note}\n{}{hint}", lines.join("\n")));
            }
        }
        Ok(lines)
    }

    /// Run one input command, giving long strokes / key runs more time.
    async fn run_input_command(
        &self,
        call: &PilotCall,
        command: &str,
    ) -> Result<RishOutput, String> {
        let timeout = input_timeout(command);
        if timeout > rish::RISH_TIMEOUT {
            self.service.run_with_timeout(call, command, timeout).await
        } else {
            self.service.run(call, command).await
        }
    }

    /// The lines of a `draw_path` call, in pixels of the screen.
    fn strokes(&self, args: &Value) -> Result<Vec<Vec<(i32, i32)>>, String> {
        if let Some(svg) = optional_str(args, "svg") {
            let [from, to] = input::parse_box(args)?;
            return svg::strokes(
                &svg,
                self.screen_point(args, from.0, from.1)?,
                self.screen_point(args, to.0, to.1)?,
            );
        }
        let place = |stroke: &Vec<(i32, i32)>| {
            let points = stroke.iter().map(|(x, y)| self.screen_point(args, *x, *y));
            points.collect::<Result<Vec<_>, String>>()
        };
        input::parse_strokes(args)?.iter().map(place).collect()
    }

    /// Draw with the driver, each line in one go. `None` when it is not there.
    async fn draw(
        &self,
        args: &Value,
        call: &PilotCall,
        display: Option<u32>,
    ) -> Result<Option<String>, String> {
        let strokes = self.strokes(args)?;
        if !self.service.driver().is_connected() {
            return Ok(None);
        }
        let _slot = self.service.lock_shell(call).await?;
        let hands = self.service.hands_on(display);
        let Some(hands) = hands.filter(|hands| hands.has_shizuku()) else {
            return Ok(None);
        };
        let speed = args.get("speed").and_then(Value::as_f64);
        let start = Instant::now();
        for (index, stroke) in strokes.iter().enumerate() {
            call.ensure_live()?;
            let line = async {
                let ms = input::stroke_ms(stroke, speed);
                let drawn = hands.trace_in(ms, stroke, display).await;
                tokio::time::sleep(STROKE_GAP).await;
                drawn.map_err(|err| err.to_string())
            };
            let drawn = tokio::select! {
                biased;
                _ = call.token.cancelled() => Err(rish::CANCELLED.to_owned()),
                drawn = line => drawn,
            };
            // What is on the picture already stays. Never draw a line twice.
            drawn.map_err(|err| {
                let total = strokes.len();
                format!("draw_path stopped at line {} of {total}: {err}", index + 1)
            })?;
        }
        let points: usize = strokes.iter().map(Vec::len).sum();
        Ok(Some(format!(
            "drew {} line(s) with {points} points -> driver ({} ms)",
            strokes.len(),
            start.elapsed().as_millis()
        )))
    }

    /// How long to wait before the next look at a page that is still opening.
    fn poll_interval(&self) -> Duration {
        if self.service.driver().is_connected() {
            QUICK_POLL_INTERVAL
        } else {
            WAIT_POLL_INTERVAL
        }
    }

    /// `tap` / `long_press` with `text` (and no `ref_id`): find the element by label /
    /// resource-id and target its ref. A page that is still opening gets a moment.
    async fn resolve_text_target(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<Value, String> {
        let deadline = Instant::now() + LABEL_WAIT;
        loop {
            let found = self.find_text_target(name, args, call).await?;
            if let Some(found) = found {
                return Ok(found);
            }
            if Instant::now() >= deadline {
                let needle = optional_str(args, "text").unwrap_or_default();
                return Err(format!(
                    "{name}: no on-screen element matches text '{needle}'; \
                     call ui_snapshot to see the available labels"
                ));
            }
            tokio::select! {
                biased;
                _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
                _ = tokio::time::sleep(self.poll_interval()) => {}
            }
        }
    }

    /// One look for [`Self::resolve_text_target`].
    async fn find_text_target(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<Option<Value>, String> {
        if !matches!(name, "tap" | "long_press") || optional_str(args, "ref_id").is_some() {
            return Ok(Some(args.clone()));
        }
        let Some(needle) = optional_str(args, "text") else {
            return Ok(Some(args.clone()));
        };
        let elements = match self.service.read_screen().await {
            Some(screen) => screen.elements,
            None => {
                let started = Instant::now();
                let output = self
                    .service
                    .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, UI_SNAPSHOT_TIMEOUT)
                    .await?;
                let xml = output.stdout_text();
                if ui_dump_unavailable(output.code, &xml) {
                    let notice =
                        ui_dump_notice(output.code, elapsed_ms(started), &output.combined());
                    return Err(format!(
                        "{name} text='{needle}' could not read the UI: {notice}"
                    ));
                }
                ui_tree::parse_ui_xml(&xml)
            }
        };
        let Some(element) = ui_tree::find_element(&elements, &needle) else {
            return Ok(None);
        };
        let ref_id = element.ref_id.clone();
        self.service.cache_snapshot(elements);
        let mut resolved = args.clone();
        resolved["ref_id"] = json!(ref_id);
        Ok(Some(resolved))
    }

    /// Optional settle + `verify_after: "diff"` text + `snapshot_after`
    /// text + `screenshot_after` image (honouring `max_width`, `quality`
    /// and `grid`). `before_diff` is the pre-action thumbnail for
    /// `verify_after: "diff"`.
    async fn finish_after(
        &self,
        text: String,
        args: &Value,
        call: &PilotCall,
        default_settle_ms: u32,
        before_diff: Option<&[u8]>,
    ) -> Result<ToolOutcome, String> {
        let shot_after = optional_bool(args, "screenshot_after").unwrap_or(false);
        let snapshot_after = optional_bool(args, "snapshot_after").unwrap_or(false);
        let verify_diff = optional_str(args, "verify_after").as_deref() == Some("diff");
        if !shot_after && !snapshot_after && !verify_diff {
            return Ok(ToolOutcome::text(text));
        }
        let settle_ms = optional_u32(args, "settle_ms")
            .unwrap_or(default_settle_ms)
            .min(MAX_SETTLE_MS);
        tokio::select! {
            biased;
            _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
            _ = tokio::time::sleep(Duration::from_millis(u64::from(settle_ms))) => {}
        }
        let mut text = text;
        let display_id = optional_u32(args, "display_id");
        if verify_diff {
            match before_diff {
                Some(before) => {
                    let after = vision::capture_thumbnail(&self.service, call, display_id).await?;
                    text = format!("{text}\n{}", screen_diff_verdict(before, &after));
                }
                None => text = format!("{text}\nverify_after diff has no before capture"),
            }
        }
        if snapshot_after {
            let snapshot = self.snapshot_text(call).await?;
            text = format!("{text}\nUI after {settle_ms} ms: {snapshot}");
        }
        if !shot_after {
            return Ok(ToolOutcome::text(text));
        }
        let width = Some(vision::screenshot_width(
            optional_u32(args, "max_width"),
            optional_bool(args, "high_res").unwrap_or(false),
        ));
        let quality = optional_u32(args, "quality").map(|quality| quality.clamp(40, 90) as u8);
        let grid = optional_bool(args, "grid").unwrap_or(false);
        let capture =
            vision::capture_screenshot_opts(&self.service, call, display_id, width, quality, grid);
        let shot = capture.await?;
        self.service.remember_screen_geometry(shot.geometry());
        let text = format!("{text}\nafter {settle_ms} ms: {}", shot.describe());
        Ok(ToolOutcome::image(shot.mime_type, shot.base64, text))
    }

    /// `run_actions`: validate the whole batch, then run it in order with
    /// the overlay hidden throughout, stopping at the first failed action.
    async fn run_actions_tool(
        &self,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        let parsed = actions::parse_actions(args)?;
        let total = parsed.len();
        let measured = optional_str(args, "smoothness");
        let counted = match &measured {
            Some(package) => self.begin_to_count(package, call).await?,
            None => String::new(),
        };
        let _guard = self.service.begin_capture_for(call).await?;
        let display_id = optional_u32(args, "display_id");
        let before = if optional_str(args, "verify_after").as_deref() == Some("diff") {
            Some(vision::capture_thumbnail(&self.service, call, display_id).await?)
        } else {
            None
        };
        let lines = match self.run_steps(&parsed, display_id, call).await {
            Ok(lines) => lines,
            Err(reason) => return Ok(self.failure(reason, args, call).await),
        };
        let mut text = format!("ran {total} action(s)\n{}", lines.join("\n"));
        if let Some(package) = &measured {
            let told = self.end_count(&counted, package, call).await?;
            text.push('\n');
            text.push_str(&told.unwrap_or_else(|nothing| nothing));
        }
        self.finish_after(text, args, call, DEFAULT_SETTLE_MS, before.as_deref())
            .await
    }

    /// The actions of a batch in order, one line for each, up to the first failure.
    async fn run_steps(
        &self,
        steps: &[actions::Action],
        display_id: Option<u32>,
        call: &PilotCall,
    ) -> Result<Vec<String>, String> {
        let total = steps.len();
        let mut lines: Vec<String> = Vec::new();
        for (index, action) in steps.iter().enumerate() {
            let step = index + 1;
            // Stop between steps: nothing after it may reach the runner.
            if call.is_cancelled() {
                let done = if lines.is_empty() {
                    String::new()
                } else {
                    format!("{}\n", lines.join("\n"))
                };
                return Err(format!(
                    "{done}stopped by the user before action {step} of {total}; \
                     nothing after it ran"
                ));
            }
            match action {
                actions::Action::ShowText(text) => {
                    let result = text.show(call).await.map_err(|err| {
                        format!("{}\n{step}. show_text FAILED: {err}\nstopped at action {step} of {total}; nothing after it ran", lines.join("\n"))
                    })?;
                    lines.push(format!("{step}. {result}"));
                }
                actions::Action::React(rule) => {
                    let result = rule.run(&self.service, call, display_id).await.map_err(|e|
                        format!("{}\n{step}. react FAILED: {e}\nstopped at action {step} of {total}; nothing after it ran", lines.join("\n")))?;
                    lines.push(format!("{step}. {result}"));
                }
                actions::Action::Step { tool, args } => {
                    let done = if *tool == "launch_app" {
                        self.call_app_tool(tool, args, call).await
                    } else {
                        self.call_nav_tool(tool, args, call).await
                    };
                    let done = done.map(|outcome| match *tool {
                        // What Android tells about a start is long, and all of it was fine.
                        "launch_app" => "opened".to_owned(),
                        _ => outcome.text,
                    });
                    match done {
                        Ok(done) => lines.push(format!("{step}. {tool}: {done}")),
                        Err(err) => {
                            lines.push(format!("{step}. {tool} FAILED: {err}"));
                            return Err(format!(
                                "{}\nstopped at action {step} of {total}; nothing after it ran",
                                lines.join("\n")
                            ));
                        }
                    }
                }
                actions::Action::Wait(ms) => {
                    tokio::select! {
                        biased;
                        _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
                        _ = tokio::time::sleep(Duration::from_millis(*ms)) => {}
                    }
                    lines.push(format!("{step}. wait {ms} ms"));
                }
                actions::Action::Input {
                    tool,
                    args: step_args,
                } => {
                    let label = format!("Pilot: action {step}/{total}");
                    let current = u32::try_from(step).unwrap_or(u32::MAX);
                    let count = u32::try_from(total).unwrap_or(u32::MAX);
                    let status = crate::pilot::PilotStatusUpdate::progress(label, current, count);
                    self.service.emit_call_status(call, status);
                    match self.run_input_action(tool, step_args, call).await {
                        Ok(output) => lines.push(format!("{step}. {tool}: {}", output.join("; "))),
                        Err(err) => {
                            let done = if lines.is_empty() {
                                String::new()
                            } else {
                                format!("{}\n", lines.join("\n"))
                            };
                            return Err(format!(
                                "{done}{step}. {tool} FAILED: {err}\n\
                                 stopped at action {step} of {total}; nothing after it ran"
                            ));
                        }
                    }
                }
            }
        }
        Ok(lines)
    }

    /// `measure_smoothness`: watch for a while how fast the app draws.
    async fn measure_smoothness_tool(
        &self,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        let package = required_str(args, "package")?;
        let seconds = optional_u32(args, "seconds").unwrap_or(smooth::SECONDS);
        let seconds = seconds.clamp(2, smooth::MOST_SECONDS);
        let before = self.begin_to_count(&package, call).await?;
        tokio::select! {
            biased;
            () = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
            () = tokio::time::sleep(Duration::from_secs(seconds.into())) => {}
        }
        let told = self.end_count(&before, &package, call).await?;
        told.map(ToolOutcome::text)
    }

    /// The numbers before a measurement, where Android has room for this app.
    async fn begin_to_count(&self, package: &str, call: &PilotCall) -> Result<String, String> {
        let counted = self.count_pictures(package, call).await?;
        if smooth::has_no_room(&counted, package) {
            self.service.run(call, smooth::BEGIN_AGAIN).await?;
            return Ok(String::new());
        }
        Ok(counted)
    }

    /// What was counted since `before`, or why nothing was.
    async fn end_count(
        &self,
        before: &str,
        package: &str,
        call: &PilotCall,
    ) -> Result<Result<String, String>, String> {
        let after = self.count_pictures(package, call).await?;
        let told = smooth::report(before, &after, package);
        if told.is_err() {
            self.service.run(call, smooth::BEGIN_AGAIN).await?;
        }
        Ok(told)
    }

    /// What Android has counted for all apps until now.
    async fn count_pictures(&self, package: &str, call: &PilotCall) -> Result<String, String> {
        if !apps::valid_package(package) {
            return Err(format!("{package} is no package name"));
        }
        let output = self.service.run(call, smooth::COMMAND).await?;
        Ok(output.stdout_text())
    }

    /// `wait_for_stable`: poll small screen thumbnails until two in a row
    /// match (animations, syncs and image loads finished) or time runs out.
    /// Running out of time is reported, not an error.
    async fn wait_for_stable_tool(
        &self,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        let timeout_sec = optional_u32(args, "timeout_sec")
            .unwrap_or(DEFAULT_STABLE_TIMEOUT_SEC)
            .clamp(1, 30);
        let interval = optional_u32(args, "interval_ms")
            .unwrap_or(DEFAULT_STABLE_INTERVAL_MS)
            .clamp(100, 2_000);
        let display_id = optional_u32(args, "display_id");
        let started = Instant::now();
        let deadline = started + Duration::from_secs(u64::from(timeout_sec));
        let _guard = self.service.begin_capture_for(call).await?;
        let mut previous = vision::capture_thumbnail(&self.service, call, display_id).await?;
        let mut captures = 1u32;
        let mut last_diff: Option<f32> = None;
        loop {
            if Instant::now() >= deadline {
                let diff =
                    last_diff.map_or_else(String::new, |diff| format!(", last diff {diff:.1}"));
                let text = format!(
                    "screen still changing after {timeout_sec}s ({captures} captures{diff}); \
                     inspect with screenshot or capture_burst"
                );
                return self.finish_after(text, args, call, 0, None).await;
            }
            tokio::select! {
                biased;
                _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
                _ = tokio::time::sleep(Duration::from_millis(u64::from(interval))) => {}
            }
            let current = vision::capture_thumbnail(&self.service, call, display_id).await?;
            captures += 1;
            let diff = burst::mean_abs_diff(&previous, &current);
            if diff <= burst::DEFAULT_DEDUP_THRESHOLD {
                let text = format!(
                    "screen stable after {} ms ({captures} captures, diff {diff:.1})",
                    elapsed_ms(started)
                );
                return self.finish_after(text, args, call, 0, None).await;
            }
            last_diff = Some(diff);
            previous = current;
        }
    }

    /// Resolve a `ref_id` or `x`/`y` target to device pixels; explicit
    /// coordinates are scaled from the latest screenshot when
    /// `from_screenshot` is set.
    pub(super) fn target_point(&self, args: &Value) -> Result<(i32, i32), String> {
        let ref_id = optional_str(args, "ref_id");
        let elements = self.service.cached_snapshot().unwrap_or_default();
        let (x, y) = input::resolve_tap(
            ref_id.as_deref(),
            optional_i32(args, "x"),
            optional_i32(args, "y"),
            &elements,
        )?;
        if ref_id.is_some() {
            return Ok((x, y));
        }
        self.screen_point(args, x, y)
    }

    /// Map one explicit point through `from_screenshot` scaling.
    pub(super) fn screen_point(&self, args: &Value, x: i32, y: i32) -> Result<(i32, i32), String> {
        if !optional_bool(args, "from_screenshot").unwrap_or(false) {
            return Ok((x, y));
        }
        let Some(geometry) = self.service.screen_geometry() else {
            return Err("from_screenshot needs a screenshot first (none taken yet)".to_owned());
        };
        Ok(geometry.map_point(x, y))
    }

    /// Validate one input tool and build its host command sequence.
    pub(super) fn input_commands(
        &self,
        name: &str,
        args: &Value,
        display_id: Option<u32>,
    ) -> Result<Vec<String>, String> {
        match name {
            "long_press" => {
                let (x, y) = self.target_point(args)?;
                let duration = optional_u32(args, "duration_ms");
                Ok(vec![input::long_press_command(x, y, duration, display_id)])
            }
            "draw_path" => {
                let strokes = self.strokes(args)?;
                strokes
                    .iter()
                    .map(|points| {
                        input::draw_stroke_command(points, display_id)
                            .ok_or_else(|| "draw_path stroke has no points".to_owned())
                    })
                    .collect()
            }
            "type_text" => {
                let text = args.get("text").and_then(Value::as_str).unwrap_or("");
                let clear = if optional_bool(args, "clear_first").unwrap_or(false) {
                    Some(optional_u32(args, "clear_chars").unwrap_or(input::DEFAULT_CLEAR_CHARS))
                } else {
                    None
                };
                let elements = self.service.cached_snapshot().unwrap_or_default();
                input::type_text_commands(
                    text,
                    optional_str(args, "ref_id").as_deref(),
                    clear,
                    display_id,
                    &elements,
                )
            }
            "press_key" => {
                let repeat = optional_u32(args, "repeat").unwrap_or(1);
                let command = required_str(args, "key")
                    .and_then(|key| input::press_key_repeat_command(&key, repeat, display_id))?;
                Ok(vec![command])
            }
            other => Err(format!("unknown input tool: {other}")),
        }
    }

    /// Run one already-validated command and render its result.
    pub(super) async fn command_text(
        &self,
        call: &PilotCall,
        command: Result<String, String>,
    ) -> Result<String, String> {
        let command = command?;
        let output = self.service.run(call, &command).await?;
        Ok(render_output(&output))
    }
}
