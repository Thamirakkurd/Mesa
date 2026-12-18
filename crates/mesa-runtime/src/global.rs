//! Process-wide daemon holder for the JNI entrypoints.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use crate::daemon::MesaDaemon;
use crate::error::DaemonError;
use crate::transport::Transport;

static DAEMON: Mutex<Option<Arc<MesaDaemon>>> = Mutex::new(None);

/// Serializes `start()` and `stop()` without ever being taken by `current()`.
static LIFECYCLE: Mutex<()> = Mutex::new(());

/// Application id reported by the host before the daemon exists.
///
/// `MesaService` reports the concrete flavor id ahead of `nativeStart` so
/// the generated `rish` script is right from the first boot; the id is
/// buffered here and applied as soon as daemon creation completes.
static PENDING_APP_ID: Mutex<Option<String>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Arc<MesaDaemon>>> {
    DAEMON.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Buffer a host-reported application id for daemon creation.
pub fn set_pending_app_id(app_id: &str) {
    let app_id = app_id.trim();
    if !crate::pilot::rish::valid_app_id(app_id) {
        log::warn!("ignoring invalid application id from the host");
        return;
    }
    let mut guard = PENDING_APP_ID
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = Some(app_id.to_owned());
}

/// Take the buffered application id, if the host reported one early.
fn take_pending_app_id() -> Option<String> {
    let mut guard = PENDING_APP_ID
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.take()
}

/// Start once; a second call is a no-op reported as `Ok(false)`.
pub fn start(db_path: &Path, transport: Arc<dyn Transport>) -> Result<bool, DaemonError> {
    let _lifecycle = LIFECYCLE.lock().unwrap_or_else(PoisonError::into_inner);
    let (daemon, already_running) = {
        let mut guard = lock();
        if let Some(daemon) = guard.as_ref().cloned() {
            (daemon, true)
        } else {
            let daemon = MesaDaemon::start(db_path, transport)?;
            *guard = Some(Arc::clone(&daemon));
            (daemon, false)
        }
    };
    if let Some(app_id) = take_pending_app_id() {
        daemon.set_app_id(&app_id);
    }
    Ok(!already_running)
}

/// Clone the holder and release its guard before any caller uses the daemon.
pub fn current() -> Option<Arc<MesaDaemon>> {
    let guard = lock();
    let daemon = guard.as_ref().cloned();
    drop(guard);
    daemon
}

/// Take the daemon out first, then tear it down with no daemon lock held.
///
/// The lifecycle guard is held across both steps so a concurrent `start()`
/// cannot install a daemon while the previous one is still shutting down.
pub fn stop() {
    let _lifecycle = LIFECYCLE.lock().unwrap_or_else(PoisonError::into_inner);
    let taken = {
        let mut guard = lock();
        guard.take()
    };
    if let Some(daemon) = taken {
        daemon.shutdown();
    }
}
