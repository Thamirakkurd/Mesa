//! Process-wide identifier generator for sessions and messages.
//!
//! Identifiers are monotonic within a process and sortable by their embedded
//! millisecond timestamp. The counter wraps on overflow, which is fine because
//! a wrapped value still pairs with the current timestamp.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::clock::now_ms;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Return a fresh id of the form `{prefix}_{now_ms:x}{counter:04x}`.
pub fn new_id(prefix: &str) -> String {
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{:x}{:04x}", now_ms(), counter)
}
