//! GitHub Actions run discovery and non-secret CI watch state.
//!
//! All HTTP goes to `api.github.com` with rustls-backed reqwest. The optional
//! PAT is attached only to that host, never to an error string or log line.
//! Parsing, timestamp conversion and state merging are pure and network-free.

use mesa_proto::{CiRun, CiStatus};
use serde_json::Value;

const MAX_RUNS: usize = 10;
const MAX_BODY_BYTES: u64 = 2 * 1024 * 1024;
const BODY_LIMIT_ERROR: &str = "CI response exceeds the 2 MiB body limit";

/// Accept `owner/repo`, a `https://github.com/owner/repo` URL, an optional
/// `.git` suffix and trailing slashes; reject every other shape.
pub fn parse_repository(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let (path, is_url) = match trimmed.strip_prefix("https://github.com/") {
        Some(rest) => (rest, true),
        None if trimmed.contains("://") => return None,
        None => (trimmed, false),
    };
    let path = path.trim_end_matches('/');
    let path = if is_url {
        path.strip_suffix(".git").unwrap_or(path)
    } else {
        path
    };
    let (owner, repo) = path.split_once('/')?;
    if !valid_segment(owner) || !valid_segment(repo) {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

/// GitHub owner and repo names contain only ASCII letters, digits, `-`, `_`
/// and `.`; this also rejects stray query strings and extra path segments.
fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Read the `workflow_runs` array, keeping at most ten well-formed runs.
///
/// A malformed entry is skipped; only an unparseable document or a missing
/// `workflow_runs` array is an error.
pub fn parse_runs(raw: &str) -> Result<Vec<CiRun>, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|err| format!("invalid CI JSON: {err}"))?;
    let array = value
        .get("workflow_runs")
        .and_then(Value::as_array)
        .ok_or_else(|| "CI response has no workflow_runs array".to_owned())?;
    let mut runs = Vec::new();
    for entry in array {
        if let Some(run) = parse_run(entry) {
            runs.push(run);
            if runs.len() == MAX_RUNS {
                break;
            }
        }
    }
    Ok(runs)
}

/// Map one GitHub run object; `None` marks an entry we cannot use.
fn parse_run(value: &Value) -> Option<CiRun> {
    let id = value.get("id")?.as_u64()?.to_string();
    let workflow = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let conclusion = value
        .get("conclusion")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let branch = value
        .get("head_branch")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let html_url = value
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let created_at_ms = value
        .get("created_at")
        .and_then(Value::as_str)
        .map(rfc3339_to_ms)
        .unwrap_or(0);
    Some(CiRun {
        id,
        workflow,
        // GitHub reports a cancelled-in-the-queue or manually-blocked run as
        // `startup_failure` / `action_required` / `timed_out`; all of them
        // mean the commit did not pass.
        failed: matches!(
            conclusion.as_str(),
            "failure" | "timed_out" | "startup_failure" | "action_required"
        ),
        conclusion,
        branch,
        html_url,
        created_at_ms,
    })
}

/// Convert `YYYY-MM-DDTHH:MM:SSZ` (optionally with fractional seconds) to
/// epoch milliseconds using pure integer arithmetic. Malformed input is 0.
pub fn rfc3339_to_ms(raw: &str) -> u64 {
    let bytes = raw.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return 0;
    }
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        decimal(bytes, 0, 4),
        decimal(bytes, 5, 2),
        decimal(bytes, 8, 2),
        decimal(bytes, 11, 2),
        decimal(bytes, 14, 2),
        decimal(bytes, 17, 2),
    ) else {
        return 0;
    };
    if year < 1970
        || month == 0
        || month > 12
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return 0;
    }
    let millis = match bytes[19] {
        b'Z' if bytes.len() == 20 => 0,
        b'.' => match fraction_millis(&bytes[20..]) {
            Some(millis) => millis,
            None => return 0,
        },
        _ => return 0,
    };
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
    seconds.saturating_mul(1_000).saturating_add(millis)
}

/// Read at most nine fractional digits and keep the first three as millis.
fn fraction_millis(rest: &[u8]) -> Option<u64> {
    if rest.len() < 2 || rest.len() > 10 || !rest.ends_with(b"Z") {
        return None;
    }
    let digits = &rest[..rest.len() - 1];
    if digits.iter().any(|byte| !byte.is_ascii_digit()) {
        return None;
    }
    let mut millis = 0_u64;
    let mut scale = 100_u64;
    for byte in digits.iter().take(3) {
        millis += u64::from(*byte - b'0') * scale;
        scale /= 10;
    }
    Some(millis)
}

/// Fixed-width unsigned decimal read from a byte slice.
fn decimal(bytes: &[u8], start: usize, len: usize) -> Option<u64> {
    let slice = bytes.get(start..start + len)?;
    if slice.iter().any(|byte| !byte.is_ascii_digit()) {
        return None;
    }
    let mut value = 0_u64;
    for byte in slice {
        value = value * 10 + u64::from(*byte - b'0');
    }
    Some(value)
}

fn is_leap_year(year: u64) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (year >= 1970).
fn days_from_civil(year: u64, month: u64, day: u64) -> u64 {
    let shifted = year - if month <= 2 { 1 } else { 0 };
    let era = shifted / 400;
    let year_of_era = shifted % 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// GET the ten newest runs. The PAT is added only when non-empty, and no
/// error path can leak it.
pub async fn fetch_runs(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    token: Option<&str>,
) -> Result<Vec<CiRun>, String> {
    let url = format!("https://api.github.com/repos/{owner}/{repo}/actions/runs?per_page=10");
    let mut request = client
        .get(&url)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "Mesa/1.0");
    if let Some(token) = token.filter(|value| !value.is_empty()) {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = request
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("CI request failed with HTTP {}", status.as_u16()));
    }
    let declared = response.content_length().unwrap_or(0);
    if declared > MAX_BODY_BYTES {
        return Err(BODY_LIMIT_ERROR.to_owned());
    }
    let mut response = response;
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if bytes.len() + chunk.len() > MAX_BODY_BYTES as usize {
            return Err(BODY_LIMIT_ERROR.to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&bytes);
    parse_runs(body.as_ref())
}

/// Whether a run has reached a terminal conclusion (GitHub leaves
/// `conclusion` empty/null while queued or in progress).
pub fn is_terminal(run: &CiRun) -> bool {
    !run.conclusion.is_empty()
}

/// Find one run by id in a fetched list.
pub fn find_run<'a>(runs: &'a [CiRun], id: &str) -> Option<&'a CiRun> {
    runs.iter().find(|run| run.id == id)
}

/// A short notification for the newest failed run, only while watching.
/// Deliberately URL-free: notices fit in a single small sheet line.
pub fn watch_notice(status: &CiStatus) -> Option<String> {
    if !status.watching {
        return None;
    }
    let run = status
        .runs
        .iter()
        .filter(|run| run.failed)
        .max_by_key(|run| run.created_at_ms)?;
    let branch = if run.branch.is_empty() {
        "unknown branch"
    } else {
        &run.branch
    };
    let workflow = if run.workflow.is_empty() {
        "workflow"
    } else {
        &run.workflow
    };
    Some(format!("CI failed on {branch}: {workflow} ({})", run.id))
}

/// Fold a fetch result into the published state, preserving `watching`.
pub fn merge_status(
    previous: &CiStatus,
    runs: Vec<CiRun>,
    now_ms: u64,
    error: Option<String>,
) -> CiStatus {
    CiStatus {
        runs,
        last_checked_ms: now_ms,
        watching: previous.watching,
        error: error.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        find_run, is_terminal, merge_status, parse_repository, parse_runs, rfc3339_to_ms,
        watch_notice, CiRun, CiStatus,
    };

    fn run(id: &str, workflow: &str, branch: &str, created_at_ms: u64, failed: bool) -> CiRun {
        CiRun {
            id: id.to_owned(),
            workflow: workflow.to_owned(),
            conclusion: if failed {
                "failure".to_owned()
            } else {
                "success".to_owned()
            },
            branch: branch.to_owned(),
            html_url: format!("https://github.com/o/r/actions/runs/{id}"),
            created_at_ms,
            failed,
        }
    }

    #[test]
    fn parses_repository_forms_and_rejects_others() {
        let valid = [
            ("owner/repo", ("owner", "repo")),
            ("https://github.com/owner/repo", ("owner", "repo")),
            ("https://github.com/owner/repo.git", ("owner", "repo")),
            ("https://github.com/owner/repo/", ("owner", "repo")),
            ("https://github.com/owner/repo.git/", ("owner", "repo")),
        ];
        for (raw, expected) in valid {
            let parsed = parse_repository(raw);
            assert_eq!(
                parsed
                    .as_ref()
                    .map(|(owner, repo)| (owner.as_str(), repo.as_str())),
                Some(expected),
                "{raw}"
            );
        }
        let invalid = [
            "",
            "owner",
            "/repo",
            "owner/",
            "owner/repo/extra",
            "https://github.com/",
            "https://gitlab.com/owner/repo",
            "http://github.com/owner/repo",
            "https://github.com/owner/repo?x=1",
            "git@github.com:owner/repo",
        ];
        for raw in invalid {
            assert_eq!(parse_repository(raw), None, "{raw}");
        }
    }

    const RUNS_JSON: &str = r#"{
        "total_count": 3,
        "workflow_runs": [
            {
                "id": 12345,
                "name": "build",
                "conclusion": "success",
                "head_branch": "main",
                "html_url": "https://github.com/o/r/actions/runs/12345",
                "created_at": "2024-01-02T03:04:05Z"
            },
            {
                "id": 12346,
                "name": "test",
                "conclusion": "failure",
                "head_branch": "main",
                "html_url": "https://github.com/o/r/actions/runs/12346",
                "created_at": "2024-01-02T03:04:05.123456Z"
            },
            {"id": "malformed"}
        ]
    }"#;

    #[test]
    fn parses_success_and_failure_runs() {
        let runs = parse_runs(RUNS_JSON).expect("workflow_runs parsed");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].id, "12345");
        assert_eq!(runs[0].workflow, "build");
        assert_eq!(runs[0].conclusion, "success");
        assert_eq!(runs[0].branch, "main");
        assert!(!runs[0].failed);
        assert_eq!(runs[0].created_at_ms, 1_704_164_645_000);
        assert_eq!(runs[1].id, "12346");
        assert_eq!(runs[1].conclusion, "failure");
        assert!(runs[1].failed);
        assert_eq!(runs[1].created_at_ms, 1_704_164_645_123);
    }

    #[test]
    fn non_success_terminals_count_as_failed() {
        for (id, conclusion, expected) in [
            (1, "failure", true),
            (2, "timed_out", true),
            (3, "startup_failure", true),
            (4, "action_required", true),
            (5, "success", false),
            (6, "cancelled", false),
            (7, "", false),
        ] {
            let json = format!(
                concat!(
                    r#"{{"workflow_runs":[{{"id":{id},"name":"CI","conclusion":"{conclusion}","#,
                    r#""head_branch":"main","html_url":"https://x","#,
                    r#""created_at":"2024-01-02T03:04:05Z"}}]}}"#
                ),
                id = id,
                conclusion = conclusion
            );
            let runs = parse_runs(&json).expect("parses");
            assert_eq!(runs[0].failed, expected, "{conclusion}");
        }
    }

    #[test]
    fn parse_runs_rejects_bad_documents() {
        assert!(parse_runs("not json").is_err());
        assert!(parse_runs(r#"{"total_count": 0}"#).is_err());
        assert!(parse_runs(r#"{"workflow_runs": {}}"#).is_err());
        assert!(parse_runs(r#"{"workflow_runs": []}"#)
            .expect("empty array")
            .is_empty());
    }

    #[test]
    fn converts_rfc3339_timestamps() {
        assert_eq!(rfc3339_to_ms("2024-01-02T03:04:05Z"), 1_704_164_645_000);
        assert_eq!(
            rfc3339_to_ms("2024-01-02T03:04:05.123456Z"),
            1_704_164_645_123
        );
        assert_eq!(rfc3339_to_ms("1970-01-01T00:00:00Z"), 0);
        assert_eq!(rfc3339_to_ms("2024-02-29T00:00:00Z"), 1_709_164_800_000);
        let invalid = [
            "",
            "2024-01-02",
            "2024-13-02T03:04:05Z",
            "2024-01-32T03:04:05Z",
            "2024-01-02 03:04:05Z",
            "2024-01-02T03:04:05",
            "2024-01-02T03:04:05.Z",
            "2024-01-02T03:04:05Zextra",
        ];
        for raw in invalid {
            assert_eq!(rfc3339_to_ms(raw), 0, "{raw}");
        }
    }

    #[test]
    fn terminal_and_find_run_helpers() {
        let mut running = run("1", "build", "main", 100, false);
        running.conclusion.clear();
        let mut done = running.clone();
        done.id = "2".to_owned();
        done.conclusion = "success".to_owned();
        assert!(!is_terminal(&running));
        assert!(is_terminal(&done));
        let runs = vec![running, done];
        assert_eq!(
            find_run(&runs, "2").map(|found| found.id.as_str()),
            Some("2")
        );
        assert_eq!(find_run(&runs, "missing"), None);
    }

    #[test]
    fn notice_describes_newest_failure_only_while_watching() {
        let status = CiStatus {
            runs: vec![
                run("1", "build", "main", 100, false),
                run("2", "test", "dev", 200, true),
                run("3", "build", "main", 300, true),
            ],
            ..Default::default()
        };
        assert_eq!(watch_notice(&status), None);
        let watching = CiStatus {
            watching: true,
            ..status.clone()
        };
        let notice = watch_notice(&watching).expect("failure notice");
        assert_eq!(notice, "CI failed on main: build (3)");
        assert!(!notice.contains("http"));
        let passing = CiStatus {
            watching: true,
            runs: vec![run("1", "build", "main", 100, false)],
            ..Default::default()
        };
        assert_eq!(watch_notice(&passing), None);
    }

    #[test]
    fn merge_status_preserves_watching_and_sets_error() {
        let previous = CiStatus {
            watching: true,
            last_checked_ms: 1,
            error: "old failure".to_owned(),
            ..Default::default()
        };
        let runs = vec![run("7", "build", "main", 42, false)];
        let merged = merge_status(&previous, runs.clone(), 999, None);
        assert!(merged.watching);
        assert_eq!(merged.last_checked_ms, 999);
        assert_eq!(merged.runs, runs);
        assert_eq!(merged.error, "");
        let failed = merge_status(&previous, Vec::new(), 1_000, Some("offline".to_owned()));
        assert!(failed.watching);
        assert_eq!(failed.error, "offline");
        assert!(failed.runs.is_empty());
        let stopped = merge_status(&CiStatus::default(), Vec::new(), 2, None);
        assert!(!stopped.watching);
    }
}
