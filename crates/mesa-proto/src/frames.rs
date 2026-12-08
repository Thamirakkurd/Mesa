//! Wire-protocol message bodies shared by the WebView client and the daemon.
//!
//! These types are deliberately plain data: encoding and lane assignment live
//! in [`crate::codec`]. Every body is serde-serialisable so lane 0 can use
//! postcard without any per-type custom codec.

use serde::{Deserialize, Serialize};

/// A frame sent from the WASM/WebView client to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientFrame {
    pub client_epoch: u64,
    pub seq: u64,
    pub body: ClientBody,
}

/// Commands and credit ACKs accepted by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientBody {
    AckCredits(AckCredits),
    StartChatFlood {
        tokens_per_sec: u32,
        max_tokens: u32,
    },
    StartPtyFlood {
        stream_id: u32,
    },
    StopFlood,
    TriggerSyntheticCrash,
    RequestSnapshot,
}

/// Credit returned for a PTY stream after the client consumed `bytes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckCredits {
    pub stream_id: u32,
    pub bytes: u32,
}

/// A frame sent from the daemon to the WASM/WebView client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonFrame {
    pub client_epoch: u64,
    pub seq: u64,
    pub body: DaemonBody,
}

/// Snapshot, streaming and telemetry payloads emitted by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DaemonBody {
    StateSnapshot(StateSnapshot),
    ChatDeltaBatch(ChatDeltaBatch),
    PtyChunk(PtyChunk),
    StatsTick(StatsTick),
}

/// Authoritative state used on attach and after a renderer crash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub runs: Vec<RunSnapshot>,
}

/// One run's persisted text and lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSnapshot {
    pub run_id: u64,
    pub status: RunStatus,
    pub text: String,
}

/// Lifecycle state of a run; `Running` is converted to `Interrupted` on boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RunStatus {
    Running,
    Completed,
    Interrupted,
    Failed,
}

/// A coalesced batch of chat tokens, keyed by `first_token` for gap detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatDeltaBatch {
    pub run_id: u64,
    pub first_token: u64,
    pub token_count: u32,
    pub text: String,
    pub sent_at_ms: u64,
}

/// Raw terminal bytes for a bounded PTY stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyChunk {
    pub stream_id: u32,
    pub data: Vec<u8>,
}

/// Live Spike 1 telemetry counters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsTick {
    pub chat_tokens_per_sec: u32,
    pub pty_bytes_per_sec: u64,
    pub pty_queue_depth: u32,
    pub pty_in_flight: u32,
    pub pty_window: u32,
    pub pty_pause_count: u64,
    pub outbound_queue_depth: u32,
    pub dropped_stale: u64,
    pub dropped_inbound: u64,
    pub crash_requests: u32,
}
