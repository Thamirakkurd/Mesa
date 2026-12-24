//! CLI harness ids, state, model grouping and logs.

use serde::{Deserialize, Serialize};

use super::AUTH_REQUIRED_PREFIX;

/// Stable ids for the in-app CLI harnesses hosted in PRoot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HarnessId {
    #[default]
    Agy,
    Claude,
    Deepseek,
    /// OpenAI's Codex, for whoever has a ChatGPT plan.
    Codex,
}

impl HarnessId {
    /// All of them, in the order of the lists that the user sees.
    pub const ALL: [Self; 4] = [Self::Agy, Self::Claude, Self::Codex, Self::Deepseek];

    /// Its place in [`Self::ALL`].
    pub fn index(self) -> usize {
        match self {
            Self::Agy => 0,
            Self::Claude => 1,
            Self::Codex => 2,
            Self::Deepseek => 3,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Deepseek => "deepseek",
            Self::Codex => "codex",
        }
    }

    /// Parse a harness name, accepting the `cli-` chat-provider spelling too.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "agy" | "cli-agy" => Some(Self::Agy),
            "claude" | "cli-claude" => Some(Self::Claude),
            "deepseek" | "dsh" | "cli-deepseek" | "cli-dsh" => Some(Self::Deepseek),
            "codex" | "cli-codex" => Some(Self::Codex),
            _ => None,
        }
    }

    /// The one with this [`Self::provider_id`].
    pub fn of_provider(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cli| cli.provider_id() == id)
    }

    /// Chat provider id used to select this harness in the model picker.
    pub fn provider_id(self) -> &'static str {
        match self {
            Self::Agy => "cli-agy",
            Self::Claude => "cli-claude",
            Self::Deepseek => "cli-deepseek",
            Self::Codex => "cli-codex",
        }
    }

    /// What people call it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Agy => "Antigravity",
            Self::Claude => "Claude Code",
            Self::Deepseek => "DeepSeek",
            Self::Codex => "ChatGPT",
        }
    }

    /// The same for a sentence about the program, as when it has to be installed.
    pub fn cli_name(self) -> &'static str {
        match self {
            Self::Agy => "Antigravity CLI",
            Self::Claude => "Claude Code",
            Self::Deepseek => "DeepSeek CLI",
            Self::Codex => "Codex CLI",
        }
    }

    /// Whether its sign-in page ends with a code that the user brings back. The page of the
    /// others tells the program itself, which runs on the same phone.
    pub fn login_has_code(self) -> bool {
        self != Self::Codex
    }

    /// Whether it stops and asks before it does something that its mode does not allow.
    pub fn asks(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }

    /// Whether it has a plan, and says how much of it is used. DeepSeek works with a key.
    pub fn tells_plan(self) -> bool {
        self != Self::Deepseek
    }

    /// Display name used in the top header model picker.
    pub fn picker_label(self) -> &'static str {
        match self {
            Self::Agy => "Antigravity CLI (agy)",
            Self::Claude => "Claude Code",
            Self::Deepseek => "DeepSeek CLI (dsh)",
            Self::Codex => "ChatGPT (Codex)",
        }
    }

    /// Permission modes offered in the UI, from the least to the most; anything else means
    /// "CLI default".
    pub fn permission_modes(self) -> &'static [&'static str] {
        match self {
            Self::Agy => &["plan", "accept-edits", "auto"],
            Self::Claude => &["plan", "acceptEdits", "bypassPermissions"],
            Self::Deepseek | Self::Codex => &["read-only", "workspace-write", "danger-full-access"],
        }
    }

    /// Keep a known mode verbatim; blank or unknown input becomes `""` (CLI
    /// default). A mode from the other harness is deliberately rejected so a
    /// stale value can never reach the CLI's flag builder.
    pub fn normalize_permission_mode(self, mode: &str) -> String {
        let mode = mode.trim();
        if self.permission_modes().contains(&mode) {
            mode.to_owned()
        } else {
            String::new()
        }
    }
}

/// Extract the harness named by an `auth-required:` assistant error.
///
/// The UI uses this to show one button for a new sign-in; no token is involved.
pub fn auth_required_harness(error_text: &str) -> Option<HarnessId> {
    let rest = error_text.strip_prefix(AUTH_REQUIRED_PREFIX)?;
    HarnessId::parse(rest.split_whitespace().next().unwrap_or_default())
}

/// Lifecycle of one hosted CLI binary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessState {
    #[default]
    NotInstalled,
    Installing,
    SignedOut,
    SigningIn,
    Ready,
    Error,
    Unverified,
}

impl HarnessState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not installed",
            Self::Installing => "installing",
            Self::SignedOut => "signed out",
            Self::SigningIn => "signing in",
            Self::Ready => "ready",
            Self::Error => "error",
            Self::Unverified => "unverified",
        }
    }
}

/// Where a sign-in stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoginStep {
    /// The CLI starts.
    #[default]
    Starting,
    /// Its sign-in page can be opened.
    Page,
    /// The page was opened. At its end it shows a code.
    Code,
    /// The code was sent.
    Checking,
}

/// Non-secret status. `login_url` is the CLI's OAuth authorization URL (no
/// token or code), set only while signing in and cleared on finish or cancel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessInfo {
    pub id: HarnessId,
    pub state: HarnessState,
    pub version: String,
    pub login: LoginStep,
    /// The screen of a CLI that waits for an answer which only the user can give, during a
    /// sign-in. Mostly empty: Mesa answers the usual questions itself.
    pub question: String,
    pub message: String,
    pub permission_mode: String,
    pub model_override: String,
    pub installed: bool,
    pub login_url: String,
    /// Models advertised by the CLI itself (`agy models`), cached in SQLite.
    /// Never a closed hard-coded list: an unknown future slug appears here.
    pub discovered_models: Vec<HarnessModelEntry>,
    /// Set by a non-blocking Refresh probe when the registry carries a newer
    /// CLI build than the installed `--version`. Cleared after an update.
    #[serde(default)]
    pub update_available: bool,
    /// How much of the subscription is used, if it says so.
    #[serde(default)]
    pub plan: PlanUsage,
}

/// How much of a subscription is used, as its CLI said it last.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanUsage {
    pub limits: Vec<PlanLimit>,
    /// When it said so. `0`: never.
    pub at_ms: u64,
    /// It is being asked right now.
    pub reading: bool,
    /// Why the last question got no answer.
    pub problem: String,
}

/// One limit, for example the one of 5 hours.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanLimit {
    /// Its name in the CLI: `five_hour`, `seven_day`, `seven_day_opus`, or its length:
    /// `hours_24`.
    pub key: String,
    pub percent: u8,
    /// `0` when the CLI did not say.
    pub resets_at_ms: u64,
    /// The models that it counts, if others have limits of their own: `Gemini Models`.
    #[serde(default)]
    pub group: String,
}

impl PlanUsage {
    /// The limits that count for a model, by its slug.
    pub fn of_model(&self, model: &str) -> Vec<&PlanLimit> {
        let maker = model.split('-').next().unwrap_or_default().to_lowercase();
        let counts = |limit: &&PlanLimit| {
            let group = limit.group.to_lowercase();
            group.is_empty() || (!maker.is_empty() && group.split(' ').any(|word| word == maker))
        };
        self.limits.iter().filter(counts).collect()
    }
}

impl PlanLimit {
    pub fn name(&self) -> String {
        match self.key.as_str() {
            "five_hour" => "5 hours".to_owned(),
            "seven_day" => "Week".to_owned(),
            other if other.starts_with("hours_") => match other["hours_".len()..].parse::<u32>() {
                Ok(hours) if hours >= 48 && hours % 24 == 0 => format!("{} days", hours / 24),
                Ok(hours) => format!("{hours} hours"),
                Err(_) => "Limit".to_owned(),
            },
            other => {
                let model = other.trim_start_matches("seven_day_").replace('_', " ");
                let mut letters = model.chars();
                let first = letters.next().map(|one| one.to_ascii_uppercase());
                let model: String = first.into_iter().chain(letters).collect();
                format!("Week, {model}")
            }
        }
    }

    /// What is used now: nothing, once it has started again.
    pub fn used(&self, now_ms: u64) -> u8 {
        match self.resets_at_ms > 0 && self.resets_at_ms <= now_ms {
            true => 0,
            false => self.percent,
        }
    }
}

impl HarnessInfo {
    /// Auth was confirmed on disk or by a successful headless turn.
    pub fn auth_verified(&self) -> bool {
        self.state == HarnessState::Ready
    }

    /// An installed harness stays in the picker even before auth is confirmed.
    pub fn in_model_picker(&self) -> bool {
        self.installed && self.state != HarnessState::NotInstalled
    }

    /// Whether this harness may own a chat turn right now.
    pub fn accepts_turns(&self) -> bool {
        self.installed
            && !matches!(
                self.state,
                HarnessState::NotInstalled | HarnessState::Installing | HarnessState::SigningIn
            )
    }

    /// Subtle marker shown when a picker row's auth is not yet confirmed.
    pub fn picker_tag(&self) -> Option<&'static str> {
        if self.in_model_picker() && !self.auth_verified() {
            Some("unverified")
        } else {
            None
        }
    }

    /// Curated models for this harness, every dynamically discovered slug and
    /// a unique non-empty override.
    pub fn picker_models(&self) -> Vec<String> {
        let mut models: Vec<String> = match self.id {
            HarnessId::Agy | HarnessId::Codex => vec!["default".to_owned()],
            HarnessId::Claude => ["default", "fable", "opus", "sonnet", "haiku"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            HarnessId::Deepseek => ["default", "deepseek-v4-pro", "deepseek-v4-flash"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        };
        for entry in &self.discovered_models {
            let slug = entry.slug.trim();
            if !slug.is_empty() && !models.iter().any(|model| model == slug) {
                models.push(slug.to_owned());
            }
        }
        let override_model = self.model_override.trim();
        if !override_model.is_empty() && !models.iter().any(|m| m == override_model) {
            models.push(override_model.to_owned());
        }
        models
    }
}

/// One model slug advertised by a hosted CLI (`agy models`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelEntry {
    pub slug: String,
    pub display_name: String,
}

/// One selectable thinking level of a [`GroupedHarnessModel`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelVariant {
    /// One of [`THINKING_LEVELS`], or empty when the model carries no thinking
    /// suffix at all.
    pub level: String,
    pub slug: String,
}

/// A base model plus every thinking level the CLI advertises for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupedHarnessModel {
    pub base_slug: String,
    pub display_name: String,
    pub variants: Vec<HarnessModelVariant>,
}

/// Thinking-level suffixes recognised on a discovered slug, longest first so
/// `-xhigh` is never read as `-high`. The two highest have a sign of their own,
/// because a model can be called that: `gpt-5.1-codex-max`.
const LEVEL_SUFFIXES: [(&str, &str); 6] = [
    ("@ultra", "ultra"),
    ("@max", "max"),
    ("-xhigh", "xhigh"),
    ("-high", "high"),
    ("-medium", "medium"),
    ("-low", "low"),
];

/// Canonical thinking-level order, weakest first.
pub const THINKING_LEVELS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultra"];

/// The slug of a model with one of [`THINKING_LEVELS`]. [`split_level_suffix`] takes it apart.
pub fn slug_with_level(model: &str, level: &str) -> String {
    let own = LEVEL_SUFFIXES.iter().find(|(_, name)| *name == level);
    own.map_or_else(
        || model.to_owned(),
        |(suffix, _)| format!("{model}{suffix}"),
    )
}

/// Split the suffix of a thinking level off a discovered slug.
pub fn split_level_suffix(slug: &str) -> Option<(&str, &'static str)> {
    for (suffix, level) in LEVEL_SUFFIXES {
        if let Some(base) = slug.strip_suffix(suffix) {
            let base = base.trim_end_matches(['-', '_', '.']);
            if !base.is_empty() {
                return Some((base, level));
            }
        }
    }
    None
}

/// Map one display-name token to a canonical level, ignoring case/punctuation.
fn level_token(token: &str) -> Option<&'static str> {
    let cleaned: String = token
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    match cleaned.as_str() {
        "low" => Some("low"),
        "med" | "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "x-high" | "extra-high" => Some("xhigh"),
        _ => None,
    }
}

/// Strip a trailing `(High)` / bare `High` annotation from a display name.
fn clean_display_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let strip = |head: &str| {
        let head = head.trim_end_matches(is_name_separator);
        head.trim_end().to_owned()
    };
    if let Some(open) = trimmed.rfind('(') {
        if trimmed.ends_with(')') && level_token(&trimmed[open + 1..trimmed.len() - 1]).is_some() {
            let head = strip(&trimmed[..open]);
            if !head.is_empty() {
                return head;
            }
        }
    }
    if let Some(index) = trimmed
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(index, _)| index)
    {
        if level_token(&trimmed[index + 1..]).is_some() {
            let head = strip(&trimmed[..index]);
            if !head.is_empty() {
                return head;
            }
        }
    }
    trimmed.to_owned()
}

/// Characters that separate a model name from a trailing level annotation.
fn is_name_separator(c: char) -> bool {
    matches!(c, '-' | '·' | ':' | '–' | '—') || c.is_whitespace()
}

/// Display rank of a variant level; ungrouped variants sort last.
fn level_rank(level: &str) -> usize {
    let place = THINKING_LEVELS.iter().position(|one| *one == level);
    place.unwrap_or(THINKING_LEVELS.len())
}

/// Fold the slugs of one model with different levels into one entry per base model.
///
/// Models without a thinking suffix stay as a single ungrouped entry whose
/// only variant has an empty level, so a future CLI model is always visible.
pub fn group_harness_models(entries: &[HarnessModelEntry]) -> Vec<GroupedHarnessModel> {
    let mut groups: Vec<GroupedHarnessModel> = Vec::new();
    for entry in entries {
        let slug = entry.slug.trim();
        if slug.is_empty() {
            continue;
        }
        let (base_slug, level) = match split_level_suffix(slug) {
            Some((base, level)) => (base, level),
            None => (slug, ""),
        };
        let display_name = clean_display_name(&entry.display_name);
        let display_name = if display_name.is_empty() {
            base_slug.to_owned()
        } else {
            display_name
        };
        let variant = HarnessModelVariant {
            level: level.to_owned(),
            slug: slug.to_owned(),
        };
        match groups.iter_mut().find(|group| group.base_slug == base_slug) {
            Some(group) => {
                if !group.variants.iter().any(|v| v.slug == variant.slug) {
                    group.variants.push(variant);
                }
            }
            None => groups.push(GroupedHarnessModel {
                base_slug: base_slug.to_owned(),
                display_name,
                variants: vec![variant],
            }),
        }
    }
    for group in &mut groups {
        group
            .variants
            .sort_by_key(|variant| level_rank(&variant.level));
        // `agy` prints a bare "Orchestrator" for the neon/carbon/argon bases;
        // keep the qualifier so the three rows stay tellable apart. The Carbon
        // base is the bare slug itself (no `-carbon` suffix ever appears).
        if group.display_name == "Orchestrator" {
            let mut label = if group.base_slug == "gemini-pro-orchestrator" {
                Some("Carbon")
            } else {
                None
            };
            for (suffix, name) in [
                ("-neon", "Neon"),
                ("-carbon", "Carbon"),
                ("-argon", "Argon"),
            ] {
                if group.base_slug.ends_with(suffix) {
                    label = Some(name);
                }
            }
            if let Some(label) = label {
                group.display_name = format!("Orchestrator ({label})");
            }
        }
    }
    groups
}

/// Exact level when the base model supports it, else the closest lower one,
/// else the first variant (`xhigh` → `high` → `medium` → …).
pub fn resolve_grouped_slug(group: &GroupedHarnessModel, preferred_level: &str) -> String {
    let preferred = preferred_level.trim().to_ascii_lowercase();
    let find = |level: &str| {
        group
            .variants
            .iter()
            .find(|variant| variant.level == level)
            .map(|variant| variant.slug.clone())
    };
    if let Some(slug) = find(&preferred) {
        return slug;
    }
    if let Some(index) = THINKING_LEVELS.iter().position(|level| *level == preferred) {
        for level in THINKING_LEVELS.iter().take(index).rev() {
            if let Some(slug) = find(level) {
                return slug;
            }
        }
        for level in THINKING_LEVELS.iter().skip(index + 1) {
            if let Some(slug) = find(level) {
                return slug;
            }
        }
    }
    group
        .variants
        .first()
        .map(|variant| variant.slug.clone())
        .unwrap_or_default()
}

/// Title-case label for one of [`THINKING_LEVELS`].
pub fn thinking_level_label(level: &str) -> &'static str {
    match level {
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "XHigh",
        "max" => "Max",
        "ultra" => "Ultra",
        _ => "",
    }
}

/// The same, short enough for a pill.
pub fn thinking_level_pill(level: &str) -> &'static str {
    match level {
        "medium" => "Med",
        other => thinking_level_label(other),
    }
}

/// Friendly picker label: `Default`, `"<Display Name> · <Level>"` for a
/// thinking variant, or the plain display name for an ungrouped model.
pub fn format_harness_model_label(entries: &[HarnessModelEntry], slug: &str) -> String {
    let slug = slug.trim();
    if slug.is_empty() {
        return String::new();
    }
    if slug == "default" {
        return "Default".to_owned();
    }
    for group in group_harness_models(entries) {
        let found = group.variants.iter().find(|v| v.slug == slug);
        if let Some(variant) = found {
            if variant.level.is_empty() {
                return group.display_name.clone();
            }
            let display = group.display_name.clone();
            let level = thinking_level_label(&variant.level);
            return format!("{display} · {level}");
        }
    }
    slug.to_owned()
}

/// Real reasoning text only: legacy `system_message`/`error_message` noise
/// lines and leading/trailing blank lines are dropped, 2+ consecutive blank
/// lines collapse to a single paragraph break, and line indentation is kept.
pub fn clean_thinking_text(raw: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("▸ system_message")
            || trimmed == "system_message"
            || trimmed.starts_with("▸ error_message")
            || trimmed == "error_message"
        {
            continue;
        }
        if trimmed.is_empty() {
            if !kept.is_empty() && !kept.last().is_some_and(|prev| prev.is_empty()) {
                kept.push("");
            }
            continue;
        }
        kept.push(line.trim_end());
    }
    while kept.last().is_some_and(|line| line.is_empty()) {
        kept.pop();
    }
    kept.join("\n")
}

/// A single terminal keystroke forwarded into a managed login PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessKey {
    Enter,
    Up,
    Down,
    Escape,
    Left,
    Right,
    Tab,
}

/// User actions for one harness. Confirmation codes are non-secret one-time
/// values; they are written to PTY stdin and never persisted by the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessOp {
    Refresh,
    Install,
    /// Update an installed harness in place (streams to the Setup log).
    Update,
    /// Save the DeepSeek API key (and optional base URL) into the vault.
    /// Only meaningful for [`HarnessId::Deepseek`]; the daemon ignores it for
    /// the OAuth harnesses. An empty key clears the saved key.
    SetDeepseekKey {
        key: String,
        base_url: String,
    },
    /// Ask the CLI how much of the subscription is used. It takes no AI.
    ReadPlan,
    StartLogin,
    OpenLoginUrl,
    /// Let the user enter a code: the address was copied, or the last code was wrong.
    EnterCode,
    SubmitCode {
        code: String,
    },
    /// Send the code that is on the clipboard.
    PasteCode,
    SendKey(HarnessKey),
    CancelLogin,
    SignOut,
    SetPrefs {
        permission_mode: String,
        model_override: String,
    },
}

/// One sanitised, bounded line of install/login progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessLog {
    pub id: HarnessId,
    pub line: String,
    /// true = `line` is a full replacement frame of the login PTY screen
    /// (newline-joined); the UI keeps only the latest frame per harness.
    pub screen: bool,
}
