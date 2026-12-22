use super::*;
use crate::transport::RecordingTransport;
use tokio::net::UnixStream;

async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), kind: u8, payload: &str) {
    let size = (1 + payload.len()) as u32;
    writer.write_u32_le(size).await.expect("size");
    writer.write_u8(kind).await.expect("kind");
    writer.write_all(payload.as_bytes()).await.expect("payload");
}

fn pair_engine() -> (Engine, UnixStream, UnixStream) {
    let (eng_data, peer_data) = UnixStream::pair().expect("data pair");
    let (eng_err, peer_err) = UnixStream::pair().expect("err pair");
    let transport = Arc::new(RecordingTransport::new());
    let engine = Engine::from_pair(eng_data, eng_err, transport);
    (engine, peer_data, peer_err)
}

#[test]
fn cpu_success_does_not_mask_npu_failure() {
    let fail = Err("QNN deviceCreate · code 14001".into());
    let ok = Ok("120 ms warm".into());
    let (passed, report) = test_report((fail.clone(), ok.clone()));
    assert!(!passed);
    assert!(report.contains("14001"));
    assert!(report.contains("CPU passed"));
    assert!(test_report((ok, fail)).0);
}

#[test]
fn test_report_prefers_cpu_when_cpu_is_faster_than_npu() {
    let npu = Ok("11030 ms startup · 4900 ms first · 4530 ms warm (3200 ms audio)".into());
    let cpu = Ok("4460 ms startup · 2100 ms first · 1910 ms warm (3200 ms audio)".into());
    let (use_npu, report) = test_report((npu, cpu));
    assert!(!use_npu, "slower NPU must not replace faster CPU");
    assert!(report.contains("Keeping CPU"));

    let fast_npu = Ok("1200 ms startup · 400 ms first · 350 ms warm (3200 ms audio)".into());
    let slow_cpu = Ok("4460 ms startup · 2100 ms first · 1910 ms warm (3200 ms audio)".into());
    let (use_npu, report) = test_report((fast_npu, slow_cpu));
    assert!(use_npu, "faster NPU may be enabled");
    assert!(!report.contains("Keeping CPU"));
}

#[test]
fn a_pause_inside_a_sentence_gets_more_time_than_an_explicit_control() {
    assert!(trailing_ms("Go back.") < trailing_ms("Go back to"));
    assert!(trailing_ms("Search for") > trailing_ms("Search for cats"));
    assert_eq!(trailing_ms("Stop!"), 220);
}

#[tokio::test]
async fn frames_round_trip_for_all_protocol_kinds_over_unix_stream() {
    let (mut server, mut client) = UnixStream::pair().expect("pair");
    let mut buf = FrameBuf::default();
    let cases = [
        (b'H', "12345"),
        (b'R', "qnn"),
        (b'P', "open you"),
        (b'F', "open youtube"),
        (b'B', "3650 142"),
    ];
    for (kind, payload) in cases {
        write_frame(&mut client, kind, payload).await;
        let got = read(&mut server, &mut buf).await.expect("read frame");
        assert_eq!(got, (kind, payload.into()));
    }
}

#[tokio::test]
async fn frame_reader_preserves_partial_header_and_body_bytes() {
    let (mut server, mut client) = UnixStream::pair().expect("pair");
    let mut buf = FrameBuf::default();
    let full = {
        let mut out = Vec::new();
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(b"Rqnn");
        out
    };
    // Feed 2 header bytes, cancel a read, then feed remaining bytes.
    client.write_all(&full[..2]).await.expect("partial header");
    let paused = timeout(Duration::from_millis(20), read(&mut server, &mut buf)).await;
    assert!(paused.is_err());
    client.write_all(&full[2..6]).await.expect("partial body");
    let paused = timeout(Duration::from_millis(20), read(&mut server, &mut buf)).await;
    assert!(paused.is_err());
    client.write_all(&full[6..]).await.expect("tail");
    assert_eq!(
        read(&mut server, &mut buf).await.expect("complete frame"),
        (b'R', "qnn".into())
    );
}

#[tokio::test]
async fn pool_drops_engine_on_idle_expiry_and_clear() {
    let pool = SpeechPool::with_idle_timeout(Duration::from_millis(40));
    let (engine, _peer, _err) = pair_engine();
    let generation = pool.take("qnn").1;
    assert!(pool.put("qnn", engine, generation));
    assert!(pool.is_warm());
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(!pool.is_warm());

    let (engine, _peer, _err) = pair_engine();
    let generation = pool.take("cpu").1;
    assert!(pool.put("cpu", engine, generation));
    pool.clear();
    assert!(!pool.is_warm());
    // Returning an engine with a stale generation is rejected.
    let (stale, _peer, _err) = pair_engine();
    assert!(!pool.put("cpu", stale, generation));
    assert!(!pool.is_warm());
}

#[tokio::test]
async fn in_progress_utterance_is_flushed_and_discarded_before_reuse() {
    let pool = SpeechPool::with_idle_timeout(Duration::from_secs(60));
    let (engine, mut peer, _err) = pair_engine();
    let generation = pool.take("qnn").1;
    let server = tokio::spawn(async move {
        // Expect end marker (count = 0), then emit a partial and final.
        let count = peer.read_u32_le().await.expect("end marker");
        assert_eq!(count, 0);
        write_frame(&mut peer, b'P', "partial").await;
        write_frame(&mut peer, b'F', "discard me").await;
        peer
    });
    assert!(flush_and_return(engine, "qnn", true, 0, &pool, generation).await);
    let _peer = server.await.expect("peer task");
    assert!(pool.is_warm());
    let (reused, _) = pool.take("qnn");
    assert!(reused.is_some());
    if let Some(engine) = reused {
        engine.shutdown_quiet().await;
    }
}

#[tokio::test]
async fn failed_flush_never_returns_engine_to_pool() {
    let pool = SpeechPool::with_idle_timeout(Duration::from_secs(60));
    let (engine, peer, _err) = pair_engine();
    let generation = pool.take("qnn").1;
    // Close peer immediately so reading the final frame hits EOF.
    drop(peer);
    assert!(!flush_and_return(engine, "qnn", true, 0, &pool, generation).await);
    assert!(!pool.is_warm());
}

#[test]
fn frame_queue_drops_oldest_before_ready_and_reports_full_after_ready() {
    let queue = FrameQueue::new();
    for i in 0..(QUEUE_CAPACITY + 5) {
        let outcome = queue.push(Frame {
            pcm: vec![i as u8; 2],
            protected: false,
        });
        assert_eq!(outcome, FeedOutcome::Sent);
    }
    queue.mark_ready();
    assert_eq!(
        queue.push(Frame {
            pcm: vec![0, 0],
            protected: false,
        }),
        FeedOutcome::Full
    );
    queue.close();
    assert_eq!(
        queue.push(Frame {
            pcm: vec![0, 0],
            protected: false,
        }),
        FeedOutcome::Closed
    );
}

#[tokio::test]
async fn endpoint_captures_quiet_speech_and_endpoints_cleanly() {
    let mut endpoint = Endpoint::default();
    let mut sink = Vec::new();
    let quiet_speech: Vec<u8> = (0..320)
        .flat_map(|i| {
            let phase = (i as f32) * std::f32::consts::TAU / 32.0;
            ((phase.sin() * 450.0) as i16).to_le_bytes()
        })
        .collect();
    let silence = vec![0u8; 640];
    // A few silent frames stay buffered in pre-roll without writing.
    for _ in 0..3 {
        let ended = endpoint
            .push(
                &mut sink,
                Frame {
                    pcm: silence.clone(),
                    protected: false,
                },
                "",
            )
            .await
            .unwrap();
        assert!(!ended);
    }
    assert!(sink.is_empty());
    // Quiet conversational speech wakes the endpoint immediately.
    let ended = endpoint
        .push(
            &mut sink,
            Frame {
                pcm: quiet_speech,
                protected: false,
            },
            "",
        )
        .await
        .unwrap();
    assert!(!ended);
    assert!(!sink.is_empty());
    // 520 ms (26 frames of 20 ms) of silence finishes the utterance.
    let mut ended = false;
    for _ in 0..26 {
        ended = endpoint
            .push(
                &mut sink,
                Frame {
                    pcm: silence.clone(),
                    protected: false,
                },
                "",
            )
            .await
            .unwrap();
    }
    assert!(ended);
}
