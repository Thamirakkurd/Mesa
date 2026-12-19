//! The real planner model: Mesa's own provider adapters over HTTP SSE.
//!
//! No shell, no PRoot: the request is built by the provider's [`ProviderAdapter`]
//! and the stream is decoded by its [`StreamParser`], exactly like a chat turn.
//! Text deltas are handed to the planner as they arrive, which is what makes
//! line-by-line dispatch possible.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use mesa_proto::{HarnessId, MessageStatus};
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;

use crate::assistant::planner::{BoxFuture, PlannerModel};
use crate::generation::GenEventKind;
use crate::harness::{self, HarnessRun};
use crate::pilot::PilotService;
use crate::provider::{
    pump_sse, ChatTurn, ChunkSource, GenerationRequest, ProviderAdapter, PumpOutcome, StreamEvent,
};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

/// Idle timeout for one model stream.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// Everything needed to talk to one provider.
pub struct ProviderPlannerModel {
    adapter: Box<dyn ProviderAdapter>,
    request: GenerationRequest,
    client: reqwest::Client,
}

impl ProviderPlannerModel {
    /// Build a model for `request` against `adapter`.
    pub fn new(adapter: Box<dyn ProviderAdapter>, request: GenerationRequest) -> Self {
        Self {
            adapter,
            request,
            client: reqwest::Client::new(),
        }
    }
}

impl PlannerModel for ProviderPlannerModel {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut request = self.request.clone();
            // The planner sends the whole instruction each turn.
            request
                .turns
                .push(ChatTurn::new(mesa_core::MessageRole::User, prompt));
            let spec = self
                .adapter
                .build_request(&request)
                .map_err(|err| format!("planner request rejected: {err}"))?;
            let mut builder = self.client.post(&spec.url).json(&spec.body);
            for (name, value) in &spec.headers {
                builder = builder.header(name, value);
            }
            let response = builder
                .send()
                .await
                .map_err(|err| format!("planner request failed: {err}"))?;
            if !response.status().is_success() {
                // Never echo the body: it can contain the key or the prompt.
                return Err(format!("planner provider returned {}", response.status()));
            }
            let mut source = ReqwestByteStream::new(response);
            let mut parser = self.adapter.parser();
            // The planner's own cancellation is checked between turns; a
            // stream that stalls is bounded by the idle timeout.
            let token = tokio_util::sync::CancellationToken::new();
            let outcome = pump_sse(
                &mut source,
                parser.as_mut(),
                &token,
                IDLE_TIMEOUT,
                |event| {
                    if let StreamEvent::Text(text) = event {
                        on_delta(&text);
                    }
                },
            )
            .await;
            match outcome {
                PumpOutcome::Completed => Ok(()),
                PumpOutcome::Cancelled => Err("planner stream cancelled".to_owned()),
                PumpOutcome::Failed(err) => Err(format!("planner stream failed: {err}")),
            }
        })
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
    /// Optional availability probe run before the first turn, so a missing or
    /// signed-out CLI surfaces its real stderr instead of an empty reply.
    probe: Option<Vec<String>>,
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
            probe,
        }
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

    /// Run one short command to prove the CLI is installed and signed in.
    async fn check_available(&self) -> Result<(), String> {
        let Some(argv) = self.probe.as_ref() else {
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
        let output = plan
            .into_tokio_command(&[])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .map_err(|err| format!("{} is not available: {err}", self.label()))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(if stderr.is_empty() {
            format!("{} is not installed or not signed in.", self.label())
        } else {
            format!("{}: {stderr}", self.label())
        })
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
            let token = CancellationToken::new();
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
                resume: None,
                extra_env: Vec::new(),
                permission_tx: None,
                chat_session_id: "assistant".to_owned(),
                source_label: format!("Assistant · {}", self.label()),
                plan_mode: true,
                effort: None,
                pilot: self.pilot.clone(),
            };
            let handle = tokio::spawn(harness::run(run));
            let mut answer = String::new();
            let mut failure: Option<String> = None;
            loop {
                let next = tokio::time::timeout(CLI_IDLE_TIMEOUT, rx.recv()).await;
                match next {
                    Ok(Some(event)) => match event.kind {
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
            Ok(())
        })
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
        // `local-gguf` talks to llama-server on the loopback, never to a vendor.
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
