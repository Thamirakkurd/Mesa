//! Process-wide state shared by the session actor and the outbound pump.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use mesa_proto::{encode_daemon_frame, DaemonBody, ProtoError};

use crate::stats::Stats;
use crate::transport::Transport;

/// Epoch fencing, monotonic sequencing and lock-free telemetry.
pub struct Shared {
    epoch: AtomicU64,
    seq: AtomicU64,
    pub stats: Stats,
    pub transport: Arc<dyn Transport>,
}

impl Shared {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            epoch: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            stats: Stats::default(),
            transport,
        }
    }

    /// Epoch stamped onto frames produced right now.
    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Start a new client generation; returns the freshly minted epoch.
    pub fn bump_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Monotonic daemon sequence number, starting at 1.
    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Frame a body with the current epoch and encode it for the transport.
    pub fn stamp(&self, body: DaemonBody) -> Result<Vec<u8>, ProtoError> {
        let frame = mesa_proto::DaemonFrame {
            client_epoch: self.current_epoch(),
            seq: self.next_seq(),
            body,
        };
        encode_daemon_frame(&frame)
    }
}
