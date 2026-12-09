//! Newline-delimited JSON-RPC 2.0 MCP server for `mesa-pilot`.
//!
//! The server owns no Android logic of its own: every tool validates its
//! arguments in Rust and delegates one bounded `rish` command. Section 8 can
//! register the three CI tools on the same registry through
//! [`PilotServer::register_tool`].

use std::sync::Arc;

use serde_json::{json, Value};

use super::{apps, input, rish::RishOutput, ui_tree, vision, PilotCall, PilotService};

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
    pub mime_type: String,
    pub image_base64: String,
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
        Self {
            text,
            mime_type,
            image_base64,
            is_error: false,
        }
    }

    /// MCP `CallToolResult`.
    pub fn to_json(&self) -> Value {
        let mut content = vec![json!({"type": "text", "text": self.text})];
        if !self.image_base64.is_empty() {
            content.push(json!({
                "type": "image",
                "data": self.image_base64,
                "mimeType": self.mime_type,
            }));
        }
        json!({"content": content, "isError": self.is_error})
    }
}

/// Build one tool schema with `additionalProperties: false`.
fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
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
            "Install or update an APK on the device with `pm install -r`.",
            json!({
                "path": {
                    "type": "string",
                    "description": "Absolute on-device path to an .apk file.",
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
                "display_id": display_id_property(),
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

/// Every first-party tool contract, in registration order.
pub fn builtin_tool_specs() -> Vec<ToolSpec> {
    let mut specs = app_tool_specs();
    specs.extend(vision_tool_specs());
    specs.extend(input_tool_specs());
    specs
}

/// JSON-RPC server over the daemon's loopback bridge.
pub struct PilotServer {
    service: Arc<PilotService>,
    tools: Vec<ToolSpec>,
}

impl PilotServer {
    /// Server exposing the eleven built-in tools.
    pub fn new(service: Arc<PilotService>) -> Self {
        Self {
            service,
            tools: builtin_tool_specs(),
        }
    }

    /// Server with an explicit tool list (host tests and future sections).
    pub fn with_tools(service: Arc<PilotService>, tools: Vec<ToolSpec>) -> Self {
        Self { service, tools }
    }

    /// Register one additional tool (Section 8 CI tools).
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
        let outcome = self.dispatch(name, &arguments, &call).await;
        success_response(id, outcome.to_json())
    }

    /// Route a tool name to its group implementation.
    async fn dispatch(&self, name: &str, args: &Value, call: &PilotCall) -> ToolOutcome {
        let result = match name {
            "install_apk" | "launch_app" | "force_stop" | "list_packages" | "watch_logs" => {
                self.call_app_tool(name, args, call).await
            }
            "ui_snapshot" | "screenshot" => self.call_vision_tool(name, args, call).await,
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
            "install_apk" => {
                let command = required_str(args, "path")
                    .and_then(|path| apps::install_apk_command(&path));
                self.command_text(call, command).await?
            }
            "launch_app" => {
                let package = required_str(args, "package")?;
                let activity = optional_str(args, "activity");
                let command = apps::launch_app_command(
                    &package,
                    activity.as_deref(),
                    optional_u32(args, "display_id"),
                )?;
                self.command_text(call, Ok(command)).await?
            }
            "force_stop" => {
                let command = required_str(args, "package")
                    .and_then(|package| apps::force_stop_command(&package));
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
                let command = apps::watch_logs_command(
                    &package,
                    lines,
                    optional_bool(args, "crash_only").unwrap_or(false),
                )?;
                let output = self.service.run(call, &command).await?;
                apps::log_output(&output)
            }
            other => return Err(format!("unknown app tool: {other}")),
        };
        Ok(ToolOutcome::text(text))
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
                let output = self.service.run(call, ui_tree::UI_DUMP_COMMAND).await?;
                let elements = ui_tree::parse_ui_xml(&output.stdout_text());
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
                let runner = self.service.runner();
                let shot = vision::capture_screenshot(
                    runner.as_ref(),
                    &call.token,
                    &self.service.screenshot_dir(),
                    optional_u32(args, "display_id"),
                    optional_u32(args, "max_width"),
                )
                .await?;
                let text = format!(
                    "{}x{} JPEG staged at {}",
                    shot.width,
                    shot.height,
                    shot.staged_path.display()
                );
                Ok(ToolOutcome::image(shot.mime_type, shot.base64, text))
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
                         and screenshot to inspect layout or visual bugs.",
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

    use super::{builtin_tool_specs, PilotServer};
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use crate::pilot::PilotService;

    #[derive(Default)]
    struct MockRunner {
        calls: Mutex<Vec<String>>,
    }

    impl MockRunner {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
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
    async fn initialize_and_tools_list_expose_the_eleven_tools() {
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
        assert_eq!(tools.len(), 11);
        assert_eq!(builtin_tool_specs().len(), 11);
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        for expected in [
            "install_apk",
            "launch_app",
            "force_stop",
            "list_packages",
            "watch_logs",
            "ui_snapshot",
            "screenshot",
            "tap",
            "swipe",
            "type_text",
            "press_key",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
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
