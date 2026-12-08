//! Millisecond wall clock, kept in this crate so no async runtime is needed.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since 1970-01-01, or `0` if the clock predates it.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}
