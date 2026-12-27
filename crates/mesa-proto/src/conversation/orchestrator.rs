//! Orchestrator runs, sections and settings.

use serde::{Deserialize, Serialize};

/// Lifecycle of one sectioned turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionedRunStatus {
    #[default]
    Running,
    Merging,
    Completed,
    Failed,
    Cancelled,
    AwaitingApproval,
}

impl SectionedRunStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Merging => "merging",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::AwaitingApproval => "awaiting_approval",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "merging" => Self::Merging,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "awaiting_approval" => Self::AwaitingApproval,
            _ => Self::Running,
        }
    }
}

/// Lifecycle of one parallel section inside a sectioned turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl SectionStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// One parallel section of a sectioned turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionSummary {
    pub id: String,
    pub run_id: String,
    pub session_id: String,
    pub title: String,
    pub status: SectionStatus,
    pub output: String,
    pub error: String,
    pub provider_id: String,
    pub model_id: String,
}

/// One sectioned turn with its sections and merged output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionedRunSummary {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
    pub status: SectionedRunStatus,
    pub sections: Vec<SectionSummary>,
    pub merged_output: String,
    pub created_at_ms: u64,
}

/// Which pipeline an Orchestrator Mode run follows.
///
/// The user-facing label is "Orchestrator Mode" for every variant; the
/// internal `Sectioned*` type names are kept to limit churn. `Sectioned`
/// (parallel blind worktrees) is the default so payloads and rows written
/// before pipelines existed keep their previous behaviour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorPipeline {
    /// Executor implements the task, then a reviewer audits the result.
    ExecutorReview,
    /// Planner writes the plan, executor implements the approved plan.
    PlannerExecutor,
    /// Planner, executor and reviewer in sequence.
    PlannerExecutorReviewer,
    /// Planner splits blind parallel sections in isolated worktrees.
    #[default]
    Sectioned,
}

impl OrchestratorPipeline {
    /// Every pipeline in picker order.
    pub const ALL: [Self; 4] = [
        Self::ExecutorReview,
        Self::PlannerExecutor,
        Self::PlannerExecutorReviewer,
        Self::Sectioned,
    ];

    /// Stable lowercase value persisted in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExecutorReview => "executor_review",
            Self::PlannerExecutor => "planner_executor",
            Self::PlannerExecutorReviewer => "planner_executor_reviewer",
            Self::Sectioned => "sectioned",
        }
    }

    /// Parse the persisted label, defaulting to `Sectioned` for unknown input.
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "executor_review" => Self::ExecutorReview,
            "planner_executor" => Self::PlannerExecutor,
            "planner_executor_reviewer" => Self::PlannerExecutorReviewer,
            _ => Self::Sectioned,
        }
    }

    /// Picker label shown inside Orchestrator Mode.
    pub fn label(self) -> &'static str {
        match self {
            Self::ExecutorReview => "Executor + Review",
            Self::PlannerExecutor => "Planner + Executor",
            Self::PlannerExecutorReviewer => "Planner + Executor + Reviewer",
            Self::Sectioned => "Sectioned",
        }
    }
}

/// Default review/fix cycles when Auto-fix is on.
pub const DEFAULT_MAX_FIX_CYCLES: u32 = 2;

/// Default parallel sections in flight at once in Orchestrator Mode.
pub const DEFAULT_PARALLEL_CONCURRENCY: u32 = 3;

/// Default Orchestrator V3 delegation approval mode (`"per_model"` | `"always"` | `"auto"`).
pub const DEFAULT_APPROVAL_MODE: &str = "per_model";

/// Normalize an Orchestrator V3 delegation approval mode string.
pub fn normalize_approval_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "always" => "always".to_owned(),
        "auto" => "auto".to_owned(),
        _ => DEFAULT_APPROVAL_MODE.to_owned(),
    }
}

fn default_approval_mode() -> String {
    DEFAULT_APPROVAL_MODE.to_owned()
}

fn default_max_fix_cycles() -> u32 {
    DEFAULT_MAX_FIX_CYCLES
}

/// Trim a role slug, mapping blank input to `None` (the Default picker row).
fn clean_role(slug: Option<String>) -> Option<String> {
    slug.map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The canonical slug wins; a `None` slot promotes a non-empty legacy value.
fn reconcile_role(slug: Option<String>, legacy: &str) -> Option<String> {
    clean_role(slug).or_else(|| clean_role(Some(legacy.to_owned())))
}

/// Persisted Orchestrator Mode controls shared by the composer pill and the
/// Orchestrator Mode sheet. Model slots hold non-secret model ids only.
///
/// The `planner`/`executor`/`reviewer`/`fixer`/`quota_fallback` slugs and
/// `parallel_concurrency` are canonical: `None` means "use the active chat
/// model". The legacy `*_model` strings and `concurrency` are retained for
/// backward compatibility (including wire round-trips) so the `mesa-core`
/// SQLite loader can hand pre-V13 column values to
/// [`SectionedSettings::normalized`], which migrates them into the canonical
/// fields and re-derives the mirrors for column write-back. No other code may
/// read or mutate the legacy fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionedSettings {
    /// Master toggle synced with the composer pill highlight.
    pub enabled: bool,
    /// Legacy mirror of `parallel_concurrency`; only `normalized()` reads it.
    #[serde(default)]
    pub concurrency: u32,
    /// `true` runs hands-off; `false` pauses at Plan Approval.
    pub auto_run: bool,
    /// Reveals the role-routing model pickers when enabled.
    pub role_routing: bool,
    /// Legacy mirror of `planner`; only `normalized()` reads it.
    #[serde(default)]
    pub planner_model: String,
    /// Legacy mirror of `executor`; only `normalized()` reads it.
    #[serde(default)]
    pub executor_model: String,
    /// Legacy mirror of `reviewer`; only `normalized()` reads it.
    #[serde(default)]
    pub reviewer_model: String,
    /// Legacy mirror of `quota_fallback`; only `normalized()` reads it.
    #[serde(default)]
    pub fallback_model: String,
    /// Pipeline selected inside Orchestrator Mode.
    #[serde(default)]
    pub pipeline: OrchestratorPipeline,
    /// When on, blocking review findings loop back to an executor/fixer.
    #[serde(default)]
    pub auto_fix: bool,
    /// Max review/fix cycles, clamped to `1..=5`.
    #[serde(default = "default_max_fix_cycles")]
    pub max_fix_cycles: u32,
    /// Global safety switch: every agent in the pipeline runs read-only.
    #[serde(default)]
    pub read_only: bool,
    /// Parallel sections in flight at once, clamped to `1..=6`. A missing
    /// value deserializes to `0`; `normalized` then falls back to the
    /// SQLite-loaded legacy `concurrency` mirror instead of the default.
    #[serde(default)]
    pub parallel_concurrency: u32,
    /// Role model slugs; `None` = the active chat model (Default picker row).
    #[serde(default)]
    pub planner: Option<String>,
    #[serde(default)]
    pub executor: Option<String>,
    #[serde(default)]
    pub reviewer: Option<String>,
    /// Fixer used by Auto-fix and conflict resolution; `None` = active model.
    #[serde(default)]
    pub fixer: Option<String>,
    /// Quota-exhaustion failover model; `None` = the active chat model.
    #[serde(default)]
    pub quota_fallback: Option<String>,
    /// Research mode toggle (off by default for token efficiency): when on,
    /// exposes enabled `mesa-reddit`, `mesa-x`, and `mesa-youtube` MCP tools.
    #[serde(default)]
    pub research_mode: bool,
    /// Orchestrator V3 delegation approval policy:
    /// `"per_model"` (ask once per model per chat), `"always"`, or `"auto"`.
    #[serde(default = "default_approval_mode")]
    pub approval_mode: String,
}

impl Default for SectionedSettings {
    fn default() -> Self {
        Self {
            // Fresh installs start in Single Agent: defaulting to enabled
            // turned a plain API chat Send into a rejected orchestrator run.
            enabled: false,
            concurrency: DEFAULT_PARALLEL_CONCURRENCY,
            auto_run: true,
            role_routing: false,
            planner_model: String::new(),
            executor_model: String::new(),
            reviewer_model: String::new(),
            fallback_model: String::new(),
            pipeline: OrchestratorPipeline::Sectioned,
            auto_fix: false,
            max_fix_cycles: DEFAULT_MAX_FIX_CYCLES,
            read_only: false,
            parallel_concurrency: DEFAULT_PARALLEL_CONCURRENCY,
            planner: None,
            executor: None,
            reviewer: None,
            fixer: None,
            quota_fallback: None,
            research_mode: false,
            approval_mode: DEFAULT_APPROVAL_MODE.to_owned(),
        }
    }
}

impl SectionedSettings {
    /// Clamp numeric controls and reconcile canonical and mirror fields.
    ///
    /// `parallel_concurrency` wins over legacy `concurrency`. Each role slug
    /// wins over its legacy string, except that a `None` slug promotes a
    /// non-blank legacy value (pre-V13 rows and payloads). Blank slugs trim
    /// to `None` and their mirrors to `""` (the active chat model).
    pub fn normalized(mut self) -> Self {
        let mut parallel = self.parallel_concurrency;
        if parallel == 0 {
            parallel = if self.concurrency == 0 {
                DEFAULT_PARALLEL_CONCURRENCY
            } else {
                self.concurrency
            };
        }
        self.parallel_concurrency = parallel.clamp(1, 6);
        self.concurrency = self.parallel_concurrency;
        self.max_fix_cycles = self.max_fix_cycles.clamp(1, 5);
        self.planner = reconcile_role(self.planner, &self.planner_model);
        self.planner_model = self.planner.clone().unwrap_or_default();
        self.executor = reconcile_role(self.executor, &self.executor_model);
        self.executor_model = self.executor.clone().unwrap_or_default();
        self.reviewer = reconcile_role(self.reviewer, &self.reviewer_model);
        self.reviewer_model = self.reviewer.clone().unwrap_or_default();
        self.fixer = clean_role(self.fixer);
        self.quota_fallback = reconcile_role(self.quota_fallback, &self.fallback_model);
        self.fallback_model = self.quota_fallback.clone().unwrap_or_default();
        self.approval_mode = normalize_approval_mode(&self.approval_mode);
        self
    }
}

/// Format micro-USD as `$0.0000` (four decimals, truncating sub-$0.0001,
/// always `$`-prefixed). Single source shared by `mesa-core` pricing and
/// the `mesa-ui` usage views, which both already depend on `mesa-proto`.
pub fn format_usd(micro_usd: u64) -> String {
    let whole = micro_usd / 1_000_000;
    let frac = (micro_usd % 1_000_000) / 100;
    format!("${whole}.{frac:04}")
}
