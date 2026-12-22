use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use super::{
    bounded_log_tail, extract_apk_from_zip, failed_job_id, glob_match, head_sha_from_git_dir,
    is_commit_sha, is_run_id, origin_from_git_config, pick_artifact_id, pick_asset,
    rank_artifact_ids, redact_token, release_action, resolve_repo, runs_url, watch_loop,
    watch_target_from_args, ReleaseAction, WatchTarget, DEFAULT_ASSET_PATTERN, LOG_TAIL_BYTES,
    PILOT_CONTRACT,
};
use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use crate::pilot::PilotService;
use crate::provider::tools::ToolWorkspace;

struct StubRunner;

impl RishRunner for StubRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async { Ok(RishOutput::default()) })
    }
}

fn service_in(dir: &std::path::Path) -> Arc<PilotService> {
    Arc::new(PilotService::with_runner(
        dir,
        DEFAULT_APP_ID,
        Arc::new(StubRunner),
    ))
}

#[test]
fn glob_match_supports_stars_questions_and_case() {
    assert!(glob_match("*arm64*.apk", "mesa-arm64.apk"));
    assert!(glob_match("*arm64*.apk", "Mesa-ARM64-V8A.APK"));
    assert!(glob_match("mesa-?rm64.apk", "mesa-arm64.apk"));
    assert!(glob_match("*.apk", "app.apk"));
    assert!(glob_match("*", "anything"));
    assert!(!glob_match("*arm64*.apk", "mesa-x86_64.apk"));
    assert!(!glob_match("mesa.apk", "mesa-arm64.apk"));
    assert!(!glob_match("?.apk", "ab.apk"));
    assert!(glob_match(DEFAULT_ASSET_PATTERN, "mesa-dev-arm64.apk"));
}

#[test]
fn pick_asset_matches_by_glob_and_prefers_api_url() {
    let release = json!({
        "assets": [
            {"name": "SHA256SUMS.txt", "url": "https://api.github.com/assets/2"},
            {"name": "mesa-arm64.apk", "url": "https://api.github.com/assets/1"},
            {"name": "notes.txt", "browser_download_url": "https://x/notes.txt"},
        ]
    });
    assert_eq!(
        pick_asset(&release, "*arm64*.apk"),
        Some((
            "mesa-arm64.apk".to_owned(),
            "https://api.github.com/assets/1".to_owned()
        ))
    );
    assert_eq!(pick_asset(&release, "*nope*.apk"), None);
    let browser_only = json!({
        "assets": [{"name": "mesa-arm64.apk", "browser_download_url": "https://x/a.apk"}]
    });
    assert_eq!(
        pick_asset(&browser_only, "*.apk"),
        Some(("mesa-arm64.apk".to_owned(), "https://x/a.apk".to_owned()))
    );
    assert_eq!(pick_asset(&json!({}), "*.apk"), None);
}

#[test]
fn run_ids_are_numeric_only() {
    assert!(is_run_id("12345"));
    assert!(is_run_id(" 42 "));
    assert!(!is_run_id("v1.2.3"));
    assert!(!is_run_id("12a3"));
    assert!(!is_run_id(""));
    assert!(!is_run_id("-1"));
}

#[test]
fn log_tail_keeps_last_lines_and_caps_bytes_head_plus_tail() {
    let text = (0..500)
        .map(|index| format!("line-{index}-{}", "x".repeat(50)))
        .collect::<Vec<_>>()
        .join("\n");
    let tail = bounded_log_tail(&text, 120, LOG_TAIL_BYTES);
    assert!(tail.len() <= LOG_TAIL_BYTES, "len {}", tail.len());
    assert!(tail.contains("line-499"), "{tail}");
    assert!(
        tail.contains("line-380"),
        "head of the last 120 lines: {tail}"
    );
    assert!(
        !tail.contains("line-379"),
        "outside the last 120 lines: {tail}"
    );
    assert!(tail.contains("truncated"), "{tail}");
    let small = bounded_log_tail("a\nb\nc", 120, LOG_TAIL_BYTES);
    assert_eq!(small, "a\nb\nc");
}

#[test]
fn release_upsert_patches_when_existing_and_creates_otherwise() {
    assert_eq!(release_action(Some(7)), ReleaseAction::Update(7));
    assert_eq!(release_action(None), ReleaseAction::Create);
}

#[test]
fn failed_job_and_artifact_pickers_skip_the_wrong_entries() {
    let jobs = json!({
        "jobs": [
            {"id": 11, "conclusion": "success"},
            {"id": 12, "conclusion": "failure"},
            {"id": 13, "conclusion": "failure"},
        ]
    });
    assert_eq!(failed_job_id(&jobs), Some(12));
    let ok_jobs = json!({"jobs": [{"id": 1, "conclusion": "success"}]});
    assert_eq!(failed_job_id(&ok_jobs), None);

    let artifacts = json!({
        "artifacts": [
            {"id": 5, "expired": true},
            {"id": 6, "expired": false},
        ]
    });
    assert_eq!(pick_artifact_id(&artifacts), Some(6));
    assert_eq!(pick_artifact_id(&json!({"artifacts": []})), None);
}

#[test]
fn artifact_ranking_picks_the_apk_zip_over_non_apk_artifacts() {
    let run = json!({
        "artifacts": [
            {"id": 1, "name": "cargo-lock", "expired": false},
            {"id": 2, "name": "proot-arm64-v8a", "expired": false},
            {"id": 3, "name": "mesa-apks", "expired": false},
        ]
    });
    assert_eq!(rank_artifact_ids(&run, Some("*arm64*.apk")), vec![3]);
    assert_eq!(pick_artifact_id(&run), Some(3));

    // Glob tier beats a plain `apk` name, which beats a plain `arm64`
    // name; unranked names keep API order at the tail.
    let tiers = json!({
        "artifacts": [
            {"id": 10, "name": "notes.txt", "expired": false},
            {"id": 11, "name": "mesa-arm64", "expired": false},
            {"id": 12, "name": "mesa-apk-bundle", "expired": false},
            {"id": 13, "name": "mesa-arm64.apk", "expired": false},
        ]
    });
    assert_eq!(
        rank_artifact_ids(&tiers, Some("*arm64*.apk")),
        vec![13, 12, 11, 10]
    );
    assert_eq!(rank_artifact_ids(&tiers, None), vec![12, 13, 11, 10]);

    // Rootfs/SBOM/log artifacts are excluded even with `arm64` names.
    let excluded = json!({
        "artifacts": [
            {"id": 20, "name": "ubuntu-rootfs-arm64", "expired": false},
            {"id": 21, "name": "sbom-arm64", "expired": false},
            {"id": 22, "name": "mesa-apks", "expired": false},
        ]
    });
    assert_eq!(rank_artifact_ids(&excluded, Some("*arm64*.apk")), vec![22]);
}

#[test]
fn artifact_ranking_returns_empty_when_every_artifact_expired() {
    let run = json!({
        "artifacts": [
            {"id": 1, "name": "mesa-apks", "expired": true},
            {"id": 2, "name": "mesa-arm64.apk", "expired": true},
        ]
    });
    assert!(rank_artifact_ids(&run, Some("*arm64*.apk")).is_empty());
    assert_eq!(pick_artifact_id(&run), None);
    assert!(rank_artifact_ids(&json!({}), Some("*arm64*.apk")).is_empty());
}

#[test]
fn git_config_origin_handles_https_and_scp_remotes() {
    let https = "[core]\n\trepositoryformatversion = 0\n\
                 [remote \"origin\"]\n\turl = https://github.com/o/r.git\n\
                 \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
                 [remote \"upstream\"]\n\turl = https://github.com/x/y.git\n";
    assert_eq!(
        origin_from_git_config(https).as_deref(),
        Some("https://github.com/o/r.git")
    );
    let scp = "[remote \"origin\"]\n\turl = git@github.com:o/r.git\n";
    assert_eq!(
        origin_from_git_config(scp).as_deref(),
        Some("https://github.com/o/r.git")
    );
    assert_eq!(origin_from_git_config("[core]\n"), None);
}

#[test]
fn contract_is_short_and_states_the_rules() {
    assert!(PILOT_CONTRACT.len() <= 1100, "len {}", PILOT_CONTRACT.len());
    assert!(PILOT_CONTRACT.contains("JDK"), "{PILOT_CONTRACT}");
    assert!(
        PILOT_CONTRACT.contains("GitHub Actions"),
        "{PILOT_CONTRACT}"
    );
    assert!(
        PILOT_CONTRACT.contains("ci_trigger_or_watch"),
        "{PILOT_CONTRACT}"
    );
    assert!(
        PILOT_CONTRACT.contains("ci_download_and_install_apk"),
        "{PILOT_CONTRACT}"
    );
    assert!(PILOT_CONTRACT.contains("capture_burst"), "{PILOT_CONTRACT}");
    assert!(
        PILOT_CONTRACT.contains("return_to_mesa()"),
        "{PILOT_CONTRACT}"
    );
    assert!(
        PILOT_CONTRACT.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"),
        "{PILOT_CONTRACT}"
    );
    assert!(
        PILOT_CONTRACT.contains("replace_on_signature_mismatch=true"),
        "{PILOT_CONTRACT}"
    );
    assert!(PILOT_CONTRACT.contains("uninstall_app"), "{PILOT_CONTRACT}");
    assert!(
        PILOT_CONTRACT.contains("protected packages are refused"),
        "{PILOT_CONTRACT}"
    );
}

#[test]
fn token_redaction_removes_every_occurrence() {
    assert_eq!(
        redact_token("Bearer abc123 and abc123 again", "abc123"),
        "Bearer *** and *** again"
    );
    assert_eq!(redact_token("plain", ""), "plain");
    assert_eq!(redact_token("plain", "absent"), "plain");
}

#[test]
fn extract_picks_the_first_matching_apk_entry() {
    let dir = tempdir().expect("tempdir");
    let buffer: Vec<u8> = {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = || {
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
        };
        writer
            .start_file("nested/readme.txt", options())
            .expect("txt");
        writer.write_all(b"hello").expect("write txt");
        writer
            .start_file("nested/mesa-arm64.apk", options())
            .expect("apk");
        writer.write_all(b"apk-bytes").expect("write apk");
        writer.finish().expect("zip").into_inner()
    };
    let zip_path = dir.path().join("artifact.zip");
    std::fs::write(&zip_path, &buffer).expect("zip file");
    let dest = extract_apk_from_zip(&zip_path, "*arm64*.apk", dir.path()).expect("extract");
    assert_eq!(dest.file_name().unwrap(), "mesa-arm64.apk");
    assert_eq!(std::fs::read(&dest).expect("apk bytes"), b"apk-bytes");
    assert!(extract_apk_from_zip(&zip_path, "*nope*.apk", dir.path()).is_err());
}

#[test]
fn repo_resolution_prefers_explicit_then_default_then_workspace() {
    let dir = tempdir().expect("tempdir");
    let service = service_in(dir.path());
    let project_root = dir.path().join("workspace").join("demo");
    std::fs::create_dir_all(project_root.join(".git")).expect("git dir");
    std::fs::write(
        project_root.join(".git/config"),
        "[remote \"origin\"]\n\turl = git@github.com:ws-owner/ws-repo.git\n",
    )
    .expect("git config");
    let workspace = ToolWorkspace {
        workspace: dir.path().join("workspace"),
        root_path: "demo".to_owned(),
        launcher: None,
        extra_env: Vec::new(),
    };
    // Workspace `.git/config` origin is the last resort.
    assert_eq!(
        resolve_repo(&service, Some(&workspace), None),
        Ok(("ws-owner".to_owned(), "ws-repo".to_owned()))
    );
    // The service default (active project origin) beats the workspace.
    service.set_default_repo("https://github.com/def-owner/def-repo.git");
    assert_eq!(
        resolve_repo(&service, Some(&workspace), Some("exp-owner/exp-repo")),
        Ok(("exp-owner".to_owned(), "exp-repo".to_owned()))
    );
    assert_eq!(
        resolve_repo(&service, Some(&workspace), None),
        Ok(("def-owner".to_owned(), "def-repo".to_owned()))
    );
    assert!(resolve_repo(&service, None, Some("not a repo")).is_err());
    let bare = service_in(dir.path());
    assert!(resolve_repo(&bare, None, None).is_err());
}

/// Local stub serving a runs list: first poll in-progress, then success
/// (or always in-progress when `never_concludes` is set).
async fn runs_stub(never_concludes: bool) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let counter = Arc::clone(&counter);
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut byte = [0_u8; 1];
                while !buffer.ends_with(b"\r\n\r\n") {
                    if buffer.len() >= 16 * 1024 || socket.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    buffer.push(byte[0]);
                }
                let hit = counter.fetch_add(1, Ordering::SeqCst);
                let conclusion = if hit == 0 || never_concludes {
                    "null"
                } else {
                    "\"success\""
                };
                let body = format!(
                    concat!(
                        "{{\"workflow_runs\":[{{\"id\":99,\"name\":\"ci\",",
                        "\"conclusion\":{},\"head_branch\":\"main\",",
                        "\"html_url\":\"https://github.com/o/r/actions/runs/99\",",
                        "\"created_at\":\"2024-01-02T03:04:05Z\"}}]}}"
                    ),
                    conclusion
                );
                let header = format!(
                    "HTTP/1.1 200 X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), hits)
}

#[tokio::test]
async fn watch_polls_until_the_run_concludes() {
    let dir = tempdir().expect("tempdir");
    let service = service_in(dir.path());
    let call = service.begin_call();
    let (base, hits) = runs_stub(false).await;
    let client = reqwest::Client::new();
    let run = watch_loop(
        &client,
        &base,
        "o",
        "r",
        "",
        &call,
        WatchTarget {
            branch: Some("main".to_owned()),
            ..WatchTarget::default()
        },
        Duration::from_millis(5),
        Duration::from_secs(5),
    )
    .await
    .expect("watch completes");
    assert_eq!(run.id, "99");
    assert_eq!(run.conclusion, "success");
    assert!(hits.load(Ordering::SeqCst) >= 2, "polled more than once");
}

#[tokio::test]
async fn watch_is_cancellable_through_the_call_token() {
    let dir = tempdir().expect("tempdir");
    let service = service_in(dir.path());
    let call = service.begin_call();
    let (base, _hits) = runs_stub(true).await;
    let client = reqwest::Client::new();
    let service2 = Arc::clone(&service);
    let task = tokio::spawn(async move {
        watch_loop(
            &client,
            &base,
            "o",
            "r",
            "",
            &call,
            WatchTarget::default(),
            Duration::from_millis(10),
            Duration::from_secs(30),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(service2.stop_active());
    let err = task.await.expect("task").expect_err("cancelled watch");
    assert!(err.contains("stopped"), "{err}");
}

const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";

#[test]
fn head_sha_resolves_detached_loose_and_packed_refs() {
    let dir = tempdir().expect("tempdir");
    let git = dir.path().join(".git");
    std::fs::create_dir_all(git.join("refs/heads")).expect("refs");
    std::fs::write(git.join("HEAD"), format!("{SHA_A}\n")).expect("head");
    assert_eq!(head_sha_from_git_dir(&git).as_deref(), Some(SHA_A));
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").expect("head");
    std::fs::write(
        git.join("packed-refs"),
        format!("# pack-refs with: peeled\n{SHA_B} refs/heads/main\n"),
    )
    .expect("packed");
    assert_eq!(head_sha_from_git_dir(&git).as_deref(), Some(SHA_B));
    std::fs::write(git.join("refs/heads/main"), format!("{SHA_A}\n")).expect("loose");
    assert_eq!(head_sha_from_git_dir(&git).as_deref(), Some(SHA_A));
    assert_eq!(head_sha_from_git_dir(&dir.path().join("missing")), None);
    assert!(is_commit_sha(SHA_A));
    assert!(!is_commit_sha("abc1234"));
    assert!(!is_commit_sha(&"g".repeat(40)));
}

#[test]
fn watch_target_prefers_explicit_sha_then_workspace_head() {
    let dir = tempdir().expect("tempdir");
    let git = dir.path().join("workspace/demo/.git");
    std::fs::create_dir_all(&git).expect("git dir");
    std::fs::write(git.join("HEAD"), SHA_A).expect("head");
    let workspace = ToolWorkspace {
        workspace: dir.path().join("workspace"),
        root_path: "demo".to_owned(),
        launcher: None,
        extra_env: Vec::new(),
    };
    let target = watch_target_from_args(&json!({}), Some(&workspace)).expect("target");
    assert_eq!(target.head_sha.as_deref(), Some(SHA_A));
    let explicit = json!({ "sha": SHA_B.to_uppercase() });
    let target = watch_target_from_args(&explicit, Some(&workspace)).expect("target");
    assert_eq!(target.head_sha.as_deref(), Some(SHA_B));
    // An explicit ref or run id keeps the old "newest on that ref" mode.
    let branch = json!({ "branch_or_tag": "v1.0.0" });
    let target = watch_target_from_args(&branch, Some(&workspace)).expect("target");
    assert_eq!(target.head_sha, None);
    assert_eq!(target.branch.as_deref(), Some("v1.0.0"));
    let run = json!({ "run_id": "42" });
    let target = watch_target_from_args(&run, Some(&workspace)).expect("target");
    assert_eq!(target.run_id.as_deref(), Some("42"));
    assert!(watch_target_from_args(&json!({ "sha": "abc1234" }), None).is_err());
    assert!(watch_target_from_args(&json!({ "run_id": "x1" }), None).is_err());
}

#[test]
fn runs_url_carries_branch_and_head_sha_filters() {
    let target = WatchTarget {
        branch: Some("feature/x".to_owned()),
        head_sha: Some(SHA_A.to_owned()),
        ..WatchTarget::default()
    };
    assert_eq!(
        runs_url("https://api.github.com", "o", "r", &target),
        format!(
            "https://api.github.com/repos/o/r/actions/runs?per_page=10\
             &branch=feature%2Fx&head_sha={SHA_A}"
        )
    );
    assert!(!WatchTarget::default().expects_new_run());
    assert!(target.expects_new_run());
}

#[test]
fn apk_dir_lives_under_workspace_mesa_apks() {
    assert_eq!(
        super::apk_dir(std::path::Path::new("/data/files")),
        PathBuf::from("/data/files/workspace/.mesa/apks")
    );
}
