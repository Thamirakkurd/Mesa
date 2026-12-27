//! Fake-`claude` integration tests for the interactive stdio approvals.
//! Drives the real `harness::run()` with a `/bin/sh` stand-in via the
//! Direct launcher (which ignores `GuestExec`, so the script is the argv).

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use mesa_daemon::generation::{GenEvent, GenEventKind};
use mesa_daemon::harness::{HarnessRun, PermissionReply, PermissionRequestMsg};
use mesa_daemon::shell::ShellLauncher;
use mesa_proto::{HarnessId, MessageStatus, PermissionDecision};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn script() -> String {
    concat!(
        "#!/bin/sh\n",
        "IFS= read -r _prompt\n",
        "printf '%s\\n' '{\"type\":\"control_request\",\"request_id\":\"bad1\",\"request\":{\"subtype\":\"mystery\"}}'\n",
        "IFS= read -r _err\n",
        "printf 'err:%s\\n' \"$_err\" >> \"$FAKE_TRANSCRIPT\"\n",
        "printf '%s\\n' '{\"type\":\"control_request\",\"request_id\":\"req1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",\"tool_use_id\":\"t1\",\"input\":{\"command\":\"git add .\",\"timeout\":120}}}'\n",
        "IFS= read -r reply\n",
        "printf 'reply:%s\\n' \"$reply\" >> \"$FAKE_TRANSCRIPT\"\n",
        "printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"done\"}'\n",
    )
    .to_owned()
}

async fn drive(
    respond: Option<(PermissionDecision, Option<String>)>,
    stop_after_request: bool,
) -> (Vec<GenEvent>, String) {
    let dir = tempdir().expect("tempdir");
    let claude = dir.path().join("claude");
    std::fs::write(&claude, script()).expect("write fake claude");
    let mut perms = std::fs::metadata(&claude).expect("metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&claude, perms).expect("chmod fake claude");
    let transcript = dir.path().join("transcript.txt");

    let (tx, mut rx) = mpsc::unbounded_channel::<GenEvent>();
    let (ptx, mut prx) = mpsc::unbounded_channel::<PermissionRequestMsg>();
    let token = CancellationToken::new();
    let run_token = token.clone();
    let run = HarnessRun {
        id: HarnessId::Claude,
        message_id: "msg-fake".to_owned(),
        generation_id: 1,
        token,
        events: tx,
        launcher: ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: vec![claude.to_string_lossy().into_owned()],
        },
        workspace: None,
        guest_cwd: None,
        prompt: "say hi".to_owned(),
        model: "default".to_owned(),
        permission_mode: "plan".to_owned(),
        read_only: false,
        resume: None,
        fresh_prompt: None,
        steer: None,
        extra_env: vec![(
            "FAKE_TRANSCRIPT".to_owned(),
            transcript.to_string_lossy().into_owned(),
        )],
        permission_tx: Some(ptx),
        chat_session_id: "chat-1".to_owned(),
        source_label: "Claude · opus".to_owned(),
        plan_mode: false,
        effort: None,
        agy_settings: None,
        pilot: None,
    };
    let runner = tokio::spawn(async move { mesa_daemon::harness::run(run).await });

    if stop_after_request {
        let req = tokio::time::timeout(Duration::from_secs(10), prx.recv())
            .await
            .expect("request timeout")
            .expect("permission channel closed");
        assert_eq!(req.pending.tool_name, "Bash");
        run_token.cancel();
        drop(req);
    } else if let Some((decision, reason)) = respond {
        let req = tokio::time::timeout(Duration::from_secs(10), prx.recv())
            .await
            .expect("request timeout")
            .expect("permission channel closed");
        assert_eq!(req.pending.request_id, "req1");
        let _ = req.reply.send(PermissionReply {
            decision,
            reason,
            answers: Vec::new(),
        });
    }

    let events = tokio::time::timeout(Duration::from_secs(15), async {
        let mut seen = Vec::new();
        while let Some(ev) = rx.recv().await {
            let done = matches!(ev.kind, GenEventKind::Finished { .. });
            seen.push(ev);
            if done {
                break;
            }
        }
        seen
    })
    .await
    .expect("turn timeout");
    let _ = runner.await;
    let body = std::fs::read_to_string(&transcript).unwrap_or_default();
    (events, body)
}

fn finished(events: &[GenEvent]) -> bool {
    events
        .iter()
        .any(|ev| matches!(ev.kind, GenEventKind::Finished { .. }))
}

#[tokio::test]
async fn fake_claude_allow_echoes_exact_input_and_errors_unknown() {
    let (events, transcript) = drive(Some((PermissionDecision::AllowOnce, None)), false).await;
    assert!(
        transcript.contains("Unsupported control request subtype: mystery"),
        "transcript: {transcript}"
    );
    assert!(
        transcript.contains("\"command\":\"git add .\""),
        "allow must echo exact updatedInput; transcript: {transcript}"
    );
    assert!(
        transcript.contains("\"behavior\":\"allow\""),
        "transcript: {transcript}"
    );
    assert!(finished(&events));
    let _ = MessageStatus::Complete;
}

#[tokio::test]
async fn fake_claude_deny_carries_reason() {
    let (_events, transcript) = drive(
        Some((PermissionDecision::Deny, Some("not now".to_owned()))),
        false,
    )
    .await;
    assert!(transcript.contains("\"behavior\":\"deny\""), "{transcript}");
    assert!(transcript.contains("not now"), "{transcript}");
}

#[tokio::test]
async fn fake_claude_stop_unwinds_without_hanging() {
    let (events, _transcript) = drive(None, true).await;
    assert!(finished(&events));
}
