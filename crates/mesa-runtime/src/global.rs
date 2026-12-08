//! Process-wide daemon holder for the JNI entrypoints.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use crate::daemon::MesaDaemon;
use crate::error::DaemonError;
use crate::transport::Transport;

static DAEMON: Mutex<Option<Arc<MesaDaemon>>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Arc<MesaDaemon>>> {
    DAEMON.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Start once; a second call is a no-op reported as `Ok(false)`.
pub fn start(db_path: &Path, transport: Arc<dyn Transport>) -> Result<bool, DaemonError> {
    let mut guard = lock();
    if guard.is_some() {
        return Ok(false);
    }
    let daemon = MesaDaemon::start(db_path, transport)?;
    *guard = Some(daemon);
    Ok(true)
}

/// Clone the holder and release its guard before any caller uses the daemon.
pub fn current() -> Option<Arc<MesaDaemon>> {
    let guard = lock();
    let daemon = guard.as_ref().cloned();
    drop(guard);
    daemon
}

/// Take the daemon out first, then tear it down with no lock held.
pub fn stop() {
    let taken = {
        let mut guard = lock();
        guard.take()
    };
    if let Some(daemon) = taken {
        daemon.shutdown();
    }
}
