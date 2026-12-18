//! The real result of a delegated coding turn (Mesa 17).
//!
//! The assistant never describes project work from the model's own words alone.
//! The report is built from what the turn actually did: the files its checkpoint
//! recorded, the diff counts and the status of the test command it ran, if any.

use mesa_proto::ToolCallDelta;

/// Commands that count as running the project's tests.
const TEST_COMMANDS: &[&str] = &[
    "cargo test",
    "cargo nextest",
    "npm test",
    "npm run test",
    "pnpm test",
    "yarn test",
    "pytest",
    "python -m unittest",
    "go test",
    "gradlew test",
    "gradle test",
    "make test",
    "mix test",
    "dotnet test",
    "rspec",
];

/// Most file names listed in the one-line report.
const MAX_FILES_LISTED: usize = 6;
/// Longest piece of the model's own summary kept.
const SUMMARY_CHARS: usize = 160;

/// What the turn's test command did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tests {
    Passed(String),
    Failed(String),
    NotRun,
}

/// The status of the last test command the turn ran.
pub fn test_status(calls: &[ToolCallDelta]) -> Tests {
    let last = calls
        .iter()
        .rev()
        .find(|call| call.name == "run_command" && is_test_command(&call.arguments));
    match last {
        None => Tests::NotRun,
        Some(call) => {
            let command = command_of(&call.arguments);
            if call.failed {
                let detail = call.result.as_deref().unwrap_or("").lines().next();
                let detail = detail.unwrap_or("").chars().take(80).collect::<String>();
                Tests::Failed(format!("{command}: {detail}"))
            } else {
                Tests::Passed(command)
            }
        }
    }
}

fn is_test_command(arguments: &str) -> bool {
    let lowered = arguments.to_lowercase();
    TEST_COMMANDS.iter().any(|name| lowered.contains(name))
}

/// The command text out of a tool call's JSON arguments, short for speech.
fn command_of(arguments: &str) -> String {
    let command = serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|value| {
            value
                .get("command")
                .and_then(|command| command.as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| arguments.to_owned());
    command.chars().take(60).collect()
}

/// How the turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Complete,
    Failed,
    Stopped,
}

/// One short report: files, diff counts, test status and a trimmed summary.
pub fn render(
    ending: Ending,
    files: &[String],
    insertions: u32,
    deletions: u32,
    tests: &Tests,
    summary: &str,
) -> String {
    let head = match ending {
        Ending::Complete => "The project turn finished.",
        Ending::Failed => "The project turn failed.",
        Ending::Stopped => "The project turn was stopped.",
    };
    let changed = if files.is_empty() {
        "No files changed.".to_owned()
    } else {
        let mut listed: Vec<&str> = files
            .iter()
            .take(MAX_FILES_LISTED)
            .map(String::as_str)
            .collect();
        if files.len() > MAX_FILES_LISTED {
            listed.push("and more");
        }
        let noun = if files.len() == 1 { "file" } else { "files" };
        format!(
            "{} {noun} changed (+{insertions} -{deletions}): {}.",
            files.len(),
            listed.join(", ")
        )
    };
    let tested = match tests {
        Tests::Passed(command) => format!("Tests passed ({command})."),
        Tests::Failed(detail) => format!("Tests failed ({detail})."),
        Tests::NotRun => "No test command ran.".to_owned(),
    };
    let note: String = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let note: String = note.chars().take(SUMMARY_CHARS).collect();
    if note.is_empty() {
        format!("{head} {changed} {tested}")
    } else {
        format!("{head} {changed} {tested} Model note: {note}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(command: &str, failed: bool, result: &str) -> ToolCallDelta {
        ToolCallDelta {
            id: "1".to_owned(),
            name: "run_command".to_owned(),
            arguments: format!("{{\"command\":\"{command}\"}}"),
            result: Some(result.to_owned()),
            failed,
        }
    }

    #[test]
    fn the_last_test_command_decides_the_status() {
        let calls = vec![
            call("cargo test", true, "exit 101: 1 failed"),
            call("ls", false, "a b"),
            call("cargo test -p search", false, "ok"),
        ];
        assert_eq!(
            test_status(&calls),
            Tests::Passed("cargo test -p search".to_owned())
        );
        let calls = vec![call("npm test", true, "exit 1: boom\nmore")];
        assert_eq!(
            test_status(&calls),
            Tests::Failed("npm test: exit 1: boom".to_owned())
        );
        assert_eq!(test_status(&[call("ls", false, "")]), Tests::NotRun);
    }

    #[test]
    fn the_report_names_files_counts_and_tests() {
        let files = vec!["src/search.rs".to_owned(), "tests/search.rs".to_owned()];
        let text = render(
            Ending::Complete,
            &files,
            30,
            4,
            &Tests::Passed("cargo test".to_owned()),
            "Fixed the empty   result path.",
        );
        assert!(text.contains("2 files changed (+30 -4): src/search.rs, tests/search.rs."));
        assert!(text.contains("Tests passed (cargo test)."));
        assert!(text.contains("Model note: Fixed the empty result path."));
        let none = render(Ending::Failed, &[], 0, 0, &Tests::NotRun, "");
        assert_eq!(
            none,
            "The project turn failed. No files changed. No test command ran."
        );
    }

    #[test]
    fn a_long_file_list_is_cut() {
        let files: Vec<String> = (0..9).map(|n| format!("f{n}.rs")).collect();
        let text = render(Ending::Complete, &files, 1, 1, &Tests::NotRun, "");
        assert!(text.contains("9 files changed"));
        assert!(text.contains("and more"));
        assert!(!text.contains("f8.rs"));
    }
}
