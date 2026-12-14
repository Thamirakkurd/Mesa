//! Pure Orchestrator pipeline state machine: stages, roles and model routing.
//!
//! Everything here is deterministic and I/O-free so the actor in
//! `session::orchestrator` can drive runs off these helpers and the stage
//! sequences can be unit-tested exhaustively. Execution itself (spawning
//! harnesses, git merges) stays in the actor and [`super::worktree`].

use mesa_proto::{HarnessId, OrchestratorPipeline, SectionedSettings};

use crate::harness::{effective_perm_mode, PermMode};

/// One stage of an Orchestrator run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Inspect the repo and write a plan (or split blind sections).
    Plan,
    /// Pause for the user to approve the plan (`auto_run` off only).
    Approve,
    /// Implement the task (or the approved plan).
    Execute,
    /// Audit the diff in a fresh context and return a JSON verdict.
    Review,
    /// Apply fixes for blocking review issues, then review again.
    Fix,
    /// Token-free `git merge` of finished section branches.
    Merge,
    /// Terminal stage: run finished (passed, failed or out of fix cycles).
    Done,
}

impl Stage {
    /// Row title shown for this stage in the Orchestrator sheet.
    pub fn label(self) -> &'static str {
        match self {
            Self::Plan => "Plan",
            Self::Approve => "Approve",
            Self::Execute => "Execute",
            Self::Review => "Review",
            Self::Fix => "Fix",
            Self::Merge => "Merge",
            Self::Done => "Done",
        }
    }

    /// Whether this stage belongs to the pipeline's role routing.
    pub fn role(self) -> Option<Role> {
        match self {
            Self::Plan => Some(Role::Planner),
            Self::Execute => Some(Role::Executor),
            Self::Review => Some(Role::Reviewer),
            Self::Fix => Some(Role::Fixer),
            Self::Approve | Self::Merge | Self::Done => None,
        }
    }
}

/// A routed participant in a pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Planner,
    Executor,
    Reviewer,
    Fixer,
}

impl Role {
    /// Stable lowercase name for logs and notices.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Executor => "executor",
            Self::Reviewer => "reviewer",
            Self::Fixer => "fixer",
        }
    }
}

/// Ordered stages of `pipeline` before any review/fix loop iterates.
///
/// The `Fix` stage is dynamic: [`super::autofix::next_after_review`] decides
/// after each `Review` whether to loop `Fix -> Review` or finish, so it is
/// deliberately not part of the static sequence. `Approve` appears only
/// when `auto_run` is off and the pipeline produced a plan to approve.
pub fn steps(pipeline: OrchestratorPipeline, auto_run: bool) -> Vec<Stage> {
    steps_for(pipeline, auto_run, false)
}

/// [`steps`] variant honouring the global Read-only safety switch: in
/// read-only mode there are no worktrees to merge, so `Merge` is dropped
/// (the remaining stages still run, strictly read-only).
pub fn steps_for(pipeline: OrchestratorPipeline, auto_run: bool, read_only: bool) -> Vec<Stage> {
    let mut stages = match pipeline {
        OrchestratorPipeline::ExecutorReview => vec![Stage::Execute, Stage::Review],
        OrchestratorPipeline::PlannerExecutor => vec![Stage::Plan, Stage::Execute],
        OrchestratorPipeline::PlannerExecutorReviewer => {
            vec![Stage::Plan, Stage::Execute, Stage::Review]
        }
        OrchestratorPipeline::Sectioned => vec![Stage::Plan, Stage::Execute, Stage::Merge],
    };
    if !auto_run && stages.contains(&Stage::Plan) {
        let at = stages
            .iter()
            .position(|stage| *stage == Stage::Plan)
            .unwrap()
            + 1;
        stages.insert(at, Stage::Approve);
    }
    if read_only {
        stages.retain(|stage| *stage != Stage::Merge);
    }
    stages
}

/// Whether `pipeline` pauses at Plan Approval for this `auto_run` setting.
pub fn pauses_for_approval(pipeline: OrchestratorPipeline, auto_run: bool) -> bool {
    steps(pipeline, auto_run).contains(&Stage::Approve)
}

/// Parallel sections in flight at once, clamped to `1..=6` (default `3`).
pub fn parallel_limit(settings: &SectionedSettings) -> u32 {
    match settings.parallel_concurrency {
        0 => 3,
        value => value.clamp(1, 6),
    }
}

/// A concrete provider + model pair a stage executes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRef {
    pub provider_id: String,
    pub model: String,
}

impl ModelRef {
    /// Active-chat model with no explicit provider routing.
    pub fn new(provider_id: &str, model: &str) -> Self {
        Self {
            provider_id: provider_id.to_owned(),
            model: model.trim().to_owned(),
        }
    }

    /// Parse a role slug: `<provider_id>::<model>` routes explicitly, a
    /// bare slug keeps `active_provider` (the historical picker format).
    pub fn parse_slug(slug: &str, active_provider: &str) -> Self {
        let slug = slug.trim();
        if let Some((provider, model)) = slug.split_once("::") {
            let model = model.trim();
            if !provider.trim().is_empty() && !model.is_empty() {
                return Self::new(provider.trim(), model);
            }
        }
        Self::new(active_provider, slug)
    }

    /// Claude Code role slugs may carry an effort suffix (`opus@high`):
    /// returns the bare model plus the `--effort` level when present.
    pub fn split_effort(&self) -> (String, Option<String>) {
        if self.harness() == Some(HarnessId::Claude) {
            if let Some((model, level)) = self.model.rsplit_once('@') {
                if mesa_proto::THINKING_LEVELS.contains(&level) && !model.is_empty() {
                    return (model.to_owned(), Some(level.to_owned()));
                }
            }
        }
        (self.model.clone(), None)
    }

    /// Whether this ref names a hosted CLI harness.
    pub fn harness(&self) -> Option<HarnessId> {
        HarnessId::parse(&self.provider_id)
    }

    /// How this ref executes: a ready CLI harness, or Mesa's own API tool
    /// loop on the named provider (including keyless `local-gguf`).
    pub fn dispatch(&self) -> Dispatch {
        match self.harness() {
            Some(id) => Dispatch::Harness(id),
            None => Dispatch::Api,
        }
    }
}

/// Execution route for one resolved role ref.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// Spawn the hosted CLI harness process.
    Harness(HarnessId),
    /// Run Mesa's API tool loop against the provider in the ref.
    Api,
}

/// Slug configured for `role`, when role routing picked something explicit.
fn role_slug(settings: &SectionedSettings, role: Role) -> Option<&str> {
    let slug = match role {
        Role::Planner => settings.planner.as_deref(),
        Role::Executor => settings.executor.as_deref(),
        Role::Reviewer => settings.reviewer.as_deref(),
        Role::Fixer => settings.fixer.as_deref(),
    };
    slug.map(str::trim).filter(|value| !value.is_empty())
}

/// Resolve the model one role runs on.
///
/// With role routing off, every role uses the active chat model. With it
/// on, an explicit slug wins (`provider::model` or a bare model on the
/// active provider); a role without a slug falls back to the active model.
pub fn resolve_role(settings: &SectionedSettings, role: Role, active: &ModelRef) -> ModelRef {
    if !settings.role_routing {
        return active.clone();
    }
    match role_slug(settings, role) {
        Some(slug) => ModelRef::parse_slug(slug, &active.provider_id),
        None => active.clone(),
    }
}

/// Whether an error/output text reports quota exhaustion or HTTP 429.
pub fn is_quota_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "429",
        "quota",
        "rate limit",
        "rate-limit",
        "rate limited",
        "ratelimit",
        "resource_exhausted",
        "resource exhausted",
        "too many requests",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// One-shot quota failover target after `current` hit a quota error.
///
/// The Quota Fallback picker is honored whenever a fallback model is
/// configured, whether or not full role routing is on. `None` when the
/// fallback was already spent (`already_retried`), when no fallback model
/// is configured, or when the fallback resolves to the model that failed.
pub fn resolve_quota_fallback(
    settings: &SectionedSettings,
    current: &ModelRef,
    already_retried: bool,
) -> Option<ModelRef> {
    if already_retried {
        return None;
    }
    let slug = settings
        .quota_fallback
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let fallback = ModelRef::parse_slug(slug, &current.provider_id);
    if fallback == *current {
        return None;
    }
    Some(fallback)
}

/// Permission mode passed to one Orchestrator harness stage.
///
/// Global `read_only` always forces `"plan"`. For inspect-only stages (`Plan` /
/// `Review`), Claude (interactive stdio) and DeepSeek (`read-only` policy) run
/// in `"plan"`, while headless `agy` has no approval stdin and aborts with
/// empty output if forced into `--mode=plan`, so an `agy` user who opted into
/// `"auto"` keeps `"auto"` alongside a read-only prompt guard. Writable
/// stages (`Execute` / `Fix`) always run in `"auto"`.
pub fn stage_harness_permission_mode(
    harness_id: HarnessId,
    saved_mode: &str,
    inspect_only: bool,
    read_only: bool,
) -> String {
    if read_only {
        return "plan".to_owned();
    }
    if inspect_only {
        if harness_id == HarnessId::Agy
            && effective_perm_mode(saved_mode, false) == Some(PermMode::Auto)
        {
            return "auto".to_owned();
        }
        return "plan".to_owned();
    }
    // Writable stages run unattended inside their own worktree, so they
    // always auto-approve instead of stalling on a per-command prompt.
    "auto".to_owned()
}

/// Prompt for the Planner stage: inspect the repo, propose steps only.
pub fn planner_prompt(task: &str) -> String {
    format!(
        "You are the Planner in an Orchestrator pipeline. Inspect the \
         repository and reply with a clear step-by-step execution plan for \
         the task below. Do not edit anything yet; the Executor implements \
         the approved plan.\n\nTask:\n{task}"
    )
}

/// Prompt for the Executor stage, carrying the approved plan when present.
pub fn executor_prompt(task: &str, plan: Option<&str>) -> String {
    match plan.map(str::trim).filter(|value| !value.is_empty()) {
        Some(plan) => format!(
            "Implement the approved plan below cleanly, then verify your \
             changes (build/tests) and summarise what you did.\n\n\
             Approved plan:\n{plan}\n\nTask:\n{task}"
        ),
        None => format!(
            "Implement the task below, then verify your changes \
             (build/tests) and summarise what you did.\n\nTask:\n{task}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{HarnessId, OrchestratorPipeline, SectionedSettings};

    use super::{
        is_quota_error, parallel_limit, pauses_for_approval, resolve_quota_fallback, resolve_role,
        stage_harness_permission_mode, steps, steps_for, Dispatch, ModelRef, Role, Stage,
    };

    #[test]
    fn claude_role_slugs_split_their_effort_suffix() {
        let opus = ModelRef::parse_slug("cli-claude::opus@high", "anthropic");
        assert_eq!(opus.provider_id, "cli-claude");
        assert_eq!(
            opus.split_effort(),
            ("opus".to_owned(), Some("high".to_owned()))
        );
        let plain = ModelRef::parse_slug("cli-claude::opus", "anthropic");
        assert_eq!(plain.split_effort(), ("opus".to_owned(), None));
        // Unknown levels and non-Claude providers pass through untouched.
        let odd = ModelRef::parse_slug("cli-claude::opus@turbo", "anthropic");
        assert_eq!(odd.split_effort(), ("opus@turbo".to_owned(), None));
        let api = ModelRef::parse_slug("openai::vendor/model@high", "anthropic");
        assert_eq!(api.split_effort(), ("vendor/model@high".to_owned(), None));
    }

    fn routed(slug: Option<&str>) -> SectionedSettings {
        SectionedSettings {
            role_routing: true,
            planner: slug.map(str::to_owned),
            ..SectionedSettings::default()
        }
    }

    #[test]
    fn executor_review_sequence_has_no_plan_or_approval() {
        for auto_run in [true, false] {
            assert_eq!(
                steps(OrchestratorPipeline::ExecutorReview, auto_run),
                [Stage::Execute, Stage::Review],
                "auto_run={auto_run}"
            );
        }
    }

    #[test]
    fn planner_executor_sequence_pauses_only_without_auto_run() {
        assert_eq!(
            steps(OrchestratorPipeline::PlannerExecutor, true),
            [Stage::Plan, Stage::Execute]
        );
        assert_eq!(
            steps(OrchestratorPipeline::PlannerExecutor, false),
            [Stage::Plan, Stage::Approve, Stage::Execute]
        );
    }

    #[test]
    fn planner_executor_reviewer_sequence() {
        assert_eq!(
            steps(OrchestratorPipeline::PlannerExecutorReviewer, false),
            [Stage::Plan, Stage::Approve, Stage::Execute, Stage::Review]
        );
        assert_eq!(
            steps(OrchestratorPipeline::PlannerExecutorReviewer, true),
            [Stage::Plan, Stage::Execute, Stage::Review]
        );
    }

    #[test]
    fn sectioned_sequence_ends_in_merge() {
        assert_eq!(
            steps(OrchestratorPipeline::Sectioned, true),
            [Stage::Plan, Stage::Execute, Stage::Merge]
        );
        assert_eq!(
            steps(OrchestratorPipeline::Sectioned, false),
            [Stage::Plan, Stage::Approve, Stage::Execute, Stage::Merge]
        );
    }

    #[test]
    fn read_only_skips_merge_but_keeps_other_stages() {
        let stages = steps_for(OrchestratorPipeline::Sectioned, true, true);
        assert_eq!(stages, [Stage::Plan, Stage::Execute]);
        assert!(!stages.contains(&Stage::Merge));
        assert!(steps_for(OrchestratorPipeline::Sectioned, true, false).contains(&Stage::Merge));
        assert!(pauses_for_approval(
            OrchestratorPipeline::PlannerExecutor,
            false
        ));
        assert!(!pauses_for_approval(
            OrchestratorPipeline::PlannerExecutor,
            true
        ));
        assert!(!pauses_for_approval(
            OrchestratorPipeline::ExecutorReview,
            false
        ));
    }

    #[test]
    fn stage_roles_map_to_routed_participants() {
        assert_eq!(Stage::Plan.role(), Some(Role::Planner));
        assert_eq!(Stage::Execute.role(), Some(Role::Executor));
        assert_eq!(Stage::Review.role(), Some(Role::Reviewer));
        assert_eq!(Stage::Fix.role(), Some(Role::Fixer));
        assert_eq!(Stage::Merge.role(), None);
        assert_eq!(Stage::Approve.role(), None);
    }

    #[test]
    fn resolve_role_honours_routing_and_slug_forms() {
        let active = ModelRef::new("cli-agy", "gemini-4-carbon");
        let off = SectionedSettings {
            role_routing: false,
            planner: Some("cli-claude::sonnet".to_owned()),
            ..SectionedSettings::default()
        };
        assert_eq!(resolve_role(&off, Role::Planner, &active), active);
        let explicit = resolve_role(&routed(Some("cli-claude::sonnet")), Role::Planner, &active);
        assert_eq!(explicit, ModelRef::new("cli-claude", "sonnet"));
        let bare = resolve_role(&routed(Some("gemini-4-neon")), Role::Planner, &active);
        assert_eq!(bare, ModelRef::new("cli-agy", "gemini-4-neon"));
        let unset = resolve_role(&routed(None), Role::Reviewer, &active);
        assert_eq!(unset, active);
        let blank = resolve_role(&routed(Some("  ")), Role::Planner, &active);
        assert_eq!(blank, active);
    }

    #[test]
    fn bare_slug_keeps_provider_and_harness_parse_works() {
        let parsed = ModelRef::parse_slug("sonnet", "cli-claude");
        assert_eq!(parsed.provider_id, "cli-claude");
        assert_eq!(parsed.harness(), Some(mesa_proto::HarnessId::Claude));
        let bare = ModelRef::parse_slug("gemini-4-neon", "cli-agy");
        assert_eq!(bare.harness(), Some(mesa_proto::HarnessId::Agy));
    }

    #[test]
    fn api_role_ref_dispatches_to_api_tool_loop_not_a_block() {
        // An API-provider role slug is a valid Orchestrator route: it
        // dispatches to Mesa's API tool loop instead of failing the run.
        let mut settings = routed(None);
        settings.executor = Some("anthropic::claude-sonnet-4-5".to_owned());
        let active = ModelRef::new("cli-agy", "gemini-4-carbon");
        let resolved = resolve_role(&settings, Role::Executor, &active);
        assert_eq!(resolved.harness(), None);
        assert_eq!(resolved.dispatch(), Dispatch::Api);
        // Keyless local GGUF routes the same way.
        let local = ModelRef::new(mesa_proto::LOCAL_GGUF_PROVIDER_ID, "model.gguf");
        assert_eq!(local.dispatch(), Dispatch::Api);
        // A harness slug still dispatches to the CLI process.
        let cli = resolve_role(&routed(Some("cli-claude::sonnet")), Role::Planner, &active);
        assert_eq!(
            cli.dispatch(),
            Dispatch::Harness(mesa_proto::HarnessId::Claude)
        );
    }

    #[test]
    fn quota_fallback_is_one_shot_and_routing_gated() {
        let current = ModelRef::new("cli-agy", "gemini-4-carbon");
        let mut settings = routed(None);
        settings.quota_fallback = Some("cli-claude::sonnet".to_owned());
        let fallback =
            resolve_quota_fallback(&settings, &current, false).expect("fallback resolves");
        assert_eq!(fallback, ModelRef::new("cli-claude", "sonnet"));
        assert_eq!(resolve_quota_fallback(&settings, &current, true), None);
        // The fallback picker works even with role routing off.
        settings.role_routing = false;
        assert_eq!(
            resolve_quota_fallback(&settings, &current, false),
            Some(ModelRef::new("cli-claude", "sonnet"))
        );
        settings.role_routing = true;
        settings.quota_fallback = Some("gemini-4-carbon".to_owned());
        assert_eq!(resolve_quota_fallback(&settings, &current, false), None);
        settings.quota_fallback = None;
        assert_eq!(resolve_quota_fallback(&settings, &current, false), None);
    }

    #[test]
    fn quota_error_detection_covers_http_and_provider_spellings() {
        for text in [
            "HTTP 429 Too Many Requests",
            "quota exceeded for gemini-4-carbon",
            "rate limited, retry later",
            "RESOURCE_EXHAUSTED: tokens",
            "insufficient_quota",
        ] {
            assert!(is_quota_error(text), "{text:?}");
        }
        for text in ["", "model not found", "build failed: 3 tests"] {
            assert!(!is_quota_error(text), "{text:?}");
        }
    }

    #[test]
    fn parallel_limit_clamps_and_defaults() {
        let settings = SectionedSettings {
            parallel_concurrency: 0,
            ..SectionedSettings::default()
        };
        assert_eq!(parallel_limit(&settings), 3);
        let settings = SectionedSettings {
            parallel_concurrency: 9,
            ..SectionedSettings::default()
        };
        assert_eq!(parallel_limit(&settings), 6);
        let settings = SectionedSettings {
            parallel_concurrency: 2,
            ..SectionedSettings::default()
        };
        assert_eq!(parallel_limit(&settings), 2);
    }

    #[test]
    fn stage_permission_mode_unblocks_headless_agy_plan_without_weakening_read_only() {
        // Global read-only always forces plan on every harness.
        for id in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            assert_eq!(
                stage_harness_permission_mode(id, "auto", true, true),
                "plan"
            );
            assert_eq!(
                stage_harness_permission_mode(id, "auto", false, true),
                "plan"
            );
        }
        // Inspect stages keep auto for headless agy when the user opted in.
        assert_eq!(
            stage_harness_permission_mode(HarnessId::Agy, "auto", true, false),
            "auto"
        );
        // Without auto, agy inspect stages stay in plan mode.
        assert_eq!(
            stage_harness_permission_mode(HarnessId::Agy, "accept-edits", true, false),
            "plan"
        );
        // Claude and DeepSeek keep plan on inspect stages.
        assert_eq!(
            stage_harness_permission_mode(HarnessId::Claude, "bypassPermissions", true, false),
            "plan"
        );
        assert_eq!(
            stage_harness_permission_mode(HarnessId::Deepseek, "danger-full-access", true, false),
            "plan"
        );
        // Writable stages always auto-approve, whatever the saved mode.
        assert_eq!(
            stage_harness_permission_mode(HarnessId::Claude, "acceptEdits", false, false),
            "auto"
        );
    }
}
