//! Pilot Live (Preview): one user-pointed read of one screen.
//!
//! The user switches to another app and presses **Point here** on the
//! floating pill. Only then is the screen read, once: a fingerprint of the
//! foreground app, display and rotation, one bounded `uiautomator dump`, the
//! same fingerprint again, then a local exact match of the label. One clear
//! enabled match gets a brief outline; every other result is reported and
//! nothing is retried, tapped or typed.
//!
//! The parser keeps what [`super::ui_tree::UiElement`] drops (package,
//! password flag, ancestry) because those decide what may be outlined.
//! Everything runs through the serialized `rish` path of [`PilotService`],
//! under a [`PilotOwner`] request scope so Stop reaches it. The driver is
//! plain async code with injected host and signal channels, so host tests
//! can drive it with a fake runner and a paused clock.

use std::sync::Arc;
use std::time::Duration;

use mesa_proto::{match_live_label, valid_live_run_id, LiveCandidate, LiveMatch};
use mesa_proto::{PilotLiveBlock, PilotLiveOutcome};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{sleep_until, Instant};
use tokio_util::sync::CancellationToken;

use super::stop::PILOT_LIVE_TAG_PREFIX;
use super::{CallScope, PilotCall, PilotOwner, PilotService};

/// Screen rectangle `(left, top, right, bottom)` in real device pixels.
pub type Rect = (i32, i32, i32, i32);

/// Host requests the Android shell understands (see `MesaService`).
pub const HOST_PILL_SHOW: &str = "pilot_live_show";
pub const HOST_PILL_HIDE: &str = "pilot_live_hide";
pub const HOST_OUTLINE: &str = "pilot_live_outline";

/// Text the pill shows while it waits. Copy is fixed here, not in Kotlin.
pub const PILL_HINT: &str = "Switch apps, then press Point here";
const READING_HINT: &str = "Reading one screen…";

/// How long the pill may take to report that it is on screen.
const PILL_SHOW_LIMIT: Duration = Duration::from_secs(3);
/// How long a run waits for Point here after the pill appears.
pub const POINT_WAIT_LIMIT: Duration = Duration::from_secs(30);
/// How long the outline stays up.
pub const OUTLINE_HOLD: Duration = Duration::from_secs(2);
/// How long the host may take to acknowledge the outline draw.
const DRAW_ACK_LIMIT: Duration = Duration::from_secs(1);
/// Device-side `timeout` for the dump is 6 s; the host bound is larger.
const DUMP_LIMIT: Duration = Duration::from_secs(9);
const FINGERPRINT_LIMIT: Duration = Duration::from_secs(8);
const CLEANUP_LIMIT: Duration = Duration::from_secs(5);

/// Largest dump accepted, in bytes. Bigger documents are refused unread.
pub const MAX_DUMP_BYTES: usize = 2 * 1024 * 1024;
/// Most nodes kept from one dump.
pub const MAX_DUMP_NODES: usize = 5000;
/// How far up the tree a label may climb to an unambiguous clickable parent.
const MAX_CONTROL_DEPTH: usize = 3;

/// Host-side sink for [`HOST_PILL_SHOW`] / [`HOST_PILL_HIDE`] /
/// [`HOST_OUTLINE`]. Production wraps `Transport::host_request`; tests record.
pub type LiveHostSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Acknowledgements and input the session forwards to a running preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveSignal {
    /// The floating pill reported that it is on screen.
    PillShown,
    /// The floating pill could not be shown.
    PillFailed,
    /// Point here was pressed on the pill for this run.
    Point,
    /// The host drew the outline for this run.
    OutlineDrawn,
    /// The host could not draw the outline for this run.
    OutlineFailed,
}

/// What one run needs to know about itself. Carries no screen content.
pub struct LivePlan {
    pub run_id: String,
    pub generation_id: u64,
    /// The target label. Never logged.
    pub label: String,
}

/// Parsed UI node, keeping the fields a control decision needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveNode {
    pub package: String,
    pub text: String,
    pub content_desc: String,
    pub clickable: bool,
    pub enabled: bool,
    pub password: bool,
    /// `visible-to-user="false"`: the node is not shown to the user.
    pub hidden: bool,
    /// Inside a password field's subtree (the field itself included).
    pub under_password: bool,
    pub bounds: Option<Rect>,
    /// Index of the enclosing `<node>`, when there is one.
    pub parent: Option<usize>,
    /// The view class, for telling a text field from a label.
    pub class: String,
    pub focused: bool,
}

/// A parsed `uiautomator` dump.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveTree {
    pub nodes: Vec<LiveNode>,
}

/// Why a dump could not be parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveTreeError {
    TooLarge,
    /// No `<hierarchy>` root: not a dump at all.
    NoHierarchy,
    /// The root never closed, so the dump was cut short.
    Truncated,
    TooManyNodes,
    Malformed,
    /// A `<hierarchy>` with no nodes at all: nothing to read.
    Empty,
}

/// Foreground app, display size and rotation, read before and after a dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveFingerprint {
    pub package: String,
    pub screen: Rect,
    pub rotation: String,
}

/// Section markers in the fingerprint output, so each section is parsed alone.
const FINGERPRINT_SIZE_MARK: &str = "__mesa_size__";
const FINGERPRINT_ROTATION_MARK: &str = "__mesa_rotation__";

/// Shell command that reads the foreground app, the effective display size and
/// the display's surface rotation. It takes no user text. `user_rotation` is not
/// read: it is a setting, not the rotation on screen. Output is parsed by
/// [`parse_fingerprint`].
pub const FINGERPRINT_COMMAND: &str = concat!(
    "dumpsys activity activities | grep -E \"mResumedActivity|topResumedActivity\" | head -n 8; ",
    "echo __mesa_size__; wm size; ",
    "echo __mesa_rotation__; dumpsys display | grep mCurrentOrientation | head -n 1",
);

/// Per-run dump file. The run id is validated hex before it reaches here.
pub fn dump_path(run_id: &str) -> String {
    format!("/data/local/tmp/mesa_live_{run_id}.xml")
}

/// One bounded dump: remove the stale file, dump with a device-side timeout,
/// print it only on success, then remove it again so nothing survives.
pub fn dump_command(run_id: &str) -> String {
    let path = dump_path(run_id);
    let dump = format!("timeout 6 uiautomator dump {path} >/dev/null 2>&1 && cat {path}");
    format!("rm -f {path}; {dump}; rm -f {path}")
}

/// Packages a preview never reads or outlines: Mesa itself (including its
/// pill), Android's own screens and the system UI, and Shizuku.
pub fn excluded_package(package: &str) -> bool {
    package.is_empty()
        || package.starts_with("com.thamir.mesa")
        || package.contains("shizuku")
        || package.contains("shevery")
        || SYSTEM_PACKAGES.contains(&package)
}

/// Android's own screens and the system UI, never previewed.
const SYSTEM_PACKAGES: &[&str] = &[
    "android",
    "com.android.systemui",
    "com.android.packageinstaller",
    "com.google.android.packageinstaller",
    "com.android.permissioncontroller",
    "com.google.android.permissioncontroller",
];

pub(super) fn valid_rect(rect: Rect) -> bool {
    rect.2 > rect.0 && rect.3 > rect.1
}

/// Whether the centre of `bounds` lies on the screen.
pub(super) fn on_screen(bounds: Option<Rect>, screen: Rect) -> bool {
    let Some(rect) = bounds.filter(|rect| valid_rect(*rect)) else {
        return false;
    };
    let centre_x = rect.0 + (rect.2 - rect.0) / 2;
    let centre_y = rect.1 + (rect.3 - rect.1) / 2;
    centre_x >= screen.0 && centre_x < screen.2 && centre_y >= screen.1 && centre_y < screen.3
}

/// Parse one `uiautomator` dump without loss of ancestry or safety fields.
///
/// Refuses oversized input, documents without a `<hierarchy>` root, cut-off
/// documents and trees over [`MAX_DUMP_NODES`]. Attribute values are entity
/// decoded (`&amp;`, `&#10;`, ...). Tags are scanned with quote awareness, so
/// a `>` inside an attribute value does not end the tag.
pub fn parse_live_tree(xml: &str) -> Result<LiveTree, LiveTreeError> {
    if xml.len() > MAX_DUMP_BYTES {
        return Err(LiveTreeError::TooLarge);
    }
    let body = xml.trim();
    if !body.contains("<hierarchy") {
        return Err(LiveTreeError::NoHierarchy);
    }
    if !body.ends_with("</hierarchy>") {
        return Err(LiveTreeError::Truncated);
    }
    let mut nodes: Vec<LiveNode> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find('<') {
        let tail = &rest[start..];
        let end = tag_end(tail).ok_or(LiveTreeError::Malformed)?;
        let tag = &tail[1..end];
        rest = &tail[end + 1..];
        if let Some(name) = tag.strip_prefix('/') {
            if name.trim() == "node" {
                open.pop().ok_or(LiveTreeError::Malformed)?;
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let inner = if self_closing {
            &tag[..tag.len() - 1]
        } else {
            tag
        };
        let (name, attrs) = match inner.find(char::is_whitespace) {
            Some(split) => (&inner[..split], &inner[split..]),
            None => (inner, ""),
        };
        if name != "node" {
            continue;
        }
        if nodes.len() >= MAX_DUMP_NODES {
            return Err(LiveTreeError::TooManyNodes);
        }
        let mut node = parse_node_attrs(attrs)?;
        node.parent = open.last().copied();
        node.under_password = node
            .parent
            .and_then(|at| nodes.get(at))
            .is_some_and(|parent| parent.password || parent.under_password);
        let index = nodes.len();
        nodes.push(node);
        if !self_closing {
            open.push(index);
        }
    }
    if !open.is_empty() {
        return Err(LiveTreeError::Truncated);
    }
    if nodes.is_empty() {
        return Err(LiveTreeError::Empty);
    }
    Ok(LiveTree { nodes })
}

/// Index of the `>` that closes the tag starting at byte 0 of `text`,
/// ignoring any `>` inside a double-quoted attribute value.
fn tag_end(text: &str) -> Option<usize> {
    let mut quoted = false;
    for (index, byte) in text.bytes().enumerate().skip(1) {
        match byte {
            b'"' => quoted = !quoted,
            b'>' if !quoted => return Some(index),
            _ => {}
        }
    }
    None
}

fn parse_node_attrs(attrs: &str) -> Result<LiveNode, LiveTreeError> {
    let mut node = LiveNode {
        package: String::new(),
        text: String::new(),
        content_desc: String::new(),
        clickable: false,
        enabled: false,
        password: false,
        hidden: false,
        under_password: false,
        bounds: None,
        parent: None,
        class: String::new(),
        focused: false,
    };
    let mut rest = attrs;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let Some(equals) = rest.find('=') else {
            break;
        };
        let name = rest[..equals].trim();
        let after = rest[equals + 1..].trim_start();
        let quoted = after.strip_prefix('"').ok_or(LiveTreeError::Malformed)?;
        let close = quoted.find('"').ok_or(LiveTreeError::Malformed)?;
        let raw = &quoted[..close];
        rest = &quoted[close + 1..];
        match name {
            "package" => node.package = decode_entities(raw),
            "text" => node.text = decode_entities(raw),
            "content-desc" => node.content_desc = decode_entities(raw),
            "clickable" => node.clickable = raw == "true",
            "enabled" => node.enabled = raw == "true",
            "password" => node.password = raw == "true",
            "visible-to-user" => node.hidden = raw == "false",
            "bounds" => node.bounds = parse_bounds(raw),
            "class" => node.class = decode_entities(raw),
            "focused" => node.focused = raw == "true",
            _ => {}
        }
    }
    Ok(node)
}

/// `[left,top][right,bottom]` into a rectangle.
fn parse_bounds(raw: &str) -> Option<Rect> {
    let numbers = raw
        .split(|ch: char| !(ch == '-' || ch.is_ascii_digit()))
        .filter(|part| !part.is_empty())
        .map(str::parse::<i32>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    match numbers.as_slice() {
        [left, top, right, bottom] => Some((*left, *top, *right, *bottom)),
        _ => None,
    }
}

/// Decode the five XML named entities and numeric character references.
/// Unknown or unterminated references are kept as written.
pub fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        match tail.find(';').filter(|semi| *semi <= 10) {
            Some(semi) => match decode_entity(&tail[1..semi]) {
                Some(ch) => {
                    out.push(ch);
                    rest = &tail[semi + 1..];
                }
                None => {
                    out.push('&');
                    rest = &tail[1..];
                }
            },
            None => {
                out.push_str(tail);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number
                .strip_prefix('x')
                .or_else(|| number.strip_prefix('X'))
            {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse::<u32>().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// The control a label resolves to: the node itself when it is clickable, else
/// its nearest clickable ancestor within [`MAX_CONTROL_DEPTH`]. `None` for
/// plain text with no clickable parent, which is never a target.
fn control_for(tree: &LiveTree, index: usize) -> Option<usize> {
    let node = tree.nodes.get(index)?;
    if node.clickable {
        return Some(index);
    }
    let mut current = node.parent;
    for _ in 0..MAX_CONTROL_DEPTH {
        let at = current?;
        let candidate = tree.nodes.get(at)?;
        if candidate.clickable {
            return Some(at);
        }
        current = candidate.parent;
    }
    None
}

/// Labels on this screen that a preview may match, one candidate per label,
/// keyed by the control that label resolves to. A candidate needs a clickable
/// control of the foreground `package`, on screen, not hidden, not in a
/// password field, and a label node of that same package. A disabled control
/// stays a candidate only so the matcher can report it as `Disabled`.
pub fn live_candidates(tree: &LiveTree, screen: Rect, package: &str) -> Vec<LiveCandidate> {
    let mut out = Vec::new();
    for (index, node) in tree.nodes.iter().enumerate() {
        if !plain_target(node, package, screen) {
            continue;
        }
        let Some(control) = control_for(tree, index) else {
            continue;
        };
        let Some(found) = tree.nodes.get(control) else {
            continue;
        };
        if !plain_target(found, package, screen) {
            continue;
        }
        let enabled = found.enabled;
        for label in [node.text.trim(), node.content_desc.trim()] {
            if label.is_empty() {
                continue;
            }
            out.push(LiveCandidate {
                control,
                label: label.to_owned(),
                enabled,
            });
        }
    }
    out
}

/// Whether one node may take part in a match: this package, shown, outside
/// password fields, and with its centre on the screen.
fn plain_target(node: &LiveNode, package: &str, screen: Rect) -> bool {
    node.package == package
        && !node.hidden
        && !node.password
        && !node.under_password
        && !excluded_package(&node.package)
        && on_screen(node.bounds, screen)
}

/// The one package named by the resumed-activity lines (`mResumedActivity` or
/// `topResumedActivity`). Lines naming two different packages are ambiguous
/// and refused.
fn parse_resumed_package(text: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for line in text
        .lines()
        .filter(|line| line.contains("mResumedActivity") || line.contains("topResumedActivity"))
    {
        let Some(token) = line.split_whitespace().find(|token| token.contains('/')) else {
            continue;
        };
        let package = token.split('/').next()?;
        let plain = !package.is_empty()
            && package
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '_');
        if !plain {
            return None;
        }
        if found.get_or_insert_with(|| package.to_owned()).as_str() != package {
            return None;
        }
    }
    found
}

/// The last `WxH` size line. `wm size` prints the physical size and then an
/// override when one is set; the override is the effective size.
fn parse_screen_size(text: &str) -> Option<Rect> {
    let line = text.lines().rev().find(|line| line.contains("size:"))?;
    let dims = line.rsplit(':').next()?.trim();
    let (width, height) = dims.split_once('x')?;
    let width: i32 = width.trim().parse().ok()?;
    let height: i32 = height.trim().parse().ok()?;
    (width > 0 && height > 0).then_some((0, 0, width, height))
}

/// The `mCurrentOrientation` value (`0`..`3`) of the default display, or
/// `unknown` when the line is missing. An unknown rotation still takes part in
/// the before/after comparison, so a change is caught by the size check.
fn parse_rotation(text: &str) -> String {
    text.lines()
        .find_map(|line| {
            line.split_once("mCurrentOrientation=")
                .map(|(_, rest)| rest.trim())
        })
        .and_then(|rest| rest.chars().next())
        .filter(char::is_ascii_digit)
        .map_or_else(|| "unknown".to_owned(), |digit| digit.to_string())
}

/// Parse [`FINGERPRINT_COMMAND`] output: resumed-activity lines, then the size
/// section, then the rotation section.
pub fn parse_fingerprint(text: &str) -> Option<LiveFingerprint> {
    let (resumed, rest) = text.split_once(FINGERPRINT_SIZE_MARK)?;
    let (size, rotation) = rest.split_once(FINGERPRINT_ROTATION_MARK)?;
    Some(LiveFingerprint {
        package: parse_resumed_package(resumed)?,
        screen: parse_screen_size(size)?,
        rotation: parse_rotation(rotation),
    })
}

/// Pill and outline payloads: the run id first, so Kotlin can refuse a
/// request that belongs to another run.
fn pill_payload(run_id: &str, message: &str) -> String {
    format!("{run_id}\n{message}")
}

pub(crate) fn outline_payload(run_id: &str, rect: Rect) -> String {
    format!("{run_id}\n{} {} {} {}", rect.0, rect.1, rect.2, rect.3)
}

/// The owner tag of one run. The prefix is the one admission coordinates on.
pub fn owner_tag(run_id: &str) -> String {
    format!("{PILOT_LIVE_TAG_PREFIX}{run_id}")
}

fn post(host: &LiveHostSink, kind: &str, payload: &str) {
    (host.as_ref())(kind, payload);
}

/// Every failure that happens after Stop reads as Stop; anything else keeps
/// its own reason.
fn failure_outcome(call: &PilotCall, outcome: PilotLiveOutcome) -> PilotLiveOutcome {
    if call.is_cancelled() {
        PilotLiveOutcome::Stopped
    } else {
        outcome
    }
}

enum Wake {
    Signal(LiveSignal),
    Stopped,
    Closed,
    Deadline,
}

/// Wait for the next signal, Stop or the deadline, whichever comes first.
/// Stop wins a tie, so a cancelled run never proceeds.
async fn wait_until(
    call: &PilotCall,
    signals: &mut UnboundedReceiver<LiveSignal>,
    until: Instant,
) -> Wake {
    tokio::select! {
        biased;
        () = call.token.cancelled() => Wake::Stopped,
        signal = signals.recv() => match signal {
            Some(signal) => Wake::Signal(signal),
            None => Wake::Closed,
        },
        () = sleep_until(until) => Wake::Deadline,
    }
}

async fn read_fingerprint(
    pilot: &Arc<PilotService>,
    call: &PilotCall,
) -> Result<LiveFingerprint, PilotLiveOutcome> {
    let unreadable = PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenUnreadable);
    match pilot
        .run_with_timeout(call, FINGERPRINT_COMMAND, FINGERPRINT_LIMIT)
        .await
    {
        Ok(output) => parse_fingerprint(&output.stdout_text())
            .ok_or_else(|| failure_outcome(call, unreadable)),
        Err(_) => Err(failure_outcome(call, unreadable)),
    }
}

/// Read one screen once and match the label locally. `Ok` carries the
/// outline rectangle of the one clear match.
async fn inspect_once(
    run_id: &str,
    label: &str,
    pilot: &Arc<PilotService>,
    call: &PilotCall,
) -> Result<Rect, PilotLiveOutcome> {
    let before = read_fingerprint(pilot, call).await?;
    if excluded_package(&before.package) {
        return Err(PilotLiveOutcome::Blocked(PilotLiveBlock::NotAnApp));
    }
    let dump = pilot
        .run_with_timeout(call, &dump_command(run_id), DUMP_LIMIT)
        .await
        .map_err(|_| {
            failure_outcome(
                call,
                PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenUnreadable),
            )
        })?;
    let after = read_fingerprint(pilot, call).await?;
    if after != before {
        return Err(PilotLiveOutcome::ContextChanged);
    }
    if dump.stdout.is_empty() {
        return Err(failure_outcome(
            call,
            PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenUnreadable),
        ));
    }
    let xml = String::from_utf8_lossy(&dump.stdout);
    let tree = parse_live_tree(&xml)
        .map_err(|_| PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenIncomplete))?;
    let candidates = live_candidates(&tree, before.screen, &before.package);
    match match_live_label(label, &candidates) {
        LiveMatch::One(control) => tree
            .nodes
            .get(control)
            .and_then(|node| node.bounds)
            .filter(|rect| valid_rect(*rect))
            .ok_or(PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenIncomplete)),
        LiveMatch::Several(count) => Err(PilotLiveOutcome::Several(count)),
        LiveMatch::Disabled => Err(PilotLiveOutcome::Disabled),
        LiveMatch::None => Err(PilotLiveOutcome::NoMatch),
    }
}

/// Admit one preview run before anything is shown or read. The check and the
/// registration happen together under the Pilot coordination lock, so no other
/// Pilot work can slip in between: a refusal means the run never started.
pub fn admit_live_run(
    pilot: &Arc<PilotService>,
    plan: &LivePlan,
    token: &CancellationToken,
) -> Result<PilotCall, String> {
    if !valid_live_run_id(&plan.run_id) {
        return Err("Pilot Live could not start. Try again.".to_owned());
    }
    let owner = PilotOwner::new(&owner_tag(&plan.run_id), plan.generation_id, token.clone());
    pilot.admit(&CallScope::Request(owner))
}

/// Run one admitted preview to its end and return how it ended.
///
/// Order: warm the shell in the foreground, show the pill and wait for it to
/// appear, wait up to [`POINT_WAIT_LIMIT`] for Point here (no screen read
/// before it), read once, outline one clear match for [`OUTLINE_HOLD`], then
/// release everything on every exit path: the pill and outline are hidden, the
/// run's temporary dump is removed, the call is dropped and the owner released.
pub async fn run_live_preview(
    plan: LivePlan,
    pilot: Arc<PilotService>,
    host: LiveHostSink,
    mut signals: UnboundedReceiver<LiveSignal>,
    call: PilotCall,
) -> PilotLiveOutcome {
    let tag = owner_tag(&plan.run_id);
    let outcome = drive(&plan, &pilot, &host, &mut signals, &call).await;
    post(&host, HOST_PILL_HIDE, &plan.run_id);
    pilot
        .run_cleanup(&format!("rm -f {}", dump_path(&plan.run_id)), CLEANUP_LIMIT)
        .await;
    drop(call);
    pilot.release_owner(&tag, plan.generation_id);
    outcome
}

async fn drive(
    plan: &LivePlan,
    pilot: &Arc<PilotService>,
    host: &LiveHostSink,
    signals: &mut UnboundedReceiver<LiveSignal>,
    call: &PilotCall,
) -> PilotLiveOutcome {
    let warm_started = Instant::now();
    if pilot.warm_up_for(call).await.is_err() {
        return failure_outcome(
            call,
            PilotLiveOutcome::Blocked(PilotLiveBlock::ShellUnavailable),
        );
    }
    log::debug!(
        "pilot live shell warm-up took {} ms",
        warm_started.elapsed().as_millis()
    );

    post(host, HOST_PILL_SHOW, &pill_payload(&plan.run_id, PILL_HINT));
    let pill_until = Instant::now() + PILL_SHOW_LIMIT;
    loop {
        match wait_until(call, signals, pill_until).await {
            Wake::Signal(LiveSignal::PillShown) => break,
            Wake::Signal(LiveSignal::PillFailed) | Wake::Deadline => {
                return PilotLiveOutcome::Blocked(PilotLiveBlock::PillMissing);
            }
            Wake::Signal(_) => {}
            Wake::Stopped | Wake::Closed => return PilotLiveOutcome::Stopped,
        }
    }

    let point_until = Instant::now() + POINT_WAIT_LIMIT;
    let point_at = loop {
        match wait_until(call, signals, point_until).await {
            Wake::Signal(LiveSignal::Point) => break Instant::now(),
            Wake::Signal(_) => {}
            Wake::Deadline => return PilotLiveOutcome::TimedOut,
            Wake::Stopped | Wake::Closed => return PilotLiveOutcome::Stopped,
        }
    };

    post(
        host,
        HOST_PILL_SHOW,
        &pill_payload(&plan.run_id, READING_HINT),
    );
    let rect = match inspect_once(&plan.run_id, &plan.label, pilot, call).await {
        Ok(rect) => rect,
        Err(outcome) => return outcome,
    };

    // Render-time check: a Stop that landed during the read wins over the
    // match, so a cancelled run never paints a late outline.
    if call.is_cancelled() {
        return PilotLiveOutcome::Stopped;
    }
    post(host, HOST_OUTLINE, &outline_payload(&plan.run_id, rect));
    // Only the first draw of the outline counts. A missing acknowledgement is
    // not a found control: the run reports OutlineUnavailable and the overlay
    // is removed by the hide that follows every exit.
    let drawn_until = Instant::now() + DRAW_ACK_LIMIT;
    loop {
        match wait_until(call, signals, drawn_until).await {
            Wake::Signal(LiveSignal::OutlineDrawn) => {
                log::debug!(
                    "pilot live point-to-draw took {} ms",
                    point_at.elapsed().as_millis()
                );
                break;
            }
            Wake::Signal(LiveSignal::OutlineFailed) | Wake::Deadline => {
                return PilotLiveOutcome::Blocked(PilotLiveBlock::OutlineUnavailable);
            }
            Wake::Signal(_) => {}
            Wake::Stopped | Wake::Closed => return PilotLiveOutcome::Stopped,
        }
    }

    let hold_until = Instant::now() + OUTLINE_HOLD;
    loop {
        match wait_until(call, signals, hold_until).await {
            Wake::Deadline => return PilotLiveOutcome::Found,
            Wake::Signal(_) => {}
            Wake::Stopped | Wake::Closed => return PilotLiveOutcome::Stopped,
        }
    }
}
