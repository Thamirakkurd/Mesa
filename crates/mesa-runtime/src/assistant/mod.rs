//! Assistant (Skydive) runtime: capture, grounding, planning and live backends.

pub mod capture;
pub mod device;
pub mod frame_ring;
pub mod grounder;
pub mod grounding;
pub mod live;
pub mod model;
pub mod planner;
pub mod voice;

use std::sync::{Arc, Mutex};

pub use capture::{capture_frame, push_external_frame, spawn_shizuku_capture_loop};
pub use device::PilotPlannerDevice;
pub use frame_ring::{FrameRing, ScreenFrame};
pub use grounder::{match_fuzzy, ui_element_to_node, Grounder};
pub use planner::{
    run_planner, PlannerContext, PlannerEvent, PlannerState, GUIDE_MODE_REFUSAL,
    LISTENING_FALLBACK, SETTLE_TIMEOUT, WALL_CAP,
};
#[cfg(test)]
mod mod_tests;

/// Which model a run uses, for the `assistant: started ...` line only.
///
/// Names and ids only: never a key or token.
#[derive(Debug, Clone, Default)]
pub struct RunLabels {
    pub backend: String,
    pub provider: String,
    pub model: String,
}

/// Entry point for the session: run a planner session on its own task.
///
/// The session keeps only the cancellation token, so a Stop from any surface
/// (button, tile, spoken stop) ends the run without touching the session actor.
///
/// `pilot` is the live device: every action goes through its admission path.
// The pieces are independent already-built values (service, model, labels);
// bundling them would only add a struct used once.
#[allow(clippy::too_many_arguments)]
pub fn spawn_planner_task(
    pilot: std::sync::Arc<crate::pilot::PilotService>,
    mode: mesa_proto::AssistantMode,
    cancel: tokio_util::sync::CancellationToken,
    utterance: String,
    model: Box<dyn planner::PlannerModel>,
    width: i32,
    height: i32,
    labels: RunLabels,
) {
    let RunLabels {
        backend,
        provider,
        model: model_id,
    } = labels;
    tokio::spawn(async move {
        let device = PilotPlannerDevice::new(pilot);
        let model = model;
        let ring = projection_ring();
        let mut state = crate::assistant::PlannerState::new();
        // The dock may be the only surface the user sees, so every event is
        // also pushed to it: a task can never end silently.
        let mut said: Vec<String> = Vec::new();
        let mode_label = mode.label();
        log::info!(
            "assistant: started mode={mode_label} backend={backend} provider={provider} model={model_id}"
        );
        // The first task is the start prompt, if there was one. An empty start
        // has none: the loop below just listens, and makes zero model calls.
        let mut task: Option<String> = (!utterance.trim().is_empty()).then(|| utterance.clone());
        loop {
            // Wait for a task (typed, dictated, or the start prompt) before
            // spending a turn. `None` means the user stopped us.
            let Some(text) = wait_for_task(&cancel, task.take()).await else {
                break;
            };
            said.clear();
            let ctx = crate::assistant::PlannerContext {
                mode,
                device: &device,
                model: &model,
                ring: Some(ring),
                cancel: cancel.clone(),
                width,
                height,
                utterance: Some(text.as_str()),
                task: Some(text.as_str()),
            };
            let mut sink = |event: crate::assistant::PlannerEvent| {
                log::debug!("assistant event: {event:?}");
                use crate::assistant::PlannerEvent as E;
                let final_turn = matches!(event, E::Finished(_) | E::Done(_));
                let text = match event {
                    E::Reply(text)
                    | E::Say(text)
                    | E::Done(text)
                    | E::Notice(text)
                    | E::Finished(text) => text.trim().to_owned(),
                    _ => String::new(),
                };
                // `say` and `done` report the same words twice (once for the
                // transcript, once for the run), so adjacent repeats collapse.
                if !text.is_empty() && said.last() != Some(&text) {
                    said.push(text.clone());
                }
                // Every reply, notice and finish also lands in the sheet's
                // `Recent` list, so a run is never silent there.
                if !text.is_empty() {
                    push_transcript(&text, final_turn);
                }
            };
            let outcome = crate::assistant::run_planner(ctx, &mut state, &mut sink).await;
            // One guaranteed transition after every task: the dock and the
            // sheet both leave "Thinking" whatever the ending was (done, prose,
            // refusal, error, turn limit), so they can never disagree.
            let (status, summary) = outcome.end_status();
            push_status(&status, mode_label, &summary);
            if !outcome.keeps_listening() {
                break;
            }
        }
        log::info!("assistant: stopped");
        if let Some(transport) = transport() {
            let _ = transport.host_request("assistant_dock_status", "Stopped");
        }
    });
}

/// Wait until a task exists: the given one, or the next typed/dictated text.
///
/// Returns `None` when the run was cancelled while waiting.
async fn wait_for_task(
    cancel: &tokio_util::sync::CancellationToken,
    task: Option<String>,
) -> Option<String> {
    if let Some(task) = task {
        return Some(task);
    }
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        if let Some(next) = crate::assistant::take_user_text() {
            return Some(next);
        }
        tokio::select! {
            () = cancel.cancelled() => return None,
            () = tokio::time::sleep(std::time::Duration::from_millis(120)) => {}
        }
    }
}

/// Push the end-of-task status to the sheet and to the dock.
///
/// `running` follows the status, so a listening session stays "Listening"
/// instead of freezing on "Thinking" or on the last summary.
fn push_status(status: &mesa_proto::AssistantStatus, mode: &str, said: &str) {
    let Some(transport) = transport() else {
        return;
    };
    let summary = if said.trim().is_empty() {
        if !status.error.trim().is_empty() {
            status.error.trim().to_owned()
        } else if status.label == "Listening" {
            crate::assistant::LISTENING_FALLBACK.to_owned()
        } else {
            status.label.clone()
        }
    } else {
        said.trim().to_owned()
    };
    let mut request = serde_json::Map::new();
    request.insert("label".to_owned(), status.label.clone().into());
    request.insert("text".to_owned(), summary.clone().into());
    if !status.error.trim().is_empty() {
        request.insert("error".to_owned(), status.error.clone().into());
    }
    let _ = transport.host_request(
        "assistant_dock",
        &serde_json::Value::Object(request).to_string(),
    );
    let running = u8::from(status.running);
    let _ = transport.host_request(
        "assistant_status",
        &format!("{}\t{mode}\t{running}", status.label),
    );
    // The sheet gets the same words as the dock, so its status line can never
    // stay on `Thinking` while the dock already says `Done`.
    push_status_body(status, &summary);
}

/// Push the sheet's `AssistantStatus` frame for the dock's current state.
fn push_status_body(status: &mesa_proto::AssistantStatus, summary: &str) {
    let Some(transport) = transport() else {
        return;
    };
    let body = mesa_proto::DaemonBody::AssistantStatus(mesa_proto::AssistantStatus {
        running: status.running,
        label: status.label.clone(),
        mode: status.mode,
        backend: status.backend,
        error: if status.error.trim().is_empty() {
            summary.to_owned()
        } else {
            status.error.clone()
        },
    });
    if let Ok(payload) = serde_json::to_string(&body) {
        let _ = transport.host_request("daemon_body", &payload);
    }
}

/// Push one assistant line into the sheet's `Recent` list.
///
/// The daemon frame is what the sheet renders, so a run's reply, its notices
/// and its ending all appear there, not only on the floating dock.
fn push_transcript(text: &str, final_turn: bool) {
    let Some(transport) = transport() else {
        return;
    };
    let body = mesa_proto::DaemonBody::AssistantTranscript {
        role: "assistant".to_owned(),
        text: text.trim().to_owned(),
        final_turn,
    };
    if let Ok(payload) = serde_json::to_string(&body) {
        let _ = transport.host_request("daemon_body", &payload);
    }
}

/// Transport handle for the detached planner task.
///
/// The planner runs outside the session loop, so it needs its own way to push
/// a final status line to the dock. `install_transport` is called once at
/// daemon start.
pub fn install_transport(transport: Arc<dyn crate::transport::Transport>) {
    if let Ok(mut slot) = TRANSPORT.lock() {
        *slot = Some(transport);
    }
}

/// The installed transport, if the daemon has started.
fn transport() -> Option<Arc<dyn crate::transport::Transport>> {
    TRANSPORT.lock().ok().and_then(|slot| slot.clone())
}

static TRANSPORT: Mutex<Option<Arc<dyn crate::transport::Transport>>> = Mutex::new(None);

/// Confirmations waiting for the user's answer, keyed by confirm id.
///
/// The planner task parks here; the session resolves the entry when the dock's
/// Approve/Deny arrives back through `nativeAssistantConfirm`.
static PENDING_CONFIRMS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<bool>>>,
> = std::sync::OnceLock::new();

fn pending_confirms(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<bool>>>
{
    PENDING_CONFIRMS.get_or_init(Default::default)
}

/// Park a confirmation and hand back the receiver for its answer.
pub fn register_confirm(confirm_id: &str) -> tokio::sync::oneshot::Receiver<bool> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    pending_confirms()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(confirm_id.to_owned(), tx);
    rx
}

/// Answer a pending confirmation.
///
/// Returns false when the id is unknown: a late tap on a stale card must never
/// approve anything.
pub fn resolve_confirm(confirm_id: &str, approved: bool) -> bool {
    let sender = pending_confirms()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(confirm_id);
    match sender {
        Some(tx) => tx.send(approved).is_ok(),
        None => false,
    }
}

/// Confirmations currently waiting (tests / diagnostics).
pub fn pending_confirm_count() -> usize {
    pending_confirms()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len()
}

/// Ask the user to approve one risky action and wait for the answer.
///
/// The card is shown on the dock; a timeout or a dropped answer fails closed
/// (`false`), so a lost reply can never let an action through.
pub async fn request_confirm(
    pilot: &crate::pilot::PilotService,
    confirm_id: String,
    summary: String,
    reason: String,
) -> Result<bool, String> {
    let countdown = planner::CONFIRM_TIMEOUT.as_secs();
    let receiver = register_confirm(&confirm_id);
    pilot.emit_host_request(
        "assistant_confirm",
        &format!("{confirm_id}\t{countdown}\t{summary}\t{reason}"),
    );
    let answer = tokio::time::timeout(planner::CONFIRM_TIMEOUT, receiver).await;
    // Whatever happened, the card goes away and the entry is forgotten.
    let _ = resolve_confirm(&confirm_id, false);
    pilot.emit_host_request("assistant_confirm", "");
    match answer {
        Ok(Ok(approved)) => Ok(approved),
        Ok(Err(_)) => Ok(false),
        Err(_) => {
            log::info!("confirmation {confirm_id} timed out; denied");
            Ok(false)
        }
    }
}

/// Typed text waiting for the running planner task.
///
/// The queue is shared by every task, so a message is delivered to whichever
/// run is active; a stopped run never receives it. The planner drains it
/// between turns, which is what lets the sheet and the dock steer a run that
/// is already listening.
static USER_TEXT_QUEUE: std::sync::OnceLock<std::sync::Mutex<std::collections::VecDeque<String>>> =
    std::sync::OnceLock::new();

fn user_text_queue() -> &'static std::sync::Mutex<std::collections::VecDeque<String>> {
    USER_TEXT_QUEUE.get_or_init(Default::default)
}

/// Queue typed text for the running planner task.
pub fn send_user_text(text: String) {
    let text = text.trim().to_owned();
    if text.is_empty() {
        return;
    }
    log::info!("assistant: task received len={}", text.len());
    user_text_queue()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push_back(text);
}

/// Take every queued message, oldest first.
pub fn take_user_texts() -> Vec<String> {
    let mut queue = user_text_queue()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    queue.drain(..).collect()
}

/// Take exactly one queued task, oldest first.
///
/// Unlike [`take_user_texts`] this never drops the rest: a second task typed
/// while the first ran stays queued for the next turn.
pub fn take_user_text() -> Option<String> {
    user_text_queue()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop_front()
}

/// Drop anything a previous run left behind.
pub fn clear_user_texts() {
    take_user_texts();
}

/// Queue one microphone chunk for the running live session.
pub fn send_audio(pcm: Vec<u8>) {
    log::trace!("assistant audio chunk: {} bytes", pcm.len());
}

/// Ring shared by the capture loop and the MediaProjection shim.
static PROJECTION_RING: std::sync::OnceLock<FrameRing> = std::sync::OnceLock::new();

/// The process-wide frame ring.
pub fn projection_ring() -> &'static FrameRing {
    PROJECTION_RING.get_or_init(FrameRing::default)
}

/// Push a MediaProjection frame into the shared ring.
///
/// The thumbnail is computed synchronously here because this runs on the
/// daemon's blocking-friendly command thread, not inside an async lock.
pub fn push_projection_frame(jpeg: Vec<u8>, width: u32, height: u32, activity: String) -> bool {
    // Lets the Shizuku capture loop stand down while these frames flow.
    crate::assistant::capture::note_external_frame();
    let Ok(thumb) = FrameRing::compute_thumb_96x60(&jpeg) else {
        log::error!("cannot decode MediaProjection frame");
        return false;
    };
    projection_ring()
        .push_with_thumb(jpeg, width, height, thumb, activity)
        .is_some()
}
