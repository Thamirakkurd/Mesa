//! App lifecycle and log tools (`pm`, `am`, `monkey`, `logcat`) via `rish`.

use std::time::Duration;

use mesa_core::pilot_safety;

use super::rish::RishOutput;
use crate::util::shell::shell_quote;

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

/// Common Android packages for friendly app names the user is likely to say.
///
/// Keys are lowercase and matched case-insensitively against the spoken name
/// (`"YouTube"`, `"Play Store"`, ...); values are candidate package ids, most
/// preferred first. A candidate is only used when it is really installed, so a
/// name can never launch a different app that merely shares a word with it.
pub const KNOWN_APP_PACKAGES: &[(&str, &[&str])] = &[
    ("facebook", &["com.facebook.katana", "com.facebook.lite"]),
    ("messenger", &["com.facebook.orca"]),
    (
        "youtube",
        &[
            "com.google.android.youtube",
            "app.revanced.android.youtube",
            "app.rvx.android.youtube",
        ],
    ),
    ("youtube music", &["com.google.android.apps.youtube.music"]),
    (
        "tiktok",
        &["com.zhiliaoapp.musically", "com.ss.android.ugc.trill"],
    ),
    ("x", &["com.twitter.android"]),
    ("twitter", &["com.twitter.android"]),
    ("instagram", &["com.instagram.android"]),
    ("whatsapp", &["com.whatsapp", "com.whatsapp.w4b"]),
    (
        "telegram",
        &["org.telegram.messenger", "org.telegram.messenger.web"],
    ),
    ("chrome", &["com.android.chrome"]),
    (
        "firefox",
        &[
            "org.mozilla.firefox",
            "org.mozilla.firefox_beta",
            "org.mozilla.fenix",
        ],
    ),
    ("settings", &["com.android.settings"]),
    ("camera", &["com.android.camera"]),
    ("files", &["com.google.android.documentsui"]),
    ("play store", &["com.android.vending"]),
    ("gmail", &["com.google.android.gm"]),
    ("maps", &["com.google.android.apps.maps"]),
    ("calculator", &["com.google.android.calculator"]),
];

/// Candidate packages a spoken app name maps to, most preferred first.
pub fn known_app_packages(name: &str) -> Option<&'static [&'static str]> {
    let name = name.trim().to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    KNOWN_APP_PACKAGES
        .iter()
        .find(|(app, _)| *app == name)
        .map(|(_, packages)| *packages)
}

/// The first curated package for a spoken app name, when it is well known.
pub fn known_app_package(name: &str) -> Option<&'static str> {
    known_app_packages(name).and_then(|packages| packages.first().copied())
}

/// Resolve `open <target>` to one installed package id.
///
/// Order: an explicit package id, then the curated alias list (exact label
/// wins over a substring guess, so "Facebook" is `com.facebook.katana` and not
/// `com.facebook.orca`), then a whole-word search over installed packages. A
/// name that resolves to nothing installed is an explicit error, never a
/// silent `Done`.
pub fn resolve_open_target(target: &str, packages: &[String]) -> Result<String, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("open: empty target".to_owned());
    }
    let installed = |package: &str| packages.iter().any(|p| p == package);
    if looks_like_package(target) {
        if installed(target) {
            return Ok(target.to_owned());
        }
        return Err(format!("App '{target}' is not installed."));
    }
    if let Some(candidates) = known_app_packages(target) {
        if let Some(package) = candidates.iter().find(|package| installed(package)) {
            return Ok((*package).to_owned());
        }
        return Err(format!("App '{target}' is not installed."));
    }
    match best_package_match(packages, target) {
        Some(package) => Ok(package),
        None => Err(format!("App '{target}' is not installed.")),
    }
}

/// Whether `target` is already a package id (`com.google.android.youtube`)
/// rather than a human app name (`"YouTube"`).
pub fn looks_like_package(target: &str) -> bool {
    let target = target.trim();
    !target.contains(' ') && target.contains('.') && valid_package(target)
}

/// Whether `target` is a web URL to hand to the VIEW intent.
pub fn looks_like_url(target: &str) -> bool {
    let target = target.trim().to_ascii_lowercase();
    target.starts_with("http://") || target.starts_with("https://")
}

/// Best installed package matching a friendly app name.
///
/// Tries the whole name, then each word of it, as a case-insensitive
/// substring of the package id, preferring whole-segment matches (a needle
/// surrounded by `.` or the ends of the id) over loose substrings. Ties prefer
/// the shortest package id, so the app itself wins over a plugin of it
/// (`com.spotify.music` over `com.spotify.music.widget`).
pub fn best_package_match(packages: &[String], name: &str) -> Option<String> {
    let name = name.trim().to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    let mut needles: Vec<String> = vec![name.clone()];
    needles.extend(
        name.split_whitespace()
            .filter(|word| word.len() >= 2 && *word != name)
            .map(str::to_owned),
    );
    for needle in needles {
        // Whole-word hits first, then any substring hit.
        for whole_word in [true, false] {
            let hit = packages
                .iter()
                .filter(|package| {
                    let package = package.to_ascii_lowercase();
                    if whole_word {
                        package_segments(&package).any(|segment| segment == needle)
                    } else {
                        package.contains(&needle)
                    }
                })
                .min_by_key(|package| package.len());
            if let Some(package) = hit {
                return Some(package.clone());
            }
        }
    }
    None
}

/// The `.`-separated segments of a package id.
fn package_segments(package: &str) -> impl Iterator<Item = &str> {
    package.split('.').filter(|segment| !segment.is_empty())
}

/// `am start -a android.intent.action.VIEW -d <url>` for a web link.
pub fn view_url_command(url: &str) -> Result<String, String> {
    if !looks_like_url(url) {
        return Err(format!("not a web URL: {url}"));
    }
    Ok(format!(
        "am start -a android.intent.action.VIEW -d {}",
        shell_quote(url.trim())
    ))
}

/// `am start -a <action> [-d <data>]` for an intent already validated by
/// `mesa_core::assistant::intents`.
pub fn intent_command(action: &str, data: Option<&str>) -> String {
    intent_command_on_display(action, data, None)
}

/// As [`intent_command`], optionally targeting an off-screen VirtualDisplay.
pub fn intent_command_on_display(
    action: &str,
    data: Option<&str>,
    display_id: Option<u32>,
) -> String {
    let display = display_id
        .filter(|id| *id > 0)
        .map(|id| format!(" --display {id}"))
        .unwrap_or_default();
    match data.map(str::trim).filter(|s| !s.is_empty()) {
        Some(uri) => format!("am start{display} -a {action} -d {}", shell_quote(uri)),
        None => format!("am start{display} -a {action}"),
    }
}

/// Launch a package's launcher activity on a specific VirtualDisplay (`--display <id>`).
pub fn launch_app_on_display_command(package: &str, display_id: u32) -> Result<String, String> {
    let pkg = require_package(package)?;
    if display_id == 0 {
        return launch_app_command(pkg, None, None);
    }
    Ok(format!(
        "am start --display {display_id} -a android.intent.action.MAIN \
         -c android.intent.category.LAUNCHER -p {pkg}"
    ))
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

/// Largest APK streamed through `rish` stdin (512 MiB).
pub const MAX_APK_BYTES: u64 = 512 * 1024 * 1024;
/// Host-side staging directory handed to `pm install`; never an app-private
/// path.
pub const INSTALL_STAGING_DIR: &str = "/data/local/tmp";

/// Unpredictable per-install staging path.
///
/// The APK is staged under a fresh random name on every install, created
/// with `umask 077`, so a pre-existing file planted in the shared
/// `/data/local/tmp` directory can never be installed by mistake.
pub fn install_staging_path() -> String {
    format!(
        "{INSTALL_STAGING_DIR}/mesa-pilot-{}.apk",
        super::stage_server::new_stage_token()
    )
}

/// Create `staging` privately (`umask 077`) and empty it.
pub fn staging_truncate_command(staging: &str) -> String {
    format!("umask 077; : > {staging}")
}
/// Host command that reports the resumed (foreground) activity.
pub const CURRENT_ACTIVITY_COMMAND: &str =
    "dumpsys activity activities | grep -E \"mResumedActivity|topResumedActivity\"";
/// Fully-qualified Mesa activity started by `return_to_mesa`.
pub const MAIN_ACTIVITY: &str = "com.thamir.mesa.MainActivity";

/// Validate an `install_apk` path argument before translation.
pub fn validate_apk_path(path: &str) -> Result<&str, String> {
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
    Ok(path)
}

/// Exact host command for a stdin-streamed install.
///
/// The APK bytes arrive on stdin, are written to the shell-owned staging
/// path, installed from there, and the staging file is always removed. The
/// install exit code is preserved as the command's exit code.
pub fn install_apk_stdin_command() -> String {
    install_apk_stdin_command_at(&install_staging_path())
}

/// As [`install_apk_stdin_command`], staging at `staging`.
pub fn install_apk_stdin_command_at(staging: &str) -> String {
    format!(
        "umask 077; cat > {staging} && pm install -r -t {staging}; \
         rc=$?; rm -f {staging}; exit $rc"
    )
}

/// Exact host command that installs an already-staged APK.
///
/// The persistent runner uploads the APK in base64 chunks to
/// [`INSTALL_STAGING_DIR`] first, so this command only runs `pm install`
/// on that staging path and always removes it, preserving the install
/// exit code as the command's exit code.
pub fn install_staged_command(staging: &str) -> String {
    format!("pm install -r -t {staging}; rc=$?; rm -f {staging}; exit $rc")
}

/// Whether `pm install` output reports a signing-certificate clash.
pub fn is_update_incompatible(output: &str) -> bool {
    output.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE")
}

/// Conflicting package named by an incompatible-install failure.
///
/// Handles the shapes `pm` prints, e.g. `Package <pkg> signatures do not
/// match ...` and `Existing package <pkg> ...`; anything else is `None`.
pub fn parse_incompatible_package(output: &str) -> Option<String> {
    let tokens: Vec<&str> = output.split_whitespace().collect();
    for pair in tokens.windows(2) {
        let marker = pair[0].trim_matches(|ch| matches!(ch, '[' | ']' | '(' | ')' | ',' | ';'));
        if !marker.eq_ignore_ascii_case("package") {
            continue;
        }
        let candidate = pair[1]
            .trim_matches(|ch| matches!(ch, '[' | ']' | '(' | ')' | ',' | ';' | ':' | '"' | '\''));
        if valid_package(candidate) {
            return Some(candidate.to_owned());
        }
    }
    None
}

/// Uninstall command for `<package>` after validation and the blocklist.
///
/// Protected packages (Mesa itself, Shizuku/Shevery, Android system) are
/// refused here as well as at the MCP layer, so no caller can build an
/// uninstall command for them.
pub fn uninstall_command(package: &str) -> Result<String, String> {
    let package = package.trim();
    if let Some(reason) = pilot_safety::protected_reason(package) {
        return Err(format!("refused: {package} is protected ({reason})"));
    }
    if !super::rish::valid_app_id(package) {
        return Err(format!("invalid package name: {package}"));
    }
    Ok(format!("pm uninstall {}", shell_quote(package)))
}

/// `dumpsys package <pkg> | grep -E "versionName|versionCode"` after validation.
pub fn dumpsys_package_command(package: &str) -> Result<String, String> {
    let package = require_package(package)?;
    Ok(format!(
        "dumpsys package {} | grep -E \"versionName|versionCode\"",
        shell_quote(package)
    ))
}

/// Extract one `key=value` token (first whitespace-delimited value) from text.
fn version_value(text: &str, key: &str) -> Option<String> {
    let marker = format!("{key}=");
    let start = text.find(&marker)? + marker.len();
    let value: String = text[start..]
        .chars()
        .take_while(|ch| !ch.is_whitespace() && *ch != ';')
        .collect();
    let value = value.trim_end_matches(',').trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

/// Parse `(versionName, versionCode)` out of `dumpsys package` grep output.
pub fn parse_dumpsys_version(text: &str) -> Option<(String, String)> {
    let version_name = version_value(text, "versionName")?;
    let version_code = version_value(text, "versionCode")?;
    Some((version_name, version_code))
}

/// Package named by `pm install` output, falling back to the caller's hint.
///
/// `pm` does not always print the package, so an explicit valid `package`
/// argument is the fallback; garbage tokens never qualify.
pub fn parse_installed_package(output: &str, fallback: Option<&str>) -> Option<String> {
    for raw in output.split_whitespace() {
        let token = raw.trim_matches(|ch| matches!(ch, '[' | ']' | '(' | ')' | ',' | ';'));
        let candidate = token.strip_prefix("package:").unwrap_or(token);
        if valid_package(candidate) {
            return Some(candidate.to_owned());
        }
    }
    fallback
        .map(str::trim)
        .filter(|candidate| valid_package(candidate))
        .map(str::to_owned)
}

/// Parse the resumed/top activity component (`pkg/.Class`) from dumpsys text.
pub fn parse_resumed_activity(text: &str) -> Option<String> {
    for line in text.lines() {
        if !line.contains("mResumedActivity") && !line.contains("topResumedActivity") {
            continue;
        }
        for raw in line.split_whitespace() {
            let token = raw.trim_matches(|ch| matches!(ch, '{' | '}' | ',' | ';'));
            let candidate = match token.rfind('=') {
                Some(index) => &token[index + 1..],
                None => token,
            };
            let candidate = candidate.trim_end_matches('}');
            let is_component = candidate
                .split_once('/')
                .is_some_and(|(package, _class)| valid_package(package));
            if is_component {
                return Some(candidate.to_owned());
            }
        }
    }
    None
}

/// `<app_id>/com.thamir.mesa.MainActivity` for either build flavor.
///
/// The class is fully qualified on purpose: the release activity name does
/// not resolve under the `.dev` application id.
pub fn return_to_mesa_component(app_id: &str) -> String {
    let app_id = app_id.trim();
    let app_id = if valid_package(app_id) {
        app_id
    } else {
        super::rish::DEFAULT_APP_ID
    };
    format!("{app_id}/{MAIN_ACTIVITY}")
}

/// `am start -n <app_id>/com.thamir.mesa.MainActivity --activity-reorder-to-front`.
pub fn return_to_mesa_command(app_id: &str) -> String {
    format!(
        "am start -n {} --activity-reorder-to-front",
        return_to_mesa_component(app_id)
    )
}

/// `am start -W` (waits until the activity is drawn) for an explicit
/// activity, else the launcher activity resolved on-device with
/// `cmd package resolve-activity`, falling back to `monkey` when nothing
/// resolves. `display_id` applies to both `am start` paths.
pub fn launch_app_command(
    package: &str,
    activity: Option<&str>,
    display_id: Option<u32>,
) -> Result<String, String> {
    let package = require_package(package)?;
    let display = match display_id {
        Some(id) => format!(" --display {id}"),
        None => String::new(),
    };
    let activity = activity.map(str::trim).filter(|value| !value.is_empty());
    let Some(activity) = activity else {
        let quoted = shell_quote(package);
        return Ok(format!(
            "c=$(cmd package resolve-activity --brief -a android.intent.action.MAIN \
             -c android.intent.category.LAUNCHER {quoted} 2>/dev/null | tail -n 1); \
             case \"$c\" in */*) am start -W{display} -n \"$c\";; \
             *) monkey -p {quoted} -c android.intent.category.LAUNCHER 1;; esac"
        ));
    };
    let component = activity_component(package, activity);
    if !valid_component(&component) {
        return Err(format!("invalid activity: {activity}"));
    }
    Ok(format!(
        "am start -W{display} -n {}",
        shell_quote(&component)
    ))
}

/// `settings get system accelerometer_rotation; settings get system user_rotation`.
pub const ROTATION_GET_COMMAND: &str =
    "settings get system accelerometer_rotation; settings get system user_rotation";
/// `settings put system accelerometer_rotation N; settings put system user_rotation N` (value from a `<0|1>:<rotation>` snapshot).
pub const ROTATION_PUT_PREFIX: &str = "settings put system accelerometer_rotation ";
/// Parse `<accel>\n<rotation>` lines (`0|1` then `0..3`) from [`ROTATION_GET_COMMAND`].
pub fn parse_rotation_snapshot(output: &str) -> Option<(u8, u8)> {
    let mut values = output
        .lines()
        .filter_map(|line| line.trim().parse::<i64>().ok());
    let accel = values.next()?;
    let rotation = values.next()?;
    if (0..=1).contains(&accel) && (0..=3).contains(&rotation) {
        Some((accel as u8, rotation as u8))
    } else {
        None
    }
}
pub fn rotation_restore_command(snapshot: &str) -> Option<String> {
    let (accel, rotation) = snapshot
        .split_once(':')
        .and_then(|(a, r)| Some((a.trim().parse::<u8>().ok()?, r.trim().parse::<u8>().ok()?)))?;
    if accel > 1 || rotation > 3 {
        return None;
    }
    Some(format!(
        "settings put system accelerometer_rotation {accel}; settings put system user_rotation {rotation}"
    ))
}

/// `am force-stop <package>`.
pub fn force_stop_command(package: &str) -> Result<String, String> {
    let package = require_package(package)?;
    Ok(format!("am force-stop {}", shell_quote(package)))
}

/// Host request asking the Android `PackageManager` to resolve a spoken app
/// name against the real launcher labels.
///
/// The host answers through `nativePilotAction("resolve_app_reply\t<name>\t<pkg>")`,
/// which [`complete_label_lookup`] applies. Label search is the accurate path
/// (`"Facebook"` is `com.facebook.katana`, not `com.facebook.orca`), but it is
/// best-effort: a missing host answer just falls back to the curated map.
pub const RESOLVE_APP_HOST_REQUEST: &str = "resolve_app";

/// How long a label lookup waits for the host before giving up.
pub const LABEL_LOOKUP_TIMEOUT: Duration = Duration::from_millis(1000);

/// Pending label lookups, keyed by the lowercase spoken name.
static PENDING_LABELS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<String>>>,
> = std::sync::OnceLock::new();

fn pending_labels() -> &'static std::sync::Mutex<
    std::collections::HashMap<String, tokio::sync::oneshot::Sender<String>>,
> {
    PENDING_LABELS.get_or_init(Default::default)
}

static NEXT_LABEL_REQ_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Register a lookup for `name` under a unique correlation ID so concurrent
/// lookups for the same app name never overwrite each other.
pub fn register_label_lookup_correlated() -> (String, tokio::sync::oneshot::Receiver<String>) {
    let id = format!(
        "lr-{}",
        NEXT_LABEL_REQ_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let rx = register_label_lookup(&id);
    (id, rx)
}

/// Register a lookup for `name` and hand back the receiver for the answer.
pub fn register_label_lookup(name: &str) -> tokio::sync::oneshot::Receiver<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    pending_labels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(name.trim().to_ascii_lowercase(), tx);
    rx
}

/// Deliver a host answer; false when nothing was waiting for that name.
pub fn complete_label_lookup(name: &str, package: &str) -> bool {
    let sender = pending_labels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&name.trim().to_ascii_lowercase());
    match sender {
        Some(tx) => tx.send(package.trim().to_owned()).is_ok(),
        None => false,
    }
}

/// Drop a lookup that timed out, so a late answer has nobody to wake.
pub fn forget_label_lookup(name: &str) {
    pending_labels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&name.trim().to_ascii_lowercase());
}

/// `pm list packages`; filtering happens in Rust via [`parse_packages`].
pub const LIST_PACKAGES_COMMAND: &str = "pm list packages";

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

/// Parse `pidof` output (whitespace-separated pids) into pid values.
///
/// Non-numeric tokens and pid `0` are ignored; `pidof` prints nothing for a
/// package that is not running, which parses to an empty list.
pub fn parse_pids(text: &str) -> Vec<u32> {
    text.split_whitespace()
        .filter_map(|token| token.parse::<u32>().ok())
        .filter(|pid| *pid > 0)
        .collect()
}

/// `pidof <package>` after validation; phase one of `watch_logs`.
pub fn pidof_command(package: &str) -> Result<String, String> {
    let package = require_package(package)?;
    Ok(format!("pidof {}", shell_quote(package)))
}

/// Crash-buffer-only `logcat`, bounded to `lines` (clamped).
pub fn crash_only_command(lines: usize) -> String {
    format!("logcat -b crash -d -t {}", lines.clamp(1, MAX_LOG_LINES))
}

/// `logcat` for one package from its already-resolved `pids`, plus the
/// crash buffer. One pid reads that pid directly; several pids (main
/// process plus e.g. a WebView renderer) read each pid under its own
/// `--- pid <pid> ---` header; zero pids (the app already crashed or
/// exited) falls back to the crash buffer plus the main buffer filtered
/// by package name, under a not-running header. Errors are never
/// suppressed with `2>/dev/null`.
pub fn watch_logs_command(package: &str, pids: &[u32], lines: usize) -> String {
    let lines = lines.clamp(1, MAX_LOG_LINES);
    match pids {
        [] => {
            let header = shell_quote(&format!("--- {package} is not running (no pid found) ---"));
            format!(
                "echo {header}; {}; logcat -d -t {lines} | grep -F {}",
                crash_only_command(lines),
                shell_quote(package)
            )
        }
        [pid] => format!(
            "logcat -d -t {lines} --pid={pid}; {}",
            crash_only_command(lines)
        ),
        many => {
            let mut parts: Vec<String> = Vec::with_capacity(many.len() * 2 + 1);
            for pid in many {
                parts.push(format!("echo '--- pid {pid} ---'"));
                parts.push(format!("logcat -d -t {lines} --pid={pid}"));
            }
            parts.push(crash_only_command(lines));
            parts.join("; ")
        }
    }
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

/// Final `watch_logs` text: stdout plus stderr, ANSI-stripped and bounded
/// to [`MAX_LOG_BYTES`] with the shared head+tail compaction so both the
/// first lines and the newest tail survive a long log.
pub fn log_output(output: &RishOutput) -> String {
    let combined = output.combined();
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return format!("logcat returned no output (exit {})", output.code);
    }
    crate::provider::quota::head_tail_truncate(trimmed, MAX_LOG_BYTES)
}

#[cfg(test)]
mod tests {
    use super::{
        best_package_match, bounded_log, crash_only_command, dumpsys_package_command,
        force_stop_command, install_apk_stdin_command, install_apk_stdin_command_at,
        install_staged_command, install_staging_path, is_update_incompatible, known_app_package,
        launch_app_command, log_output, looks_like_package, looks_like_url, parse_dumpsys_version,
        parse_incompatible_package, parse_installed_package, parse_packages, parse_pids,
        parse_resumed_activity, pidof_command, resolve_open_target, return_to_mesa_command,
        return_to_mesa_component, uninstall_command, valid_package, validate_apk_path,
        view_url_command, watch_logs_command, CURRENT_ACTIVITY_COMMAND, MAX_LOG_BYTES,
    };
    use crate::pilot::rish::RishOutput;
    use crate::util::shell::shell_quote;

    #[test]
    fn install_requires_an_apk_file_and_streams_over_stdin() {
        assert_eq!(
            validate_apk_path("/workspace/app-release.apk"),
            Ok("/workspace/app-release.apk")
        );
        assert!(validate_apk_path("/tmp/app.zip").is_err());
        assert!(validate_apk_path("  ").is_err());
        assert!(validate_apk_path("/tmp/x.apk\nrm -rf /").is_err());
        // Exact stdin install command: bytes land on the shell-owned staging
        // path, never on an app-private path handed to `pm`.
        let staging = install_staging_path();
        assert_eq!(
            install_apk_stdin_command_at(&staging),
            format!(
                "umask 077; cat > {staging} && pm install -r -t {staging}; \
                 rc=$?; rm -f {staging}; exit $rc"
            )
        );
        // Each install gets its own random staging path.
        let command = install_apk_stdin_command();
        let own = command
            .strip_prefix("umask 077; cat > ")
            .and_then(|rest| rest.split(' ').next())
            .expect("staging path");
        assert_ne!(own, staging);
        assert_eq!(command, install_apk_stdin_command_at(own));
        // The persistent runner's staged variant installs the already
        // uploaded file at the same staging path and always removes it.
        assert_eq!(
            install_staged_command(&staging),
            format!("pm install -r -t {staging}; rc=$?; rm -f {staging}; exit $rc")
        );
        assert_eq!(
            dumpsys_package_command("com.thamir.mesa.dev").expect("dumpsys command"),
            "dumpsys package 'com.thamir.mesa.dev' | grep -E \"versionName|versionCode\""
        );
        assert!(dumpsys_package_command("bad package").is_err());
    }

    #[test]
    fn dumpsys_version_and_installed_package_parse() {
        let text = "versionCode=42 minSdk=24 targetSdk=35\nversionName=1.2.3\n";
        assert_eq!(
            parse_dumpsys_version(text),
            Some(("1.2.3".to_owned(), "42".to_owned()))
        );
        assert_eq!(parse_dumpsys_version("versionName=1.2.3\n"), None);
        assert_eq!(parse_dumpsys_version(""), None);

        assert_eq!(
            parse_installed_package("Success\npackage:com.thamir.mesa.dev\n", None),
            Some("com.thamir.mesa.dev".to_owned())
        );
        assert_eq!(
            parse_installed_package("Success", Some("com.example.app")),
            Some("com.example.app".to_owned())
        );
        assert_eq!(parse_installed_package("Success", Some("bad pkg")), None);
        assert_eq!(parse_installed_package("Success", None), None);
    }

    #[test]
    fn resumed_activity_and_return_to_mesa_parse() {
        let top = "topResumedActivity=ActivityRecord{9f2c u0 \
                   com.example.app/.MainActivity t42}\n";
        assert_eq!(
            parse_resumed_activity(top),
            Some("com.example.app/.MainActivity".to_owned())
        );
        let resumed = "mResumedActivity: ActivityRecord{9f2c u0 \
                       com.thamir.mesa.dev/com.thamir.mesa.MainActivity t42}\n";
        assert_eq!(
            parse_resumed_activity(resumed),
            Some("com.thamir.mesa.dev/com.thamir.mesa.MainActivity".to_owned())
        );
        assert_eq!(parse_resumed_activity("nothing here"), None);
        assert!(CURRENT_ACTIVITY_COMMAND.contains("dumpsys activity activities"));
        assert!(CURRENT_ACTIVITY_COMMAND.contains("mResumedActivity|topResumedActivity"));

        // The dev flavor keeps its own application id but the fully
        // qualified release activity class.
        assert_eq!(
            return_to_mesa_component("com.thamir.mesa.dev"),
            "com.thamir.mesa.dev/com.thamir.mesa.MainActivity"
        );
        assert_eq!(
            return_to_mesa_command("com.thamir.mesa.dev"),
            "am start -n com.thamir.mesa.dev/com.thamir.mesa.MainActivity \
             --activity-reorder-to-front"
        );
        assert_eq!(
            return_to_mesa_command("com.thamir.mesa"),
            "am start -n com.thamir.mesa/com.thamir.mesa.MainActivity \
             --activity-reorder-to-front"
        );
    }

    #[test]
    fn launch_start_and_monkey_commands() {
        assert_eq!(
            launch_app_command("com.thamir.mesa.dev", Some(".MainActivity"), Some(2)),
            Ok("am start -W --display 2 -n 'com.thamir.mesa.dev/.MainActivity'".to_owned())
        );
        // No activity: resolve the launcher activity on-device, start it
        // with `am start -W` (honouring the display) and only fall back to
        // `monkey` when nothing resolves.
        let resolved = "c=$(cmd package resolve-activity --brief -a android.intent.action.MAIN \
             -c android.intent.category.LAUNCHER 'com.thamir.mesa' 2>/dev/null | tail -n 1); \
             case \"$c\" in */*) am start -W --display 1 -n \"$c\";; \
             *) monkey -p 'com.thamir.mesa' -c android.intent.category.LAUNCHER 1;; esac";
        assert_eq!(
            launch_app_command("com.thamir.mesa", None, Some(1)),
            Ok(resolved.to_owned())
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
    fn incompatible_detection_and_package_parsing() {
        let failure = "Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Package \
                       com.bim.kmlgenerator signatures do not match previously \
                       installed version; ignoring!]";
        assert!(is_update_incompatible(failure));
        assert!(!is_update_incompatible("Success"));
        assert!(!is_update_incompatible(""));
        assert_eq!(
            parse_incompatible_package(failure),
            Some("com.bim.kmlgenerator".to_owned())
        );
        assert_eq!(
            parse_incompatible_package(
                "INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package \
                 com.example.app has a different signature"
            ),
            Some("com.example.app".to_owned())
        );
        assert_eq!(parse_incompatible_package("INSTALL_FAILED_OTHER"), None);
        assert_eq!(parse_incompatible_package(""), None);
    }

    #[test]
    fn uninstall_command_validates_and_refuses_protected_packages() {
        let expected = format!("pm {} {}", "uninstall", shell_quote("com.bim.kmlgenerator"));
        assert_eq!(
            uninstall_command("com.bim.kmlgenerator"),
            Ok(expected.clone())
        );
        assert_eq!(uninstall_command("  com.bim.kmlgenerator  "), Ok(expected));
        for pkg in [
            "com.thamir.mesa",
            "com.thamir.mesa.dev",
            "moe.shizuku.privileged.api",
            "xyz.shevery.manager",
            "com.android.settings",
            "android",
        ] {
            let err = uninstall_command(pkg).expect_err("protected package refused");
            assert!(
                err.starts_with(&format!("refused: {pkg} is protected (")),
                "{pkg}: {err}"
            );
        }
        assert!(uninstall_command("bad package").is_err());
        assert!(uninstall_command("com.example.app; rm -rf /").is_err());
        assert!(uninstall_command("").is_err());
    }

    #[test]
    fn watch_logs_resolves_pids_in_rust_then_reads_each_pid() {
        assert_eq!(
            pidof_command("com.thamir.mesa.dev"),
            Ok("pidof 'com.thamir.mesa.dev'".to_owned())
        );
        assert!(pidof_command("bad package").is_err());
        assert_eq!(parse_pids("1234\n"), vec![1234]);
        assert_eq!(parse_pids("1234 5678\n"), vec![1234, 5678]);
        assert_eq!(parse_pids(""), Vec::<u32>::new());
        assert_eq!(parse_pids("nope 42 x\n"), vec![42]);

        // One pid: direct `--pid` read plus the crash buffer, no shell
        // command substitution and no suppressed stderr.
        let single = watch_logs_command("com.thamir.mesa.dev", &[1234], 500);
        assert_eq!(
            single,
            "logcat -d -t 500 --pid=1234; logcat -b crash -d -t 500"
        );
        assert!(!single.contains("$("));
        assert!(!single.contains("2>/dev/null"));

        // Several pids: one read per pid, each under its own header.
        let multi = watch_logs_command("com.thamir.mesa.dev", &[1234, 5678], 500);
        assert_eq!(
            multi,
            "echo '--- pid 1234 ---'; logcat -d -t 500 --pid=1234; \
             echo '--- pid 5678 ---'; logcat -d -t 500 --pid=5678; \
             logcat -b crash -d -t 500"
        );

        // Zero pids (already crashed/exited): crash buffer plus the main
        // buffer filtered by package name, under a not-running header.
        let none = watch_logs_command("com.thamir.mesa.dev", &[], 500);
        assert_eq!(
            none,
            "echo '--- com.thamir.mesa.dev is not running (no pid found) ---'; \
             logcat -b crash -d -t 500; \
             logcat -d -t 500 | grep -F 'com.thamir.mesa.dev'"
        );
        assert!(!none.contains("2>/dev/null"));

        assert_eq!(crash_only_command(99_999), "logcat -b crash -d -t 2000");
        assert_eq!(crash_only_command(0), "logcat -b crash -d -t 1");
        assert_eq!(
            watch_logs_command("com.thamir.mesa", &[7], 99_999),
            "logcat -d -t 2000 --pid=7; logcat -b crash -d -t 2000"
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

    #[test]
    fn watch_logs_output_keeps_head_and_tail_within_the_bound() {
        let body: String = (0..5000)
            .map(|index| format!("log line {index}\n"))
            .collect();
        let output = RishOutput {
            code: 0,
            stdout: body.into_bytes(),
            stderr: String::new(),
        };
        let text = log_output(&output);
        assert!(text.len() <= MAX_LOG_BYTES, "len {}", text.len());
        assert!(text.starts_with("log line 0\n"), "{:.40}", text);
        assert!(
            text.ends_with("log line 4999"),
            "{:.60}",
            &text[text.len().saturating_sub(60)..]
        );
        assert!(text.contains("5000 lines total"), "{:.200}", text);
    }

    #[test]
    fn friendly_names_map_to_real_packages() {
        assert_eq!(
            known_app_package("YouTube"),
            Some("com.google.android.youtube")
        );
        assert_eq!(
            known_app_package("  settings "),
            Some("com.android.settings")
        );
        assert_eq!(known_app_package("Play Store"), Some("com.android.vending"));
        assert_eq!(known_app_package("WhatsApp"), Some("com.whatsapp"));
        assert_eq!(known_app_package("Zzz"), None);
        assert!(!looks_like_package("YouTube"));
        assert!(looks_like_package("com.google.android.youtube"));
        assert!(looks_like_url("https://youtube.com"));
        assert!(!looks_like_url("youtube.com"));
    }

    #[test]
    fn open_target_resolves_labels_not_substrings() {
        let installed = vec![
            "com.facebook.katana".to_owned(),
            "com.facebook.orca".to_owned(),
            "com.twitter.android".to_owned(),
            "com.zhiliaoapp.musically".to_owned(),
            "com.google.android.youtube".to_owned(),
        ];
        // "Facebook" must never fall through to Messenger.
        assert_eq!(
            resolve_open_target("Facebook", &installed).as_deref(),
            Ok("com.facebook.katana")
        );
        assert_eq!(
            resolve_open_target("Messenger", &installed).as_deref(),
            Ok("com.facebook.orca")
        );
        assert_eq!(
            resolve_open_target("X", &installed).as_deref(),
            Ok("com.twitter.android")
        );
        assert_eq!(
            resolve_open_target("TikTok", &installed).as_deref(),
            Ok("com.zhiliaoapp.musically")
        );
        assert_eq!(
            resolve_open_target("YouTube", &installed).as_deref(),
            Ok("com.google.android.youtube")
        );
        // A package id that is not installed is an error, not a guess.
        assert_eq!(
            resolve_open_target("com.facebook.katana", &[]),
            Err("App 'com.facebook.katana' is not installed.".to_owned())
        );
    }

    #[test]
    fn open_target_reports_uninstalled_apps() {
        let installed = vec!["com.android.settings".to_owned()];
        assert_eq!(
            resolve_open_target("YouTube", &installed),
            Err("App 'YouTube' is not installed.".to_owned())
        );
        assert_eq!(
            resolve_open_target("TikTok", &installed),
            Err("App 'TikTok' is not installed.".to_owned())
        );
        assert_eq!(
            resolve_open_target("Zzz", &installed),
            Err("App 'Zzz' is not installed.".to_owned())
        );
        assert_eq!(
            resolve_open_target("  ", &installed),
            Err("open: empty target".to_owned())
        );
    }

    #[test]
    fn tiktok_prefers_the_first_installed_alias() {
        let installed = vec!["com.ss.android.ugc.trill".to_owned()];
        assert_eq!(
            resolve_open_target("TikTok", &installed).as_deref(),
            Ok("com.ss.android.ugc.trill")
        );
    }

    #[test]
    fn best_package_match_prefers_the_shortest_hit() {
        let installed = vec![
            "com.spotify.music".to_owned(),
            "com.spotify.music.widget".to_owned(),
            "com.android.settings".to_owned(),
        ];
        assert_eq!(
            best_package_match(&installed, "Spotify").as_deref(),
            Some("com.spotify.music")
        );
        assert_eq!(
            best_package_match(&installed, "Settings").as_deref(),
            Some("com.android.settings")
        );
        assert_eq!(best_package_match(&installed, "Nope"), None);
    }

    #[test]
    fn view_url_command_quotes_the_url() {
        assert_eq!(
            view_url_command("https://example.com/a b").expect("url"),
            format!(
                "am start -a android.intent.action.VIEW -d {}",
                shell_quote("https://example.com/a b")
            )
        );
        assert!(view_url_command("YouTube").is_err());
    }

    #[test]
    fn display_targeted_launch_and_intent_commands_include_display_flag() {
        let launch =
            super::launch_app_on_display_command("com.android.settings", 7).expect("launch");
        assert!(launch.contains("am start --display 7"));
        assert!(launch.contains("-p com.android.settings"));

        let intent =
            super::intent_command_on_display("android.settings.WIFI_SETTINGS", None, Some(7));
        assert_eq!(
            intent,
            "am start --display 7 -a android.settings.WIFI_SETTINGS"
        );
        assert_eq!(
            super::intent_command_on_display("android.settings.WIFI_SETTINGS", None, Some(0)),
            "am start -a android.settings.WIFI_SETTINGS"
        );
    }
}
