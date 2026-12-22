use std::os::unix::fs::PermissionsExt;

use mesa_proto::ShizukuState;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use super::{
    apk_asset_url, check_shizuku_status, dex_path, ensure_rish_script, ensure_shizuku_files,
    harden_dex_permissions, initial_status, install_dex_bytes, rish_path, valid_app_id,
    verify_dex_permissions, HostRishRunner, RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID,
};

fn write_dex(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("dex dir");
    }
    std::fs::write(path, b"dex\n035\0").expect("dex written");
}

#[test]
fn read_only_dex_passes_and_writable_dex_is_rejected() {
    let dir = tempdir().expect("tempdir");
    let dex = dir.path().join("rish_shizuku.dex");
    write_dex(&dex);

    let mut perms = std::fs::metadata(&dex).expect("metadata").permissions();
    perms.set_mode(0o400);
    std::fs::set_permissions(&dex, perms).expect("chmod 400");
    assert!(verify_dex_permissions(&dex).is_ok());

    for mode in [0o600_u32, 0o644, 0o700, 0o660, 0o200, 0o400 | 0o200] {
        let mut perms = std::fs::metadata(&dex).expect("metadata").permissions();
        perms.set_mode(mode);
        std::fs::set_permissions(&dex, perms).expect("chmod");
        assert!(
            verify_dex_permissions(&dex).is_err(),
            "mode {mode:o} must be rejected"
        );
    }

    // A writable DEX is hardened back to 0400 and then accepted.
    let mut perms = std::fs::metadata(&dex).expect("metadata").permissions();
    perms.set_mode(0o644);
    std::fs::set_permissions(&dex, perms).expect("chmod");
    assert!(harden_dex_permissions(&dex).is_ok());
    assert_eq!(
        std::fs::metadata(&dex).unwrap().permissions().mode() & 0o777,
        0o400
    );
}

#[test]
fn rish_script_is_0700_and_references_the_app_id() {
    let dir = tempdir().expect("tempdir");
    let script =
        ensure_rish_script(&dir.path().join("shizuku"), "com.thamir.mesa.dev").expect("script");
    assert_eq!(
        std::fs::metadata(&script).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let text = std::fs::read_to_string(&script).expect("read script");
    assert!(text.contains("RISH_APPLICATION_ID=com.thamir.mesa.dev"));
    assert!(text.contains("/system/bin/app_process"));
    assert!(text.contains("rikka.shizuku.shell.ShizukuShellLoader"));
    assert!(text.contains("rish_shizuku.dex"));
    assert!(!valid_app_id("com.thamir.mesa; rm -rf /"));
    assert!(valid_app_id("com.thamir.mesa.dev"));
}

#[test]
fn missing_dex_reports_the_missing_state() {
    let dir = tempdir().expect("tempdir");
    ensure_shizuku_files(dir.path(), DEFAULT_APP_ID).expect("bridge files");
    let status = initial_status(dir.path());
    assert_eq!(status.state, ShizukuState::MissingDex);
    assert!(status.message.contains("rish_shizuku.dex"));
    assert_eq!(
        std::fs::metadata(rish_path(dir.path()))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(dex_path(dir.path()).ends_with("rish_shizuku.dex"));
}

struct IdRunner;

impl RishRunner for IdRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            Ok(RishOutput {
                code: 0,
                stdout: b"uid=2000(shell) gid=2000(shell)\n".to_vec(),
                stderr: String::new(),
            })
        })
    }
}

#[tokio::test]
async fn connected_status_reports_the_shell_uid() {
    let dir = tempdir().expect("tempdir");
    write_dex(&dex_path(dir.path()));
    harden_dex_permissions(&dex_path(dir.path())).expect("chmod");
    let status = check_shizuku_status(
        &IdRunner,
        &CancellationToken::new(),
        DEFAULT_APP_ID,
        dir.path(),
    )
    .await;
    assert_eq!(status.state, ShizukuState::Connected);
    assert_eq!(status.uid, 2000);
    assert_eq!(status.badge(), "Connected (uid=2000)");
    assert_eq!(
        status.rish_path,
        rish_path(dir.path()).display().to_string()
    );
}

struct DeniedRunner;

impl RishRunner for DeniedRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            Ok(RishOutput {
                code: 1,
                stdout: Vec::new(),
                stderr: "java.lang.SecurityException: Permission denied\n".to_owned(),
            })
        })
    }
}

#[tokio::test]
async fn permission_denied_is_classified() {
    let dir = tempdir().expect("tempdir");
    write_dex(&dex_path(dir.path()));
    harden_dex_permissions(&dex_path(dir.path())).expect("chmod");
    let status = check_shizuku_status(
        &DeniedRunner,
        &CancellationToken::new(),
        DEFAULT_APP_ID,
        dir.path(),
    )
    .await;
    assert_eq!(status.state, ShizukuState::PermissionNeeded);
    assert_eq!(status.uid, 0);
    assert!(status.message.contains("Shizuku"));
}

struct TimeoutRunner;

impl RishRunner for TimeoutRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move { Err("rish command timed out after 20s".to_owned()) })
    }
}

#[tokio::test]
async fn probe_timeout_is_rendered_as_pilot_error_in_status_message() {
    let dir = tempdir().expect("tempdir");
    write_dex(&dex_path(dir.path()));
    harden_dex_permissions(&dex_path(dir.path())).expect("chmod");
    let status = check_shizuku_status(
        &TimeoutRunner,
        &CancellationToken::new(),
        DEFAULT_APP_ID,
        dir.path(),
    )
    .await;
    assert_eq!(status.state, ShizukuState::NotRunning);
    assert!(
        status.message.contains("mesa-pilot command_timeout after "),
        "{}",
        status.message
    );
    assert!(status.message.contains("rish command timed out after 20s"));
    assert!(status.message.contains("(fgs=unknown, mesa=unknown)"));
}

struct RenderedTimeoutRunner;

impl RishRunner for RenderedTimeoutRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            Err("mesa-pilot binder_handshake after 8000ms \
                 (fgs=on, mesa=background): rish handshake did not complete `id`\
                 \nstderr: boom"
                .to_owned())
        })
    }
}

#[tokio::test]
async fn rendered_probe_error_passes_through_unchanged() {
    let dir = tempdir().expect("tempdir");
    write_dex(&dex_path(dir.path()));
    harden_dex_permissions(&dex_path(dir.path())).expect("chmod");
    let status = check_shizuku_status(
        &RenderedTimeoutRunner,
        &CancellationToken::new(),
        DEFAULT_APP_ID,
        dir.path(),
    )
    .await;
    assert_eq!(status.state, ShizukuState::NotRunning);
    assert_eq!(
        status.message,
        "mesa-pilot binder_handshake after 8000ms (fgs=on, mesa=background): \
         rish handshake did not complete `id`\nstderr: boom"
    );
}

#[test]
fn install_dex_bytes_writes_mode_400_and_bound_rish() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().expect("tempdir");
    let dex =
        install_dex_bytes(dir.path(), DEFAULT_APP_ID, b"dex\n035\x00payload").expect("install dex");
    assert_eq!(dex, dex_path(dir.path()));
    let mode = std::fs::metadata(&dex)
        .expect("metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o400);
    let script = std::fs::read_to_string(rish_path(dir.path())).expect("script");
    assert!(script.contains("RISH_APPLICATION_ID=com.thamir.mesa"));
    let script_mode = std::fs::metadata(rish_path(dir.path()))
        .expect("script metadata")
        .permissions()
        .mode();
    assert_eq!(script_mode & 0o777, 0o700);
    // Non-DEX bytes are rejected before anything is written.
    assert!(install_dex_bytes(dir.path(), DEFAULT_APP_ID, b"MZ not dex").is_err());
    // A stale read-only temp from a crashed install must not block the
    // next one: it is removed and replaced.
    let stale = dir.path().join("shizuku/rish_shizuku.dex.tmp");
    std::fs::write(&stale, b"stale").expect("stale temp");
    let mut perms = std::fs::metadata(&stale).expect("metadata").permissions();
    perms.set_mode(0o400);
    std::fs::set_permissions(&stale, perms).expect("chmod stale temp read-only");
    let dex = install_dex_bytes(dir.path(), DEFAULT_APP_ID, b"dex\n035\x00fresh")
        .expect("reinstall over stale temp");
    assert_eq!(std::fs::read(&dex).expect("read dex"), b"dex\n035\x00fresh");
    assert!(!stale.exists());
}

#[test]
fn apk_asset_url_prefers_the_shizuku_apk() {
    let json = r#"{"assets":[
        {"name":"notes.txt","browser_download_url":"https://x/notes.txt"},
        {"name":"shizuku-13.5.2.apk","browser_download_url":"https://x/shizuku.apk"},
        {"name":"other.apk","browser_download_url":"https://x/other.apk"}
    ]}"#;
    assert_eq!(
        apk_asset_url(json).as_deref(),
        Some("https://x/shizuku.apk")
    );
    assert_eq!(apk_asset_url(r#"{"assets":[]}"#), None);
}

#[test]
fn host_runner_keeps_the_generated_script_path() {
    let runner = HostRishRunner::new(std::path::PathBuf::from("/files/shizuku/rish"));
    assert_eq!(
        runner.rish_path(),
        std::path::Path::new("/files/shizuku/rish")
    );
    // `run_shell` is the 20s capture wrapper; installs get their own 60s.
    assert_eq!(runner.timeout, super::CAPTURE_TIMEOUT);
    assert_eq!(super::CAPTURE_TIMEOUT, std::time::Duration::from_secs(20));
    assert_eq!(super::INSTALL_TIMEOUT, std::time::Duration::from_secs(60));
}

#[tokio::test]
async fn default_stdin_is_unsupported_and_timeout_delegates_to_run_shell() {
    let cancel = CancellationToken::new();
    let err = IdRunner
        .run_shell_stdin(
            "cat",
            b"bytes".to_vec(),
            std::time::Duration::from_secs(5),
            &cancel,
        )
        .await
        .expect_err("stdin unsupported by default");
    assert_eq!(err, "stdin unsupported");
    // Existing mocks stay valid: the timeout variant falls back to
    // `run_shell` unless a runner overrides it.
    let output = IdRunner
        .run_shell_timeout("id", std::time::Duration::from_secs(5), &cancel)
        .await
        .expect("timeout delegates to run_shell");
    assert_eq!(output.stdout_text(), "uid=2000(shell) gid=2000(shell)\n");
}

#[tokio::test]
async fn host_runner_never_spawns_for_an_already_cancelled_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("spawned");
    let script = dir.path().join("rish");
    std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).expect("fake rish");
    let runner = HostRishRunner {
        rish_path: script,
        shell: std::path::PathBuf::from("/bin/sh"),
        timeout: std::time::Duration::from_secs(5),
    };
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = runner
        .run_shell("id", &cancel)
        .await
        .expect_err("pre-cancelled");
    assert!(super::is_not_sent(&err), "{err}");
    let err = runner
        .run_shell_stdin(
            "cat",
            b"bytes".to_vec(),
            std::time::Duration::from_secs(5),
            &cancel,
        )
        .await
        .expect_err("pre-cancelled stdin");
    assert!(super::is_not_sent(&err), "{err}");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!marker.exists(), "no process may be spawned");
}

#[tokio::test]
async fn run_until_interrupt_returns_the_work_result_after_sigint() {
    super::kill_group_signal(None, libc::SIGINT);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = super::run_until_interrupt(
        async {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            Ok::<u32, String>(7)
        },
        None,
        &cancel,
    )
    .await;
    assert_eq!(result, Ok(7));
}
