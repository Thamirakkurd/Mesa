//! View model for streamed chat runs, rebuilt from snapshots on reattach.

mod blocks;
pub mod timeline;

use js_sys::Date;
use mesa_proto::{ChatDeltaBatch, RunSnapshot, RunStatus, StateSnapshot};

pub use self::blocks::{Block, StreamingDoc, TailView};

const LATENCY_WINDOW: u64 = 60;
const STRESS_BLOCK_CAP: usize = 300;
/// Stress runs retained in the model (oldest pruned first): repeated
/// self-test / Spike 1 floods must not grow the DOM without bound.
const MAX_STRESS_RUNS: usize = 3;

#[derive(Debug, Clone)]
pub struct RunView {
    pub run_id: u64,
    pub status: RunStatus,
    pub doc: StreamingDoc,
}

#[derive(Debug, Clone, Default)]
pub struct ChatModel {
    pub runs: Vec<RunView>,
    latency_avg_ms: f64,
    latency_samples: u64,
}

impl ChatModel {
    /// Replace the whole model with the daemon's authoritative state.
    pub fn apply_snapshot(&mut self, snapshot: StateSnapshot) {
        self.runs = snapshot.runs.into_iter().map(snapshot_run).collect();
        prune_runs(&mut self.runs);
    }

    /// Append one coalesced token batch, creating a `Running` run on demand.
    pub fn apply_batch(&mut self, batch: ChatDeltaBatch) {
        self.note_latency(Date::now() - batch.sent_at_ms as f64);
        if !self.runs.iter().any(|run| run.run_id == batch.run_id) {
            self.runs.push(new_run(batch.run_id));
            // Prune before borrowing the new run mutably.
            prune_runs(&mut self.runs);
        }
        let run = self
            .runs
            .iter_mut()
            .find(|run| run.run_id == batch.run_id)
            .expect("run exists after creation");
        run.doc.push(&batch.text);
    }

    /// Moving average of `now - sent_at_ms` over recent batches.
    pub fn latency_ms(&self) -> f64 {
        self.latency_avg_ms
    }

    fn note_latency(&mut self, sample: f64) {
        if !sample.is_finite() || !(0.0..=60_000.0).contains(&sample) {
            return;
        }
        self.latency_samples += 1;
        let alpha = 1.0 / self.latency_samples.min(LATENCY_WINDOW) as f64;
        self.latency_avg_ms += (sample - self.latency_avg_ms) * alpha;
    }
}

/// Drop the oldest runs beyond [`MAX_STRESS_RUNS`] (front of the vec).
fn prune_runs(runs: &mut Vec<RunView>) {
    if runs.len() > MAX_STRESS_RUNS {
        let excess = runs.len() - MAX_STRESS_RUNS;
        runs.drain(..excess);
    }
}

fn snapshot_run(snapshot: RunSnapshot) -> RunView {
    let mut doc = StreamingDoc::capped(STRESS_BLOCK_CAP);
    doc.push(&snapshot.text);
    RunView {
        run_id: snapshot.run_id,
        status: snapshot.status,
        doc,
    }
}

fn new_run(run_id: u64) -> RunView {
    RunView {
        run_id,
        status: RunStatus::Running,
        doc: StreamingDoc::capped(STRESS_BLOCK_CAP),
    }
}

#[cfg(test)]
mod tests {
    use super::{new_run, prune_runs, ChatModel, MAX_STRESS_RUNS};
    use mesa_proto::{RunSnapshot, RunStatus, StateSnapshot};

    #[test]
    fn prune_keeps_only_the_newest_runs() {
        let mut runs: Vec<_> = (1..=5).map(new_run).collect();
        prune_runs(&mut runs);
        let ids: Vec<u64> = runs.iter().map(|run| run.run_id).collect();
        assert_eq!(ids, vec![3, 4, 5]);
        assert_eq!(runs.len(), MAX_STRESS_RUNS);
    }

    #[test]
    fn snapshot_keeps_only_the_newest_runs() {
        let snapshot = StateSnapshot {
            runs: (1..=5)
                .map(|run_id| RunSnapshot {
                    run_id,
                    status: RunStatus::Completed,
                    text: format!("run {run_id}\n\n"),
                })
                .collect(),
        };
        let mut model = ChatModel::default();
        model.apply_snapshot(snapshot);
        let ids: Vec<u64> = model.runs.iter().map(|run| run.run_id).collect();
        assert_eq!(ids, vec![3, 4, 5]);
    }
}
