//! Closed-loop GitHub CI tools for `mesa-pilot`: trigger/watch Actions runs,
//! create or update releases, and download a run/release APK for install.
//!
//! All HTTP goes to `api.github.com` with the vault GitHub token held only in
//! [`PilotService`] memory. The token is attached only to API-host requests;
//! the service HTTP client (built by `update::build_update_client`) drops
//! `Authorization` on cross-origin redirects to signed asset/log URLs, and
//! asset downloads additionally attach it only to `api.github.com` URLs.
//! Every string leaving this module passes through [`redact_token`].

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mesa_core::now_ms;
use mesa_proto::CiRun;
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use zip::ZipArchive;

use super::apps;
use super::mcp::{tool, ToolSpec};
use super::rish::CANCELLED;
use super::{PilotCall, PilotService};
use crate::ci;
use crate::github::{self, GITHUB_API};
use crate::provider::tools::ToolWorkspace;

/// Compact, deterministic environment contract injected into API workspace
/// prompts and synced as the built-in `mesa-pilot-workflow` skill. Kept
/// short (<= 900 chars) so it stays cheap on cacheable prompt prefixes.
pub const PILOT_CONTRACT: &str = "Mesa environment contract:\n\
    1. Never install a JDK/Android SDK in the Linux guest. Commit/push/tag; APKs via \
    GitHub Actions only (git/gh pre-auth if connected).\n\
    2. ci_trigger_or_watch (after a push pass sha=HEAD), ci_create_release, \
    ci_download_and_install_apk/install_apk \
    (/workspace/... ok). On INSTALL_FAILED_UPDATE_INCOMPATIBLE retry \
    replace_on_signature_mismatch=true or uninstall_app; protected packages are refused.\n\
    3. ui_snapshot (static), high_res screenshot (still), capture_burst \
    fps=4/layout=individual (motion), watch_logs; return_to_mesa() when done. \
    Never launch players for video — Mesa extracts keyframes.\n\
    4. Prefer tap(ref_id or text); screenshot x/y need from_screenshot=true or \
    grid=true. Batch steps with run_actions, curves via draw_path (shape \
    objects like {\"circle\":{\"cx\":..,\"cy\":..,\"r\":..}} avoid typing points); \
    verify via snapshot_after/screenshot_after (and verify_after=\"diff\" for a \
    text-only did-it-change check); wait_for_stable after animations. Close \
    popovers with press_key BACK, not by tapping content.";

/// How often `ci_trigger_or_watch` polls the runs list.
pub const WATCH_POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Total watch budget for one `ci_trigger_or_watch` call.
pub const WATCH_TIMEOUT: Duration = Duration::from_secs(25 * 60);
/// Default asset filter for `ci_download_and_install_apk`.
pub const DEFAULT_ASSET_PATTERN: &str = "*arm64*.apk";
/// Failed-job log lines returned to the agent.
const LOG_TAIL_LINES: usize = 120;
/// Byte ceiling for the returned log tail (head+tail bounded).
const LOG_TAIL_BYTES: usize = 6 * 1024;
/// Rolling in-memory window kept while streaming a job log.
const LOG_WINDOW_BYTES: usize = 256 * 1024;
/// Hard stop on one streamed job log, in bytes.
const LOG_STREAM_CAP_BYTES: u64 = 64 * 1024 * 1024;
/// Ceiling on one GitHub JSON response body.
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
/// Slack applied when matching a freshly dispatched run by creation time.
const DISPATCH_SLACK_MS: u64 = 5_000;
/// How long a SHA-targeted watch waits for GitHub to create the run.
const RUN_APPEAR_TIMEOUT: Duration = Duration::from_secs(180);

/// Which run `watch_loop` follows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WatchTarget {
    /// Branch/tag filter for the runs list.
    branch: Option<String>,
    /// Commit filter (`head_sha=`) for the runs list.
    head_sha: Option<String>,
    /// Exact run id, once known.
    run_id: Option<String>,
    /// Dispatch time: only runs created at/after it qualify.
    dispatched_after_ms: Option<u64>,
}

impl WatchTarget {
    /// Whether an empty runs list means "not created yet" (keep waiting)
    /// rather than "nothing to watch" (fail fast).
    fn expects_new_run(&self) -> bool {
        self.dispatched_after_ms.is_some() || self.head_sha.is_some() || self.run_id.is_some()
    }
}

/// True for a full 40-character hexadecimal commit id (the runs API
/// `head_sha` filter matches full SHAs only).
pub fn is_commit_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Resolve `HEAD` of a non-bare git directory to its full commit SHA
/// (detached HEAD, loose ref, then `packed-refs`).
pub fn head_sha_from_git_dir(git_dir: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    let Some(reference) = head.strip_prefix("ref:").map(str::trim) else {
        return is_commit_sha(head).then(|| head.to_owned());
    };
    if let Ok(loose) = fs::read_to_string(git_dir.join(reference)) {
        let loose = loose.trim();
        if is_commit_sha(loose) {
            return Some(loose.to_owned());
        }
    }
    let packed = fs::read_to_string(git_dir.join("packed-refs")).ok()?;
    packed.lines().find_map(|line| {
        let (sha, name) = line.split_once(' ')?;
        (name.trim() == reference && is_commit_sha(sha)).then(|| sha.to_owned())
    })
}

/// `HEAD` SHA of the active guest workspace project, when readable.
fn workspace_head_sha(workspace: &ToolWorkspace) -> Option<String> {
    let root = workspace.root_path.trim().trim_matches('/');
    head_sha_from_git_dir(&workspace.workspace.join(root).join(".git"))
}

/// Replace every occurrence of a non-empty token with `***`.
pub fn redact_token(text: &str, token: &str) -> String {
    if token.is_empty() {
        text.to_owned()
    } else {
        text.replace(token, "***")
    }
}

/// Whether `value` is a numeric GitHub run id (all ASCII digits).
pub fn is_run_id(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Case-insensitive glob match with `*` and `?` against the whole name.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().map(|ch| ch.to_ascii_lowercase()).collect();
    let name: Vec<char> = name.chars().map(|ch| ch.to_ascii_lowercase()).collect();
    glob_match_slice(&pattern, &name)
}

/// Iterative glob match with single-star backtracking.
fn glob_match_slice(pattern: &[char], name: &[char]) -> bool {
    let (mut pi, mut ni) = (0_usize, 0_usize);
    let (mut star_at, mut star_name) = (None::<usize>, 0_usize);
    while ni < name.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == name[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star_at = Some(pi);
            star_name = ni;
            pi += 1;
        } else if let Some(star) = star_at {
            pi = star + 1;
            star_name += 1;
            ni = star_name;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// First release asset whose name matches `pattern`, as `(name, api_url)`.
pub fn pick_asset(asset_json: &Value, pattern: &str) -> Option<(String, String)> {
    let assets = asset_json.get("assets")?.as_array()?;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !glob_match(pattern, name) {
            continue;
        }
        let url = asset
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.trim().is_empty())
            .or_else(|| asset.get("browser_download_url").and_then(Value::as_str))
            .filter(|url| !url.trim().is_empty())?;
        return Some((name.to_owned(), url.to_owned()));
    }
    None
}

/// Bounded comma list of asset names for error messages.
fn asset_names(asset_json: &Value) -> String {
    let Some(assets) = asset_json.get("assets").and_then(Value::as_array) else {
        return "(none)".to_owned();
    };
    let names: Vec<&str> = assets
        .iter()
        .filter_map(|asset| asset.get("name").and_then(Value::as_str))
        .take(8)
        .collect();
    if names.is_empty() {
        "(none)".to_owned()
    } else {
        names.join(", ")
    }
}

/// Create-vs-update decision for a release upsert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseAction {
    /// No release exists for the tag yet: POST a new one.
    Create,
    /// A release with this id exists: PATCH it.
    Update(u64),
}

/// Decide the upsert verb from the existing release id, if any.
pub fn release_action(existing_id: Option<u64>) -> ReleaseAction {
    match existing_id {
        Some(id) => ReleaseAction::Update(id),
        None => ReleaseAction::Create,
    }
}

/// First failed job id in an Actions jobs document, if any.
pub fn failed_job_id(jobs_json: &Value) -> Option<u64> {
    let jobs = jobs_json.get("jobs")?.as_array()?;
    for job in jobs {
        if job.get("conclusion").and_then(Value::as_str) == Some("failure") {
            return job.get("id").and_then(Value::as_u64);
        }
    }
    for job in jobs {
        let conclusion = job.get("conclusion").and_then(Value::as_str);
        if conclusion.is_some_and(|value| value != "success") {
            return job.get("id").and_then(Value::as_u64);
        }
    }
    None
}

/// Artifact name fragments that never hold the installable APK zip
/// (lockfiles, rootfs/vroot images, SBOMs and job logs).
const ARTIFACT_EXCLUDED: [&str; 7] = [
    "cargo-lock",
    "vroot",
    "proot",
    "rootfs",
    "lock",
    "sbom",
    "logs",
];

/// Whether an artifact name is a known non-APK artifact type.
fn artifact_is_excluded(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ARTIFACT_EXCLUDED.iter().any(|bad| lower.contains(bad))
}

/// Ranking tier for one artifact name: `3` for a glob match with
/// `asset_pattern`, else `2` for an `apk` name, else `1` for an `arm64`
/// name, else `0`.
fn artifact_score(name: &str, asset_pattern: Option<&str>) -> u8 {
    if asset_pattern.is_some_and(|pattern| glob_match(pattern, name)) {
        3
    } else if name.to_ascii_lowercase().contains("apk") {
        2
    } else if name.to_ascii_lowercase().contains("arm64") {
        1
    } else {
        0
    }
}

/// Every usable artifact id of a run, best first.
///
/// Expired artifacts and known non-APK artifacts (`cargo-lock`, `vroot`,
/// rootfs, lockfiles, SBOMs, logs) are skipped; the rest sort by
/// [`artifact_score`] descending, then by API order, so the caller can
/// walk the list until a zip actually contains a matching `.apk`.
pub fn rank_artifact_ids(artifacts_json: &Value, asset_pattern: Option<&str>) -> Vec<u64> {
    let Some(artifacts) = artifacts_json.get("artifacts").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut ranked: Vec<(u8, usize, u64)> = Vec::new();
    for (index, artifact) in artifacts.iter().enumerate() {
        if artifact.get("expired").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = artifact.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let name = artifact.get("name").and_then(Value::as_str).unwrap_or("");
        if artifact_is_excluded(name) {
            continue;
        }
        ranked.push((artifact_score(name, asset_pattern), index, id));
    }
    ranked.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    ranked.into_iter().map(|(_, _, id)| id).collect()
}

/// Keep the last `max_lines` lines of `text`, head+tail bounded to
/// `max_bytes` with a truncation marker when the tail still overflows.
pub fn bounded_log_tail(text: &str, max_lines: usize, max_bytes: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let tail = lines[start..].join("\n");
    if tail.len() <= max_bytes {
        return tail;
    }
    const MARKER: &str = "\n…[truncated]…\n";
    let budget = max_bytes.saturating_sub(MARKER.len());
    let head = floor_boundary(&tail, budget / 2);
    let tail_start = tail_start_at(&tail, budget - head);
    format!("{}{MARKER}{}", &tail[..head], &tail[tail_start..])
}

/// Largest char boundary at or below `at`.
fn floor_boundary(text: &str, mut at: usize) -> usize {
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// First char boundary at or after `len - tail_len`.
fn tail_start_at(text: &str, tail_len: usize) -> usize {
    let mut at = text.len().saturating_sub(tail_len);
    while at < text.len() && !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// Extract the `origin` url from `.git/config` text, normalized to https.
pub fn origin_from_git_config(text: &str) -> Option<String> {
    let mut in_origin = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_origin = trimmed == "[remote \"origin\"]";
            continue;
        }
        if in_origin {
            if let Some((key, value)) = trimmed.split_once('=') {
                if key.trim() == "url" {
                    return normalize_remote_url(value.trim());
                }
            }
        }
    }
    None
}

/// Map an scp-style or `ssh://` GitHub remote onto its https form.
fn normalize_remote_url(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if let Some(rest) = url.strip_prefix("git@github.com:") {
        return Some(format!("https://github.com/{rest}"));
    }
    if let Some(rest) = url.strip_prefix("ssh://git@github.com/") {
        return Some(format!("https://github.com/{rest}"));
    }
    Some(url.to_owned())
}

/// Percent-encode one URL path segment (leaves unreserved bytes alone).
fn path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Optional non-blank string argument.
fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Required string argument.
fn req_str(args: &Value, key: &str) -> Result<String, String> {
    opt_str(args, key).ok_or_else(|| format!("missing required string argument: {key}"))
}

/// Optional boolean argument.
fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

/// CI tool contracts, in registration order.
pub fn ci_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "ci_trigger_or_watch",
            "Dispatch a GitHub Actions workflow (when workflow is given) and watch \
             the run to completion, or watch an existing run. After a push, pass \
             sha (git rev-parse HEAD) so the run for THAT commit is watched — it \
             waits up to 3 minutes for the run to appear instead of reporting a \
             stale older run; without sha it uses the active project's HEAD when \
             readable. On failure it returns the failed job log tail. The repo \
             defaults to the active project's origin remote. Polls every 10s for \
             up to 25 minutes and is cancellable with the pilot Stop button.",
            json!({
                "repo": {
                    "type": "string",
                    "description": "Optional owner/repo or GitHub URL; defaults to the active project origin.",
                },
                "branch_or_tag": {
                    "type": "string",
                    "description": "Branch or tag ref to dispatch on / filter runs by.",
                },
                "workflow": {
                    "type": "string",
                    "description": "Workflow file name or id, e.g. ci.yml. Omit to only watch.",
                },
                "sha": {
                    "type": "string",
                    "description": "Full 40-hex commit SHA whose run to watch (git rev-parse HEAD).",
                },
                "run_id": {
                    "type": "string",
                    "description": "Numeric Actions run id to watch directly.",
                },
            }),
            &[],
        ),
        tool(
            "ci_create_release",
            "Create a GitHub Release for a tag, or update title/notes/prerelease when \
             the release already exists. Returns the release HTML URL.",
            json!({
                "tag": {"type": "string", "description": "Tag name, e.g. v5.1.0."},
                "title": {"type": "string", "description": "Optional release title (defaults to the tag)."},
                "notes": {"type": "string", "description": "Optional release notes body."},
                "prerelease": {"type": "boolean", "description": "Mark as prerelease (default false)."},
                "repo": {
                    "type": "string",
                    "description": "Optional owner/repo or GitHub URL; defaults to the active project origin.",
                },
            }),
            &["tag"],
        ),
        tool(
            "ci_download_and_install_apk",
            "Download the APK from a GitHub Actions run (numeric run id: first \
             artifact zip entry matching asset_pattern) or a release (tag: matching \
             release asset) into /workspace/.mesa/apks/ and install it immediately \
             over Shizuku stdin. Returns the install output with version info.",
            json!({
                "run_id_or_tag": {
                    "type": "string",
                    "description": "Numeric Actions run id, or a release tag such as v5.1.0.",
                },
                "asset_pattern": {
                    "type": "string",
                    "description": "Glob for the APK file name (default *arm64*.apk).",
                },
                "repo": {
                    "type": "string",
                    "description": "Optional owner/repo or GitHub URL; defaults to the active project origin.",
                },
                "package": {
                    "type": "string",
                    "description": "Optional Android package name used to verify the installed version.",
                },
                "replace_on_signature_mismatch": {
                    "type": "boolean",
                    "description": "When true and the install fails with INSTALL_FAILED_UPDATE_INCOMPATIBLE, uninstall the conflicting package and retry once. Protected packages are refused even when true.",
                },
            }),
            &["run_id_or_tag"],
        ),
    ]
}

/// Host directory APKs are downloaded into (`/workspace/.mesa/apks` guest-side).
pub fn apk_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("workspace").join(".mesa").join("apks")
}

/// Final path component of an archive/asset name, when safe to use as a file.
fn safe_file_name(name: &str) -> Option<String> {
    let tail = name.rsplit('/').next()?.trim();
    if tail.is_empty()
        || tail == "."
        || tail == ".."
        || tail.contains('\\')
        || tail.chars().any(|ch| ch.is_control())
    {
        return None;
    }
    Some(tail.to_owned())
}

/// Resolve `(owner, repo)`: explicit arg, then the service default (the
/// active project's origin, pushed by the session), then the guest
/// workspace `.git/config` origin.
fn resolve_repo(
    service: &PilotService,
    workspace: Option<&ToolWorkspace>,
    explicit: Option<&str>,
) -> Result<(String, String), String> {
    if let Some(raw) = explicit {
        return ci::parse_repository(raw)
            .ok_or_else(|| format!("invalid repo '{raw}': use owner/repo or a GitHub URL"));
    }
    let default = service.default_repo();
    if !default.trim().is_empty() {
        if let Some(parsed) = ci::parse_repository(&default) {
            return Ok(parsed);
        }
    }
    if let Some(workspace) = workspace {
        if let Some(parsed) = workspace_origin(workspace) {
            return Ok(parsed);
        }
    }
    Err(
        "no GitHub repository: pass repo=\"owner/repo\" or open a project with a \
         GitHub origin remote"
            .to_owned(),
    )
}

/// Origin remote of the guest workspace project, from its `.git/config`.
fn workspace_origin(workspace: &ToolWorkspace) -> Option<(String, String)> {
    let root = workspace.root_path.trim().trim_matches('/');
    let config = workspace.workspace.join(root).join(".git").join("config");
    let text = fs::read_to_string(config).ok()?;
    let url = origin_from_git_config(&text)?;
    ci::parse_repository(&url)
}

/// API request builder; the token rides only on `api.github.com` calls.
fn api_request(client: &Client, method: Method, url: &str, token: &str) -> RequestBuilder {
    let mut request = client
        .request(method, url)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "Mesa")
        .header("x-github-api-version", "2022-11-28");
    if !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request
}

/// Read a response body under a byte cap.
async fn read_bounded(mut response: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if bytes.len() + chunk.len() > cap {
            return Err("GitHub response exceeds the size limit".to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// One API request returning `(status, body text)` under the JSON cap.
async fn request_text(
    client: &Client,
    method: Method,
    url: &str,
    token: &str,
) -> Result<(u16, String), String> {
    let response = api_request(client, method, url, token)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status().as_u16();
    let bytes = read_bounded(response, MAX_JSON_BYTES).await?;
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

/// One API request returning `(status, parsed json)`; non-JSON bodies map to
/// `Null` so error formatting can still use the status alone.
async fn request_json(
    client: &Client,
    method: Method,
    url: &str,
    token: &str,
) -> Result<(u16, Value), String> {
    let (status, text) = request_text(client, method, url, token).await?;
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok((status, value))
}

/// `HTTP <code>[: message]`; never contains the token.
fn http_error(status: u16, value: &Value) -> String {
    match value.get("message").and_then(Value::as_str) {
        Some(message) if !message.trim().is_empty() => format!("HTTP {status}: {message}"),
        _ => format!("HTTP {status}"),
    }
}

/// Runs-list URL for one watch target (branch and/or commit filters).
fn runs_url(base: &str, owner: &str, repo: &str, target: &WatchTarget) -> String {
    let mut url = format!("{base}/repos/{owner}/{repo}/actions/runs?per_page=10");
    if let Some(branch) = target.branch.as_deref() {
        url.push_str(&format!("&branch={}", path_segment(branch)));
    }
    if let Some(sha) = target.head_sha.as_deref() {
        url.push_str(&format!("&head_sha={}", path_segment(sha)));
    }
    url
}

/// Fetch the newest runs matching the target's branch/commit filters.
async fn fetch_runs_page(client: &Client, url: &str, token: &str) -> Result<Vec<CiRun>, String> {
    let (status, text) = request_text(client, Method::GET, url, token).await?;
    if !(200..300).contains(&status) {
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        return Err(http_error(status, &value));
    }
    ci::parse_runs(&text)
}

/// Pick the run to watch: by id, else the newest run at/after dispatch time
/// (with slack for second-precision GitHub timestamps), else the newest run.
fn pick_target_run(runs: &[CiRun], target: &WatchTarget) -> Option<CiRun> {
    if let Some(id) = target.run_id.as_deref() {
        return ci::find_run(runs, id).cloned();
    }
    if let Some(after) = target.dispatched_after_ms {
        let floor = after.saturating_sub(DISPATCH_SLACK_MS);
        return runs
            .iter()
            .filter(|run| run.created_at_ms >= floor)
            .max_by_key(|run| run.created_at_ms)
            .cloned();
    }
    runs.first().cloned()
}

/// Poll the runs list until the target run reaches a conclusion, the call is
/// cancelled, or `timeout` passes. A commit/dispatch target that never
/// shows up within [`RUN_APPEAR_TIMEOUT`] fails early with a clear error.
#[allow(clippy::too_many_arguments)]
async fn watch_loop(
    client: &Client,
    base: &str,
    owner: &str,
    repo: &str,
    token: &str,
    call: &PilotCall,
    mut target: WatchTarget,
    poll_interval: Duration,
    timeout: Duration,
) -> Result<CiRun, String> {
    let started = Instant::now();
    let deadline = started + timeout;
    let appear_deadline = started + RUN_APPEAR_TIMEOUT.min(timeout);
    let url = runs_url(base, owner, repo, &target);
    let mut seen = false;
    // Assigned on every loop path below before the deadline check reads it.
    let mut last: String;
    loop {
        if call.is_cancelled() {
            return Err(CANCELLED.to_owned());
        }
        let runs = fetch_runs_page(client, &url, token).await?;
        if let Some(run) = pick_target_run(&runs, &target) {
            seen = true;
            target.run_id = Some(run.id.clone());
            last = if run.conclusion.is_empty() {
                "in progress".to_owned()
            } else {
                run.conclusion.clone()
            };
            if ci::is_terminal(&run) {
                return Ok(run);
            }
        } else if !target.expects_new_run() {
            // Watch-only mode against a repo/branch with no runs at all:
            // waiting 25 minutes cannot change the answer.
            return Err("no CI runs found to watch".to_owned());
        } else if Instant::now() >= appear_deadline && !seen {
            return Err(format!(
                "no CI run appeared within {}s for {}; check the push reached GitHub \
                 and that a workflow triggers on it",
                RUN_APPEAR_TIMEOUT.min(timeout).as_secs(),
                describe_target(&target)
            ));
        } else {
            last = "no runs visible yet".to_owned();
        }
        if Instant::now() >= deadline {
            let watched = target.run_id.as_deref().unwrap_or("unknown");
            return Err(format!(
                "timed out after {}s waiting for CI run {watched} (last status: {last})",
                timeout.as_secs()
            ));
        }
        tokio::select! {
            biased;
            _ = call.token.cancelled() => return Err(CANCELLED.to_owned()),
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

/// Human description of what a watch was waiting for.
fn describe_target(target: &WatchTarget) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(sha) = target.head_sha.as_deref() {
        parts.push(format!("commit {}", &sha[..sha.len().min(12)]));
    }
    if let Some(branch) = target.branch.as_deref() {
        parts.push(format!("ref {branch}"));
    }
    if let Some(id) = target.run_id.as_deref() {
        parts.push(format!("run {id}"));
    }
    if parts.is_empty() {
        "the dispatched workflow".to_owned()
    } else {
        parts.join(", ")
    }
}

/// The repository default branch, for dispatching without an explicit ref.
async fn repo_default_branch(
    client: &Client,
    base: &str,
    owner: &str,
    repo: &str,
    token: &str,
) -> Result<String, String> {
    let url = format!("{base}/repos/{owner}/{repo}");
    let (status, value) = request_json(client, Method::GET, &url, token).await?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &value));
    }
    Ok(value
        .get("default_branch")
        .and_then(Value::as_str)
        .filter(|branch| !branch.trim().is_empty())
        .unwrap_or("main")
        .to_owned())
}

/// Dispatch one workflow run at `ref_name`; GitHub answers 204 with no body.
async fn dispatch_workflow(
    client: &Client,
    base: &str,
    owner: &str,
    repo: &str,
    token: &str,
    workflow: &str,
    ref_name: &str,
) -> Result<(), String> {
    let url = format!(
        "{base}/repos/{owner}/{repo}/actions/workflows/{}/dispatches",
        path_segment(workflow)
    );
    let response = api_request(client, Method::POST, &url, token)
        .json(&json!({ "ref": ref_name }))
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(());
    }
    let bytes = read_bounded(response, MAX_JSON_BYTES)
        .await
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let value = serde_json::from_str(text.as_ref()).unwrap_or(Value::Null);
    Err(http_error(status, &value))
}

/// Stream a job log, keeping only the rolling tail window in memory.
async fn read_tail_text(
    response: &mut reqwest::Response,
    call: &PilotCall,
) -> Result<String, String> {
    let mut window: Vec<u8> = Vec::new();
    let mut total = 0_u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if call.is_cancelled() {
            return Err(CANCELLED.to_owned());
        }
        total = total.saturating_add(chunk.len() as u64);
        if total > LOG_STREAM_CAP_BYTES {
            break;
        }
        window.extend_from_slice(&chunk);
        if window.len() > LOG_WINDOW_BYTES {
            let excess = window.len() - LOG_WINDOW_BYTES;
            window.drain(..excess);
        }
    }
    Ok(String::from_utf8_lossy(&window).into_owned())
}

/// Last-lines tail of the first failed job's log for one run.
async fn failed_job_log_tail(
    client: &Client,
    base: &str,
    owner: &str,
    repo: &str,
    token: &str,
    call: &PilotCall,
    run_id: &str,
) -> Result<String, String> {
    let jobs_url = format!("{base}/repos/{owner}/{repo}/actions/runs/{run_id}/jobs?per_page=100");
    let (status, value) = request_json(client, Method::GET, &jobs_url, token).await?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &value));
    }
    let job_id = failed_job_id(&value).ok_or_else(|| "no failed job found".to_owned())?;
    let logs_url = format!("{base}/repos/{owner}/{repo}/actions/jobs/{job_id}/logs");
    // The logs endpoint answers 302 to a signed blob URL; it rejects an
    // `Accept: text/plain` request with HTTP 415, so use the regular API
    // media type (the redirect target ignores it and the client drops
    // `Authorization` on the cross-origin hop).
    let mut response = api_request(client, Method::GET, &logs_url, token)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let text = read_tail_text(&mut response, call).await?;
    Ok(bounded_log_tail(&text, LOG_TAIL_LINES, LOG_TAIL_BYTES))
}

/// `ci_trigger_or_watch`: dispatch (when a workflow is given) then watch.
pub async fn trigger_or_watch(
    service: &PilotService,
    workspace: Option<&ToolWorkspace>,
    args: &Value,
    call: &PilotCall,
) -> Result<String, String> {
    let token = service.github_token();
    let result = trigger_or_watch_inner(service, workspace, args, call, &token).await;
    redact_result(result, &token)
}

/// Redact the token from a finished tool result or error.
fn redact_result(result: Result<String, String>, token: &str) -> Result<String, String> {
    match result {
        Ok(text) => Ok(redact_token(&text, token)),
        Err(err) => Err(redact_token(&err, token)),
    }
}

/// Build the watch target from `branch_or_tag` / `sha` / `run_id`, falling
/// back to the active workspace `HEAD` so a fresh push never resolves to a
/// stale older run. An explicit `branch_or_tag` without `sha` keeps the
/// plain "newest run on that ref" behaviour.
fn watch_target_from_args(
    args: &Value,
    workspace: Option<&ToolWorkspace>,
) -> Result<WatchTarget, String> {
    let branch = opt_str(args, "branch_or_tag");
    let run_id = opt_str(args, "run_id");
    if let Some(id) = run_id.as_deref() {
        if !is_run_id(id) {
            return Err(format!(
                "invalid run_id '{id}': expected a numeric Actions run id"
            ));
        }
    }
    let head_sha = match opt_str(args, "sha") {
        Some(sha) if is_commit_sha(&sha) => Some(sha.to_ascii_lowercase()),
        Some(sha) => {
            return Err(format!(
                "invalid sha '{sha}': pass the full 40-hex commit (git rev-parse HEAD)"
            ));
        }
        None if branch.is_none() && run_id.is_none() => workspace.and_then(workspace_head_sha),
        None => None,
    };
    Ok(WatchTarget {
        branch,
        head_sha,
        run_id,
        dispatched_after_ms: None,
    })
}

/// `ci_trigger_or_watch` with the token already read once.
async fn trigger_or_watch_inner(
    service: &PilotService,
    workspace: Option<&ToolWorkspace>,
    args: &Value,
    call: &PilotCall,
    token: &str,
) -> Result<String, String> {
    let (owner, repo) = resolve_repo(service, workspace, opt_str(args, "repo").as_deref())?;
    let client = service.http_client();
    let mut target = watch_target_from_args(args, workspace)?;
    if let Some(workflow) = opt_str(args, "workflow") {
        if token.is_empty() {
            return Err("connect GitHub (git_pat) before dispatching workflows".to_owned());
        }
        let ref_name = match target.branch.clone() {
            Some(value) => value,
            None => repo_default_branch(client, GITHUB_API, &owner, &repo, token).await?,
        };
        let dispatched_at = now_ms();
        dispatch_workflow(
            client, GITHUB_API, &owner, &repo, token, &workflow, &ref_name,
        )
        .await?;
        // A dispatch runs on the ref tip, not necessarily the local HEAD.
        target.head_sha = None;
        target.dispatched_after_ms = Some(dispatched_at);
        target.branch = Some(ref_name);
    }
    let run = watch_loop(
        client,
        GITHUB_API,
        &owner,
        &repo,
        token,
        call,
        target,
        WATCH_POLL_INTERVAL,
        WATCH_TIMEOUT,
    )
    .await?;
    let whereabouts = format!(
        "run {} ({}) on {}: {}",
        run.id, run.workflow, run.branch, run.html_url
    );
    if run.conclusion == "success" {
        return Ok(format!("CI {whereabouts} succeeded"));
    }
    let logs = failed_job_log_tail(client, GITHUB_API, &owner, &repo, token, call, &run.id)
        .await
        .unwrap_or_else(|err| format!("(failed job logs unavailable: {err})"));
    Err(format!(
        "CI {whereabouts} concluded {}\n{logs}",
        run.conclusion
    ))
}

/// Release by tag: `Some(json)` when it exists, `None` on 404.
async fn get_release_by_tag(
    client: &Client,
    base: &str,
    owner: &str,
    repo: &str,
    token: &str,
    tag: &str,
) -> Result<Option<Value>, String> {
    let url = format!(
        "{base}/repos/{owner}/{repo}/releases/tags/{}",
        path_segment(tag)
    );
    let (status, value) = request_json(client, Method::GET, &url, token).await?;
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(http_error(status, &value));
    }
    Ok(Some(value))
}

/// `ci_create_release`: upsert a release and return its HTML URL.
pub async fn create_release(
    service: &PilotService,
    workspace: Option<&ToolWorkspace>,
    args: &Value,
) -> Result<String, String> {
    let token = service.github_token();
    let result = create_release_inner(service, workspace, args, &token).await;
    match result {
        Ok(text) => Ok(redact_token(&text, &token)),
        Err(err) => Err(redact_token(&err, &token)),
    }
}

/// `ci_create_release` with the token already read once.
async fn create_release_inner(
    service: &PilotService,
    workspace: Option<&ToolWorkspace>,
    args: &Value,
    token: &str,
) -> Result<String, String> {
    let (owner, repo) = resolve_repo(service, workspace, opt_str(args, "repo").as_deref())?;
    if token.is_empty() {
        return Err("connect GitHub (git_pat) before managing releases".to_owned());
    }
    let tag = req_str(args, "tag")?;
    if tag.chars().any(|ch| ch.is_whitespace() || ch.is_control()) || tag.len() > 256 {
        return Err(format!("invalid tag: {tag}"));
    }
    let client = service.http_client();
    let existing = get_release_by_tag(client, GITHUB_API, &owner, &repo, token, &tag).await?;
    let title = opt_str(args, "title");
    let notes = opt_str(args, "notes");
    let prerelease = opt_bool(args, "prerelease");
    let (action, value) = match release_action(existing.as_ref().and_then(github::parse_release_id))
    {
        ReleaseAction::Update(id) => {
            let mut body = json!({ "tag_name": tag.clone() });
            if let Some(title) = &title {
                body["name"] = json!(title);
            }
            if let Some(notes) = &notes {
                body["body"] = json!(notes);
            }
            if let Some(prerelease) = prerelease {
                body["prerelease"] = json!(prerelease);
            }
            let url = format!("{GITHUB_API}/repos/{owner}/{repo}/releases/{id}");
            let (status, value) =
                request_json_with_body(client, Method::PATCH, &url, token, body).await?;
            if !(200..300).contains(&status) {
                return Err(http_error(status, &value));
            }
            ("updated", value)
        }
        ReleaseAction::Create => {
            let body = json!({
                "tag_name": tag.clone(),
                "name": title.clone().unwrap_or_else(|| tag.clone()),
                "body": notes.clone().unwrap_or_default(),
                "prerelease": prerelease.unwrap_or(false),
            });
            let url = format!("{GITHUB_API}/repos/{owner}/{repo}/releases");
            let (status, value) =
                request_json_with_body(client, Method::POST, &url, token, body).await?;
            if !(200..300).contains(&status) {
                return Err(http_error(status, &value));
            }
            ("created", value)
        }
    };
    let html_url = github::parse_release_html_url(&value)
        .unwrap_or_else(|| format!("https://github.com/{owner}/{repo}/releases/tag/{tag}"));
    Ok(format!("release {tag} {action}: {html_url}"))
}

/// One JSON API request carrying a body (POST/PATCH release upserts).
async fn request_json_with_body(
    client: &Client,
    method: Method,
    url: &str,
    token: &str,
    body: Value,
) -> Result<(u16, Value), String> {
    let response = api_request(client, method, url, token)
        .json(&body)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status().as_u16();
    let bytes = read_bounded(response, MAX_JSON_BYTES).await?;
    let text = String::from_utf8_lossy(&bytes);
    let value = serde_json::from_str(text.as_ref()).unwrap_or(Value::Null);
    Ok((status, value))
}

/// What GitHub is asked for. It gives the file of a release only for `octet-stream`, and
/// refuses the files of a build with 415 when they are asked for in that way.
fn accept_for(url: &str) -> &'static str {
    if url.contains("/actions/artifacts/") {
        "application/vnd.github+json"
    } else {
        "application/octet-stream"
    }
}

/// Stream a download to `<dest>.part`, enforcing the APK size cap and the
/// call token, then rename it into place. The token is attached only when
/// the URL is on `api.github.com`; the client redirect policy strips it on
/// the cross-origin hop to the signed asset URL.
async fn download_to_file(
    client: &Client,
    url: &str,
    token: &str,
    dest: &Path,
    call: &PilotCall,
) -> Result<u64, String> {
    let mut request = client
        .get(url)
        .header("accept", accept_for(url))
        .header("user-agent", "Mesa");
    let api_asset = url.starts_with("https://api.github.com/");
    if api_asset && !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let mut response = request
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|err| err.to_string())?;
    let mut done = 0_u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if call.is_cancelled() {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(CANCELLED.to_owned());
        }
        done = done.saturating_add(chunk.len() as u64);
        if done > apps::MAX_APK_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err("download exceeds the 512 MiB mesa-pilot limit".to_owned());
        }
        file.write_all(&chunk)
            .await
            .map_err(|err| err.to_string())?;
    }
    file.flush().await.map_err(|err| err.to_string())?;
    drop(file);
    tokio::fs::rename(&part, dest)
        .await
        .map_err(|err| err.to_string())?;
    Ok(done)
}

/// Extract the first zip entry whose file name matches `pattern` into
/// `dest_dir`, returning the written APK path.
fn extract_apk_from_zip(
    zip_path: &Path,
    pattern: &str,
    dest_dir: &Path,
) -> Result<PathBuf, String> {
    let file = fs::File::open(zip_path)
        .map_err(|err| format!("cannot open artifact zip {}: {err}", zip_path.display()))?;
    let mut archive =
        ZipArchive::new(file).map_err(|err| format!("invalid artifact zip: {err}"))?;
    let mut picked: Option<usize> = None;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|err| format!("cannot read artifact entry: {err}"))?;
        let raw_name = entry.name().to_owned();
        let is_dir = entry.is_dir();
        drop(entry);
        if is_dir {
            continue;
        }
        let base = raw_name.rsplit('/').next().unwrap_or("");
        if glob_match(pattern, base) {
            picked = Some(index);
            break;
        }
    }
    let index = picked.ok_or_else(|| format!("no APK matching '{pattern}' in the artifact zip"))?;
    let mut entry = archive
        .by_index(index)
        .map_err(|err| format!("cannot read artifact entry: {err}"))?;
    let raw_name = entry.name().to_owned();
    let base = raw_name.rsplit('/').next().unwrap_or("");
    let file_name =
        safe_file_name(base).ok_or_else(|| format!("unsafe APK entry name: {raw_name}"))?;
    let dest = dest_dir.join(&file_name);
    let mut out =
        fs::File::create(&dest).map_err(|err| format!("cannot write {}: {err}", dest.display()))?;
    std::io::copy(&mut entry.by_ref().take(apps::MAX_APK_BYTES), &mut out)
        .map_err(|err| format!("cannot extract {file_name}: {err}"))?;
    Ok(dest)
}

/// Download one run artifact zip and extract the matching APK from it.
#[allow(clippy::too_many_arguments)]
async fn download_one_run_artifact(
    service: &PilotService,
    owner: &str,
    repo: &str,
    token: &str,
    artifact_id: u64,
    pattern: &str,
    dir: &Path,
    call: &PilotCall,
) -> Result<PathBuf, String> {
    let client = service.http_client();
    let zip_url = format!("{GITHUB_API}/repos/{owner}/{repo}/actions/artifacts/{artifact_id}/zip");
    let zip_path = dir.join(format!(".mesa-artifact-{artifact_id}.zip"));
    download_to_file(client, &zip_url, token, &zip_path, call).await?;
    let (zip_arg, pattern_arg, dir_arg) = (zip_path.clone(), pattern.to_owned(), dir.to_path_buf());
    let extracted =
        tokio::task::spawn_blocking(move || extract_apk_from_zip(&zip_arg, &pattern_arg, &dir_arg))
            .await;
    let _ = tokio::fs::remove_file(&zip_path).await;
    match extracted {
        Ok(result) => result,
        Err(_) => Err("artifact extraction task failed".to_owned()),
    }
}

/// Download a run artifact zip and extract the matching APK.
///
/// Artifacts are walked in [`rank_artifact_ids`] order; a zip with no
/// matching `.apk` moves the search on to the next artifact instead of
/// failing the whole download on the first (possibly non-APK) zip.
#[allow(clippy::too_many_arguments)]
async fn download_run_artifact(
    service: &PilotService,
    owner: &str,
    repo: &str,
    token: &str,
    run_id: &str,
    pattern: &str,
    dir: &Path,
    call: &PilotCall,
) -> Result<PathBuf, String> {
    let client = service.http_client();
    let artifacts_url =
        format!("{GITHUB_API}/repos/{owner}/{repo}/actions/runs/{run_id}/artifacts?per_page=100");
    let (status, value) = request_json(client, Method::GET, &artifacts_url, token).await?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &value));
    }
    let ranked = rank_artifact_ids(&value, Some(pattern));
    if ranked.is_empty() {
        return Err(format!("run {run_id} has no usable artifacts"));
    }
    let mut last_err = format!("no APK matching '{pattern}' in any artifact of run {run_id}");
    for artifact_id in ranked {
        match download_one_run_artifact(
            service,
            owner,
            repo,
            token,
            artifact_id,
            pattern,
            dir,
            call,
        )
        .await
        {
            Ok(path) => return Ok(path),
            Err(err) if err.contains("no APK matching") => last_err = err,
            Err(err) => return Err(err),
        }
    }
    Err(last_err)
}

/// Download one release asset (API `asset.url`, octet-stream) into `dir`.
#[allow(clippy::too_many_arguments)]
async fn download_release_asset(
    service: &PilotService,
    owner: &str,
    repo: &str,
    token: &str,
    tag: &str,
    pattern: &str,
    dir: &Path,
    call: &PilotCall,
) -> Result<PathBuf, String> {
    let client = service.http_client();
    let release = get_release_by_tag(client, GITHUB_API, owner, repo, token, tag).await?;
    let release = release.ok_or_else(|| format!("no release for tag '{tag}' on {owner}/{repo}"))?;
    let (name, url) = pick_asset(&release, pattern).ok_or_else(|| {
        format!(
            "no asset matching '{pattern}' in release {tag}; assets: {}",
            asset_names(&release)
        )
    })?;
    let file_name = safe_file_name(&name).ok_or_else(|| format!("unsafe asset name: {name}"))?;
    let dest = dir.join(file_name);
    download_to_file(client, &url, token, &dest, call).await?;
    Ok(dest)
}

/// `ci_download_and_install_apk` download half: save the APK under
/// `<data_dir>/workspace/.mesa/apks/` and return its host path. The caller
/// installs it through the regular `install_apk` stdin path.
pub async fn download_apk_to_workspace(
    service: &PilotService,
    workspace: Option<&ToolWorkspace>,
    args: &Value,
    call: &PilotCall,
) -> Result<PathBuf, String> {
    let token = service.github_token();
    let result = download_apk_inner(service, workspace, args, call, &token).await;
    match result {
        Ok(path) => Ok(path),
        Err(err) => Err(redact_token(&err, &token)),
    }
}

/// `ci_download_and_install_apk` download half with the token read once.
async fn download_apk_inner(
    service: &PilotService,
    workspace: Option<&ToolWorkspace>,
    args: &Value,
    call: &PilotCall,
    token: &str,
) -> Result<PathBuf, String> {
    let (owner, repo) = resolve_repo(service, workspace, opt_str(args, "repo").as_deref())?;
    if token.is_empty() {
        return Err("connect GitHub (git_pat) before downloading APKs".to_owned());
    }
    let target = req_str(args, "run_id_or_tag")?;
    let pattern =
        opt_str(args, "asset_pattern").unwrap_or_else(|| DEFAULT_ASSET_PATTERN.to_owned());
    let dir = apk_dir(service.data_dir());
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|err| err.to_string())?;
    if is_run_id(&target) {
        download_run_artifact(service, &owner, &repo, token, &target, &pattern, &dir, call).await
    } else {
        download_release_asset(service, &owner, &repo, token, &target, &pattern, &dir, call).await
    }
}

#[cfg(test)]
#[path = "ci_tools_tests.rs"]
mod tests;
