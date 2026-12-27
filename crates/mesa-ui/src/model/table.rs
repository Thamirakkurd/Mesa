//! Table Mode runs, seats and synthesis.

use super::*;

/// Composite key of one seat's live stream (unit separator cannot appear in
/// the generated ids, so prefix scans stay unambiguous).
fn table_live_key(run_id: &str, seat_id: &str, round: u32) -> String {
    format!("{run_id}\u{1f}{seat_id}\u{1f}{round}")
}

pub fn seat_value(seat: &TableSeatRef) -> String {
    format!("{}::{}", seat.provider_id, seat.model_id)
}

/// Whether a table run has settled (its streamed copies can be dropped).
pub fn table_status_settled(status: TableRunStatus) -> bool {
    matches!(
        status,
        TableRunStatus::Completed | TableRunStatus::Failed | TableRunStatus::Cancelled
    )
}

impl ActiveStreamState {
    /// Append one streamed chunk to its seat (or Chair) live card.
    pub fn apply_table_delta(&mut self, delta: &TableSeatDelta) {
        if delta.text_delta.is_empty() {
            return;
        }
        let key = table_live_key(&delta.run_id, &delta.seat_id, delta.round);
        self.table_live
            .entry(key)
            .or_default()
            .push_str(&delta.text_delta);
    }

    /// Drop every streamed copy of a settled run: its rows carry the final
    /// seat/synthesis text, so the map stays bounded to live runs.
    pub fn drop_table_run(&mut self, run_id: &str) {
        let prefix = format!("{run_id}\u{1f}");
        self.table_live.retain(|key, _| !key.starts_with(&prefix));
    }

    /// Live streamed text of one seat in one round, empty when not streaming.
    pub fn table_live_text(&self, run_id: &str, seat_id: &str, round: u32) -> String {
        self.table_live
            .get(&table_live_key(run_id, seat_id, round))
            .cloned()
            .unwrap_or_default()
    }

    /// Live streamed Chair text (round 3) of one run, if any.
    pub fn table_chair_live(&self, run_id: &str) -> String {
        let prefix = format!("{run_id}\u{1f}");
        for (key, text) in &self.table_live {
            if key.starts_with(&prefix) && key.ends_with("\u{1f}3") {
                return text.clone();
            }
        }
        String::new()
    }
}

impl AppModel {
    /// Apply one changed table run without a full snapshot.
    pub fn apply_table_run(&mut self, run: TableRunSummary) {
        self.table_runs.retain(|row| row.id != run.id);
        self.table_runs.insert(0, run);
    }

    /// Apply the terminal Chair synthesis onto its run card.
    pub fn apply_table_synthesis(&mut self, synthesis: TableSynthesis) {
        if let Some(run) = self
            .table_runs
            .iter_mut()
            .find(|row| row.id == synthesis.run_id)
        {
            run.synthesis = synthesis.content;
        }
    }

    /// Whether a table run is live in the current session.
    pub fn table_running(&self) -> bool {
        self.table_runs.iter().any(|run| {
            matches!(
                run.status,
                TableRunStatus::Running
                    | TableRunStatus::CrossCritique
                    | TableRunStatus::Synthesizing
            )
        })
    }

    /// Toggle one seat in the picker, enforcing the 2..=5 seat bounds.
    pub fn toggle_table_seat(&mut self, seat: TableSeatRef) {
        if let Some(index) = self.table_seats.iter().position(|row| row == &seat) {
            self.table_seats.remove(index);
        } else if self.table_seats.len() < mesa_proto::TABLE_MAX_SEATS {
            self.table_seats.push(seat);
        }
    }

    /// Designated Chair model, falling back to the first seat, then to the
    /// active chat selection, so a start payload is always complete.
    pub fn table_chair_ref(&self) -> TableSeatRef {
        if let Some(chair) = self
            .table_chair
            .iter()
            .find(|chair| !chair.provider_id.trim().is_empty())
        {
            return chair.clone();
        }
        if let Some(seat) = self.table_seats.first() {
            return seat.clone();
        }
        TableSeatRef {
            provider_id: self.selection.provider_id.clone(),
            model_id: self.selection.model_id.clone(),
        }
    }

    /// Build the start payload for the configured seats/Chair/toggles.
    #[allow(dead_code)]
    pub fn table_start(&self, prompt: String) -> TableStart {
        TableStart {
            seats: self.table_seats.clone(),
            chair: self.table_chair_ref(),
            prompt,
            read_only_ctx: self.table_read_only_ctx,
            cross_critique: self.table_cross_critique,
        }
    }
}
