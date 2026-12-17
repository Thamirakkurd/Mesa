//! Watcher tests: temporary files, paused time, gated and fault-injected walks,
//! and counters. No device, Gradle or network is involved.
//!
//! Two waits are used. `settle` yields without advancing paused time, so a walk
//! finishing on its blocking thread cannot race a poll that is not yet due.
//! `walks` advances paused time, so the poll cadence and debounce really elapse.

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

use super::{
    spawn_watcher_with, walk_tree, ScanGate, Scanner, WalkError, WatchEvent, WatcherHandle,
    POLL_INTERVAL,
};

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

/// Counts walks, and can fail or panic one walk by its 1-based number.
#[derive(Default)]
struct Counting {
    /// Walks handed to the scanner so far.
    started: AtomicUsize,
    /// Walks that have returned (or panicked).
    done: AtomicUsize,
    /// Walk number that returns `Incomplete` (0 = none).
    fail_at: AtomicUsize,
    /// Walk number that panics on the blocking pool (0 = none).
    panic_at: AtomicUsize,
    /// Walks that returned an error, injected or real.
    errors: AtomicUsize,
    /// Entries in the most recent successful walk.
    last_len: AtomicUsize,
}

impl Counting {
    /// Make the walk after the ones started so far fail, `n` walks ahead (1 = next).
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
        let result = if index == counts.panic_at.load(Ordering::SeqCst) {
            counts.done.fetch_add(1, Ordering::SeqCst);
            panic!("injected walk failure");
        } else if index == counts.fail_at.load(Ordering::SeqCst) {
            Err(WalkError::Incomplete)
        } else {
            walk_tree(root, cancel)
        };
        match &result {
            Ok(snapshot) => counts.last_len.store(snapshot.len(), Ordering::SeqCst),
            Err(_) => {
                counts.errors.fetch_add(1, Ordering::SeqCst);
            }
        }
        counts.done.fetch_add(1, Ordering::SeqCst);
        result
    })
}

/// Holds each walk until the test sends a release token. Cancellation is not
/// checked while a walk is held, like a walk stuck in a slow filesystem call.
struct Gated {
    release: Mutex<std_mpsc::Receiver<()>>,
    started: AtomicUsize,
    active: AtomicUsize,
    peak: AtomicUsize,
}

fn gated_with(release: std_mpsc::Receiver<()>) -> Arc<Gated> {
    Arc::new(Gated {
        release: Mutex::new(release),
        started: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    })
}

fn gated(gate: &Arc<Gated>) -> Scanner {
    let gate = Arc::clone(gate);
    Arc::new(move |root: &Path, cancel: &AtomicBool| {
        let now = gate.active.fetch_add(1, Ordering::SeqCst) + 1;
        gate.peak.fetch_max(now, Ordering::SeqCst);
        gate.started.fetch_add(1, Ordering::SeqCst);
        // Bounded in real time, so a failed assertion cannot wedge runtime teardown.
        let released = gate
            .release
            .lock()
            .expect("release lock")
            .recv_timeout(Duration::from_secs(30));
        let _ = released;
        let result = walk_tree(root, cancel);
        gate.active.fetch_sub(1, Ordering::SeqCst);
        result
    })
}

/// Yield until `cond` holds. Paused time stays frozen, so no poll fires while a
/// blocking walk finishes on its own thread.
async fn settle(cond: impl Fn() -> bool) {
    for _ in 0..10_000_000 {
        if cond() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("condition never held");
}

/// Wait until no walk is in flight.
async fn settle_walks(counts: &Counting) {
    settle(|| counts.started.load(Ordering::SeqCst) == counts.done.load(Ordering::SeqCst)).await;
}

/// Advance paused time one poll interval at a time until `n` more walks have
/// finished, then let the watcher run to its next await so any event it
/// produced from the last walk is already queued.
///
/// Time is moved explicitly with `advance`, never by waiting on a virtual
/// timeout: while a walk runs on its blocking thread the runtime is idle, and
/// an auto-advancing clock would jump straight past a long virtual deadline.
async fn walks(counts: &Counting, n: usize) {
    let target = counts.done.load(Ordering::SeqCst) + n;
    for _ in 0..10_000 {
        settle_walks(counts).await;
        if counts.done.load(Ordering::SeqCst) >= target {
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            return;
        }
        tokio::time::advance(POLL_INTERVAL).await;
    }
    panic!("walks never completed");
}

/// Advance paused time one poll interval at a time until the watcher delivers
/// an event. Each step first lets any walk in flight finish.
async fn next_event(counts: &Counting, rx: &mut mpsc::Receiver<WatchEvent>) -> WatchEvent {
    for _ in 0..1_000 {
        settle_walks(counts).await;
        match rx.try_recv() {
            Ok(event) => return event,
            Err(TryRecvError::Disconnected) => panic!("the watcher stopped"),
            Err(TryRecvError::Empty) => tokio::time::advance(POLL_INTERVAL).await,
        }
    }
    panic!(
        "no watch event within 1000 poll intervals: started={} done={} errors={} last_len={}",
        counts.started.load(Ordering::SeqCst),
        counts.done.load(Ordering::SeqCst),
        counts.errors.load(Ordering::SeqCst),
        counts.last_len.load(Ordering::SeqCst),
    );
}

fn quiet(rx: &mut mpsc::Receiver<WatchEvent>) {
    assert!(
        matches!(rx.try_recv(), Err(TryRecvError::Empty)),
        "unexpected watch event"
    );
}

/// Yield until the watcher has dropped its sender. No timer is involved, so a
/// walk still held on its blocking thread cannot stall paused time.
async fn assert_closed(rx: &mut mpsc::Receiver<WatchEvent>) {
    for _ in 0..10_000_000 {
        match rx.try_recv() {
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => tokio::task::yield_now().await,
            Ok(event) => panic!("unexpected watch event: {:?}", event.changed_paths),
        }
    }
    panic!("the watcher must close its channel");
}

fn start(
    root: &Path,
    framework: UiFramework,
    scanner: Scanner,
    gate: ScanGate,
) -> (WatcherHandle, mpsc::Receiver<WatchEvent>) {
    let (tx, rx) = mpsc::channel(16);
    let handle = spawn_watcher_with(root.to_path_buf(), framework, gate, scanner, tx);
    (handle, rx)
}

/// Start a watcher over `root` with a counting walk and wait for its baseline.
async fn started_with_baseline(
    root: &Path,
    framework: UiFramework,
) -> (Arc<Counting>, WatcherHandle, mpsc::Receiver<WatchEvent>) {
    let counts = Arc::new(Counting::default());
    let (handle, rx) = start(root, framework, counting(&counts), ScanGate::default());
    let baseline = Arc::clone(&counts);
    settle(move || baseline.done.load(Ordering::SeqCst) >= 1).await;
    (counts, handle, rx)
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
    let (counts, _watch, mut rx) =
        started_with_baseline(root.path(), UiFramework::KotlinCompose).await;

    put(root.path(), "src/App.kt", "v2", 200);
    let edit = next_event(&counts, &mut rx).await;
    assert_eq!(edit.action, DraftAction::TranslateAndBuild);
    assert_eq!(edit.changed_paths, vec!["src/App.kt"]);

    put(root.path(), "src/New.kt", "v1", 300);
    let add = next_event(&counts, &mut rx).await;
    assert_eq!(add.action, DraftAction::TranslateAndBuild);
    assert_eq!(add.changed_paths, vec!["src/New.kt"]);

    remove(root.path(), "src/App.kt");
    let delete = next_event(&counts, &mut rx).await;
    assert_eq!(delete.changed_paths, vec!["src/App.kt"]);

    walks(&counts, 3).await;
    quiet(&mut rx);
}

#[tokio::test(start_paused = true)]
async fn a_burst_of_edits_settles_into_one_sorted_event() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/a.kt", "v1", 100);
    put(root.path(), "src/b.kt", "v1", 100);
    put(root.path(), "src/c.kt", "v1", 100);
    let (counts, _watch, mut rx) =
        started_with_baseline(root.path(), UiFramework::KotlinViews).await;

    for name in ["src/c.kt", "src/a.kt", "src/b.kt"] {
        put(root.path(), name, "v2", 500);
    }
    let burst = next_event(&counts, &mut rx).await;
    assert_eq!(
        burst.changed_paths,
        vec!["src/a.kt", "src/b.kt", "src/c.kt"]
    );

    walks(&counts, 3).await;
    quiet(&mut rx);
}

#[tokio::test(start_paused = true)]
async fn ignored_paths_and_noop_changes_never_emit() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    put(root.path(), "notes.txt", "v1", 100);
    let (counts, _watch, mut rx) =
        started_with_baseline(root.path(), UiFramework::KotlinCompose).await;

    // A `.txt` edit is a no-op for Kotlin; the rest sit under skipped or Mesa paths.
    put(root.path(), "notes.txt", "v2", 200);
    put(root.path(), ".git/index", "x", 200);
    put(root.path(), "target/out.kt", "x", 200);
    put(root.path(), ".mesa-revs/rev-0/src/App.kt", "x", 200);
    put(root.path(), ".mesa-harness.json", "{}", 200);
    walks(&counts, 4).await;
    quiet(&mut rx);
}

#[tokio::test(start_paused = true)]
async fn dioxus_manifest_restarts_and_source_edits_do_not() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "Cargo.toml", "v1", 100);
    put(root.path(), "src/main.rs", "v1", 100);
    let (counts, _watch, mut rx) = started_with_baseline(root.path(), UiFramework::Dioxus).await;

    put(root.path(), "src/main.rs", "v2", 200);
    walks(&counts, 4).await;
    quiet(&mut rx);

    put(root.path(), "Cargo.toml", "v2", 300);
    let restart = next_event(&counts, &mut rx).await;
    assert_eq!(restart.action, DraftAction::RestartDioxus);
    assert_eq!(restart.changed_paths, vec!["Cargo.toml"]);
}

#[tokio::test(start_paused = true)]
async fn mixed_gradle_and_kotlin_changes_take_the_full_build() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "app/build.gradle.kts", "v1", 100);
    put(root.path(), "src/App.kt", "v1", 100);
    let (counts, _watch, mut rx) =
        started_with_baseline(root.path(), UiFramework::KotlinCompose).await;

    put(root.path(), "src/App.kt", "v2", 200);
    put(root.path(), "app/build.gradle.kts", "v2", 200);
    let mixed = next_event(&counts, &mut rx).await;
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
    let (counts, _watch, mut rx) =
        started_with_baseline(root.path(), UiFramework::KotlinCompose).await;

    // The next walk (a poll) is incomplete. Nothing may be reported for the
    // partial listing; the next complete walk must report the real deletion only.
    remove(root.path(), "a.kt");
    counts.fail_nth_next(1);
    let deleted = next_event(&counts, &mut rx).await;
    assert_eq!(deleted.changed_paths, vec!["a.kt"]);

    // Now the settle walk after an edit is incomplete: the edit stays pending
    // against the old baseline and is reported by a later complete walk.
    put(root.path(), "b.kt", "v2", 500);
    counts.fail_nth_next(2);
    let edited = next_event(&counts, &mut rx).await;
    assert_eq!(edited.changed_paths, vec!["b.kt"]);
}

#[tokio::test(start_paused = true)]
async fn a_panicking_walk_is_an_incomplete_walk_not_an_empty_tree() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "a.kt", "v1", 100);
    put(root.path(), "b.kt", "v1", 100);
    let (counts, _watch, mut rx) =
        started_with_baseline(root.path(), UiFramework::KotlinCompose).await;

    remove(root.path(), "a.kt");
    counts.panic_nth_next(1);
    let deleted = next_event(&counts, &mut rx).await;
    assert_eq!(deleted.changed_paths, vec!["a.kt"]);
}

#[tokio::test(start_paused = true)]
async fn closing_the_event_receiver_stops_an_idle_watcher() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (counts, _watch, rx) = started_with_baseline(root.path(), UiFramework::KotlinCompose).await;

    drop(rx);
    let before = counts.started.load(Ordering::SeqCst);
    tokio::time::sleep(POLL_INTERVAL * 10).await;
    assert_eq!(counts.started.load(Ordering::SeqCst), before);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_handle_stops_an_idle_watcher_without_edits() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (counts, watch, mut rx) =
        started_with_baseline(root.path(), UiFramework::KotlinCompose).await;

    drop(watch);
    assert_closed(&mut rx).await;
    let before = counts.started.load(Ordering::SeqCst);
    tokio::time::sleep(POLL_INTERVAL * 10).await;
    assert_eq!(counts.started.load(Ordering::SeqCst), before);
}

#[tokio::test(start_paused = true)]
async fn a_held_walk_never_blocks_the_single_thread_runtime() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (release_tx, release_rx) = std_mpsc::channel::<()>();
    let walks_gate = gated_with(release_rx);
    let (watch, mut rx) = start(
        root.path(),
        UiFramework::KotlinCompose,
        gated(&walks_gate),
        ScanGate::default(),
    );
    let probe = Arc::clone(&walks_gate);
    settle(move || probe.started.load(Ordering::SeqCst) == 1).await;

    // While the walk is held, another task on the same thread still runs.
    let pinged = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&pinged);
    tokio::spawn(async move {
        flag.store(true, Ordering::SeqCst);
    });
    settle(move || pinged.load(Ordering::SeqCst)).await;

    release_tx.send(()).expect("release");
    drop(watch);
    assert_closed(&mut rx).await;
}

#[tokio::test(start_paused = true)]
async fn a_restart_waits_for_the_abandoned_walk_and_never_overlaps_it() {
    let root = TempDir::new().expect("tempdir");
    put(root.path(), "src/App.kt", "v1", 100);
    let (release_tx, release_rx) = std_mpsc::channel::<()>();
    let walks_gate = gated_with(release_rx);
    // One gate shared by both watchers, as the session shares it across restarts.
    let gate = ScanGate::default();

    let (first, mut first_rx) = start(
        root.path(),
        UiFramework::KotlinCompose,
        gated(&walks_gate),
        gate.clone(),
    );
    let probe = Arc::clone(&walks_gate);
    settle(move || probe.started.load(Ordering::SeqCst) == 1).await;

    // Stopping is prompt even though the walk is still held on its thread.
    drop(first);
    assert_closed(&mut first_rx).await;

    // The replacement must not start its own walk beside the abandoned one.
    let (second, mut second_rx) = start(
        root.path(),
        UiFramework::KotlinCompose,
        gated(&walks_gate),
        gate.clone(),
    );
    tokio::time::advance(POLL_INTERVAL * 4).await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!(walks_gate.started.load(Ordering::SeqCst), 1);

    // Releasing the abandoned walk: it sees cancellation, returns, and frees the
    // permit for the replacement's first walk.
    release_tx.send(()).expect("release abandoned walk");
    let probe = Arc::clone(&walks_gate);
    settle(move || probe.started.load(Ordering::SeqCst) == 2).await;
    release_tx.send(()).expect("release replacement walk");
    let probe = Arc::clone(&walks_gate);
    settle(move || probe.active.load(Ordering::SeqCst) == 0).await;

    assert_eq!(walks_gate.peak.load(Ordering::SeqCst), 1);
    drop(second);
    assert_closed(&mut second_rx).await;
}
