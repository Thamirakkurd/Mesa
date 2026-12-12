//! Workspace tool contracts, schema emission and the tool executor.
//!
//! Direct API models run outside the guest, so Mesa lends them a small set
//! of scoped tools. Read tools are always offered; write tools appear only
//! when the set is not read-only. The file tools (`list_dir`, `read_file`,
//! `write_file`, `edit_file`, `grep_search`) run directly on the host
//! filesystem, every path confined under the project root; only
//! `run_command` still executes inside the PRoot guest, on an async path
//! that races the child against the turn's cancellation token. Every output
//! is compacted to the set's Quota Saver byte cap.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use super::video_tool;
use crate::files::tree::{safe_join, MAX_LISTING_ENTRIES};
use crate::git::strip_exit_marker;
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::util::shell::shell_quote;

/// Cap on a file read back for an in-host edit or one write payload (1 MiB).
const MAX_FILE_BYTES: usize = 1024 * 1024;

/// Match lines collected by one `grep_search` before the walk stops.
const MAX_GREP_MATCHES: usize = 500;

/// Directory names the pure-Rust grep walk never descends into.
const GREP_SKIP_DIRS: [&str; 3] = [".git", "node_modules", "target"];

/// Deadline for one async `run_command` child (matches the old guest
/// `timeout 60` wrapper).
const RUN_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Per-stream bound on captured `run_command` output (2 × 256 KiB max).
const RUN_OUTPUT_CAP_BYTES: usize = 256 * 1024;

/// Grace for pipe readers to drain after the main child exits before their
/// handles are aborted (background grandchildren can hold pipes open).
const RUN_DRAIN_GRACE: Duration = Duration::from_millis(200);

/// Provider wire dialect a tool schema must be shaped for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Anthropic,
    /// OpenAI Chat Completions; also OpenRouter and OpenCode Go's OpenAI route.
    OpenAi,
    Gemini,
}

/// One MCP tool offered alongside the builtins (notably `mesa-pilot` tools).
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolDef {
    /// Owning MCP server id (`builtin-mesa-pilot` for the first-party bridge).
    pub server_id: String,
    pub name: String,
    pub description: String,
    /// JSON Schema object describing the tool arguments.
    pub input_schema: Value,
}

/// Tools offered to one API turn.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSet {
    /// When true only `list_dir`, `read_file`, `grep_search` and `video_frames` are offered
    /// (plus any MCP tools) and mutating builtins are refused by the executor.
    pub read_only: bool,
    /// Enabled MCP tools appended after the builtins.
    pub mcp: Vec<McpToolDef>,
    /// Per-result byte cap for head+tail compaction (Quota Saver, default
    /// 6144); applied to every builtin/MCP result of the turn.
    pub tool_output_cap_bytes: usize,
    /// Owning generation (assistant message id) for `mesa-pilot`
    /// left-Mesa attribution; `None` outside the API chat path.
    pub gen_tag: Option<String>,
}

impl ToolSet {
    /// A writable set with no MCP tools.
    pub fn writable() -> Self {
        Self {
            read_only: false,
            mcp: Vec::new(),
            tool_output_cap_bytes: default_tool_output_cap(),
            gen_tag: None,
        }
    }

    /// A read-only set with no MCP tools.
    pub fn read_only() -> Self {
        Self {
            read_only: true,
            mcp: Vec::new(),
            tool_output_cap_bytes: default_tool_output_cap(),
            gen_tag: None,
        }
    }
}

fn default_tool_output_cap() -> usize {
    mesa_proto::QUOTA_DEFAULT_TOOL_OUTPUT_BYTES as usize
}

/// One parsed tool call, arguments already decoded from the wire dialect.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    /// Gemini `thoughtSignature` captured beside a `functionCall`, echoed
    /// back verbatim on the next turn (newer models reject calls without
    /// it). Always `None` for the other dialects.
    pub thought_signature: Option<String>,
}

impl ParsedToolCall {
    /// Arguments rendered as compact JSON for display deltas.
    pub fn arguments_text(&self) -> String {
        self.arguments.to_string()
    }
}

/// One tool execution result fed back to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResultData {
    pub id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
    /// Inline images as `(mime_type, base64)` pairs (e.g. pilot screenshots
    /// and burst contact sheets). Empty for plain text results; never
    /// persisted to SQLite — the trace stores the staged file path instead.
    pub images: Vec<(String, String)>,
}

/// Host side of the project workspace the executor confines itself to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolWorkspace {
    /// Host workspace root bind-mounted at guest `/workspace`.
    pub workspace: PathBuf,
    /// Project directory relative to `workspace` (for example `kml-creator`).
    pub root_path: String,
    /// Configured guest launcher; `None` when no guest is available.
    pub launcher: Option<ShellLauncher>,
    /// Extra guest environment (GitHub credentials) for every tool run.
    pub extra_env: Vec<(String, String)>,
}

impl ToolWorkspace {
    /// Host project directory (`<workspace>/<project>`) backing `guest_cwd`.
    ///
    /// Derived from [`Self::guest_cwd`] for the Direct launcher (where the
    /// guest cwd already is the host path); for PRoot it mirrors the bind
    /// mount at guest `/workspace`. The host file tools confine every path
    /// under this directory.
    pub fn host_project_dir(&self) -> PathBuf {
        match &self.launcher {
            Some(ShellLauncher::Direct { .. }) => PathBuf::from(self.guest_cwd()),
            _ => {
                let root = self.root_path.trim().trim_matches('/');
                if root.is_empty() {
                    self.workspace.clone()
                } else {
                    self.workspace.join(root)
                }
            }
        }
    }

    /// Guest working directory, mirroring `workspace_ctx::guest_cwd_for`.
    pub fn guest_cwd(&self) -> String {
        let root = self.root_path.trim().trim_matches('/');
        match &self.launcher {
            Some(ShellLauncher::Direct { .. }) => {
                self.workspace.join(root).to_string_lossy().into_owned()
            }
            _ => format!("/workspace/{root}"),
        }
    }
}

/// Read-only builtin tool names, in schema order.
///
/// `video_frames` only stages scratch JPEGs under the git-excluded `.mesa/tmp/`
/// and deletes them before returning, so it stays available in read-only mode.
pub const READ_ONLY_TOOLS: [&str; 4] = ["list_dir", "read_file", "grep_search", video_tool::NAME];

/// Mutating builtin tool names, appended only when not read-only.
pub const MUTATING_TOOLS: [&str; 3] = ["write_file", "edit_file", "run_command"];

/// Whether `name` is a mutating builtin refused in read-only mode.
pub fn is_mutating_tool(name: &str) -> bool {
    MUTATING_TOOLS.contains(&name)
}

/// Whether `name` is any first-party builtin (read-only or mutating).
pub fn is_builtin_tool(name: &str) -> bool {
    READ_ONLY_TOOLS.contains(&name) || MUTATING_TOOLS.contains(&name)
}

/// One builtin contract before dialect shaping.
struct ToolContract {
    name: &'static str,
    description: &'static str,
    parameters: Value,
}

/// Read-only builtin contracts in schema order (always offered).
fn read_only_contracts() -> [ToolContract; 4] {
    [
        ToolContract {
            name: "list_dir",
            description: "List entries of a directory inside the project workspace.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative directory (default: project root).",
                    }
                },
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "read_file",
            description: "Read a UTF-8 text file inside the project workspace.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative file path.",
                    },
                    "start_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional 1-based first line to include.",
                    },
                    "end_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional 1-based last line to include.",
                    }
                },
                "required": ["path"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "grep_search",
            description: "Recursively search workspace text for a fixed string.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Fixed (non-regex) search string.",
                    },
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative path (default: project root).",
                    }
                },
                "required": ["pattern"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: video_tool::NAME,
            description: video_tool::DESCRIPTION,
            parameters: video_tool::parameters(),
        },
    ]
}

/// Mutating builtin contracts in schema order (offered only when writable).
fn mutating_contracts() -> [ToolContract; 3] {
    [
        ToolContract {
            name: "write_file",
            description: "Write a text file inside the project workspace, creating parents.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative file path.",
                    },
                    "content": {
                        "type": "string",
                        "description": "Complete new file content.",
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "edit_file",
            description: "Replace old_string with new_string in a workspace text file.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative file path.",
                    },
                    "old_string": {
                        "type": "string",
                        "description": "Exact text to replace.",
                    },
                    "new_string": {
                        "type": "string",
                        "description": "Replacement text.",
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "Replace every occurrence instead of the first.",
                    }
                },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "run_command",
            description: "Run a shell command in the project root inside the guest.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command run from the project root.",
                    }
                },
                "required": ["command"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// Every `(name, description, schema)` pair a set offers, builtins first.
///
/// Mutating builtins appear only when `set.read_only` is false; enabled MCP
/// tools follow sorted by name so the prompt prefix stays deterministic.
fn offered_tools(set: &ToolSet) -> Vec<(String, String, Value)> {
    let mut contracts: Vec<ToolContract> = read_only_contracts().into_iter().collect();
    if !set.read_only {
        contracts.extend(mutating_contracts());
    }
    let mut out: Vec<(String, String, Value)> = contracts
        .into_iter()
        .map(|contract| {
            (
                contract.name.to_owned(),
                contract.description.to_owned(),
                contract.parameters,
            )
        })
        .collect();
    // Deterministic prefix for prompt caching: builtins first (contract
    // order above), then MCP tools sorted by name on every request.
    let mut mcp = set.mcp.clone();
    mcp.sort_by(|left, right| left.name.cmp(&right.name));
    for tool in &mcp {
        out.push((
            tool.name.clone(),
            tool.description.clone(),
            tool.input_schema.clone(),
        ));
    }
    out
}

/// Shape `set`'s tools for one provider dialect.
///
/// Anthropic uses bare `{name, description, input_schema}` entries, OpenAI
/// wraps each in `{type: "function", function: {...}}`, and Gemini nests
/// declarations under one `function_declarations` object.
pub fn tool_schemas(set: &ToolSet, dialect: Dialect) -> Value {
    let tools = offered_tools(set);
    match dialect {
        Dialect::Anthropic => Value::Array(
            tools
                .into_iter()
                .map(|(name, description, schema)| {
                    json!({
                        "name": name,
                        "description": description,
                        "input_schema": schema,
                    })
                })
                .collect(),
        ),
        Dialect::OpenAi => Value::Array(
            tools
                .into_iter()
                .map(|(name, description, schema)| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": name,
                            "description": description,
                            "parameters": schema,
                        },
                    })
                })
                .collect(),
        ),
        Dialect::Gemini => {
            let declarations: Vec<Value> = tools
                .into_iter()
                .map(|(name, description, schema)| {
                    json!({
                        "name": name,
                        "description": description,
                        "parameters": gemini_schema(&schema),
                    })
                })
                .collect();
            json!([{ "function_declarations": declarations }])
        }
    }
}

/// Uppercase JSON-Schema `type` values for Gemini's OpenAPI subset.
fn gemini_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (key, value) in map {
                // Gemini's parameters schema rejects `additionalProperties`.
                if key == "additionalProperties" {
                    continue;
                }
                let converted = if key == "type" {
                    match value {
                        Value::String(kind) => Value::String(kind.to_ascii_uppercase()),
                        Value::Array(kinds) => Value::Array(
                            kinds
                                .iter()
                                .map(|kind| match kind {
                                    Value::String(kind) => Value::String(kind.to_ascii_uppercase()),
                                    other => other.clone(),
                                })
                                .collect(),
                        ),
                        other => other.clone(),
                    }
                } else {
                    gemini_schema(value)
                };
                out.insert(key.clone(), converted);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(gemini_schema).collect()),
        other => other.clone(),
    }
}

/// Apply the set's Quota Saver cap: ANSI-stripped head+tail compaction with
/// the omitted-line marker (see `provider::quota::head_tail_truncate`).
fn cap_output(text: &str, cap: usize) -> String {
    super::quota::head_tail_truncate(text, cap.max(1))
}

/// Confine one model-supplied path to the project root.
///
/// Absolute paths must already live under `guest_cwd` (`/workspace/<project>`
/// on the guest, or the host twin under the Direct test launcher); relative
/// paths are normalised segment by segment. Any `..` that would climb above
/// the root is rejected instead of silently clamped.
pub fn confine_path(guest_cwd: &str, raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(".".to_owned());
    }
    if raw.contains('\0') {
        return Err("path contains a NUL byte".to_owned());
    }
    let root = guest_cwd.trim_end_matches('/');
    let relative = if raw.starts_with('/') {
        if raw == root {
            ""
        } else {
            match raw
                .strip_prefix(root)
                .and_then(|tail| tail.strip_prefix('/'))
            {
                Some(tail) => tail,
                None => {
                    return Err(format!("path '{raw}' is outside the project workspace"));
                }
            }
        }
    } else {
        raw
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(format!("path '{raw}' escapes the project workspace"));
                }
            }
            segment => segments.push(segment),
        }
    }
    if segments.is_empty() {
        Ok(".".to_owned())
    } else {
        Ok(segments.join("/"))
    }
}

/// Required string argument of a tool call.
fn required_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing required string argument: {key}"))
}

/// Optional string argument, blank treated as absent.
fn optional_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|value| !value.trim().is_empty())
}

/// Successful tool result; the cap is applied once by [`execute_builtin`].
pub(super) fn ok(call: &ParsedToolCall, text: String) -> ToolResultData {
    ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: text,
        is_error: false,
        images: Vec::new(),
    }
}

/// Failed tool result; the model reads the reason and can retry differently.
pub(super) fn err(call: &ParsedToolCall, text: impl Into<String>) -> ToolResultData {
    ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: text.into(),
        is_error: true,
        images: Vec::new(),
    }
}

/// Execute one builtin tool synchronously; MCP dispatch lives in the loop.
///
/// File tools run on the host filesystem; the tool loop routes `run_command`
/// to [`run_command_async`] instead, so the synchronous `run_command` arm
/// here is only a fallback for non-async callers. Read-only sets refuse
/// mutating names here even if a gateway echoed a schema the model should
/// never have seen. All file paths pass [`confine_path`] and `safe_join`.
pub fn execute_builtin(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
) -> ToolResultData {
    let result = execute_builtin_inner(call, set, workspace);
    ToolResultData {
        content: cap_output(&result.content, set.tool_output_cap_bytes),
        ..result
    }
}

fn execute_builtin_inner(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
) -> ToolResultData {
    if set.read_only && is_mutating_tool(&call.name) {
        return err(
            call,
            format!("tool '{}' is unavailable in read-only mode", call.name),
        );
    }
    if !is_builtin_tool(&call.name) {
        return err(call, format!("unknown tool '{}'", call.name));
    }
    let Some(workspace) = workspace else {
        return err(
            call,
            "no project workspace is attached in this chat (guest PRoot unavailable)",
        );
    };
    match &call.name[..] {
        "list_dir" => tool_list_dir(call, workspace),
        "read_file" => tool_read_file(call, workspace),
        "grep_search" => tool_grep_search(call, workspace),
        video_tool::NAME => video_tool::tool_video_frames(call, workspace),
        "write_file" => tool_write_file(call, workspace),
        "edit_file" => tool_edit_file(call, workspace),
        "run_command" => tool_run_command(call, workspace),
        other => err(call, format!("unknown tool '{other}'")),
    }
}

/// Confined relative path for one call argument.
pub(super) fn confined_arg(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    raw: &str,
) -> Result<String, ToolResultData> {
    confine_path(&workspace.guest_cwd(), raw).map_err(|reason| err(call, reason))
}

/// Launch options shared by the synchronous guest helper and the async
/// `run_command` path: same fixed environment, workspace bind and cwd.
fn exec_options(workspace: &ToolWorkspace) -> LaunchOptions {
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

/// Wrap one confined shell body with `cd` into the project and an exit marker.
pub(super) fn confined_script(workspace: &ToolWorkspace, body: &str) -> String {
    format!(
        "set +e\ncd {} || exit 0\n{}\ncode=$?\nprintf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        shell_quote(&workspace.guest_cwd()),
        body
    )
}

/// Tool-error text for a non-zero guest exit (detail trimmed, never empty).
fn exit_error_text(code: Option<i32>, clean: &str) -> String {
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
fn run_checked(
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

/// Resolve a confined relative path on the host project filesystem.
///
/// [`confine_path`] has already normalised the argument textually; `safe_join`
/// then canonicalises the result (or its nearest existing ancestor for a
/// write target) and refuses anything resolving outside the project root,
/// which defeats symlink escapes for both reads and writes.
pub(super) fn host_path(workspace: &ToolWorkspace, rel: &str) -> Result<PathBuf, String> {
    safe_join(&workspace.host_project_dir(), rel)
}

/// `list_dir`: immediate host entries, sorted, directories suffixed `/`.
fn tool_list_dir(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let raw = optional_str(&call.arguments, "path").unwrap_or_default();
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let dir = match host_path(workspace, &rel) {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let read = match fs::read_dir(&dir) {
        Ok(read) => read,
        Err(reason) => return err(call, format!("cannot list '{rel}': {reason}")),
    };
    let mut lines: Vec<String> = Vec::new();
    for entry in read {
        let entry = match entry {
            Ok(entry) => entry,
            Err(reason) => return err(call, format!("cannot list '{rel}': {reason}")),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() {
            lines.push(format!("{name}/"));
        } else {
            lines.push(name);
        }
    }
    if lines.is_empty() {
        return ok(call, "(empty)".to_owned());
    }
    lines.sort();
    let truncated = lines.len() > MAX_LISTING_ENTRIES;
    lines.truncate(MAX_LISTING_ENTRIES);
    if truncated {
        lines.push(format!("[truncated at {MAX_LISTING_ENTRIES} entries]"));
    }
    ok(call, lines.join("\n"))
}

/// Read one confined host file's bytes, bounded at [`MAX_FILE_BYTES`].
fn read_host_bytes(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    rel: &str,
) -> Result<Vec<u8>, ToolResultData> {
    let target = host_path(workspace, rel).map_err(|reason| err(call, reason))?;
    let meta = fs::metadata(&target)
        .map_err(|reason| err(call, format!("cannot read '{rel}': {reason}")))?;
    if !meta.is_file() {
        return Err(err(call, format!("'{rel}' is not a file")));
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(err(call, "file exceeds the 1 MiB tool limit"));
    }
    let file = fs::File::open(&target)
        .map_err(|reason| err(call, format!("cannot read '{rel}': {reason}")))?;
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|reason| err(call, format!("cannot read '{rel}': {reason}")))?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(err(call, "file exceeds the 1 MiB tool limit"));
    }
    Ok(bytes)
}

/// Decode host file bytes as UTF-8 text; binary content is a tool error the
/// model can read and work around (the old lossy decode silently mangled it).
fn decode_host_text(call: &ParsedToolCall, bytes: Vec<u8>) -> Result<String, ToolResultData> {
    if bytes.contains(&0) {
        return Err(err(call, "file is binary or not valid UTF-8 text"));
    }
    String::from_utf8(bytes).map_err(|_| err(call, "file is binary or not valid UTF-8 text"))
}

/// `read_file`: host read bounded as a whole before truncation.
fn tool_read_file(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let raw = match required_str(&call.arguments, "path") {
        Ok(raw) => raw,
        Err(reason) => return err(call, reason),
    };
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let bytes = match read_host_bytes(call, workspace, &rel) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let text = match decode_host_text(call, bytes) {
        Ok(text) => text,
        Err(result) => return result,
    };
    match slice_line_range(call, &text) {
        Ok(view) => ok(call, view),
        Err(result) => result,
    }
}

/// Optional `start_line`/`end_line` window of `read_file` (1-based,
/// inclusive, clamped to the file). No arguments returns the whole text;
/// an inverted range is a tool error the model can correct.
fn slice_line_range(call: &ParsedToolCall, text: &str) -> Result<String, ToolResultData> {
    let start_arg = call.arguments.get("start_line").and_then(Value::as_u64);
    let end_arg = call.arguments.get("end_line").and_then(Value::as_u64);
    if start_arg.is_none() && end_arg.is_none() {
        return Ok(text.to_owned());
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = usize::try_from(start_arg.unwrap_or(1))
        .unwrap_or(usize::MAX)
        .max(1);
    let end = usize::try_from(end_arg.unwrap_or(lines.len() as u64))
        .unwrap_or(usize::MAX)
        .min(lines.len());
    if end < start && end != 0 && start <= lines.len() {
        return Err(err(call, "end_line must be >= start_line"));
    }
    if start > lines.len() || lines.is_empty() || end == 0 {
        return Ok(String::new());
    }
    let selected = &lines[start - 1..end];
    if selected.is_empty() {
        return Ok(String::new());
    }
    let mut view = selected.join("\n");
    if end < lines.len() || text.ends_with('\n') {
        view.push('\n');
    }
    Ok(view)
}

/// `grep_search`: pure-Rust recursive fixed-string search over host text.
///
/// Walks the confined start path, skipping `.git`, `node_modules` and
/// `target` directories, symlinks, binary files and files over the read
/// cap. Matches render as `path:line: text` (project-relative), capped at
/// [`MAX_GREP_MATCHES`]; the set's output cap compacts the result as usual.
fn tool_grep_search(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let pattern = match required_str(&call.arguments, "pattern") {
        Ok(pattern) => pattern,
        Err(reason) => return err(call, reason),
    };
    let raw = optional_str(&call.arguments, "path").unwrap_or_default();
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let start = match host_path(workspace, &rel) {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let meta = match fs::metadata(&start) {
        Ok(meta) => meta,
        Err(reason) => return err(call, format!("cannot search '{rel}': {reason}")),
    };
    let mut matches: Vec<String> = Vec::new();
    if meta.is_file() {
        grep_file(&start, &rel, &pattern, &mut matches);
    } else if meta.is_dir() {
        let prefix = if rel == "." {
            String::new()
        } else {
            rel.clone()
        };
        grep_dir(&start, &prefix, &pattern, &mut matches, 0);
    } else {
        return err(call, format!("'{rel}' is not a file or directory"));
    }
    if matches.is_empty() {
        ok(call, "(no matches)".to_owned())
    } else {
        ok(call, matches.join("\n"))
    }
}

/// Recursive grep walk; returns true once the match cap stops the walk.
/// Entries are visited in name order so results are deterministic, and
/// symlinks are never followed (the confined start may itself resolve
/// through one, which `safe_join` already verified stays inside).
fn grep_dir(
    dir: &Path,
    prefix: &str,
    pattern: &str,
    matches: &mut Vec<String>,
    depth: usize,
) -> bool {
    if depth > 64 {
        return false;
    }
    let mut entries: Vec<fs::DirEntry> = match fs::read_dir(dir) {
        Ok(read) => read.filter_map(Result::ok).collect(),
        Err(_) => return false,
    };
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if matches.len() >= MAX_GREP_MATCHES {
            return true;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel_path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if file_type.is_dir() {
            if GREP_SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            if grep_dir(&entry.path(), &rel_path, pattern, matches, depth + 1) {
                return true;
            }
        } else if file_type.is_file() {
            grep_file(&entry.path(), &rel_path, pattern, matches);
        }
    }
    false
}

/// Search one host file line by line, appending `path:line: text` matches
/// until the cap. Binary (NUL-bearing or non-UTF-8) and oversized files are
/// skipped silently, mirroring `grep` refusing to treat them as text.
fn grep_file(path: &Path, rel_path: &str, pattern: &str, matches: &mut Vec<String>) {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(_) => return,
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
        return;
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return,
    };
    if bytes.contains(&0) {
        return;
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => return,
    };
    for (index, line) in text.lines().enumerate() {
        if line.contains(pattern) {
            matches.push(format!("{rel_path}:{}: {line}", index + 1));
            if matches.len() >= MAX_GREP_MATCHES {
                return;
            }
        }
    }
}

/// Write bytes to one confined host file atomically (temp file + rename).
///
/// Parents are created inside the project root, then the target is
/// re-confined through `safe_join` so a pre-planted symlink component can
/// never redirect the write. The temp file lives in the target directory,
/// is created exclusively, fsynced, given the previous file's permissions
/// when it had any, and renamed over the target.
fn write_host_file(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    rel: &str,
    bytes: &[u8],
) -> Result<(), ToolResultData> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(err(call, "content exceeds the 1 MiB tool limit"));
    }
    let root = workspace.host_project_dir();
    fs::create_dir_all(&root)
        .map_err(|reason| err(call, format!("cannot create project folder: {reason}")))?;
    let target = host_path(workspace, rel).map_err(|reason| err(call, reason))?;
    if target.is_dir() {
        return Err(err(call, "path is a directory"));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|reason| err(call, format!("cannot create folder for '{rel}': {reason}")))?;
    }
    let target = host_path(workspace, rel).map_err(|reason| err(call, reason))?;
    if target.is_dir() {
        return Err(err(call, "path is a directory"));
    }
    write_atomic(&target, bytes)
        .map_err(|reason| err(call, format!("cannot write '{rel}': {reason}")))?;
    Ok(())
}

/// Temp-file-plus-rename write; see [`write_host_file`] for the confinement
/// contract. Retries exclusively-created temp names a few times so a stale
/// temp from a crashed write can never block a later one.
fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let missing = || io::Error::new(io::ErrorKind::InvalidInput, "target has no parent");
    let dir = target.parent().ok_or_else(missing)?;
    let name = target
        .file_name()
        .ok_or_else(missing)?
        .to_string_lossy()
        .into_owned();
    let mut last_err: Option<io::Error> = None;
    for _ in 0..16 {
        let temp = dir.join(format!(
            ".{name}.mesa-tmp-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(reason) if reason.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(reason) => return Err(reason),
        };
        let written = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(reason) = written {
            let _ = fs::remove_file(&temp);
            return Err(reason);
        }
        if let Ok(meta) = fs::metadata(target) {
            let _ = fs::set_permissions(&temp, meta.permissions());
        }
        match fs::rename(&temp, target) {
            Ok(()) => return Ok(()),
            Err(reason) => {
                last_err = Some(reason);
                let _ = fs::remove_file(&temp);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a temporary file",
        )
    }))
}

/// `write_file`: confined atomic host write.
fn tool_write_file(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let path = match required_str(&call.arguments, "path") {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let content = match required_str(&call.arguments, "content") {
        Ok(content) => content,
        Err(reason) => return err(call, reason),
    };
    let rel = match confined_arg(call, workspace, &path) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    if rel == "." {
        return err(call, "path is a directory");
    }
    match write_host_file(call, workspace, &rel, content.as_bytes()) {
        Ok(()) => ok(call, format!("wrote {rel} ({} bytes)", content.len())),
        Err(result) => result,
    }
}

/// `edit_file`: host read, exact Rust replacement, host rewrite.
///
/// Replacement semantics are unchanged from the guest implementation: an
/// exact `old_string` match is required, `replace_all` rewrites every
/// occurrence, otherwise only the first occurrence is replaced.
fn tool_edit_file(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let path = match required_str(&call.arguments, "path") {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let old = match required_str(&call.arguments, "old_string") {
        Ok(old) => old,
        Err(reason) => return err(call, reason),
    };
    let new = match required_str(&call.arguments, "new_string") {
        Ok(new) => new,
        Err(reason) => return err(call, reason),
    };
    if old.is_empty() {
        return err(call, "old_string must not be empty");
    }
    let rel = match confined_arg(call, workspace, &path) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let original_bytes = match read_host_bytes(call, workspace, &rel) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let original = match decode_host_text(call, original_bytes) {
        Ok(text) => text,
        Err(result) => return result,
    };
    let replace_all = call
        .arguments
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let edited = if replace_all {
        if !original.contains(&old) {
            return err(call, format!("old_string not found in {rel}"));
        }
        original.replace(&old, &new)
    } else {
        match original.find(&old) {
            Some(_) => original.replacen(&old, &new, 1),
            None => return err(call, format!("old_string not found in {rel}")),
        }
    };
    match write_host_file(call, workspace, &rel, edited.as_bytes()) {
        Ok(()) => ok(call, format!("edited {rel}")),
        Err(result) => result,
    }
}

/// `run_command` (synchronous fallback): bounded guest shell at the project
/// root, kept for non-async callers of [`execute_builtin`]. The tool loop
/// never reaches this arm — it routes `run_command` to
/// [`run_command_async`], which is immediately cancellable. This tool is
/// never offered in read-only mode and both executors refuse it there.
fn tool_run_command(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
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

/// How one async `run_command` child finished.
enum RunOutcome {
    /// Main child exited; the exit-marker code in the output decides the
    /// tool result, and any background grandchildren are swept afterwards.
    Completed,
    /// Spawning or waiting failed before a status was available.
    Failed(String),
    /// The turn's cancellation token fired (user tapped Stop).
    Cancelled,
    /// The 60 s deadline fired.
    TimedOut,
}

/// `run_command` on the async path: PRoot child raced against the turn
/// token and a 60 s deadline, so Stop aborts within ~500 ms with no
/// orphaned grandchildren (the whole process group is SIGKILLed).
/// Replace any injected GitHub token value echoed into a tool result
/// (`GH_TOKEN`/`GITHUB_TOKEN` from the workspace env) with `***`, so the
/// secret never reaches the UI pill, the persisted tool trace or a replay.
fn redact_env_token(content: &str, workspace: Option<&ToolWorkspace>) -> String {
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

pub async fn run_command_async(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
    token: &CancellationToken,
) -> ToolResultData {
    let mut result = run_command_guarded(call, set, workspace, token).await;
    // Redact injected GitHub tokens echoed into output (this ran in the
    // deleted loop executor; run_command is the only remaining execution
    // path, so it owns redaction now — secret must never reach UI/trace).
    result.content = redact_env_token(&result.content, workspace);
    ToolResultData {
        content: cap_output(&result.content, set.tool_output_cap_bytes),
        ..result
    }
}

/// Validate arguments/workspace, spawn the confined guest command in its
/// own process group, and collect its bounded output.
async fn run_command_guarded(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
    token: &CancellationToken,
) -> ToolResultData {
    if set.read_only && is_mutating_tool(&call.name) {
        return err(
            call,
            format!("tool '{}' is unavailable in read-only mode", call.name),
        );
    }
    let Some(workspace) = workspace else {
        return err(
            call,
            "no project workspace is attached in this chat (guest PRoot unavailable)",
        );
    };
    let command_text = match required_str(&call.arguments, "command") {
        Ok(command) => command,
        Err(reason) => return err(call, reason),
    };
    if command_text.trim().is_empty() {
        return err(call, "command must not be empty");
    }
    let mut tokio_command = match build_run_command(workspace, &command_text) {
        Ok(command) => command,
        Err(reason) => return err(call, format!("guest execution failed: {reason}")),
    };
    let mut child = match tokio_command.spawn() {
        Ok(child) => child,
        Err(reason) => return err(call, format!("guest execution failed: {reason}")),
    };
    let pgid = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .unwrap_or(-1);
    let out_buf = Arc::new(Mutex::new(Vec::new()));
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let out_task = spawn_drain(child.stdout.take(), out_buf.clone());
    let err_task = spawn_drain(child.stderr.take(), err_buf.clone());
    let outcome = tokio::select! {
        biased;
        _ = token.cancelled() => RunOutcome::Cancelled,
        _ = tokio::time::sleep(RUN_COMMAND_TIMEOUT) => RunOutcome::TimedOut,
        waited = child.wait() => match waited {
            Ok(_) => RunOutcome::Completed,
            Err(reason) => RunOutcome::Failed(reason.to_string()),
        },
    };
    kill_process_group(pgid);
    if !matches!(outcome, RunOutcome::Completed) {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    let (stdout, stderr) = collect_drain(out_buf, out_task, err_buf, err_task).await;
    let mut combined = String::from_utf8_lossy(&stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&stderr));
    let (clean, code) = strip_exit_marker(&combined);
    match outcome {
        RunOutcome::Completed if code == Some(0) => ok(call, clean),
        RunOutcome::Completed => err(call, exit_error_text(code, &clean)),
        RunOutcome::Failed(reason) => err(call, format!("guest execution failed: {reason}")),
        RunOutcome::Cancelled => err(call, marked_text("[cancelled]", &clean)),
        RunOutcome::TimedOut => err(call, marked_text("[timed out after 60s]", &clean)),
    }
}

/// `[marker]` prefix line plus any partial output captured before the kill.
fn marked_text(marker: &str, clean: &str) -> String {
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
fn build_run_command(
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
fn spawn_drain(
    pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
    buf: Arc<Mutex<Vec<u8>>>,
) -> tokio::task::JoinHandle<()> {
    match pipe {
        Some(pipe) => tokio::spawn(drain_bounded(pipe, buf, RUN_OUTPUT_CAP_BYTES)),
        None => tokio::spawn(drain_bounded(tokio::io::empty(), buf, RUN_OUTPUT_CAP_BYTES)),
    }
}

/// Drain one pipe to EOF into a shared bounded buffer, discarding past the
/// cap so a chatty child can never block on a full pipe or exhaust memory.
async fn drain_bounded<R>(mut reader: R, buf: Arc<Mutex<Vec<u8>>>, cap: usize)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(count) => {
                if let Ok(mut held) = buf.lock() {
                    if held.len() < cap {
                        let take = (cap - held.len()).min(count);
                        held.extend_from_slice(&chunk[..take]);
                    }
                }
            }
            Err(_) => break,
        }
    }
}

/// Wait at most [`RUN_DRAIN_GRACE`] for both pipe readers, then abort them
/// and take whatever was captured. The main child has already exited (and
/// its group been killed) by the time this runs, so a reader still alive
/// past the grace is being held open by a detached grandchild — waiting
/// for its EOF would hang the turn forever.
async fn collect_drain(
    out_buf: Arc<Mutex<Vec<u8>>>,
    out_task: tokio::task::JoinHandle<()>,
    err_buf: Arc<Mutex<Vec<u8>>>,
    err_task: tokio::task::JoinHandle<()>,
) -> (Vec<u8>, Vec<u8>) {
    let out_abort = out_task.abort_handle();
    let err_abort = err_task.abort_handle();
    let both = async move {
        let _ = out_task.await;
        let _ = err_task.await;
    };
    if tokio::time::timeout(RUN_DRAIN_GRACE, both).await.is_err() {
        out_abort.abort();
        err_abort.abort();
    }
    (take_buffer(&out_buf), take_buffer(&err_buf))
}

/// Move the captured bytes out of one drain buffer (empty if poisoned).
fn take_buffer(buf: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    buf.lock()
        .map(|mut held| std::mem::take(&mut *held))
        .unwrap_or_default()
}

/// SIGKILL a spawned child's whole process group (best effort; an already
/// empty group simply errors and is ignored).
fn kill_process_group(pgid: i32) {
    if pgid > 0 {
        // SAFETY: `pgid` is the spawned child's pid, which `pre_exec`
        // made its own process-group id; `killpg` takes scalars only.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::{json, Value};
    use tokio_util::sync::CancellationToken;

    use super::{
        confine_path, execute_builtin, is_mutating_tool, run_command_async, tool_schemas, Dialect,
        McpToolDef, ParsedToolCall, ToolSet, ToolWorkspace,
    };
    use crate::shell::ShellLauncher;

    fn names(schema: &Value, dialect: Dialect) -> Vec<String> {
        match dialect {
            Dialect::OpenAi => schema
                .as_array()
                .expect("array")
                .iter()
                .map(|tool| tool["function"]["name"].as_str().expect("name").to_owned())
                .collect(),
            Dialect::Anthropic => schema
                .as_array()
                .expect("array")
                .iter()
                .map(|tool| tool["name"].as_str().expect("name").to_owned())
                .collect(),
            Dialect::Gemini => schema[0]["function_declarations"]
                .as_array()
                .expect("declarations")
                .iter()
                .map(|tool| tool["name"].as_str().expect("name").to_owned())
                .collect(),
        }
    }

    fn pilot_def() -> McpToolDef {
        McpToolDef {
            server_id: "builtin-mesa-pilot".to_owned(),
            name: "tap".to_owned(),
            description: "Tap the screen.".to_owned(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    #[test]
    fn read_only_schema_omits_mutating_tools_in_every_dialect() {
        let read_only = ToolSet::read_only();
        let writable = ToolSet::writable();
        for dialect in [Dialect::Anthropic, Dialect::OpenAi, Dialect::Gemini] {
            let read_names = names(&tool_schemas(&read_only, dialect), dialect);
            assert_eq!(
                read_names,
                vec!["list_dir", "read_file", "grep_search", "video_frames"],
                "{dialect:?}"
            );
            let full_names = names(&tool_schemas(&writable, dialect), dialect);
            assert_eq!(
                full_names,
                vec![
                    "list_dir",
                    "read_file",
                    "grep_search",
                    "video_frames",
                    "write_file",
                    "edit_file",
                    "run_command"
                ],
                "{dialect:?}"
            );
            assert!(!read_names.iter().any(|name| name == "write_file"));
            assert!(full_names.iter().any(|name| name == "write_file"));
        }
        assert!(is_mutating_tool("run_command"));
        assert!(!is_mutating_tool("read_file"));
    }

    #[test]
    fn schema_shapes_match_each_dialect_and_include_mcp_tools() {
        let mut set = ToolSet::read_only();
        set.mcp.push(pilot_def());
        let anthropic = tool_schemas(&set, Dialect::Anthropic);
        assert_eq!(anthropic[0]["input_schema"]["type"], "object");
        assert_eq!(anthropic[4]["name"], "tap");
        let openai = tool_schemas(&set, Dialect::OpenAi);
        assert_eq!(openai[0]["type"], "function");
        assert_eq!(openai[0]["function"]["parameters"]["type"], "object");
        assert_eq!(openai[4]["function"]["name"], "tap");
        let gemini = tool_schemas(&set, Dialect::Gemini);
        assert_eq!(
            gemini[0]["function_declarations"][0]["parameters"]["type"],
            "OBJECT"
        );
        assert_eq!(gemini[0]["function_declarations"][4]["name"], "tap");
        // Gemini rejects `additionalProperties` anywhere in parameters.
        assert_no_additional_properties(&gemini);
    }

    fn assert_no_additional_properties(value: &Value) {
        match value {
            Value::Object(map) => {
                assert!(!map.contains_key("additionalProperties"), "{value}");
                for nested in map.values() {
                    assert_no_additional_properties(nested);
                }
            }
            Value::Array(items) => {
                for nested in items {
                    assert_no_additional_properties(nested);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn confinement_rejects_escapes_and_outside_absolute_paths() {
        let root = "/workspace/kml-creator";
        assert_eq!(confine_path(root, "").expect("empty"), ".");
        assert_eq!(
            confine_path(root, "src/../Cargo.toml").expect("in"),
            "Cargo.toml"
        );
        assert_eq!(
            confine_path(root, "/workspace/kml-creator/src/a.rs").expect("abs in"),
            "src/a.rs"
        );
        assert_eq!(
            confine_path(root, "/workspace/kml-creator").expect("root"),
            "."
        );
        assert!(confine_path(root, "../secret.txt").is_err());
        assert!(confine_path(root, "a/../../secret.txt").is_err());
        assert!(confine_path(root, "/etc/passwd").is_err());
        assert!(confine_path(root, "/workspace/other/x").is_err());
        assert!(confine_path(root, "/workspace/kml-creator/../secret").is_err());
        assert!(confine_path(root, "a\0b").is_err());
    }

    #[test]
    fn mcp_tools_sort_by_name_after_the_builtins() {
        let mut set = ToolSet::read_only();
        for name in ["zeta", "alpha", "mid"] {
            set.mcp.push(McpToolDef {
                server_id: "srv".to_owned(),
                name: name.to_owned(),
                description: "d".to_owned(),
                input_schema: json!({ "type": "object" }),
            });
        }
        let read_names = names(&tool_schemas(&set, Dialect::Anthropic), Dialect::Anthropic);
        assert_eq!(
            read_names,
            vec![
                "list_dir",
                "read_file",
                "grep_search",
                "video_frames",
                "alpha",
                "mid",
                "zeta"
            ]
        );
    }

    fn direct_workspace(root: &std::path::Path) -> ToolWorkspace {
        ToolWorkspace {
            workspace: root.to_path_buf(),
            root_path: "proj".to_owned(),
            launcher: Some(ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: Vec::new(),
            }),
            extra_env: Vec::new(),
        }
    }

    fn call(name: &str, arguments: Value) -> ParsedToolCall {
        ParsedToolCall {
            id: "call-1".to_owned(),
            name: name.to_owned(),
            arguments,
            thought_signature: None,
        }
    }

    #[test]
    fn read_only_executor_refuses_mutating_tools() {
        let write = call("write_file", json!({ "path": "a.txt", "content": "x" }));
        let result = execute_builtin(&write, &ToolSet::read_only(), None);
        assert!(result.is_error);
        assert!(result.content.contains("read-only"), "{}", result.content);
    }

    #[test]
    fn executor_runs_confined_tools_through_the_direct_launcher() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(project.join("src")).expect("project");
        fs::write(project.join("src/main.rs"), "fn main() {}\n").expect("seed");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::writable();

        let listed = execute_builtin(
            &call("list_dir", json!({ "path": "src/../src" })),
            &set,
            Some(&workspace),
        );
        assert!(!listed.is_error, "{}", listed.content);
        assert!(listed.content.contains("main.rs"), "{}", listed.content);

        let read = execute_builtin(
            &call("read_file", json!({ "path": "src/main.rs" })),
            &set,
            Some(&workspace),
        );
        // Exact bytes round-trip: the trailing newline survives.
        assert_eq!(read.content, "fn main() {}\n");

        let escaped = execute_builtin(
            &call("read_file", json!({ "path": "../outside.txt" })),
            &set,
            Some(&workspace),
        );
        assert!(escaped.is_error);
        assert!(escaped.content.contains("escapes"), "{}", escaped.content);

        let grep = execute_builtin(
            &call("grep_search", json!({ "pattern": "fn main" })),
            &set,
            Some(&workspace),
        );
        assert!(!grep.is_error, "{}", grep.content);
        assert!(grep.content.contains("main.rs"), "{}", grep.content);

        let written = execute_builtin(
            &call(
                "write_file",
                json!({ "path": "notes/readme.txt", "content": "hello tools" }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!written.is_error, "{}", written.content);
        assert_eq!(
            fs::read_to_string(project.join("notes/readme.txt")).expect("written"),
            "hello tools"
        );

        let edited = execute_builtin(
            &call(
                "edit_file",
                json!({
                    "path": "notes/readme.txt",
                    "old_string": "tools",
                    "new_string": "mesa",
                }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!edited.is_error, "{}", edited.content);
        assert_eq!(
            fs::read_to_string(project.join("notes/readme.txt")).expect("edited"),
            "hello mesa"
        );

        let ran = execute_builtin(
            &call("run_command", json!({ "command": "pwd; ls src" })),
            &set,
            Some(&workspace),
        );
        assert!(!ran.is_error, "{}", ran.content);
        assert!(ran.content.contains("main.rs"), "{}", ran.content);
    }

    #[test]
    fn read_file_line_ranges_slice_and_validate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(project.join("notes")).expect("notes");
        fs::write(project.join("notes/multi.txt"), "l1\nl2\nl3\nl4\n").expect("seed");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::read_only();
        let ranged = execute_builtin(
            &call(
                "read_file",
                json!({ "path": "notes/multi.txt", "start_line": 2, "end_line": 3 }),
            ),
            &set,
            Some(&workspace),
        );
        assert_eq!(ranged.content, "l2\nl3\n");
        let tailed = execute_builtin(
            &call(
                "read_file",
                json!({ "path": "notes/multi.txt", "start_line": 3 }),
            ),
            &set,
            Some(&workspace),
        );
        assert_eq!(tailed.content, "l3\nl4\n");
        let inverted = execute_builtin(
            &call(
                "read_file",
                json!({ "path": "notes/multi.txt", "start_line": 3, "end_line": 2 }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(inverted.is_error, "{}", inverted.content);
    }

    #[test]
    fn executor_caps_results_at_the_set_output_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).expect("project");
        let body: String = (0..200).map(|index| format!("line {index}\n")).collect();
        fs::write(project.join("big.txt"), &body).expect("seed");
        let workspace = direct_workspace(dir.path());
        let mut set = ToolSet::read_only();
        set.tool_output_cap_bytes = 300;
        let read = execute_builtin(
            &call("read_file", json!({ "path": "big.txt" })),
            &set,
            Some(&workspace),
        );
        assert!(!read.is_error, "{}", read.content);
        assert!(read.content.len() <= 300, "len {}", read.content.len());
        assert!(read.content.contains("200 lines total"), "{}", read.content);
        assert!(read.content.starts_with("line 0\n"), "{}", read.content);
        assert!(read.content.ends_with("line 199\n"), "{}", read.content);
    }

    #[test]
    fn executor_preserves_bytes_and_chunks_large_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(project.join("notes")).expect("project");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::writable();

        // Edits preserve leading whitespace, blank lines and the final
        // newline byte-for-byte (the old line-joining read corrupted them).
        let seeded = execute_builtin(
            &call(
                "write_file",
                json!({
                    "path": "notes/exact.txt",
                    "content": "\n  indented\nsecond line\n",
                }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!seeded.is_error, "{}", seeded.content);
        let exact = execute_builtin(
            &call(
                "edit_file",
                json!({
                    "path": "notes/exact.txt",
                    "old_string": "second",
                    "new_string": "third",
                }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!exact.is_error, "{}", exact.content);
        assert_eq!(
            fs::read_to_string(project.join("notes/exact.txt")).expect("exact"),
            "\n  indented\nthird line\n"
        );

        // Writes past one `MAX_ARG_STRLEN`-sized script argument are
        // chunked, so a >128 KiB payload still lands intact.
        let big = "x".repeat(150_000);
        let chunked = execute_builtin(
            &call(
                "write_file",
                json!({ "path": "notes/big.txt", "content": big }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!chunked.is_error, "{}", chunked.content);
        assert_eq!(
            fs::read(project.join("notes/big.txt")).expect("big").len(),
            150_000
        );

        // A symlink out of the project is refused for reads.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hostname", project.join("notes/escape"))
                .expect("link");
            let escaped = execute_builtin(
                &call("read_file", json!({ "path": "notes/escape" })),
                &set,
                Some(&workspace),
            );
            assert!(escaped.is_error, "{}", escaped.content);
            assert!(escaped.content.contains("outside"), "{}", escaped.content);
        }
    }

    #[test]
    fn host_tools_reject_traversal_and_absolute_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).expect("project");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::writable();

        for arguments in [
            json!({ "path": "../evil.txt", "content": "x" }),
            json!({ "path": "/etc/mesa-evil.txt", "content": "x" }),
            json!({ "path": "notes/../../evil.txt", "content": "x" }),
        ] {
            let written = execute_builtin(
                &call("write_file", arguments.clone()),
                &set,
                Some(&workspace),
            );
            assert!(written.is_error, "{arguments}: {}", written.content);
        }
        assert!(!dir.path().join("evil.txt").exists());

        let listed = execute_builtin(
            &call("list_dir", json!({ "path": "../" })),
            &set,
            Some(&workspace),
        );
        assert!(listed.is_error, "{}", listed.content);

        let edited = execute_builtin(
            &call(
                "edit_file",
                json!({ "path": "../evil.txt", "old_string": "a", "new_string": "b" }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(edited.is_error, "{}", edited.content);
    }

    #[cfg(unix)]
    #[test]
    fn host_tools_reject_symlinks_escaping_the_root_for_read_and_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        let outside_dir = dir.path().join("outside-dir");
        fs::create_dir_all(&project).expect("project");
        fs::create_dir_all(&outside_dir).expect("outside dir");
        let outside_file = dir.path().join("outside.txt");
        fs::write(&outside_file, "secret").expect("outside file");
        fs::write(outside_dir.join("secret.txt"), "secret").expect("outside seed");
        std::os::unix::fs::symlink(&outside_file, project.join("link.txt")).expect("file link");
        std::os::unix::fs::symlink(&outside_dir, project.join("linkdir")).expect("dir link");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::writable();

        let read = execute_builtin(
            &call("read_file", json!({ "path": "link.txt" })),
            &set,
            Some(&workspace),
        );
        assert!(read.is_error, "{}", read.content);
        assert!(read.content.contains("outside"), "{}", read.content);

        let written = execute_builtin(
            &call(
                "write_file",
                json!({ "path": "link.txt", "content": "pwned" }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(written.is_error, "{}", written.content);
        assert_eq!(
            fs::read_to_string(&outside_file).expect("outside untouched"),
            "secret"
        );

        let nested = execute_builtin(
            &call(
                "write_file",
                json!({ "path": "linkdir/new.txt", "content": "pwned" }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(nested.is_error, "{}", nested.content);
        assert!(!outside_dir.join("new.txt").exists());

        let nested_read = execute_builtin(
            &call("read_file", json!({ "path": "linkdir/secret.txt" })),
            &set,
            Some(&workspace),
        );
        assert!(nested_read.is_error, "{}", nested_read.content);
    }

    #[test]
    fn grep_search_finds_matches_and_skips_vcs_and_vendor_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(project.join("src")).expect("src");
        fs::create_dir_all(project.join(".git")).expect("git");
        fs::create_dir_all(project.join("node_modules/pkg")).expect("vendor");
        fs::create_dir_all(project.join("target")).expect("target");
        fs::write(project.join("src/main.rs"), "fn needle() {}\n").expect("seed src");
        fs::write(project.join("notes.txt"), "a needle here\nsecond line\n").expect("seed");
        fs::write(project.join(".git/config"), "needle in git\n").expect("seed git");
        fs::write(project.join("node_modules/pkg/index.js"), "needle vendor\n").expect("v");
        fs::write(project.join("target/build.rs"), "needle build\n").expect("seed target");
        let mut blob = vec![0u8];
        blob.extend_from_slice(b"needle in binary\n");
        fs::write(project.join("blob.bin"), blob).expect("seed blob");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::read_only();

        let grep = execute_builtin(
            &call("grep_search", json!({ "pattern": "needle" })),
            &set,
            Some(&workspace),
        );
        assert!(!grep.is_error, "{}", grep.content);
        assert!(
            grep.content.contains("src/main.rs:1: fn needle() {}"),
            "{}",
            grep.content
        );
        assert!(
            grep.content.contains("notes.txt:1: a needle here"),
            "{}",
            grep.content
        );
        assert!(!grep.content.contains(".git"), "{}", grep.content);
        assert!(!grep.content.contains("node_modules"), "{}", grep.content);
        assert!(!grep.content.contains("target/"), "{}", grep.content);
        assert!(!grep.content.contains("blob.bin"), "{}", grep.content);

        let scoped = execute_builtin(
            &call(
                "grep_search",
                json!({ "pattern": "needle", "path": "notes.txt" }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!scoped.is_error, "{}", scoped.content);
        assert!(scoped.content.contains("notes.txt"), "{}", scoped.content);
        assert!(!scoped.content.contains("main.rs"), "{}", scoped.content);

        let none = execute_builtin(
            &call("grep_search", json!({ "pattern": "absent-token-xyz" })),
            &set,
            Some(&workspace),
        );
        assert!(!none.is_error, "{}", none.content);
        assert_eq!(none.content, "(no matches)");
    }

    #[test]
    fn edit_file_replaces_first_occurrence_only_unless_replace_all() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).expect("project");
        fs::write(project.join("tok.txt"), "tok tok tok\n").expect("seed");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::writable();

        let first = execute_builtin(
            &call(
                "edit_file",
                json!({ "path": "tok.txt", "old_string": "tok", "new_string": "rep" }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!first.is_error, "{}", first.content);
        assert_eq!(
            fs::read_to_string(project.join("tok.txt")).expect("after first"),
            "rep tok tok\n"
        );

        let all = execute_builtin(
            &call(
                "edit_file",
                json!({
                    "path": "tok.txt",
                    "old_string": "tok",
                    "new_string": "rep",
                    "replace_all": true,
                }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(!all.is_error, "{}", all.content);
        assert_eq!(
            fs::read_to_string(project.join("tok.txt")).expect("after all"),
            "rep rep rep\n"
        );

        let missing = execute_builtin(
            &call(
                "edit_file",
                json!({ "path": "tok.txt", "old_string": "absent", "new_string": "x" }),
            ),
            &set,
            Some(&workspace),
        );
        assert!(missing.is_error, "{}", missing.content);
        assert!(missing.content.contains("not found"), "{}", missing.content);
    }

    #[tokio::test]
    async fn async_run_command_returns_output_and_exit_codes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).expect("project");
        let workspace = direct_workspace(dir.path());
        let set = ToolSet::writable();

        let ran = run_command_async(
            &call("run_command", json!({ "command": "echo hello-async" })),
            &set,
            Some(&workspace),
            &CancellationToken::new(),
        )
        .await;
        assert!(!ran.is_error, "{}", ran.content);
        assert!(ran.content.contains("hello-async"), "{}", ran.content);

        let failed = run_command_async(
            &call("run_command", json!({ "command": "echo oops; exit 3" })),
            &set,
            Some(&workspace),
            &CancellationToken::new(),
        )
        .await;
        assert!(failed.is_error, "{}", failed.content);
        assert!(failed.content.contains("exit 3"), "{}", failed.content);
        assert!(failed.content.contains("oops"), "{}", failed.content);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_cancel_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).expect("project");
        let workspace = direct_workspace(dir.path());
        let token = CancellationToken::new();
        let call = call(
            "run_command",
            json!({
                "command": "read -r _a _b _c _d pgrp _f < /proc/self/stat; \
                            printf %s \"$pgrp\" > pgid.txt; sleep 30 & sleep 30",
            }),
        );
        let tools = ToolSet::writable();
        let fut = run_command_async(&call, &tools, Some(&workspace), &token);
        tokio::pin!(fut);
        let pgid_path = project.join("pgid.txt");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if pgid_path.exists() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "run_command child never started"
            );
            tokio::select! {
                biased;
                done = &mut fut => panic!("run_command finished before cancel: {done:?}"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
        }
        let pgid: i32 = fs::read_to_string(&pgid_path)
            .expect("pgid file")
            .trim()
            .parse()
            .expect("pgid is numeric");
        token.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_millis(500), &mut fut)
            .await
            .expect("cancelled run_command must return within 500 ms");
        assert!(result.is_error, "{}", result.content);
        assert!(result.content.contains("[cancelled]"), "{}", result.content);
        // The whole group (leader, inner shell and both sleeps) is gone:
        // a group existence probe fails. Poll briefly for init to reap
        // orphans before asserting.
        let mut dead = false;
        for _ in 0..100 {
            // SAFETY: `kill` with scalar args only; -1/ESRCH means the
            // process group no longer exists.
            let probe = unsafe { libc::kill(-pgid, 0) };
            if probe == -1 {
                dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(dead, "process group {pgid} still alive after cancel");
    }
}
