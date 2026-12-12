//! Frame-flood and frame-pacing probes.

use super::*;

/// Stamp and send one daemon body straight through the transport (the
/// flood path bypasses the actor outbound queue on purpose).
pub(super) fn send_direct(ctx: &SelfTestContext, body: DaemonBody) -> bool {
    match ctx.shared.stamp(body) {
        Ok(bytes) => ctx.shared.transport.send(&bytes).is_ok(),
        Err(_) => false,
    }
}

/// The 5 s binary flood: coalesced chat batches at the Spike 1 rate,
/// send latencies timed per batch.
pub(super) async fn run_flood(ctx: &SelfTestContext) -> frame_stats::FloodMetric {
    let mut flood = ChatFlood::new(now_ms(), FLOOD_TOKENS_PER_SEC, FLOOD_MAX_TOKENS);
    let started = Instant::now();
    let mut last = Instant::now();
    let (mut batches, mut tokens, mut send_errors) = (0u64, 0u64, 0u64);
    let mut durations: Vec<f64> = Vec::new();
    while started.elapsed() < FLOOD_DURATION {
        tokio::time::sleep(Duration::from_millis(33)).await;
        let elapsed = last.elapsed();
        last = Instant::now();
        let Some(batch) = flood.next_batch(elapsed) else {
            continue;
        };
        tokens += u64::from(batch.token_count);
        batches += 1;
        let sent_at_ms = now_ms();
        let body = DaemonBody::ChatDeltaBatch(ChatDeltaBatch {
            run_id: flood.run_id,
            first_token: batch.first_token,
            token_count: batch.token_count,
            text: batch.text,
            sent_at_ms,
        });
        let at = Instant::now();
        if send_direct(ctx, body) {
            durations.push(at.elapsed().as_secs_f64() * 1000.0);
        } else {
            send_errors += 1;
        }
    }
    durations.sort_by(f64::total_cmp);
    frame_stats::FloodMetric {
        tokens,
        batches,
        send_p50_ms: frame_stats::percentile_f64(&durations, 50.0),
        send_p99_ms: frame_stats::percentile_f64(&durations, 99.0),
        send_errors,
    }
}

/// (c) Five-second binary frame flood over the Spike 1 path, bracketed by
/// `FramePacingProbe::Begin`/`Report` so the WebView arms its perf capture
/// for exactly the flood window. Host frame telemetry (Choreographer radii
/// + FrameMetrics) and the JS commit timings are judged together by
///   [`frame_stats::evaluate`]. A missing Kotlin reply (host build) skips,
///   never passes.
pub(super) async fn frame_pacing_probe(ctx: &SelfTestContext) -> StepOutcome {
    let (frames_tx, frames_rx) = oneshot::channel();
    let (js_tx, js_rx) = oneshot::channel();
    ctx.shared.register_selftest_waiter("frames", frames_tx);
    ctx.shared.register_selftest_waiter("js_frames", js_tx);
    let _ = ctx
        .shared
        .transport
        .host_request("selftest_frames_reset", "");
    send_direct(ctx, DaemonBody::FramePacingProbe(FramePacingPhase::Begin));
    let flood = run_flood(ctx).await;
    send_direct(ctx, DaemonBody::FramePacingProbe(FramePacingPhase::Report));
    let _ = ctx.shared.transport.host_request("selftest_frames", "");
    let (host_reply, js_reply) = tokio::join!(
        tokio::time::timeout(FRAMES_TIMEOUT, frames_rx),
        tokio::time::timeout(FRAMES_TIMEOUT, js_rx),
    );
    let js = match js_reply {
        Ok(Ok((_, detail))) => Some(frame_stats::parse_js_samples(&detail)),
        _ => None,
    };
    match host_reply {
        Ok(Ok((true, detail))) => match frame_stats::HostFrames::parse(&detail) {
            Some(host) => {
                let (pass, detail) = frame_stats::evaluate(&flood, &host, js.as_ref());
                if pass {
                    StepOutcome::Pass(detail)
                } else {
                    StepOutcome::Fail(detail)
                }
            }
            None => StepOutcome::Fail(format!("{}; unparsed frame telemetry", flood.summary())),
        },
        Ok(Ok((false, detail))) => {
            StepOutcome::Fail(format!("{}; frame probe failed: {detail}", flood.summary()))
        }
        _ => StepOutcome::Skip(format!(
            "{}; Choreographer probe unavailable (no Android host reply)",
            flood.summary()
        )),
    }
}
