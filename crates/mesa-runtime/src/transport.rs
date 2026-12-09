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

    /// Ask the host to perform a side-effect that needs Android APIs.
    ///
    /// `payload` is a non-secret value (an install path or an https URL). No
    /// credentials are ever passed through this method.
    fn host_request(&self, kind: &str, payload: &str) -> Result<(), TransportError> {
        let _ = (kind, payload);
        Ok(())
    }

    /// Ask the host to persist a provider key; empty key means delete.
    ///
    /// The host encrypts the key with `AndroidKeyStore`. Implementations must
    /// never log or echo the key, and must never put it in a daemon frame.
    fn persist_provider_key(&self, provider_id: &str, api_key: &str) -> Result<(), TransportError> {
        let _ = (provider_id, api_key);
        Ok(())
    }
}

/// In-process transport used by host-side integration tests.
#[derive(Debug, Default)]
pub struct RecordingTransport {
    frames: Mutex<Vec<Vec<u8>>>,
    host_events: Mutex<Vec<(u32, u32)>>,
    key_events: Mutex<Vec<(String, bool)>>,
    host_requests: Mutex<Vec<(String, String)>>,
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

    /// Copy of key persistence events as `(provider_id, present)`.
    ///
    /// Only the presence flag is retained; the key value is discarded.
    pub fn key_events(&self) -> Vec<(String, bool)> {
        self.key_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Copy of every `(kind, payload)` host request observed so far.
    pub fn host_requests(&self) -> Vec<(String, String)> {
        self.host_requests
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

    fn host_request(&self, kind: &str, payload: &str) -> Result<(), TransportError> {
        self.host_requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((kind.to_owned(), payload.to_owned()));
        Ok(())
    }

    fn persist_provider_key(&self, provider_id: &str, api_key: &str) -> Result<(), TransportError> {
        self.key_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((provider_id.to_owned(), !api_key.is_empty()));
        Ok(())
    }
}
