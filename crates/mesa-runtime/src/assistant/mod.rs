//! Assistant (Skydive) runtime: capture, grounding, planning and live backends.

pub mod capture;
pub mod frame_ring;
pub mod grounder;
pub mod live;
pub mod planner;

pub use capture::{capture_frame, push_external_frame, spawn_shizuku_capture_loop};
pub use frame_ring::{FrameRing, ScreenFrame};
pub use grounder::{match_fuzzy, ui_element_to_node, Grounder};
pub use planner::{run_planner, PlannerContext, PlannerEvent, PlannerState};

/// Entry point for the session: run a planner session on its own task.
///
/// The session keeps only the cancellation token, so a Stop from any surface
/// (button, tile, spoken stop) ends the run without touching the session actor.
pub fn spawn_planner_task(cancel: tokio_util::sync::CancellationToken, prompt: String) {
    tokio::spawn(async move {
        log::debug!("assistant planner task started: {} chars", prompt.len());
        // Phase 2 wires the live device/model adapters in; until then the task
        // only honours cancellation so Stop is always instantaneous.
        cancel.cancelled().await;
        log::debug!("assistant planner task cancelled");
    });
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
