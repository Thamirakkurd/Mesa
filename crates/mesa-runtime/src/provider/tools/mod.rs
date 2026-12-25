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
use crate::git::read_guest_output;
use crate::own_tasks::{self, DeskLink};
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::util::args::{optional_str, required_str};
use crate::util::shell::shell_quote;

mod command;
mod confine;
mod fs_tools;
mod schema;

#[cfg(test)]
mod tests;

pub(crate) use command::run_guest;
use command::*;
pub use confine::confine_path;
use fs_tools::*;
pub use schema::{is_mutating_pilot_tool, tool_schemas};

/// Cap on a file read back for an in-host edit or one write payload (1 MiB).
const MAX_FILE_BYTES: usize = 1024 * 1024;

/// Match lines collected by one `grep_search` before the walk stops.
const MAX_GREP_MATCHES: usize = 500;

/// Directory names the pure-Rust grep walk never descends into.
const GREP_SKIP_DIRS: [&str; 3] = [".git", "node_modules", "target"];

/// A command may take so many seconds, unless the model asks for more.
const RUN_SECONDS: u64 = 60;
const MOST_SECONDS: u64 = 900;

/// Per-stream bound on captured `run_command` output (2 × 256 KiB max).
const RUN_OUTPUT_CAP_BYTES: usize = 256 * 1024;

/// Bytes of a stream's *tail* kept past [`RUN_OUTPUT_CAP_BYTES`], so the
/// trailing `@@MESA_EXIT <code>` sentinel survives a flood of output.
const RUN_TAIL_KEEP_BYTES: usize = 8 * 1024;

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
    /// Only the tools that read and change files: a change in Draft UI needs no others, and
    /// every tool that is offered costs tokens.
    pub files_only: bool,
    /// Enabled MCP tools appended after the builtins.
    pub mcp: Vec<McpToolDef>,
    /// Per-result byte cap for head+tail compaction (Quota Saver, default
    /// 6144); applied to every builtin/MCP result of the turn.
    pub tool_output_cap_bytes: usize,
    /// Owning generation (assistant message id) for `mesa-pilot`
    /// left-Mesa attribution; `None` outside the API chat path.
    pub gen_tag: Option<String>,
    /// The generation that owns this turn's `mesa-pilot` calls, bound by the
    /// generation task (it alone knows its generation id and token). A user
    /// Stop cancels the owner's token, so the stopped request can never act
    /// again however it asks (new call, model reply, retry, continuation).
    pub pilot_owner: Option<crate::pilot::PilotOwner>,
    /// The state of the project before this turn. Tools that can change files wait for it.
    pub before: Option<crate::git::BeforeTurn>,
    /// Lets the model wake up again and start tasks.
    pub desk: Option<DeskLink>,
    /// The chat has no project, so there is nothing for the other tools.
    pub only_desk: bool,
}

impl ToolSet {
    /// A writable set with no MCP tools.
    pub fn writable() -> Self {
        Self {
            read_only: false,
            files_only: false,
            mcp: Vec::new(),
            tool_output_cap_bytes: default_tool_output_cap(),
            gen_tag: None,
            pilot_owner: None,
            before: None,
            desk: None,
            only_desk: false,
        }
    }

    /// For a chat without a project.
    pub fn desk_only(desk: DeskLink) -> Self {
        Self {
            desk: Some(desk),
            only_desk: true,
            ..Self::read_only()
        }
    }

    /// A read-only set with no MCP tools.
    pub fn read_only() -> Self {
        Self {
            read_only: true,
            files_only: false,
            mcp: Vec::new(),
            tool_output_cap_bytes: default_tool_output_cap(),
            gen_tag: None,
            pilot_owner: None,
            before: None,
            desk: None,
            only_desk: false,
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
pub const READ_ONLY_TOOLS: [&str; 5] = [
    "list_dir",
    "read_file",
    "grep_search",
    video_tool::NAME,
    STEPS_TOOL,
];

/// Keeps the list of the work that the user sees above the text box.
pub const STEPS_TOOL: &str = "update_steps";

/// Mutating builtin tool names, appended only when not read-only.
pub const MUTATING_TOOLS: [&str; 3] = ["write_file", "edit_file", "run_command"];

/// Whether a call of `name` can change something, going by its name. MCP tools and those of
/// a CLI may do anything.
pub fn is_acting(name: &str) -> bool {
    !READ_ONLY_TOOLS.contains(&name) && !own_tasks::is_tool(name)
}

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
    if call.name == STEPS_TOOL {
        // The page reads the list out of the call itself.
        return ok(call, "The user sees the list.".to_owned());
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

/// Wrap one confined shell body with `cd` into the project and an exit marker.
pub(super) fn confined_script(workspace: &ToolWorkspace, body: &str) -> String {
    format!(
        "set +e\ncd {} || {{ code=1; printf '\\n@@MESA_EXIT %d\\n' \"$code\"; exit \"$code\"; }}\n{}\ncode=$?\nprintf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        shell_quote(&workspace.guest_cwd()),
        body
    )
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

/// How one async `run_command` child finished.
enum RunOutcome {
    /// Main child exited; the exit-marker code in the output decides the
    /// tool result, and any background grandchildren are swept afterwards.
    Completed,
    /// Spawning or waiting failed before a status was available.
    Failed(String),
    /// The turn's cancellation token fired (user tapped Stop).
    Cancelled,
    /// It took longer than so many seconds.
    TimedOut(u64),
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
    let asked = call
        .arguments
        .get("seconds")
        .and_then(|seconds| seconds.as_u64());
    let seconds = asked.unwrap_or(RUN_SECONDS).clamp(1, MOST_SECONDS);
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
        _ = tokio::time::sleep(Duration::from_secs(seconds)) => RunOutcome::TimedOut(seconds),
        waited = child.wait() => match waited {
            Ok(_) => RunOutcome::Completed,
            // The daemon's `waitpid(-1)` reaper may collect the status first;
            // the in-band sentinel then supplies the exit code.
            Err(reason) if reason.raw_os_error() == Some(libc::ECHILD) => RunOutcome::Completed,
            Err(reason) => RunOutcome::Failed(reason.to_string()),
        },
    };
    kill_process_group(pgid);
    if !matches!(outcome, RunOutcome::Completed) {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    let (stdout, stderr) = collect_drain(out_buf, out_task, err_buf, err_task).await;
    let (clean, code) = read_guest_output(&stdout, &stderr);
    match outcome {
        RunOutcome::Completed if code == Some(0) => ok(call, clean),
        RunOutcome::Completed => err(call, exit_error_text(code, &clean)),
        RunOutcome::Failed(reason) => err(call, format!("guest execution failed: {reason}")),
        RunOutcome::Cancelled => err(call, marked_text("[cancelled]", &clean)),
        RunOutcome::TimedOut(seconds) => err(
            call,
            marked_text(&format!("[timed out after {seconds}s]"), &clean),
        ),
    }
}

/// Append `chunk` to a buffer holding the first `cap` bytes followed by a
/// rolling tail of at most [`RUN_TAIL_KEEP_BYTES`], so the end of the output
/// (and its exit sentinel) is never lost while memory stays bounded.
pub(super) fn push_bounded(held: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    let mut rest = chunk;
    if held.len() < cap {
        let take = (cap - held.len()).min(rest.len());
        held.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
    }
    if rest.is_empty() {
        return;
    }
    held.extend_from_slice(rest);
    let tail_len = held.len() - cap;
    if tail_len > RUN_TAIL_KEEP_BYTES {
        held.drain(cap..cap + (tail_len - RUN_TAIL_KEEP_BYTES));
    }
}

/// Drain one pipe to EOF into a shared bounded buffer (head plus rolling
/// tail), so a chatty child can never block on a full pipe or exhaust memory.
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
                    push_bounded(&mut held, &chunk[..count], cap);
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
