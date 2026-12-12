use super::{
    askpass_ready, dns_ok, elapsed_ms, format_report, page_size_verdict, parse_pagesize,
    protected_uninstall_probe, DeviceSelfTestState, StepOutcome,
};
use mesa_proto::{DeviceSelfTestStatus, DeviceSelfTestStep};
use std::time::Instant;

fn step(name: &str, status: DeviceSelfTestStatus, ms: u64, detail: &str) -> DeviceSelfTestStep {
    DeviceSelfTestStep {
        step: name.to_owned(),
        status,
        ms,
        detail: detail.to_owned(),
    }
}

#[test]
fn state_machine_single_flight_and_upsert() {
    let mut state = DeviceSelfTestState::default();
    assert!(!state.is_running());
    assert!(state.begin(vec!["app: com.thamir.mesa".to_owned()]));
    // Second start while running is rejected (single-flight slot kept).
    assert!(!state.begin(vec!["app: other".to_owned()]));
    assert!(state.is_running());
    // Running then verdict upserts into one row, order preserved.
    state.record(step("keystore", DeviceSelfTestStatus::Running, 0, ""));
    state.record(step("pilot", DeviceSelfTestStatus::Running, 0, ""));
    state.record(step(
        "keystore",
        DeviceSelfTestStatus::Pass,
        12,
        "sentinel ok",
    ));
    let (info, steps) = state.finish().expect("run was live");
    assert_eq!(info, vec!["app: com.thamir.mesa".to_owned()]);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].step, "keystore");
    assert_eq!(steps[0].status, DeviceSelfTestStatus::Pass);
    // A step left Running at finish becomes a failure.
    assert_eq!(steps[1].status, DeviceSelfTestStatus::Fail);
    assert!(!state.is_running());
    // Duplicate completion is a no-op (returns None).
    assert!(state.finish().is_none());
    // The slot is free for the next run.
    assert!(state.begin(Vec::new()));
    state.reset();
    assert!(!state.is_running());
}

#[test]
fn report_formatter_counts_and_includes_device_info() {
    let steps = vec![
        step("keystore", DeviceSelfTestStatus::Pass, 42, "sentinel ok"),
        step("proot_env", DeviceSelfTestStatus::Fail, 7, "PAGESIZE=4096"),
        step(
            "pilot",
            DeviceSelfTestStatus::Skip,
            0,
            "Shizuku not connected",
        ),
    ];
    let markdown = format_report(&["app: com.thamir.mesa".to_owned()], &steps);
    assert!(
        markdown.contains("# Mesa Full Device Self-Test"),
        "{markdown}"
    );
    assert!(markdown.contains("- app: com.thamir.mesa"), "{markdown}");
    assert!(
        markdown.contains("- pass `keystore` (42 ms) — sentinel ok"),
        "{markdown}"
    );
    assert!(markdown.contains("- fail `proot_env` (7 ms)"), "{markdown}");
    assert!(markdown.contains("- skip `pilot` (0 ms)"), "{markdown}");
    assert!(
        markdown.contains("pass 1 · fail 1 · skip 1 · total 49 ms"),
        "{markdown}"
    );
    assert!(markdown.contains("No LLM calls were made"), "{markdown}");
}

#[test]
fn step_outcomes_map_to_statuses() {
    assert_eq!(
        StepOutcome::Pass("a".to_owned()).parts(),
        (DeviceSelfTestStatus::Pass, "a".to_owned())
    );
    assert_eq!(
        StepOutcome::Fail("b".to_owned()).parts().0,
        DeviceSelfTestStatus::Fail
    );
    assert_eq!(
        StepOutcome::Skip("c".to_owned()).parts().0,
        DeviceSelfTestStatus::Skip
    );
}

#[test]
fn env_probe_parsers_read_marker_lines() {
    let output = "PAGESIZE=16384\nDNS_OK getent\nASKPass_OK helper\n";
    assert_eq!(parse_pagesize(output), Some(16384));
    assert!(dns_ok(output));
    assert!(askpass_ready(output));
    let bare = "PAGESIZE=none\nDNS_FAIL\nASKPass_FAIL\npassword=hunter2\n";
    assert_eq!(parse_pagesize(bare), None);
    assert!(!dns_ok(bare));
    assert!(!askpass_ready(bare));
    assert_eq!(parse_pagesize(""), None);
}

#[test]
fn page_size_matches_host_kernel() {
    assert!(page_size_verdict(Some(4096), 4096).0);
    assert!(page_size_verdict(Some(16384), 16384).0);
    assert!(!page_size_verdict(Some(4096), 16384).0);
    assert!(!page_size_verdict(Some(16384), 4096).0);
    assert!(!page_size_verdict(None, 4096).0);
    assert!(!page_size_verdict(Some(8192), 8192).0);
    let (ok, text) = page_size_verdict(Some(4096), 4096);
    assert!(ok);
    assert!(text.contains("matches host 4096"), "{text}");
}

#[test]
fn protected_uninstall_is_refused_locally() {
    match protected_uninstall_probe() {
        StepOutcome::Pass(detail) => {
            assert!(detail.contains("refused"), "{detail}");
        }
        _ => panic!("protected uninstall must be refused before any host call"),
    }
}

#[test]
fn elapsed_ms_is_monotonic_and_small() {
    let started = Instant::now();
    assert!(elapsed_ms(started) < 1000);
}
