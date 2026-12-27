//! Execution helpers for Orchestrator V3 delegated workers (API and CLI harnesses).

use std::path::Path;
use std::sync::Arc;

use mesa_core::MessageRole;
use mesa_proto::{HarnessId, MessageStatus, ProjectSummary, ThinkingLevel};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_util::sync::CancellationToken;

use super::{
    AgentAsk, AgentsRuntimeSnapshot, DelegateMode, ResolvedTarget, DELEGATE_DEPTH_ENV,
    DELEGATE_MODE_ENV,
};
use crate::generation::{
    collect_workspace_context, render_workspace_block, run_generation, GenEventKind, GenerationJob,
};
use crate::harness::{self, HarnessRun};
use crate::provider::{ChatTurn, GenerationRequest, McpToolDef, ToolSet, ToolWorkspace};
use crate::web_mcp::WebMcpService;

/// Outcome of one delegated worker turn.
pub(crate) struct WorkerTurnOutcome {
    pub output: String,
    pub error: Option<String>,
    pub turns: Vec<ChatTurn>,
    pub cli_session_id: Option<String>,
}

/// Resolve a Coordinator-supplied `(provider, model)` pair to a concrete CLI harness or API provider.
pub(crate) fn resolve_target(
    raw_provider: &str,
    raw_model: Option<&str>,
    snap: &AgentsRuntimeSnapshot,
) -> Result<ResolvedTarget, String> {
    let raw_provider = raw_provider.trim();
    if raw_provider.is_empty() {
        return Err("provider is required (call list_agents to see available targets).".to_owned());
    }
    // Support `<provider>::<model>` shorthand in `provider`.
    let (prov_part, embedded_model) = match raw_provider.split_once("::") {
        Some((p, m)) => (p.trim(), Some(m.trim()).filter(|s| !s.is_empty())),
        None => (raw_provider, None),
    };
    let requested_model = raw_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(embedded_model);

    let lower = prov_part.to_ascii_lowercase();

    // Explicit CLI harness names / aliases (note: bare `"deepseek"` prefers the
    // lighter API provider when configured, falling back to `cli-deepseek` or `opencode`).
    let explicit_harness = match lower.as_str() {
        "agy" | "cli-agy" | "antigravity" => Some(HarnessId::Agy),
        "claude" | "cli-claude" | "claude-code" => Some(HarnessId::Claude),
        "codex" | "cli-codex" => Some(HarnessId::Codex),
        "dsh" | "cli-dsh" | "cli-deepseek" | "deepseek-cli" => Some(HarnessId::Deepseek),
        _ => None,
    };

    if let Some(harness_id) = explicit_harness {
        return resolve_harness(harness_id, requested_model, snap);
    }

    // Normalize common API provider aliases.
    let api_id = match lower.as_str() {
        "opencode" | "opencode-go" | "opencode go" | "opencode_go" => "opencode",
        "google" | "gemini" => "gemini",
        "grok" | "xai" => "xai",
        "local" | "local-gguf" | "gguf" => mesa_proto::LOCAL_GGUF_PROVIDER_ID,
        other => other,
    };

    if let Some(provider) = snap
        .providers
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(api_id))
    {
        if provider.has_key || crate::provider::is_local_provider(&provider.id) {
            let model_id = pick_model(requested_model, &provider.models)?;
            return Ok(ResolvedTarget::Api {
                provider_id: provider.id.clone(),
                base_url: provider.base_url.clone(),
                model_id,
            });
        }
    }

    // Fallback for bare `"deepseek"`: try `cli-deepseek`, then `opencode` (which hosts DeepSeek models).
    if api_id == "deepseek" {
        if let Ok(resolved) = resolve_harness(HarnessId::Deepseek, requested_model, snap) {
            return Ok(resolved);
        }
        if let Some(opencode) = snap
            .providers
            .iter()
            .find(|p| p.id == "opencode" && p.has_key)
        {
            let hint = requested_model.unwrap_or("deepseek");
            let model_id = pick_model(Some(hint), &opencode.models)?;
            return Ok(ResolvedTarget::Api {
                provider_id: opencode.id.clone(),
                base_url: opencode.base_url.clone(),
                model_id,
            });
        }
    }

    Err(format!(
        "Provider or harness '{raw_provider}' is not configured or signed in. Call list_agents to inspect ready targets."
    ))
}

fn resolve_harness(
    id: HarnessId,
    requested_model: Option<&str>,
    snap: &AgentsRuntimeSnapshot,
) -> Result<ResolvedTarget, String> {
    let info = snap
        .harnesses
        .iter()
        .find(|h| h.id == id)
        .ok_or_else(|| format!("{} is not installed.", id.cli_name()))?;
    if !info.ready || !info.signed_in {
        return Err(format!(
            "{} is not ready or signed in. Open Providers & Models to connect it.",
            id.cli_name()
        ));
    }
    let model_id = if info.models.is_empty() {
        requested_model.unwrap_or("").to_owned()
    } else {
        pick_model(requested_model, &info.models)?
    };
    Ok(ResolvedTarget::Harness {
        id,
        provider_id: id.provider_id().to_owned(),
        model_id,
    })
}

/// Resolve an exact, prefix, or case-insensitive substring match against available models.
fn pick_model(requested: Option<&str>, available: &[String]) -> Result<String, String> {
    let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return available
            .first()
            .cloned()
            .ok_or_else(|| "No model available for this provider.".to_owned());
    };
    if let Some(exact) = available.iter().find(|m| m.eq_ignore_ascii_case(req)) {
        return Ok(exact.clone());
    }
    let lower = req.to_ascii_lowercase();
    if let Some(matched) = available
        .iter()
        .find(|m| m.to_ascii_lowercase().contains(&lower))
    {
        return Ok(matched.clone());
    }
    // Allow explicit model ids even if not in the static catalog list.
    Ok(req.to_owned())
}

/// Run one direct-API delegated worker turn via `generation::run_generation`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_api_worker(
    agent_id: &str,
    chat_session_id: &str,
    provider_id: &str,
    base_url: &str,
    model_id: &str,
    role_label: &str,
    mode: DelegateMode,
    prompt: &str,
    mut turns: Vec<ChatTurn>,
    worktree_dir: Option<&Path>,
    snap: &AgentsRuntimeSnapshot,
    web_mcp: Arc<WebMcpService>,
    stream_sink: Option<(UnboundedSender<AgentAsk>, String, String)>,
    cancel: CancellationToken,
) -> WorkerTurnOutcome {
    let api_key = snap.api_keys.get(provider_id).cloned().unwrap_or_default();
    if mesa_proto::provider_needs_api_key(provider_id) && api_key.is_empty() {
        return WorkerTurnOutcome {
            output: String::new(),
            error: Some(format!("No API key configured for '{provider_id}'.")),
            turns,
            cli_session_id: None,
        };
    }

    // Relative root path inside workspace for tool confinement.
    let rel_root = match (mode, worktree_dir) {
        (DelegateMode::Edit, Some(wt)) => wt
            .strip_prefix(&snap.workspace_root)
            .ok()
            .map(|p| p.to_string_lossy().trim_matches('/').to_owned())
            .unwrap_or_default(),
        _ => snap
            .active_project_root
            .as_deref()
            .map(|p| p.trim().trim_matches('/').to_owned())
            .unwrap_or_default(),
    };

    if turns.is_empty() {
        let mut system = format!(
            "You are a focused delegated worker ({role_label}) in Mesa's Orchestrator V3. \
             Mode: {}. Return a concise, factual, directly usable answer for the Coordinator.",
            mode.as_str()
        );
        if !rel_root.is_empty() {
            let project = ProjectSummary {
                name: rel_root.rsplit('/').next().unwrap_or(&rel_root).to_owned(),
                root_path: rel_root.clone(),
                ..ProjectSummary::default()
            };
            if let Some(ctx) =
                collect_workspace_context(snap.launcher.as_ref(), &snap.workspace_root, &project)
                    .await
            {
                let block = render_workspace_block(&ctx, false, false);
                system.push_str("\n\n");
                system.push_str(&block);
            }
        }
        turns.push(ChatTurn::new(MessageRole::System, system));
    }
    turns.push(ChatTurn::new(MessageRole::User, prompt.to_owned()));

    // Attach research WebView MCPs ONLY for research workers when Research mode is enabled.
    let research_mcp_defs: Vec<McpToolDef> =
        if mode == DelegateMode::Research && snap.settings.research_mode {
            snap.research_sites
                .iter()
                .flat_map(|site| crate::web_mcp::mcp::api_tool_defs(*site))
                .collect()
        } else {
            Vec::new()
        };

    let (tool_set, tool_workspace) = if !rel_root.is_empty() && snap.launcher.is_some() {
        let mut set = if mode == DelegateMode::Edit {
            ToolSet::writable()
        } else {
            ToolSet::read_only()
        };
        set.tool_output_cap_bytes = snap.quota.tool_output_cap_bytes as usize;
        set.mcp = research_mcp_defs;
        let ws = ToolWorkspace {
            workspace: snap.workspace_root.clone(),
            root_path: rel_root,
            launcher: snap.launcher.clone(),
            extra_env: crate::git::github_env(snap.git_pat.as_deref()),
        };
        (Some(set), Some(ws))
    } else if !research_mcp_defs.is_empty() {
        let mut set = ToolSet::read_only();
        set.only_desk = true;
        set.mcp = research_mcp_defs;
        (Some(set), None)
    } else {
        (None, None)
    };

    let request = GenerationRequest {
        provider_id: provider_id.to_owned(),
        base_url: base_url.to_owned(),
        api_key,
        model: model_id.to_owned(),
        thinking: ThinkingLevel::Medium,
        turns: turns.clone(),
        session_id: format!("{chat_session_id}:{agent_id}"),
        extra_headers: Vec::new(),
        attachments: Vec::new(),
        tool_set,
        auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
        quota: snap.quota.clone(),
    };

    let (ev_tx, mut ev_rx) = unbounded_channel();
    let job = GenerationJob {
        message_id: agent_id.to_owned(),
        generation_id: 1,
        request,
        client: snap.http_client.clone(),
        token: cancel,
        events: ev_tx,
        tool_workspace,
        pilot: None,
        kling: None,
        web_mcp: if mode == DelegateMode::Research && snap.settings.research_mode {
            Some(web_mcp)
        } else {
            None
        },
        agents: None,
        local_llm: None,
        unattended: true,
        words: None,
    };
    tokio::spawn(run_generation(job));

    let mut output = String::new();
    let mut error = None;
    while let Some(ev) = ev_rx.recv().await {
        match ev.kind {
            GenEventKind::Delta { text, .. } => {
                if !text.is_empty() {
                    if let Some((tx, session_id, section_id)) = &stream_sink {
                        let _ = tx.send(AgentAsk::SectionDelta {
                            session_id: session_id.clone(),
                            section_id: section_id.clone(),
                            text: text.clone(),
                        });
                    }
                    output.push_str(&text);
                }
            }
            GenEventKind::Finished { status, error_text } => {
                if status == MessageStatus::Error {
                    error = Some(error_text.unwrap_or_else(|| "Worker failed.".to_owned()));
                } else if status == MessageStatus::Cancelled {
                    error = Some("Worker cancelled.".to_owned());
                }
                break;
            }
            _ => {}
        }
    }

    if error.is_none() && !output.is_empty() {
        turns.push(ChatTurn::new(MessageRole::Assistant, output.clone()));
    }
    WorkerTurnOutcome {
        output,
        error,
        turns,
        cli_session_id: None,
    }
}

/// Session-only `agy --settings` policy for read-only research workers.
///
/// `agy --mode=plan` expands `/plan` (asking for `implementation_plan.md`
/// approval) and runs under `request-review`, which auto-denies headless tool
/// calls (`command`, `mcp(...)`) with `status: "SUCCESS"` and empty output.
/// Passing `--dangerously-skip-permissions` alongside an explicit `write_file(*)`
/// deny rule lets research tools and MCPs execute while blocking file edits.
const AGY_RESEARCH_SETTINGS: &str = r#"{"permissions":{"deny":["write_file(*)"]}}"#;

/// Resolve `(read_only, permission_mode, agy_settings)` for a delegated CLI worker.
pub(crate) fn cli_worker_launch_flags(
    id: HarnessId,
    mode: DelegateMode,
) -> (bool, String, Option<String>) {
    match (id, mode) {
        (HarnessId::Agy, DelegateMode::Research) => (
            false,
            "auto".to_owned(),
            Some(AGY_RESEARCH_SETTINGS.to_owned()),
        ),
        (_, DelegateMode::Research) => (true, "plan".to_owned(), None),
        (_, DelegateMode::Edit) => (false, "auto".to_owned(), None),
    }
}

/// Run one CLI harness delegated worker turn via `harness::run`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_cli_worker(
    agent_id: &str,
    chat_session_id: &str,
    id: HarnessId,
    model_id: &str,
    role_label: &str,
    mode: DelegateMode,
    prompt: &str,
    resume: Option<String>,
    worktree_dir: Option<&Path>,
    snap: &AgentsRuntimeSnapshot,
    stream_sink: Option<(UnboundedSender<AgentAsk>, String, String)>,
    cancel: CancellationToken,
) -> WorkerTurnOutcome {
    let Some(launcher) = snap.launcher.clone() else {
        return WorkerTurnOutcome {
            output: String::new(),
            error: Some("Linux shell is not ready for CLI harness delegation.".to_owned()),
            turns: Vec::new(),
            cli_session_id: resume,
        };
    };

    let guest_cwd = match (mode, worktree_dir) {
        (DelegateMode::Edit, Some(wt)) => wt
            .strip_prefix(&snap.workspace_root)
            .ok()
            .map(|rel| format!("/workspace/{}", rel.to_string_lossy().trim_matches('/'))),
        _ => snap
            .active_project_root
            .as_deref()
            .map(|rel| rel.trim().trim_matches('/'))
            .filter(|rel| !rel.is_empty())
            .map(|rel| format!("/workspace/{rel}")),
    };

    let mut extra_env = crate::git::github_env(snap.git_pat.as_deref());
    extra_env.push((DELEGATE_DEPTH_ENV.to_owned(), "1".to_owned()));
    extra_env.push((DELEGATE_MODE_ENV.to_owned(), mode.as_str().to_owned()));

    let (read_only, permission_mode, agy_settings) = cli_worker_launch_flags(id, mode);
    let effective_prompt = if resume.is_none() && mode == DelegateMode::Research {
        format!(
            "[Orchestrator V3 · {role_label} · read-only research mode: inspect and research only; \
             do not modify, create, or delete files. Return a concise, factual, directly usable answer for the Coordinator.]\n\n{prompt}"
        )
    } else {
        prompt.to_owned()
    };

    let (ev_tx, mut ev_rx) = unbounded_channel();
    let run = HarnessRun {
        id,
        message_id: agent_id.to_owned(),
        generation_id: 1,
        token: cancel,
        events: ev_tx,
        launcher,
        workspace: Some(snap.workspace_root.clone()),
        guest_cwd,
        prompt: effective_prompt,
        model: model_id.to_owned(),
        permission_mode,
        read_only,
        resume: resume.clone(),
        fresh_prompt: None,
        steer: None,
        extra_env,
        permission_tx: None,
        chat_session_id: chat_session_id.to_owned(),
        source_label: format!("Orchestrator · {role_label}"),
        plan_mode: read_only && id == HarnessId::Claude,
        effort: None,
        agy_settings,
        pilot: None,
    };
    tokio::spawn(harness::run(run));

    let mut output = String::new();
    let mut error = None;
    let mut cli_session_id = resume;
    while let Some(ev) = ev_rx.recv().await {
        match ev.kind {
            GenEventKind::Delta { text, .. } => {
                if !text.is_empty() {
                    if let Some((tx, session_id, section_id)) = &stream_sink {
                        let _ = tx.send(AgentAsk::SectionDelta {
                            session_id: session_id.clone(),
                            section_id: section_id.clone(),
                            text: text.clone(),
                        });
                    }
                    output.push_str(&text);
                }
            }
            GenEventKind::CliSession(sid) => cli_session_id = Some(sid),
            GenEventKind::Finished { status, error_text } => {
                if status == MessageStatus::Error {
                    error = Some(error_text.unwrap_or_else(|| "CLI worker failed.".to_owned()));
                } else if status == MessageStatus::Cancelled {
                    error = Some("CLI worker cancelled.".to_owned());
                }
                break;
            }
            _ => {}
        }
    }

    WorkerTurnOutcome {
        output,
        error,
        turns: Vec::new(),
        cli_session_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AvailableHarness, AvailableProvider};

    fn sample_snap() -> AgentsRuntimeSnapshot {
        AgentsRuntimeSnapshot {
            active_session_id: Some("ses_1".to_owned()),
            active_project_root: Some("mesa".to_owned()),
            workspace_root: std::path::PathBuf::from("/tmp/ws"),
            launcher: None,
            http_client: reqwest::Client::new(),
            settings: mesa_proto::SectionedSettings::default(),
            quota: mesa_proto::QuotaSettings::default(),
            providers: vec![
                AvailableProvider {
                    id: "opencode".to_owned(),
                    display_name: "OpenCode Go".to_owned(),
                    base_url: "https://opencode.ai/zen/go".to_owned(),
                    has_key: true,
                    models: vec!["deepseek-v4.1-flash".to_owned(), "qwen4-max".to_owned()],
                },
                AvailableProvider {
                    id: "gemini".to_owned(),
                    display_name: "Gemini".to_owned(),
                    base_url: "https://generativelanguage.googleapis.com".to_owned(),
                    has_key: true,
                    models: vec!["gemini-3.5-flash-lite".to_owned()],
                },
            ],
            harnesses: vec![
                AvailableHarness {
                    id: HarnessId::Codex,
                    ready: true,
                    signed_in: true,
                    models: vec!["gpt-5.4".to_owned()],
                },
                AvailableHarness {
                    id: HarnessId::Agy,
                    ready: true,
                    signed_in: true,
                    models: vec!["gemini-4-neon".to_owned()],
                },
            ],
            research_sites: Vec::new(),
            git_pat: None,
            api_keys: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn resolves_opencode_deepseek_and_cli_aliases() {
        let snap = sample_snap();
        let target = resolve_target("opencode-go", Some("deepseek"), &snap).expect("opencode");
        assert_eq!(target.provider_id(), "opencode");
        assert_eq!(target.model_id(), "deepseek-v4.1-flash");

        let bare_ds = resolve_target("deepseek", None, &snap).expect("fallback to opencode");
        assert_eq!(bare_ds.provider_id(), "opencode");
        assert_eq!(bare_ds.model_id(), "deepseek-v4.1-flash");

        let codex = resolve_target("codex", None, &snap).expect("codex");
        assert_eq!(codex.provider_id(), "cli-codex");
        assert_eq!(codex.model_id(), "gpt-5.4");

        let agy = resolve_target("antigravity", None, &snap).expect("agy");
        assert_eq!(agy.provider_id(), "cli-agy");
        assert_eq!(agy.model_id(), "gemini-4-neon");
    }

    #[test]
    fn rejects_unconfigured_provider() {
        let snap = sample_snap();
        assert!(resolve_target("anthropic", None, &snap).is_err());
        assert!(resolve_target("claude", None, &snap).is_err());
    }

    #[test]
    fn agy_research_worker_skips_plan_mode_and_denies_file_writes() {
        let (ro, mode, settings) = cli_worker_launch_flags(HarnessId::Agy, DelegateMode::Research);
        assert!(!ro);
        assert_eq!(mode, "auto");
        assert!(settings
            .as_deref()
            .is_some_and(|s| s.contains("write_file(*)")));

        // Other CLI harnesses keep read-only plan mode for research.
        for harness in [HarnessId::Claude, HarnessId::Codex, HarnessId::Deepseek] {
            let (ro, mode, settings) = cli_worker_launch_flags(harness, DelegateMode::Research);
            assert!(ro, "{harness:?}");
            assert_eq!(mode, "plan", "{harness:?}");
            assert!(settings.is_none(), "{harness:?}");
        }

        // Edit mode always runs auto with no write deny rule.
        for harness in HarnessId::ALL {
            let (ro, mode, settings) = cli_worker_launch_flags(harness, DelegateMode::Edit);
            assert!(!ro, "{harness:?}");
            assert_eq!(mode, "auto", "{harness:?}");
            assert!(settings.is_none(), "{harness:?}");
        }
    }
}
