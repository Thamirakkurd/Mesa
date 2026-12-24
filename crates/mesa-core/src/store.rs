//! What the daemon writer thread keeps about processes.

use crate::error::StoreError;
use crate::proc_event::{ProcEvent, ProcEventKind};

/// The log of process-lifecycle events.
pub trait Store {
    /// Persist one process-lifecycle event in its own immediate transaction.
    fn record_proc_event(&mut self, ev: &ProcEvent) -> Result<(), StoreError>;

    /// Most recent process events, newest first, at most `limit` of them.
    fn recent_proc_events(&self, limit: usize) -> Result<Vec<ProcEvent>, StoreError>;

    /// Most recent process event of one kind, if any exists.
    fn latest_proc_event(&self, kind: ProcEventKind) -> Result<Option<ProcEvent>, StoreError>;
}
