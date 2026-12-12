//! Newline-delimited JSON-RPC 2.0 MCP server for `mesa-pilot`.
//!
//! The server owns no Android logic of its own: every tool validates its
//! arguments in Rust and delegates one bounded `rish` command. The three
//! closed-loop CI tools live in [`super::ci_tools`] on the same registry.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{
    apps, burst, ci_tools, input, paths,
    rish::{self, RishOutput},
    ui_tree, vision, PilotCall, PilotService,
};
use crate::provider::tools::ToolWorkspace;

/// MCP protocol revision implemented by the built-in tool set.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Server name reported by `initialize`.
pub const SERVER_NAME: &str = "mesa-pilot";
/// JSON-RPC parse error.
const PARSE_ERROR: i64 = -32700;
/// JSON-RPC invalid request.
const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC unknown method.
const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC invalid parameters / unknown tool.
const INVALID_PARAMS: i64 = -32602;
/// Longest `ui_snapshot` text returned to a model.
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024;
/// Longest per-command echo in an input tool result.
const MAX_COMMAND_BYTES: usize = 2 * 1024;
/// Default `wait_for_ui` timeout in seconds.
const DEFAULT_WAIT_TIMEOUT_SEC: u32 = 10;
/// Poll interval for `wait_for_ui` while the deadline has not passed.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(700);
/// Host-side bound for one `ui_snapshot` dump (device `timeout 6` inside).
const UI_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

/// One MCP tool contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Result of one tool execution, shaped for MCP `content`.
#[derive(Debug, Clone, Default)]
pub struct ToolOutcome {
    pub text: String,
    /// Inline images as `(mime_type, base64)` pairs, in attachment order.
    pub images: Vec<(String, String)>,
    pub is_error: bool,
}

impl ToolOutcome {
    /// Plain text success content.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Error content; MCP reports it as `isError` rather than a protocol error.
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
            ..Self::default()
        }
    }

    /// Text plus one inline image part.
    pub fn image(mime_type: String, image_base64: String, text: String) -> Self {
        Self::with_images(vec![(mime_type, image_base64)], text)
    }

    /// Text plus any number of inline image parts (e.g. burst sheets).
    pub fn with_images(images: Vec<(String, String)>, text: String) -> Self {
        Self {
            text,
            images,
            is_error: false,
        }
    }

    /// MCP `CallToolResult`.
    pub fn to_json(&self) -> Value {
        let mut content = vec![json!({"type": "text", "text": self.text})];
        for (mime_type, data) in &self.images {
            content.push(json!({
                "type": "image",
                "data": data,
                "mimeType": mime_type,
            }));
        }
        json!({"content": content, "isError": self.is_error})
    }
}

/// Build one tool schema with `additionalProperties: false`.
pub(super) fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> ToolSpec {
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    ToolSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: schema,
    }
}

/// Optional secondary-display selector.
fn display_id_property() -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "description": "Optional Android display id (input -d / am start --display).",
    })
}

/// Build, install and log tools.
fn app_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "install_apk",
            "Install or update an APK on the device by streaming it to `pm install` \
             over Shizuku stdin. Accepts /workspace/..., /root/... and /tmp/... \
             guest paths directly; the bytes are read on the Mesa host and never \
             handed to `pm` by app-private path.",
            json!({
                "path": {
                    "type": "string",
                    "description": "Guest path to an .apk file, e.g. /workspace/app-release.apk.",
                },
                "package": {
                    "type": "string",
                    "description": "Optional Android package name used to verify the installed version.",
                },
                "replace_on_signature_mismatch": {
                    "type": "boolean",
                    "description": "When true and `pm install` returns \
                                    INSTALL_FAILED_UPDATE_INCOMPATIBLE, uninstall the \
                                    conflicting package and retry once. Protected \
                                    packages (Mesa, Shizuku/Shevery, Android system) \
                                    are refused even when true.",
                }
            }),
            &["path"],
        ),
        tool(
            "launch_app",
            "Launch an app by package (optionally a specific activity) on an optional display.",
            json!({
                "package": {"type": "string", "description": "Android package name."},
                "activity": {
                    "type": "string",
                    "description": "Optional activity; .MainActivity and full components are accepted.",
                },
                "display_id": display_id_property(),
            }),
            &["package"],
        ),
        tool(
            "force_stop",
            "Force-stop an app with `am force-stop`.",
            json!({
                "package": {"type": "string", "description": "Android package name."},
            }),
            &["package"],
        ),
        tool(
            "uninstall_app",
            "Uninstall a package over the Shizuku shell. Protected packages \
             (Mesa itself, Shizuku/Shevery, `com.android.*`, `android`) are \
             refused in Rust before any shell command runs.",
            json!({
                "package": {"type": "string", "description": "Android package name."},
            }),
            &["package"],
        ),
        tool(
            "list_packages",
            "List installed packages, optionally filtered by a case-insensitive substring.",
            json!({
                "filter": {
                    "type": "string",
                    "description": "Optional case-insensitive package substring.",
                }
            }),
            &[],
        ),
        tool(
            "watch_logs",
            "Read the app's logcat tail plus the crash buffer (Rust panics, WebView errors, stack traces).",
            json!({
                "package": {"type": "string", "description": "Android package name."},
                "lines": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 2000,
                    "description": "Lines per buffer (default 200, max 2000).",
                },
                "crash_only": {
                    "type": "boolean",
                    "description": "Only read the crash buffer.",
                },
            }),
            &["package"],
        ),
    ]
}

/// See (UI tree and vision) tools.
fn vision_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "ui_snapshot",
            "Dump the current window hierarchy and return numbered interactive elements [e1], [e2], ...",
            json!({}),
            &[],
        ),
        tool(
            "screenshot",
            "Capture the screen as a compact JPEG (base64 image plus staged file path).",
            json!({
                "max_width": {
                    "type": "integer",
                    "minimum": 240,
                    "maximum": 1440,
                    "description": "Downscale width in pixels (default 720).",
                },
                "quality": {
                    "type": "integer",
                    "minimum": 40,
                    "maximum": 90,
                    "description": "JPEG quality 40..=90 (default 72, clamped).",
                },
                "high_res": {
                    "type": "boolean",
                    "description": "Capture at max_width=1440 for finer detail.",
                },
                "display_id": display_id_property(),
            }),
            &[],
        ),
        tool(
            "capture_burst",
            "Record the screen for duration_sec at fps (0.5..=4.0), optionally firing \
             a trigger_action ~150ms in, and attach the result as timestamped 2x2 JPEG \
             contact sheets (layout=grid, default) or individual frames \
             (layout=individual). Near-identical static frames are deduplicated and \
             their timestamps reported.",
            json!({
                "duration_sec": {
                    "type": "number",
                    "minimum": 0.5,
                    "maximum": 6.0,
                    "description": "Burst length in seconds (default 1.0, clamped 0.5..=6.0).",
                },
                "fps": {
                    "type": "number",
                    "minimum": 0.5,
                    "maximum": 4.0,
                    "description": "Frames per second (default 2.0, clamped 0.5..=4.0).",
                },
                "layout": {
                    "type": "string",
                    "enum": ["grid", "individual"],
                    "description": "grid (default): 2x2 contact sheets; individual: one JPEG per kept frame.",
                },
                "max_width": {
                    "type": "integer",
                    "minimum": 240,
                    "maximum": 1440,
                    "description": "Frame downscale width in pixels (default 720).",
                },
                "trigger_action": {
                    "type": "object",
                    "description": "Optional gesture fired ~150ms after recording starts: \
                                    {\"tap\":{\"ref_id\":\"e1\"}} or {\"tap\":{\"x\":1,\"y\":2}}, \
                                    {\"swipe\":{\"x1\":0,\"y1\":0,\"x2\":10,\"y2\":10}}, or \
                                    {\"press_key\":\"BACK\"}.",
                },
            }),
            &[],
        ),
    ]
}

/// Control (input) tools.
fn input_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "tap",
            "Tap by snapshot ref_id (center of its bounds) or by explicit x/y coordinates.",
            json!({
                "ref_id": {
                    "type": "string",
                    "description": "Element reference from the latest ui_snapshot, for example e3.",
                },
                "x": {"type": "integer", "description": "X coordinate in display pixels."},
                "y": {"type": "integer", "description": "Y coordinate in display pixels."},
                "display_id": display_id_property(),
            }),
            &[],
        ),
        tool(
            "swipe",
            "Swipe between two points on the screen.",
            json!({
                "x1": {"type": "integer"},
                "y1": {"type": "integer"},
                "x2": {"type": "integer"},
                "y2": {"type": "integer"},
                "duration_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                    "description": "Gesture duration in milliseconds.",
                },
                "display_id": display_id_property(),
            }),
            &["x1", "y1", "x2", "y2"],
        ),
        tool(
            "type_text",
            "Type text; optionally focuses a ref_id first. Unicode/Arabic/Kurdish uses clipboard + PASTE.",
            json!({
                "text": {"type": "string", "description": "Exact text to enter."},
                "ref_id": {
                    "type": "string",
                    "description": "Optional input field reference from ui_snapshot.",
                },
                "display_id": display_id_property(),
            }),
            &["text"],
        ),
        tool(
            "press_key",
            "Press one Android key: BACK, HOME, ENTER, TAB, DEL, ESCAPE, RECENT or a DPAD key.",
            json!({
                "key": {"type": "string", "description": input::ACCEPTED_KEYS},
                "display_id": display_id_property(),
            }),
            &["key"],
        ),
    ]
}

/// Navigation/activity tools.
fn nav_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "get_current_activity",
            "Report the currently resumed/top Android activity (package/component).",
            json!({}),
            &[],
        ),
        tool(
            "wait_for_ui",
            "Poll the UI hierarchy until an element with the given text, content-desc, \
             resource-id or ref_id appears; returns the matched element line.",
            json!({
                "text_or_id": {
                    "type": "string",
                    "description": "Label text, resource-id or snapshot ref (e.g. e3) to wait for.",
                },
                "timeout_sec": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 30,
                    "description": "Seconds to keep polling (default 10, clamped 1..=30).",
                }
            }),
            &["text_or_id"],
        ),
        tool(
            "return_to_mesa",
            "Bring Mesa back to the foreground after controlling another app.",
            json!({}),
            &[],
        ),
    ]
}

/// Every first-party tool contract, in registration order.
pub fn builtin_tool_specs() -> Vec<ToolSpec> {
    let mut specs = app_tool_specs();
    specs.extend(vision_tool_specs());
    specs.extend(input_tool_specs());
    specs.extend(nav_tool_specs());
    specs.extend(ci_tools::ci_tool_specs());
    specs
}

/// JSON-RPC server over the daemon's loopback bridge.
pub struct PilotServer {
    service: Arc<PilotService>,
    tools: Vec<ToolSpec>,
    /// Guest workspace for PRoot-side burst frame extraction (`ffmpeg`).
    ///
    /// The loopback bridge has no project context, so `capture_burst` falls
    /// back to timed `screencap` there; the API tool loop supplies its
    /// active workspace (see the harness/pilot bridge).
    guest_workspace: Option<ToolWorkspace>,
    /// Owning generation tag for left-Mesa attribution (`None` on the
    /// loopback bridge, whose harness turn consumes the untagged slot).
    gen_tag: Option<String>,
}

impl PilotServer {
    /// Server exposing the nineteen built-in tools.
    pub fn new(service: Arc<PilotService>) -> Self {
        Self {
            service,
            tools: builtin_tool_specs(),
            guest_workspace: None,
            gen_tag: None,
        }
    }

    /// Server with an explicit tool list (host tests and future sections).
    pub fn with_tools(service: Arc<PilotService>, tools: Vec<ToolSpec>) -> Self {
        Self {
            service,
            tools,
            guest_workspace: None,
            gen_tag: None,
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

    /// Register one additional tool.
    pub fn register_tool(&mut self, spec: ToolSpec) {
        if self.tools.iter().any(|tool| tool.name == spec.name) {
            return;
        }
        self.tools.push(spec);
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

    async fn handle_value(&self, request: Value) -> Option<String> {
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
    fn tools_json(&self) -> Vec<Value> {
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
    async fn call_tool_request(&self, id: Value, params: &Value) -> Value {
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
        let call = self.service.begin_call();
        // Live user progress: the session forwards this to the Android 16
        // Live Update notification (and the optional overlay pill), and
        // records whether this tool leaves Mesa so the finished turn can
        // bring the user back automatically.
        let app_id = self.service.app_id();
        if super::leaves_mesa(name, &arguments, &app_id) {
            self.service.mark_left_mesa_for(self.gen_tag.as_deref());
        }
        self.service
            .emit_status(super::PilotStatusUpdate::active(super::step_label(
                name, &arguments,
            )));
        let outcome = self.dispatch(name, &arguments, &call).await;
        if name == "return_to_mesa" && !outcome.is_error {
            // The agent already came back; the turn finalize must not
            // run the return command a second time.
            self.service.clear_left_mesa_for(self.gen_tag.as_deref());
        }
        success_response(id, outcome.to_json())
    }

    /// Route a tool name to its group implementation.
    async fn dispatch(&self, name: &str, args: &Value, call: &PilotCall) -> ToolOutcome {
        let result = match name {
            "install_apk" | "launch_app" | "force_stop" | "uninstall_app" | "list_packages"
            | "watch_logs" => self.call_app_tool(name, args, call).await,
            "ui_snapshot" | "screenshot" | "capture_burst" => {
                self.call_vision_tool(name, args, call).await
            }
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
            Err(err) => ToolOutcome::error(err),
        }
    }

    /// Build, install and log tools.
    async fn call_app_tool(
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
                // launch command itself still runs when warming fails.
                if let Err(err) = self.service.warm_up().await {
                    log::warn!("mesa-pilot warm-up before launch_app failed: {err}");
                }
                // Preserve the user's pre-Pilot rotation lock: snapshot
                // now (while still foregrounded), restore on return.
                self.service.capture_rotation().await;
                self.command_text(call, Ok(command)).await?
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
                // Two phases: resolve the package's pids in Rust first
                // (one, several, or zero when it already crashed), then
                // build the bounded logcat read for exactly those pids.
                // Building the pidof command also validates the package
                // on the crash-only path, which never puts it in a shell.
                let pidof = apps::pidof_command(&package)?;
                let command = if optional_bool(args, "crash_only").unwrap_or(false) {
                    apps::crash_only_command(lines)
                } else {
                    let pid_output = self.service.run(call, &pidof).await?;
                    let pids = apps::parse_pids(&pid_output.stdout_text());
                    apps::watch_logs_command(&package, &pids, lines)
                };
                let output = self.service.run(call, &command).await?;
                apps::log_output(&output)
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
    async fn install_apk_tool(&self, args: &Value, call: &PilotCall) -> Result<String, String> {
        let raw_path = required_str(args, "path")?;
        let guest_path = apps::validate_apk_path(&raw_path)?;
        let host_path = paths::guest_to_host(self.service.data_dir(), guest_path)?;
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
                apps::install_apk_stdin_command(),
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
            let uninstall_output = self.service.run(call, &uninstall).await?;
            if !uninstall_output.ok() {
                return Err(format!(
                    "install_apk failed: could not uninstall conflicting package {pkg}\n{}",
                    render_output(&uninstall_output)
                ));
            }
            match retry_bytes {
                Some(retry) => {
                    output = self
                        .service
                        .run_stdin(
                            call,
                            apps::install_apk_stdin_command(),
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
    async fn append_installed_version(&self, call: &PilotCall, package: &str, text: &mut String) {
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
    async fn call_nav_tool(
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
                // Mesa back (see PilotService::return_to_mesa).
                let text = self.service.return_to_mesa(rish::CAPTURE_TIMEOUT).await?;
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
                    let elements = match self
                        .service
                        .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, remaining)
                        .await
                    {
                        Ok(output) => {
                            let xml = output.stdout_text();
                            if ui_dump_unavailable(output.code, &xml) {
                                Vec::new()
                            } else {
                                ui_tree::parse_ui_xml(&xml)
                            }
                        }
                        Err(err) if is_pilot_command_timeout(&err) => Vec::new(),
                        Err(err) => return Err(err),
                    };
                    if let Some(element) = ui_tree::find_element(&elements, &needle) {
                        let line = ui_tree::render_element(element);
                        self.service.cache_snapshot(elements);
                        return Ok(ToolOutcome::text(format!("found '{needle}':\n{line}")));
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out after {timeout_sec}s waiting for UI element \
                             matching '{needle}'"
                        ));
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let poll = WAIT_POLL_INTERVAL.min(remaining);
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
    async fn call_ci_tool(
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
    async fn download_and_install_tool(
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
        self.service
            .emit_status(super::PilotStatusUpdate::active(super::step_label(
                "install_apk",
                &json!({}),
            )));
        // The install leg installs a foreign APK just like a direct call.
        self.service.mark_left_mesa_for(self.gen_tag.as_deref());
        let install_args = json!({ "path": guest_path });
        let install_text = self.install_apk_tool(&install_args, call).await?;
        Ok(ToolOutcome::text(format!(
            "downloaded to {guest_path}\n{install_text}"
        )))
    }

    /// UI tree and vision tools.
    async fn call_vision_tool(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        match name {
            "ui_snapshot" => {
                // Bounded host-side at 10s over the device-side
                // `timeout 6` dump: an app whose animations keep
                // `uiautomator` from reaching idle yields exit 124 (or a
                // command-timeout error), which is a non-fatal notice —
                // the cached snapshot is kept and inspection continues
                // via screenshot/capture_burst.
                let started = Instant::now();
                let output = match self
                    .service
                    .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, UI_SNAPSHOT_TIMEOUT)
                    .await
                {
                    Ok(output) => output,
                    Err(err) if is_pilot_command_timeout(&err) => {
                        return Ok(ToolOutcome::text(ui_dump_unavailable_notice(
                            124,
                            elapsed_ms(started),
                        )));
                    }
                    Err(err) => return Err(err),
                };
                let xml = output.stdout_text();
                if ui_dump_unavailable(output.code, &xml) {
                    return Ok(ToolOutcome::text(ui_dump_notice(
                        output.code,
                        elapsed_ms(started),
                        &output.combined(),
                    )));
                }
                let elements = ui_tree::parse_ui_xml(&xml);
                if elements.is_empty() {
                    let detail = apps::bounded_log(output.combined().trim(), 4000);
                    return Ok(ToolOutcome::text(format!(
                        "no interactive elements (exit {})\n{detail}",
                        output.code
                    )));
                }
                let rendered = ui_tree::render_snapshot(&elements);
                self.service.cache_snapshot(elements.clone());
                let text = format!(
                    "{} interactive elements\n{}",
                    elements.len(),
                    apps::bounded_log(&rendered, MAX_SNAPSHOT_BYTES)
                );
                Ok(ToolOutcome::text(text))
            }
            "screenshot" => {
                let quality = optional_u32(args, "quality").map(|value| value.clamp(40, 90) as u8);
                // The overlay pill must never appear in the captured frame:
                // hide it and let the hide land before `screencap` runs.
                // The capture itself rides the serialized service lock.
                self.service.begin_capture().await;
                let shot = vision::capture_screenshot(
                    &self.service,
                    call,
                    optional_u32(args, "display_id"),
                    Some(vision::screenshot_width(
                        optional_u32(args, "max_width"),
                        optional_bool(args, "high_res").unwrap_or(false),
                    )),
                    quality,
                )
                .await;
                self.service.end_capture();
                let shot = shot?;
                let text = format!(
                    "{}x{} JPEG staged at {}",
                    shot.width,
                    shot.height,
                    shot.staged_path.display()
                );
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
            other => Err(format!("unknown vision tool: {other}")),
        }
    }

    /// Input tools.
    async fn call_input_tool(
        &self,
        name: &str,
        args: &Value,
        call: &PilotCall,
    ) -> Result<ToolOutcome, String> {
        let display_id = optional_u32(args, "display_id");
        let commands = self.input_commands(name, args, display_id)?;
        let mut output: Vec<String> = Vec::new();
        for command in commands {
            let result = self.service.run(call, &command).await?;
            output.push(describe(&command, &result));
        }
        Ok(ToolOutcome::text(output.join("\n")))
    }

    /// Validate one input tool and build its host command sequence.
    fn input_commands(
        &self,
        name: &str,
        args: &Value,
        display_id: Option<u32>,
    ) -> Result<Vec<String>, String> {
        match name {
            "tap" => {
                let elements = self.service.cached_snapshot().unwrap_or_default();
                let (x, y) = input::resolve_tap(
                    optional_str(args, "ref_id").as_deref(),
                    optional_i32(args, "x"),
                    optional_i32(args, "y"),
                    &elements,
                )?;
                Ok(vec![input::tap_command(x, y, display_id)])
            }
            "swipe" => {
                let x1 = required_i32(args, "x1")?;
                let y1 = required_i32(args, "y1")?;
                let x2 = required_i32(args, "x2")?;
                let y2 = required_i32(args, "y2")?;
                let command = input::swipe_command(
                    x1,
                    y1,
                    x2,
                    y2,
                    optional_u32(args, "duration_ms"),
                    display_id,
                );
                Ok(vec![command])
            }
            "type_text" => {
                let text = required_str(args, "text")?;
                let elements = self.service.cached_snapshot().unwrap_or_default();
                input::type_text_commands(
                    &text,
                    optional_str(args, "ref_id").as_deref(),
                    display_id,
                    &elements,
                )
            }
            "press_key" => {
                let command = required_str(args, "key")
                    .and_then(|key| input::press_key_command(&key, display_id))?;
                Ok(vec![command])
            }
            other => Err(format!("unknown input tool: {other}")),
        }
    }

    /// Run one already-validated command and render its result.
    async fn command_text(
        &self,
        call: &PilotCall,
        command: Result<String, String>,
    ) -> Result<String, String> {
        let command = command?;
        let output = self.service.run(call, &command).await?;
        Ok(render_output(&output))
    }
}

/// MCP `initialize` result.
fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": "Mesa's Android control plane. Call ui_snapshot before tap(ref_id) \
                         and screenshot to inspect layout or visual bugs. For builds use \
                         the closed-loop CI tools instead of local JDK/Android SDK installs.",
    })
}

fn success_response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message},
    })
}

fn invalid_request(id: Value) -> Value {
    error_response(id, INVALID_REQUEST, "Invalid Request")
}

/// Required string argument.
fn required_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing required string argument: {key}"))
}

/// Optional, non-blank string argument.
fn optional_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|value| !value.trim().is_empty())
}

/// Optional unsigned integer argument.
fn optional_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}

/// Optional signed integer argument.
fn optional_i32(args: &Value, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())
}

/// Required signed integer argument.
fn required_i32(args: &Value, key: &str) -> Result<i32, String> {
    optional_i32(args, key).ok_or_else(|| format!("missing required integer argument: {key}"))
}

/// Optional boolean argument.
fn optional_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

/// Whether a `uiautomator dump` result is the unavailable case: a
/// non-zero exit (124/137 from a timeout kill, or any failure) that
/// produced no XML at all — the `&& cat` in [`ui_tree::UI_DUMP_COMMAND`]
/// guarantees no stale file is hiding behind the empty stdout.
fn ui_dump_unavailable(code: i32, xml: &str) -> bool {
    code != 0 && xml.trim().is_empty()
}

/// Non-error `ToolOutcome` text for the unavailable dump case.
fn ui_dump_unavailable_notice(code: i32, elapsed_ms: u64) -> String {
    format!(
        "ui_snapshot unavailable: animations prevented uiautomator idle; \
         inspect with screenshot/capture_burst (exit {code}, {elapsed_ms}ms)"
    )
}

/// Notice for an unavailable dump, honest about the cause: only the
/// timeout-kill codes (124/137) blame animations starving
/// `uiautomator` idle; any other failure (crash, permission) surfaces
/// the command's real output tail instead of guessing.
fn ui_dump_notice(code: i32, elapsed_ms: u64, detail: &str) -> String {
    if code == 124 || code == 137 {
        return ui_dump_unavailable_notice(code, elapsed_ms);
    }
    let detail = detail.trim();
    if detail.is_empty() {
        return format!(
            "ui_snapshot unavailable: uiautomator dump failed (exit {code}, {elapsed_ms}ms)"
        );
    }
    format!(
        "ui_snapshot unavailable: uiautomator dump failed (exit {code}, {elapsed_ms}ms): {}",
        apps::bounded_log(detail, 400)
    )
}

/// Whether a rendered runner error is a command timeout (phase token or
/// the persistent runner's device-timeout detail).
fn is_pilot_command_timeout(err: &str) -> bool {
    err.contains("command_timeout") || err.contains("device-side timeout")
}

/// Whole milliseconds elapsed since `started`, saturated.
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Human-readable command result, bounded for the control lane.
fn render_output(output: &RishOutput) -> String {
    let combined = output.combined();
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return format!("exit {}", output.code);
    }
    format!(
        "exit {}\n{}",
        output.code,
        apps::bounded_log(trimmed, apps::MAX_LOG_BYTES)
    )
}

/// Echo the command plus its result, bounded per line.
fn describe(command: &str, output: &RishOutput) -> String {
    let combined = output.combined();
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return format!("{command} -> exit {}", output.code);
    }
    format!(
        "{command} -> exit {}: {}",
        output.code,
        apps::bounded_log(trimmed, MAX_COMMAND_BYTES)
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::Value;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::{
        builtin_tool_specs, ui_dump_notice, ui_dump_unavailable, ui_dump_unavailable_notice,
        PilotServer,
    };
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use crate::pilot::PilotService;

    #[derive(Default)]
    struct MockRunner {
        calls: Mutex<Vec<String>>,
        stdin_calls: Mutex<Vec<(String, Vec<u8>, Duration)>>,
    }

    impl MockRunner {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }

        fn stdin_calls(&self) -> Vec<(String, Vec<u8>, Duration)> {
            self.stdin_calls.lock().expect("stdin calls").clone()
        }
    }

    impl RishRunner for MockRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(cmd.to_owned());
                let stdout: Vec<u8> = if cmd == "pm list packages" {
                    b"package:com.thamir.mesa\npackage:com.thamir.mesa.dev\n".to_vec()
                } else if cmd.contains("uiautomator dump") {
                    let xml = "<hierarchy><node text=\"Go\" class=\"android.widget.Button\" \
                               clickable=\"true\" enabled=\"true\" bounds=\"[10,20][110,60]\"/>\
                               </hierarchy>";
                    xml.as_bytes().to_vec()
                } else if cmd.contains("dumpsys package") {
                    b"versionName=1.2.3\nversionCode=42 minSdk=24\n".to_vec()
                } else if cmd.contains("dumpsys activity activities") {
                    b"topResumedActivity=ActivityRecord{abc u0 \
                      com.example.app/.MainActivity t1}\n"
                        .to_vec()
                } else if cmd == "id" {
                    b"uid=2000(shell)".to_vec()
                } else {
                    b"ok".to_vec()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            })
        }

        fn run_shell_stdin<'a>(
            &'a self,
            cmd: &'a str,
            stdin: Vec<u8>,
            timeout: Duration,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async move {
                self.stdin_calls.lock().expect("stdin calls").push((
                    cmd.to_owned(),
                    stdin,
                    timeout,
                ));
                Ok(RishOutput {
                    code: 0,
                    stdout: b"Success\npackage:com.thamir.mesa.dev\n".to_vec(),
                    stderr: String::new(),
                })
            })
        }
    }

    fn server() -> (TempDir, Arc<PilotService>, PilotServer, Arc<MockRunner>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = Arc::new(MockRunner::default());
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let server = PilotServer::new(Arc::clone(&service));
        (dir, service, server, runner)
    }

    async fn response(server: &PilotServer, request: &str) -> Value {
        let text = server
            .handle_line(request)
            .await
            .expect("a request receives a response");
        serde_json::from_str(&text).expect("response is JSON")
    }

    #[tokio::test]
    async fn initialize_and_tools_list_expose_the_nineteen_tools() {
        let (_dir, _service, server, _runner) = server();
        let init = response(
            &server,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        )
        .await;
        assert_eq!(init["jsonrpc"], "2.0");
        assert_eq!(init["id"].as_i64(), Some(1));
        assert_eq!(init["result"]["serverInfo"]["name"], "mesa-pilot");
        assert!(init["result"]["protocolVersion"].is_string());

        assert!(server
            .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .is_none());

        let listed = response(&server, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).await;
        let tools = listed["result"]["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 19);
        assert_eq!(builtin_tool_specs().len(), 19);
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        for expected in [
            "install_apk",
            "launch_app",
            "force_stop",
            "uninstall_app",
            "list_packages",
            "watch_logs",
            "ui_snapshot",
            "screenshot",
            "capture_burst",
            "tap",
            "swipe",
            "type_text",
            "press_key",
            "get_current_activity",
            "wait_for_ui",
            "return_to_mesa",
            "ci_trigger_or_watch",
            "ci_create_release",
            "ci_download_and_install_apk",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
        let install = tools
            .iter()
            .find(|tool| tool["name"] == "install_apk")
            .expect("install_apk listed");
        assert_eq!(
            install["inputSchema"]["properties"]["replace_on_signature_mismatch"]["type"],
            "boolean"
        );
    }

    #[tokio::test]
    async fn tool_calls_run_through_the_host_runner() {
        let (_dir, _service, server, runner) = server();
        let listed = response(
            &server,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":"launch_app","arguments":{"package":"com.thamir.mesa.dev"}}}"#,
        )
        .await;
        assert_eq!(listed["result"]["isError"], false);
        assert!(listed["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("exit 0"));

        let snapshot = response(
            &server,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
                "name":"ui_snapshot","arguments":{}}}"#,
        )
        .await;
        let text = snapshot["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("[e1]"));
        assert!(text.contains("Button"));

        // ref_id resolves the cached snapshot and never needs x/y.
        let tapped = response(
            &server,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
                "name":"tap","arguments":{"ref_id":"e1"}}}"#,
        )
        .await;
        assert_eq!(tapped["result"]["isError"], false);

        let packages = response(
            &server,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
                "name":"list_packages","arguments":{"filter":"mesa"}}}"#,
        )
        .await;
        let text = packages["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("com.thamir.mesa.dev"));

        // Invalid arguments become isError content, not a protocol error.
        let bad = response(
            &server,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
                "name":"tap","arguments":{}}}"#,
        )
        .await;
        assert_eq!(bad["result"]["isError"], true);

        // Every command reached the host-side runner exactly once.
        let calls = runner.calls();
        assert!(calls.iter().any(|call| call == "pm list packages"));
        assert!(calls.iter().any(|call| call == "input tap 60 40"));
    }

    #[tokio::test]
    async fn stdin_install_and_nav_tools_run_through_the_service() {
        let (dir, service, server, runner) = server();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace dir");
        std::fs::write(workspace.join("app.apk"), b"fake-apk-bytes").expect("apk bytes");

        let installed = response(
            &server,
            r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{
                "name":"install_apk","arguments":{"path":"/workspace/app.apk"}}}"#,
        )
        .await;
        assert_eq!(installed["result"]["isError"], false);
        let text = installed["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("Success"), "{text}");
        assert!(text.contains("versionName=1.2.3"), "{text}");
        assert!(text.contains("versionCode=42"), "{text}");
        let stdin_calls = runner.stdin_calls();
        assert_eq!(stdin_calls.len(), 1);
        assert_eq!(
            stdin_calls[0].0,
            crate::pilot::apps::install_apk_stdin_command()
        );
        assert_eq!(stdin_calls[0].1, b"fake-apk-bytes");
        assert_eq!(stdin_calls[0].2, Duration::from_secs(60));

        let activity = response(
            &server,
            r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{
                "name":"get_current_activity","arguments":{}}}"#,
        )
        .await;
        assert_eq!(activity["result"]["isError"], false);
        assert!(activity["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("com.example.app/.MainActivity"));

        // The priority return path requires a Connected bridge status.
        service.set_status(mesa_proto::ShizukuStatus {
            state: mesa_proto::ShizukuState::Connected,
            uid: 2000,
            message: String::new(),
            rish_path: String::new(),
            dex_path: String::new(),
        });
        let returned = response(
            &server,
            r#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{
                "name":"return_to_mesa","arguments":{}}}"#,
        )
        .await;
        assert_eq!(returned["result"]["isError"], false);
        assert!(runner.calls().iter().any(|call| call
            == "am start -n com.thamir.mesa/com.thamir.mesa.MainActivity \
                --activity-reorder-to-front"));

        let found = response(
            &server,
            r#"{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{
                "name":"wait_for_ui","arguments":{"text_or_id":"Go","timeout_sec":2}}}"#,
        )
        .await;
        assert_eq!(found["result"]["isError"], false);
        let text = found["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("[e1]"), "{text}");
        assert!(text.contains("Go"), "{text}");

        let missing = response(
            &server,
            r#"{"jsonrpc":"2.0","id":24,"method":"tools/call","params":{
                "name":"wait_for_ui","arguments":{"text_or_id":"Missing","timeout_sec":1}}}"#,
        )
        .await;
        assert_eq!(missing["result"]["isError"], true);
        assert!(missing["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("timed out"));
    }

    #[tokio::test]
    async fn capture_burst_rejects_bad_layout_and_trigger_before_recording() {
        let (_dir, _service, server, runner) = server();
        let bad_layout = response(
            &server,
            r#"{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{
                "name":"capture_burst","arguments":{"duration_sec":1.0,"fps":2.0,"layout":"filmstrip"}}}"#,
        )
        .await;
        assert_eq!(bad_layout["result"]["isError"], true);
        assert!(bad_layout["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("layout"));

        let bad_trigger = response(
            &server,
            r#"{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{
                "name":"capture_burst","arguments":{"trigger_action":{"press_key":"NOPE"}}}}"#,
        )
        .await;
        assert_eq!(bad_trigger["result"]["isError"], true);

        // Validation failed before any host command ran.
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn ci_tools_fail_cleanly_without_a_repository() {
        let (_dir, _service, server, _runner) = server();
        let created = response(
            &server,
            r#"{"jsonrpc":"2.0","id":40,"method":"tools/call","params":{
                "name":"ci_create_release","arguments":{"tag":"v1.0.0"}}}"#,
        )
        .await;
        assert_eq!(created["result"]["isError"], true);
        let text = created["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("no GitHub repository"), "{text}");

        let bad_repo = response(
            &server,
            r#"{"jsonrpc":"2.0","id":41,"method":"tools/call","params":{
                "name":"ci_trigger_or_watch","arguments":{"repo":"not a repo"}}}"#,
        )
        .await;
        assert_eq!(bad_repo["result"]["isError"], true);
        let text = bad_repo["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("invalid repo"), "{text}");
    }

    #[tokio::test]
    async fn protocol_errors_are_reported() {
        let (_dir, _service, server, _runner) = server();
        let parse = server.handle_line("{not json").await.expect("response");
        let parse: Value = serde_json::from_str(&parse).expect("json");
        assert_eq!(parse["error"]["code"].as_i64(), Some(-32700));

        let unknown = response(&server, r#"{"jsonrpc":"2.0","id":9,"method":"nope"}"#).await;
        assert_eq!(unknown["error"]["code"].as_i64(), Some(-32601));

        let unknown_tool = response(
            &server,
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"nope"}}"#,
        )
        .await;
        assert_eq!(unknown_tool["error"]["code"].as_i64(), Some(-32602));
    }

    struct OrderRunner {
        events: Mutex<Vec<String>>,
    }

    impl RishRunner for OrderRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.events.lock().expect("events").push(cmd.to_owned());
                Ok(RishOutput {
                    code: 0,
                    stdout: b"ok".to_vec(),
                    stderr: String::new(),
                })
            })
        }

        fn warm_up<'a>(
            &'a self,
            _cancel: &'a CancellationToken,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, String>> + Send + 'a>>
        {
            Box::pin(async move {
                self.events.lock().expect("events").push("warm".to_owned());
                Ok(2000)
            })
        }
    }

    #[tokio::test]
    async fn launch_app_warms_the_persistent_shell_before_launching() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = Arc::new(OrderRunner {
            events: Mutex::new(Vec::new()),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let server = PilotServer::new(Arc::clone(&service));
        let launched = response(
            &server,
            r#"{"jsonrpc":"2.0","id":50,"method":"tools/call","params":{
                "name":"launch_app","arguments":{"package":"com.example.app"}}}"#,
        )
        .await;
        assert_eq!(launched["result"]["isError"], false);
        // Warm-up lands strictly before the launch command, and the
        // warmed flag keeps `run()` from warming a second time.
        let events = runner.events.lock().expect("events").clone();
        assert_eq!(
            events,
            vec![
                "warm".to_owned(),
                // Rotation snapshot lands after warm-up, before the launch.
                "settings get system accelerometer_rotation; settings get system user_rotation"
                    .to_owned(),
                "monkey -p 'com.example.app' -c android.intent.category.LAUNCHER 1".to_owned(),
            ]
        );
    }

    #[test]
    fn ui_dump_unavailable_only_for_nonzero_empty_dump() {
        assert!(ui_dump_unavailable(124, ""));
        assert!(ui_dump_unavailable(137, ""));
        assert!(ui_dump_unavailable(1, " \n\t"));
        assert!(ui_dump_unavailable(-1, ""));
        assert!(!ui_dump_unavailable(0, ""));
        assert!(!ui_dump_unavailable(0, "<hierarchy/>"));
        assert!(!ui_dump_unavailable(124, "<hierarchy/>"));
        let notice = ui_dump_unavailable_notice(124, 6001);
        assert_eq!(
            notice,
            "ui_snapshot unavailable: animations prevented uiautomator idle; \
             inspect with screenshot/capture_burst (exit 124, 6001ms)"
        );
    }

    #[test]
    fn ui_dump_notice_blames_animations_only_for_timeout_codes() {
        for code in [124, 137] {
            let notice = ui_dump_notice(code, 6001, "some stderr");
            assert!(notice.contains("animations prevented"), "{code}: {notice}");
            assert!(
                notice.contains(&format!("(exit {code}, 6001ms)")),
                "{notice}"
            );
        }
        let failed = ui_dump_notice(1, 42, "java.lang.SecurityException: permission denied");
        assert!(failed.contains("dump failed (exit 1, 42ms)"), "{failed}");
        assert!(failed.contains("SecurityException"), "{failed}");
        assert!(!failed.contains("animations"), "{failed}");
        let empty = ui_dump_notice(2, 7, "  \n");
        assert!(empty.contains("dump failed (exit 2, 7ms)"), "{empty}");
        assert!(!empty.contains("animations"), "{empty}");
    }

    /// Runner whose dump always times out (exit 124 + empty stdout, or a
    /// rendered command-timeout error) or fails outright (`fail_output`:
    /// exit 1 with a permission error on stderr); every other command
    /// succeeds.
    struct DumpTimeoutRunner {
        calls: Mutex<Vec<String>>,
        timeout_error: bool,
        fail_output: bool,
    }

    impl RishRunner for DumpTimeoutRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(cmd.to_owned());
                if cmd.contains("uiautomator dump") {
                    if self.fail_output {
                        return Ok(RishOutput {
                            code: 1,
                            stdout: Vec::new(),
                            stderr: "java.lang.SecurityException: permission denied".to_owned(),
                        });
                    }
                    if self.timeout_error {
                        return Err("mesa-pilot command_timeout after 10000ms \
                             (fgs=on, mesa=background): device-side timeout killed \
                             the command\nstderr: "
                            .to_owned());
                    }
                    return Ok(RishOutput {
                        code: 124,
                        stdout: Vec::new(),
                        stderr: String::new(),
                    });
                }
                Ok(RishOutput {
                    code: 0,
                    stdout: b"ok".to_vec(),
                    stderr: String::new(),
                })
            })
        }
    }

    fn dump_timeout_server(
        dir: &std::path::Path,
        timeout_error: bool,
    ) -> (Arc<PilotService>, PilotServer, Arc<DumpTimeoutRunner>) {
        let runner = Arc::new(DumpTimeoutRunner {
            calls: Mutex::new(Vec::new()),
            timeout_error,
            fail_output: false,
        });
        let service = Arc::new(PilotService::with_runner(
            dir,
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        service.cache_snapshot(vec![crate::pilot::ui_tree::UiElement {
            ref_id: "e7".to_owned(),
            text: "Keep me".to_owned(),
            ..Default::default()
        }]);
        (service.clone(), PilotServer::new(service), runner)
    }

    fn assert_cached_snapshot_kept(service: &PilotService) {
        let cached = service.cached_snapshot().expect("cached snapshot kept");
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].ref_id, "e7");
    }

    #[tokio::test]
    async fn ui_snapshot_exit_124_is_a_notice_and_followups_still_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (service, server, runner) = dump_timeout_server(dir.path(), false);

        let snapshot = response(
            &server,
            r#"{"jsonrpc":"2.0","id":60,"method":"tools/call","params":{
                "name":"ui_snapshot","arguments":{}}}"#,
        )
        .await;
        assert_eq!(snapshot["result"]["isError"], false);
        let text = snapshot["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(
            text.starts_with(
                "ui_snapshot unavailable: animations prevented uiautomator idle; \
                 inspect with screenshot/capture_burst"
            ),
            "{text}"
        );
        assert!(text.contains("(exit 124,"), "{text}");
        assert_cached_snapshot_kept(&service);

        let logs = response(
            &server,
            r#"{"jsonrpc":"2.0","id":61,"method":"tools/call","params":{
                "name":"watch_logs","arguments":{"package":"com.example.app"}}}"#,
        )
        .await;
        assert_eq!(logs["result"]["isError"], false);

        service.set_status(mesa_proto::ShizukuStatus {
            state: mesa_proto::ShizukuState::Connected,
            uid: 2000,
            message: String::new(),
            rish_path: String::new(),
            dex_path: String::new(),
        });
        let returned = response(
            &server,
            r#"{"jsonrpc":"2.0","id":62,"method":"tools/call","params":{
                "name":"return_to_mesa","arguments":{}}}"#,
        )
        .await;
        assert_eq!(returned["result"]["isError"], false);

        let calls = runner.calls.lock().expect("calls").clone();
        let dump_at = calls
            .iter()
            .position(|call| call.contains("uiautomator dump"))
            .expect("dump ran");
        let logs_at = calls
            .iter()
            .position(|call| call.contains("logcat"))
            .expect("watch_logs ran after the timed-out dump");
        let return_at = calls
            .iter()
            .position(|call| call.contains("am start -n com.thamir.mesa/"))
            .expect("return_to_mesa ran after the timed-out dump");
        assert!(dump_at < logs_at && logs_at < return_at, "{calls:?}");
    }

    #[tokio::test]
    async fn ui_snapshot_command_timeout_error_is_also_a_notice() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (service, server, _runner) = dump_timeout_server(dir.path(), true);
        let snapshot = response(
            &server,
            r#"{"jsonrpc":"2.0","id":63,"method":"tools/call","params":{
                "name":"ui_snapshot","arguments":{}}}"#,
        )
        .await;
        assert_eq!(snapshot["result"]["isError"], false);
        let text = snapshot["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("(exit 124,"), "{text}");
        assert_cached_snapshot_kept(&service);
    }

    #[tokio::test]
    async fn ui_snapshot_non_timeout_failure_surfaces_the_real_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let failing = Arc::new(DumpTimeoutRunner {
            calls: Mutex::new(Vec::new()),
            timeout_error: false,
            fail_output: true,
        });
        let failing_service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            failing,
        ));
        failing_service.cache_snapshot(vec![crate::pilot::ui_tree::UiElement {
            ref_id: "e7".to_owned(),
            text: "Keep me".to_owned(),
            ..Default::default()
        }]);
        let server = PilotServer::new(failing_service.clone());
        let snapshot = response(
            &server,
            r#"{"jsonrpc":"2.0","id":65,"method":"tools/call","params":{
                "name":"ui_snapshot","arguments":{}}}"#,
        )
        .await;
        assert_eq!(snapshot["result"]["isError"], false);
        let text = snapshot["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("dump failed (exit 1,"), "{text}");
        assert!(text.contains("SecurityException"), "{text}");
        assert!(!text.contains("animations prevented"), "{text}");
        assert_cached_snapshot_kept(&failing_service);
    }

    #[tokio::test]
    async fn wait_for_ui_treats_unavailable_dump_as_not_yet_visible() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_service, server, runner) = dump_timeout_server(dir.path(), false);
        let waiting = response(
            &server,
            r#"{"jsonrpc":"2.0","id":64,"method":"tools/call","params":{
                "name":"wait_for_ui","arguments":{"text_or_id":"Go","timeout_sec":1}}}"#,
        )
        .await;
        assert_eq!(waiting["result"]["isError"], true);
        let text = waiting["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("timed out after 1s waiting"), "{text}");
        let dumps = runner
            .calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|call| call.contains("uiautomator dump"))
            .count();
        assert!(
            dumps >= 2,
            "polling continued past unavailable dumps: {dumps}"
        );
    }

    /// Runner whose first stdin install fails with a signature mismatch;
    /// every later install succeeds. Shell and stdin calls share one
    /// ordered event log so uninstall-then-reinstall order is checkable.
    struct SignatureRunner {
        events: Mutex<Vec<String>>,
        stdin_attempts: Mutex<usize>,
    }

    impl SignatureRunner {
        fn events(&self) -> Vec<String> {
            self.events.lock().expect("events").clone()
        }
    }

    impl RishRunner for SignatureRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.events.lock().expect("events").push(cmd.to_owned());
                let stdout: Vec<u8> = if cmd.contains("dumpsys package") {
                    b"versionName=9.8.7\nversionCode=99 minSdk=24\n".to_vec()
                } else {
                    b"Success\n".to_vec()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            })
        }

        fn run_shell_stdin<'a>(
            &'a self,
            cmd: &'a str,
            _stdin: Vec<u8>,
            _timeout: Duration,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async move {
                self.events
                    .lock()
                    .expect("events")
                    .push(format!("stdin:{cmd}"));
                let mut attempts = self.stdin_attempts.lock().expect("attempts");
                *attempts += 1;
                if *attempts == 1 {
                    Ok(RishOutput {
                        code: 1,
                        stdout: b"Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Package \
                                  com.bim.kmlgenerator signatures do not match previously \
                                  installed version; ignoring!]\n"
                            .to_vec(),
                        stderr: String::new(),
                    })
                } else {
                    Ok(RishOutput {
                        code: 0,
                        stdout: b"Success\npackage:com.bim.kmlgenerator\n".to_vec(),
                        stderr: String::new(),
                    })
                }
            })
        }
    }

    fn signature_server(dir: &std::path::Path) -> (PilotServer, Arc<SignatureRunner>) {
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace dir");
        std::fs::write(workspace.join("app.apk"), b"fake-apk-bytes").expect("apk bytes");
        let runner = Arc::new(SignatureRunner {
            events: Mutex::new(Vec::new()),
            stdin_attempts: Mutex::new(0),
        });
        let service = Arc::new(PilotService::with_runner(
            dir,
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        (PilotServer::new(service), runner)
    }

    fn stdin_event_count(events: &[String]) -> usize {
        events
            .iter()
            .filter(|event| event.starts_with("stdin:"))
            .count()
    }

    #[tokio::test]
    async fn signature_mismatch_without_replace_only_hints() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (server, runner) = signature_server(dir.path());
        let failed = response(
            &server,
            r#"{"jsonrpc":"2.0","id":70,"method":"tools/call","params":{
                "name":"install_apk","arguments":{"path":"/workspace/app.apk"}}}"#,
        )
        .await;
        assert_eq!(failed["result"]["isError"], true);
        let text = failed["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(
            text.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"),
            "{text}"
        );
        assert!(
            text.contains("retry with replace_on_signature_mismatch=true or call uninstall_app"),
            "{text}"
        );
        let events = runner.events();
        assert!(
            !events.iter().any(|event| event.contains("uninstall")),
            "{events:?}"
        );
        assert_eq!(stdin_event_count(&events), 1, "{events:?}");
    }

    #[tokio::test]
    async fn signature_mismatch_with_replace_uninstalls_then_reinstalls() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (server, runner) = signature_server(dir.path());
        let replaced = response(
            &server,
            r#"{"jsonrpc":"2.0","id":71,"method":"tools/call","params":{
                "name":"install_apk","arguments":{
                    "path":"/workspace/app.apk",
                    "replace_on_signature_mismatch":true}}}"#,
        )
        .await;
        assert_eq!(replaced["result"]["isError"], false);
        let text = replaced["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(
            text.starts_with(
                "replaced com.bim.kmlgenerator (signature mismatch): \
                 uninstalled and reinstalled"
            ),
            "{text}"
        );
        assert!(text.contains("versionName=9.8.7"), "{text}");
        let events = runner.events();
        let first_stdin = events
            .iter()
            .position(|event| event.starts_with("stdin:"))
            .expect("first install");
        let uninstall_command =
            crate::pilot::apps::uninstall_command("com.bim.kmlgenerator").expect("command");
        let uninstall = events
            .iter()
            .position(|event| event == &uninstall_command)
            .expect("uninstall ran");
        let second_stdin = events
            .iter()
            .rposition(|event| event.starts_with("stdin:"))
            .expect("retry install");
        assert!(
            first_stdin < uninstall && uninstall < second_stdin,
            "{events:?}"
        );
        assert_eq!(stdin_event_count(&events), 2, "{events:?}");
    }

    #[tokio::test]
    async fn signature_mismatch_replace_refuses_protected_packages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (server, runner) = signature_server(dir.path());
        let refused = response(
            &server,
            r#"{"jsonrpc":"2.0","id":72,"method":"tools/call","params":{
                "name":"install_apk","arguments":{
                    "path":"/workspace/app.apk",
                    "package":"com.thamir.mesa.dev",
                    "replace_on_signature_mismatch":true}}}"#,
        )
        .await;
        assert_eq!(refused["result"]["isError"], true);
        let text = refused["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(
            text.contains("refused: com.thamir.mesa.dev is protected"),
            "{text}"
        );
        let events = runner.events();
        assert!(
            !events.iter().any(|event| event.contains("uninstall")),
            "{events:?}"
        );
        assert_eq!(stdin_event_count(&events), 1, "{events:?}");
    }

    #[tokio::test]
    async fn uninstall_app_refuses_protected_and_runs_pm_uninstall() {
        let (_dir, _service, server, runner) = server();

        let refused = response(
            &server,
            r#"{"jsonrpc":"2.0","id":73,"method":"tools/call","params":{
                "name":"uninstall_app","arguments":{"package":"com.thamir.mesa.dev"}}}"#,
        )
        .await;
        assert_eq!(refused["result"]["isError"], true);
        let text = refused["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(
            text.contains("refused: com.thamir.mesa.dev is protected"),
            "{text}"
        );
        // Refused before any host call.
        assert!(runner.calls().is_empty());
        assert!(runner.stdin_calls().is_empty());

        let uninstalled = response(
            &server,
            r#"{"jsonrpc":"2.0","id":74,"method":"tools/call","params":{
                "name":"uninstall_app","arguments":{"package":"com.bim.kmlgenerator"}}}"#,
        )
        .await;
        assert_eq!(uninstalled["result"]["isError"], false);
        let uninstall_command =
            crate::pilot::apps::uninstall_command("com.bim.kmlgenerator").expect("command");
        assert!(runner.calls().iter().any(|call| call == &uninstall_command));
    }

    struct BlockingRunner;

    impl RishRunner for BlockingRunner {
        fn run_shell<'a>(&'a self, _cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                cancel.cancelled().await;
                Err(crate::pilot::rish::CANCELLED.to_owned())
            })
        }
    }

    #[tokio::test]
    async fn stop_active_cancels_an_in_flight_tool_call() {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(BlockingRunner),
        ));
        let server = Arc::new(PilotServer::new(Arc::clone(&service)));
        let request =
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_packages"}}"#;
        let task = tokio::spawn(async move { server.handle_line(request).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(service.is_active());
        assert!(service.stop_active());
        let text = task.await.expect("task").expect("response");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["result"]["isError"], true);
        assert!(value["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("stopped"));
        assert!(!service.is_active());
        // Nothing was running, so a second stop reports no active work.
        assert!(!service.stop_active());
    }
}
