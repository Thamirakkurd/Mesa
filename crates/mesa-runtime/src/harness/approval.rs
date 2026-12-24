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
}

/// The rule "Allow for session" on `prompt` would store, or `None` when a
/// session rule must NOT be offered: `AskUserQuestion` (answers are
/// per-call), `ExitPlanMode` (a one-way transition), and `Bash` commands
/// that are chained/redirected/substituted (see [`simple_words`]) or whose
/// first word is uninspectable (leading env assignment, path invocation).
pub fn session_rule(prompt: &PermissionPrompt) -> Option<SessionRule> {
    let tool = tool_of(prompt);
    match tool.as_str() {
        "AskUserQuestion" | "ExitPlanMode" => None,
        "Bash" => {
            let command = command_of(prompt)?;
            let words = simple_words(&command)?;
            let prefix = words.first()?;
            // `git -c key=val ...` and `find ... -exec ...` re-dispatch to
            // arbitrary commands, so a prefix rule must never cover them.
            if reexecutes_via_flags(prefix, &words[1..]) {
                return None;
            }
            safe_bash_prefix(prefix).then(|| SessionRule::BashPrefix(prefix.clone()))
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

/// A stored `Bash` prefix covers a command only when it is one *simple*
/// command (no chaining, redirection, substitution or background) whose first
/// word is exactly the prefix.
fn bash_command_allowed(prompt: &PermissionPrompt, prefix: &str) -> bool {
    let Some(command) = command_of(prompt) else {
        return false;
    };
    let Some(words) = simple_words(&command) else {
        return false;
    };
    let Some((first, args)) = words.split_first() else {
        return false;
    };
    first == prefix && !reexecutes_via_flags(first, args)
}

/// Tokenise `command` into words following POSIX quoting exactly, or `None`
/// when it is not a single simple command.
///
/// - Unquoted `\x` is a literal `x` (so `\"` never opens a quote).
/// - Inside `'...'` every character, including `\`, is literal.
/// - Inside `"..."` a backslash only escapes `"`, `\`, `$`, `` ` `` and newline.
/// - Any unquoted `;`, `&`, `|`, `` ` ``, `>`, `<`, `$(` or newline makes the
///   command a chain/redirect/substitution and yields `None`; `` ` `` and `$(`
///   are also fatal inside double quotes because the shell still expands them.
/// - An unterminated quote or a trailing backslash yields `None`.
pub(super) fn simple_words(command: &str) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Normal,
        Single,
        Double,
    }
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut state = State::Normal;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match state {
            State::Normal => match ch {
                '\\' => match chars.next() {
                    None | Some('\n') => return None,
                    Some(escaped) => {
                        current.push(escaped);
                        in_word = true;
                    }
                },
                '\'' => {
                    state = State::Single;
                    in_word = true;
                }
                '"' => {
                    state = State::Double;
                    in_word = true;
                }
                ';' | '&' | '|' | '`' | '>' | '<' | '\n' | '\r' => return None,
                '$' if chars.peek() == Some(&'(') => return None,
                ch if ch.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut current));
                        in_word = false;
                    }
                }
                other => {
                    current.push(other);
                    in_word = true;
                }
            },
            State::Single => {
                if ch == '\'' {
                    state = State::Normal;
                } else {
                    current.push(ch);
                }
            }
            State::Double => match ch {
                '"' => state = State::Normal,
                '`' => return None,
                '$' if chars.peek() == Some(&'(') => return None,
                '\\' => match chars.next() {
                    None => return None,
                    Some('\n') => {}
                    Some(escaped @ ('"' | '\\' | '$' | '`')) => current.push(escaped),
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    }
                },
                other => current.push(other),
            },
        }
    }
    if state != State::Normal {
        return None;
    }
    if in_word {
        words.push(current);
    }
    (!words.is_empty()).then_some(words)
}

/// Whether a command only looks at things: simple commands of a short list, one after the other,
/// that write nowhere and start no other program.
pub(super) fn only_reads(command: &str) -> bool {
    commands_of(command).is_some_and(|parts| {
        parts.iter().all(|part| {
            let words = simple_words(part).unwrap_or_default();
            let split = words.split_first();
            split.is_some_and(|(program, args)| reads(program, args))
        })
    })
}

fn reads(program: &str, args: &[String]) -> bool {
    let none = |bad: &[&str]| {
        let mut flags = args.iter();
        flags.all(|arg| !bad.iter().any(|bad| arg.starts_with(bad)))
    };
    match program {
        "cat" | "head" | "tail" | "ls" | "pwd" | "wc" | "nl" | "grep" | "egrep" | "fgrep"
        | "stat" | "du" | "df" | "which" | "echo" | "basename" | "dirname" | "realpath"
        | "readlink" | "cd" | "true" => true,
        "file" => none(&["-C", "--compile"]),
        "rg" => none(&["--pre", "--hostname-bin"]),
        "find" => none(&["-exec", "-ok", "-delete", "-fprint", "-fls"]),
        // `sed -n 10,20p file`: other scripts can write files and run commands.
        "sed" => match args {
            [flag, script, files @ ..] => {
                let lines = script.strip_suffix('p').unwrap_or_default();
                let is_range = !lines.is_empty()
                    && lines
                        .chars()
                        .all(|c| c.is_ascii_digit() || matches!(c, ',' | '$'));
                flag == "-n" && is_range && files.iter().all(|file| !file.starts_with('-'))
            }
            _ => false,
        },
        _ => false,
    }
}

/// Cut a line at `&&`, `||`, `;`, `|` and its ends, outside of quotes. `None`: the shell would
/// make other words of it than the ones that stand there (`{-a,-b}`, `${a@P}`, `$'-a'`).
fn commands_of(line: &str) -> Option<Vec<String>> {
    let mut parts = vec![String::new()];
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        let part = parts.last_mut().expect("there is always one");
        let next = chars.peek().copied();
        match (quote, ch) {
            (None, '{') => return None,
            (None, '$') if matches!(next, Some('{' | '\'' | '"')) => return None,
            (Some('"'), '$') if next == Some('{') => return None,
            (None, '\\') | (Some('"'), '\\') => {
                part.push(ch);
                part.extend(chars.next());
            }
            (None, '\'' | '"') => {
                quote = Some(ch);
                part.push(ch);
            }
            (Some(open), _) if ch == open => {
                quote = None;
                part.push(ch);
            }
            (None, ';' | '\n') => parts.push(String::new()),
            (None, '|') => {
                let _ = chars.next_if_eq(&'|');
                parts.push(String::new());
            }
            (None, '&') if chars.next_if_eq(&'&').is_some() => parts.push(String::new()),
            _ => part.push(ch),
        }
    }
    // The end of a line may stand behind its last command.
    if parts.len() > 1 && parts.last().is_some_and(|part| part.trim().is_empty()) {
        parts.pop();
    }
    Some(parts)
}

/// Whether `prefix` plus `args` hides a second command behind a flag.
///
/// `git -c core.pager=sh` (and `git --config-env`) inject configuration that
/// can run arbitrary programs, and `find -exec/-execdir/-ok` literally runs a
/// command per match.
fn reexecutes_via_flags(prefix: &str, args: &[String]) -> bool {
    match prefix {
        "git" => args.iter().any(|arg| {
            arg == "-c"
                || arg == "--config-env"
                || arg.starts_with("--config-env=")
                || arg.starts_with("-c")
        }),
        "find" => args.iter().any(|arg| {
            matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                || arg.starts_with("-exec")
                || arg.starts_with("-ok")
        }),
        _ => false,
    }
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
        // Re-dispatch or wrap another command.
        "sudo"
            | "env"
            | "xargs"
            | "time"
            | "nice"
            | "ionice"
            | "nohup"
            | "timeout"
            | "watch"
            // Shells, interpreters and eval-like builtins: an arbitrary
            // second command (or script) is always one argument away.
            | "sh"
            | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "eval"
            | "exec"
            | "command"
            | "python"
            | "python3"
            | "node"
            | "perl"
            | "ruby"
            | "awk"
    )
}

#[cfg(test)]
mod tests {
    use mesa_proto::{PermissionPrompt, PermissionQuestion};

    use super::{bash_command_allowed, only_reads, session_rule, SessionAllowlist, SessionRule};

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
    fn interpreters_never_become_a_session_prefix() {
        for command in [
            "sh -c 'rm -rf build'",
            "bash script.sh",
            "dash -c id",
            "zsh -c id",
            "fish -c id",
            "eval rm -rf build",
            "exec rm -rf build",
            "command rm -rf build",
            "python -c 'import os'",
            "python3 -c 'import os'",
            "node -e 'process.exit()'",
            "perl -e 'unlink'",
            "ruby -e 'system(\"id\")'",
            "awk 'BEGIN { system(\"id\") }'",
        ] {
            assert!(
                session_rule(&prompt("Bash", command)).is_none(),
                "{command} must not offer a session rule"
            );
        }
        // Plain git still does.
        assert_eq!(
            session_rule(&prompt("Bash", "git status")),
            Some(SessionRule::BashPrefix("git".to_owned()))
        );
    }

    #[test]
    fn git_config_and_find_exec_never_ride_a_prefix() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::BashPrefix("git".to_owned()));
        allow.remember(SessionRule::BashPrefix("find".to_owned()));
        for command in [
            "git -c core.pager=sh log",
            "git -ccore.pager=sh log",
            "git --config-env=core.pager=EVIL log",
            "find . -exec rm -rf {} +",
            "find . -execdir rm -rf {} ;",
            "find . -ok rm -rf {} ;",
        ] {
            assert!(
                !allow.allows(&prompt("Bash", command)),
                "{command} must not be auto-approved"
            );
        }
        // Benign uses still pass.
        assert!(allow.allows(&prompt("Bash", "git log --oneline")));
        assert!(allow.allows(&prompt("Bash", "find . -name '*.rs'")));
    }

    #[test]
    fn background_and_process_substitution_never_ride_a_prefix() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::BashPrefix("git".to_owned()));
        assert!(!allow.allows(&prompt("Bash", "git status & rm -rf build")));
        assert!(!allow.allows(&prompt("Bash", "git status &rm -rf build")));
        assert!(!allow.allows(&prompt("Bash", "git diff >(rm -rf build)")));
        assert!(!allow.allows(&prompt("Bash", "git log $(rm -rf build)")));
        // Redirections are never covered by a prefix rule.
        assert!(!allow.allows(&prompt("Bash", "git status 2>&1")));
        assert!(!allow.allows(&prompt("Bash", "git status > /etc/passwd")));
        assert!(!allow.allows(&prompt("Bash", "git status\nrm -rf build")));
    }

    #[test]
    fn single_quoted_backslash_does_not_hide_a_chain() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::BashPrefix("git".to_owned()));
        assert!(!allow.allows(&prompt("Bash", "git status '\\'; rm -rf /'")));
        assert!(!allow.allows(&prompt("Bash", "git status '\\'; rm -rf /")));
        assert_eq!(
            session_rule(&prompt("Bash", "git status '\\'; rm -rf /'")),
            None
        );
    }

    #[test]
    fn unquoted_backslash_quote_does_not_hide_a_chain() {
        let mut allow = SessionAllowlist::default();
        allow.remember(SessionRule::BashPrefix("git".to_owned()));
        assert!(!allow.allows(&prompt("Bash", "git log \\\" && rm -rf /")));
        assert_eq!(
            session_rule(&prompt("Bash", "git log \\\" && rm -rf /")),
            None
        );
        // An escaped quote inside a real double-quoted string stays literal.
        assert!(allow.allows(&prompt("Bash", "git commit -m \"say \\\"hi\\\"\"")));
        assert!(!allow.allows(&prompt("Bash", "git commit -m \"x $(rm y)\"")));
        assert!(!allow.allows(&prompt("Bash", "git commit -m \"unterminated")));
    }

    #[test]
    fn chained_commands_get_no_session_rule() {
        for command in [
            "git status && rm x",
            "git log | cat",
            "git a; git b",
            "git a &",
        ] {
            assert_eq!(session_rule(&prompt("Bash", command)), None, "{command}");
        }
    }

    #[test]
    fn chained_command_is_never_covered_by_one_prefix() {
        let chained = prompt("Bash", "git status && rm x");
        assert!(!bash_command_allowed(&chained, "git"));
        let piped = prompt("Bash", "git log | rm x");
        assert!(!bash_command_allowed(&piped, "git"));
        let same = prompt("Bash", "git add . && git commit -m x");
        assert!(!bash_command_allowed(&same, "git"));
        let simple = prompt("Bash", "git add .");
        assert!(bash_command_allowed(&simple, "git"));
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
    fn a_command_that_only_reads_is_told_from_the_rest() {
        for command in [
            "ls -la",
            "cd src && rg -n 'fn main' | head -20",
            "sed -n '10,20p' a.rs; sed -n 5p b.rs",
            "find . -name '*.rs' -not -path './target/*'",
            "grep -rn \"a && b|c$\" src || true",
            "cat a.txt;",
        ] {
            assert!(only_reads(command), "{command}");
        }
        for command in [
            "",
            "cat a > b",
            "cat a & rm b",
            "ls $(rm b)",
            "ls && rm b",
            "find . -delete",
            "find . -name x -exec rm {} +",
            "find . -{delete,true}",
            "find . $'-delete'",
            "echo ${a:='$(rm b)'} ${a@P}",
            "echo \"${a@P}\"",
            "rg --pre ./run x",
            "sed -i s/a/b/ c",
            "sed -n '1w out' a",
            "sed -n 5p -i a",
            "A=1 cat a",
            "git log",
            "bash run.sh",
        ] {
            assert!(!only_reads(command), "{command}");
        }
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
