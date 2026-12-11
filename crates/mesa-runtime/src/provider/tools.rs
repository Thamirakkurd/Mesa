//! Workspace tool contracts, schema emission and the PRoot tool executor.
//!
//! Direct API models run outside the guest, so Mesa lends them a small set
//! of scoped tools. Read tools are always offered; write tools appear only
//! when the set is not read-only. Every builtin runs through the configured
//! shell launcher inside `/workspace/<project>` after pure path confinement,
//! and every output is compacted to the set's Quota Saver byte cap.

use std::path::{Path, PathBuf};
use std::process::Command;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

use crate::git::strip_exit_marker;
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::ubuntu::cstrings_to_args;

/// Cap on a file read back for an in-guest edit or one write payload (1 MiB).
const MAX_FILE_BYTES: usize = 1024 * 1024;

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
    /// When true only `list_dir`, `read_file` and `grep_search` are offered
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
pub const READ_ONLY_TOOLS: [&str; 3] = ["list_dir", "read_file", "grep_search"];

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
fn read_only_contracts() -> [ToolContract; 3] {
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

/// Quote a value for a POSIX shell script.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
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
fn ok(call: &ParsedToolCall, text: String) -> ToolResultData {
    ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: text,
        is_error: false,
        images: Vec::new(),
    }
}

/// Failed tool result; the model reads the reason and can retry differently.
fn err(call: &ParsedToolCall, text: impl Into<String>) -> ToolResultData {
    ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: text.into(),
        is_error: true,
        images: Vec::new(),
    }
}

/// Execute one builtin tool inside the guest; MCP dispatch lives in the loop.
///
/// Read-only sets refuse mutating names here even if a gateway echoed a schema
/// the model should never have seen. All file paths pass [`confine_path`].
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
        "write_file" => tool_write_file(call, workspace),
        "edit_file" => tool_edit_file(call, workspace),
        "run_command" => tool_run_command(call, workspace),
        other => err(call, format!("unknown tool '{other}'")),
    }
}

/// Confined relative path for one call argument.
fn confined_arg(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    raw: &str,
) -> Result<String, ToolResultData> {
    confine_path(&workspace.guest_cwd(), raw).map_err(|reason| err(call, reason))
}

/// Run one guest script, returning its in-band exit code and combined output.
///
/// Mirrors `git::run_git` / `workspace_ctx`: the exec plan supplies argv and
/// environment and the script rides the trailing `-c`, so the Direct (host
/// test) launcher takes the same path as PRoot.
pub(crate) fn run_guest(
    workspace: &ToolWorkspace,
    script: &str,
) -> Result<(Option<i32>, String), String> {
    let launcher = workspace
        .launcher
        .as_ref()
        .ok_or_else(|| "guest shell launcher unavailable".to_owned())?;
    let guest_cwd = workspace.guest_cwd();
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: Some(workspace.workspace.clone()),
        guest_cwd: Some(guest_cwd),
        exec: None,
        extra_env: workspace.extra_env.clone(),
    };
    let plan = build_exec_plan(launcher, &options).map_err(|err| err.to_string())?;
    let mut command = Command::new(plan.program.to_string_lossy().as_ref());
    command.args(cstrings_to_args(&plan.argv).iter().skip(1));
    command.arg("-c").arg(script);
    command.env_clear();
    for entry in &plan.envp {
        let text = entry.to_string_lossy();
        if let Some((key, value)) = text.split_once('=') {
            command.env(key, value);
        }
    }
    let output = command.output().map_err(|err| err.to_string())?;
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    let (clean, code) = strip_exit_marker(&combined);
    Ok((code, clean))
}

/// Wrap one confined shell body with `cd` into the project and an exit marker.
fn confined_script(workspace: &ToolWorkspace, body: &str) -> String {
    format!(
        "set +e\ncd {} || exit 0\n{}\ncode=$?\nprintf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        shell_quote(&workspace.guest_cwd()),
        body
    )
}

/// Run a confined body and map a non-zero guest exit to a tool error.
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
        let detail = clean.trim();
        let shown = if detail.is_empty() {
            format!("exit {}", code.unwrap_or(-1))
        } else {
            format!("exit {}: {}", code.unwrap_or(-1), detail)
        };
        Err(err(call, shown))
    }
}

/// `list_dir`: one confined `ls -1A`.
fn tool_list_dir(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let raw = optional_str(&call.arguments, "path").unwrap_or_default();
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    if let Err(result) = check_resolved_inside(call, workspace, &rel) {
        return result;
    }
    let body = format!("timeout -k 2 10 ls -1A -- {}", shell_quote(&rel));
    match run_checked(call, workspace, &body) {
        Ok(text) if text.trim().is_empty() => ok(call, "(empty)".to_owned()),
        Ok(text) => ok(call, text),
        Err(result) => result,
    }
}

/// Refuse a confined path whose symlink resolution leaves the project.
///
/// Textual confinement ([`confine_path`]) cannot see a symlink inside a
/// cloned repo pointing at e.g. `/root/.dsh/.credentials.yaml`; resolving
/// with `readlink -f` in the guest closes that hole for read tools. When
/// `readlink` is unavailable the check fails closed.
fn check_resolved_inside(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    rel: &str,
) -> Result<(), ToolResultData> {
    let root = workspace.guest_cwd();
    let body = format!(
        "resolved=$(readlink -f -- {} 2>/dev/null) || exit 3\n\
         case \"$resolved\" in {}|{}/*) ;; \
         *) echo \"path resolves outside the project workspace\"; exit 3;; esac",
        shell_quote(rel),
        shell_quote(&root),
        shell_quote(&root)
    );
    run_checked(call, workspace, &body)?;
    Ok(())
}

/// `read_file`: one confined `cat`, bounded as a whole before truncation.
fn tool_read_file(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let raw = match required_str(&call.arguments, "path") {
        Ok(raw) => raw,
        Err(reason) => return err(call, reason),
    };
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let bytes = match read_guest_bytes(call, workspace, &rel) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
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

/// Read one confined file's exact bytes via a base64 round-trip.
///
/// Plain `cat` through the exit-marker stripper joins lines and trims, which
/// corrupts edits (lost trailing newline, leading blank lines, CRLF). The
/// guest caps the stream at [`MAX_FILE_BYTES`] + 1 so callers can enforce
/// the limit, and `base64` output survives the stripper untouched.
fn read_guest_bytes(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    rel: &str,
) -> Result<Vec<u8>, ToolResultData> {
    check_resolved_inside(call, workspace, rel)?;
    // The whole pipeline runs under `timeout` so a FIFO or special file
    // cannot hang the turn, and its exit code (124 on timeout) surfaces
    // through `run_checked` instead of the last pipeline stage's status.
    let pipeline = format!(
        "cat -- {} | head -c {} | base64",
        shell_quote(rel),
        MAX_FILE_BYTES + 1
    );
    let body = format!("timeout -k 2 10 sh -c {}", shell_quote(&pipeline));
    let encoded = run_checked(call, workspace, &body)?;
    let compact: String = encoded.chars().filter(|ch| !ch.is_whitespace()).collect();
    STANDARD
        .decode(compact.as_bytes())
        .map_err(|_| err(call, "guest returned undecodable file content"))
}

/// `grep_search`: fixed-string recursive grep; exit 1 means no matches.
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
    if let Err(result) = check_resolved_inside(call, workspace, &rel) {
        return result;
    }
    let body = format!(
        "timeout -k 2 30 grep -rnF -e {} -- {}",
        shell_quote(&pattern),
        shell_quote(&rel)
    );
    let script = confined_script(workspace, &body);
    let (code, clean) = match run_guest(workspace, &script) {
        Ok(pair) => pair,
        Err(reason) => return err(call, format!("guest execution failed: {reason}")),
    };
    match code {
        Some(0) => ok(call, clean),
        Some(1) => ok(call, "(no matches)".to_owned()),
        other => err(
            call,
            format!("exit {}: {}", other.unwrap_or(-1), clean.trim()),
        ),
    }
}

/// Parent directory of a confined relative path (`"."` at the root).
fn parent_of(rel: &str) -> &str {
    match Path::new(rel).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_str().unwrap_or("."),
        _ => ".",
    }
}

/// Per-command raw chunk for [`write_guest_file`] (24 KiB of file bytes).
const WRITE_CHUNK_BYTES: usize = 24 * 1024;

/// Write bytes to one confined guest file via chunked base64 payloads.
///
/// One `-c` argument is capped near 128 KiB (`MAX_ARG_STRLEN`), so a whole
/// 1 MiB payload in a single script would fail with "Argument list too
/// long". Writing in 24 KiB chunks (the first truncates, the rest append)
/// keeps every script far below the cap; parents are created in the guest.
fn write_guest_file(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    rel: &str,
    bytes: &[u8],
) -> Result<(), ToolResultData> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(err(call, "content exceeds the 1 MiB tool limit"));
    }
    let parent = parent_of(rel);
    let mkdir = format!("mkdir -p {}", shell_quote(parent));
    run_checked(call, workspace, &mkdir)?;
    // Parents now exist, so symlink resolution is meaningful: refuse to
    // write through a symlink (file or parent dir) leaving the project.
    check_resolved_inside(call, workspace, rel)?;
    if bytes.is_empty() {
        let truncate = format!(": > {}", shell_quote(rel));
        run_checked(call, workspace, &truncate)?;
        return Ok(());
    }
    for (index, chunk) in bytes.chunks(WRITE_CHUNK_BYTES).enumerate() {
        let op = if index == 0 { ">" } else { ">>" };
        let body = format!(
            "printf %s {} | base64 -d {} {}",
            shell_quote(&STANDARD.encode(chunk)),
            op,
            shell_quote(rel)
        );
        run_checked(call, workspace, &body)?;
    }
    Ok(())
}

/// `write_file`: confined base64 write.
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
    match write_guest_file(call, workspace, &rel, content.as_bytes()) {
        Ok(()) => ok(call, format!("wrote {rel} ({} bytes)", content.len())),
        Err(result) => result,
    }
}

/// `edit_file`: guest read, exact Rust replacement, guest rewrite.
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
    let original_bytes = match read_guest_bytes(call, workspace, &rel) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    if original_bytes.len() > MAX_FILE_BYTES {
        return err(call, "file exceeds the 1 MiB tool limit");
    }
    let original = match String::from_utf8(original_bytes) {
        Ok(text) => text,
        Err(_) => return err(call, "file is not valid UTF-8 text"),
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
    match write_guest_file(call, workspace, &rel, edited.as_bytes()) {
        Ok(()) => ok(call, format!("edited {rel}")),
        Err(result) => result,
    }
}

/// `run_command`: bounded guest shell at the project root.
///
/// The script `cd`s into the confined root first; a `timeout` wrapper keeps a
/// wedged command from consuming the whole turn. This tool is never offered
/// in read-only mode and the executor refuses it there as well.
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::{json, Value};

    use super::{
        confine_path, execute_builtin, is_mutating_tool, tool_schemas, Dialect, McpToolDef,
        ParsedToolCall, ToolSet, ToolWorkspace,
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
                vec!["list_dir", "read_file", "grep_search"],
                "{dialect:?}"
            );
            let full_names = names(&tool_schemas(&writable, dialect), dialect);
            assert_eq!(
                full_names,
                vec![
                    "list_dir",
                    "read_file",
                    "grep_search",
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
        assert_eq!(anthropic[3]["name"], "tap");
        let openai = tool_schemas(&set, Dialect::OpenAi);
        assert_eq!(openai[0]["type"], "function");
        assert_eq!(openai[0]["function"]["parameters"]["type"], "object");
        assert_eq!(openai[3]["function"]["name"], "tap");
        let gemini = tool_schemas(&set, Dialect::Gemini);
        assert_eq!(
            gemini[0]["function_declarations"][0]["parameters"]["type"],
            "OBJECT"
        );
        assert_eq!(gemini[0]["function_declarations"][3]["name"], "tap");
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
}
