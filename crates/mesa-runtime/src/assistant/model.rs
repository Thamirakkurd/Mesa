//! The real planner model: Mesa's own provider adapters over HTTP SSE.
//!
//! No shell, no PRoot: the request is built by the provider's [`ProviderAdapter`]
//! and the stream is decoded by its [`StreamParser`], exactly like a chat turn.
//! Text deltas are handed to the planner as they arrive, which is what makes
//! line-by-line dispatch possible.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::StreamExt;
use mesa_proto::{HarnessId, MessageStatus, PermissionDecision};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio_util::sync::CancellationToken;

use crate::assistant::planner::{BoxFuture, PlannerModel, PlannerPrompt};
use crate::generation::GenEventKind;
use crate::harness::{
    self, decision_frame, error_frame, parse_control_line, ClaudeParser, ControlLine, HarnessEvent,
    HarnessParser, HarnessRun,
};
use crate::local_llm::ProviderStream;
use crate::pilot::PilotService;
use crate::provider::{
    apply_gateway_headers, pump_sse, ChatTurn, ChunkSource, GenerationRequest, ProviderAdapter,
    PumpOutcome, StreamEvent,
};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

/// Idle timeout for one model stream.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// Screenshots that stay on the phone for a CLI. Older ones are written over.
const PICTURES_KEPT: u32 = 4;

/// How one reply should come about.
#[derive(Default)]
struct Extras {
    grammar: Option<String>,
    careful: bool,
}

/// Everything needed to talk to one provider.
pub struct ProviderPlannerModel {
    adapter: Box<dyn ProviderAdapter>,
    request: GenerationRequest,
    client: reqwest::Client,
    cancel: CancellationToken,
    local_llm: Option<crate::local_llm::LocalLlmEnsure>,
    /// This model's chat template cannot be combined with a grammar.
    no_grammar: AtomicBool,
}

impl ProviderPlannerModel {
    /// Build a model for `request` against `adapter`.
    pub fn new(adapter: Box<dyn ProviderAdapter>, request: GenerationRequest) -> Self {
        Self {
            adapter,
            request,
            client: crate::generation::build_client(),
            cancel: CancellationToken::new(),
            local_llm: None,
            no_grammar: AtomicBool::new(false),
        }
    }

    /// Bind this model to the active run's cancellation token.
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Acquire the native GGUF worker for each turn, restarting it if Android killed it.
    pub fn with_local_llm(mut self, ensure: Option<crate::local_llm::LocalLlmEnsure>) -> Self {
        self.local_llm = ensure;
        self
    }

    /// Stream one request built from `turns` and an optional screenshot frame.
    ///
    /// An on-phone reply must follow `grammar`. A few chat templates refuse a
    /// grammar, so that one failure is retried without it.
    fn stream_turns<'a>(
        &'a self,
        turns: Vec<ChatTurn>,
        frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        mut extras: Extras,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            extras.grammar = extras.grammar.filter(|_| {
                crate::provider::is_local_provider(&self.request.provider_id)
                    && !self.no_grammar.load(Ordering::Acquire)
            });
            if extras.grammar.is_none() {
                return self.stream_once(turns, frame, extras, on_delta).await;
            }
            let careful = extras.careful;
            let mut wrote = false;
            let result = {
                let mut watch = |chunk: &str| {
                    wrote |= !chunk.trim().is_empty();
                    on_delta(chunk);
                };
                self.stream_once(turns.clone(), frame.clone(), extras, &mut watch)
                    .await
            };
            match result {
                Err(err) if super::speed::is_format_error(&err) => {
                    self.no_grammar.store(true, Ordering::Release);
                    if wrote {
                        // The words arrived. Only the final format check failed.
                        return Ok(());
                    }
                    log::info!("assistant: this model's template refuses a grammar");
                    let extras = Extras {
                        careful,
                        grammar: None,
                    };
                    self.stream_once(turns, frame, extras, on_delta).await
                }
                result => result,
            }
        })
    }

    fn stream_once<'a>(
        &'a self,
        turns: Vec<ChatTurn>,
        frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        extras: Extras,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut request = self.request.clone();
            let local = crate::provider::is_local_provider(&request.provider_id);
            if local
                && frame.is_some()
                && self
                    .local_llm
                    .as_ref()
                    .is_none_or(|engine| engine.request.projector.is_none())
            {
                return Err("Local image input requires a vision projector".into());
            }
            request.turns.extend(turns);
            let jpeg = frame.as_ref().map(|f| f.jpeg.as_slice());
            let mut spec = self
                .adapter
                .build_request_with_screen(&request, jpeg)
                .map_err(|err| format!("planner request rejected: {err}"))?;
            drop(frame);
            apply_gateway_headers(&mut spec, &request);
            // Bound local GGUF assistant turns so small models stop promptly
            // after emitting their action lines instead of rambling.
            let mut tuned = super::speed::tune(
                &mut spec.body,
                &spec.url,
                &request.model,
                local,
                extras.careful,
            );
            if let Some(grammar) = extras.grammar {
                spec.body["grammar"] = serde_json::Value::String(grammar);
            }
            let mut source = if local {
                let engine = self
                    .local_llm
                    .as_ref()
                    .ok_or("Choose a downloaded GGUF file in Providers & Models → Local models.")?;
                let stream = tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => return Err("Planner stopped".to_owned()),
                    result = engine.stream(&spec.body) => result?,
                };
                ProviderStream::Local(stream)
            } else {
                let response = loop {
                    let mut builder = self.client.post(&spec.url).json(&spec.body);
                    for (name, value) in &spec.headers {
                        builder = builder.header(name, value);
                    }
                    let response = tokio::select! {
                        biased;
                        _ = self.cancel.cancelled() => return Err("Planner stopped".to_owned()),
                        res = builder.send() => res.map_err(|err| format!("planner request failed: {err}"))?,
                    };
                    let status = response.status();
                    if status.is_success() {
                        break response;
                    }
                    let bytes = response.bytes().await.unwrap_or_default();
                    let raw = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]);
                    if tuned && super::speed::remove_rejected(&mut spec.body, status.as_u16(), &raw)
                    {
                        tuned = false;
                        continue;
                    }
                    return Err(classify_http_error(status, &raw, &self.request.api_key));
                };
                ProviderStream::Remote(ReqwestByteStream::new(response))
            };
            let mut parser = self.adapter.parser();
            let mut saw_text = false;
            let outcome = pump_sse(
                &mut source,
                parser.as_mut(),
                &self.cancel,
                IDLE_TIMEOUT,
                |event| {
                    if let StreamEvent::Text(text) = event {
                        if !text.is_empty() {
                            saw_text = true;
                        }
                        on_delta(&text);
                    }
                },
            )
            .await;
            match outcome {
                PumpOutcome::Completed if !saw_text => {
                    Err("planner provider returned an empty response".to_owned())
                }
                PumpOutcome::Completed => Ok(()),
                PumpOutcome::Cancelled => Err("planner stream cancelled".to_owned()),
                PumpOutcome::Failed(err) => Err(format!("planner stream failed: {err}")),
            }
        })
    }
}

/// Extract a bounded, secret-redacted diagnostic message from a non-2xx body.
fn classify_http_error(status: reqwest::StatusCode, raw_body: &str, api_key: &str) -> String {
    let category = match status.as_u16() {
        401 => "Invalid credentials (HTTP 401)",
        403 => "Permission denied (HTTP 403)",
        404 => "Model or endpoint not found (HTTP 404)",
        415 => "Unsupported media type (HTTP 415)",
        422 => "Invalid request payload (HTTP 422)",
        429 => "Rate limited (HTTP 429)",
        400 => "Bad request (HTTP 400)",
        500..=599 => "Provider server error",
        _ => "Provider returned error",
    };
    // Parse only safe diagnostic fields (`error.message` / `message` / `error`).
    let extracted = serde_json::from_str::<serde_json::Value>(raw_body)
        .ok()
        .and_then(|val| {
            val.pointer("/error/message")
                .or_else(|| val.get("message"))
                .or_else(|| val.get("error"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let mut safe = extracted.trim().to_owned();
    if !api_key.is_empty() && !safe.is_empty() {
        safe = safe.replace(api_key, "[REDACTED]");
    }
    if safe.len() > 240 {
        let mut end = 240;
        while !safe.is_char_boundary(end) {
            end -= 1;
        }
        safe.truncate(end);
    }
    if safe.is_empty() {
        format!("{category} ({})", status.as_u16())
    } else {
        format!("{category}: {safe}")
    }
}

impl PlannerModel for ProviderPlannerModel {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        self.stream_with_frame(prompt, None, on_delta)
    }

    fn stream_with_frame<'a>(
        &'a self,
        prompt: String,
        frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        self.stream_turns(
            vec![ChatTurn::new(mesa_core::MessageRole::User, prompt)],
            frame,
            Extras::default(),
            on_delta,
        )
    }

    fn stream_structured<'a>(
        &'a self,
        prompt: PlannerPrompt,
        frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        let extras = Extras {
            grammar: prompt.grammar.clone(),
            careful: prompt.careful,
        };
        self.stream_turns(chat_turns(prompt), frame, extras, on_delta)
    }

    fn read_ahead(&self, prompt: PlannerPrompt) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let Some(engine) = self.local_llm.as_ref() else {
                return;
            };
            let mut request = self.request.clone();
            request.turns.extend(chat_turns(prompt));
            let Ok(mut spec) = self.adapter.build_request(&request) else {
                return;
            };
            super::speed::tune(&mut spec.body, &spec.url, &request.model, true, false);
            // The prompt goes on later, so leave out the "now answer" marker.
            spec.body["max_tokens"] = serde_json::json!(0);
            spec.body["add_generation_prompt"] = serde_json::json!(false);
            if let Err(err) = engine.read_ahead(&spec.body, &self.cancel).await {
                log::debug!("assistant: read-ahead skipped: {err}");
            }
        })
    }
}

/// One prompt as chat turns. Reading ahead and asking must build these the same
/// way, or the engine cannot reuse what it read.
fn chat_turns(prompt: PlannerPrompt) -> Vec<ChatTurn> {
    let mut turns = Vec::with_capacity(prompt.history.len() + 2);
    if !prompt.system.trim().is_empty() {
        turns.push(ChatTurn::new(mesa_core::MessageRole::System, prompt.system));
    }
    for item in prompt.history {
        let role = if item.is_user {
            mesa_core::MessageRole::User
        } else {
            mesa_core::MessageRole::Assistant
        };
        turns.push(ChatTurn::new(role, item.text));
    }
    turns.push(ChatTurn::new(mesa_core::MessageRole::User, prompt.user));
    turns
}

/// The CLI harness backing a provider id, if any.
///
/// `cli-agy`, `cli-claude`, `cli-codex` and `cli-deepseek` are signed-in CLIs in
/// PRoot, not HTTP vendors, so they are planned by a [`CliPlannerModel`] and never need an
/// API key.
pub fn harness_for_provider(provider_id: &str) -> Option<HarnessId> {
    match provider_id {
        "cli-agy" => Some(HarnessId::Agy),
        "cli-claude" => Some(HarnessId::Claude),
        "cli-deepseek" => Some(HarnessId::Deepseek),
        "cli-codex" => Some(HarnessId::Codex),
        _ => None,
    }
}

/// Model id to report when a harness picker names no model: the harness picks
/// its own signed-in default, so the id is only a label.
pub fn default_harness_model(id: HarnessId) -> String {
    match id {
        HarnessId::Agy => "antigravity",
        HarnessId::Claude => "claude",
        HarnessId::Deepseek => "deepseek",
        HarnessId::Codex => "chatgpt",
    }
    .to_owned()
}

/// Idle timeout for one CLI harness turn.
pub const CLI_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// Build Claude Code arguments for Assistant Planner runs.
///
/// Uses persistent bidirectional `stream-json` without `--permission-mode plan`
/// (which caused Claude Code to refuse Act-mode phone commands) and disables
/// Claude Code's built-in filesystem/bash tools via `--tools ""`.
pub(crate) fn claude_assistant_args(model: &str) -> Vec<String> {
    let mut args = vec![
        "claude".to_owned(),
        "--print".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--include-partial-messages".to_owned(),
        "--permission-prompt-tool".to_owned(),
        "stdio".to_owned(),
        "--tools".to_owned(),
        String::new(),
        "--effort".to_owned(),
        "low".to_owned(),
    ];
    let model = model.trim();
    if !model.is_empty() && model != "default" && model != "claude" {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }
    args
}

struct WarmClaudeProcess {
    child: Child,
    pgid: libc::pid_t,
    stdin: ChildStdin,
    lines: UnboundedReceiver<String>,
    stdout_task: tokio::task::JoinHandle<()>,
    stderr_tail: Arc<Mutex<String>>,
    stderr_task: tokio::task::JoinHandle<()>,
    parser: ClaudeParser,
}

impl WarmClaudeProcess {
    fn spawn(
        launcher: &ShellLauncher,
        workspace: Option<PathBuf>,
        guest_cwd: Option<String>,
        model: &str,
    ) -> Result<Self, String> {
        let script = match launcher {
            ShellLauncher::Proot { .. } => {
                "command -v \"$1\" >/dev/null 2>&1 \
                 || { printf 'mesa: %s: command not found\\n' \"$1\" >&2; exit 127; }; \
                 unset ANTHROPIC_API_KEY; exec \"$@\""
            }
            ShellLauncher::Direct { .. } => "unset ANTHROPIC_API_KEY; exec \"$@\"",
        };
        let plan = build_exec_plan(
            launcher,
            &LaunchOptions {
                no_seccomp: false,
                cols: 80,
                rows: 24,
                workspace,
                guest_cwd,
                exec: Some(GuestExec {
                    script: script.to_owned(),
                    args: claude_assistant_args(model),
                }),
                extra_env: Vec::new(),
            },
        )
        .map_err(|err| format!("Claude Code is not available: {err}"))?;
        let mut cmd = plan.into_tokio_command(&[]);
        cmd.process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("Claude Code is not available: {err}"))?;
        let pgid = child.id().unwrap_or(0) as libc::pid_t;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Claude Code stdin unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Claude Code stdout unavailable".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Claude Code stderr unavailable".to_owned())?;
        let (tx, lines) = unbounded_channel();
        let stdout_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let stderr_slot = stderr_tail.clone();
        let stderr_task = tokio::spawn(async move {
            let mut reader = stderr;
            let mut buf = [0u8; 1024];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let chunk = String::from_utf8_lossy(&buf[..n]);
                let mut guard = stderr_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                guard.push_str(&chunk);
                if guard.len() > 2048 {
                    let drop_to = guard.len() - 2048;
                    let start = guard
                        .char_indices()
                        .find(|(idx, _)| *idx >= drop_to)
                        .map(|(idx, _)| idx)
                        .unwrap_or(guard.len());
                    guard.drain(..start);
                }
            }
        });
        Ok(Self {
            child,
            pgid,
            stdin,
            lines,
            stdout_task,
            stderr_tail,
            stderr_task,
            parser: ClaudeParser::default(),
        })
    }

    async fn send_json(&mut self, frame: &serde_json::Value) -> Result<(), String> {
        let mut line = frame.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|err| format!("Claude Code stdin closed: {err}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|err| format!("Claude Code stdin flush failed: {err}"))
    }

    fn stderr_summary(&self) -> String {
        self.stderr_tail
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .trim()
            .to_owned()
    }
}

impl Drop for WarmClaudeProcess {
    fn drop(&mut self) {
        self.stdout_task.abort();
        self.stderr_task.abort();
        if self.pgid > 0 {
            unsafe {
                libc::kill(-self.pgid, libc::SIGTERM);
                libc::kill(-self.pgid, libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }
}

/// A [`PlannerModel`] backed by a signed-in CLI harness in PRoot
/// (`agy`, `claude`, `dsh`) instead of an HTTP provider.
///
/// Claude Code runs in one persistent warm `stream-json` process across turns
/// with built-in CLI tools disabled (`--tools ""`) and without coding Plan Mode.
/// `agy` and `dsh` run through Mesa's [`HarnessRun`] launcher with session
/// reuse. Auth stays inside the CLI: no API key is read or forwarded.
pub struct CliPlannerModel {
    id: HarnessId,
    launcher: ShellLauncher,
    pilot: Option<Arc<PilotService>>,
    workspace: Option<PathBuf>,
    guest_cwd: Option<String>,
    model: String,
    cancel: CancellationToken,
    /// Optional availability probe run before the first turn for non-warm CLIs.
    probe: Option<Vec<String>>,
    /// Cached once `check_available` succeeds so follow-up turns skip PRoot
    /// `--version` probes.
    verified: AtomicBool,
    /// CLI session id returned by `agy` / `claude`, reused via `--resume`
    /// across turns in the same Assistant run so context stays warm.
    cli_session_id: Mutex<Option<String>>,
    /// How many screenshots were saved for it.
    pictures: AtomicU32,
    /// Persistent warm Claude Code `stream-json` process reused across turns.
    warm_claude: tokio::sync::Mutex<Option<WarmClaudeProcess>>,
}

impl CliPlannerModel {
    /// Build a planner over `id`, using the same launcher the chat harness
    /// uses (`shared.shell` / `shared.pilot`).
    pub fn new(
        id: HarnessId,
        launcher: ShellLauncher,
        pilot: Option<Arc<PilotService>>,
        model: String,
    ) -> Self {
        let probe = match id {
            HarnessId::Agy => Some(vec!["agy".to_owned(), "--version".to_owned()]),
            // Claude spawns its persistent stream-json process directly on turn 1,
            // saving a redundant PRoot + Node `--version` cold boot.
            // Codex is ready in a tenth of a second and says itself what is wrong.
            HarnessId::Claude | HarnessId::Codex => None,
            HarnessId::Deepseek => Some(vec!["dsh".to_owned(), "--version".to_owned()]),
        };
        Self {
            id,
            launcher,
            pilot,
            workspace: None,
            guest_cwd: None,
            model,
            cancel: CancellationToken::new(),
            probe,
            verified: AtomicBool::new(false),
            cli_session_id: Mutex::new(None),
            pictures: AtomicU32::new(0),
            warm_claude: tokio::sync::Mutex::new(None),
        }
    }

    /// Bind this CLI planner to the active run's cancellation token.
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Reuse a chat workspace / working directory for the CLI turn.
    pub fn with_workspace(mut self, workspace: Option<PathBuf>, guest_cwd: Option<String>) -> Self {
        self.workspace = workspace;
        self.guest_cwd = guest_cwd;
        self
    }

    /// Human label for the harness, e.g. `"Antigravity CLI"`.
    pub fn label(&self) -> &'static str {
        self.id.cli_name()
    }

    /// The model to ask the CLI for. Its own choice has only a label in Mesa.
    fn model_flag(&self) -> String {
        match self.model == default_harness_model(self.id) {
            true => String::new(),
            false => self.model.clone(),
        }
    }

    /// Run one short command once per run to prove the CLI is installed.
    async fn check_available(&self) -> Result<(), String> {
        if self.verified.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(argv) = self.probe.as_ref() else {
            self.verified.store(true, Ordering::Release);
            return Ok(());
        };
        let plan = build_exec_plan(
            &self.launcher,
            &LaunchOptions {
                no_seccomp: false,
                cols: 80,
                rows: 24,
                workspace: self.workspace.clone(),
                guest_cwd: self.guest_cwd.clone(),
                exec: Some(GuestExec {
                    script: String::from("exec \"$@\""),
                    args: argv.clone(),
                }),
                extra_env: Vec::new(),
            },
        )
        .map_err(|err| format!("{} is not available: {err}", self.label()))?;
        let output = tokio::select! {
            biased;
            () = self.cancel.cancelled() => {
                return Err(format!("{} cancelled.", self.label()));
            }
            res = plan
                .into_tokio_command(&[])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .output() => res.map_err(|err| format!("{} is not available: {err}", self.label()))?,
        };
        if output.status.success() {
            self.verified.store(true, Ordering::Release);
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(if stderr.is_empty() {
            format!("{} is not installed or not signed in.", self.label())
        } else {
            format!("{}: {stderr}", self.label())
        })
    }

    /// Put a screenshot where the CLI can open it. The path inside its Linux system, or
    /// `None` if that is not possible.
    fn save_picture(&self, jpeg: &[u8]) -> Option<String> {
        const FOLDER: &str = "root/.mesa";
        let ShellLauncher::Proot { rootfs, .. } = &self.launcher else {
            return None;
        };
        // A new name each time, or the CLI may show the model an older one.
        let number = self.pictures.fetch_add(1, Ordering::AcqRel) % PICTURES_KEPT;
        let folder = rootfs.join(FOLDER);
        let name = format!("screen-{number}.jpg");
        std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(folder.join(&name), jpeg))
            .map_err(|err| log::warn!("assistant: no picture for the CLI: {err}"))
            .ok()?;
        Some(format!("/{FOLDER}/{name}"))
    }

    fn current_resume_id(&self) -> Option<String> {
        self.cli_session_id
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    fn remember_session_id(&self, id: String) {
        if id.trim().is_empty() {
            return;
        }
        *self
            .cli_session_id
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(id);
    }

    async fn stream_claude_warm(
        &self,
        fresh_prompt: String,
        warm_prompt: String,
        picture: Option<crate::assistant::frame_ring::ScreenFrame>,
        on_delta: &mut (dyn FnMut(&str) + Send),
    ) -> Result<(), String> {
        let mut slot = self.warm_claude.lock().await;
        // Take ownership out of the slot during the turn so a mid-turn drop or
        // cancellation automatically kills the process group instead of leaving
        // stale unread stdout bytes for the next turn.
        let (mut proc, reused) = match slot.take() {
            Some(proc) => (proc, true),
            None => (
                WarmClaudeProcess::spawn(
                    &self.launcher,
                    self.workspace.clone(),
                    self.guest_cwd.clone(),
                    &self.model,
                )?,
                false,
            ),
        };
        let content = if reused {
            warm_prompt
        } else {
            fresh_prompt.clone()
        };
        let message = |text: String| {
            let content = match &picture {
                None => serde_json::json!(text),
                Some(picture) => serde_json::json!([
                    {"type": "image", "source": {
                        "type": "base64",
                        "media_type": "image/jpeg",
                        "data": STANDARD.encode(&picture.jpeg),
                    }},
                    {"type": "text", "text": text},
                ]),
            };
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": content},
            })
        };
        if proc.send_json(&message(content)).await.is_err() {
            if !reused {
                let stderr = proc.stderr_summary();
                return Err(if stderr.is_empty() {
                    "Claude Code closed stdin before answering.".to_owned()
                } else {
                    format!("Claude Code: {stderr}")
                });
            }
            // The idle warm process exited; respawn cleanly with the full prompt.
            drop(proc);
            proc = WarmClaudeProcess::spawn(
                &self.launcher,
                self.workspace.clone(),
                self.guest_cwd.clone(),
                &self.model,
            )?;
            proc.send_json(&message(fresh_prompt)).await?;
        }
        let mut answer = String::new();
        let mut failure: Option<String> = None;
        let mut completed = false;
        loop {
            let next = tokio::select! {
                biased;
                () = self.cancel.cancelled() => {
                    return Err("Claude Code cancelled.".to_owned());
                }
                res = tokio::time::timeout(CLI_IDLE_TIMEOUT, proc.lines.recv()) => res,
            };
            match next {
                Ok(Some(line)) => {
                    match parse_control_line(&line) {
                        ControlLine::CanUseTool(pending) => {
                            let deny = decision_frame(
                                &pending,
                                PermissionDecision::Deny,
                                Some("Assistant planner emits Mesa text commands only"),
                                &[],
                            );
                            let _ = proc.send_json(&deny).await;
                            continue;
                        }
                        ControlLine::Unsupported {
                            request_id,
                            subtype,
                        } => {
                            let _ = proc.send_json(&error_frame(&request_id, &subtype)).await;
                            continue;
                        }
                        ControlLine::Cancel { .. } => {
                            failure = Some("Claude Code cancelled the turn.".to_owned());
                            break;
                        }
                        ControlLine::Answered(_) | ControlLine::NotControl => {}
                    }
                    for event in proc.parser.on_line(&line) {
                        match event {
                            HarnessEvent::SessionId(id) => self.remember_session_id(id),
                            HarnessEvent::Text(delta) => {
                                answer.push_str(&delta);
                                on_delta(&delta);
                            }
                            HarnessEvent::Done => {
                                completed = true;
                                break;
                            }
                            HarnessEvent::Error(err) | HarnessEvent::AuthRequired(err) => {
                                failure = Some(err);
                                break;
                            }
                            _ => {}
                        }
                    }
                    if completed || failure.is_some() {
                        break;
                    }
                }
                Ok(None) => {
                    let stderr = proc.stderr_summary();
                    if !completed {
                        failure = Some(if stderr.is_empty() {
                            "Claude Code exited without answering.".to_owned()
                        } else {
                            format!("Claude Code: {stderr}")
                        });
                    }
                    break;
                }
                Err(_) => {
                    failure = Some("Claude Code timed out.".to_owned());
                    break;
                }
            }
        }
        if let Some(err) = failure {
            return Err(err);
        }
        if answer.trim().is_empty() {
            let stderr = proc.stderr_summary();
            return Err(if stderr.is_empty() {
                "Claude Code returned no answer.".to_owned()
            } else {
                format!("Claude Code: {stderr}")
            });
        }
        if completed {
            *slot = Some(proc);
        }
        Ok(())
    }
}

impl PlannerModel for CliPlannerModel {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.id == HarnessId::Claude {
                return self
                    .stream_claude_warm(prompt.clone(), prompt, None, on_delta)
                    .await;
            }
            self.check_available().await?;
            let (tx, mut rx) = unbounded_channel();
            let token = self.cancel.child_token();
            // A correction drops this future while the CLI may still be running.
            // Propagate that drop to its process group, not just the stream reader.
            let _guard = token.clone().drop_guard();
            let resume = self.current_resume_id();
            let run = HarnessRun {
                id: self.id,
                message_id: "assistant-planner".to_owned(),
                generation_id: 0,
                token: token.clone(),
                events: tx,
                launcher: self.launcher.clone(),
                workspace: self.workspace.clone(),
                guest_cwd: self.guest_cwd.clone(),
                prompt,
                model: self.model_flag(),
                permission_mode: String::from("read-only"),
                // The planner never writes workspace files itself: phone actions
                // go through Mesa's own device adapter and confirmation card.
                read_only: true,
                resume,
                fresh_prompt: None,
                steer: None,
                extra_env: Vec::new(),
                permission_tx: None,
                chat_session_id: "assistant".to_owned(),
                source_label: format!("Assistant · {}", self.label()),
                plan_mode: false,
                effort: None,
                pilot: self.pilot.clone(),
            };
            let handle = tokio::spawn(harness::run(run));
            let mut next_session = None;
            let mut answer = String::new();
            let mut failure: Option<String> = None;
            loop {
                let next = tokio::time::timeout(CLI_IDLE_TIMEOUT, rx.recv()).await;
                match next {
                    Ok(Some(event)) => match event.kind {
                        GenEventKind::CliSession(id) => {
                            next_session = Some(id);
                        }
                        GenEventKind::Delta { text, .. } => {
                            answer.push_str(&text);
                            on_delta(&text);
                        }
                        GenEventKind::Finished { status, error_text } => {
                            if matches!(status, MessageStatus::Error) {
                                failure = Some(error_text.unwrap_or_else(|| {
                                    format!("{} returned no answer.", self.label())
                                }));
                            }
                            break;
                        }
                        _ => {}
                    },
                    Ok(None) => break,
                    Err(_) => {
                        token.cancel();
                        failure = Some(format!("{} timed out.", self.label()));
                        break;
                    }
                }
            }
            handle.abort();
            if let Some(err) = failure {
                return Err(err);
            }
            if answer.trim().is_empty() {
                return Err(format!("{} returned no answer.", self.label()));
            }
            if let Some(id) = next_session {
                self.remember_session_id(id);
            }
            Ok(())
        })
    }

    fn stream_structured<'a>(
        &'a self,
        mut prompt: PlannerPrompt,
        frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        if self.id == HarnessId::Claude {
            return Box::pin(async move {
                let fresh = prompt.render_flat();
                self.stream_claude_warm(fresh, prompt.user, frame, on_delta)
                    .await
            });
        }
        if let Some(path) = frame.and_then(|frame| self.save_picture(&frame.jpeg)) {
            prompt.user.push_str(&format!(
                "\nThe screenshot is this picture. Look at it first, then answer:\n@{path}\n"
            ));
        }
        // When the CLI already has a warm session id, send only the compact
        // per-turn delta so we avoid re-sending the system instructions.
        let text = if self.current_resume_id().is_some() {
            prompt.user
        } else {
            prompt.render_flat()
        };
        self.stream(text, on_delta)
    }
}

/// A byte source over a reqwest response body.
pub struct ReqwestByteStream {
    stream: futures_util::stream::BoxStream<'static, Result<Vec<u8>, String>>,
}

impl ReqwestByteStream {
    pub fn new(response: reqwest::Response) -> Self {
        let stream = response
            .bytes_stream()
            .map(|item| {
                item.map(|chunk| chunk.to_vec())
                    .map_err(|err| err.to_string())
            })
            .boxed();
        Self { stream }
    }
}

impl ChunkSource for ReqwestByteStream {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        match self.stream.next().await {
            Some(Ok(chunk)) => Ok(Some(chunk)),
            Some(Err(err)) => Err(err),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        claude_assistant_args, default_harness_model, harness_for_provider, CliPlannerModel,
    };
    use crate::assistant::planner::{PlannerModel, PlannerPrompt};
    use crate::provider::is_local_provider;
    use crate::shell::ShellLauncher;
    use mesa_proto::HarnessId;

    #[test]
    fn cli_harness_providers_route_to_their_harness() {
        assert_eq!(harness_for_provider("cli-agy"), Some(HarnessId::Agy));
        assert_eq!(harness_for_provider("cli-claude"), Some(HarnessId::Claude));
        assert_eq!(
            harness_for_provider("cli-deepseek"),
            Some(HarnessId::Deepseek)
        );
        // HTTP vendors are not harnesses.
        assert_eq!(harness_for_provider("opencode"), None);
        assert_eq!(harness_for_provider("local-gguf"), None);
    }

    #[test]
    fn every_harness_has_a_default_model() {
        for id in HarnessId::ALL {
            assert!(!default_harness_model(id).is_empty());
        }
    }

    #[test]
    fn local_and_http_picks_resolve_differently() {
        // `local-gguf` uses the private worker pipe, never an HTTP provider.
        assert!(is_local_provider("local-gguf"));
        assert!(!is_local_provider("opencode"));
        assert!(!is_local_provider("cli-agy"));
    }

    #[test]
    fn claude_assistant_args_never_enables_plan_mode_and_disables_cli_tools() {
        let args = claude_assistant_args("claude-sonnet-4-6");
        assert!(args
            .windows(2)
            .any(|w| w == ["--input-format", "stream-json"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--output-format", "stream-json"]));
        assert!(args.windows(2).any(|w| w == ["--tools", ""]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--model", "claude-sonnet-4-6"]));
        assert!(
            !args.iter().any(|a| a == "--permission-mode" || a == "plan"),
            "Assistant Act mode must never pass --permission-mode plan: {args:?}"
        );

        let default_args = claude_assistant_args("claude");
        assert!(!default_args.iter().any(|a| a == "--model"));
    }

    #[test]
    fn cli_planner_labels_each_harness() {
        let model = CliPlannerModel::new(
            HarnessId::Agy,
            ShellLauncher::Direct {
                program: "true".into(),
                args: Vec::new(),
            },
            None,
            default_harness_model(HarnessId::Agy),
        );
        assert_eq!(model.label(), "Antigravity CLI");
        assert_eq!(model.model_flag(), "", "that is no model of the CLI");
    }

    #[tokio::test]
    async fn unreachable_harness_reports_stderr_instead_of_hanging() {
        // A launcher whose CLI is missing: the planner must return the real
        // error text (which the daemon forwards as an AssistantTranscript)
        // instead of an empty reply.
        let model = CliPlannerModel::new(
            HarnessId::Claude,
            ShellLauncher::Direct {
                program: "/nonexistent/claude".into(),
                args: Vec::new(),
            },
            None,
            default_harness_model(HarnessId::Claude),
        );
        let mut deltas = Vec::new();
        let mut sink = |delta: &str| deltas.push(delta.to_owned());
        let result = model.stream("hi".to_owned(), &mut sink).await;
        assert!(result.is_err(), "a missing CLI cannot answer");
        let err = result.expect_err("error");
        assert!(err.contains("Claude Code"), "{err}");
        assert!(deltas.is_empty());
    }

    #[tokio::test]
    async fn warm_claude_process_reuses_single_process_across_multiple_turns() {
        let script = r#"
            echo '{"type":"system","subtype":"init","session_id":"warm-1"}'
            while IFS= read -r line; do
                has_sys=no
                case "$line" in *SYS_PREFIX*) has_sys=yes ;; esac
                printf '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"pid=%s sys=%s\\n"}}}\n' "$$" "$has_sys"
                echo '{"type":"result","is_error":false,"result":"ok"}'
            done
        "#;
        let model = CliPlannerModel::new(
            HarnessId::Claude,
            ShellLauncher::Direct {
                program: "sh".into(),
                args: vec!["-c".into(), script.into(), "--".into()],
            },
            None,
            default_harness_model(HarnessId::Claude),
        );
        let prompt1 = PlannerPrompt {
            system: "SYS_PREFIX".into(),
            user: "turn-1".into(),
            ..PlannerPrompt::default()
        };
        let prompt2 = PlannerPrompt {
            system: "SYS_PREFIX".into(),
            user: "turn-2".into(),
            ..PlannerPrompt::default()
        };
        let mut out1 = String::new();
        let mut sink1 = |d: &str| out1.push_str(d);
        model
            .stream_structured(prompt1, None, &mut sink1)
            .await
            .expect("turn 1");
        let mut out2 = String::new();
        let mut sink2 = |d: &str| out2.push_str(d);
        model
            .stream_structured(prompt2, None, &mut sink2)
            .await
            .expect("turn 2");

        let pid1 = out1
            .split_whitespace()
            .find(|s| s.starts_with("pid="))
            .expect("pid1");
        let pid2 = out2
            .split_whitespace()
            .find(|s| s.starts_with("pid="))
            .expect("pid2");
        assert_eq!(pid1, pid2, "second turn must reuse the exact warm process");
        assert!(
            out1.contains("sys=yes"),
            "turn 1 sends system prompt: {out1}"
        );
        assert!(
            out2.contains("sys=no"),
            "warm turn 2 sends only the compact delta: {out2}"
        );
    }

    #[test]
    fn cli_models_do_not_require_an_http_key() {
        // Documented contract: a harness planner is built without touching the
        // provider key store at all.
        for provider in ["cli-agy", "cli-claude", "cli-deepseek"] {
            assert!(
                harness_for_provider(provider).is_some(),
                "{provider} must be planned by CliPlannerModel, not the HTTP adapter"
            );
        }
    }

    /// The CLI opens the picture itself, inside its own Linux system.
    #[test]
    fn a_cli_gets_the_screenshot_as_a_file() {
        let dir = tempfile::tempdir().expect("a folder");
        let launcher = ShellLauncher::Proot {
            proot: "proot".into(),
            loader: "loader".into(),
            vroot: None,
            rootfs: dir.path().to_path_buf(),
            tmp_dir: dir.path().to_path_buf(),
        };
        let model = CliPlannerModel::new(HarnessId::Agy, launcher, None, "neon".to_owned());
        let names: Vec<String> = (0..5).filter_map(|_| model.save_picture(b"jpeg")).collect();
        assert_eq!(names[0], "/root/.mesa/screen-0.jpg");
        assert_eq!(names[4], names[0], "older ones are written over");
        let file = dir.path().join("root/.mesa/screen-3.jpg");
        assert_eq!(std::fs::read(file).expect("a picture"), b"jpeg");
    }
}
