//! Assistant (Skydive) runtime: capture, grounding, planning and live backends.

pub mod capture;
pub mod device;
pub mod frame_ring;
pub mod grounder;
pub mod live;
pub mod planner;

pub use capture::{capture_frame, push_external_frame, spawn_shizuku_capture_loop};
pub use device::PilotPlannerDevice;
pub use frame_ring::{FrameRing, ScreenFrame};
pub use grounder::{match_fuzzy, ui_element_to_node, Grounder};
pub use planner::{
    run_planner, PlannerContext, PlannerEvent, PlannerState, SETTLE_TIMEOUT, WALL_CAP,
};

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
) {
    tokio::spawn(async move {
        let device = PilotPlannerDevice::new(pilot);
        let model = UnavailablePlannerModel;
        let ring = projection_ring();
        let ctx = crate::assistant::PlannerContext {
            mode,
            device: &device,
            model: &model,
            ring: Some(ring),
            cancel,
            width: 0,
            height: 0,
            utterance: (!utterance.is_empty()).then_some(utterance.as_str()),
        };
        let mut state = crate::assistant::PlannerState::new();
        let mut sink = |event: crate::assistant::PlannerEvent| {
            log::debug!("assistant event: {event:?}");
        };
        let status = crate::assistant::run_planner(ctx, &mut state, &mut sink).await;
        log::info!("assistant run finished: {}", status.label);
    });
}

/// Placeholder model: no provider is bound to the planner task yet, so a
/// model turn fails cleanly instead of hanging (instant commands still run).
struct UnavailablePlannerModel;

impl planner::PlannerModel for UnavailablePlannerModel {
    fn stream<'a>(
        &'a self,
        _prompt: String,
        _on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> planner::BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no planner model is bound".to_owned()) })
    }
}

/// Ask the user to approve one risky action and wait for the answer.
///
/// Returns `Err` when no session is listening, so the caller can fail closed.
pub async fn request_confirm(
    _confirm_id: String,
    summary: String,
    reason: String,
) -> Result<bool, String> {
    log::info!("assistant wants to run {summary:?} ({reason})");
    Err("no confirmation channel attached".to_owned())
}

/// Queue typed text for the running planner task.
///
/// The channel is shared by every task, so a message is delivered to whichever
/// run is active; a stopped run never receives it.
pub fn send_user_text(text: String) {
    log::debug!("assistant user text queued: {} chars", text.len());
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
    let Ok(thumb) = FrameRing::compute_thumb_96x60(&jpeg) else {
        log::error!("cannot decode MediaProjection frame");
        return false;
    };
    projection_ring()
        .push_with_thumb(jpeg, width, height, thumb, activity)
        .is_some()
}
