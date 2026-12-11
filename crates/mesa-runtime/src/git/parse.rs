//! Pure parsers for guest git output. No credential material is handled here.

/// Split the in-band exit marker from a guest command's combined output.
///
/// The Android daemon reaps with `waitpid(-1)`, so git reports its own status
/// by printing `@@MESA_EXIT <code>` as the last line of the script.
pub fn strip_exit_marker(text: &str) -> (String, Option<i32>) {
    let mut lines = Vec::new();
    let mut code = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("@@MESA_EXIT ") {
            if code.is_none() {
                if let Ok(parsed) = value.trim().parse::<i32>() {
                    code = Some(parsed);
                    continue;
                }
            }
        }
        lines.push(line);
    }
    (lines.join("\n").trim().to_owned(), code)
}

/// The most useful non-secret failure line, if any.
pub fn error_detail(text: &str) -> Option<String> {
    text.lines()
        .rev()
        .find(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("fatal:") || trimmed.starts_with("error:")
        })
        .map(|line| line.trim().chars().take(400).collect())
}

/// Branch name from `git status --short --branch`, if present.
pub fn branch(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("## "))
        .map(|line| line.split(['.', ' ']).next().unwrap_or("").to_owned())
        .filter(|name| !name.is_empty())
}

/// Count working-tree changes and untracked entries from `--short` output.
pub fn status_counts(text: &str) -> (usize, usize) {
    let mut changed = 0;
    let mut untracked = 0;
    for line in text.lines() {
        if line.starts_with("## ") || line.len() < 2 {
            continue;
        }
        let flags = line.get(..2).unwrap_or("");
        if flags.contains('?') {
            untracked += 1;
        } else {
            changed += 1;
        }
    }
    (changed, untracked)
}

/// First few lines of `git log --oneline`, newest first.
pub fn recent_commits(text: &str, limit: usize) -> Vec<String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .take(limit)
        .map(|line| line.trim().chars().take(200).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{branch, error_detail, recent_commits, status_counts, strip_exit_marker};

    #[test]
    fn exit_marker_is_removed_and_parsed() {
        let (output, code) = strip_exit_marker("fatal: nope\n@@MESA_EXIT 128\n");
        assert_eq!(output, "fatal: nope");
        assert_eq!(code, Some(128));
        let (output, code) = strip_exit_marker("ok\n");
        assert_eq!(output, "ok");
        assert_eq!(code, None);
    }

    #[test]
    fn status_and_log_are_parsed() {
        let text = "## main...origin/main\n M a.rs\nA  b.rs\n?? c.rs\n";
        assert_eq!(branch(text).as_deref(), Some("main"));
        assert_eq!(status_counts(text), (2, 1));
        // A multi-byte first character is never sliced mid-char.
        assert_eq!(status_counts("ڕx Kurdish.rs\n"), (1, 0));
        assert_eq!(
            recent_commits("abc first\ndef second\n", 1),
            vec!["abc first"]
        );
        assert_eq!(error_detail(text), None);
        assert_eq!(
            error_detail("hint: try later\nfatal: could not read username").as_deref(),
            Some("fatal: could not read username")
        );
    }
}
