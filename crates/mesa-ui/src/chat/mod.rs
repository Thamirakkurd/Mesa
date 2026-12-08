//! View model for streamed chat runs, rebuilt from snapshots on reattach.

mod blocks;

use js_sys::Date;
use mesa_proto::{ChatDeltaBatch, RunSnapshot, RunStatus, StateSnapshot};

pub use self::blocks::{StreamingDoc, TailView};

const LATENCY_WINDOW: u64 = 60;
const STRESS_BLOCK_CAP: usize = 300;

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
    }

    /// Append one coalesced token batch, creating a `Running` run on demand.
    pub fn apply_batch(&mut self, batch: ChatDeltaBatch) {
        self.note_latency(Date::now() - batch.sent_at_ms as f64);
        let run = match self.runs.iter_mut().find(|run| run.run_id == batch.run_id) {
            Some(run) => run,
            None => {
                self.runs.push(new_run(batch.run_id));
                self.runs.last_mut().expect("a run was just pushed")
            }
        };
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
