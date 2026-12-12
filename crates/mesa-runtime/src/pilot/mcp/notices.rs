//! User-facing notices and output rendering for pilot tool results.

use super::*;

/// Whether a `uiautomator dump` result is the unavailable case: a
/// non-zero exit (124/137 from a timeout kill, or any failure) that
/// produced no XML at all — the `&& cat` in [`ui_tree::UI_DUMP_COMMAND`]
/// guarantees no stale file is hiding behind the empty stdout.
pub(super) fn ui_dump_unavailable(code: i32, xml: &str) -> bool {
    code != 0 && xml.trim().is_empty()
}

/// Non-error `ToolOutcome` text for the unavailable dump case.
pub(super) fn ui_dump_unavailable_notice(code: i32, elapsed_ms: u64) -> String {
    format!(
        "ui_snapshot unavailable: animations prevented uiautomator idle; \
         inspect with screenshot/capture_burst (exit {code}, {elapsed_ms}ms)"
    )
}

/// Notice for an unavailable dump, honest about the cause: only the
/// timeout-kill codes (124/137) blame animations starving
/// `uiautomator` idle; any other failure (crash, permission) surfaces
/// the command's real output tail instead of guessing.
pub(super) fn ui_dump_notice(code: i32, elapsed_ms: u64, detail: &str) -> String {
    if code == 124 || code == 137 {
        return ui_dump_unavailable_notice(code, elapsed_ms);
    }
    let detail = detail.trim();
    if detail.is_empty() {
        return format!(
            "ui_snapshot unavailable: uiautomator dump failed (exit {code}, {elapsed_ms}ms)"
        );
    }
    format!(
        "ui_snapshot unavailable: uiautomator dump failed (exit {code}, {elapsed_ms}ms): {}",
        apps::bounded_log(detail, 400)
    )
}

/// Whether a rendered runner error is a command timeout (phase token or
/// the persistent runner's device-timeout detail).
pub(super) fn is_pilot_command_timeout(err: &str) -> bool {
    err.contains("command_timeout") || err.contains("device-side timeout")
}

/// Whole milliseconds elapsed since `started`, saturated.
pub(super) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Human-readable command result, bounded for the control lane.
pub(super) fn render_output(output: &RishOutput) -> String {
    let combined = output.combined();
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return format!("exit {}", output.code);
    }
    format!(
        "exit {}\n{}",
        output.code,
        apps::bounded_log(trimmed, apps::MAX_LOG_BYTES)
    )
}

/// Echo the command plus its result, bounded per line.
pub(super) fn describe(command: &str, output: &RishOutput) -> String {
    let combined = output.combined();
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return format!("{command} -> exit {}", output.code);
    }
    format!(
        "{command} -> exit {}: {}",
        output.code,
        apps::bounded_log(trimmed, MAX_COMMAND_BYTES)
    )
}
