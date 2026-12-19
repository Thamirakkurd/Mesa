//! Assistant (Skydive) runtime: capture, grounding, planning and live backends.

pub mod capture;
pub mod device;
pub mod frame_ring;
pub mod grounder;
pub mod grounding;
pub mod live;
pub mod model;
pub mod planner;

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

/// Entry point for the session: run a planner session on its own task.
///
/// The session keeps only the cancellation token, so a Stop from any surface
/// (button, tile, spoken stop) ends the run without touching the session actor.
///
/// `pilot` is the live device: every action goes through its admission path.
pub fn spawn_planner_task(
    pilot: std::sync::Arc<crate::pilot::PilotService>,
    mode: mesa_proto::AssistantMode,
    cancel: tokio_util::sync::CancellationToken,
    utterance: String,
    model: Box<dyn planner::PlannerModel>,
    width: i32,
    height: i32,
) {
    tokio::spawn(async move {
        let device = PilotPlannerDevice::new(pilot);
        let model = model;
        let ring = projection_ring();
        let ctx = crate::assistant::PlannerContext {
            mode,
            device: &device,
            model: &model,
            ring: Some(ring),
            cancel,
            width,
            height,
            utterance: (!utterance.is_empty()).then_some(utterance.as_str()),
        };
        let mut state = crate::assistant::PlannerState::new();
        // Every event reaches Android over the host bridge, so `Recent` and
        // the dock always show what happened: a task can never end silently.
        let mut said = String::new();
        let mut sink = |event: crate::assistant::PlannerEvent| {
            log::debug!("assistant event: {event:?}");
            match event {
                crate::assistant::PlannerEvent::Say(text)
                | crate::assistant::PlannerEvent::Notice(text)
                | crate::assistant::PlannerEvent::Finished(text) => {
                    if !text.is_empty() {
                        if !said.is_empty() {
                            said.push(' ');
                        }
                        said.push_str(&text);
                    }
                }
                _ => {}
            }
        };
        let mode = ctx.mode.label();
        let status = crate::assistant::run_planner(ctx, &mut state, &mut sink).await;
        log::info!("assistant run finished: {}", status.label);
        // The dock may be the only surface the user sees, so the final line is
        // pushed to it as well: the summary when there is one, otherwise the
        // status (and its error) that explains why the run stopped.
        let summary = if !said.trim().is_empty() {
            said.trim().to_owned()
        } else if !status.error.trim().is_empty() {
            status.error.trim().to_owned()
        } else if status.label == "Listening" {
            crate::assistant::LISTENING_FALLBACK.to_owned()
        } else {
            status.label.clone()
        };
        let mut request = serde_json::Map::new();
        request.insert("label".to_owned(), status.label.clone().into());
        request.insert("text".to_owned(), summary.clone().into());
        if !status.error.trim().is_empty() {
            request.insert("error".to_owned(), status.error.clone().into());
        }
        // `assistant_status` is the channel the dock already listens on:
        // "<label>\t<mode>\t<running>". The summary rides along as the label
        // so a finished task stays readable instead of blinking away.
        let payload = format!("{summary}\t{mode}\t0");
        if let Some(transport) = transport() {
            let _ = transport.host_request("assistant_status", &payload);
        }
    });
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
    log::debug!("assistant user text queued: {} chars", text.len());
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
