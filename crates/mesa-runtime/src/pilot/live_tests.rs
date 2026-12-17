//! Pilot Live host tests: a fake `rish` device, a recording host sink and a
//! paused clock. No test reaches Android, Shizuku or the network.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mesa_proto::PilotLiveOutcome;
use tempfile::tempdir;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::live::{
    admit_live_run, live_candidates, parse_fingerprint, parse_live_tree, run_live_preview,
};
use super::live::{decode_entities, dump_command, dump_path, excluded_package};
use super::live::{LiveHostSink, LivePlan, LiveSignal, LiveTreeError};
use super::live::{HOST_OUTLINE, HOST_PILL_HIDE, HOST_PILL_SHOW, MAX_DUMP_NODES, POINT_WAIT_LIMIT};
use super::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use super::PilotService;

const RUN: &str = "0123456789abcdef0123456789abcdef";
const SHOP_HOME: &str = concat!(
    "mResumedActivity: ActivityRecord{1a u0 com.example.shop/.MainActivity t9}\n",
    "__mesa_size__\nPhysical size: 1080x2400\n",
    "__mesa_rotation__\nmCurrentOrientation=0\n",
);
const OTHER_APP: &str = concat!(
    "mResumedActivity: ActivityRecord{2b u0 com.example.news/.Home t4}\n",
    "__mesa_size__\nPhysical size: 1080x2400\n",
    "__mesa_rotation__\nmCurrentOrientation=0\n",
);
const MESA_FRONT: &str = concat!(
    "mResumedActivity: ActivityRecord{3c u0 com.thamir.mesa/.MainActivity t1}\n",
    "__mesa_size__\nPhysical size: 1080x2400\n",
    "__mesa_rotation__\nmCurrentOrientation=0\n",
);

/// A fake `rish` device. Fingerprints are consumed in order and the last one
/// repeats; `dump` is what `uiautomator dump` prints (`None` fails it).
struct FakeDevice {
    fingerprints: Mutex<VecDeque<String>>,
    dump: Option<String>,
    hang_dump: bool,
    commands: Mutex<Vec<String>>,
}

impl FakeDevice {
    fn new(fingerprints: &[&str], dump: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            fingerprints: Mutex::new(fingerprints.iter().map(|s| (*s).to_owned()).collect()),
            dump,
            hang_dump: false,
            commands: Mutex::new(Vec::new()),
        })
    }

    fn hanging(fingerprint: &str) -> Arc<Self> {
        Arc::new(Self {
            fingerprints: Mutex::new(VecDeque::from([fingerprint.to_owned()])),
            dump: None,
            hang_dump: true,
            commands: Mutex::new(Vec::new()),
        })
    }

    fn commands(&self) -> Vec<String> {
        self.commands.lock().expect("commands").clone()
    }

    fn count(&self, needle: &str) -> usize {
        self.commands()
            .iter()
            .filter(|cmd| cmd.contains(needle))
            .count()
    }
}

fn output(stdout: String) -> RishOutput {
    RishOutput {
        code: 0,
        stdout: stdout.into_bytes(),
        stderr: String::new(),
    }
}

impl RishRunner for FakeDevice {
    fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.commands.lock().expect("commands").push(cmd.to_owned());
            if cmd.starts_with("dumpsys") {
                let mut queue = self.fingerprints.lock().expect("fingerprints");
                let next = if queue.len() > 1 {
                    queue.pop_front()
                } else {
                    queue.front().cloned()
                };
                return Ok(output(next.unwrap_or_default()));
            }
            if cmd.contains("uiautomator dump") {
                if self.hang_dump {
                    cancel.cancelled().await;
                    return Err("cancelled".to_owned());
                }
                return match &self.dump {
                    Some(xml) => Ok(output(xml.clone())),
                    None => Err("uiautomator failed".to_owned()),
                };
            }
            Ok(output(String::new()))
        })
    }

    fn warm_up<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move { Ok(2000) })
    }
}

type HostLog = Arc<Mutex<Vec<(String, String)>>>;

/// One started run: its join handle, the host log, the Stop token and the
/// channel the session would forward acknowledgements and Point here into.
struct Run {
    /// Keeps the service's state directory alive for the run.
    _dir: tempfile::TempDir,
    handle: JoinHandle<PilotLiveOutcome>,
    host: HostLog,
    token: CancellationToken,
    signals: UnboundedSender<LiveSignal>,
}

fn start(device: Arc<FakeDevice>, label: &str) -> Run {
    let dir = tempdir().expect("tempdir");
    let pilot = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        device.clone(),
    ));
    let host: HostLog = Arc::new(Mutex::new(Vec::new()));
    let sink_log = host.clone();
    let sink: LiveHostSink = Arc::new(move |kind: &str, payload: &str| {
        sink_log
            .lock()
            .expect("host log")
            .push((kind.to_owned(), payload.to_owned()));
    });
    let (signals, receiver) = unbounded_channel();
    let token = CancellationToken::new();
    let plan = LivePlan {
        run_id: RUN.to_owned(),
        generation_id: 1,
        label: label.to_owned(),
    };
    // Admission happens first, exactly as the session does it.
    let call = admit_live_run(&pilot, &plan, &token).expect("admitted");
    let handle = tokio::spawn(run_live_preview(plan, pilot, sink, receiver, call));
    Run {
        _dir: dir,
        handle,
        host,
        token,
        signals,
    }
}

fn host_calls(host: &HostLog, kind: &str) -> Vec<String> {
    host.lock()
        .expect("host log")
        .iter()
        .filter(|(k, _)| k == kind)
        .map(|(_, payload)| payload.clone())
        .collect()
}

/// Assert the run never sent an input command. Reads are the only device
/// work a preview may do.
fn assert_read_only(device: &FakeDevice) {
    for cmd in device.commands() {
        for forbidden in [
            "input ",
            "am start",
            "monkey",
            "pm uninstall",
            "tap",
            "swipe",
        ] {
            assert!(
                !cmd.contains(forbidden),
                "preview sent an action command: {cmd}"
            );
        }
    }
}

fn node(package: &str, text: &str, clickable: bool, enabled: bool, bounds: &str) -> String {
    format!(
        "<node index=\"0\" text=\"{text}\" class=\"android.widget.TextView\" package=\"{package}\" content-desc=\"\" clickable=\"{clickable}\" enabled=\"{enabled}\" password=\"false\" bounds=\"{bounds}\" />"
    )
}

fn screen(children: &[String]) -> String {
    format!(
        "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>\n<hierarchy rotation=\"0\">{}</hierarchy>",
        children.concat()
    )
}

fn shop_screen() -> String {
    screen(&[
        node(
            "com.example.shop",
            "Search",
            true,
            true,
            "[100,200][400,300]",
        ),
        node(
            "com.example.shop",
            "Other",
            true,
            true,
            "[100,400][400,500]",
        ),
    ])
}

#[tokio::test(start_paused = true)]
async fn nothing_is_read_before_point_here() {
    let device = FakeDevice::new(&[SHOP_HOME], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        device.count("dumpsys"),
        0,
        "no foreground read while waiting"
    );
    assert_eq!(device.count("uiautomator dump"), 0, "no dump while waiting");
    run.token.cancel();
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::Stopped);
    assert_eq!(device.count("uiautomator dump"), 0);
}

#[tokio::test(start_paused = true)]
async fn one_clear_match_is_outlined_once_and_released() {
    let device = FakeDevice::new(&[SHOP_HOME], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    run.signals.send(LiveSignal::OutlineDrawn).expect("signal");
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::Found);

    assert_eq!(device.count("uiautomator dump"), 1, "one dump per run");
    assert_eq!(
        host_calls(&run.host, HOST_OUTLINE),
        vec![format!("{RUN}\n100 200 400 300")]
    );
    assert_eq!(host_calls(&run.host, HOST_PILL_SHOW).len(), 2);
    assert_eq!(host_calls(&run.host, HOST_PILL_HIDE), vec![RUN.to_owned()]);
    assert_read_only(&device);
    // Cleanup removes the per-run dump on the way out.
    assert!(device.count(&format!("rm -f {}", dump_path(RUN))) >= 1);
}

#[tokio::test(start_paused = true)]
async fn duplicate_presses_cause_exactly_one_dump() {
    let device = FakeDevice::new(&[SHOP_HOME], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    for signal in [
        LiveSignal::PillShown,
        LiveSignal::Point,
        LiveSignal::Point,
        LiveSignal::Point,
        LiveSignal::OutlineDrawn,
    ] {
        run.signals.send(signal).expect("signal");
    }
    let outcome = run.handle.await.expect("join");
    assert_eq!(outcome, PilotLiveOutcome::Found);
    assert_eq!(device.count("uiautomator dump"), 1);
    assert_eq!(host_calls(&run.host, HOST_OUTLINE).len(), 1);
    assert_read_only(&device);
}

#[tokio::test(start_paused = true)]
async fn no_match_several_and_disabled_are_reported_and_nothing_is_drawn() {
    let missing = shop_screen();
    assert_no_outline("Missing", missing, PilotLiveOutcome::NoMatch).await;

    let twins = screen(&[
        node("com.example.shop", "Search", true, true, "[1,1][50,50]"),
        node("com.example.shop", "Search", true, true, "[1,60][50,100]"),
    ]);
    assert_no_outline("Search", twins, PilotLiveOutcome::Several(2)).await;

    let disabled = screen(&[node(
        "com.example.shop",
        "Send",
        true,
        false,
        "[1,1][50,50]",
    )]);
    assert_no_outline("Send", disabled, PilotLiveOutcome::Disabled).await;
}

/// Run one point-and-read against `xml` and assert it ended as `expected`
/// with nothing drawn.
async fn assert_no_outline(label: &str, xml: String, expected: PilotLiveOutcome) {
    let device = FakeDevice::new(&[SHOP_HOME], Some(xml));
    let run = start(device.clone(), label);
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(run.handle.await.expect("join"), expected, "label {label}");
    assert_eq!(device.count("uiautomator dump"), 1);
    assert!(host_calls(&run.host, HOST_OUTLINE).is_empty());
    assert_read_only(&device);
}

#[tokio::test(start_paused = true)]
async fn unicode_labels_match_exactly_and_substrings_do_not() {
    let xml = screen(&[node(
        "com.example.shop",
        "موافق",
        true,
        true,
        "[1,1][50,50]",
    )]);
    let device = FakeDevice::new(&[SHOP_HOME], Some(xml.clone()));
    let run = start(device, "موافق");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    run.signals.send(LiveSignal::OutlineDrawn).expect("signal");
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::Found);

    let device = FakeDevice::new(&[SHOP_HOME], Some(xml));
    let run = start(device, "موا");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::NoMatch);
}

#[tokio::test(start_paused = true)]
async fn label_inside_one_clickable_parent_outlines_the_parent_once() {
    // A clickable parent with a text child and a content-description that
    // repeats the same label: one control, counted once.
    let xml = screen(&[
        "<node index=\"0\" text=\"\" content-desc=\"Search\" class=\"android.widget.FrameLayout\" package=\"com.example.shop\" clickable=\"true\" enabled=\"true\" password=\"false\" bounds=\"[100,200][400,300]\">".to_owned(),
        node("com.example.shop", "Search", false, true, "[120,220][380,280]"),
        "</node>".to_owned(),
    ]);
    let device = FakeDevice::new(&[SHOP_HOME], Some(xml));
    let run = start(device, "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    run.signals.send(LiveSignal::OutlineDrawn).expect("signal");
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::Found);
    assert_eq!(
        host_calls(&run.host, HOST_OUTLINE),
        vec![format!("{RUN}\n100 200 400 300")]
    );
}

#[tokio::test(start_paused = true)]
async fn password_mesa_and_off_screen_nodes_are_never_candidates() {
    let xml = screen(&[
        "<node index=\"0\" text=\"Search\" class=\"x\" package=\"com.example.shop\" clickable=\"true\" enabled=\"true\" password=\"true\" bounds=\"[1,1][50,50]\" />".to_owned(),
        node("com.thamir.mesa", "Search", true, true, "[1,60][50,100]"),
        node("com.example.shop", "Search", true, true, "[5000,5000][6000,6000]"),
    ]);
    let device = FakeDevice::new(&[SHOP_HOME], Some(xml));
    let run = start(device, "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::NoMatch);
}

#[tokio::test(start_paused = true)]
async fn a_switched_app_between_the_reads_is_rejected() {
    let device = FakeDevice::new(&[SHOP_HOME, OTHER_APP], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(
        run.handle.await.expect("join"),
        PilotLiveOutcome::ContextChanged
    );
    assert!(host_calls(&run.host, HOST_OUTLINE).is_empty());
    assert_read_only(&device);
}

#[tokio::test(start_paused = true)]
async fn mesa_in_front_is_not_read_at_all() {
    let device = FakeDevice::new(&[MESA_FRONT], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(
        run.handle.await.expect("join"),
        PilotLiveOutcome::Blocked(mesa_proto::PilotLiveBlock::NotAnApp)
    );
    assert_eq!(device.count("uiautomator dump"), 0);
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_or_truncated_screen_stops_with_a_reason() {
    let device = FakeDevice::new(&[SHOP_HOME], None);
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(
        run.handle.await.expect("join"),
        PilotLiveOutcome::Blocked(mesa_proto::PilotLiveBlock::ScreenUnreadable)
    );

    let cut = shop_screen().replace("</hierarchy>", "");
    let device = FakeDevice::new(&[SHOP_HOME], Some(cut));
    let run = start(device, "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(
        run.handle.await.expect("join"),
        PilotLiveOutcome::Blocked(mesa_proto::PilotLiveBlock::ScreenIncomplete)
    );
}

#[tokio::test(start_paused = true)]
async fn a_missing_pill_acknowledgement_refuses_to_wait() {
    let device = FakeDevice::new(&[SHOP_HOME], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillFailed).expect("signal");
    assert_eq!(
        run.handle.await.expect("join"),
        PilotLiveOutcome::Blocked(mesa_proto::PilotLiveBlock::PillMissing)
    );
    assert_eq!(device.count("uiautomator dump"), 0);
    assert_eq!(host_calls(&run.host, HOST_PILL_HIDE).len(), 1, "released");
}

#[tokio::test(start_paused = true)]
async fn no_point_here_expires_after_thirty_seconds_without_a_read() {
    let device = FakeDevice::new(&[SHOP_HOME], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::TimedOut);
    assert_eq!(device.count("uiautomator dump"), 0);
    assert_eq!(POINT_WAIT_LIMIT, Duration::from_secs(30));
}

#[tokio::test(start_paused = true)]
async fn stop_while_the_dump_is_running_draws_nothing_and_cleans_up() {
    let device = FakeDevice::hanging(SHOP_HOME);
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(device.count("uiautomator dump"), 1, "the dump had started");
    run.token.cancel();
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::Stopped);
    assert!(host_calls(&run.host, HOST_OUTLINE).is_empty());
    assert!(device.count(&format!("rm -f {}", dump_path(RUN))) >= 1);
    assert_read_only(&device);
}

#[tokio::test(start_paused = true)]
async fn stop_during_the_outline_hold_removes_the_marker() {
    let device = FakeDevice::new(&[SHOP_HOME], Some(shop_screen()));
    let run = start(device, "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    run.signals.send(LiveSignal::OutlineDrawn).expect("signal");
    tokio::time::sleep(Duration::from_millis(500)).await;
    run.token.cancel();
    assert_eq!(run.handle.await.expect("join"), PilotLiveOutcome::Stopped);
    assert_eq!(host_calls(&run.host, HOST_PILL_HIDE).len(), 1);
}

#[test]
fn dump_command_carries_only_the_run_id_and_a_device_side_timeout() {
    let command = dump_command(RUN);
    assert!(command.contains("timeout 6 uiautomator dump"));
    assert!(command.contains(&format!("mesa_live_{RUN}.xml")));
    assert!(command.ends_with(&format!("rm -f {}", dump_path(RUN))));
    assert!(!command.contains("mesa_ui.xml"), "no shared MCP cache");
}

#[test]
fn the_parser_keeps_package_password_and_ancestry() {
    let xml = screen(&[
        "<node index=\"0\" class=\"x\" package=\"com.example.shop\" clickable=\"true\" enabled=\"true\" password=\"false\" bounds=\"[0,0][10,10]\">".to_owned(),
        "<node index=\"1\" text=\"a &amp; b &gt; c\" package=\"com.example.shop\" clickable=\"false\" enabled=\"true\" password=\"true\" bounds=\"[1,1][5,5]\" />".to_owned(),
        "</node>".to_owned(),
    ]);
    let tree = parse_live_tree(&xml).expect("parses");
    assert_eq!(tree.nodes.len(), 2);
    assert_eq!(tree.nodes[1].parent, Some(0));
    assert!(tree.nodes[1].password);
    assert_eq!(tree.nodes[1].package, "com.example.shop");
    assert_eq!(tree.nodes[1].text, "a & b > c");
}

#[test]
fn quotes_inside_attributes_do_not_end_a_tag() {
    let xml = screen(&[node("com.example.shop", "a > b", true, true, "[0,0][9,9]")]);
    let tree = parse_live_tree(&xml).expect("parses");
    assert_eq!(tree.nodes[0].text, "a > b");
}

#[test]
fn oversized_or_structureless_dumps_are_refused() {
    assert_eq!(
        parse_live_tree("<hierarchy></hierarchy>"),
        Err(LiveTreeError::Empty)
    );
    assert_eq!(parse_live_tree("nothing"), Err(LiveTreeError::NoHierarchy));
    assert_eq!(
        parse_live_tree("<hierarchy><node index=\"0\" "),
        Err(LiveTreeError::Truncated)
    );
    let huge = format!("<hierarchy>{}</hierarchy>", " ".repeat(2 * 1024 * 1024));
    assert_eq!(parse_live_tree(&huge), Err(LiveTreeError::TooLarge));
    let leaf = "<node index=\"0\" package=\"p\" bounds=\"[0,0][1,1]\" />";
    let many = leaf.repeat(MAX_DUMP_NODES + 1);
    let crowded = format!("<hierarchy>{many}</hierarchy>");
    assert_eq!(parse_live_tree(&crowded), Err(LiveTreeError::TooManyNodes));
}

#[test]
fn entities_decode_and_unknown_ones_survive() {
    assert_eq!(decode_entities("&amp;&lt;&gt;&quot;&apos;"), "&<>\"'");
    assert_eq!(decode_entities("&#10;&#x41;"), "\nA");
    assert_eq!(decode_entities("&nbsp; & x"), "&nbsp; & x");
}

#[test]
fn fingerprints_parse_the_foreground_display_and_rotation() {
    let fingerprint = parse_fingerprint(SHOP_HOME).expect("parses");
    assert_eq!(fingerprint.package, "com.example.shop");
    assert_eq!(fingerprint.screen, (0, 0, 1080, 2400));
    assert_eq!(fingerprint.rotation, "0");
    let override_size = "__mesa_size__\nPhysical size: 1080x2400\nOverride size: 900x1600\n";
    let parsed = parse_fingerprint(&format!(
        "mResumedActivity: x u0 a.b/.C t1\n{override_size}__mesa_rotation__\n"
    ))
    .expect("parses");
    assert_eq!(
        parsed.screen,
        (0, 0, 900, 1600),
        "the override is effective"
    );
    assert_eq!(parsed.rotation, "unknown", "no mCurrentOrientation line");
    assert!(parse_fingerprint("no activity here").is_none());
}

#[test]
fn candidates_exclude_system_and_mesa_packages() {
    assert!(excluded_package("com.thamir.mesa"));
    assert!(excluded_package("com.android.systemui"));
    assert!(excluded_package("moe.shizuku.privileged.api"));
    assert!(!excluded_package("com.android.settings"));
    let tree = parse_live_tree(&screen(&[node(
        "com.android.systemui",
        "Search",
        true,
        true,
        "[0,0][9,9]",
    )]))
    .expect("parses");
    assert!(live_candidates(&tree, (0, 0, 1080, 2400), "com.android.systemui").is_empty());
}

#[test]
fn the_top_resumed_form_is_read_and_two_packages_are_ambiguous() {
    let top = "topResumedActivity=ActivityRecord{9f2c u0 com.example.shop/.Main t9}\n\
        __mesa_size__\nPhysical size: 1080x2400\n__mesa_rotation__\nmCurrentOrientation=1\n";
    let parsed = parse_fingerprint(top).expect("parses");
    assert_eq!(parsed.package, "com.example.shop");
    assert_eq!(parsed.rotation, "1");
    let two = "mResumedActivity: x u0 a.b/.C t1\nmResumedActivity: y u0 c.d/.E t2\n\
        __mesa_size__\nPhysical size: 1080x2400\n__mesa_rotation__\n";
    assert!(
        parse_fingerprint(two).is_none(),
        "ambiguous focus is refused"
    );
    let missing_sections = "mResumedActivity: x u0 a.b/.C t1\n__mesa_size__\n";
    assert!(parse_fingerprint(missing_sections).is_none());
}

#[test]
fn an_empty_hierarchy_is_refused_as_incomplete() {
    assert_eq!(
        parse_live_tree("<?xml version='1.0' ?>\n<hierarchy rotation=\"0\"></hierarchy>"),
        Err(LiveTreeError::Empty)
    );
}

#[tokio::test(start_paused = true)]
async fn a_missing_draw_acknowledgement_is_unavailable_not_found() {
    let device = FakeDevice::new(&[SHOP_HOME], Some(shop_screen()));
    let run = start(device.clone(), "Search");
    run.signals.send(LiveSignal::PillShown).expect("signal");
    run.signals.send(LiveSignal::Point).expect("signal");
    assert_eq!(
        run.handle.await.expect("join"),
        PilotLiveOutcome::Blocked(mesa_proto::PilotLiveBlock::OutlineUnavailable)
    );
    assert_eq!(
        host_calls(&run.host, HOST_PILL_HIDE).len(),
        1,
        "overlay removed"
    );
}

#[tokio::test(start_paused = true)]
async fn a_control_of_another_package_is_never_outlined() {
    let xml = screen(&[node(
        "com.example.news",
        "Search",
        true,
        true,
        "[100,200][400,300]",
    )]);
    assert_no_outline("Search", xml, PilotLiveOutcome::NoMatch).await;
}

#[tokio::test(start_paused = true)]
async fn plain_text_without_a_clickable_parent_is_not_a_target() {
    let xml = screen(&[node(
        "com.example.shop",
        "Search",
        false,
        true,
        "[100,200][400,300]",
    )]);
    assert_no_outline("Search", xml, PilotLiveOutcome::NoMatch).await;
}

#[tokio::test(start_paused = true)]
async fn a_password_subtree_and_a_hidden_control_are_never_targets() {
    let password = "<node index=\"0\" text=\"\" package=\"com.example.shop\" clickable=\"true\" \
        enabled=\"true\" password=\"true\" bounds=\"[0,0][9,9]\"><node index=\"0\" \
        text=\"Search\" package=\"com.example.shop\" clickable=\"true\" enabled=\"true\" \
        password=\"false\" bounds=\"[0,0][9,9]\" /></node>";
    assert_no_outline(
        "Search",
        screen(&[password.to_owned()]),
        PilotLiveOutcome::NoMatch,
    )
    .await;
    let hidden = "<node index=\"0\" text=\"Search\" package=\"com.example.shop\" \
        clickable=\"true\" enabled=\"true\" password=\"false\" visible-to-user=\"false\" \
        bounds=\"[100,200][400,300]\" />";
    assert_no_outline(
        "Search",
        screen(&[hidden.to_owned()]),
        PilotLiveOutcome::NoMatch,
    )
    .await;
}
