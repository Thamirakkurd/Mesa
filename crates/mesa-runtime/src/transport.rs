//! Transport abstraction used by the outbound pump.
//!
//! Spike 1 delivers binary frames over `WebMessagePort`; a future loopback
//! WebSocket fallback can implement this same trait without touching the
//! session actor or the daemon lifecycle.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use thiserror::Error;

/// Failures reported by a transport implementation.
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("transport is closed")]
    Closed,
    #[error("transport host failure: {0}")]
    Host(String),
}

/// Outbound channel contract. Calls happen on Tokio worker threads.
pub trait Transport: Send + Sync + 'static {
    /// Deliver one already-framed binary payload.
    fn send(&self, frame: &[u8]) -> Result<(), TransportError>;

    /// Ask the host to simulate a WebView renderer crash.
    fn request_renderer_crash(&self) -> Result<(), TransportError>;

    /// Report one Spike 2 host lifecycle event (`kind`, `value`) to Kotlin.
    fn host_event(&self, kind: u32, value: u32) -> Result<(), TransportError>;
}

/// In-process transport used by host-side integration tests.
#[derive(Debug, Default)]
pub struct RecordingTransport {
    frames: Mutex<Vec<Vec<u8>>>,
    host_events: Mutex<Vec<(u32, u32)>>,
    crashes: AtomicUsize,
}

impl RecordingTransport {
    pub fn new() -> Self {
        Self::default()
    }

    /// Copy of every frame accepted so far, in delivery order.
    pub fn frames(&self) -> Vec<Vec<u8>> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Number of synthetic crash requests observed.
    pub fn crash_requests(&self) -> usize {
        self.crashes.load(Ordering::SeqCst)
    }

    /// Copy of every `(kind, value)` host event observed so far.
    pub fn host_events(&self) -> Vec<(u32, u32)> {
        self.host_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Transport for RecordingTransport {
    fn send(&self, frame: &[u8]) -> Result<(), TransportError> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(frame.to_vec());
        Ok(())
    }

    fn request_renderer_crash(&self) -> Result<(), TransportError> {
        self.crashes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn host_event(&self, kind: u32, value: u32) -> Result<(), TransportError> {
        self.host_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((kind, value));
        Ok(())
    }
}
