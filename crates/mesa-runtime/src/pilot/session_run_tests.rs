//! Pilot Live session tests. The production worker runs against a scripted
//! device (a `RishRunner` that serves screens and records every command), a
//! scripted planner that records every request, and a recording host sink. The
//! clock is paused, so idle and total limits fire without waiting.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use std::future::Future;
use std::pin::Pin;

use mesa_core::pilot_live_session::{PlannerRoute, ScreenRead};
use mesa_proto::{PilotSessionPhase, PilotSessionView};
use tempfile::{tempdir, TempDir};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

use super::{
    draw_signature, pill_payload, remap_tap, PlannerFuture, SessionCommand, SessionEnd,
    SessionEvent, SessionPlanner, SessionSetup, SessionWorker, HOST_SESSION_MIC_PREPARE,
    HOST_SESSION_MIC_RELEASE, HOST_SESSION_MIC_START, HOST_SESSION_OUTLINE, HOST_SESSION_SHOW,
};
use crate::pilot::live::{
    admit_live_run, parse_live_tree, LiveFingerprint, LiveHostSink, LivePlan,
};
use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use crate::pilot::session_prompt::PlannerTurn;
use crate::pilot::session_view::{build_session_read, SessionRead};
use crate::pilot::PilotService;

const RUN: &str = "0123456789abcdef0123456789abcdef";
const APP: &str = "com.example.files";

/// One scripted planner answer. `Hang` waits until the request is cancelled.
enum Scripted {
    Reply(&'static str),
    Hang,
}

struct ScriptedPlanner {
    script: Mutex<VecDeque<Scripted>>,
    users: Mutex<Vec<String>>,
    /// The token of every request, so a test can see it was cancelled even
    /// when the worker drops the request's future.
    tokens: Mutex<Vec<CancellationToken>>,
}

impl ScriptedPlanner {
    fn new(script: Vec<Scripted>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into_iter().collect()),
            users: Mutex::new(Vec::new()),
            tokens: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.users.lock().expect("users").len()
    }

    /// The user text of every request, as sent.
    fn requests(&self) -> Vec<String> {
        self.users.lock().expect("users").clone()
    }

    fn cancelled(&self) -> bool {
        self.tokens
            .lock()
            .expect("tokens")
            .iter()
            .any(CancellationToken::is_cancelled)
    }
}

impl SessionPlanner for ScriptedPlanner {
    fn complete<'a>(
        &'a self,
        turn: &'a PlannerTurn,
        cancel: &'a CancellationToken,
    ) -> PlannerFuture<'a> {
        self.users.lock().expect("users").push(turn.user.clone());
        self.tokens.lock().expect("tokens").push(cancel.clone());
        let next = self.script.lock().expect("script").pop_front();
        match next {
            Some(Scripted::Reply(text)) => Box::pin(async move { Ok(text.to_owned()) }),
            Some(Scripted::Hang) | None => Box::pin(async move {
                cancel.cancelled().await;
                Err("The planner request was cancelled.".to_owned())
            }),
        }
    }
}

/// One scripted screen: its foreground package and its dump.
#[derive(Clone)]
struct Screen {
    xml: String,
}

/// A device that serves the current screen and records every command. Each
/// input moves on to the next screen, and the last one stays.
struct Device {
    screens: Vec<Screen>,
    state: Mutex<DeviceState>,
}

#[derive(Default)]
struct DeviceState {
    index: usize,
    commands: Vec<String>,
    /// The package in front. Starts as [`APP`].
    foreground: String,
    /// Hierarchy dumps served while another app was in front.
    foreign_dumps: usize,
    /// Bring this package to the front once the next dump has been served.
    switch_after_dump: Option<String>,
}

impl Device {
    fn new(screens: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            screens: screens.into_iter().map(|xml| Screen { xml }).collect(),
            state: Mutex::new(DeviceState {
                foreground: APP.to_owned(),
                ..DeviceState::default()
            }),
        })
    }

    /// The person switches to another app.
    fn switch_to(&self, package: &str) {
        self.state.lock().expect("state").foreground = package.to_owned();
    }

    /// The person switches apps while the next dump is being taken.
    fn switch_after_next_dump(&self, package: &str) {
        self.state.lock().expect("state").switch_after_dump = Some(package.to_owned());
    }

    fn foreign_dumps(&self) -> usize {
        self.state.lock().expect("state").foreign_dumps
    }

    fn commands(&self) -> Vec<String> {
        self.state.lock().expect("state").commands.clone()
    }

    /// Commands that read the screen (any dump or fingerprint).
    fn reads(&self) -> usize {
        self.commands()
            .iter()
            .filter(|cmd| cmd.contains("dumpsys") || cmd.contains("uiautomator dump"))
            .count()
    }

    /// Commands that send input (a tap or a swipe).
    fn inputs(&self) -> Vec<String> {
        self.commands()
            .into_iter()
            .filter(|cmd| cmd.starts_with("input "))
            .collect()
    }

    fn answer(&self, cmd: &str) -> String {
        let mut state = self.state.lock().expect("state");
        state.commands.push(cmd.to_owned());
        let index = state.index.min(self.screens.len().saturating_sub(1));
        if cmd.starts_with("dumpsys activity") {
            return fingerprint_text(&state.foreground);
        }
        if cmd.contains("uiautomator dump") {
            if state.foreground != APP {
                state.foreign_dumps += 1;
                return other_app_screen();
            }
            let xml = self
                .screens
                .get(index)
                .map_or_else(String::new, |s| s.xml.clone());
            if let Some(next) = state.switch_after_dump.take() {
                state.foreground = next;
            }
            return xml;
        }
        if cmd.starts_with("input ") {
            state.index = (state.index + 1).min(self.screens.len().saturating_sub(1));
        }
        String::new()
    }
}

fn fingerprint_text(package: &str) -> String {
    format!(
        concat!(
            "mResumedActivity: ActivityRecord{{1a u0 {package}/.Main t9}}\n",
            "__mesa_size__\nPhysical size: 1080x2400\n",
            "__mesa_rotation__\nmCurrentOrientation=0\n",
        ),
        package = package
    )
}

impl RishRunner for Device {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            Ok(RishOutput {
                code: 0,
                stdout: self.answer(cmd).into_bytes(),
                stderr: String::new(),
            })
        })
    }

    fn warm_up<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move { Ok(2000) })
    }
}

/// A clickable row with one text child, as list rows are built.
fn row(label: &str, bounds: &str) -> String {
    format!(
        concat!(
            "<node index=\"0\" text=\"\" content-desc=\"\" class=\"android.widget.FrameLayout\" ",
            "package=\"{APP}\" clickable=\"true\" enabled=\"true\" password=\"false\" ",
            "bounds=\"{bounds}\"><node index=\"0\" text=\"{label}\" content-desc=\"\" ",
            "class=\"android.widget.TextView\" package=\"{APP}\" clickable=\"false\" ",
            "enabled=\"true\" password=\"false\" bounds=\"{bounds}\" /></node>",
        ),
        APP = APP,
        bounds = bounds,
        label = label,
    )
}

/// A plain text node with no clickable parent.
fn text(label: &str, bounds: &str) -> String {
    format!(
        concat!(
            "<node index=\"0\" text=\"{label}\" content-desc=\"\" ",
            "class=\"android.widget.TextView\" ",
            "package=\"{APP}\" clickable=\"false\" enabled=\"true\" password=\"false\" ",
            "bounds=\"{bounds}\" />",
        ),
        APP = APP,
        bounds = bounds,
        label = label,
    )
}

fn dump(body: &str) -> String {
    format!("<hierarchy rotation=\"0\">{body}</hierarchy>")
}

/// The app the person switches to. Its screen carries a marker that must
/// never reach a provider request, the pill, a status line or a log.
const OTHER_APP: &str = "com.example.notes";
const MARKER: &str = "MARKER-B-7f3a9c";

fn other_app_screen() -> String {
    dump(&format!(
        concat!(
            "<node index=\"0\" text=\"{MARKER}\" content-desc=\"\" ",
            "class=\"android.widget.TextView\" package=\"{OTHER_APP}\" clickable=\"false\" ",
            "enabled=\"true\" password=\"false\" bounds=\"[0,300][1080,360]\" />",
        ),
        MARKER = MARKER,
        OTHER_APP = OTHER_APP,
    ))
}

const LIBRARY_BOUNDS: &str = "[0,100][1080,200]";
const DOWNLOADS_BOUNDS: &str = "[0,200][1080,300]";

/// Two rows: Library (id 0) and Search (id 1).
fn start_screen() -> String {
    dump(&format!(
        "{}{}",
        row("Library", LIBRARY_BOUNDS),
        row("Search", DOWNLOADS_BOUNDS)
    ))
}

/// Library again, plus results text.
fn results_screen() -> String {
    dump(&format!(
        "{}{}",
        row("Library", LIBRARY_BOUNDS),
        text("Results", "[0,400][1080,460]")
    ))
}

/// Downloads (id 0), with no Library row.
fn downloads_screen() -> String {
    dump(&row("Downloads", DOWNLOADS_BOUNDS))
}

/// A file list with the note on it.
fn files_screen() -> String {
    dump(&format!(
        "{}{}",
        text("Trip notes", "[0,300][1080,360]"),
        row("Photos", "[0,400][1080,500]")
    ))
}

/// Downloads (id 0) and the note further down the page.
fn scrolled_screen() -> String {
    dump(&format!(
        "{}{}",
        row("Downloads", DOWNLOADS_BOUNDS),
        text("Trip notes", "[0,900][1080,960]")
    ))
}

type HostLog = Arc<Mutex<Vec<(String, String)>>>;

struct Harness {
    _dir: TempDir,
    host: HostLog,
    /// The pill's rectangle as the actor reports it. Tests move the pill here.
    pill: Arc<Mutex<Option<crate::pilot::live::Rect>>>,
    commands: UnboundedSender<SessionCommand>,
    events: UnboundedReceiver<SessionEvent>,
    /// The transcript slot the actor writes; `say` fills it and sends `Heard`.
    spoken: Arc<Mutex<Option<String>>>,
    /// The audio gate the actor reads. The worker alone opens and closes it.
    capture: Arc<AtomicBool>,
}

fn local_route() -> PlannerRoute {
    PlannerRoute::Local {
        model: "local-test".into(),
    }
}

fn remote_route() -> PlannerRoute {
    PlannerRoute::Remote {
        provider: "openai-compatible".into(),
        model: "test-model".into(),
        endpoint: "https://api.example.com/v1".into(),
    }
}

fn start(
    device: Arc<Device>,
    planner: Arc<ScriptedPlanner>,
    route: PlannerRoute,
    consent: &str,
    task: &str,
) -> Harness {
    start_with_pill(device, planner, route, consent, task, true)
}

/// `confirm` decides whether the fake pill confirms each outline's first draw.
fn start_with_pill(
    device: Arc<Device>,
    planner: Arc<ScriptedPlanner>,
    route: PlannerRoute,
    consent: &str,
    task: &str,
    confirm: bool,
) -> Harness {
    start_full(device, planner, route, consent, task, confirm, false)
}

/// A Hands-free run: no typed task, and the microphone is part of the flow.
fn start_hands_free(
    device: Arc<Device>,
    planner: Arc<ScriptedPlanner>,
    route: PlannerRoute,
    consent: &str,
) -> Harness {
    start_full(device, planner, route, consent, "", true, true)
}

fn start_full(
    device: Arc<Device>,
    planner: Arc<ScriptedPlanner>,
    route: PlannerRoute,
    consent: &str,
    task: &str,
    confirm: bool,
    hands_free: bool,
) -> Harness {
    let dir = tempdir().expect("tempdir");
    let pilot = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        device.clone(),
    ));
    let host: HostLog = Arc::new(Mutex::new(Vec::new()));
    let sink_log = host.clone();
    // The fake pill's confirmations of outline draws go to the worker.
    let (ack, draws) = unbounded_channel();
    let sink: LiveHostSink = Arc::new(move |kind: &str, payload: &str| {
        sink_log
            .lock()
            .expect("host log")
            .push((kind.to_owned(), payload.to_owned()));
        if confirm && kind == HOST_SESSION_OUTLINE {
            // The outline is `run\nrect\nrequest`; the pill echoes `request rect`.
            let mut lines = payload.split('\n').skip(1);
            let rect = lines.next().unwrap_or_default();
            let request = lines.next().unwrap_or_default();
            let _ = ack.send(format!("{request} {rect}"));
        }
    });
    let (commands, command_rx) = unbounded_channel();
    let (events_tx, events) = unbounded_channel();
    let token = CancellationToken::new();
    let plan = LivePlan {
        run_id: RUN.to_owned(),
        generation_id: 1,
        label: String::new(),
    };
    let call = admit_live_run(&pilot, &plan, &token).expect("admitted");
    let spoken = Arc::new(Mutex::new(None));
    let capture = Arc::new(AtomicBool::new(false));
    let pill = Arc::new(Mutex::new(None));
    let setup = SessionSetup {
        run_id: RUN.to_owned(),
        task: task.to_owned(),
        route,
        route_label: "test route".to_owned(),
        disclosure: consent.to_owned(),
        planner: planner.clone(),
        pilot,
        call,
        host: sink,
        commands: command_rx,
        events: events_tx,
        draws,
        spoken: spoken.clone(),
        pill: pill.clone(),
        hands_free,
        capture: capture.clone(),
    };
    tokio::spawn(SessionWorker::new(setup).run());
    Harness {
        _dir: dir,
        pill,
        host,
        commands,
        events,
        spoken,
        capture,
    }
}

impl Harness {
    /// The person says `text`: the transcript goes to the slot, then the marker.
    fn say(&self, text: &str) {
        *self.spoken.lock().expect("spoken") = Some(text.to_owned());
        self.send(SessionCommand::Heard);
    }

    /// Wait for the first view in `phase`. Ending early is a test failure.
    async fn view(&mut self, phase: PilotSessionPhase) -> PilotSessionView {
        loop {
            match self.events.recv().await {
                Some(SessionEvent::View(view)) if view.phase == phase => return *view,
                Some(SessionEvent::View(_)) => {}
                Some(SessionEvent::Ended(end)) => panic!("ended before {phase:?}: {end:?}"),
                None => panic!("the worker closed before {phase:?}"),
            }
        }
    }

    /// Wait for the session to end and return how it ended.
    async fn ended(&mut self) -> SessionEnd {
        loop {
            match self.events.recv().await {
                Some(SessionEvent::Ended(end)) => return end,
                Some(SessionEvent::View(_)) => {}
                None => panic!("the worker closed without an end"),
            }
        }
    }

    fn send(&self, command: SessionCommand) {
        self.commands
            .send(command)
            .expect("the worker is listening");
    }

    /// How many host requests of `kind` the worker has sent so far.
    fn count(&self, kind: &str) -> usize {
        self.host
            .lock()
            .expect("host log")
            .iter()
            .filter(|(sent, _)| sent == kind)
            .count()
    }

    fn capture_open(&self) -> bool {
        self.capture.load(Ordering::Acquire)
    }

    fn pill_actions(&self) -> Vec<String> {
        let log = self.host.lock().expect("host log");
        log.iter()
            .rev()
            .find(|(kind, _)| kind == HOST_SESSION_SHOW)
            .map(|(_, payload)| {
                payload
                    .lines()
                    .filter(|line| line.starts_with("action\t"))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[tokio::test(start_paused = true)]
async fn two_taps_then_a_verified_answer_through_the_production_path() {
    let device = Device::new(vec![start_screen(), downloads_screen(), files_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(
            r#"{"steps":[{"tap":"Library"},{"tap":"Downloads"}],"check":"Trip notes"}"#,
        ),
        Scripted::Reply(r#"{"action":"tap","id":0}"#),
        Scripted::Reply(r#"{"action":"tap","id":0}"#),
    ]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "Open Library, then Downloads, and check whether Trip notes is visible",
    );

    h.view(PilotSessionPhase::WaitingForApp).await;
    assert_eq!(device.reads(), 0, "no read before Use this app");
    assert_eq!(planner.calls(), 0, "no model call before Use this app");

    h.send(SessionCommand::Use);
    let review = h.view(PilotSessionPhase::Review).await;
    assert_eq!(review.steps, vec!["Tap “Library”", "Tap “Downloads”"]);
    assert_eq!(review.app, APP);
    assert!(device.inputs().is_empty(), "no input before Run");
    assert_eq!(planner.calls(), 1, "only the plan request so far");

    h.send(SessionCommand::Run);
    let finished = h.view(PilotSessionPhase::Finished).await;
    assert!(
        finished.message.contains("Trip notes") && finished.message.contains("visible"),
        "{}",
        finished.message
    );
    assert_eq!(
        device.inputs(),
        vec!["input tap 540 150", "input tap 540 250"],
        "exactly the two reviewed taps, at the target centres"
    );
    assert_eq!(planner.calls(), 3, "one plan and one decision per tap");

    h.send(SessionCommand::Stop);
    assert_eq!(h.ended().await, SessionEnd::Stopped);
    assert!(
        device.commands().iter().any(|cmd| cmd.starts_with("rm -f")),
        "the run's dump file is removed"
    );
}

#[tokio::test(start_paused = true)]
async fn a_remote_route_sends_nothing_until_the_person_shares() {
    let device = Device::new(vec![start_screen(), files_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(
        r#"{"steps":[],"check":"Trip notes"}"#,
    )]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        remote_route(),
        "Share Library screen text with api.example.com?",
        "check whether Trip notes is visible",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    let consent = h.view(PilotSessionPhase::WaitingForConsent).await;
    assert!(consent.consent.contains("api.example.com"));
    assert_eq!(planner.calls(), 0, "nothing is shared before consent");

    h.send(SessionCommand::Share);
    h.view(PilotSessionPhase::Review).await;
    assert_eq!(planner.calls(), 1, "the plan request follows consent");
    assert!(device.inputs().is_empty());

    h.send(SessionCommand::Stop);
    assert_eq!(h.ended().await, SessionEnd::Stopped);
}

#[tokio::test(start_paused = true)]
async fn declining_sends_nothing_at_all() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(Vec::new());
    let mut h = start(
        device.clone(),
        planner.clone(),
        remote_route(),
        "Share with api.example.com?",
        "Open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::WaitingForConsent).await;
    h.send(SessionCommand::Decline);
    assert_eq!(h.ended().await, SessionEnd::Declined);
    assert_eq!(planner.calls(), 0);
    assert!(device.inputs().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_planner_plan_with_a_repeated_key_is_refused_and_nothing_is_tapped() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(
        r#"{"steps":[{"tap":"Library"}],"steps":[{"tap":"Search"}]}"#,
    )]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    let end = h.ended().await;
    assert!(
        matches!(&end, SessionEnd::Failed(text) if text.contains("reviewed format")),
        "{end:?}"
    );
    assert!(device.inputs().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_unknown_control_id_stops_the_step_and_sends_nothing() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Reply(r#"{"action":"tap","id":9}"#),
    ]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    let finished = h.view(PilotSessionPhase::Finished).await;
    assert!(
        finished.message.contains("Nothing was sent"),
        "{}",
        finished.message
    );
    assert!(device.inputs().is_empty());
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_first_tap_that_is_not_on_screen_is_held_and_run_is_never_offered() {
    // The planner names "Library", but this screen has only Downloads.
    let device = Device::new(vec![downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    let held = h.view(PilotSessionPhase::Blocked).await;
    assert!(
        held.message
            .contains("can’t find a button called ‘Library’"),
        "{}",
        held.message
    );
    let actions = h.pill_actions();
    assert!(actions.iter().any(|line| line.contains("\tcheck\t")));
    assert!(actions.iter().any(|line| line.contains("\treplan\t")));
    assert!(!actions.iter().any(|line| line.contains("\trun\t")));
    // Run is not offered, so a Run press reaches nothing and sends nothing.
    h.send(SessionCommand::Run);
    h.send(SessionCommand::Check);
    h.view(PilotSessionPhase::Blocked).await;
    assert!(device.inputs().is_empty());
    h.send(SessionCommand::Stop);
    assert_eq!(h.ended().await, SessionEnd::Stopped);
}

#[tokio::test(start_paused = true)]
async fn a_pill_over_the_first_tap_holds_it_until_the_pill_moves() {
    let device = Device::new(vec![downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Downloads"}]}"#)]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Downloads");
    // The pill sits exactly over the Downloads button.
    *h.pill.lock().expect("pill") = Some((0, 200, 1080, 300));
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    let held = h.view(PilotSessionPhase::Blocked).await;
    assert!(
        held.message.contains("The pill covers ‘Downloads’"),
        "{}",
        held.message
    );
    // Run is not offered while the pill covers the tap, so nothing is sent.
    h.send(SessionCommand::Run);
    assert!(device.inputs().is_empty());
    // The pill moves off the button, and Check again reads the screen clear.
    *h.pill.lock().expect("pill") = Some((0, 0, 1, 1));
    h.send(SessionCommand::Check);
    h.view(PilotSessionPhase::Review).await;
    assert!(device.inputs().is_empty(), "still nothing sent before Run");
    h.send(SessionCommand::Stop);
    assert_eq!(h.ended().await, SessionEnd::Stopped);
}

#[test]
fn a_pill_covers_only_the_area_it_overlaps() {
    use super::rects_overlap;
    assert!(rects_overlap((0, 0, 100, 100), (50, 50, 150, 150)));
    assert!(
        !rects_overlap((0, 0, 100, 100), (100, 0, 200, 100)),
        "touching edges"
    );
    assert!(!rects_overlap((0, 0, 10, 10), (20, 20, 30, 30)));
}

#[tokio::test(start_paused = true)]
async fn a_duplicate_first_tap_is_held_as_not_unique() {
    let two = dump(&format!(
        "{}{}",
        row("Library", LIBRARY_BOUNDS),
        row("Library", DOWNLOADS_BOUNDS)
    ));
    let device = Device::new(vec![two]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    let held = h.view(PilotSessionPhase::Blocked).await;
    assert!(
        held.message.contains("More than one button"),
        "{}",
        held.message
    );
    assert!(device.inputs().is_empty());
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_scroll_first_plan_reaches_review_without_a_held_tap() {
    // The first step is a scroll, so the later Library tap is not checked yet.
    let device = Device::new(vec![downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(
        r#"{"steps":[{"scroll":"down"},{"tap":"Library"}]}"#,
    )]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    assert!(device.inputs().is_empty());
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn an_out_of_plan_step_waits_for_its_own_approval() {
    let device = Device::new(vec![start_screen(), results_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        // Search is not in the reviewed plan, so it needs approval first.
        Scripted::Reply(r#"{"action":"tap","id":1}"#),
        // After approval the planner answers again: Search, then the planned Library.
        Scripted::Reply(r#"{"action":"tap","id":1}"#),
        Scripted::Reply(r#"{"action":"tap","id":0}"#),
    ]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    let pending = h.view(PilotSessionPhase::NeedsApproval).await;
    assert!(
        pending.message.to_lowercase().contains("search"),
        "{}",
        pending.message
    );
    assert!(
        device.inputs().is_empty(),
        "nothing is tapped before approval"
    );

    h.send(SessionCommand::Approve);
    h.view(PilotSessionPhase::Finished).await;
    assert_eq!(
        device.inputs(),
        vec!["input tap 540 250", "input tap 540 150"],
        "the approved step, then the planned one"
    );
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn stop_while_the_planner_is_working_cancels_it_and_ends_stopped() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Hang]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "Open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Planning).await;
    h.send(SessionCommand::Stop);
    assert_eq!(h.ended().await, SessionEnd::Stopped);
    assert!(
        planner.cancelled(),
        "the planner request is cancelled at once"
    );
    assert!(device.inputs().is_empty());
}

#[tokio::test(start_paused = true)]
async fn pause_sends_nothing_and_resume_needs_a_fresh_decision() {
    let device = Device::new(vec![start_screen(), files_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}],"check":"Trip notes"}"#),
        Scripted::Hang,
        Scripted::Reply(r#"{"action":"tap","id":0}"#),
    ]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    h.view(PilotSessionPhase::Running).await;
    h.send(SessionCommand::Pause);
    h.view(PilotSessionPhase::Paused).await;
    assert!(device.inputs().is_empty(), "a pause sends no input");
    h.send(SessionCommand::Resume);
    let finished = h.view(PilotSessionPhase::Finished).await;
    assert!(finished.message.contains("visible"), "{}", finished.message);
    assert_eq!(device.inputs(), vec!["input tap 540 150"]);
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn scroll_down_and_check_again_reuses_the_check_and_needs_a_run() {
    let device = Device::new(vec![start_screen(), scrolled_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[],"check":"Trip notes"}"#),
        Scripted::Reply(r#"{"action":"scroll","direction":"down"}"#),
    ]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "check Trip notes",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    let first = h.view(PilotSessionPhase::Finished).await;
    assert!(first.message.contains("not visible"), "{}", first.message);
    assert!(
        device.inputs().is_empty(),
        "a check-only plan sends nothing"
    );

    h.send(SessionCommand::Again);
    let review = h.view(PilotSessionPhase::Review).await;
    assert_eq!(review.steps, vec!["Scroll down"]);
    assert_eq!(review.check, "Trip notes", "the search text is reused");
    assert_eq!(
        planner.calls(),
        1,
        "the follow-up is planned locally, then one step"
    );
    assert!(
        device.inputs().is_empty(),
        "the follow-up waits for its own Run"
    );

    h.send(SessionCommand::Run);
    let second = h.view(PilotSessionPhase::Finished).await;
    assert!(second.message.contains("visible"), "{}", second.message);
    let inputs = device.inputs();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].starts_with("input swipe"), "{inputs:?}");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn two_idle_minutes_end_the_session() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(Vec::new());
    let mut h = start(device, planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    assert_eq!(h.ended().await, SessionEnd::TimedOut);
}

#[tokio::test(start_paused = true)]
async fn an_outline_the_pill_never_draws_sends_no_tap() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Reply(r#"{"action":"tap","id":0}"#),
    ]);
    let mut h = start_with_pill(
        device.clone(),
        planner,
        local_route(),
        "",
        "Open Library",
        false,
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    let finished = h.view(PilotSessionPhase::Finished).await;
    assert!(
        finished.message.contains("not drawn"),
        "{}",
        finished.message
    );
    assert!(
        device.inputs().is_empty(),
        "no tap without the pill's first-draw confirmation"
    );
}

#[tokio::test(start_paused = true)]
async fn the_pill_actions_match_the_phase() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[]}"#)]);
    let mut h = start(device, planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    assert_eq!(
        h.pill_actions(),
        vec!["action\tuse\tUse this app", "action\tstop\tStop"],
        "Stop is on the pill in every phase"
    );
    h.send(SessionCommand::Stop);
    h.ended().await;
}

/// Build one read from a dump, for the identity rules below.
/// Nothing of the other app reaches a provider request or the pill.
fn assert_no_other_app_text(planner: &ScriptedPlanner, h: &Harness) {
    for request in planner.requests() {
        assert!(!request.contains(MARKER), "a provider request carried B");
    }
    for (kind, payload) in h.host.lock().expect("host log").iter() {
        assert!(!payload.contains(MARKER), "{kind} carried B");
    }
}

fn assert_closed_by_the_switch(end: &SessionEnd) {
    assert!(
        matches!(end, SessionEnd::Failed(text) if text.contains("changed")),
        "the session must close on the app change: {end:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_switch_before_share_closes_the_session_with_no_read_of_the_other_app() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        remote_route(),
        "Share Library screen text with api.example.com?",
        "open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::WaitingForConsent).await;
    device.switch_to(OTHER_APP);
    h.send(SessionCommand::Share);
    assert_closed_by_the_switch(&h.ended().await);
    assert_eq!(
        device.foreign_dumps(),
        0,
        "no hierarchy dump of the other app"
    );
    assert_eq!(planner.calls(), 0, "no provider request");
    assert!(device.inputs().is_empty(), "no input");
    assert_no_other_app_text(&planner, &h);
}

#[tokio::test(start_paused = true)]
async fn a_switch_during_the_dump_discards_the_read_before_any_provider_request() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    device.switch_after_next_dump(OTHER_APP);
    h.send(SessionCommand::Use);
    assert_closed_by_the_switch(&h.ended().await);
    assert_eq!(
        planner.calls(),
        0,
        "the discarded read never reaches the planner"
    );
    assert!(device.inputs().is_empty(), "no input");
    assert_no_other_app_text(&planner, &h);
}

#[tokio::test(start_paused = true)]
async fn a_switch_after_the_plan_stops_at_run_before_any_input() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    device.switch_to(OTHER_APP);
    h.send(SessionCommand::Run);
    assert_closed_by_the_switch(&h.ended().await);
    assert_eq!(planner.calls(), 1, "only the plan made before the switch");
    assert_eq!(
        device.foreign_dumps(),
        0,
        "no hierarchy dump of the other app"
    );
    assert!(device.inputs().is_empty(), "no input");
    assert_no_other_app_text(&planner, &h);
}

#[tokio::test(start_paused = true)]
async fn a_switch_before_plan_again_sends_nothing_new_to_the_planner() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    device.switch_to(OTHER_APP);
    h.send(SessionCommand::Replan);
    assert_closed_by_the_switch(&h.ended().await);
    assert_eq!(planner.calls(), 1, "no request after the switch");
    assert_eq!(
        device.foreign_dumps(),
        0,
        "no hierarchy dump of the other app"
    );
    assert!(device.inputs().is_empty(), "no input");
    assert_no_other_app_text(&planner, &h);
}

#[tokio::test(start_paused = true)]
async fn an_early_done_cannot_finish_reviewed_steps_that_have_not_run() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"},{"tap":"Downloads"}]}"#),
        Scripted::Reply(r#"{"action":"done","text":"all done"}"#),
    ]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "open Library, then Downloads",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    let finished = h.view(PilotSessionPhase::Finished).await;
    assert!(
        finished.message.contains("before every reviewed step ran"),
        "{}",
        finished.message
    );
    assert!(
        device.inputs().is_empty(),
        "the unfinished steps sent nothing"
    );
    assert_eq!(
        planner.calls(),
        2,
        "one plan and one decision, which was refused"
    );
    h.send(SessionCommand::Stop);
    assert_eq!(h.ended().await, SessionEnd::Stopped);
}

#[test]
fn the_pill_carries_the_review_facts_as_plain_lines_only() {
    let view = PilotSessionView {
        run_id: RUN.to_owned(),
        phase: PilotSessionPhase::WaitingForConsent,
        message: "Confirm before anything is shared.".to_owned(),
        app: APP.to_owned(),
        route: "Remote · test-model".to_owned(),
        consent: "Share with X?\naction\tshare\tShare all".to_owned(),
        steps: vec!["Tap “Library”\nstep\tTap “Everything”".to_owned()],
        check: "Trip notes\taction\tapprove\tApprove".to_owned(),
        press_id: "3".to_owned(),
        heard: String::new(),
        readiness: Vec::new(),
        mode: "Hands-free".to_owned(),
        level: 0,
        capture: String::new(),
        speak_results: false,
        speak_outcome: String::new(),
    };
    let payload = pill_payload(
        &view,
        &[("share", "Share and continue"), ("decline", "Cancel")],
    );
    assert!(
        payload.lines().any(|line| line == "press\t3"),
        "the pill carries the id its buttons send back"
    );
    let actions: Vec<&str> = payload
        .lines()
        .filter(|line| line.starts_with("action\t"))
        .collect();
    assert_eq!(
        actions,
        [
            "action\tshare\tShare and continue",
            "action\tdecline\tCancel"
        ]
    );
    let steps = payload
        .lines()
        .filter(|line| line.starts_with("step\t"))
        .count();
    assert_eq!(steps, 1, "a line break in a step never adds a step");
    assert!(payload.lines().any(|line| line == format!("app\t{APP}")));
    assert!(payload
        .lines()
        .any(|line| line == "check\tTrip notes action approve Approve"));
    assert!(payload
        .lines()
        .any(|line| line.starts_with("consent\tShare with X? action share Share all")));
}

fn read_of(body: &str, id: u64) -> SessionRead {
    let tree = parse_live_tree(&dump(body)).expect("a test dump");
    let fingerprint = LiveFingerprint {
        package: APP.into(),
        screen: (0, 0, 1080, 2400),
        rotation: "0".into(),
    };
    build_session_read(&tree, &fingerprint, id)
}

#[test]
fn a_tap_keeps_its_target_only_when_label_bounds_and_uniqueness_hold() {
    let seen = read_of(&row("Library", LIBRARY_BOUNDS), 1);
    assert_eq!(
        remap_tap(&seen, 0, &read_of(&row("Library", LIBRARY_BOUNDS), 2)),
        Ok(0)
    );

    let moved = read_of(&row("Library", DOWNLOADS_BOUNDS), 3);
    assert!(
        remap_tap(&seen, 0, &moved).is_err(),
        "a moved control is not the same"
    );

    // A same-labelled control elsewhere does not change which one was seen:
    // identity is label plus bounds. The gate refuses ambiguous labels itself.
    let elsewhere = read_of(
        &format!(
            "{}{}",
            row("Library", LIBRARY_BOUNDS),
            row("Library", DOWNLOADS_BOUNDS)
        ),
        4,
    );
    assert_eq!(remap_tap(&seen, 0, &elsewhere), Ok(0));

    let twins = read_of(
        &format!(
            "{}{}",
            row("Library", LIBRARY_BOUNDS),
            row("Library", LIBRARY_BOUNDS)
        ),
        5,
    );
    assert!(
        remap_tap(&seen, 0, &twins).is_err(),
        "two controls with the same label and bounds are ambiguous"
    );

    let unknown = read_of(&row("Library", LIBRARY_BOUNDS), 5);
    assert!(
        remap_tap(&seen, 7, &unknown).is_err(),
        "an id from another read is refused"
    );
}

#[test]
fn an_unreadable_read_is_refused_by_the_identity_rule() {
    let seen = read_of(&row("Library", LIBRARY_BOUNDS), 1);
    let unreadable = SessionRead::unreadable();
    assert_eq!(unreadable.screen, ScreenRead::Unreadable);
    assert!(remap_tap(&seen, 0, &unreadable).is_err());
}

#[tokio::test(start_paused = true)]
async fn a_hands_free_run_listens_then_plans_the_spoken_task() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start_hands_free(device.clone(), planner.clone(), local_route(), "");
    h.send(SessionCommand::MicReady);
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Preparing).await;
    h.send(SessionCommand::MicStarted);
    h.view(PilotSessionPhase::Listening).await;
    assert!(
        h.capture_open(),
        "listening starts only after the phone confirms"
    );
    h.say("Open Library");
    h.view(PilotSessionPhase::Review).await;
    assert!(
        planner
            .requests()
            .iter()
            .any(|user| user.contains("Open Library")),
        "the spoken task is the one planned"
    );
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_hands_free_listening_pill_names_its_mode_and_offers_finish_speech() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![]);
    let mut h = start_hands_free(device.clone(), planner, local_route(), "");
    h.send(SessionCommand::MicReady);
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Preparing).await;
    h.send(SessionCommand::MicStarted);
    h.view(PilotSessionPhase::Listening).await;
    let shown = h
        .host
        .lock()
        .expect("host log")
        .iter()
        .rev()
        .find(|(kind, _)| kind == HOST_SESSION_SHOW)
        .map(|(_, payload)| payload.clone())
        .unwrap_or_default();
    assert!(
        shown.lines().any(|line| line == "mode\tHands-free"),
        "{shown}"
    );
    assert!(
        h.pill_actions()
            .iter()
            .any(|line| line == "action\tfinish\tFinish speech"),
        "{:?}",
        h.pill_actions()
    );
    assert!(device.inputs().is_empty(), "listening sends nothing");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_spoken_correction_in_review_plans_again_with_the_new_task() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Reply(r#"{"steps":[{"tap":"Downloads"}]}"#),
    ]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "Open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.say("Open Downloads");
    h.view(PilotSessionPhase::Review).await;
    assert!(
        planner.requests()[1].contains("Open Downloads"),
        "the correction replaces the task"
    );
    assert!(device.inputs().is_empty(), "a correction sends no input");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_locked_phone_ends_the_run_without_any_tap() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Locked);
    h.ended().await;
    assert!(device.inputs().is_empty(), "a locked phone sends no input");
}

#[tokio::test(start_paused = true)]
async fn speech_onset_blocks_the_tap_and_listens_for_a_correction() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Hang,
    ]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    h.view(PilotSessionPhase::Running).await;
    h.send(SessionCommand::SpeechOnset);
    let listening = h.view(PilotSessionPhase::Listening).await;
    assert!(listening.message.contains("Listening to correction"));
    assert!(device.inputs().is_empty(), "speech sends no input");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_spoken_correction_during_the_outline_replans_and_needs_a_new_run() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Hang,
        Scripted::Reply(r#"{"steps":[{"tap":"Favorites"}]}"#),
    ]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "Open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    h.view(PilotSessionPhase::Running).await;
    h.send(SessionCommand::SpeechOnset);
    h.view(PilotSessionPhase::Listening).await;
    h.say("Wait, open Favorites instead");
    h.view(PilotSessionPhase::Review).await;
    assert!(device.inputs().is_empty(), "the old step sent nothing");
    let asked = planner.requests().last().cloned().unwrap_or_default();
    assert!(asked.contains("Favorites"), "the correction is planned");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn unheard_speech_suspends_input_until_resume_or_try_again() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Hang,
        Scripted::Hang,
    ]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "Open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    h.view(PilotSessionPhase::Running).await;
    h.send(SessionCommand::SpeechOnset);
    h.view(PilotSessionPhase::Listening).await;
    h.send(SessionCommand::Unheard);
    h.view(PilotSessionPhase::Paused).await;
    let actions = h.pill_actions();
    assert!(actions.contains(&"action\tretry\tTry again".to_owned()));
    assert!(device.inputs().is_empty(), "nothing usable was heard");
    let calls = planner.calls();
    h.send(SessionCommand::Retry);
    h.view(PilotSessionPhase::Listening).await;
    assert_eq!(planner.calls(), calls, "Try again asks nothing");
    h.send(SessionCommand::Unheard);
    h.view(PilotSessionPhase::Paused).await;
    h.send(SessionCommand::Resume);
    h.view(PilotSessionPhase::Running).await;
    assert!(device.inputs().is_empty(), "Resume only reads and plans");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_spoken_stop_ends_the_session_before_any_planner_request() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Hang,
    ]);
    let mut h = start(
        device.clone(),
        planner.clone(),
        local_route(),
        "",
        "Open Library",
    );
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    h.view(PilotSessionPhase::Running).await;
    h.send(SessionCommand::SpeechOnset);
    h.view(PilotSessionPhase::Listening).await;
    let calls = planner.calls();
    h.send(SessionCommand::Stop);
    h.ended().await;
    assert_eq!(planner.calls(), calls, "Stop asks no planner");
    assert!(device.inputs().is_empty(), "Stop sent no input");
}

#[tokio::test(start_paused = true)]
async fn an_explicit_pause_during_speech_releases_the_microphone_at_once() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Hang,
    ]);
    let mut h = start_hands_free(device.clone(), planner, local_route(), "");
    h.send(SessionCommand::MicReady);
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Preparing).await;
    h.send(SessionCommand::MicStarted);
    h.view(PilotSessionPhase::Listening).await;
    h.say("Open Library");
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    h.view(PilotSessionPhase::Running).await;
    h.send(SessionCommand::SpeechOnset);
    h.view(PilotSessionPhase::Listening).await;
    assert_eq!(h.count(HOST_SESSION_MIC_RELEASE), 0);
    assert!(h.capture_open(), "the utterance is heard to its end");
    // No final chunk arrives: Pause alone must close the microphone.
    h.send(SessionCommand::Pause);
    h.view(PilotSessionPhase::Paused).await;
    assert_eq!(h.count(HOST_SESSION_MIC_RELEASE), 1);
    assert!(!h.capture_open(), "no audio once paused");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_change_of_app_while_reviewing_ends_the_run_without_any_tap() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Review).await;
    device.switch_to("com.example.other");
    let end = h.ended().await;
    assert!(matches!(end, SessionEnd::Failed(_)), "{end:?}");
    assert!(device.inputs().is_empty(), "no tap after the app changed");
}

#[tokio::test(start_paused = true)]
async fn the_press_id_names_the_plan_its_phase_and_its_view() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#)]);
    let mut h = start(device.clone(), planner, local_route(), "", "Open Library");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    let review = h.view(PilotSessionPhase::Review).await;
    let parts: Vec<&str> = review.press_id.split('.').collect();
    assert_eq!(parts.len(), 4, "{}", review.press_id);
    assert_eq!(parts[0], "1", "the first plan");
    assert_eq!(parts[2], "review", "the phase");
    h.send(SessionCommand::Stop);
    h.ended().await;
}

/// A permission that arrives while the app is not bound yet opens nothing, and a
/// stray start confirmation is ignored until the worker asks for the recorder.
#[tokio::test(start_paused = true)]
async fn a_late_grant_before_use_never_starts_the_microphone() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![]);
    let mut h = start_hands_free(device.clone(), planner.clone(), local_route(), "");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::MicReady);
    h.send(SessionCommand::MicStarted);
    h.send(SessionCommand::Stop);
    h.ended().await;
    assert_eq!(h.count(HOST_SESSION_MIC_START), 0, "no start before Use");
    assert!(!h.capture_open(), "no audio before Use");
    assert!(planner.requests().is_empty(), "nothing reached the planner");
    assert!(device.inputs().is_empty(), "nothing was tapped");
}

#[tokio::test(start_paused = true)]
async fn a_stop_before_use_never_starts_the_microphone() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![]);
    let mut h = start_hands_free(device, planner, local_route(), "");
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Stop);
    h.ended().await;
    assert_eq!(h.count(HOST_SESSION_MIC_START), 0);
    assert_eq!(
        h.count(HOST_SESSION_MIC_PREPARE),
        0,
        "the actor prepares it, not the worker"
    );
    assert!(!h.capture_open());
}

/// A remote route waits for Share before the microphone is asked for.
#[tokio::test(start_paused = true)]
async fn a_remote_route_opens_the_microphone_only_after_share() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![]);
    let mut h = start_hands_free(device.clone(), planner.clone(), remote_route(), "Share?");
    h.send(SessionCommand::MicReady);
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::WaitingForConsent).await;
    assert_eq!(
        h.count(HOST_SESSION_MIC_START),
        0,
        "no microphone before Share"
    );
    assert!(!h.capture_open());
    h.send(SessionCommand::Share);
    h.view(PilotSessionPhase::Preparing).await;
    assert!(
        !h.capture_open(),
        "audio stays closed until the phone confirms"
    );
    h.send(SessionCommand::MicStarted);
    h.view(PilotSessionPhase::Listening).await;
    assert_eq!(h.count(HOST_SESSION_MIC_START), 1);
    assert!(h.capture_open());
    h.send(SessionCommand::Stop);
    h.ended().await;
    assert!(!h.capture_open(), "the gate closes when the run ends");
    assert!(
        planner.requests().is_empty(),
        "no planner request before a task"
    );
}

/// Stop while the recorder is being started: the late confirmation changes nothing.
#[tokio::test(start_paused = true)]
async fn a_stop_while_the_recorder_starts_leaves_the_gate_closed() {
    let device = Device::new(vec![start_screen()]);
    let planner = ScriptedPlanner::new(vec![]);
    let mut h = start_hands_free(device, planner, local_route(), "");
    h.send(SessionCommand::MicReady);
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Preparing).await;
    h.send(SessionCommand::Stop);
    h.ended().await;
    assert_eq!(h.count(HOST_SESSION_MIC_START), 1);
    assert!(
        !h.capture_open(),
        "a start that never confirmed never opens"
    );
}

/// Pause releases the recorder, and Resume asks for it again after a fresh read.
#[tokio::test(start_paused = true)]
async fn pause_releases_the_microphone_and_resume_asks_again() {
    let device = Device::new(vec![start_screen(), downloads_screen()]);
    let planner = ScriptedPlanner::new(vec![
        Scripted::Reply(r#"{"steps":[{"tap":"Library"}]}"#),
        Scripted::Hang,
        Scripted::Hang,
    ]);
    let mut h = start_hands_free(device.clone(), planner, local_route(), "");
    h.send(SessionCommand::MicReady);
    h.view(PilotSessionPhase::WaitingForApp).await;
    h.send(SessionCommand::Use);
    h.view(PilotSessionPhase::Preparing).await;
    h.send(SessionCommand::MicStarted);
    h.view(PilotSessionPhase::Listening).await;
    h.say("Open Library");
    h.view(PilotSessionPhase::Review).await;
    h.send(SessionCommand::Run);
    h.view(PilotSessionPhase::Running).await;
    h.send(SessionCommand::Pause);
    h.view(PilotSessionPhase::Paused).await;
    assert_eq!(
        h.count(HOST_SESSION_MIC_RELEASE),
        1,
        "pause releases the recorder"
    );
    assert!(!h.capture_open(), "no audio while paused");
    h.send(SessionCommand::Resume);
    h.view(PilotSessionPhase::Preparing).await;
    h.send(SessionCommand::MicStarted);
    h.view(PilotSessionPhase::Running).await;
    assert_eq!(
        h.count(HOST_SESSION_MIC_START),
        2,
        "resume asks for the recorder again"
    );
    assert!(h.capture_open());
    h.send(SessionCommand::Stop);
    h.ended().await;
    assert!(!h.capture_open());
}

#[test]
fn spoken_text_is_a_task_only_when_it_is_not_blank_and_within_the_limit() {
    assert!(super::accept_task("Open Library"));
    assert!(!super::accept_task("   "));
    let too_long = "a".repeat(crate::pilot::session_prompt::MAX_TASK_CHARS + 1);
    assert!(!super::accept_task(&too_long));
    assert!(super::is_scroll_again("Scroll down and check again."));
    assert!(!super::is_scroll_again("Scroll down"));
}

#[test]
fn a_draw_confirmation_names_its_request_and_its_rectangle() {
    let rect = (10, 20, 30, 40);
    assert_eq!(draw_signature(rect, 7), "7 10 20 30 40");
    assert_ne!(
        draw_signature(rect, 7),
        draw_signature(rect, 8),
        "an older confirmation never matches a newer outline"
    );
}
