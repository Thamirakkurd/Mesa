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
            "app.morphe.android.youtube",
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
    ("google play", &["com.android.vending"]),
    (
        "app store",
        &[
            "com.android.vending",
            "com.hihonor.appmarket",
            "com.huawei.appmarket",
        ],
    ),
    ("gmail", &["com.google.android.gm"]),
    ("maps", &["com.google.android.apps.maps"]),
    ("google maps", &["com.google.android.apps.maps"]),
    ("translate", &["com.google.android.apps.translate"]),
    ("google translate", &["com.google.android.apps.translate"]),
    ("keep", &["com.google.android.keep"]),
    ("google keep", &["com.google.android.keep"]),
    (
        "notes",
        &[
            "com.hihonor.notepad",
            "com.samsung.android.app.notes",
            "com.google.android.keep",
            "com.miui.notes",
            "com.oneplus.note",
            "com.coloros.note",
        ],
    ),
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
        let lower = target.to_ascii_lowercase();
        // Patched YouTube builds use custom prefixes (e.g. `app.morphe.android.youtube`)
        // while still ending in `.youtube`; never match `youtube.music`.
        if let Some(package) = (lower == "youtube")
            .then(|| {
                packages
                    .iter()
                    .filter(|package| {
                        package_segments(&package.to_ascii_lowercase()).last() == Some("youtube")
                    })
                    .min_by_key(|package| package.len())
            })
            .flatten()
        {
            return Ok(package.clone());
        }
        // Every maker has its own camera/notes/files/calculator, but nothing else is Facebook.
        let own = ["camera", "files", "calculator", "notes"];
        if !own.contains(&lower.as_str()) {
            return Err(format!("App '{target}' is not installed."));
        }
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

/// Whether `target` is a web address without `https://`, such as `bbc.com/sport`.
/// Package ids are written the other way round, as in `com.bbc.sport`.
pub fn looks_like_site(target: &str) -> bool {
    const ENDINGS: [&str; 24] = [
        "com", "org", "net", "io", "ai", "app", "dev", "co", "tv", "me", "gov", "edu", "info",
        "iq", "krd", "uk", "us", "de", "fr", "nl", "se", "eu", "tr", "ir",
    ];
    let host = target.split(['/', '?']).next().unwrap_or_default();
    let host = host.to_ascii_lowercase();
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    let Some((name, ending)) = host.rsplit_once('.') else {
        return false;
    };
    let reversed = ["com.", "org.", "net.", "io."]
        .iter()
        .any(|start| host.starts_with(start));
    !name.is_empty()
        && ENDINGS.contains(&ending)
        && !reversed
        && host.chars().all(fits)
        && !target.contains(char::is_whitespace)
}

/// Best installed package matching a friendly app name.
///
/// The whole name counts, never one word of it: "Facebook Marketplace" must not open
/// some other app of Facebook. A package fits when a segment of it is the name, when
/// every word is a segment, or when it contains a longer name. Ties prefer the shortest
/// id, so the app itself wins over a plugin of it (`com.spotify.music` over
/// `com.spotify.music.widget`).
pub fn best_package_match(packages: &[String], name: &str) -> Option<String> {
    let name = name.trim().to_ascii_lowercase();
    let words: Vec<&str> = name.split_whitespace().collect();
    let joined = words.concat();
    if joined.is_empty() {
        return None;
    }
    let has = |package: &str, word: &str| package_segments(package).any(|part| part == word);
    let fits: [&dyn Fn(&str) -> bool; 3] = [
        &|package| has(package, &joined),
        &|package| words.iter().all(|word| has(package, word)),
        &|package| joined.len() >= 4 && package.contains(&joined),
    ];
    fits.iter().find_map(|fits| {
        packages
            .iter()
            .filter(|package| fits(&package.to_ascii_lowercase()))
            .min_by_key(|package| package.len())
            .cloned()
    })
}

/// How a name like "facebook marketplace" may split into an app and something in it:
/// every shorter name with the words that are left, the likeliest first.
pub fn app_and_rest(name: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = name.split_whitespace().collect();
    let small = |word: &&&str| matches!(**word, "in" | "on" | "of" | "the" | "from" | "app");
    let join = |words: &[&str]| {
        let words: Vec<&str> = words.iter().filter(|word| !small(word)).copied().collect();
        words.join(" ")
    };
    let cuts = 1..words.len();
    let heads = cuts.clone().rev().map(|cut| words.split_at(cut));
    let tails = cuts
        .map(|cut| words.split_at(cut))
        .map(|(rest, app)| (app, rest));
    // "settings of x" names the app last.
    let turned = words
        .iter()
        .any(|word| matches!(*word, "in" | "on" | "of" | "from"));
    let pairs: Vec<_> = if turned {
        tails.chain(heads).collect()
    } else {
        heads.chain(tails).collect()
    };
    pairs
        .into_iter()
        .map(|(app, rest)| (join(app), join(rest)))
        .filter(|(app, rest)| !app.is_empty() && !rest.is_empty())
        .collect()
}

/// The `.`-separated segments of a package id.
fn package_segments(package: &str) -> impl Iterator<Item = &str> {
    package.split('.').filter(|segment| !segment.is_empty())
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
    // Settings would come back on whatever page was left open.
    let fresh = if action.starts_with("android.settings.") {
        " --activity-clear-task"
    } else {
        ""
    };
    match data.map(str::trim).filter(|s| !s.is_empty()) {
        // It names its action itself, and holds extra values.
        Some(uri) if uri.starts_with("intent:") => {
            format!("am start{display} {}", shell_quote(uri))
        }
        Some(uri) => format!(
            "am start{display}{fresh} -a {action} -d {}",
            shell_quote(uri)
        ),
        None => format!("am start{display}{fresh} -a {action}"),
    }
}

/// Whether a launcher command failed. `am start` and `monkey` print their errors and
/// still exit with success, so the words decide.
///
/// Bringing a running app to the front also prints "Activity not started". That is a
/// success.
pub(crate) fn launch_output_failed(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    let failed = [
        "error:",
        "error type",
        "no activities found",
        "exception",
        "unable to resolve intent",
        "does not exist",
    ];
    if failed.iter().any(|marker| lower.contains(marker)) {
        return true;
    }
    let already_running = lower.contains("current task has been brought to the front")
        || lower.contains("intent has been delivered to currently running top-most instance");
    lower.contains("activity not started") && !already_running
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
/// resolves on the main display. Secondary displays use a package-scoped
/// launcher intent because monkey cannot select the destination display.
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
        // monkey cannot target a virtual display. Keep even the unresolved
        // launcher path on the requested display and let Android resolve it.
        if let Some(id) = display_id.filter(|id| *id != 0) {
            return launch_app_on_display_command(package, id);
        }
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

/// Every activity with an icon on the home screen, as `package/activity` lines. Many
/// other packages are parts of Android that nobody can open.
pub const LIST_APPS_COMMAND: &str = "cmd package query-activities --brief \
     -a android.intent.action.MAIN -c android.intent.category.LAUNCHER";

/// The packages in the output of [`LIST_APPS_COMMAND`].
pub fn parse_apps(output: &str) -> Vec<String> {
    let mut packages: Vec<String> = output
        .lines()
        .filter_map(|line| line.trim().split_once('/'))
        .map(|(package, _)| package.to_owned())
        .filter(|package| looks_like_package(package))
        .collect();
    packages.sort();
    packages.dedup();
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

/// The crashes Android still has, of every app: [`crashes_of`] keeps those of one.
pub const CRASHES_COMMAND: &str = "logcat -b crash -d -t 2000";

/// `logcat` for one package from its already-resolved `pids`. One pid reads
/// that pid directly; several pids (main process plus e.g. a WebView
/// renderer) read each pid under its own `--- pid <pid> ---` header; zero
/// pids (the app already crashed or exited) reads what the main buffer says
/// about the package, under a not-running header. One entry can have many
/// lines, so `tail` keeps to `lines` (clamped). Errors are never suppressed
/// with `2>/dev/null`.
pub fn watch_logs_command(package: &str, pids: &[u32], lines: usize) -> String {
    let lines = lines.clamp(1, MAX_LOG_LINES);
    let read = |pid: &u32| format!("logcat -d -t {lines} --pid={pid} | tail -n {lines}");
    match pids {
        [] => {
            let header = shell_quote(&format!("--- {package} is not running (no pid found) ---"));
            format!(
                "echo {header}; logcat -d -t {MAX_LOG_LINES} | grep -F {} | tail -n {lines}",
                shell_quote(package)
            )
        }
        [pid] => read(pid),
        many => {
            let parts: Vec<String> = many
                .iter()
                .map(|pid| format!("echo '--- pid {pid} ---'; {}", read(pid)))
                .collect();
            parts.join("; ")
        }
    }
}

/// One crash as the log tells it, or one of its two parts: of a native crash the
/// app itself writes a line, and then another process writes the rest.
struct Crash<'a> {
    pid: u32,
    lines: Vec<&'a str>,
}

/// The process that wrote a line `12-27 16:31:26.123  1234  1250 E AndroidRuntime: …`.
fn writer(line: &str) -> Option<u32> {
    line.split_whitespace().nth(2)?.parse().ok()
}

fn split_crashes(log: &str) -> Vec<Crash<'_>> {
    let mut crashes: Vec<Crash<'_>> = Vec::new();
    for line in log.lines() {
        let Some(pid) = writer(line) else { continue };
        let begins = ["FATAL EXCEPTION", "Fatal signal", "*** *** ***"]
            .iter()
            .any(|words| line.contains(words));
        match crashes.last_mut() {
            Some(crash) if crash.pid == pid && !begins => crash.lines.push(line),
            _ => crashes.push(Crash {
                pid,
                lines: vec![line],
            }),
        }
    }
    crashes
}

/// Whether this line says that the crash is of `package` or one of its processes.
fn tells_app(line: &str, package: &str) -> bool {
    ["Process: ", ">>> ", "Cmdline: "].iter().any(|mark| {
        let name = line.split_once(mark).map_or("", |(_, rest)| rest);
        let name = name.split([' ', ',']).next().unwrap_or_default();
        name.split(':').next() == Some(package)
    })
}

/// The crashes of one app, the newest last, in about `lines` lines. What crashed in other
/// apps is nobody's business here.
pub fn crashes_of(log: &str, package: &str, pids: &[u32], lines: usize) -> String {
    let all = split_crashes(log);
    let mut known = pids.to_vec();
    for crash in &all {
        if crash.lines.iter().any(|line| tells_app(line, package)) {
            known.push(crash.pid);
            // `pid: 1234, tid: 1250, name: RenderThread  >>> com.example.app <<<`
            let told: Option<u32> = crash.lines.iter().find_map(|line| {
                let (_, rest) = line.split_once(" pid: ")?;
                rest.split(',').next()?.trim().parse().ok()
            });
            known.extend(told);
        }
    }
    let mut room = lines.clamp(1, MAX_LOG_LINES);
    let mut kept: Vec<String> = Vec::new();
    // The beginning of a crash says most, and the newest crash matters most.
    for crash in all.iter().rev().filter(|crash| known.contains(&crash.pid)) {
        if room == 0 {
            break;
        }
        let shown = crash.lines.len().min(room);
        room -= shown;
        let mut text = crash.lines[..shown].join("\n");
        if shown < crash.lines.len() {
            text.push_str(&format!("\n… {} more lines", crash.lines.len() - shown));
        }
        kept.push(text);
    }
    kept.reverse();
    kept.join("\n")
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

/// Final `watch_logs` text: the app's own log (stdout plus stderr), then its
/// crashes, bounded to [`MAX_LOG_BYTES`] with the shared head+tail compaction
/// so both the first lines and the newest tail survive a long log.
pub fn log_report(
    log: Option<&RishOutput>,
    crashes: &RishOutput,
    package: &str,
    pids: &[u32],
    lines: usize,
) -> String {
    let mut text = String::new();
    if let Some(log) = log {
        let combined = log.combined();
        match combined.trim() {
            "" => text.push_str(&format!("logcat returned no output (exit {})", log.code)),
            log => text.push_str(log),
        }
        text.push('\n');
    }
    let own = crashes_of(&crashes.stdout_text(), package, pids, lines);
    if !own.is_empty() {
        text.push_str(&format!("--- crashes of {package} ---\n{own}"));
    } else if crashes.code == 0 {
        text.push_str(&format!("no crash of {package} is in the log"));
    } else {
        text.push_str(&format!(
            "the crashes could not be read (exit {})",
            crashes.code
        ));
    }
    crate::provider::quota::head_tail_truncate(&text, MAX_LOG_BYTES)
}

#[cfg(test)]
#[path = "apps_tests.rs"]
mod tests;
