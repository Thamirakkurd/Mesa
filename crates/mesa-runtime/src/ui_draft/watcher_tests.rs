//! Watcher tests: temporary files, paused time, gated and fault-injected walks,
//! and counters. No device, Gradle or network is involved.
//!
//! The poll loop reports each step it reaches (`Milestone`). A `Harness` moves
//! paused time only while the watcher is parked on the timer it fires, and waits
//! for each step to finish before the next mutation. Every wait is bounded in
//! real time, so a stuck watcher fails its test instead of hanging, and no wait
//! depends on virtual time.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use mesa_core::ui_draft::DraftAction;
use mesa_proto::UiFramework;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::oneshot;

use super::{
    spawn_observed, walk_tree, Milestone, ScanGate, Scanner, WalkError, WatchEvent, WatcherHandle,
    DEBOUNCE_WINDOW, POLL_INTERVAL,
};

/// What one poll that settles a real change reports before the watcher parks again.
const SETTLED: [Milestone; 2] = [
    Milestone::DebounceArmed,
    Milestone::SettledHandled { emitted: true },
];

/// The same, for a settled change that needs no action.
const SETTLED_NOOP: [Milestone; 2] = [
    Milestone::DebounceArmed,
    Milestone::SettledHandled { emitted: false },
];

/// Real-time bound on every wait. Paused time is not used for it: whenever the
/// runtime is idle, paused time jumps straight to the next virtual deadline,
/// which is exactly what a walk running on its blocking thread causes.
const WAIT_LIMIT: Duration = Duration::from_secs(30);

/// Resolves after [`WAIT_LIMIT`] of real time. Dropping the returned guard ends
/// the timer thread at once, so a finished wait leaves nothing running.
fn real_time_limit() -> (std_mpsc::Sender<()>, oneshot::Receiver<()>) {
    let (guard, cancelled) = std_mpsc::channel::<()>();
    let (expired_tx, expired) = oneshot::channel();
    std::thread::spawn(move || {
        if let Err(std_mpsc::RecvTimeoutError::Timeout) = cancelled.recv_timeout(WAIT_LIMIT) {
            let _ = expired_tx.send(());
        }
    });
    (guard, expired)
}

/// Writes `body` to `rel` under `root` and pins its mtime to `secs`, so every
/// edit changes the mtime comparison regardless of the filesystem's tick size.
fn put(root: &Path, rel: &str, body: &str, secs: u64) {
    let path = root.join(rel);
    let parent = path.parent().expect("parent");
    fs::create_dir_all(parent).expect("mkdir");
    fs::write(&path, body).expect("write");
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .expect("set mtime");
}

fn remove(root: &Path, rel: &str) {
    fs::remove_file(root.join(rel)).expect("remove");
}

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).expect("symlink");
}

/// Counts walks handed to the scanner, and fails or panics one by its 1-based number.
#[derive(Default)]
struct Counting {
    /// Walks handed to the scanner so far.
    started: AtomicUsize,
    /// Walk number that returns `Incomplete` (0 = none).
    fail_at: AtomicUsize,
    /// Walk number that panics on the blocking pool (0 = none).
    panic_at: AtomicUsize,
}

impl Counting {
    /// Make the walk `n` walks after the ones started so far fail (1 = next).
    fn fail_nth_next(&self, n: usize) {
        let at = self.started.load(Ordering::SeqCst) + n;
        self.fail_at.store(at, Ordering::SeqCst);
    }

    fn panic_nth_next(&self, n: usize) {
        let at = self.started.load(Ordering::SeqCst) + n;
        self.panic_at.store(at, Ordering::SeqCst);
    }
}

fn counting(counts: &Arc<Counting>) -> Scanner {
    let counts = Arc::clone(counts);
    Arc::new(move |root: &Path, cancel: &AtomicBool| {
        let index = counts.started.fetch_add(1, Ordering::SeqCst) + 1;
        if index == counts.panic_at.load(Ordering::SeqCst) {
            panic!("injected walk failure");
        }
        if index == counts.fail_at.load(Ordering::SeqCst) {
            return Err(WalkError::Incomplete);
        }
        walk_tree(root, cancel)
    })
}

/// Holds each walk on its blocking thread until the test releases it, like a walk
/// stuck on a slow filesystem call. Each walk consumes one release token and
/// reports its entry once; the test consumes entries in the same order.
struct Held {
    scanner: Scanner,
    release: std_mpsc::Sender<()>,
    entered: mpsc::UnboundedReceiver<()>,
    started: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    /// Whether the most recent walk returned `Cancelled`, i.e. it saw its flag.
    cancelled: Arc<AtomicBool>,
}

fn held() -> Held {
    let (release, release_rx) = std_mpsc::channel::<()>();
    let (entered_tx, entered) = mpsc::unbounded_channel();
    let started = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let cancelled = Arc::new(AtomicBool::new(false));
    let release_rx = Mutex::new(release_rx);
    let (started_in, active_in) = (Arc::clone(&started), Arc::clone(&active));
    let (peak_in, cancelled_in) = (Arc::clone(&peak), Arc::clone(&cancelled));
    let scanner: Scanner = Arc::new(move |root: &Path, cancel: &AtomicBool| {
        started_in.fetch_add(1, Ordering::SeqCst);
        let now = active_in.fetch_add(1, Ordering::SeqCst) + 1;
        peak_in.fetch_max(now, Ordering::SeqCst);
        let _ = entered_tx.send(());
        // Bounded in real time, so a missed release cannot wedge runtime teardown.
        let _ = release_rx
            .lock()
            .expect("release lock")
            .recv_timeout(WAIT_LIMIT);
        let result = walk_tree(root, cancel);
        cancelled_in.store(result == Err(WalkError::Cancelled), Ordering::SeqCst);
        active_in.fetch_sub(1, Ordering::SeqCst);
        result
    });
    Held {
        scanner,
        release,
        entered,
        started,
        active,
        peak,
        cancelled,
    }
}

impl Held {
    /// Wait, in real time, for the next walk to enter its hold.
    async fn enter(&mut self) {
        let (_guard, expired) = real_time_limit();
        tokio::select! {
            biased;
            entered = self.entered.recv() => {
                assert!(entered.is_some(), "the walk channel closed");
            }
            _ = expired => panic!("no walk entered within {WAIT_LIMIT:?}"),
        }
    }
}

/// One watcher under test: its handle, its event queue and its milestones.
struct Harness {
    watch: Option<WatcherHandle>,
    events: Option<mpsc::Receiver<WatchEvent>>,
    milestones: mpsc::UnboundedReceiver<Milestone>,
    /// Every milestone received so far, for failure messages.
    history: Vec<Milestone>,
}

impl Harness {
    /// Spawn a watcher. It has not reported anything yet.
    fn spawn(root: &Path, framework: UiFramework, scanner: Scanner, gate: ScanGate) -> Self {
        let (tx, events) = mpsc::channel(16);
        let (watch, milestones) = spawn_observed(root.to_path_buf(), framework, gate, scanner, tx);
        Self {
            watch: Some(watch),
            events: Some(events),
            milestones,
            history: Vec::new(),
        }
    }

    /// The next milestone, waited for in real time. Walk requests are included.
    async fn recv(&mut self) -> Milestone {
        let (_guard, expired) = real_time_limit();
        let received = tokio::select! {
            biased;
            received = self.milestones.recv() => received,
            _ = expired => panic!(
                "no milestone within {WAIT_LIMIT:?}; history: {:?}",
                self.history
            ),
        };
        let milestone = received.expect("the watcher's probe closed");
        self.history.push(milestone);
        milestone
    }

    /// The next milestone other than a walk request.
    async fn next_milestone(&mut self) -> Milestone {
        loop {
            match self.recv().await {
                Milestone::WalkRequested => {}
                milestone => return milestone,
            }
        }
    }

    /// Wait for the next milestone and require it to be `want`.
    async fn expect(&mut self, want: Milestone) {
        let got = self.next_milestone().await;
        assert_eq!(got, want, "history: {:?}", self.history);
    }

    /// The next milestone, which must be a walk request.
    async fn walk_requested(&mut self) {
        let got = self.recv().await;
        assert_eq!(got, Milestone::WalkRequested, "history: {:?}", self.history);
    }

    /// The next queued milestone other than a walk request, without waiting.
    fn try_next(&mut self) -> Option<Milestone> {
        while let Ok(milestone) = self.milestones.try_recv() {
            self.history.push(milestone);
            if milestone != Milestone::WalkRequested {
                return Some(milestone);
            }
        }
        None
    }

    /// Advance paused time by one poll interval. Only called while the watcher is
    /// parked on its poll timer, which `until_armed` leaves it in.
    async fn fire_poll(&mut self) {
        tokio::time::advance(POLL_INTERVAL).await;
    }

    /// Fire each debounce the watcher arms, and return the milestones seen until
    /// it parks on its next poll. Each debounce is advanced only once it is armed.
    async fn until_armed(&mut self) -> Vec<Milestone> {
        let mut seen = Vec::new();
        loop {
            match self.next_milestone().await {
                Milestone::PollArmed => return seen,
                Milestone::DebounceArmed => {
                    seen.push(Milestone::DebounceArmed);
                    tokio::time::advance(DEBOUNCE_WINDOW).await;
                }
                Milestone::Exited => panic!("the watcher stopped; history: {:?}", self.history),
                milestone => seen.push(milestone),
            }
        }
    }

    /// One full poll cycle: the milestones it produced before parking again.
    async fn tick(&mut self) -> Vec<Milestone> {
        self.fire_poll().await;
        self.until_armed().await
    }

    /// One change, through one poll cycle: exactly one settled event, nothing else.
    async fn change(&mut self) -> WatchEvent {
        let seen = self.tick().await;
        assert_eq!(seen, SETTLED, "history: {:?}", self.history);
        self.take_event()
    }

    /// The one queued event. Panics when none is queued.
    fn take_event(&mut self) -> WatchEvent {
        let queued = self.events.as_mut().map(|rx| rx.try_recv());
        match queued {
            Some(Ok(event)) => event,
            other => panic!(
                "expected one queued event, found {other:?}; history: {:?}",
                self.history
            ),
        }
    }

    /// No event is queued.
    fn quiet(&mut self) {
        let queued = self.events.as_mut().map(|rx| rx.try_recv());
        assert!(
            matches!(queued, None | Some(Err(TryRecvError::Empty))),
            "unexpected watch event: {queued:?}"
        );
    }

    /// One more poll must report nothing and queue nothing.
    async fn extra_poll_is_silent(&mut self) {
        let seen = self.tick().await;
        assert!(
            seen.is_empty(),
            "a completed poll reported {seen:?}; history: {:?}",
            self.history
        );
        self.quiet();
    }

    /// Drop the event receiver and keep the handle.
    fn close_events(&mut self) {
        drop(self.events.take());
    }

    /// Drop the handle, which cancels the watcher.
    fn stop(&mut self) {
        drop(self.watch.take());
    }
}

/// Start a counting watcher over `root` and wait until it is parked on its first poll.
async fn counted(root: &Path, framework: UiFramework) -> (Arc<Counting>, Harness) {
    let counts = Arc::new(Counting::default());
    let mut harness = Harness::spawn(root, framework, counting(&counts), ScanGate::default());
    harness.expect(Milestone::BaselineAccepted).await;
    harness.expect(Milestone::PollArmed).await;
    (counts, harness)
}

#[test]
fn walk_skips_ignored_paths_symlinks_and_mesa_metadata() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "a", 100);
    put(root.path(), ".git/HEAD", "x", 100);
    put(root.path(), "target/out.kt", "x", 100);
    put(root.path(), ".mesa-revs/rev-1/src/App.kt", "x", 100);
    put(root.path(), ".mesa-harness.json", "{}", 100);
    put(root.path(), ".mesa-draft-status.json", "{}", 100);
    #[cfg(unix)]
    symlink_dir(&root.path().join("src"), &root.path().join("linked"));
    let never = AtomicBool::new(false);
    let snapshot = walk_tree(root.path(), &never).expect("complete walk");
    let mut keys: Vec<&str> = snapshot.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, vec!["src/App.kt"]);
}

#[test]
fn walk_reports_cancellation_and_unreadable_roots_as_such() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "a", 100);
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        walk_tree(root.path(), &cancelled),
        Err(WalkError::Cancelled)
    );
    let never = AtomicBool::new(false);
    assert_eq!(
        walk_tree(&root.path().join("missing"), &never),
        Err(WalkError::Incomplete)
    );
}

#[tokio::test(start_paused = true)]
async fn add_edit_and_delete_each_settle_into_one_event() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (_counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    put(root.path(), "src/App.kt", "v2", 200);
    let edit = h.change().await;
    assert_eq!(edit.action, DraftAction::TranslateAndBuild);
    assert_eq!(edit.changed_paths, vec!["src/App.kt"]);

    put(root.path(), "src/New.kt", "v1", 300);
    let add = h.change().await;
    assert_eq!(add.action, DraftAction::TranslateAndBuild);
    assert_eq!(add.changed_paths, vec!["src/New.kt"]);

    remove(root.path(), "src/App.kt");
    let delete = h.change().await;
    assert_eq!(delete.changed_paths, vec!["src/App.kt"]);

    h.extra_poll_is_silent().await;
}

#[tokio::test(start_paused = true)]
async fn repeated_edits_adds_and_deletes_each_emit_one_ordered_event() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (_counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    for round in 0..3u64 {
        // Every write pins a fresh mtime, so each round is a real change.
        let pinned = 200 + round * 100;
        let extra = format!("src/Extra{round}.kt");

        put(root.path(), "src/App.kt", &format!("edit {round}"), pinned);
        let edit = h.change().await;
        assert_eq!(edit.changed_paths, vec!["src/App.kt"]);

        put(root.path(), &extra, "new", pinned + 50);
        let add = h.change().await;
        assert_eq!(add.changed_paths, vec![extra.clone()]);

        remove(root.path(), &extra);
        let delete = h.change().await;
        assert_eq!(delete.changed_paths, vec![extra]);
    }
    h.extra_poll_is_silent().await;
}

#[tokio::test(start_paused = true)]
async fn a_delayed_worker_reports_nothing_until_it_is_released() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let mut held = held();
    // The baseline walk is released up front; every later walk is held until the test releases it.
    held.release.send(()).expect("release baseline");
    let mut h = Harness::spawn(
        root.path(),
        UiFramework::KotlinCompose,
        Arc::clone(&held.scanner),
        ScanGate::default(),
    );
    held.enter().await;
    h.expect(Milestone::BaselineAccepted).await;
    h.expect(Milestone::PollArmed).await;

    put(root.path(), "src/App.kt", "v2", 200);
    h.fire_poll().await;
    held.enter().await;
    assert!(
        h.try_next().is_none(),
        "a held walk reported: {:?}",
        h.history
    );

    // Release the poll walk, and the settle walk that follows the debounce.
    held.release.send(()).expect("release poll walk");
    held.release.send(()).expect("release settle walk");
    let seen = h.until_armed().await;
    assert_eq!(seen, SETTLED, "history: {:?}", h.history);
    held.enter().await;
    let event = h.take_event();
    assert_eq!(event.changed_paths, vec!["src/App.kt"]);

    // A completed extra poll is silent.
    held.release.send(()).expect("release quiet poll");
    h.extra_poll_is_silent().await;
    held.enter().await;
    assert_eq!(held.started.load(Ordering::SeqCst), 4);
    assert_eq!(held.peak.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_burst_of_edits_settles_into_one_sorted_event() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/a.kt", "v1", 100);
    put(root.path(), "src/b.kt", "v1", 100);
    put(root.path(), "src/c.kt", "v1", 100);
    let (_counts, mut h) = counted(root.path(), UiFramework::KotlinViews).await;

    for name in ["src/c.kt", "src/a.kt", "src/b.kt"] {
        put(root.path(), name, "v2", 500);
    }
    let burst = h.change().await;
    assert_eq!(
        burst.changed_paths,
        vec!["src/a.kt", "src/b.kt", "src/c.kt"]
    );
    h.extra_poll_is_silent().await;
}

#[tokio::test(start_paused = true)]
async fn ignored_paths_and_noop_changes_never_emit() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    put(root.path(), "notes.txt", "v1", 100);
    let (_counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    // Skipped and Mesa paths produce no change at all, so the poll reports nothing.
    put(root.path(), ".git/index", "x", 200);
    put(root.path(), "target/out.kt", "x", 200);
    put(root.path(), ".mesa-revs/rev-0/src/App.kt", "x", 200);
    put(root.path(), ".mesa-harness.json", "{}", 200);
    let seen = h.tick().await;
    assert!(seen.is_empty(), "skipped paths reported {seen:?}");

    // A `.txt` edit is a settled change that needs no action for Kotlin.
    put(root.path(), "notes.txt", "v2", 300);
    let seen = h.tick().await;
    assert_eq!(seen, SETTLED_NOOP, "history: {:?}", h.history);
    h.quiet();
    h.extra_poll_is_silent().await;
}

#[tokio::test(start_paused = true)]
async fn dioxus_manifest_restarts_and_source_edits_do_not() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "Cargo.toml", "v1", 100);
    put(root.path(), "src/main.rs", "v1", 100);
    let (_counts, mut h) = counted(root.path(), UiFramework::Dioxus).await;

    put(root.path(), "src/main.rs", "v2", 200);
    let seen = h.tick().await;
    assert_eq!(seen, SETTLED_NOOP, "history: {:?}", h.history);
    h.quiet();

    put(root.path(), "Cargo.toml", "v2", 300);
    let restart = h.change().await;
    assert_eq!(restart.action, DraftAction::RestartDioxus);
    assert_eq!(restart.changed_paths, vec!["Cargo.toml"]);
}

#[tokio::test(start_paused = true)]
async fn mixed_gradle_and_kotlin_changes_take_the_full_build() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "app/build.gradle.kts", "v1", 100);
    put(root.path(), "src/App.kt", "v1", 100);
    let (_counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    put(root.path(), "src/App.kt", "v2", 200);
    put(root.path(), "app/build.gradle.kts", "v2", 200);
    let mixed = h.change().await;
    assert_eq!(mixed.action, DraftAction::FullRealBuild);
    assert_eq!(
        mixed.changed_paths,
        vec!["app/build.gradle.kts", "src/App.kt"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_poll_and_a_failed_settle_never_look_like_deletions() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "a.kt", "v1", 100);
    put(root.path(), "b.kt", "v1", 100);
    put(root.path(), "c.kt", "v1", 100);
    let (counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    // The next walk (a poll) is incomplete. Nothing may be reported for the
    // partial listing; the next complete walk must report the real deletion only.
    remove(root.path(), "a.kt");
    counts.fail_nth_next(1);
    assert_eq!(h.tick().await, [Milestone::WalkIncomplete]);
    h.quiet();
    let deleted = h.change().await;
    assert_eq!(deleted.changed_paths, vec!["a.kt"]);

    // The settle walk after an edit is incomplete: the edit stays pending against
    // the old baseline and is reported by a later complete walk.
    put(root.path(), "b.kt", "v2", 500);
    counts.fail_nth_next(2);
    assert_eq!(
        h.tick().await,
        [Milestone::DebounceArmed, Milestone::WalkIncomplete]
    );
    h.quiet();
    let edited = h.change().await;
    assert_eq!(edited.changed_paths, vec!["b.kt"]);
}

#[tokio::test(start_paused = true)]
async fn a_panicking_walk_is_an_incomplete_walk_not_an_empty_tree() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "a.kt", "v1", 100);
    put(root.path(), "b.kt", "v1", 100);
    let (counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    remove(root.path(), "a.kt");
    counts.panic_nth_next(1);
    assert_eq!(h.tick().await, [Milestone::WalkIncomplete]);
    let deleted = h.change().await;
    assert_eq!(deleted.changed_paths, vec!["a.kt"]);
}

#[tokio::test(start_paused = true)]
async fn closing_the_event_receiver_stops_an_idle_watcher() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    // The handle stays alive: the closed receiver alone must stop the loop.
    h.close_events();
    h.expect(Milestone::Exited).await;
    assert_eq!(counts.started.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_handle_stops_an_idle_watcher_without_edits() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (counts, mut h) = counted(root.path(), UiFramework::KotlinCompose).await;

    h.stop();
    h.expect(Milestone::Exited).await;
    assert_eq!(counts.started.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_held_walk_never_blocks_the_single_thread_runtime() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let mut held = held();
    let mut h = Harness::spawn(
        root.path(),
        UiFramework::KotlinCompose,
        Arc::clone(&held.scanner),
        ScanGate::default(),
    );
    held.enter().await;

    // The walk is held on its thread, yet another task on this runtime still runs.
    tokio::spawn(async {})
        .await
        .expect("a task ran while the walk was held");
    assert_eq!(held.started.load(Ordering::SeqCst), 1);

    held.release.send(()).expect("release");
    h.expect(Milestone::BaselineAccepted).await;
    h.expect(Milestone::PollArmed).await;
    h.stop();
    h.expect(Milestone::Exited).await;
}

#[tokio::test(start_paused = true)]
async fn a_restart_waits_for_the_abandoned_walk_and_never_overlaps_it() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let mut held = held();
    // One gate shared by both watchers, as the session shares it across restarts.
    let gate = ScanGate::default();

    let mut first = Harness::spawn(
        root.path(),
        UiFramework::KotlinCompose,
        Arc::clone(&held.scanner),
        gate.clone(),
    );
    held.enter().await;

    // Stopping is prompt even though the walk is still held on its thread.
    first.stop();
    first.expect(Milestone::Exited).await;

    // The replacement must not start its own walk beside the abandoned one.
    let mut second = Harness::spawn(
        root.path(),
        UiFramework::KotlinCompose,
        Arc::clone(&held.scanner),
        gate.clone(),
    );
    second.walk_requested().await;
    assert_eq!(held.started.load(Ordering::SeqCst), 1);

    // Releasing the abandoned walk: it sees cancellation, returns, and frees the
    // permit for the replacement's first walk.
    held.release.send(()).expect("release abandoned walk");
    held.enter().await;
    assert!(held.cancelled.load(Ordering::SeqCst));
    held.release.send(()).expect("release replacement walk");
    second.expect(Milestone::BaselineAccepted).await;
    second.expect(Milestone::PollArmed).await;

    assert_eq!(held.peak.load(Ordering::SeqCst), 1);
    assert_eq!(held.active.load(Ordering::SeqCst), 0);
    second.stop();
    second.expect(Milestone::Exited).await;
}

#[tokio::test(start_paused = true)]
async fn closing_the_receiver_during_a_gated_scan_cancels_the_worker_and_keeps_its_permit() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let mut held = held();
    let gate = ScanGate::default();

    let mut first = Harness::spawn(
        root.path(),
        UiFramework::KotlinCompose,
        Arc::clone(&held.scanner),
        gate.clone(),
    );
    held.enter().await;

    // The receiver closes while the walk is held. The handle is kept.
    first.close_events();
    first.expect(Milestone::Exited).await;
    assert!(first.watch.is_some());

    // Termination cancelled the worker, and the worker still holds the shared
    // permit, so a replacement must wait for it.
    let mut second = Harness::spawn(
        root.path(),
        UiFramework::KotlinCompose,
        Arc::clone(&held.scanner),
        gate.clone(),
    );
    second.walk_requested().await;
    assert_eq!(held.started.load(Ordering::SeqCst), 1);

    held.release.send(()).expect("release the abandoned worker");
    held.enter().await;
    assert!(
        held.cancelled.load(Ordering::SeqCst),
        "the worker did not see its cancel flag"
    );
    assert_eq!(held.active.load(Ordering::SeqCst), 1);

    held.release.send(()).expect("release replacement walk");
    second.expect(Milestone::BaselineAccepted).await;
    second.expect(Milestone::PollArmed).await;
    assert_eq!(held.peak.load(Ordering::SeqCst), 1);
    second.stop();
    second.expect(Milestone::Exited).await;
}
