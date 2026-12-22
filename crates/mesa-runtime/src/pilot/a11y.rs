//! Link to Mesa's accessibility service, which controls the phone without Shizuku.
//!
//! The service answers the same commands as the Shizuku driver. A command goes to
//! Android as the host request [`HOST_REQUEST`] with the payload `<id>\t<command>`,
//! and the answer comes back through `MesaNative.nativePilotAction`, which hands it
//! straight to [`take_message`]. The service lives in the app's own process, so this
//! link is as wide as the process and needs no connection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;

use super::changes::ScreenChanges;
use super::hands::HandsError;
use super::PilotService;

/// Host request that carries one command to the service.
const HOST_REQUEST: &str = "a11y";
/// Longest wait for an answer. A drag takes its own duration on top.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Default)]
struct Service {
    enabled: AtomicBool,
    changes: ScreenChanges,
    waiting: Mutex<HashMap<u64, oneshot::Sender<String>>>,
    next_id: AtomicU64,
}

static SERVICE: LazyLock<Service> = LazyLock::new(Service::default);

impl Service {
    fn waiting(&self) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<String>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take a message from the service. `false` when it is not one.
    fn take(&self, message: &str) -> bool {
        let Some((kind, body)) = message.split_once('\t') else {
            return false;
        };
        match kind {
            "a11y_reply" => {
                let answer = body.split_once('\t');
                let waiter = answer
                    .and_then(|(id, _)| id.parse().ok())
                    .and_then(|id| self.waiting().remove(&id));
                if let (Some(waiter), Some((_, text))) = (waiter, answer) {
                    let _ = waiter.send(text.to_owned());
                }
            }
            "a11y_changed" => {
                if let Ok(version) = body.parse() {
                    self.changes.report(version);
                }
            }
            "a11y_state" => {
                self.enabled.store(body == "1", Ordering::Release);
                self.changes.restart();
                // Nobody will answer what was asked of a service that has gone.
                self.waiting().clear();
            }
            _ => return false,
        }
        true
    }

    async fn ask(&self, command: &str, send: impl FnOnce(&str)) -> Result<String, HandsError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        self.waiting().insert(id, answer);
        let _forget = Forget(self, id);
        send(&format!("{id}\t{command}"));
        let held: u64 = command
            .strip_prefix("SWIPE ")
            .and_then(|rest| rest.split(' ').nth(4))
            .and_then(|ms| ms.parse().ok())
            .unwrap_or(0);
        match tokio::time::timeout(ANSWER_TIMEOUT + Duration::from_millis(held), answered).await {
            Ok(Ok(text)) => Ok(text),
            _ => Err(HandsError::Unanswered(
                "the accessibility service did not answer".to_owned(),
            )),
        }
    }
}

/// Stop waiting for an answer, also when the caller goes away first.
struct Forget<'a>(&'a Service, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.waiting().remove(&self.1);
    }
}

/// Whether the user has turned the service on.
pub fn is_enabled() -> bool {
    SERVICE.enabled.load(Ordering::Acquire)
}

pub(super) fn changes() -> &'static ScreenChanges {
    &SERVICE.changes
}

/// Handle a message from the service. `false` when it is meant for someone else.
pub fn take_message(message: &str) -> bool {
    message.starts_with("a11y_") && SERVICE.take(message)
}

pub(super) async fn ask(pilot: &PilotService, command: &str) -> Result<String, HandsError> {
    SERVICE
        .ask(command, |payload| {
            pilot.emit_host_request(HOST_REQUEST, payload)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn answers_reach_the_command_they_belong_to() {
        let service = Service::default();
        let answer = service
            .ask("TREE 0", |payload| {
                let (id, command) = payload.split_once('\t').expect("payload");
                assert_eq!(command, "TREE 0");
                assert!(service.take("a11y_reply\t999\tsomeone else's"));
                assert!(service.take(&format!("a11y_reply\t{id}\tTREE {{\"t\":\"a\tb\"}}")));
            })
            .await;
        assert_eq!(answer.unwrap(), "TREE {\"t\":\"a\tb\"}");
        assert!(service.waiting().is_empty());
    }

    #[tokio::test]
    async fn turning_the_service_off_ends_the_wait() {
        let service = Service::default();
        assert!(service.take("a11y_state\t1"));
        assert!(service.enabled.load(Ordering::Acquire));
        let answer = service
            .ask("TAP 1 2 0", |_| {
                assert!(service.take("a11y_state\t0"));
            })
            .await;
        assert!(!answer.unwrap_err().may_retry());
        assert!(!service.enabled.load(Ordering::Acquire));
    }

    #[test]
    fn other_messages_are_left_alone() {
        assert!(!take_message("stop"));
        assert!(!take_message("resolve_app_reply\tid\tcom.app"));
        assert!(!Service::default().take("a11y_unknown\t1"));
    }
}
