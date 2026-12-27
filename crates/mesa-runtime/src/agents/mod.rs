//! Orchestrator V3 (`mesa-agents`): on-demand cross-harness and multi-model delegation.
//!
//! Exposed as a built-in MCP server only when Orchestrator mode is active in the
//! Select Model sheet. A single Lead/Coordinator chat works normally unless the
//! user asks or permits it to delegate to other models/harnesses (parallel
//! helpers, Planner→Executor→Reviewer→Fixer roles, or Table mode with a
//! referee). Delegated workers run either read-only (`research`) in the shared
//! workspace or writable (`edit`) in isolated git worktrees, and never receive
//! `mesa-agents` or `mesa-kling`.

pub mod mcp;
mod runner;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_core::{new_id, now_ms};
use mesa_proto::{
    HarnessId, McpServerConfig, McpTestResult, QuotaSettings, SectionStatus, SectionSummary,
    SectionedRunStatus, SectionedRunSummary, SectionedSettings,
};
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::{oneshot, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::git::checkpoint::GitContext;
use crate::provider::ChatTurn;
use crate::sectioned::worktree::{self, MergeOutcome};
use crate::shell::ShellLauncher;
use crate::web_mcp::{WebMcpService, WebMcpSite};

/// Environment variable set on delegated CLI workers to block recursive delegation.
pub const DELEGATE_DEPTH_ENV: &str = "MESA_DELEGATE_DEPTH";

/// Environment variable set on delegated CLI workers (`"research"` | `"edit"`).
pub const DELEGATE_MODE_ENV: &str = "MESA_DELEGATE_MODE";

/// Hard phone-safety cap on concurrent direct-API delegate workers.
const MAX_API_WORKERS: usize = 4;

/// Hard phone-safety cap on concurrent CLI harness delegate workers.
const MAX_CLI_WORKERS: usize = 2;

/// Maximum characters kept in a worker's summary output returned to the Coordinator.
const MAX_OUTPUT_CHARS: usize = 24_000;

/// Maximum diff preview characters returned to the Coordinator after an edit worker finishes.
const MAX_DIFF_PREVIEW_CHARS: usize = 12_000;

/// Default wait budget for `wait=true` delegation/check calls so the MCP tool
/// always returns cleanly before a CLI harness's ~3-minute tool timeout.
const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 120;

/// Hard upper bound for caller-supplied `timeout_secs` on `check_agents`.
const MAX_WAIT_TIMEOUT_SECS: u64 = 150;

/// Delegation execution mode for one worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegateMode {
    /// Read-only in the shared workspace (zero git worktree overhead).
    Research,
    /// Writable in an isolated git worktree branch.
    Edit,
}

impl DelegateMode {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw
            .unwrap_or("research")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "edit" | "write" | "worktree" | "code" => Self::Edit,
            _ => Self::Research,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Research => "research",
            Self::Edit => "edit",
        }
    }
}

/// Lifecycle state of one delegated worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    Merged,
    Discarded,
}

impl WorkerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Merged => "merged",
            Self::Discarded => "discarded",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// One configured API provider visible to the Coordinator.
#[derive(Debug, Clone)]
pub struct AvailableProvider {
    pub id: String,
    pub display_name: String,
    pub base_url: String,
    pub has_key: bool,
    pub models: Vec<String>,
}

/// One CLI harness visible to the Coordinator.
#[derive(Debug, Clone)]
pub struct AvailableHarness {
    pub id: HarnessId,
    pub ready: bool,
    pub signed_in: bool,
    pub models: Vec<String>,
}

/// Live snapshot supplied by the session actor for each delegation request.
///
/// Intentionally has no `Debug` implementation because `api_keys` holds
/// in-memory provider secrets strictly inside daemon RAM.
pub struct AgentsRuntimeSnapshot {
    pub active_session_id: Option<String>,
    pub active_project_root: Option<String>,
    pub workspace_root: PathBuf,
    pub launcher: Option<ShellLauncher>,
    pub http_client: reqwest::Client,
    pub settings: SectionedSettings,
    pub quota: QuotaSettings,
    pub providers: Vec<AvailableProvider>,
    pub harnesses: Vec<AvailableHarness>,
    pub research_sites: Vec<WebMcpSite>,
    pub git_pat: Option<String>,
    pub api_keys: HashMap<String, String>,
}

/// Side-effect request sent from [`AgentsService`] to the session actor.
pub enum AgentAsk {
    /// Fetch live provider/harness/project/settings state from the session actor.
    RuntimeInfo {
        reply: oneshot::Sender<AgentsRuntimeSnapshot>,
    },
    /// Ask the user to approve delegating to `provider_id / model_id` in this chat.
    Approve {
        chat_session_id: String,
        provider_id: String,
        model_id: String,
        mode: DelegateMode,
        role_label: String,
        summary: String,
        preview: String,
        approval_mode: String,
        reply: oneshot::Sender<(bool, Option<String>)>,
    },
    /// Non-blocking status notice shown in Mesa's UI.
    Notice { ok: bool, text: String },
    /// Create or update an inline Orchestrator V3 live run card in chat.
    RunUpsert(SectionedRunSummary),
    /// Create or update one expandable worker step inside an inline run card.
    SectionUpsert(SectionSummary),
    /// Stream one live text chunk into a running worker card.
    SectionDelta {
        session_id: String,
        section_id: String,
        text: String,
    },
}

/// One task requested by the Coordinator in `delegate_tasks`.
#[derive(Debug, Clone)]
pub struct DelegateTaskInput {
    pub provider: String,
    pub model: Option<String>,
    pub role: Option<String>,
    pub mode: DelegateMode,
    pub prompt: String,
}

/// Resolved execution target for a delegated worker.
#[derive(Debug, Clone)]
pub(crate) enum ResolvedTarget {
    Harness {
        id: HarnessId,
        provider_id: String,
        model_id: String,
    },
    Api {
        provider_id: String,
        base_url: String,
        model_id: String,
    },
}

impl ResolvedTarget {
    pub fn provider_id(&self) -> &str {
        match self {
            Self::Harness { provider_id, .. } | Self::Api { provider_id, .. } => provider_id,
        }
    }

    pub fn model_id(&self) -> &str {
        match self {
            Self::Harness { model_id, .. } | Self::Api { model_id, .. } => model_id,
        }
    }

    pub fn is_cli(&self) -> bool {
        matches!(self, Self::Harness { .. })
    }
}

/// Stored state of one live or completed delegated worker.
struct AgentWorker {
    id: String,
    chat_session_id: String,
    run_id: String,
    section_id: String,
    role_label: String,
    target: ResolvedTarget,
    mode: DelegateMode,
    status: WorkerStatus,
    repo_dir: Option<PathBuf>,
    worktree_dir: Option<PathBuf>,
    branch: Option<String>,
    turns: Vec<ChatTurn>,
    cli_session_id: Option<String>,
    output: String,
    diff_stat: String,
    diff_preview: String,
    commit_sha: Option<String>,
    error: Option<String>,
    started_at_ms: u64,
    finished_at_ms: Option<u64>,
    cancel: CancellationToken,
    done_notify: Arc<Notify>,
}

impl AgentWorker {
    fn to_json(&self) -> Value {
        let mut obj = json!({
            "agent_id": self.id,
            "role": self.role_label,
            "provider": self.target.provider_id(),
            "model": self.target.model_id(),
            "mode": self.mode.as_str(),
            "status": self.status.as_str(),
            "started_at_ms": self.started_at_ms,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(finished) = self.finished_at_ms {
                map.insert("finished_at_ms".to_owned(), json!(finished));
            }
            if !self.output.is_empty() {
                map.insert("output".to_owned(), json!(self.output));
            }
            if let Some(err) = &self.error {
                map.insert("error".to_owned(), json!(err));
            }
            if self.mode == DelegateMode::Edit {
                if let Some(branch) = &self.branch {
                    map.insert("branch".to_owned(), json!(branch));
                }
                if let Some(sha) = &self.commit_sha {
                    map.insert("commit_sha".to_owned(), json!(sha));
                }
                if !self.diff_stat.is_empty() {
                    map.insert("diff_stat".to_owned(), json!(self.diff_stat));
                }
                if !self.diff_preview.is_empty() {
                    map.insert("diff_preview".to_owned(), json!(self.diff_preview));
                }
            }
        }
        obj
    }
}

/// Process-wide Orchestrator V3 delegation coordinator shared by the bridge and API tool loop.
pub struct AgentsService {
    workers: Mutex<HashMap<String, AgentWorker>>,
    v3_runs: Mutex<HashMap<String, SectionedRunSummary>>,
    next_id: AtomicU64,
    asks_tx: UnboundedSender<AgentAsk>,
    asks_rx: Mutex<Option<UnboundedReceiver<AgentAsk>>>,
    api_sem: Arc<Semaphore>,
    cli_sem: Arc<Semaphore>,
    web_mcp: Arc<WebMcpService>,
}

impl AgentsService {
    pub fn new(web_mcp: Arc<WebMcpService>) -> Self {
        let (asks_tx, asks_rx) = unbounded_channel();
        Self {
            workers: Mutex::new(HashMap::new()),
            v3_runs: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            asks_tx,
            asks_rx: Mutex::new(Some(asks_rx)),
            api_sem: Arc::new(Semaphore::new(MAX_API_WORKERS)),
            cli_sem: Arc::new(Semaphore::new(MAX_CLI_WORKERS)),
            web_mcp,
        }
    }

    /// Take the actor-side receiver once when `Session::run` starts.
    pub fn take_asks(&self) -> Option<UnboundedReceiver<AgentAsk>> {
        self.asks_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Live probe result shown in the MCP Servers sheet.
    pub fn probe(&self, server: &McpServerConfig) -> McpTestResult {
        let running = self
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|w| w.status == WorkerStatus::Running)
            .count();
        let detail = if running > 0 {
            format!(
                "{} tools · Ready ({running} active worker{})",
                mcp::TOOL_COUNT,
                if running == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "{} tools · Ready (active in Orchestrator mode)",
                mcp::TOOL_COUNT
            )
        };
        McpTestResult {
            server_id: server.id.clone(),
            ok: true,
            tool_count: mcp::TOOL_COUNT,
            detail,
        }
    }

    /// Fetch live provider/harness/project/settings context from the session actor.
    async fn runtime_snapshot(&self) -> Result<AgentsRuntimeSnapshot, String> {
        let (tx, rx) = oneshot::channel();
        self.asks_tx
            .send(AgentAsk::RuntimeInfo { reply: tx })
            .map_err(|_| "Orchestrator service is not attached to an active session.".to_owned())?;
        rx.await
            .map_err(|_| "Timed out reading Orchestrator runtime state.".to_owned())
    }

    /// Request user approval for a `(provider_id, model_id)` pair unless `approval_mode == "auto"`.
    #[allow(clippy::too_many_arguments)]
    async fn request_approval(
        &self,
        chat_session_id: &str,
        provider_id: &str,
        model_id: &str,
        mode: DelegateMode,
        role_label: &str,
        summary: String,
        preview: String,
        approval_mode: &str,
    ) -> Result<(), String> {
        if approval_mode == "auto" {
            return Ok(());
        }
        let (tx, rx) = oneshot::channel();
        self.asks_tx
            .send(AgentAsk::Approve {
                chat_session_id: chat_session_id.to_owned(),
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
                mode,
                role_label: role_label.to_owned(),
                summary,
                preview,
                approval_mode: approval_mode.to_owned(),
                reply: tx,
            })
            .map_err(|_| "Could not request delegation approval.".to_owned())?;
        match rx.await {
            Ok((true, _)) => Ok(()),
            Ok((false, Some(reason))) if !reason.trim().is_empty() => Err(format!(
                "User denied delegating to {provider_id}/{model_id}: {reason}"
            )),
            _ => Err(format!(
                "User denied delegating to {provider_id}/{model_id}."
            )),
        }
    }

    fn emit_notice(&self, ok: bool, text: impl Into<String>) {
        let _ = self.asks_tx.send(AgentAsk::Notice {
            ok,
            text: text.into(),
        });
    }

    fn emit_run_upsert(&self, run: SectionedRunSummary) {
        let _ = self.asks_tx.send(AgentAsk::RunUpsert(run));
    }

    fn emit_section_upsert(&self, section: SectionSummary) {
        let _ = self.asks_tx.send(AgentAsk::SectionUpsert(section));
    }

    /// Update one section in `v3_runs`, recompute the parent run status, and emit both.
    fn sync_v3_section(&self, run_id: &str, section: SectionSummary) {
        self.emit_section_upsert(section.clone());
        let updated_run = {
            let mut runs = self.v3_runs.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(run) = runs.get_mut(run_id) else {
                return;
            };
            if let Some(existing) = run.sections.iter_mut().find(|s| s.id == section.id) {
                *existing = section;
            } else {
                run.sections.push(section);
            }
            let any_running = run
                .sections
                .iter()
                .any(|s| matches!(s.status, SectionStatus::Running | SectionStatus::Pending));
            let any_failed = run
                .sections
                .iter()
                .any(|s| s.status == SectionStatus::Failed);
            let all_cancelled = !run.sections.is_empty()
                && run
                    .sections
                    .iter()
                    .all(|s| s.status == SectionStatus::Cancelled);
            run.status = if any_running {
                SectionedRunStatus::Running
            } else if all_cancelled {
                SectionedRunStatus::Cancelled
            } else if any_failed {
                SectionedRunStatus::Failed
            } else {
                SectionedRunStatus::Completed
            };
            run.clone()
        };
        self.emit_run_upsert(updated_run);
    }

    fn append_v3_merge_note(&self, run_id: &str, note: &str) {
        let updated_run = {
            let mut runs = self.v3_runs.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(run) = runs.get_mut(run_id) else {
                return;
            };
            if !run.merged_output.is_empty() {
                run.merged_output.push('\n');
            }
            run.merged_output.push_str(note);
            run.clone()
        };
        self.emit_run_upsert(updated_run);
    }

    /// List every ready CLI harness and configured API provider + models.
    pub async fn list_agents(&self) -> Result<Value, String> {
        let snap = self.runtime_snapshot().await?;
        let harnesses: Vec<Value> = snap
            .harnesses
            .iter()
            .filter(|h| h.ready && h.signed_in)
            .map(|h| {
                json!({
                    "provider": h.id.provider_id(),
                    "aliases": [h.id.as_str(), h.id.name()],
                    "kind": "cli_harness",
                    "models": h.models,
                })
            })
            .collect();
        let providers: Vec<Value> = snap
            .providers
            .iter()
            .filter(|p| p.has_key || crate::provider::is_local_provider(&p.id))
            .map(|p| {
                json!({
                    "provider": p.id,
                    "name": p.display_name,
                    "kind": "api_provider",
                    "models": p.models,
                })
            })
            .collect();
        let research_mcps: Vec<&str> = snap
            .research_sites
            .iter()
            .map(|s| s.server_name())
            .collect();
        Ok(json!({
            "cli_harnesses": harnesses,
            "api_providers": providers,
            "constraints": {
                "read_only": snap.settings.read_only,
                "approval_mode": snap.settings.approval_mode,
                "research_mode": snap.settings.research_mode,
                "research_mcps_for_workers": research_mcps,
                "max_parallel_api": MAX_API_WORKERS.min(snap.settings.parallel_concurrency.max(1) as usize),
                "max_parallel_cli": MAX_CLI_WORKERS.min(snap.settings.parallel_concurrency.max(1) as usize),
                "active_project": snap.active_project_root,
            }
        }))
    }

    /// Spawn one or more delegated tasks in parallel (waiting or background).
    pub async fn delegate_tasks(
        self: &Arc<Self>,
        chat_session_id: &str,
        tasks: Vec<DelegateTaskInput>,
        wait: bool,
    ) -> Result<Value, String> {
        if tasks.is_empty() {
            return Err("tasks must contain at least one item.".to_owned());
        }
        let snap = Arc::new(self.runtime_snapshot().await?);
        let max_batch = snap.settings.parallel_concurrency.clamp(1, 6) as usize;
        if tasks.len() > max_batch {
            return Err(format!(
                "Requested {} parallel tasks, which exceeds the configured limit of {max_batch}. Split into smaller batches.",
                tasks.len()
            ));
        }

        // Resolve and validate every task up front before requesting any approval.
        let mut prepared = Vec::with_capacity(tasks.len());
        for (idx, task) in tasks.into_iter().enumerate() {
            if task.prompt.trim().is_empty() {
                return Err(format!("Task #{} has an empty prompt.", idx + 1));
            }
            if task.mode == DelegateMode::Edit && snap.settings.read_only {
                return Err(
                    "Read-only safety switch is ON in Orchestrator settings; only 'research' mode is allowed."
                        .to_owned(),
                );
            }
            let target = runner::resolve_target(&task.provider, task.model.as_deref(), &snap)?;
            let role_label = task
                .role
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if task.mode == DelegateMode::Edit {
                        format!("Editor {}", idx + 1)
                    } else {
                        format!("Researcher {}", idx + 1)
                    }
                });
            prepared.push((target, role_label, task.mode, task.prompt));
        }

        // Ask approval once per unique (provider, model) in this batch.
        let mut seen_models: HashSet<(String, String)> = HashSet::new();
        for (target, role_label, mode, prompt) in &prepared {
            let key = (
                target.provider_id().to_owned(),
                target.model_id().to_owned(),
            );
            if !seen_models.insert(key) {
                continue;
            }
            let count = prepared
                .iter()
                .filter(|(t, _, _, _)| {
                    t.provider_id() == target.provider_id() && t.model_id() == target.model_id()
                })
                .count();
            let summary = if count > 1 {
                format!(
                    "Run {count}x {} / {} ({})",
                    target.provider_id(),
                    target.model_id(),
                    mode.as_str()
                )
            } else {
                format!(
                    "Run {} / {} as {} ({})",
                    target.provider_id(),
                    target.model_id(),
                    role_label,
                    mode.as_str()
                )
            };
            let preview: String = prompt.trim().chars().take(240).collect();
            self.request_approval(
                chat_session_id,
                target.provider_id(),
                target.model_id(),
                *mode,
                role_label,
                summary,
                preview,
                &snap.settings.approval_mode,
            )
            .await?;
        }

        // Validate repo / worktree availability for any Edit tasks.
        let edit_needed = prepared.iter().any(|(_, _, m, _)| *m == DelegateMode::Edit);
        let edit_repo_dir = if edit_needed {
            let launcher = snap.launcher.as_ref().ok_or_else(|| {
                "Edit delegation requires Mesa's Linux shell to be ready.".to_owned()
            })?;
            let rel = snap
                .active_project_root
                .as_deref()
                .map(|p| p.trim().trim_matches('/'))
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    "Edit delegation requires an active Git project; use mode='research' in general chat."
                        .to_owned()
                })?;
            let repo_dir = snap.workspace_root.join(rel);
            if !repo_dir.join(".git").is_dir() {
                return Err(format!(
                    "Project '{}' is not a Git repository; cannot create an isolated worktree.",
                    rel
                ));
            }
            let _ = launcher;
            Some(repo_dir)
        } else {
            None
        };

        let effective_session_id = if chat_session_id.trim().is_empty() {
            snap.active_session_id.clone().unwrap_or_default()
        } else {
            chat_session_id.to_owned()
        };
        let run_id = new_id("v3run");
        let run_created_at = now_ms();

        let mut spawned_ids = Vec::with_capacity(prepared.len());
        let mut initial_sections = Vec::with_capacity(prepared.len());
        let mut jobs_to_spawn = Vec::with_capacity(prepared.len());

        for (target, role_label, mode, prompt) in prepared {
            let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
            let agent_id = format!("ag_{seq}");
            let section_id = format!("{run_id}:{agent_id}");
            let (repo_dir, worktree_dir, branch) = if mode == DelegateMode::Edit {
                let repo = edit_repo_dir
                    .clone()
                    .ok_or_else(|| "Missing Git repo for edit worktree.".to_owned())?;
                let launcher = snap
                    .launcher
                    .clone()
                    .ok_or_else(|| "Linux shell unavailable for worktree creation.".to_owned())?;
                let git = GitContext::new(launcher, snap.workspace_root.clone());
                let wt_dir = worktree::worktree_dir(&snap.workspace_root, "agents", seq as u32);
                let branch = format!("mesa/agents/{agent_id}");
                let repo_c = repo.clone();
                let wt_c = wt_dir.clone();
                let br_c = branch.clone();
                tokio::task::spawn_blocking(move || {
                    worktree::create_worktree(&git, &repo_c, &wt_c, &br_c, "HEAD")
                })
                .await
                .map_err(|err| format!("Worktree task failed: {err}"))??;
                (Some(repo), Some(wt_dir), Some(branch))
            } else {
                (None, None, None)
            };

            let section_row = SectionSummary {
                id: section_id.clone(),
                run_id: run_id.clone(),
                session_id: effective_session_id.clone(),
                title: role_label.clone(),
                status: SectionStatus::Running,
                output: String::new(),
                error: String::new(),
                provider_id: target.provider_id().to_owned(),
                model_id: target.model_id().to_owned(),
            };
            initial_sections.push(section_row);

            let cancel = CancellationToken::new();
            let done_notify = Arc::new(Notify::new());
            let worker = AgentWorker {
                id: agent_id.clone(),
                chat_session_id: effective_session_id.clone(),
                run_id: run_id.clone(),
                section_id: section_id.clone(),
                role_label: role_label.clone(),
                target: target.clone(),
                mode,
                status: WorkerStatus::Running,
                repo_dir: repo_dir.clone(),
                worktree_dir: worktree_dir.clone(),
                branch: branch.clone(),
                turns: Vec::new(),
                cli_session_id: None,
                output: String::new(),
                diff_stat: String::new(),
                diff_preview: String::new(),
                commit_sha: None,
                error: None,
                started_at_ms: now_ms(),
                finished_at_ms: None,
                cancel: cancel.clone(),
                done_notify: Arc::clone(&done_notify),
            };
            self.workers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(agent_id.clone(), worker);

            spawned_ids.push(agent_id.clone());
            jobs_to_spawn.push((
                agent_id,
                section_id,
                target,
                role_label,
                mode,
                prompt,
                worktree_dir,
                cancel,
            ));
        }

        // Publish the live inline Orchestrator V3 card immediately before workers start streaming.
        if !effective_session_id.is_empty() {
            let run = SectionedRunSummary {
                id: run_id.clone(),
                session_id: effective_session_id.clone(),
                prompt: String::new(),
                status: SectionedRunStatus::Running,
                sections: initial_sections.clone(),
                merged_output: String::new(),
                created_at_ms: run_created_at,
            };
            self.v3_runs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(run_id.clone(), run.clone());
            self.emit_run_upsert(run);
            for sec in initial_sections {
                self.emit_section_upsert(sec);
            }
        }

        for (agent_id, section_id, target, role_label, mode, prompt, worktree_dir, cancel) in
            jobs_to_spawn
        {
            let svc = Arc::clone(self);
            let snap_c = Arc::clone(&snap);
            let chat_id = effective_session_id.clone();
            let run_id_c = run_id.clone();
            tokio::spawn(async move {
                svc.execute_worker_turn(
                    agent_id,
                    chat_id,
                    run_id_c,
                    section_id,
                    target,
                    role_label,
                    mode,
                    prompt,
                    Vec::new(),
                    None,
                    worktree_dir,
                    snap_c,
                    cancel,
                )
                .await;
            });
        }

        let finished = if wait {
            self.wait_for_workers(&spawned_ids, Duration::from_secs(DEFAULT_WAIT_TIMEOUT_SECS))
                .await
        } else {
            false
        };

        let results = self.snapshot_workers(&spawned_ids);
        let still_running = running_ids_from(&results);
        let timed_out = wait && !finished && !still_running.is_empty();
        let mut payload = json!({
            "waited": wait,
            "timed_out": timed_out,
            "still_running": still_running,
            "agents": results,
        });
        if timed_out {
            if let Some(map) = payload.as_object_mut() {
                map.insert(
                    "hint".to_owned(),
                    json!("Some workers are still running in the background. Call check_agents(wait=true) to continue waiting or check_agents(wait=false) to inspect status without blocking."),
                );
            }
        }
        Ok(payload)
    }

    /// Check status and outputs of specific or all delegated workers, optionally waiting
    /// up to `timeout_secs` (default 120s, max 150s) so the MCP call never hits client timeouts.
    pub async fn check_agents(
        &self,
        agent_ids: Vec<String>,
        wait: bool,
        timeout_secs: Option<u64>,
    ) -> Result<Value, String> {
        let ids: Vec<String> = {
            let map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            if agent_ids.is_empty() {
                let mut rows: Vec<(u64, String)> = map
                    .values()
                    .map(|w| (w.started_at_ms, w.id.clone()))
                    .collect();
                rows.sort();
                rows.into_iter().map(|(_, id)| id).collect()
            } else {
                agent_ids
                    .iter()
                    .filter(|id| map.contains_key(id.as_str()))
                    .cloned()
                    .collect()
            }
        };
        if ids.is_empty() {
            return Ok(json!({
                "waited": wait,
                "timed_out": false,
                "still_running": [],
                "agents": [],
            }));
        }
        let finished = if wait {
            let limit = Duration::from_secs(
                timeout_secs
                    .unwrap_or(DEFAULT_WAIT_TIMEOUT_SECS)
                    .clamp(1, MAX_WAIT_TIMEOUT_SECS),
            );
            self.wait_for_workers(&ids, limit).await
        } else {
            false
        };
        let results = self.snapshot_workers(&ids);
        let still_running = running_ids_from(&results);
        let timed_out = wait && !finished && !still_running.is_empty();
        let mut payload = json!({
            "waited": wait,
            "timed_out": timed_out,
            "still_running": still_running,
            "agents": results,
        });
        if timed_out {
            if let Some(map) = payload.as_object_mut() {
                map.insert(
                    "hint".to_owned(),
                    json!("Some workers are still running. Call check_agents(wait=true) again to continue waiting, or check_agents(wait=false) to inspect status without blocking."),
                );
            }
        }
        Ok(payload)
    }

    /// Send a follow-up message to an existing worker, preserving its conversation & worktree.
    pub async fn message_agent(
        self: &Arc<Self>,
        chat_session_id: &str,
        agent_id: &str,
        message: String,
        wait: bool,
    ) -> Result<Value, String> {
        if message.trim().is_empty() {
            return Err("message cannot be empty.".to_owned());
        }
        let snap = Arc::new(self.runtime_snapshot().await?);
        let (
            run_id,
            section_id,
            effective_session_id,
            target,
            role_label,
            mode,
            prior_turns,
            cli_session_id,
            worktree_dir,
            cancel,
        ) = {
            let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(worker) = map.get_mut(agent_id) else {
                return Err(format!("Unknown agent_id '{agent_id}'."));
            };
            if worker.status == WorkerStatus::Running {
                return Err(format!(
                    "Agent '{agent_id}' is still running; wait for it with check_agents first."
                ));
            }
            if matches!(
                worker.status,
                WorkerStatus::Merged | WorkerStatus::Discarded
            ) {
                return Err(format!(
                    "Agent '{agent_id}' is already {}; spawn a new worker instead.",
                    worker.status.as_str()
                ));
            }
            let follow_seq = self.next_id.fetch_add(1, Ordering::Relaxed);
            worker.section_id = format!("{}:{agent_id}:f{follow_seq}", worker.run_id);
            worker.status = WorkerStatus::Running;
            worker.output.clear();
            worker.diff_stat.clear();
            worker.diff_preview.clear();
            worker.error = None;
            worker.finished_at_ms = None;
            worker.cancel = CancellationToken::new();
            // Keep the existing `done_notify` instance so any concurrent waiter
            // observing this worker can never be stranded on a replaced handle.
            let sess = if worker.chat_session_id.is_empty() {
                if chat_session_id.trim().is_empty() {
                    snap.active_session_id.clone().unwrap_or_default()
                } else {
                    chat_session_id.to_owned()
                }
            } else {
                worker.chat_session_id.clone()
            };
            (
                worker.run_id.clone(),
                worker.section_id.clone(),
                sess,
                worker.target.clone(),
                worker.role_label.clone(),
                worker.mode,
                worker.turns.clone(),
                worker.cli_session_id.clone(),
                worker.worktree_dir.clone(),
                worker.cancel.clone(),
            )
        };
        let follow_title = format!("{role_label} · Follow-up");
        if !effective_session_id.is_empty() {
            self.sync_v3_section(
                &run_id,
                SectionSummary {
                    id: section_id.clone(),
                    run_id: run_id.clone(),
                    session_id: effective_session_id.clone(),
                    title: follow_title.clone(),
                    status: SectionStatus::Running,
                    output: String::new(),
                    error: String::new(),
                    provider_id: target.provider_id().to_owned(),
                    model_id: target.model_id().to_owned(),
                },
            );
        }

        let svc = Arc::clone(self);
        let id = agent_id.to_owned();
        let chat_id = effective_session_id;
        tokio::spawn(async move {
            svc.execute_worker_turn(
                id,
                chat_id,
                run_id,
                section_id,
                target,
                follow_title,
                mode,
                message,
                prior_turns,
                cli_session_id,
                worktree_dir,
                snap,
                cancel,
            )
            .await;
        });

        let finished = if wait {
            self.wait_for_workers(
                &[agent_id.to_owned()],
                Duration::from_secs(DEFAULT_WAIT_TIMEOUT_SECS),
            )
            .await
        } else {
            false
        };
        let mut result = self
            .snapshot_workers(&[agent_id.to_owned()])
            .into_iter()
            .next()
            .unwrap_or_else(|| json!({}));
        if wait && !finished && result.get("status").and_then(Value::as_str) == Some("running") {
            if let Some(map) = result.as_object_mut() {
                map.insert("timed_out".to_owned(), json!(true));
                map.insert(
                    "hint".to_owned(),
                    json!("Worker is still running in the background. Call check_agents(wait=true) to collect its reply."),
                );
            }
        }
        Ok(result)
    }

    /// Automatically merge a completed `edit` worker's worktree branch into the main checkout.
    pub async fn merge_agent(&self, agent_id: &str) -> Result<Value, String> {
        let snap = self.runtime_snapshot().await?;
        let launcher = snap
            .launcher
            .clone()
            .ok_or_else(|| "Linux shell is not ready for git merge.".to_owned())?;
        let (repo_dir, wt_dir, branch, role_label, commit_sha) = {
            let map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(worker) = map.get(agent_id) else {
                return Err(format!("Unknown agent_id '{agent_id}'."));
            };
            if worker.mode != DelegateMode::Edit {
                return Err(format!(
                    "Agent '{agent_id}' ran in research mode and has no worktree branch to merge."
                ));
            }
            if worker.status == WorkerStatus::Running {
                return Err(format!(
                    "Agent '{agent_id}' is still running; wait before merging."
                ));
            }
            if worker.status == WorkerStatus::Merged {
                return Ok(json!({
                    "agent_id": agent_id,
                    "status": "merged",
                    "detail": "Already merged.",
                }));
            }
            let Some(repo) = worker.repo_dir.clone() else {
                return Err("Missing repo directory for worktree merge.".to_owned());
            };
            let Some(wt) = worker.worktree_dir.clone() else {
                return Err("Missing worktree directory for merge.".to_owned());
            };
            let Some(br) = worker.branch.clone() else {
                return Err("Missing branch name for merge.".to_owned());
            };
            (
                repo,
                wt,
                br,
                worker.role_label.clone(),
                worker.commit_sha.clone(),
            )
        };

        if commit_sha.is_none() {
            // Worker made no file edits: clean up worktree and mark merged cleanly.
            let git = GitContext::new(launcher, snap.workspace_root.clone());
            let repo_c = repo_dir.clone();
            let wt_c = wt_dir.clone();
            let br_c = branch.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = worktree::remove_worktree(&git, &repo_c, &wt_c);
                let _ = git.run(&repo_c, None, &["branch", "-D", &br_c]);
            })
            .await;
            if let Some(worker) = self
                .workers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(agent_id)
            {
                worker.status = WorkerStatus::Merged;
            }
            return Ok(json!({
                "agent_id": agent_id,
                "status": "merged",
                "detail": "Worker produced no file changes; worktree cleaned up.",
            }));
        }

        let git = GitContext::new(launcher, snap.workspace_root.clone());
        let title = format!("agent {agent_id} ({role_label})");
        let outcome = tokio::task::spawn_blocking(move || {
            worktree::merge_section_branch(&git, &repo_dir, &wt_dir, &branch, &title)
        })
        .await
        .map_err(|err| format!("Merge task failed: {err}"))??;

        match outcome {
            MergeOutcome::Merged { commit_sha } => {
                let run_id_for_note = {
                    let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
                    map.get_mut(agent_id).map(|worker| {
                        worker.status = WorkerStatus::Merged;
                        worker.commit_sha = Some(commit_sha.clone());
                        worker.run_id.clone()
                    })
                };
                if let Some(run_id) = run_id_for_note {
                    let short_sha: String = commit_sha.chars().take(8).collect();
                    self.append_v3_merge_note(
                        &run_id,
                        &format!("Merged **{role_label}** (`{short_sha}`) into the main branch."),
                    );
                }
                self.emit_notice(true, format!("Merged {role_label} ({agent_id})"));
                Ok(json!({
                    "agent_id": agent_id,
                    "status": "merged",
                    "commit_sha": commit_sha,
                }))
            }
            MergeOutcome::Conflict { files, hunks } => Ok(json!({
                "agent_id": agent_id,
                "status": "conflict",
                "conflict_files": files,
                "conflict_hunks": hunks,
                "hint": "Resolve the conflicts manually or message the worker to adjust its changes, then retry merge_agent.",
            })),
        }
    }

    /// Cancel (if running) and discard a worker's worktree branch.
    pub async fn discard_agent(&self, agent_id: &str) -> Result<Value, String> {
        let snap = self.runtime_snapshot().await.ok();
        let cleanup = {
            let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(worker) = map.get_mut(agent_id) else {
                return Err(format!("Unknown agent_id '{agent_id}'."));
            };
            worker.cancel.cancel();
            worker.status = WorkerStatus::Discarded;
            worker.finished_at_ms = Some(now_ms());
            worker.done_notify.notify_waiters();
            (
                worker.repo_dir.clone(),
                worker.worktree_dir.clone(),
                worker.branch.clone(),
            )
        };
        if let (Some(snap), (Some(repo), Some(wt), Some(br))) = (snap, cleanup) {
            if let Some(launcher) = snap.launcher {
                let git = GitContext::new(launcher, snap.workspace_root);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = worktree::remove_worktree(&git, &repo, &wt);
                    let _ = git.run(&repo, None, &["branch", "-D", &br]);
                })
                .await;
            }
        }
        Ok(json!({
            "agent_id": agent_id,
            "status": "discarded",
        }))
    }

    /// Cancel all running delegated workers belonging to one V3 inline run card.
    pub fn cancel_run(&self, run_id: &str) {
        let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        for worker in map.values_mut() {
            if worker.run_id == run_id && worker.status == WorkerStatus::Running {
                worker.cancel.cancel();
                worker.status = WorkerStatus::Cancelled;
                worker.finished_at_ms = Some(now_ms());
                worker.done_notify.notify_waiters();
            }
        }
    }

    /// Cancel all running delegated workers owned by `chat_session_id`.
    pub fn cancel_chat_workers(&self, chat_session_id: &str) {
        let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        for worker in map.values_mut() {
            if worker.chat_session_id == chat_session_id && worker.status == WorkerStatus::Running {
                worker.cancel.cancel();
                worker.status = WorkerStatus::Cancelled;
                worker.finished_at_ms = Some(now_ms());
                worker.done_notify.notify_waiters();
            }
        }
    }

    async fn wait_for_workers(&self, ids: &[String], limit: Duration) -> bool {
        let wait_all = async {
            for id in ids {
                self.wait_for_worker(id).await;
            }
        };
        tokio::time::timeout(limit, wait_all).await.is_ok()
    }

    async fn wait_for_worker(&self, agent_id: &str) {
        loop {
            let notify = {
                let map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
                match map.get(agent_id) {
                    Some(w) if !w.status.is_terminal() => Arc::clone(&w.done_notify),
                    _ => return,
                }
            };
            let notified = notify.notified();
            tokio::pin!(notified);
            // Register in `Notify`'s waiter queue BEFORE re-checking terminal
            // status under lock so a concurrent `notify_waiters()` can never
            // be missed.
            notified.as_mut().enable();
            let done = self
                .workers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(agent_id)
                .is_none_or(|w| w.status.is_terminal());
            if done {
                return;
            }
            notified.await;
        }
    }

    fn snapshot_workers(&self, ids: &[String]) -> Vec<Value> {
        let map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        ids.iter()
            .filter_map(|id| map.get(id).map(AgentWorker::to_json))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_worker_turn(
        self: Arc<Self>,
        agent_id: String,
        chat_session_id: String,
        run_id: String,
        section_id: String,
        target: ResolvedTarget,
        role_label: String,
        mode: DelegateMode,
        prompt: String,
        prior_turns: Vec<ChatTurn>,
        cli_session_id: Option<String>,
        worktree_dir: Option<PathBuf>,
        snap: Arc<AgentsRuntimeSnapshot>,
        cancel: CancellationToken,
    ) {
        let _permit = if target.is_cli() {
            self.cli_sem.acquire().await.ok()
        } else {
            self.api_sem.acquire().await.ok()
        };

        let stream_sink = (!chat_session_id.is_empty()).then(|| {
            (
                self.asks_tx.clone(),
                chat_session_id.clone(),
                section_id.clone(),
            )
        });

        let outcome = match &target {
            ResolvedTarget::Api {
                provider_id,
                base_url,
                model_id,
            } => {
                runner::run_api_worker(
                    &agent_id,
                    &chat_session_id,
                    provider_id,
                    base_url,
                    model_id,
                    &role_label,
                    mode,
                    &prompt,
                    prior_turns,
                    worktree_dir.as_deref(),
                    &snap,
                    Arc::clone(&self.web_mcp),
                    stream_sink,
                    cancel.clone(),
                )
                .await
            }
            ResolvedTarget::Harness { id, model_id, .. } => {
                runner::run_cli_worker(
                    &agent_id,
                    &chat_session_id,
                    *id,
                    model_id,
                    &role_label,
                    mode,
                    &prompt,
                    cli_session_id,
                    worktree_dir.as_deref(),
                    &snap,
                    stream_sink,
                    cancel.clone(),
                )
                .await
            }
        };

        // If this was an Edit worker that completed cleanly, commit worktree edits & compute diff.
        let mut commit_sha = None;
        let mut diff_stat = String::new();
        let mut diff_preview = String::new();
        if outcome.error.is_none() && !cancel.is_cancelled() && mode == DelegateMode::Edit {
            if let (Some(wt), Some(launcher)) = (worktree_dir.clone(), snap.launcher.clone()) {
                let git = GitContext::new(launcher, snap.workspace_root.clone());
                let title = format!("{agent_id} {role_label}");
                let git_res = tokio::task::spawn_blocking(move || {
                    let sha = worktree::commit_section_changes(&git, &wt, &title)?;
                    let stat = if sha.is_some() {
                        git.run(&wt, None, &["diff", "--stat", "HEAD~1..HEAD"])
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let diff = if sha.is_some() {
                        git.run(&wt, None, &["diff", "HEAD~1..HEAD"])
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    Ok::<_, String>((sha, stat, diff))
                })
                .await;
                if let Ok(Ok((sha, stat, diff))) = git_res {
                    commit_sha = sha;
                    diff_stat = stat.trim().to_owned();
                    diff_preview = truncate_chars(&diff, MAX_DIFF_PREVIEW_CHARS);
                }
            }
        }

        let outcome_error = resolve_worker_error(
            cancel.is_cancelled(),
            outcome.error,
            &outcome.output,
            commit_sha.is_some(),
        );

        let (final_status, display_output, final_error) = {
            let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            let mut status_out = WorkerStatus::Completed;
            let mut body_out = truncate_chars(&outcome.output, MAX_OUTPUT_CHARS);
            let err_out = outcome_error.clone().unwrap_or_default();
            if mode == DelegateMode::Edit && !diff_preview.is_empty() {
                if !body_out.is_empty() {
                    body_out.push_str("\n\n");
                }
                body_out.push_str("```diff\n");
                body_out.push_str(&diff_preview);
                body_out.push_str("\n```");
            }
            if let Some(worker) = map.get_mut(&agent_id) {
                // Preserve Discarded status if discarded mid-flight.
                if worker.status != WorkerStatus::Discarded {
                    worker.status = if cancel.is_cancelled() {
                        WorkerStatus::Cancelled
                    } else if outcome_error.is_some() {
                        WorkerStatus::Failed
                    } else {
                        WorkerStatus::Completed
                    };
                }
                status_out = worker.status;
                worker.output = truncate_chars(&outcome.output, MAX_OUTPUT_CHARS);
                worker.error = outcome_error;
                worker.turns = outcome.turns;
                if outcome.cli_session_id.is_some() {
                    worker.cli_session_id = outcome.cli_session_id;
                }
                if commit_sha.is_some() {
                    worker.commit_sha = commit_sha;
                }
                if !diff_stat.is_empty() {
                    worker.diff_stat = diff_stat;
                }
                if !diff_preview.is_empty() {
                    worker.diff_preview = diff_preview;
                }
                worker.finished_at_ms = Some(now_ms());
                worker.done_notify.notify_waiters();
            }
            (status_out, body_out, err_out)
        };

        if !chat_session_id.is_empty() {
            let section_status = match final_status {
                WorkerStatus::Running => SectionStatus::Running,
                WorkerStatus::Completed | WorkerStatus::Merged => SectionStatus::Completed,
                WorkerStatus::Failed => SectionStatus::Failed,
                WorkerStatus::Cancelled | WorkerStatus::Discarded => SectionStatus::Cancelled,
            };
            self.sync_v3_section(
                &run_id,
                SectionSummary {
                    id: section_id,
                    run_id: run_id.clone(),
                    session_id: chat_session_id,
                    title: role_label,
                    status: section_status,
                    output: display_output,
                    error: final_error,
                    provider_id: target.provider_id().to_owned(),
                    model_id: target.model_id().to_owned(),
                },
            );
        }
    }
}

/// Turn a silent empty completion (no error, no text output, no git commit)
/// into an explicit failure so Orchestrator V3 never shows a green card with a
/// blank body or returns `status: "completed"` without an `output` field.
fn resolve_worker_error(
    cancelled: bool,
    error: Option<String>,
    output: &str,
    has_commit: bool,
) -> Option<String> {
    if !cancelled && error.is_none() && output.trim().is_empty() && !has_commit {
        Some("Worker completed without returning any output.".to_owned())
    } else {
        error
    }
}

fn running_ids_from(results: &[Value]) -> Vec<String> {
    results
        .iter()
        .filter(|w| w.get("status").and_then(Value::as_str) == Some("running"))
        .filter_map(|w| w.get("agent_id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…\n[truncated]", &text[..cut]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
impl AgentsService {
    /// Insert a synthetic running worker for unit/bridge concurrency tests.
    pub(crate) fn insert_test_worker(&self, id: &str, role: &str) {
        let worker = AgentWorker {
            id: id.to_owned(),
            chat_session_id: "ses_test".to_owned(),
            run_id: "v3run_test".to_owned(),
            section_id: format!("v3run_test:{id}"),
            role_label: role.to_owned(),
            target: ResolvedTarget::Harness {
                id: HarnessId::Codex,
                provider_id: "cli-codex".to_owned(),
                model_id: "gpt-6.3-astra-high".to_owned(),
            },
            mode: DelegateMode::Research,
            status: WorkerStatus::Running,
            repo_dir: None,
            worktree_dir: None,
            branch: None,
            turns: Vec::new(),
            cli_session_id: None,
            output: String::new(),
            diff_stat: String::new(),
            diff_preview: String::new(),
            commit_sha: None,
            error: None,
            started_at_ms: now_ms(),
            finished_at_ms: None,
            cancel: CancellationToken::new(),
            done_notify: Arc::new(Notify::new()),
        };
        self.workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), worker);
    }

    /// Complete a synthetic test worker and wake waiters.
    pub(crate) fn finish_test_worker(&self, id: &str, output: &str, error: Option<&str>) {
        let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(worker) = map.get_mut(id) {
            let resolved_error =
                resolve_worker_error(false, error.map(str::to_owned), output, false);
            worker.status = if resolved_error.is_some() {
                WorkerStatus::Failed
            } else {
                WorkerStatus::Completed
            };
            worker.output = output.to_owned();
            worker.error = resolved_error;
            worker.finished_at_ms = Some(now_ms());
            worker.done_notify.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::RecordingTransport;

    fn test_service() -> Arc<AgentsService> {
        let transport: Arc<dyn crate::transport::Transport> = Arc::new(RecordingTransport::new());
        let web_mcp = Arc::new(WebMcpService::new(transport));
        Arc::new(AgentsService::new(web_mcp))
    }

    #[tokio::test]
    async fn wait_for_worker_never_misses_concurrent_completion_wakeup() {
        let svc = test_service();
        for round in 0..200 {
            let id = format!("ag_race_{round}");
            svc.insert_test_worker(&id, "Codex");
            let svc_done = Arc::clone(&svc);
            let id_done = id.clone();
            let finisher = tokio::spawn(async move {
                tokio::task::yield_now().await;
                svc_done.finish_test_worker(&id_done, "done", None);
            });
            let res = tokio::time::timeout(
                Duration::from_secs(2),
                svc.check_agents(vec![id.clone()], true, Some(5)),
            )
            .await
            .expect("wait must never deadlock on Notify race")
            .expect("check_agents ok");
            finisher.await.expect("finisher");
            assert_eq!(res["timed_out"], false);
            assert_eq!(res["agents"][0]["status"], "completed");
            assert_eq!(res["agents"][0]["output"], "done");
        }
    }

    #[tokio::test]
    async fn check_agents_returns_cleanly_on_wait_timeout_while_worker_runs() {
        let svc = test_service();
        svc.insert_test_worker("ag_1", "Codex");

        let res = tokio::time::timeout(
            Duration::from_secs(3),
            svc.check_agents(vec!["ag_1".to_owned()], true, Some(1)),
        )
        .await
        .expect("bounded timeout must return well before client timeout")
        .expect("ok");
        assert_eq!(res["waited"], true);
        assert_eq!(res["timed_out"], true);
        assert_eq!(res["still_running"], json!(["ag_1"]));
        assert!(res["hint"]
            .as_str()
            .is_some_and(|h| h.contains("check_agents")));
        assert_eq!(res["agents"][0]["status"], "running");

        // Follow-up non-blocking check returns immediately.
        let poll = svc
            .check_agents(vec!["ag_1".to_owned()], false, None)
            .await
            .expect("poll ok");
        assert_eq!(poll["waited"], false);
        assert_eq!(poll["timed_out"], false);
        assert_eq!(poll["agents"][0]["status"], "running");

        // Empty output without error is treated as failed with an explicit error message.
        svc.finish_test_worker("ag_1", "", None);
        let done = svc
            .check_agents(vec!["ag_1".to_owned()], false, None)
            .await
            .expect("done ok");
        assert_eq!(done["agents"][0]["status"], "failed");
        assert!(done["agents"][0]["error"]
            .as_str()
            .is_some_and(|e| e.contains("without returning any output")));

        // An edit worker that made a commit with empty prose is still allowed to succeed.
        assert!(resolve_worker_error(false, None, "", true).is_none());
        // A cancelled worker keeps its cancellation status rather than an empty-output error.
        assert!(resolve_worker_error(true, None, "", false).is_none());
    }
}
