//! The real planner model: Mesa's own provider adapters over HTTP SSE.
//!
//! No shell, no PRoot: the request is built by the provider's [`ProviderAdapter`]
//! and the stream is decoded by its [`StreamParser`], exactly like a chat turn.
//! Text deltas are handed to the planner as they arrive, which is what makes
//! line-by-line dispatch possible.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use mesa_proto::{HarnessId, MessageStatus};
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;

use crate::assistant::planner::{BoxFuture, PlannerModel, PlannerPrompt};
use crate::generation::GenEventKind;
use crate::harness::{self, HarnessRun};
use crate::local_llm::ProviderStream;
use crate::pilot::PilotService;
use crate::provider::{
    apply_gateway_headers, pump_sse, ChatTurn, ChunkSource, GenerationRequest, ProviderAdapter,
    PumpOutcome, StreamEvent,
};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

/// Idle timeout for one model stream.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// Everything needed to talk to one provider.
pub struct ProviderPlannerModel {
    adapter: Box<dyn ProviderAdapter>,
    request: GenerationRequest,
    client: reqwest::Client,
    cancel: CancellationToken,
    local_llm: Option<crate::local_llm::LocalLlmEnsure>,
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
    fn stream_turns<'a>(
        &'a self,
        turns: Vec<ChatTurn>,
        frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut request = self.request.clone();
            let local = crate::provider::is_local_provider(&request.provider_id);
            // Local pixels never touch a staging file, provider key or HTTP client.
            let (native_frame, remote_frame) = if local {
                (frame, None)
            } else {
                (None, frame)
            };
            let staged_path = match remote_frame {
                Some(f) => Some(crate::assistant::grounding::stage_frame(
                    f.jpeg,
                    &mut request,
                )?),
                None => None,
            };
            request.turns.extend(turns);
            let spec_result = self
                .adapter
                .build_request(&request)
                .map_err(|err| format!("planner request rejected: {err}"));
            // Remove the staged screenshot immediately after encoding the body,
            // whether building succeeded or failed.
            if let Some(path) = staged_path {
                let _ = std::fs::remove_file(path);
            }
            let mut spec = spec_result?;
            apply_gateway_headers(&mut spec, &request);
            // Bound local GGUF assistant turns so small models stop promptly
            // after emitting their action lines instead of rambling.
            let mut tuned = super::speed::tune(&mut spec.body, &spec.url, &request.model, local);
            if let Some(frame) = native_frame {
                if !self
                    .local_llm
                    .as_ref()
                    .is_some_and(|engine| engine.request.projector.is_some())
                {
                    return Err("Local image input requires a vision projector".into());
                }
                attach_local_image(&mut spec.body, &frame.jpeg)?;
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

/// Keep the image on the final user turn of the private llama.cpp request.
fn attach_local_image(body: &mut serde_json::Value, jpeg: &[u8]) -> Result<(), String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let last = body["messages"]
        .as_array_mut()
        .and_then(|messages| messages.last_mut())
        .filter(|message| message["role"] == "user")
        .ok_or("Missing local screen prompt")?;
    let text = last["content"].as_str().ok_or("Invalid screen prompt")?;
    let url = format!("data:image/jpeg;base64,{}", STANDARD.encode(jpeg));
    let content = serde_json::json!([
        {"type": "text", "text": text},
        {"type": "image_url", "image_url": {"url": url}}
    ]);
    last["content"] = content;
    Ok(())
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
            on_delta,
        )
    }

    fn stream_structured<'a>(
        &'a self,
        prompt: PlannerPrompt,
        frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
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
        self.stream_turns(turns, frame, on_delta)
    }
}

/// The CLI harness backing a provider id, if any.
///
/// `cli-agy`, `cli-claude` and `cli-deepseek` are signed-in CLIs in PRoot, not
/// HTTP vendors, so they are planned by a [`CliPlannerModel`] and never need an
/// API key.
pub fn harness_for_provider(provider_id: &str) -> Option<HarnessId> {
    match provider_id {
        "cli-agy" => Some(HarnessId::Agy),
        "cli-claude" => Some(HarnessId::Claude),
        "cli-deepseek" => Some(HarnessId::Deepseek),
        _ => None,
    }
}

/// Provider id for a harness, e.g. `HarnessId::Agy` -> `"cli-agy"`.
pub fn provider_for_harness(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => "cli-agy",
        HarnessId::Claude => "cli-claude",
        HarnessId::Deepseek => "cli-deepseek",
    }
}

/// Model id to report when a harness picker names no model: the harness picks
/// its own signed-in default, so the id is only a label.
pub fn default_harness_model(id: HarnessId) -> String {
    match id {
        HarnessId::Agy => "antigravity",
        HarnessId::Claude => "claude",
        HarnessId::Deepseek => "deepseek",
    }
    .to_owned()
}

/// Idle timeout for one CLI harness turn.
pub const CLI_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// A [`PlannerModel`] backed by a signed-in CLI harness in PRoot
/// (`agy`, `claude`, `dsh`) instead of an HTTP provider.
///
/// The harness runs headlessly in read-only, single-turn text mode through
/// Mesa's own [`HarnessRun`] launcher, so auth stays inside the CLI: no API key
/// is read or forwarded. Text deltas are streamed back to the planner, which is
/// what lets the CLI drive the phone through `#N` elements and the
/// `open` / `scroll` / `press_key` / `say` / `done` line protocol.
pub struct CliPlannerModel {
    id: HarnessId,
    launcher: ShellLauncher,
    pilot: Option<Arc<PilotService>>,
    workspace: Option<PathBuf>,
    guest_cwd: Option<String>,
    model: String,
    cancel: CancellationToken,
    /// Optional availability probe run before the first turn, so a missing or
    /// signed-out CLI surfaces its real stderr instead of an empty reply.
    probe: Option<Vec<String>>,
    /// Cached once `check_available` succeeds so follow-up turns skip PRoot
    /// `--version` probes.
    verified: AtomicBool,
    /// CLI session id returned by `agy` / `claude`, reused via `--resume`
    /// across turns in the same Assistant run so context stays warm.
    cli_session_id: Mutex<Option<String>>,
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
        let probe = Some(match id {
            HarnessId::Agy => vec!["agy".to_owned(), "--version".to_owned()],
            HarnessId::Claude => vec!["claude".to_owned(), "--version".to_owned()],
            HarnessId::Deepseek => vec!["dsh".to_owned(), "--version".to_owned()],
        });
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
        match self.id {
            HarnessId::Agy => "Antigravity CLI",
            HarnessId::Claude => "Claude Code",
            HarnessId::Deepseek => "DeepSeek CLI",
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
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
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
}

impl PlannerModel for CliPlannerModel {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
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
                model: self.model.clone(),
                permission_mode: String::from("read-only"),
                // The planner never approves anything itself: actions go
                // through the device adapter's own confirmation card.
                read_only: true,
                resume,
                extra_env: Vec::new(),
                permission_tx: None,
                chat_session_id: "assistant".to_owned(),
                source_label: format!("Assistant · {}", self.label()),
                plan_mode: true,
                effort: (self.id == HarnessId::Claude).then(|| "low".to_owned()),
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
        prompt: PlannerPrompt,
        _frame: Option<crate::assistant::frame_ring::ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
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
        default_harness_model, harness_for_provider, provider_for_harness, CliPlannerModel,
    };
    use crate::assistant::planner::PlannerModel;
    use crate::provider::is_local_provider;
    use crate::shell::ShellLauncher;
    use mesa_proto::HarnessId;

    #[test]
    fn local_screen_is_attached_only_to_the_current_question() {
        let mut body = serde_json::json!({"messages": [
            {"role":"system", "content":"rules"},
            {"role":"user", "content":"current"}
        ]});
        super::attach_local_image(&mut body, b"ABC").unwrap();
        assert_eq!(body["messages"][0]["content"], "rules");
        let parts = &body["messages"][1]["content"];
        assert_eq!(parts[0]["text"], "current");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,QUJD");
        assert!(super::attach_local_image(&mut body, b"ABC").is_err());
    }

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
    fn harness_ids_round_trip_to_provider_ids() {
        for id in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            assert_eq!(harness_for_provider(provider_for_harness(id)), Some(id));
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
}
