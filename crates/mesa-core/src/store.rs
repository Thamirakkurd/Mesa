//! The synchronous store contract used by the daemon writer thread.

use mesa_proto::StateSnapshot;

use crate::error::StoreError;
use crate::proc_event::{ProcEvent, ProcEventKind};
use crate::run::{RunId, Transition};

/// Maximum number of runs included in a recovery snapshot.
pub const SNAPSHOT_MAX_RUNS: usize = 16;
/// Maximum number of trailing bytes of text kept per snapshotted run.
pub const SNAPSHOT_TEXT_TAIL_BYTES: usize = 256 * 1024;

/// An append-only event log plus authoritative run state.
///
/// Deltas are buffered in memory until `flush_deltas` or `commit_transition`
/// persists them; a terminal transition flushes its deltas and its state
/// change in a single transaction so replay order is preserved exactly.
pub trait Store {
    /// Buffer one token delta without touching durable storage.
    fn push_delta(&mut self, run_id: RunId, text: &str);

    /// Number of deltas currently buffered.
    fn pending_len(&self) -> usize;

    /// Whether any delta is buffered and awaiting a flush.
    ///
    /// The writer thread branches on this so an idle daemon blocks on its
    /// channel with no timeout instead of waking every flush interval.
    fn has_pending_deltas(&self) -> bool {
        self.pending_len() > 0
    }

    /// Write every buffered delta in one transaction and clear the buffer.
    fn flush_deltas(&mut self) -> Result<usize, StoreError>;

    /// Atomically flush pending deltas and commit a lifecycle transition.
    fn commit_transition(&mut self, t: &Transition) -> Result<(), StoreError>;

    /// On boot, mark every still-`Running` run as `Interrupted`.
    fn mark_stale_running_interrupted(&mut self) -> Result<usize, StoreError>;

    /// Authoritative state for WebView attach and renderer-crash recovery.
    fn load_snapshot(&self) -> Result<StateSnapshot, StoreError>;

    /// Persist one process-lifecycle event in its own immediate transaction.
    ///
    /// Buffered run deltas are not touched by this write.
    fn record_proc_event(&mut self, ev: &ProcEvent) -> Result<(), StoreError>;

    /// Most recent process events, newest first, at most `limit` of them.
    fn recent_proc_events(&self, limit: usize) -> Result<Vec<ProcEvent>, StoreError>;

    /// Most recent process event of one kind, if any exists.
    fn latest_proc_event(&self, kind: ProcEventKind) -> Result<Option<ProcEvent>, StoreError>;
}
