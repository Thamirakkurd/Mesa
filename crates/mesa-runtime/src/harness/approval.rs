//! Session-allow rules for interactive Claude approvals.
//!
//! Pure: no I/O, no channels. [`SessionAllowlist`] holds one chat session's
//! "Allow for session" rules; [`session_rule`] derives the rule a pending
//! request would store so the UI can offer (and label) the button.

use mesa_proto::PermissionPrompt;

use super::control::{command_of, tool_of};

/// One stored "Allow for session" rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRule {
    /// Allow every call of this tool (e.g. `Edit`).
    Tool(String),
    /// Allow a `Bash` command whose *starting* token is this (e.g. `git`).
    BashPrefix(String),
}

impl SessionRule {
    /// Short label shown on the "Allow for session" button.
    pub fn label(&self) -> String {
        match self {
            SessionRule::Tool(tool) => format!("Allow {tool} this session"),
            SessionRule::BashPrefix(prefix) => format!("Allow {prefix} commands this session"),
        }
    }
}

/// Per-chat-session allowlist. Never shared across sessions.
#[derive(Debug, Default)]
pub struct SessionAllowlist {
    rules: Vec<SessionRule>,
}

impl SessionAllowlist {
    /// Whether `prompt` is covered without interrupting the user.
    pub fn allows(&self, prompt: &PermissionPrompt) -> bool {
        self.rules.iter().any(|rule| rule_covers(rule, prompt))
    }

    /// Record a rule for future prompts in this session.
    pub fn remember(&mut self, rule: SessionRule) {
        if !self.rules.contains(&rule) {
            self.rules.push(rule);
        }
    }

    /// Drop every rule (chat-header "Reset session approvals").
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.rules.clear();
    }

    /// Rule count, for tests.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether no rule is stored yet.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

/// The rule "Allow for session" on `prompt` would store, or `None` when a
/// session rule must NOT be offered: `AskUserQuestion` (answers are
/// per-call), `ExitPlanMode` (a one-way transition), and `Bash` commands
/// with an uninspectable first token (leading env assignment, path
/// invocation, or a chained command whose parts don't all start with the
/// same safe token).
pub fn session_rule(prompt: &PermissionPrompt) -> Option<SessionRule> {
    let tool = tool_of(prompt);
    match tool.as_str() {
        "AskUserQuestion" | "ExitPlanMode" => None,
        "Bash" => {
            let command = command_of(prompt)?;
            let prefix = first_token(&command)?;
            safe_bash_prefix(&prefix).then(|| SessionRule::BashPrefix(prefix.clone()))
        }
        _ => Some(SessionRule::Tool(tool)),
    }
}

fn rule_covers(rule: &SessionRule, prompt: &PermissionPrompt) -> bool {
    match rule {
        SessionRule::Tool(tool) => tool_of(prompt) == *tool,
        SessionRule::BashPrefix(prefix) => {
            tool_of(prompt) == "Bash" && bash_command_allowed(prompt, prefix)
        }
    }
}

/// A stored `Bash` prefix covers a command only when *every* chained part
/// starts with that token (never `git status && rm x`) and the command has
/// no substitution/process-substitution hiding an arbitrary sub-command.
fn bash_command_allowed(prompt: &PermissionPrompt, prefix: &str) -> bool {
    let Some(command) = command_of(prompt) else {
        return false;
    };
    if ["$(", "`", "<(", ">("]
        .iter()
        .any(|bad| command.contains(bad))
    {
        return false;
    }
    split_top_level(&command)
        .iter()
        .all(|part| part_starts_with(part, prefix))
}

/// Split on top-level `&&`, `||`, `;` and `|` (quote-aware; parentheses are
/// treated as ordinary characters, so `(rm x)` never matches a prefix).
fn split_top_level(command: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = command.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else if ch == '\\' {
                current.push(ch);
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
                continue;
            }
            current.push(ch);
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                parts.push(std::mem::take(&mut current));
            }
            // A lone `&` backgrounds the left command, so it splits too.
            // Redirections (`2>&1`, `&>file`) keep their `&` inside the part.
            '&' if !matches!(current.chars().last(), Some('>' | '<'))
                && chars.peek() != Some(&'>') =>
            {
                parts.push(std::mem::take(&mut current));
            }
            '|' if chars.peek() == Some(&'|') => {
                chars.next();
                parts.push(std::mem::take(&mut current));
            }
            ';' | '|' | '\n' => parts.push(std::mem::take(&mut current)),
            _ => current.push(ch),
        }
    }
    parts.push(current);
    parts
}

fn part_starts_with(part: &str, prefix: &str) -> bool {
    first_token(part).as_deref() == Some(prefix)
}

/// First whitespace-delimited token of `part`, trimmed.
fn first_token(part: &str) -> Option<String> {
    let token = part.split_whitespace().next();
    let token = token?;
    (!token.is_empty()).then(|| token.to_owned())
}

/// A token safe to auto-approve as a command name: `[A-Za-z0-9_+.-]+`, no
/// `/` (path invocation encodes intent we didn't review), no leading
/// `VAR=` env assignment, none of the shell/sudo wrappers that re-dispatch
/// to another command.
fn safe_bash_prefix(token: &str) -> bool {
    if token.contains('=') || token.contains('/') {
        return false;
    }
    if !token
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '+' | '.' | '-'))
    {
        return false;
    }
    !matches!(
        token,
        "sudo" | "env" | "xargs" | "time" | "nice" | "ionice" | "nohup" | "timeout" | "watch"
    )
}

#[cfg(test)]
mod tests {
    use mesa_proto::{PermissionPrompt, PermissionQuestion};

    use super::{bash_command_allowed, session_rule, SessionAllowlist, SessionRule};

    fn prompt(tool: &str, command: &str) -> PermissionPrompt {
        PermissionPrompt {
            request_id: "r1".to_owned(),
            session_id: "s1".to_owned(),
            source_label: "Claude · opus".to_owned(),
            tool_name: tool.to_owned(),
            summary: "Run shell command".to_owned(),
            command_or_target: command.to_owned(),
            input_preview: command.to_owned(),
            session_rule_label: None,
            questions: Vec::<PermissionQuestion>::new(),
        }
    }

    #[test]
    fn git_session_rule_covers_later_git_commands_only() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::BashPrefix("git".to_owned()));
        assert!(allow.allows(&prompt("Bash", "git commit -m x")));
        assert!(allow.allows(&prompt("Bash", "git push origin main")));
        assert!(!allow.allows(&prompt("Bash", "rm -rf build")));
        assert!(!allow.allows(&prompt("Bash", "curl https://example.test")));
        assert!(!allow.allows(&prompt("Edit", "src/main.rs")));
    }

    #[test]
    fn background_and_process_substitution_never_ride_a_prefix() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::BashPrefix("git".to_owned()));
        assert!(!allow.allows(&prompt("Bash", "git status & rm -rf build")));
        assert!(!allow.allows(&prompt("Bash", "git status &rm -rf build")));
        assert!(!allow.allows(&prompt("Bash", "git diff >(rm -rf build)")));
        assert!(!allow.allows(&prompt("Bash", "git log $(rm -rf build)")));
        // Redirections keep working under a git prefix.
        assert!(allow.allows(&prompt("Bash", "git status 2>&1")));
        assert!(allow.allows(&prompt("Bash", "git status &> /dev/null")));
    }

    #[test]
    fn chained_command_is_never_covered_by_one_prefix() {
        let chained = prompt("Bash", "git status && rm x");
        assert!(!bash_command_allowed(&chained, "git"));
        let piped = prompt("Bash", "git log | rm x");
        assert!(!bash_command_allowed(&piped, "git"));
        let same = prompt("Bash", "git add . && git commit -m x");
        assert!(bash_command_allowed(&same, "git"));
    }

    #[test]
    fn substitution_is_never_auto_approved() {
        assert!(!bash_command_allowed(&prompt("Bash", "git $(rm x)"), "git"));
        assert!(!bash_command_allowed(&prompt("Bash", "git `rm x`"), "git"));
        assert!(!bash_command_allowed(&prompt("Bash", "git <(rm x)"), "git"));
    }

    #[test]
    fn quotes_hide_separators() {
        let quoted = prompt("Bash", "git commit -m \"a; rm x && y\"");
        assert!(bash_command_allowed(&quoted, "git"));
    }

    #[test]
    fn unsafe_first_tokens_get_no_session_rule() {
        for command in [
            "sudo rm x",
            "env FOO=1 git status",
            "./script.sh",
            "/usr/bin/git status",
            "FOO=1 git status",
            "xargs rm",
        ] {
            assert_eq!(
                session_rule(&prompt("Bash", command)),
                None,
                "command: {command}"
            );
        }
    }

    #[test]
    fn tool_rule_covers_same_tool_only() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::Tool("Edit".to_owned()));
        assert!(allow.allows(&prompt("Edit", "a.rs")));
        assert!(!allow.allows(&prompt("Write", "b.rs")));
    }

    #[test]
    fn ask_and_exit_plan_get_no_session_rule() {
        assert_eq!(session_rule(&prompt("AskUserQuestion", "")), None);
        assert_eq!(session_rule(&prompt("ExitPlanMode", "")), None);
        assert_eq!(
            session_rule(&prompt("Edit", "a.rs")),
            Some(SessionRule::Tool("Edit".to_owned()))
        );
        assert_eq!(
            session_rule(&prompt("Bash", "git add .")),
            Some(SessionRule::BashPrefix("git".to_owned()))
        );
    }

    #[test]
    fn allowlists_are_isolated_between_sessions() {
        let mut first = SessionAllowlist::default();
        let second = SessionAllowlist::default();
        first.remember(SessionRule::BashPrefix("git".to_owned()));
        assert!(first.allows(&prompt("Bash", "git status")));
        assert!(!second.allows(&prompt("Bash", "git status")));
    }

    #[test]
    fn clear_drops_every_rule() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::Tool("Edit".to_owned()));
        allow.remember(SessionRule::Tool("Edit".to_owned()));
        assert_eq!(allow.len(), 1);
        allow.clear();
        assert!(allow.is_empty());
        assert!(!allow.allows(&prompt("Edit", "a.rs")));
    }

    #[test]
    fn rule_labels_name_the_scope() {
        assert_eq!(
            SessionRule::BashPrefix("git".to_owned()).label(),
            "Allow git commands this session"
        );
        assert_eq!(
            SessionRule::Tool("Edit".to_owned()).label(),
            "Allow Edit this session"
        );
    }
}
