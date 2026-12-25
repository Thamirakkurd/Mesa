use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use mesa_proto::{HarnessId, MessageStatus, ThinkingLevel, AUTH_REQUIRED_PREFIX};

use super::{
    agy_args, cancel_pending, classify, claude_args, claude_effort_value, describe_exit, dsh_args,
    exec_script, failure_text, guest_start_script, is_transient_harness_failure, lost_session,
    mark_clean_exit_done, next_terminal, push_effort, LineTerminal, Outcome, LAUNCH_TOKEN_ENV,
    TAIL_LIMIT,
};
use crate::harness::HarnessEvent;

#[test]
fn claude_args_add_model_and_resume_only_when_set() {
    // The prompt goes to stdin.
    let args = claude_args("default", "plan", false, None);
    assert_eq!(args[0], "claude");
    assert!(args.iter().any(|arg| arg == "--input-format"));
    assert!(args.iter().any(|arg| arg == "--permission-prompt-tool"));
    assert!(!args.iter().any(|arg| arg == "--model"));
    assert!(!args.iter().any(|arg| arg == "--resume"));
    let args = claude_args("opus", "acceptEdits", false, Some("s-9"));
    assert!(args.iter().any(|arg| arg == "--model"));
    assert!(args.iter().any(|arg| arg == "opus"));
    assert!(args.iter().any(|arg| arg == "--resume"));
    assert!(args.iter().any(|arg| arg == "s-9"));
    // It plans only when the user has chosen that.
    let own_plan = |mode, read_only| {
        let args = claude_args("default", mode, read_only, None);
        !args.iter().any(|arg| arg == "EnterPlanMode,ExitPlanMode")
    };
    assert!(own_plan("plan", false) && own_plan("bypassPermissions", true));
    assert!(!own_plan("bypassPermissions", false) && !own_plan("acceptEdits", false));
    // With auto-approve too: Claude's questions come back the same way.
    let args = claude_args("default", "bypassPermissions", false, None);
    assert!(args.iter().any(|arg| arg == "--input-format"));
    assert!(!args.iter().any(|arg| arg == "-p"));
}

#[test]
fn agy_args_match_verified_cli() {
    let args = agy_args(Some("Hi"), "default", "plan", false, None);
    assert_eq!(
        args,
        [
            "agy",
            "-p",
            "Hi",
            "--output-format",
            "stream-json",
            "--mode=plan",
        ]
    );
    for model in ["", "default"] {
        let args = agy_args(Some("Hi"), model, "plan", false, None);
        assert!(!args.iter().any(|arg| arg == "--model"), "{model:?}");
    }
    // It stays open for more than one prompt.
    let args = agy_args(None, "default", "plan", false, Some("c-1"));
    assert_eq!(
        args,
        [
            "agy",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--mode=plan",
            "--conversation",
            "c-1",
        ]
    );
    let args = agy_args(Some("Hi"), "default", "accept-edits", false, None);
    assert!(args.iter().any(|arg| arg == "--mode=accept-edits"));
    let args = agy_args(Some("Hi"), "default", "auto", false, None);
    assert!(args
        .iter()
        .any(|arg| arg == "--dangerously-skip-permissions"));
    assert!(!args.iter().any(|arg| arg == "--mode=auto"));
    let args = agy_args(Some("Hi"), "default", "", false, None);
    assert!(!args.iter().any(|arg| arg.starts_with("--mode=")));
    assert!(!args
        .iter()
        .any(|arg| arg == "--dangerously-skip-permissions"));
    let args = agy_args(Some("Hi"), "gemini-3-pro", "plan", false, None);
    let position = args.iter().position(|arg| arg == "--model").unwrap();
    assert_eq!(args[position + 1], "gemini-3-pro");
    let args = agy_args(Some("Hi"), "default", "plan", false, Some("aac7-570"));
    let position = args.iter().position(|arg| arg == "--conversation").unwrap();
    assert_eq!(args[position + 1], "aac7-570");
    for mode in ["plan", "accept-edits", "auto", ""] {
        let args = agy_args(Some("Hi"), "default", mode, false, None);
        for forbidden in [
            "--verbose",
            "--permission-mode",
            "--include-partial-messages",
            "--approval-mode",
        ] {
            assert!(
                !args.iter().any(|arg| arg == forbidden),
                "{mode:?} must not pass {forbidden}"
            );
        }
    }
}

#[test]
fn read_only_overrides_mode_in_both_argv_builders() {
    for mode in ["plan", "accept-edits", "auto", ""] {
        let args = agy_args(Some("Hi"), "default", mode, true, None);
        assert!(args.iter().any(|arg| arg == "--mode=plan"), "agy {mode:?}");
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions"),
            "agy {mode:?} must not skip permissions under read-only"
        );
        assert!(
            !args.iter().any(|arg| arg == "--mode=accept-edits"),
            "agy {mode:?}"
        );
    }
    for mode in ["plan", "acceptEdits", "bypassPermissions", ""] {
        let args = claude_args("default", mode, true, None);
        let position = args
            .iter()
            .position(|arg| arg == "--permission-mode")
            .unwrap();
        assert_eq!(args[position + 1], "plan", "claude {mode:?}");
    }
    // Without read-only, a blank Claude mode still passes no flag.
    let args = claude_args("default", "", false, None);
    assert!(!args.iter().any(|arg| arg == "--permission-mode"));
}

#[test]
fn dsh_args_are_headless_with_the_section5_policy_mapping() {
    let args = dsh_args("hi", "default", "plan", false, None);
    assert_eq!(
        args,
        [
            "dsh",
            "--profile",
            "headless",
            "--permission-mode",
            "read-only",
            "--",
            "hi",
        ]
    );
    let args = dsh_args(
        "hi",
        "deepseek-v4-pro",
        "accept-edits",
        false,
        Some("ignored"),
    );
    assert_eq!(args[0], "dsh");
    assert_eq!(&args[1..3], ["--profile", "headless"]);
    assert!(args.iter().any(|arg| arg == "workspace-write"));
    let position = args.iter().position(|arg| arg == "--model").unwrap();
    assert_eq!(args[position + 1], "deepseek-v4-pro");
    assert_eq!(args.last().map(String::as_str), Some("hi"));
    assert!(
        !args.iter().any(|arg| arg == "ignored"),
        "no resume flag is known"
    );
    let args = dsh_args("hi", "default", "auto", false, None);
    assert!(args.iter().any(|arg| arg == "danger-full-access"));
    let args = dsh_args("hi", "default", "", false, None);
    assert!(!args.iter().any(|arg| arg == "--permission-mode"));
}

#[test]
fn read_only_forces_the_dsh_read_only_policy() {
    for mode in ["plan", "accept-edits", "auto", ""] {
        let args = dsh_args("hi", "default", mode, true, None);
        let position = args
            .iter()
            .position(|arg| arg == "--permission-mode")
            .unwrap();
        assert_eq!(args[position + 1], "read-only", "dsh {mode:?}");
        let terminator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[terminator + 1], "hi", "dsh {mode:?}");
        assert!(
            !args.iter().any(|arg| arg == "danger-full-access"),
            "dsh {mode:?}"
        );
    }
    assert!(exec_script(HarnessId::Deepseek).contains("DSH_HOME=/root/.dsh"));
    assert!(exec_script(HarnessId::Deepseek).contains("DSH_TELEMETRY_DISABLED=1"));
    assert!(!exec_script(HarnessId::Deepseek).contains("DEEPSEEK_API_KEY"));
}

#[test]
fn dsh_clean_exit_counts_as_done_but_other_harnesses_do_not() {
    let mut outcome = Outcome {
        exit: Some("exit code 0".to_owned()),
        ..Outcome::default()
    };
    mark_clean_exit_done(HarnessId::Deepseek, &mut outcome);
    assert!(outcome.done);
    assert_eq!(
        classify(HarnessId::Deepseek, &outcome, ""),
        (MessageStatus::Complete, None)
    );
    let mut outcome = Outcome {
        exit: Some("exit code 0".to_owned()),
        ..Outcome::default()
    };
    mark_clean_exit_done(HarnessId::Agy, &mut outcome);
    assert!(!outcome.done);
    let mut failed = Outcome {
        exit: Some("exit code 1".to_owned()),
        ..Outcome::default()
    };
    mark_clean_exit_done(HarnessId::Deepseek, &mut failed);
    assert!(!failed.done);
}

#[test]
fn dsh_marker_exit_zero_counts_as_done_even_when_exit_was_already_reaped() {
    let mut outcome = Outcome {
        exit: Some("exit status already reaped".to_owned()),
        marker_exit_code: Some(0),
        ..Outcome::default()
    };
    mark_clean_exit_done(HarnessId::Deepseek, &mut outcome);
    assert!(outcome.done);
    let mut failed = Outcome {
        exit: Some("exit status already reaped".to_owned()),
        marker_exit_code: Some(1),
        ..Outcome::default()
    };
    mark_clean_exit_done(HarnessId::Deepseek, &mut failed);
    assert!(!failed.done);
}

#[test]
fn prompts_are_never_shell_parsed() {
    let prompt = "say \"hi\" $(id)\nnext";
    let args = agy_args(Some(prompt), "hy4", "auto", false, None);
    let position = args.iter().position(|arg| arg == "-p").unwrap();
    assert_eq!(args[position + 1], prompt);
    assert!(args
        .iter()
        .any(|arg| arg == "--dangerously-skip-permissions"));
}

#[test]
fn missing_result_surfaces_exit_code_and_stderr() {
    let outcome = Outcome {
        exit: Some("exit code 1".to_owned()),
        stdout_tail: "Error: unknown flag: --approval-mode\n".to_owned(),
        ..Outcome::default()
    };
    let (status, text) = classify(HarnessId::Agy, &outcome, "fatal: boom");
    assert_eq!(status, MessageStatus::Error);
    let text = text.unwrap();
    assert!(text.contains("exit code 1"), "{text}");
    assert!(text.contains("fatal: boom"), "{text}");
    assert!(text.contains("unknown flag"), "{text}");
    assert!(!text.contains("CLI exited without a result"), "{text}");
}

#[test]
fn success_result_wins_over_nonzero_exit() {
    let outcome = Outcome {
        done: true,
        exit: Some("exit code 1".to_owned()),
        ..Outcome::default()
    };
    assert_eq!(
        classify(HarnessId::Agy, &outcome, ""),
        (MessageStatus::Complete, None)
    );
}

#[test]
fn failure_tail_is_bounded() {
    let stderr = "x".repeat(10_000);
    let text = failure_text(HarnessId::Agy, &Outcome::default(), &stderr);
    assert!(text.len() < 2 * TAIL_LIMIT + 200, "{}", text.len());
}

#[test]
fn stderr_auth_maps_to_reauth() {
    let (status, text) = classify(HarnessId::Agy, &Outcome::default(), "Not logged in");
    assert_eq!(status, MessageStatus::Error);
    assert!(text.unwrap().starts_with(AUTH_REQUIRED_PREFIX));
}

#[test]
fn describe_exit_reports_code_signal_and_timeout() {
    assert_eq!(
        describe_exit(Some(Ok(ExitStatus::from_raw(256)))),
        "exit code 1"
    );
    assert_eq!(describe_exit(Some(Ok(ExitStatus::from_raw(9)))), "signal 9");
    assert_eq!(
        describe_exit(Some(Err(std::io::Error::other("ECHILD")))),
        "exit status already reaped"
    );
    assert_eq!(describe_exit(None), "still running after stdout closed");
}

#[test]
fn agy_exec_script_disables_auto_update_and_dbus_keyring_probes() {
    let script = exec_script(HarnessId::Agy);
    assert!(script.contains("AGY_CLI_DISABLE_AUTO_UPDATE=1"));
    assert!(script.contains("AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1"));
    assert!(script.contains("unset ANTHROPIC_API_KEY"));
}

#[test]
fn claude_effort_maps_thinking_levels_and_appends_flag() {
    assert_eq!(claude_effort_value(ThinkingLevel::Off), None);
    assert_eq!(claude_effort_value(ThinkingLevel::Low), Some("low"));
    assert_eq!(claude_effort_value(ThinkingLevel::Medium), Some("medium"));
    assert_eq!(claude_effort_value(ThinkingLevel::High), Some("high"));
    assert_eq!(claude_effort_value(ThinkingLevel::XHigh), Some("xhigh"));
    let mut args = vec!["claude".to_owned()];
    push_effort(&mut args, claude_effort_value(ThinkingLevel::Off));
    assert_eq!(args, ["claude"]);
    push_effort(&mut args, claude_effort_value(ThinkingLevel::High));
    assert_eq!(args, ["claude", "--effort", "high"]);
}

#[test]
fn transient_harness_failure_matches_network_markers_only() {
    let mut outcome = Outcome {
        error: Some("TypeError: fetch failed".to_owned()),
        ..Outcome::default()
    };
    assert!(is_transient_harness_failure(&outcome, ""));

    outcome.error = None;
    assert!(is_transient_harness_failure(
        &outcome,
        "Error: read ECONNRESET"
    ));
    outcome.stdout_tail = "socket hang up\n".to_owned();
    assert!(is_transient_harness_failure(&outcome, ""));

    outcome.stdout_tail.clear();
    assert!(!is_transient_harness_failure(&outcome, "syntax error"));

    // Completed, cancelled, or auth-required runs never retry.
    outcome.error = Some("ETIMEDOUT".to_owned());
    outcome.done = true;
    assert!(!is_transient_harness_failure(&outcome, ""));
    outcome.done = false;
    outcome.cancelled = true;
    assert!(!is_transient_harness_failure(&outcome, ""));
    outcome.cancelled = false;
    outcome.auth = Some("login".to_owned());
    assert!(!is_transient_harness_failure(&outcome, ""));
}

#[test]
fn a_session_that_is_gone_is_recognized() {
    let failed = |error: &str| Outcome {
        error: Some(error.to_owned()),
        ..Outcome::default()
    };
    let gone = "No conversation found with session ID: 1111";
    assert!(lost_session(&failed(gone), ""));
    assert!(lost_session(&Outcome::default(), gone));
    assert!(lost_session(&failed("conversation c-1 not found"), ""));
    let gone = "no rollout found for thread id 01a2";
    assert!(lost_session(&failed(gone), ""));
    assert!(!lost_session(&failed("quota exceeded"), "file not found"));
    let answered = Outcome {
        emitted_text: true,
        ..failed(gone)
    };
    assert!(!lost_session(&answered, ""));
}

#[test]
fn terminated_marker_needs_a_word_boundary() {
    let mut outcome = Outcome::default();
    assert!(is_transient_harness_failure(
        &outcome,
        "connection terminated"
    ));
    assert!(is_transient_harness_failure(
        &outcome,
        "Process Terminated."
    ));
    assert!(!is_transient_harness_failure(
        &outcome,
        "SyntaxError: unterminated string"
    ));
    outcome.error = Some("unterminated JSON at line 3".to_owned());
    assert!(!is_transient_harness_failure(&outcome, ""));
}

#[test]
fn control_cancel_request_flags_the_run_for_teardown() {
    let mut outcome = Outcome::default();
    cancel_pending(&mut outcome);
    assert!(outcome.cancel_requested);
}

#[test]
fn terminal_error_closes_stdin_even_after_done_or_text() {
    let mut state = LineTerminal::None;
    state = next_terminal(state, &HarnessEvent::Text("hi".to_owned()));
    assert_eq!(state, LineTerminal::None);
    state = next_terminal(state, &HarnessEvent::Done);
    assert_eq!(state, LineTerminal::Done);
    state = next_terminal(state, &HarnessEvent::Error("boom".to_owned()));
    assert_eq!(state, LineTerminal::Error);
    // Subsequent Done does not downgrade Error.
    state = next_terminal(state, &HarnessEvent::Done);
    assert_eq!(state, LineTerminal::Error);
    assert_eq!(
        next_terminal(
            LineTerminal::None,
            &HarnessEvent::AuthRequired("401".to_owned())
        ),
        LineTerminal::Error
    );
}

#[test]
fn guest_start_script_resolves_the_cli_but_prints_nothing_before_it_runs() {
    for id in HarnessId::ALL {
        for token in [None, Some("0123456789abcdef0123456789abcdef")] {
            let script = guest_start_script(exec_script(id), token);
            // A readable error for a program that cannot be found ...
            assert!(script.contains("command -v \"$1\""), "{script}");
            assert!(script.contains("command not found"), "{script}");
            assert!(script.contains("exit 127"), "{script}");
            // ... but resolving, and anything before the CLI runs, is not
            // evidence: nothing is printed to stdout and no marker exists.
            assert!(!script.contains("printf '%s\\n'"), "{script}");
            assert!(!script.contains("__MESA_CLI_START"), "{script}");
            assert!(script.ends_with(exec_script(id)), "{script}");
            // The CLI runs exactly once: `dsh` keeps its wrapper (to print
            // the exit marker) but must still run the CLI a single time.
            let runs =
                script.matches("exec \"$@\"").count() + script.matches("\"$@\"; rc=$?").count();
            assert_eq!(runs, 1, "{script}");
        }
    }
}

#[test]
fn the_launch_token_is_exported_only_when_present_and_just_before_the_exec() {
    let plain = guest_start_script(exec_script(HarnessId::Agy), None);
    assert!(!plain.contains(LAUNCH_TOKEN_ENV), "{plain}");
    let token = "0123456789abcdef0123456789abcdef";
    let script = guest_start_script(exec_script(HarnessId::Agy), Some(token));
    let resolve = script.find("command -v \"$1\"").expect("resolution check");
    let export = script
        .find(&format!(
            "{LAUNCH_TOKEN_ENV}='{token}'; export {LAUNCH_TOKEN_ENV};"
        ))
        .expect("token export");
    let exec = script.rfind("exec \"$@\"").expect("exec");
    assert!(resolve < export && export < exec, "{script}");
    // The token never reaches the CLI's argv.
    assert!(!exec_script(HarnessId::Agy).contains(token));
}

#[test]
fn a_guest_that_never_started_reports_an_actionable_launch_error() {
    let launch_failure = Outcome {
        exit: Some("exit code 127".to_owned()),
        unproven_start: true,
        ..Outcome::default()
    };
    let text = failure_text(
        HarnessId::Agy,
        &launch_failure,
        "sh: 1: exec: agy: not found",
    );
    assert!(
        text.contains("agy did not start inside the guest"),
        "{text}"
    );
    assert!(text.contains("exit code 127"), "{text}");
    assert!(text.contains("Reinstall or update"), "{text}");
    assert!(
        text.contains("agy: not found"),
        "the shell's own error is kept: {text}"
    );
    // 126 (cannot execute) reads the same way.
    let cannot_execute = Outcome {
        exit: Some("exit code 126".to_owned()),
        unproven_start: true,
        ..Outcome::default()
    };
    assert!(failure_text(HarnessId::Claude, &cannot_execute, "").contains("did not start"));
    // A CLI that did start and then died keeps the ordinary text, and so
    // does an ordinary failure of a CLI whose start was never proven.
    for (exit, unproven) in [("exit code 127", false), ("exit code 1", true)] {
        let outcome = Outcome {
            exit: Some(exit.to_owned()),
            unproven_start: unproven,
            ..Outcome::default()
        };
        let text = failure_text(HarnessId::Agy, &outcome, "");
        assert!(!text.contains("did not start"), "{text}");
        assert!(text.contains("without a result event"), "{text}");
    }
}
