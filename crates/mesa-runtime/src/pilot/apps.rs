//! App lifecycle and log tools (`pm`, `am`, `monkey`, `logcat`) via `rish`.

use super::input::shell_quote;
use super::rish::RishOutput;

/// Largest `lines` value accepted by `watch_logs`.
pub const MAX_LOG_LINES: usize = 2000;
/// Default `lines` value for `watch_logs`.
pub const DEFAULT_LOG_LINES: usize = 200;
/// Hard bound on the log text returned to an agent.
pub const MAX_LOG_BYTES: usize = 32 * 1024;

/// Package names never reach a shell unquoted; validate them first.
pub fn valid_package(package: &str) -> bool {
    let package = package.trim();
    !package.is_empty()
        && package.len() <= 256
        && package.contains('.')
        && package
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '_')
}

/// Trim and validate a package name.
fn require_package(package: &str) -> Result<&str, String> {
    let package = package.trim();
    if valid_package(package) {
        Ok(package)
    } else {
        Err(format!("invalid package name: {package}"))
    }
}

/// Accept only a printable component (`pkg/pkg.Class`, `pkg/.Class`).
fn valid_component(component: &str) -> bool {
    !component.is_empty()
        && component.contains('/')
        && component.len() <= 512
        && component
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '$' | '/'))
}

/// Expand an activity shorthand into the full `<pkg>/<Activity>` component.
fn activity_component(package: &str, activity: &str) -> String {
    if activity.contains('/') {
        activity.to_owned()
    } else if activity.contains('.') {
        format!("{package}/{activity}")
    } else {
        format!("{package}/.{activity}")
    }
}

/// `pm install -r <path>` after validating the APK path.
pub fn install_apk_command(path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("install_apk requires a path".to_owned());
    }
    if path.contains('\n') || path.contains('\0') {
        return Err("invalid APK path".to_owned());
    }
    if !path.to_ascii_lowercase().ends_with(".apk") {
        return Err(format!("not an .apk file: {path}"));
    }
    Ok(format!("pm install -r {}", shell_quote(path)))
}

/// `am start` for an explicit activity, else `monkey` for the launcher intent.
pub fn launch_app_command(
    package: &str,
    activity: Option<&str>,
    display_id: Option<u32>,
) -> Result<String, String> {
    let package = require_package(package)?;
    let activity = activity.map(str::trim).filter(|value| !value.is_empty());
    let Some(activity) = activity else {
        return Ok(format!(
            "monkey -p {} -c android.intent.category.LAUNCHER 1",
            shell_quote(package)
        ));
    };
    let component = activity_component(package, activity);
    if !valid_component(&component) {
        return Err(format!("invalid activity: {activity}"));
    }
    let display = match display_id {
        Some(id) => format!(" --display {id}"),
        None => String::new(),
    };
    Ok(format!("am start{display} -n {}", shell_quote(&component)))
}

/// `am force-stop <package>`.
pub fn force_stop_command(package: &str) -> Result<String, String> {
    let package = require_package(package)?;
    Ok(format!("am force-stop {}", shell_quote(package)))
}

/// Parse `pm list packages` output, filtering in Rust (never in the shell).
pub fn parse_packages(output: &str, filter: Option<&str>) -> Vec<String> {
    let filter = filter
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    let mut packages: Vec<String> = Vec::new();
    for line in output.lines() {
        let Some(package) = line.trim().strip_prefix("package:") else {
            continue;
        };
        let package = package.trim();
        if package.is_empty() {
            continue;
        }
        if let Some(filter) = filter.as_ref() {
            if !package.to_ascii_lowercase().contains(filter.as_str()) {
                continue;
            }
        }
        if !packages.iter().any(|existing| existing == package) {
            packages.push(package.to_owned());
        }
    }
    packages.sort();
    packages
}

/// `logcat` for one package plus the crash buffer, always bounded in Rust.
pub fn watch_logs_command(package: &str, lines: usize, crash_only: bool) -> Result<String, String> {
    let package = require_package(package)?;
    let lines = lines.clamp(1, MAX_LOG_LINES);
    if crash_only {
        return Ok(format!("logcat -b crash -d -t {lines}"));
    }
    Ok(format!(
        "logcat --pid=$(pidof {}) -d -t {lines} 2>/dev/null; \
         logcat -b crash -d -t {lines} 2>/dev/null",
        shell_quote(package)
    ))
}

/// Keep the newest tail of a log, never splitting a UTF-8 character.
pub fn bounded_log(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let start = text.len() - max_bytes;
    let start = (start..text.len())
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(0);
    text[start..].to_owned()
}

/// Final `watch_logs` text: stdout plus stderr, bounded to [`MAX_LOG_BYTES`].
pub fn log_output(output: &RishOutput) -> String {
    let combined = output.combined();
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return format!("logcat returned no output (exit {})", output.code);
    }
    bounded_log(trimmed, MAX_LOG_BYTES)
}

#[cfg(test)]
mod tests {
    use super::{
        bounded_log, force_stop_command, install_apk_command, launch_app_command, log_output,
        parse_packages, valid_package, watch_logs_command, MAX_LOG_BYTES,
    };
    use crate::pilot::rish::RishOutput;

    #[test]
    fn install_requires_an_apk_file() {
        assert_eq!(
            install_apk_command("/tmp/app-release.apk"),
            Ok("pm install -r '/tmp/app-release.apk'".to_owned())
        );
        assert!(install_apk_command("/tmp/app.zip").is_err());
        assert!(install_apk_command("  ").is_err());
        assert!(install_apk_command("/tmp/x.apk\nrm -rf /").is_err());
    }

    #[test]
    fn launch_start_and_monkey_commands() {
        assert_eq!(
            launch_app_command("com.thamir.mesa.dev", Some(".MainActivity"), Some(2)),
            Ok("am start --display 2 -n 'com.thamir.mesa.dev/.MainActivity'".to_owned())
        );
        assert_eq!(
            launch_app_command("com.thamir.mesa", None, None),
            Ok("monkey -p 'com.thamir.mesa' -c android.intent.category.LAUNCHER 1".to_owned())
        );
        assert_eq!(
            force_stop_command("com.thamir.mesa.dev"),
            Ok("am force-stop 'com.thamir.mesa.dev'".to_owned())
        );
        assert!(launch_app_command("bad package", None, None).is_err());
        assert!(launch_app_command("com.thamir.mesa", Some(".Main; rm"), None).is_err());
    }

    #[test]
    fn package_listing_filters_in_rust() {
        let output = "package:com.thamir.mesa\npackage:com.thamir.mesa.dev\n\
                      package:com.android.settings\npackage:com.thamir.mesa\n";
        assert_eq!(
            parse_packages(output, None),
            vec![
                "com.android.settings".to_owned(),
                "com.thamir.mesa".to_owned(),
                "com.thamir.mesa.dev".to_owned(),
            ]
        );
        assert_eq!(
            parse_packages(output, Some("MESA")),
            vec![
                "com.thamir.mesa".to_owned(),
                "com.thamir.mesa.dev".to_owned(),
            ]
        );
        assert_eq!(
            parse_packages(output, Some("nothing")),
            Vec::<String>::new()
        );
        assert!(valid_package("com.thamir.mesa.dev"));
        assert!(!valid_package("com.thamir.mesa;id"));
    }

    #[test]
    fn watch_logs_uses_pidof_and_the_crash_buffer() {
        let command = watch_logs_command("com.thamir.mesa.dev", 500, false).expect("command");
        assert!(command.contains("logcat --pid=$(pidof 'com.thamir.mesa.dev') -d -t 500"));
        assert!(command.contains("logcat -b crash -d -t 500"));
        assert_eq!(
            watch_logs_command("com.thamir.mesa", 99_999, true),
            Ok("logcat -b crash -d -t 2000".to_owned())
        );
        assert_eq!(
            watch_logs_command("com.thamir.mesa", 0, true),
            Ok("logcat -b crash -d -t 1".to_owned())
        );
    }

    #[test]
    fn logs_are_bounded_and_keep_the_newest_tail() {
        let huge = "x".repeat(MAX_LOG_BYTES + 100);
        let text = bounded_log(&huge, MAX_LOG_BYTES);
        assert_eq!(text.len(), MAX_LOG_BYTES);
        // A multi-byte boundary is never split.
        let unicode = "ڕ".repeat(MAX_LOG_BYTES);
        let bounded = bounded_log(&unicode, 1000);
        assert!(bounded.len() <= 1000);
        assert!(bounded.chars().all(|ch| ch == 'ڕ'));

        let empty = RishOutput {
            code: 0,
            stdout: Vec::new(),
            stderr: String::new(),
        };
        assert!(log_output(&empty).contains("no output"));
        let visible = RishOutput {
            code: 0,
            stdout: b"FATAL EXCEPTION: main\n".to_vec(),
            stderr: "W WebView: console error".to_owned(),
        };
        assert!(log_output(&visible).contains("FATAL EXCEPTION"));
        assert!(log_output(&visible).contains("WebView"));
    }
}
