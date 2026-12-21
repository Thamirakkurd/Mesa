//! Correlated bridge for the optional Android `MesaAccessibilityService`.
//!
//! When the user enables Mesa's accessibility service, UI snapshots return in
//! ~10–30 ms without touching `rish_lock` or stalling on `uiautomator dump` in
//! animated apps (e.g. YouTube). When disabled or unavailable, callers fall
//! back seamlessly to `uiautomator dump`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;

use super::ui_tree::{self, UiElement};
use super::PilotService;

/// Host request asking `MesaService` for a snapshot from `MesaAccessibilityService`.
pub const A11Y_SNAPSHOT_HOST_REQUEST: &str = "a11y_snapshot";
/// Prefix used by Kotlin when answering via `MesaNative.nativePilotAction`.
pub const A11Y_REPLY_PREFIX: &str = "a11y_reply\t";
/// Fast bound: the service walks an in-memory window tree; if it does not
/// reply quickly, fall back to `uiautomator dump`.
pub const A11Y_TIMEOUT: Duration = Duration::from_millis(600);

pub struct A11yReply {
    pub ok: bool,
    pub activity: String,
    pub xml: String,
}

static PENDING: OnceLock<Mutex<HashMap<String, oneshot::Sender<A11yReply>>>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn pending() -> &'static Mutex<HashMap<String, oneshot::Sender<A11yReply>>> {
    PENDING.get_or_init(Default::default)
}

fn register() -> (String, oneshot::Receiver<A11yReply>) {
    let id = format!("a11y-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    pending()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id.clone(), tx);
    (id, rx)
}

fn forget(id: &str) {
    pending()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
}

/// Complete a pending snapshot request from `nativePilotAction("a11y_reply\t...")`.
///
/// Format: `a11y_reply\t<req_id>\t<0|1>\t<activity>\n<xml>`
pub fn complete_reply(action: &str) -> bool {
    let Some(rest) = action.strip_prefix(A11Y_REPLY_PREFIX) else {
        return false;
    };
    let mut parts = rest.splitn(3, '\t');
    let id = parts.next().unwrap_or_default();
    let ok = parts.next() == Some("1");
    let body = parts.next().unwrap_or_default();
    let (activity, xml) = body.split_once('\n').unwrap_or((body, ""));
    let sender = pending()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
    match sender {
        Some(tx) => tx
            .send(A11yReply {
                ok,
                activity: activity.trim().to_owned(),
                xml: xml.to_owned(),
            })
            .is_ok(),
        None => false,
    }
}

/// Request an instant accessibility snapshot. Returns `None` when the service
/// is not enabled, timed out, or returned no usable elements.
pub async fn try_snapshot(pilot: &PilotService) -> Option<(String, Vec<UiElement>)> {
    let (req_id, rx) = register();
    pilot.emit_host_request(A11Y_SNAPSHOT_HOST_REQUEST, &req_id);
    let reply = match tokio::time::timeout(A11Y_TIMEOUT, rx).await {
        Ok(Ok(reply)) => reply,
        _ => {
            forget(&req_id);
            return None;
        }
    };
    if !reply.ok || reply.xml.is_empty() {
        return None;
    }
    let elements = ui_tree::parse_ui_xml(&reply.xml);
    if elements.is_empty() {
        return None;
    }
    pilot.cache_snapshot(elements.clone());
    Some((reply.activity, elements))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_reply_delivers_activity_and_xml() {
        let (id, mut rx) = register();
        let payload = format!(
            "{A11Y_REPLY_PREFIX}{id}\t1\tcom.google.android.youtube/.Home\n\
             <hierarchy><node text=\"Create\" clickable=\"true\" bounds=\"[0,0][100,100]\"/></hierarchy>"
        );
        assert!(complete_reply(&payload));
        let reply = rx.try_recv().expect("reply delivered");
        assert!(reply.ok);
        assert_eq!(reply.activity, "com.google.android.youtube/.Home");
        assert!(reply.xml.contains("Create"));
    }

    #[test]
    fn complete_reply_handles_disabled_service() {
        let (id, mut rx) = register();
        let payload = format!("{A11Y_REPLY_PREFIX}{id}\t0\t");
        assert!(complete_reply(&payload));
        let reply = rx.try_recv().expect("reply delivered");
        assert!(!reply.ok);
        assert!(reply.xml.is_empty());
    }
}
