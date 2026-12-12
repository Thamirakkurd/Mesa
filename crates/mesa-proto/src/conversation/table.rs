//! Table Mode runs, seats and synthesis.

use serde::{Deserialize, Serialize};

use super::is_chat_provider;

/// Fewest seats a Table Mode run may seat.
pub const TABLE_MIN_SEATS: usize = 2;

/// Most seats a Table Mode run may seat.
pub const TABLE_MAX_SEATS: usize = 5;

/// Display label for one seat index (`Seat A`, `Seat B`, …).
pub fn seat_label(seat_index: u32) -> String {
    let letter = u8::try_from(seat_index)
        .ok()
        .and_then(|value| value.checked_add(b'A'))
        .map(char::from)
        .unwrap_or('?');
    format!("Seat {letter}")
}

/// One model seated at the table (non-secret provider/model ids only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSeatRef {
    pub provider_id: String,
    pub model_id: String,
}

/// Lifecycle of one table run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableRunStatus {
    #[default]
    Running,
    /// Round 2 cross-critique is in flight.
    CrossCritique,
    /// The Chair is synthesizing the final answer.
    Synthesizing,
    Completed,
    Failed,
    Cancelled,
}

impl TableRunStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::CrossCritique => "cross_critique",
            Self::Synthesizing => "synthesizing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "cross_critique" => Self::CrossCritique,
            "synthesizing" => Self::Synthesizing,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Running,
        }
    }
}

/// Lifecycle of one seat inside a table run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableSeatStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TableSeatStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// One seat of a table run with its latest round answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSeatSummary {
    pub id: String,
    pub run_id: String,
    pub session_id: String,
    pub seat_index: u32,
    pub label: String,
    pub provider_id: String,
    pub model_id: String,
    /// Latest round that produced (or is producing) `content`: 1 or 2.
    pub round: u32,
    pub content: String,
    pub error: String,
    pub status: TableSeatStatus,
}

/// One Table Mode run with its seats and the Chair synthesis.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableRunSummary {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
    pub chair: TableSeatRef,
    /// Seats received the read-only workspace block and read-only tools.
    #[serde(default)]
    pub read_only_ctx: bool,
    /// Round 2 cross-critique ran after the blind Round 1 takes.
    #[serde(default)]
    pub cross_critique: bool,
    pub status: TableRunStatus,
    pub seats: Vec<TableSeatSummary>,
    /// Chair synthesis text; empty until the Chair finishes.
    #[serde(default)]
    pub synthesis: String,
    pub created_at_ms: u64,
}

/// Start payload for one Table Mode run (`2..=5` seats plus a Chair).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableStart {
    pub seats: Vec<TableSeatRef>,
    pub chair: TableSeatRef,
    pub prompt: String,
    /// Give every seat the read-only workspace block and read-only tools.
    pub read_only_ctx: bool,
    /// Run the anonymized Round 2 cross-critique before synthesis.
    pub cross_critique: bool,
}

impl TableStart {
    /// Validate seat count (`2..=5`) and references before any spawn.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(TABLE_MIN_SEATS..=TABLE_MAX_SEATS).contains(&self.seats.len()) {
            return Err("Table Mode needs 2 to 5 seats");
        }
        if self
            .seats
            .iter()
            .any(|seat| seat.provider_id.trim().is_empty() || !is_chat_provider(&seat.provider_id))
        {
            return Err("Every seat needs a ready model");
        }
        if self.chair.provider_id.trim().is_empty() || !is_chat_provider(&self.chair.provider_id) {
            return Err("Pick a Chair model");
        }
        if self.prompt.trim().is_empty() {
            return Err("Table prompt is empty");
        }
        Ok(())
    }
}

/// One live streaming chunk for a seat (or the Chair) of a table run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSeatDelta {
    pub run_id: String,
    pub seat_id: String,
    pub seat_index: u32,
    pub label: String,
    /// Round being streamed: 1 or 2 for seats, 3 for the Chair synthesis.
    pub round: u32,
    #[serde(default)]
    pub text_delta: String,
    #[serde(default)]
    pub thinking_delta: String,
}

/// Terminal Chair synthesis for a table run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSynthesis {
    pub run_id: String,
    pub session_id: String,
    pub content: String,
    pub chair_provider_id: String,
    pub chair_model_id: String,
}

/// Where a finished table synthesis is handed off to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableHandoffTarget {
    /// Continue the synthesis in the active chat session.
    #[default]
    Chat,
    /// Implement the recommendation as an Orchestrator Mode run.
    Orchestrator,
}

impl TableHandoffTarget {
    /// Stable lowercase wire label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Orchestrator => "orchestrator",
        }
    }

    /// Parse the lowercase label, defaulting to `Chat`.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "orchestrator" => Self::Orchestrator,
            _ => Self::Chat,
        }
    }
}

/// One-tap handoff of a finished synthesis to Chat or Orchestrator Mode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableHandoff {
    pub run_id: String,
    pub target: TableHandoffTarget,
}
