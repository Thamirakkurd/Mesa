//! Deterministic 750 ms mtime watcher with 300 ms debounce for Draft UI.
//!
//! Catches edits from both direct-API tools and CLI harnesses, then classifies
//! changed paths via `mesa_core::ui_draft::classify_changes`.
//!
//! Directory walks run on the blocking pool, never on the task that paces the
//! poll loop and never on the session actor. Walks are strictly sequential: each
//! one holds a [`ScanGate`] permit that moves into the blocking closure, so the
//! permit is released only when that walk returns. A stopped watcher can leave a
//! walk running, but a replacement that shares the gate waits for it.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mesa_core::ui_draft::{classify_changes, DraftAction};
use mesa_proto::UiFramework;
use tokio::sync::{mpsc, oneshot, Semaphore};

use super::{is_skipped_dir, DRAFT_META_FILES};

/// Polling cadence (750 ms) and debounce window (300 ms) from the Phase 5 plan.
pub const POLL_INTERVAL: Duration = Duration::from_millis(750);
pub const DEBOUNCE_WINDOW: Duration = Duration::from_millis(300);

/// Event emitted when settled file edits require a Draft UI action.
#[derive(Debug, Clone)]
pub struct WatchEvent {
    pub action: DraftAction,
    pub changed_paths: Vec<String>,
}

/// Steps of the poll loop, reported in order to a test probe. Production spawns
/// the watcher without a probe, so `report` does nothing there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Milestone {
    /// A walk is about to wait for the scan gate.
    WalkRequested,
    /// A complete walk became the baseline.
    BaselineAccepted,
    /// The poll loop is about to sleep for one poll interval.
    PollArmed,
    /// A poll saw changes; the debounce sleep is about to start.
    DebounceArmed,
    /// A walk came back incomplete; the baseline was kept.
    WalkIncomplete,
    /// A settled change set was handled: an event was queued, or it needed no action.
    SettledHandled { emitted: bool },
    /// The loop has ended. Its worker has been signalled to cancel.
    Exited,
}

/// Slash-separated relative path → mtime for every watched file in one complete walk.
pub type Snapshot = HashMap<String, SystemTime>;

/// Why a walk produced no snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkError {
    /// Cancellation was requested during the walk; its partial result is discarded.
    Cancelled,
    /// A directory, entry, metadata or timestamp read failed. The partial listing
    /// must never be compared, or it would look like mass deletions.
    Incomplete,
}

/// Walk function. Production uses [`walk_tree`]; tests substitute a gated one.
pub type Scanner = Arc<dyn Fn(&Path, &AtomicBool) -> Result<Snapshot, WalkError> + Send + Sync>;

/// Allows one filesystem walk at a time. Clones share the permit, so a watcher
/// restarted for the same draft waits for an abandoned walk to finish.
#[derive(Clone)]
pub struct ScanGate(Arc<Semaphore>);

impl Default for ScanGate {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(1)))
    }
}

/// Owns a running watcher. Dropping it cancels the watcher: the poll loop stops at
/// its next await, and a walk in progress stops at its next cancellation check.
pub struct WatcherHandle {
    cancel: Arc<AtomicBool>,
    /// Dropping this closes the stop channel the poll loop selects on.
    _stop: oneshot::Sender<()>,
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// Spawn the production watcher for `draft_dir`.
pub fn spawn_watcher(
    draft_dir: PathBuf,
    framework: UiFramework,
    gate: ScanGate,
    tx: mpsc::Sender<WatchEvent>,
) -> WatcherHandle {
    spawn_watcher_with(draft_dir, framework, gate, Arc::new(walk_tree), tx)
}

/// [`spawn_watcher`] with an injectable walk, so tests can gate and fault it.
pub fn spawn_watcher_with(
    draft_dir: PathBuf,
    framework: UiFramework,
    gate: ScanGate,
    scanner: Scanner,
    tx: mpsc::Sender<WatchEvent>,
) -> WatcherHandle {
    spawn_inner(draft_dir, framework, gate, scanner, tx, None)
}

/// [`spawn_watcher_with`] that also returns the loop's milestones, in order.
#[cfg(test)]
fn spawn_observed(
    draft_dir: PathBuf,
    framework: UiFramework,
    gate: ScanGate,
    scanner: Scanner,
    tx: mpsc::Sender<WatchEvent>,
) -> (WatcherHandle, mpsc::UnboundedReceiver<Milestone>) {
    let (probe_tx, probe_rx) = mpsc::unbounded_channel();
    let handle = spawn_inner(draft_dir, framework, gate, scanner, tx, Some(probe_tx));
    (handle, probe_rx)
}

fn spawn_inner(
    draft_dir: PathBuf,
    framework: UiFramework,
    gate: ScanGate,
    scanner: Scanner,
    tx: mpsc::Sender<WatchEvent>,
    probe: Option<mpsc::UnboundedSender<Milestone>>,
) -> WatcherHandle {
    let cancel = Arc::new(AtomicBool::new(false));
    let (stop_tx, stop_rx) = oneshot::channel();
    let watch = Watch {
        root: draft_dir,
        framework,
        gate,
        scanner,
        cancel: Arc::clone(&cancel),
        tx,
        probe,
    };
    tokio::spawn(watch.run(stop_rx));
    WatcherHandle {
        cancel,
        _stop: stop_tx,
    }
}

/// Snapshot every watched file under `root`.
///
/// `cancel` is checked before each directory and each entry. Symlinks, directories
/// named in [`is_skipped_dir`] and [`DRAFT_META_FILES`] are skipped. Any read
/// error makes the whole walk [`WalkError::Incomplete`].
pub fn walk_tree(root: &Path, cancel: &AtomicBool) -> Result<Snapshot, WalkError> {
    let mut out = Snapshot::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if cancel.load(Ordering::Acquire) {
            return Err(WalkError::Cancelled);
        }
        let entries = fs::read_dir(dir).map_err(|_| WalkError::Incomplete)?;
        for entry in entries {
            if cancel.load(Ordering::Acquire) {
                return Err(WalkError::Cancelled);
            }
            let entry = entry.map_err(|_| WalkError::Incomplete)?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            // `DirEntry::metadata` does not follow symlinks, so links are never walked.
            let meta = entry.metadata().map_err(|_| WalkError::Incomplete)?;
            let path = entry.path();
            if meta.is_dir() {
                if !is_skipped_dir(&name_str) {
                    pending.push(path);
                }
            } else if meta.is_file() && !DRAFT_META_FILES.contains(&name_str.as_ref()) {
                let mtime = meta.modified().map_err(|_| WalkError::Incomplete)?;
                if let Ok(rel) = path.strip_prefix(root) {
                    out.insert(rel.to_string_lossy().replace('\\', "/"), mtime);
                }
            }
        }
    }
    Ok(out)
}

/// Keys whose mtime differs between the two snapshots, plus keys present on only
/// one side. Sorted, so events are deterministic.
fn diff_snapshots(prev: &Snapshot, next: &Snapshot) -> Vec<String> {
    let mut changed = Vec::new();
    for (path, mtime) in next {
        if prev.get(path) != Some(mtime) {
            changed.push(path.clone());
        }
    }
    for path in prev.keys() {
        if !next.contains_key(path) {
            changed.push(path.clone());
        }
    }
    changed.sort();
    changed
}

/// The poll loop for one watcher. Only this task reads or replaces its baseline.
struct Watch {
    root: PathBuf,
    framework: UiFramework,
    gate: ScanGate,
    scanner: Scanner,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<WatchEvent>,
    probe: Option<mpsc::UnboundedSender<Milestone>>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // However the loop ends (stop, closed receiver, dropped gate), a worker
        // still walking must see cancellation at its next check.
        self.cancel.store(true, Ordering::Release);
        self.report(Milestone::Exited);
    }
}

/// The event for one settled change set, or `None` when it needs no action.
fn settled_event(framework: UiFramework, changed: Vec<String>) -> Option<WatchEvent> {
    if changed.is_empty() {
        return None;
    }
    let action = {
        let refs: Vec<&str> = changed.iter().map(String::as_str).collect();
        classify_changes(framework, &refs)
    };
    (action != DraftAction::Noop).then_some(WatchEvent {
        action,
        changed_paths: changed,
    })
}

/// One complete walk plus its diff against the baseline it was compared with.
struct Walked {
    snapshot: Snapshot,
    changed: Vec<String>,
}

/// Outcome of one scheduled walk.
enum Scan {
    Walked(Walked),
    /// Unusable walk: the baseline is kept and a later poll retries.
    Incomplete,
    /// The watcher is stopping; nothing else may run.
    Stopped,
}

/// Logs a streak of unusable walks once, never once per poll.
#[derive(Default)]
struct Health {
    degraded: bool,
}

impl Health {
    fn observe(&mut self, root: &Path, complete: bool) {
        if complete && self.degraded {
            log::info!("draft watcher recovered for {}", root.display());
            self.degraded = false;
        } else if !complete && !self.degraded {
            log::warn!(
                "draft watcher kept its last snapshot after an incomplete walk of {}",
                root.display()
            );
            self.degraded = true;
        }
    }
}

impl Watch {
    async fn run(self, mut stop: oneshot::Receiver<()>) {
        let mut health = Health::default();
        // The first walk sets the baseline right away, so an edit made during the
        // first poll window is still compared against the original state.
        let mut baseline = match self.scan(None, &mut stop, &mut health).await {
            Scan::Walked(walked) => {
                self.report(Milestone::BaselineAccepted);
                Some(Arc::new(walked.snapshot))
            }
            Scan::Incomplete => None,
            Scan::Stopped => return,
        };
        loop {
            self.report(Milestone::PollArmed);
            if !self.pause(POLL_INTERVAL, &mut stop).await {
                return;
            }
            let polled = match self.scan(baseline.clone(), &mut stop, &mut health).await {
                Scan::Walked(walked) => walked,
                Scan::Incomplete => continue,
                Scan::Stopped => return,
            };
            if baseline.is_none() {
                self.report(Milestone::BaselineAccepted);
                baseline = Some(Arc::new(polled.snapshot));
                continue;
            }
            if polled.changed.is_empty() {
                continue;
            }
            self.report(Milestone::DebounceArmed);
            if !self.pause(DEBOUNCE_WINDOW, &mut stop).await {
                return;
            }
            let settled = match self.scan(baseline.clone(), &mut stop, &mut health).await {
                Scan::Walked(walked) => walked,
                Scan::Incomplete => continue,
                Scan::Stopped => return,
            };
            // The settled state is the next baseline, even when its action is a no-op.
            baseline = Some(Arc::new(settled.snapshot));
            let Some(event) = settled_event(self.framework, settled.changed) else {
                self.report(Milestone::SettledHandled { emitted: false });
                continue;
            };
            tokio::select! {
                biased;
                _ = &mut stop => return,
                sent = self.tx.send(event) => {
                    if sent.is_err() {
                        return;
                    }
                }
            }
            self.report(Milestone::SettledHandled { emitted: true });
        }
    }

    /// Sleep for `wait`. Returns false when the watcher must stop instead: its
    /// handle was dropped or its event receiver closed.
    async fn pause(&self, wait: Duration, stop: &mut oneshot::Receiver<()>) -> bool {
        tokio::select! {
            biased;
            _ = &mut *stop => false,
            _ = self.tx.closed() => false,
            _ = tokio::time::sleep(wait) => true,
        }
    }

    /// Tell the probe, if any, which step the loop has reached.
    fn report(&self, milestone: Milestone) {
        if let Some(probe) = &self.probe {
            let _ = probe.send(milestone);
        }
    }

    /// Run one walk on the blocking pool. The gate permit travels with the walk
    /// and is released only when the walk returns. Stopping does not wait for the
    /// walk: the caller returns at once, and the worker exits at its next
    /// cancellation check.
    async fn scan(
        &self,
        prev: Option<Arc<Snapshot>>,
        stop: &mut oneshot::Receiver<()>,
        health: &mut Health,
    ) -> Scan {
        self.report(Milestone::WalkRequested);
        let permit = tokio::select! {
            biased;
            _ = &mut *stop => return Scan::Stopped,
            _ = self.tx.closed() => return Scan::Stopped,
            permit = Arc::clone(&self.gate.0).acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => return Scan::Stopped,
            },
        };
        let root = self.root.clone();
        let scanner = Arc::clone(&self.scanner);
        let cancel = Arc::clone(&self.cancel);
        let job = tokio::task::spawn_blocking(move || -> Result<Walked, WalkError> {
            // Released only when this closure returns, even if the poll loop has
            // already stopped and dropped the join handle.
            let _permit = permit;
            let snapshot = scanner(root.as_path(), &cancel)?;
            let changed = prev
                .as_deref()
                .map(|before| diff_snapshots(before, &snapshot))
                .unwrap_or_default();
            Ok(Walked { snapshot, changed })
        });
        let joined = tokio::select! {
            biased;
            _ = &mut *stop => return Scan::Stopped,
            _ = self.tx.closed() => return Scan::Stopped,
            joined = job => joined,
        };
        let scan = match joined {
            Ok(Ok(walked)) => Scan::Walked(walked),
            Ok(Err(WalkError::Cancelled)) => Scan::Stopped,
            // A walk that failed or panicked is incomplete, never an empty tree.
            Ok(Err(WalkError::Incomplete)) | Err(_) => Scan::Incomplete,
        };
        match scan {
            Scan::Walked(_) => health.observe(&self.root, true),
            Scan::Incomplete => {
                health.observe(&self.root, false);
                self.report(Milestone::WalkIncomplete);
            }
            Scan::Stopped => {}
        }
        scan
    }
}

#[cfg(test)]
#[path = "watcher_tests.rs"]
mod tests;
