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
    // "Draw a picture of", a breath, "a cat" was cut in two.
    assert!(trailing_ms("Draw a picture of") > 1000);
    assert_eq!(trailing_ms("Stop!"), 220);
}

#[tokio::test]
async fn frames_round_trip_for_all_protocol_kinds_over_unix_stream() {
    let (mut server, mut client) = UnixStream::pair().expect("pair");
    let mut buf = FrameBuf::default();
    let cases = [
        (b'H', "12345"),
        (b'R', "qnn"),
        (b'V', "1 200 160"),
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
        write_frame(&mut peer, b'V', "1 400 300").await;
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
            guard: Guard::None,
        });
        assert_eq!(outcome, FeedOutcome::Sent);
    }
    queue.mark_ready();
    assert_eq!(
        queue.push(Frame {
            pcm: vec![0, 0],
            guard: Guard::None,
        }),
        FeedOutcome::Full
    );
    queue.close();
    assert_eq!(
        queue.push(Frame {
            pcm: vec![0, 0],
            guard: Guard::None,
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
                    guard: Guard::None,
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
                guard: Guard::None,
            },
            "",
        )
        .await
        .unwrap();
    assert!(!ended);
    assert!(!sink.is_empty());
    // 600 ms (30 frames of 20 ms) of silence finish the utterance.
    let mut ended = false;
    for _ in 0..30 {
        ended = endpoint
            .push(
                &mut sink,
                Frame {
                    pcm: silence.clone(),
                    guard: Guard::None,
                },
                "",
            )
            .await
            .unwrap();
    }
    assert!(ended);
}

/// 20 ms of a tone, as loud as a television in the room.
fn loud() -> Frame {
    let sample = |i: usize| (((i as f32) * 0.4).sin() * 3000.0) as i16;
    Frame {
        pcm: (0..320).flat_map(|i| sample(i).to_le_bytes()).collect(),
        guard: Guard::None,
    }
}

#[tokio::test]
async fn loud_noise_is_forgotten_and_a_voice_after_it_is_not_cut() {
    let mut endpoint = Endpoint::default();
    let mut sink = Vec::new();
    for _ in 0..20 {
        assert!(!endpoint.push(&mut sink, loud(), "").await.unwrap());
    }
    endpoint.heard = Heard::parse("0 820 0").unwrap();
    assert!(endpoint.push(&mut sink, loud(), "").await.unwrap());
    assert!(sink.ends_with(&FORGET.to_le_bytes()));
    assert_eq!(endpoint.sent, 0);

    // The first sounds of the next utterance are sent again.
    sink.clear();
    assert!(!endpoint.push(&mut sink, loud(), "").await.unwrap());
    assert_eq!(sink.len(), PRE_ROLL_FRAMES * (4 + 640));
}

/// With music in the room, loudness alone never ended an utterance.
#[tokio::test]
async fn an_utterance_ends_when_the_voice_does_even_in_noise() {
    let mut endpoint = Endpoint::default();
    let mut sink = Vec::new();
    assert!(!endpoint.push(&mut sink, loud(), "").await.unwrap());
    let mut frames = 0;
    loop {
        frames += 1;
        assert!(frames < 100, "it has to end");
        let total = endpoint.sent / BYTES_PER_MS;
        endpoint.heard = Heard {
            voice: frames <= 30,
            total,
            spoken: total.min(600),
        };
        if endpoint.push(&mut sink, loud(), "").await.unwrap() {
            break;
        }
    }
    assert_eq!(frames, 30 + 30, "600 ms after the last word");
    assert!(sink.ends_with(&[0; 4]));
}

/// While the engine starts, its detector knows nothing yet. Then only loudness counts.
#[tokio::test]
async fn words_from_before_the_engine_was_ready_are_kept() {
    let mut endpoint = Endpoint::default();
    let mut sink = Vec::new();
    for _ in 0..150 {
        assert!(!endpoint.push(&mut sink, loud(), "").await.unwrap());
    }
}

#[tokio::test]
async fn only_a_voice_becomes_text() {
    let (mut engine, mut peer, _err) = pair_engine();
    let frames = FrameQueue::new();
    frames.mark_ready();
    let (output, mut events) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let tx = Reporter {
        run_id: 1,
        output,
        cancel: cancel.clone(),
        ears: speaker::Ears::default(),
    };
    let silent = || Frame {
        pcm: vec![0; 640],
        guard: Guard::None,
    };
    let queue = Arc::clone(&frames);
    let server = tokio::spawn(async move {
        for (spoken, text) in [(40, "the the"), (900, "open youtube")] {
            for frame in (0..10).map(|_| loud()).chain((0..34).map(|_| silent())) {
                queue.push(frame);
            }
            while peer.read_u32_le().await.expect("a length") != 0 {
                let mut pcm = [0; 640];
                peer.read_exact(&mut pcm).await.expect("a frame");
            }
            write_frame(&mut peer, b'V', &format!("0 1000 {spoken}")).await;
            write_frame(&mut peer, b'F', text).await;
        }
        peer
    });
    let mut texts = Vec::new();
    let listen = live(&mut engine, &frames, &tx, &cancel);
    let collect = async {
        while texts.len() < 2 {
            let Some(Event::Scoped { event, .. }) = events.recv().await else {
                break;
            };
            if let Event::SpeechText { text, done, .. } = *event {
                assert!(done);
                texts.push(text);
            }
        }
    };
    tokio::select! {
        ended = listen => panic!("it stopped: {:?}", ended.err()),
        () = collect => {}
    }
    assert_eq!(texts, ["", "open youtube"]);
    server.await.expect("the engine's side");
}

/// The button ends a sentence in the middle, and its words still come.
#[tokio::test]
async fn the_last_words_come_before_the_end() {
    let (mut engine, mut peer, _err) = pair_engine();
    let frames = FrameQueue::new();
    frames.mark_ready();
    for _ in 0..10 {
        frames.push(loud());
    }
    frames.finish();
    let (output, mut events) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let tx = Reporter {
        run_id: 1,
        output,
        cancel: cancel.clone(),
        ears: speaker::Ears::default(),
    };
    let server = tokio::spawn(async move {
        while peer.read_u32_le().await.expect("a length") != 0 {
            peer.read_exact(&mut [0; 640]).await.expect("a frame");
        }
        write_frame(&mut peer, b'V', "1 200 190").await;
        write_frame(&mut peer, b'F', "save the game and").await;
        peer
    });
    let mut said = String::new();
    let listen = live(&mut engine, &frames, &tx, &cancel);
    let collect = async {
        while let Some(Event::Scoped { event, .. }) = events.recv().await {
            match *event {
                Event::SpeechText { text, done, .. } if done => said = text,
                Event::SpeechOver { .. } => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        ended = listen => panic!("it stopped: {:?}", ended.err()),
        () = collect => {}
    }
    assert_eq!(said, "save the game and");
    server.await.expect("the engine's side");
}

/// One row of the engine about who is speaking. Everybody has a direction.
fn row(ms: usize, person: usize) -> String {
    let numbers = (0..192).map(|i| if i % 5 == person { " 1.0" } else { " 0.05" });
    format!("{ms}{}", numbers.collect::<String>())
}

/// "Only my voice": a stranger's words are neither shown nor acted on, the owner's are,
/// and everybody may say stop.
#[tokio::test]
async fn a_stranger_is_not_heard() {
    let dir = tempfile::tempdir().expect("a folder");
    std::fs::create_dir_all(packs::speaker_directory(dir.path())).expect("a folder");
    let mut lessons = speaker::Lessons::default();
    for text in speaker::LESSONS {
        lessons.hear(dir.path(), text, Sample::parse(&row(3000, 1)));
    }
    let owner = speaker::Voice::load(dir.path()).expect("taught");
    let ears = Ears::default();
    ears.set(speaker::Listen::Only(owner));

    let (mut engine, mut peer, _err) = pair_engine();
    let frames = FrameQueue::new();
    frames.mark_ready();
    let (output, mut events) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let tx = Reporter {
        run_id: 1,
        output,
        cancel: cancel.clone(),
        ears,
    };
    let silent = || Frame {
        pcm: vec![0; 640],
        guard: Guard::None,
    };
    let queue = Arc::clone(&frames);
    let server = tokio::spawn(async move {
        for (person, words) in [(3, "open maps"), (1, "open youtube"), (3, "stop")] {
            for frame in (0..10).map(|_| loud()).chain((0..34).map(|_| silent())) {
                queue.push(frame);
            }
            // Words may arrive before the engine knows who says them.
            let mut pcm = [0; 640];
            assert_ne!(peer.read_u32_le().await.expect("a length"), 0);
            peer.read_exact(&mut pcm).await.expect("a frame");
            write_frame(&mut peer, b'V', "1 1000 900").await;
            write_frame(&mut peer, b'P', words).await;
            write_frame(&mut peer, b'S', &row(1000, person)).await;
            while peer.read_u32_le().await.expect("a length") != 0 {
                peer.read_exact(&mut pcm).await.expect("a frame");
            }
            write_frame(&mut peer, b'V', "0 1600 1500").await;
            write_frame(&mut peer, b'F', words).await;
        }
        peer
    });
    let mut texts = Vec::new();
    let listen = live(&mut engine, &frames, &tx, &cancel);
    let collect = async {
        while texts.iter().filter(|(_, done)| *done).count() < 3 {
            let Some(Event::Scoped { event, .. }) = events.recv().await else {
                break;
            };
            if let Event::SpeechText { text, done, .. } = *event {
                texts.push((text, done));
            }
        }
    };
    tokio::select! {
        ended = listen => panic!("it stopped: {:?}", ended.err()),
        () = collect => {}
    }
    let whole = texts.iter().filter(|(_, done)| *done);
    let whole: Vec<&str> = whole.map(|(text, _)| text.as_str()).collect();
    assert_eq!(whole, ["", "open youtube", "stop"]);
    assert!(!texts.iter().any(|(text, _)| text == "open maps"));
    server.await.expect("the engine's side");
}
