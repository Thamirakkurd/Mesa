use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::session::assistant_ops::{AssistantActor, StartRefusal};

#[test]
fn disclosure_gate_names_the_missing_vendor() {
    let mut actor = AssistantActor::default();
    actor.settings.disclosure_accepted = true;
    let refusal = actor
        .check_disclosure(mesa_proto::AssistantBackendKind::GeminiLiveDuplex1, "")
        .expect_err("gated");
    assert_eq!(
        refusal,
        StartRefusal::ProviderNotDisclosed("google".to_owned())
    );
    assert!(refusal.message().contains("google"));
}

/// A session over a recording transport and a fake rish runner.
fn live_rig() -> (
    crate::session::Session,
    Arc<crate::transport::RecordingTransport>,
    tempfile::TempDir,
) {
    use std::sync::mpsc as std_mpsc;

    let dir = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(crate::transport::RecordingTransport::new());
    let shared = Arc::new(crate::shared::Shared::new(
        transport.clone(),
        dir.path().to_path_buf(),
    ));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(64);
    let session = crate::session::Session::new(shared, writer_tx, outbound_tx);
    (session, transport, dir)
}

/// Like [`live_rig`], but handing back the outbound daemon-frame channel.
fn live_rig_with_outbound() -> (
    crate::session::Session,
    tokio::sync::mpsc::Receiver<Vec<u8>>,
    tempfile::TempDir,
) {
    use std::sync::mpsc as std_mpsc;

    let dir = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(crate::transport::RecordingTransport::new());
    let shared = Arc::new(crate::shared::Shared::new(
        transport,
        dir.path().to_path_buf(),
    ));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, outbound_rx) = tokio::sync::mpsc::channel(256);
    let session = crate::session::Session::new(shared, writer_tx, outbound_tx);
    (session, outbound_rx, dir)
}

/// Bounded wait used by every fixture assertion: a missing frame fails the
/// test with the expected description instead of hanging it.
const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
const WAIT_STEP: std::time::Duration = std::time::Duration::from_millis(10);

/// Reusable Assistant fixture: a real Session over a real temporary
/// SQLite writer, a recording transport and the decoded frame stream.
///
/// [`live_rig`] drops the writer receiver, so nothing it does is durable
/// and every `conv` command is lost. This fixture keeps
/// [`crate::writer::spawn_writer`] alive on a temporary database, feeds
/// real serialized [`mesa_proto::ClientBody`] commands through
/// [`crate::session::Session::on_inbound`], and decodes what the actor
/// emits with [`mesa_proto::decode_daemon_frame`].
struct AssistantRig {
    session: crate::session::Session,
    transport: Arc<crate::transport::RecordingTransport>,
    /// Frames the actor emitted, in order, before decoding.
    outbound: tokio::sync::mpsc::Receiver<Vec<u8>>,
    /// Raw frames already drained from `outbound`.
    seen: Vec<Vec<u8>>,
    writer_tx: std::sync::mpsc::Sender<crate::writer::WriterCmd>,
    writer: Option<std::thread::JoinHandle<()>>,
    _dir: tempfile::TempDir,
    /// Client epoch the fixture's frames are stamped with.
    epoch: u64,
    seq: u64,
}

impl AssistantRig {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("assistant.sqlite3");
        let store = mesa_core::SqliteStore::open(&db_path).expect("assistant store");
        let (writer_tx, writer) =
            crate::writer::spawn_writer(store, db_path).expect("writer thread");
        let transport = Arc::new(crate::transport::RecordingTransport::new());
        let shared = Arc::new(crate::shared::Shared::new(
            transport.clone(),
            dir.path().to_path_buf(),
        ));
        // The pump normally mints the epoch on attach; the fixture is its
        // own client, so it does that here and fences every command.
        let epoch = shared.bump_epoch();
        let (outbound_tx, outbound) = tokio::sync::mpsc::channel(256);
        let session = crate::session::Session::new(shared, writer_tx.clone(), outbound_tx);
        Self {
            session,
            transport,
            outbound,
            seen: Vec::new(),
            writer_tx,
            writer: Some(writer),
            _dir: dir,
            epoch,
            seq: 0,
        }
    }

    /// Deliver one real client command, exactly as the pump would.
    async fn send(&mut self, body: mesa_proto::ClientBody) {
        self.seq += 1;
        let frame = mesa_proto::ClientFrame {
            client_epoch: self.epoch,
            seq: self.seq,
            body,
        };
        let bytes = mesa_proto::encode_client_frame(&frame).expect("encode client frame");
        self.session.on_inbound(bytes).await;
    }

    /// Move every pending frame into `seen`.
    fn drain(&mut self) {
        while let Ok(bytes) = self.outbound.try_recv() {
            self.seen.push(bytes);
        }
    }

    /// Every emitted daemon frame, decoded from its real bytes.
    fn frames(&mut self) -> Vec<mesa_proto::DaemonFrame> {
        self.drain();
        self.seen
            .iter()
            .filter_map(|bytes| mesa_proto::decode_daemon_frame(bytes).ok())
            .collect()
    }

    /// Every emitted daemon body, in order.
    fn bodies(&mut self) -> Vec<mesa_proto::DaemonBody> {
        self.frames().into_iter().map(|frame| frame.body).collect()
    }

    /// Host requests the transport received: `(kind, payload)`.
    fn host_requests(&self) -> Vec<(String, String)> {
        self.transport.host_requests()
    }

    /// Wait for the first body matching `predicate`, or `None` when the
    /// bounded limit expires: a failed wait can never hang the test.
    async fn try_wait_for_body(
        &mut self,
        limit: std::time::Duration,
        mut predicate: impl FnMut(&mesa_proto::DaemonBody) -> bool,
    ) -> Option<mesa_proto::DaemonBody> {
        let started = std::time::Instant::now();
        loop {
            if let Some(body) = self.bodies().into_iter().find(|body| predicate(body)) {
                return Some(body);
            }
            if started.elapsed() >= limit {
                return None;
            }
            tokio::time::sleep(WAIT_STEP).await;
        }
    }

    /// [`Self::try_wait_for_body`] with the fixture's standard limit.
    async fn wait_for_body(
        &mut self,
        what: &str,
        predicate: impl FnMut(&mesa_proto::DaemonBody) -> bool,
    ) -> mesa_proto::DaemonBody {
        self.try_wait_for_body(WAIT_LIMIT, predicate)
            .await
            .unwrap_or_else(|| panic!("timed out waiting for {what}"))
    }

    /// Wait for the first host request of `kind`, or `None` on timeout.
    async fn try_wait_for_host_request(
        &self,
        kind: &str,
        limit: std::time::Duration,
    ) -> Option<(String, String)> {
        let started = std::time::Instant::now();
        loop {
            if let Some(request) = self
                .host_requests()
                .into_iter()
                .find(|(received, _)| received == kind)
            {
                return Some(request);
            }
            if started.elapsed() >= limit {
                return None;
            }
            tokio::time::sleep(WAIT_STEP).await;
        }
    }

    /// Stop the writer and join it: no thread outlives the test.
    fn shutdown(&mut self) {
        let _ = self.writer_tx.send(crate::writer::WriterCmd::Shutdown);
        if let Some(handle) = self.writer.take() {
            handle.join().expect("the writer thread exits");
        }
    }
}

impl Drop for AssistantRig {
    fn drop(&mut self) {
        let _ = self.writer_tx.send(crate::writer::WriterCmd::Shutdown);
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
    }
}

/// A real command produces real daemon frames with the rig's epoch and
/// monotonic sequence numbers, plus an inspectable dock request.
#[tokio::test]
async fn the_fixture_observes_real_frames_and_host_requests() {
    let mut rig = AssistantRig::new();
    rig.session.assistant.settings.disclosure_accepted = true;
    rig.session.assistant.settings.provider_id = "local-gguf".to_owned();
    rig.session.assistant.settings.model_id = "qwen2.5-3b.gguf".to_owned();
    rig.send(mesa_proto::ClientBody::StartAssistant {
        mode: mesa_proto::AssistantMode::Guide,
        backend: mesa_proto::AssistantBackendKind::Planner,
        prompt: String::new(),
    })
    .await;
    rig.wait_for_body("an AssistantStatus frame", |body| {
        matches!(body, mesa_proto::DaemonBody::AssistantStatus(_))
    })
    .await;
    let frames = rig.frames();
    assert!(
        frames.iter().all(|frame| frame.client_epoch == rig.epoch),
        "every frame carries the client epoch"
    );
    assert!(
        frames.windows(2).all(|pair| pair[0].seq < pair[1].seq),
        "sequence numbers are monotonic"
    );
    assert!(
        rig.try_wait_for_host_request("assistant_dock_show", WAIT_LIMIT)
            .await
            .is_some(),
        "the dock request is inspectable: {:?}",
        rig.host_requests()
    );
    rig.shutdown();
}

/// The fixture's writer is a real SQLite thread: settings written through
/// the actor survive a reload from the database.
#[tokio::test]
async fn the_fixture_persists_settings_through_the_real_writer() {
    let mut rig = AssistantRig::new();
    let settings = mesa_proto::AssistantSettings {
        spoken_replies: true,
        provider_id: "local-gguf".to_owned(),
        ..mesa_proto::AssistantSettings::default()
    };
    rig.send(mesa_proto::ClientBody::SetAssistantSettings(settings))
        .await;
    rig.wait_for_body("the assistant_settings AppPatch", |body| {
        matches!(
            body,
            mesa_proto::DaemonBody::AppPatch(mesa_proto::AppPatch::SettingChanged {
                key,
                ..
            }) if key == "assistant_settings"
        )
    })
    .await;
    // Forget the cached copy, then read it back the way a cold start does.
    rig.session.assistant.settings = mesa_proto::AssistantSettings::default();
    rig.session.load_assistant_settings().await;
    assert!(
        rig.session.assistant.settings.spoken_replies,
        "the writer thread persisted the settings"
    );
    assert_eq!(rig.session.assistant.settings.provider_id, "local-gguf");
    rig.shutdown();
}

/// A command with no active run still yields a real status frame carrying
/// the error, and the matching host request.
#[tokio::test]
async fn a_command_without_a_run_reports_a_real_frame() {
    let mut rig = AssistantRig::new();
    rig.send(mesa_proto::ClientBody::AssistantSendText {
        text: "open Settings".to_owned(),
    })
    .await;
    let status = rig
        .wait_for_body("the refusal status", |body| {
            matches!(
                body,
                mesa_proto::DaemonBody::AssistantStatus(status)
                    if status.error.contains("not running")
            )
        })
        .await;
    assert!(matches!(status, mesa_proto::DaemonBody::AssistantStatus(_)));
    assert!(rig
        .host_requests()
        .iter()
        .any(|(kind, _)| kind == "assistant_status"));
    rig.shutdown();
}

/// A wait for something that never arrives returns in bounded time.
#[tokio::test]
async fn a_failed_wait_times_out_instead_of_hanging() {
    let mut rig = AssistantRig::new();
    let started = std::time::Instant::now();
    let missed = rig
        .try_wait_for_body(std::time::Duration::from_millis(50), |_| false)
        .await;
    assert!(missed.is_none());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "the bounded wait gave up promptly"
    );
    rig.shutdown();
}

#[tokio::test]
async fn a_live_start_without_a_key_is_refused_before_anything_starts() {
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, transport, _dir) = live_rig();
    session.assistant.settings.disclosure_accepted = true;
    session.assistant.settings.disclosed_providers = vec!["google".to_owned()];
    // No key is configured in this rig.
    session
        .start_assistant(
            AssistantMode::Act,
            AssistantBackendKind::GeminiLive1,
            "hi".to_owned(),
        )
        .await;
    let requests = transport.host_requests();
    assert!(
        !requests
            .iter()
            .any(|(kind, _)| kind == "assistant_audio_start"),
        "the microphone must not open for a refused start: {requests:?}"
    );
    assert!(!session.assistant.is_running());
    assert!(session.assistant.capture_cancel.is_none());
    assert!(session.assistant.live.is_none());
    assert!(session.assistant.status.error.contains("Gemini"));
}

#[tokio::test]
async fn a_live_start_without_disclosure_is_refused() {
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, transport, _dir) = live_rig();
    session.assistant.settings.disclosure_accepted = false;
    session
        .start_assistant(
            AssistantMode::Act,
            AssistantBackendKind::OpenAiRealtime,
            "hi".to_owned(),
        )
        .await;
    let requests = transport.host_requests();
    assert!(!requests
        .iter()
        .any(|(kind, _)| kind == "assistant_audio_start"));
    assert!(!session.assistant.is_running());
}

#[tokio::test]
async fn sending_a_task_announces_thinking_and_echoes_it() {
    use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut task_rx = session
        .assistant
        .attach_task_channel()
        .expect("run task channel");
    session.assistant.settings.mode = AssistantMode::Act;
    session.assistant.settings.backend = AssistantBackendKind::Planner;

    session.send_assistant_text("open YouTube".to_owned()).await;
    let bodies = drain_bodies(&mut outbound);

    // The user's line is echoed so it shows up in Recent.
    assert!(
        bodies.iter().any(|body| matches!(
            body,
            DaemonBody::AssistantTranscript { role, text, .. }
                if role == "user" && text == "open YouTube"
        )),
        "the task must be echoed: {bodies:?}"
    );
    // The dock leaves Listening immediately.
    assert_eq!(session.assistant.status.label, "Thinking");
    assert!(session.assistant.status.running);
    assert!(bodies.iter().any(|body| matches!(
        body,
        DaemonBody::AssistantStatus(status) if status.label == "Thinking"
    )));
    // The text reaches this run's isolated task channel.
    assert_eq!(task_rx.try_recv().ok().as_deref(), Some("open YouTube"));
}

#[tokio::test]
async fn speech_test_is_exclusive_and_a_cancelled_result_cannot_enable_npu() {
    use crate::assistant::{packs, AssistantWorkerEvent};
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    for npu in [false, true] {
        let dir = packs::directory(session.shared.data_dir(), npu);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ready"), b"160ms").unwrap();
    }
    session.assistant.npu_paused = true;
    session.assistant.speech_pool.seed_for_test("qnn");
    assert!(session.assistant.speech_pool.is_warm());
    session.test_assistant_npu(false).await;
    assert!(!session.assistant.speech_pool.is_warm());
    assert!(session.assistant.speech_test.is_some());
    session.change_speech_pack(true, true).await;
    assert!(!session.assistant.speech_busy);
    session
        .start_assistant(
            AssistantMode::Act,
            AssistantBackendKind::Planner,
            String::new(),
        )
        .await;
    assert!(!session.assistant.is_running());
    session.test_assistant_npu(true).await;
    let success = || AssistantWorkerEvent::SpeechTest {
        results: Some((Ok("warm".into()), Ok("warm".into()))),
    };
    session.on_assistant_worker_event(success()).await;
    assert!(session.assistant.speech_test.is_none());
    assert!(session.assistant.npu_paused);
    session.test_assistant_npu(false).await;
    session.on_assistant_worker_event(success()).await;
    assert!(!session.assistant.npu_paused);
}

#[tokio::test]
async fn npu_failure_survives_cpu_start_and_a_fresh_assistant_run() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let run_id = session.assistant.active_run_id();
    session
        .on_assistant_worker_event(AssistantWorkerEvent::NpuFailed {
            run_id,
            reason: "QNN deviceCreate · code 14001".into(),
            started: false,
        })
        .await;
    session
        .on_assistant_worker_event(AssistantWorkerEvent::SpeechStatus {
            run_id,
            text: "English · CPU".into(),
        })
        .await;
    assert!(session.assistant.speech_report.contains("14001"));
    assert_eq!(session.assistant.speech_note, "English · CPU");
    session.stop_assistant().await;
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    assert!(session.assistant.npu_paused);
    session.test_assistant_npu(false).await;
    assert!(session.assistant.speech_test.is_none());
}

#[tokio::test]
async fn voice_controls_do_not_replay_or_submit_unfinished_speech() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut tasks = session.assistant.attach_task_channel().unwrap();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.voice_continuous = true;
    let run_id = session.assistant.active_run_id();
    let heard = |text: &str, done| AssistantWorkerEvent::SpeechText {
        run_id,
        text: text.into(),
        done,
        over: false,
    };
    session
        .on_assistant_worker_event(heard("Open", false))
        .await;
    assert!(tasks.try_recv().is_err());
    session
        .on_assistant_worker_event(heard("Open Maps.", true))
        .await;
    let first = tasks.try_recv().unwrap();
    session
        .on_assistant_worker_event(heard("Wait.", true))
        .await;
    assert!(session.assistant.is_recording());
    assert!(*session
        .assistant
        .active_run
        .as_ref()
        .unwrap()
        .playback
        .paused
        .borrow());
    let ring = session.assistant.active_ring().unwrap();
    assert!(ring.is_held().is_some());
    session
        .on_assistant_worker_event(heard("Continue.", true))
        .await;
    assert!(!first.1.is_cancelled());
    assert_eq!(session.assistant.status.label, "Thinking");
    assert!(tasks.try_recv().is_err());
    assert!(ring.is_held().is_none());
    session
        .on_assistant_worker_event(heard("Wait.", true))
        .await;
    assert!(ring.is_held().is_some());
    session
        .on_assistant_worker_event(heard("No, open Music.", true))
        .await;
    assert!(first.1.is_cancelled());
    assert!(ring.is_held().is_none());
    let replacement = tasks.try_recv().unwrap();
    assert!(
        replacement.0.contains("open Music."),
        "replacement must carry the redirected instruction: {}",
        replacement.0
    );
    assert!(!replacement.1.is_cancelled());
    assert!(tasks.try_recv().is_err());
}

/// "Okay, stop here" ends what Mesa is doing. It is no new task, and Mesa stays.
#[tokio::test]
async fn stop_here_and_pause_are_no_tasks() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut tasks = session.assistant.attach_task_channel().unwrap();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.voice_continuous = true;
    let run_id = session.assistant.active_run_id();
    let heard = |text: &str| AssistantWorkerEvent::SpeechText {
        run_id,
        text: text.into(),
        done: true,
        over: false,
    };
    let paused = |session: &crate::session::Session| {
        let run = session.assistant.active_run.as_ref().expect("a run");
        let paused = *run.playback.paused.borrow();
        paused
    };
    for stop in ["Okay, stop here.", "Stop."] {
        session
            .on_assistant_worker_event(heard("Scroll down"))
            .await;
        let task = tasks.try_recv().expect("a task");
        session.on_assistant_worker_event(heard(stop)).await;
        assert!(task.1.is_cancelled(), "{stop}");
        assert!(tasks.try_recv().is_err(), "{stop} is no task");
        assert!(session.assistant.is_running(), "{stop}: Mesa stays");
        assert_eq!(session.assistant.status.label, "Listening", "{stop}");
    }
    // Nothing is running, so there is nothing to stop.
    session
        .on_assistant_worker_event(heard("Okay, stop here"))
        .await;
    assert!(tasks.try_recv().is_err() && session.assistant.is_running());

    session
        .on_assistant_worker_event(heard("Scroll down"))
        .await;
    let task = tasks.try_recv().expect("a task");
    session
        .on_assistant_worker_event(heard("I told you to pause"))
        .await;
    assert!(paused(&session) && !task.1.is_cancelled());
    // This may be meant for somebody else in the room.
    session
        .on_assistant_worker_event(heard("Dinner is almost ready"))
        .await;
    assert!(paused(&session) && tasks.try_recv().is_err());
    session
        .on_assistant_worker_event(heard("Scroll up again"))
        .await;
    assert!(!paused(&session) && task.1.is_cancelled());
    let next = tasks.try_recv().expect("the new task");
    assert_eq!(&*next, "Scroll up again");
    assert!(!next.1.is_cancelled());

    session.assistant.transition(
        crate::session::assistant_ops::AssistantLifecycleState::Listening,
        None,
        None,
    );
    session.on_assistant_worker_event(heard("Stop")).await;
    assert!(
        !session.assistant.is_running(),
        "a second stop turns it off"
    );
}

/// "Open YouTube and search for cats and share the first one": every command starts as
/// soon as it is complete, not when the sentence is.
#[tokio::test]
async fn commands_start_while_the_sentence_is_still_spoken() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut tasks = session.assistant.attach_task_channel().unwrap();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.settings.mode = AssistantMode::Act;
    session.assistant.voice_continuous = true;
    let run_id = session.assistant.active_run_id();
    let heard = |text: &str, done| AssistantWorkerEvent::SpeechText {
        run_id,
        text: text.into(),
        done,
        over: false,
    };
    for text in ["Open YouTube", "Open YouTube and search"] {
        session.on_assistant_worker_event(heard(text, false)).await;
        assert!(tasks.try_recv().is_err(), "{text}");
    }
    let text = "Open YouTube and search for cats";
    session.on_assistant_worker_event(heard(text, false)).await;
    let first = tasks.try_recv().expect("the app opens now");
    assert_eq!(&*first, "Open YouTube");
    let part = first.2.expect("it is part of a sentence");
    assert!(!part.last);
    let text = "Open YouTube and search for cats and share the first";
    session.on_assistant_worker_event(heard(text, false)).await;
    let second = tasks.try_recv().expect("the search starts now");
    assert_eq!(&*second, "search for cats");
    assert!(!first.1.is_cancelled(), "one does not replace the other");
    let text = "Open YouTube and search for cats and share the first one.";
    session.on_assistant_worker_event(heard(text, true)).await;
    let third = tasks.try_recv().expect("the rest");
    assert_eq!(&*third, "share the first one");
    let last = third.2.expect("the same sentence");
    assert!(last.last && !last.sentence.failed());
    part.sentence.fail();
    assert!(last.sentence.failed(), "they stand and fall together");

    // After a pause, "and" goes on with it. A new wish replaces it.
    session
        .on_assistant_worker_event(heard("And like it.", true))
        .await;
    assert_eq!(&*tasks.try_recv().expect("it goes on"), "like it.");
    assert!(!third.1.is_cancelled());
    session
        .on_assistant_worker_event(heard("Open Maps.", true))
        .await;
    assert!(third.1.is_cancelled());
    assert!(tasks.try_recv().is_ok());
}

#[tokio::test]
async fn cpu_is_default_on_cold_start_without_npu_stall() {
    let (session, _outbound, _dir) = live_rig_with_outbound();
    assert!(
        session.assistant.npu_paused,
        "CPU Nemotron must be default until a benchmark proves NPU is faster"
    );
}

#[tokio::test]
async fn live_barge_in_interrupts_active_thinking_task_without_prefix() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut tasks = session.assistant.attach_task_channel().unwrap();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.voice_continuous = true;
    let run_id = session.assistant.active_run_id();
    let heard = |text: &str, done| AssistantWorkerEvent::SpeechText {
        run_id,
        text: text.into(),
        done,
        over: false,
    };
    session
        .on_assistant_worker_event(heard("Open YouTube", true))
        .await;
    let first = tasks.try_recv().unwrap();
    assert_eq!(session.assistant.status.label, "Thinking");
    assert!(!first.1.is_cancelled());
    // Speaking a brand-new task while Thinking immediately cancels the active turn.
    session
        .on_assistant_worker_event(heard("Open Settings", true))
        .await;
    assert!(
        first.1.is_cancelled(),
        "live barge-in must cancel the in-flight task without needing 'actually'"
    );
    let pivoted = tasks.try_recv().unwrap();
    assert!(pivoted.0.contains("Open YouTube"));
    assert!(pivoted.0.contains("Open Settings"));
    assert!(!pivoted.1.is_cancelled());
}

#[tokio::test]
async fn sending_a_task_while_stopped_explains_instead_of_dropping_it() {
    use mesa_proto::DaemonBody;

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    session.send_assistant_text("open YouTube".to_owned()).await;
    let bodies = drain_bodies(&mut outbound);
    assert!(bodies.iter().any(|body| matches!(
        body,
        DaemonBody::Notice(notice) if !notice.ok && notice.scope == "assistant"
    )));
    assert_eq!(session.assistant.status.error, "Assistant is not running");
}

/// Drain everything a session emitted, decoded back into daemon bodies.
fn drain_bodies(
    outbound: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
) -> Vec<mesa_proto::DaemonBody> {
    let mut bodies = Vec::new();
    while let Ok(bytes) = outbound.try_recv() {
        if let Ok(frame) = mesa_proto::decode_daemon_frame(&bytes) {
            bodies.push(frame.body);
        }
    }
    bodies
}

#[tokio::test]
async fn accepting_disclosure_broadcasts_the_updated_settings() {
    use mesa_proto::{AppPatch, AssistantBackendKind, DaemonBody};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    session.assistant.settings.backend = AssistantBackendKind::OpenAiRealtime;

    session
        .accept_assistant_disclosure(vec!["openai".to_owned()])
        .await;
    let bodies = drain_bodies(&mut outbound);

    // The actor's cached settings are the source of truth from now on.
    assert!(session.assistant.settings.disclosure_accepted);
    assert_eq!(session.assistant.settings.disclosed_providers, ["openai"]);

    let patched = bodies
        .iter()
        .find_map(|body| match body {
            DaemonBody::AppPatch(AppPatch::SettingChanged { key, value_json })
                if key == "assistant_settings" =>
            {
                serde_json::from_str::<mesa_proto::AssistantSettings>(value_json).ok()
            }
            _ => None,
        })
        .expect("an assistant_settings AppPatch is broadcast");
    assert!(patched.disclosure_accepted);
    assert_eq!(patched.disclosed_providers, ["openai"]);

    let snapshot_settings = bodies
        .iter()
        .find_map(|body| match body {
            DaemonBody::AppSnapshot(snapshot) => Some(snapshot.assistant_settings.clone()),
            _ => None,
        })
        .expect("an AppSnapshot follows");
    assert!(
        snapshot_settings.disclosure_accepted,
        "the snapshot must carry the accepted disclosure, not the default"
    );
    assert_eq!(snapshot_settings.disclosed_providers, ["openai"]);
}

#[tokio::test]
async fn accepting_a_second_provider_merges_and_unlocks_start() {
    use mesa_proto::{AssistantBackendKind, AssistantSettings};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session.assistant.settings = AssistantSettings {
        backend: AssistantBackendKind::Planner,
        provider_id: "opencode".to_owned(),
        disclosure_accepted: false,
        ..AssistantSettings::default()
    };
    session
        .accept_assistant_disclosure(vec!["opencode".to_owned()])
        .await;
    // Switching to the CLI harness must not revoke the earlier consent.
    session.assistant.settings.provider_id = "cli-agy".to_owned();
    session
        .accept_assistant_disclosure(vec!["cli-agy".to_owned()])
        .await;

    assert_eq!(
        session.assistant.settings.disclosed_providers,
        ["opencode", "cli-agy"]
    );
    assert!(session.assistant.settings.disclosure_accepted);
    // Both picks now pass the gate the daemon uses on Start.
    for provider in ["opencode", "cli-agy"] {
        session.assistant.settings.provider_id = provider.to_owned();
        assert_eq!(
            session
                .assistant
                .check_disclosure(AssistantBackendKind::Planner, ""),
            Ok(()),
            "{provider} must be startable after its disclosure"
        );
    }
    // Accepting the same vendor twice does not duplicate it.
    session
        .accept_assistant_disclosure(vec!["cli-agy".to_owned(), "cli-agy".to_owned()])
        .await;
    assert_eq!(
        session.assistant.settings.disclosed_providers,
        ["opencode", "cli-agy"]
    );
}

#[tokio::test]
async fn setting_assistant_settings_broadcasts_without_forging_consent() {
    use mesa_proto::{AppPatch, AssistantBackendKind, AssistantSettings, DaemonBody};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    let settings = AssistantSettings {
        backend: AssistantBackendKind::OpenAiRealtime,
        disclosure_accepted: true,
        disclosed_providers: vec!["openai".to_owned()],
        ..AssistantSettings::default()
    };
    session.set_assistant_settings(settings.clone()).await;
    let bodies = drain_bodies(&mut outbound);

    assert_eq!(session.assistant.settings.backend, settings.backend);
    assert!(
        !session.assistant.settings.disclosure_accepted,
        "normal SetAssistantSettings must never forge disclosure consent"
    );
    assert!(session.assistant.settings.disclosed_providers.is_empty());

    let patched = bodies
        .iter()
        .find_map(|body| match body {
            DaemonBody::AppPatch(AppPatch::SettingChanged { key, value_json })
                if key == "assistant_settings" =>
            {
                serde_json::from_str::<mesa_proto::AssistantSettings>(value_json).ok()
            }
            _ => None,
        })
        .expect("an assistant_settings AppPatch is broadcast");
    assert!(!patched.disclosure_accepted);
    assert_eq!(patched.backend, AssistantBackendKind::OpenAiRealtime);
}

#[tokio::test]
async fn stopping_a_run_closes_the_live_session_and_the_microphone() {
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, transport, _dir) = live_rig();
    session.assistant.settings.disclosure_accepted = true;
    session.assistant.settings.disclosed_providers = vec!["google".to_owned()];
    // A live session that never connected: only its teardown matters here.
    let token = CancellationToken::new();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::GeminiLive1);
    session.assistant.capture_cancel = Some(token.clone());
    session.stop_assistant().await;
    assert!(token.is_cancelled(), "capture must stop with the run");
    assert!(session.assistant.capture_cancel.is_none());
    assert!(!session.assistant.is_running());
    assert!(
        transport
            .host_requests()
            .iter()
            .any(|(kind, _)| kind == "assistant_draw"),
        "the overlay is cleared on Stop"
    );
}

#[tokio::test]
async fn an_empty_planner_start_listens_and_accepts_follow_up_text() {
    use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    session.assistant.settings.disclosure_accepted = true;
    // The rig keys some providers; drop every key so the picked one is
    // the only possible choice and its missing key is what refuses.
    for provider_id in mesa_proto::PROVIDER_IDS {
        session.shared.set_provider_key(provider_id, "");
    }
    session.assistant.settings.provider_id = "deepseek".to_owned();
    session.assistant.settings.model_id = "deepseek-chat".to_owned();
    session.assistant.settings.disclosed_providers = vec!["deepseek".to_owned()];
    session
        .start_assistant(
            AssistantMode::Guide,
            AssistantBackendKind::Planner,
            String::new(),
        )
        .await;
    // The key is missing, so the start is refused out loud, never silently,
    // and the actor does not pretend to be running.
    assert!(!session.assistant.is_running());
    assert!(!session.assistant.status.error.is_empty());
    // ...and never silently.
    let bodies = drain_bodies(&mut outbound);
    assert!(bodies.iter().any(|body| matches!(
        body,
        DaemonBody::AssistantStatus(status) if !status.error.is_empty()
    )));
    assert!(bodies
        .iter()
        .any(|body| matches!(body, DaemonBody::Notice(notice) if !notice.ok)));
}

/// The floating assistant hears of every word and step, and its stop button ends the task
/// but not the assistant.
#[tokio::test]
async fn the_dock_shows_words_and_steps_and_can_stop_one_task() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, transport, _dir) = live_rig();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.post_assistant_task_status("Ready", "").await;
    let run_id = session.assistant.active_run_id();
    session
        .emit_assistant_transcript("user", "open youtube".to_owned(), true)
        .await;
    session
        .on_assistant_worker_event(AssistantWorkerEvent::Step {
            run_id,
            text: "Open YouTube".to_owned(),
        })
        .await;
    let task = {
        let run = session.assistant.active_run.as_ref().expect("a run");
        run.playback.epoch.clone()
    };
    session
        .on_pilot_action("assistant_cancel_task".to_owned())
        .await;
    assert!(task.is_cancelled(), "the task must stop");
    assert!(session.assistant.is_running(), "the assistant must stay");

    let said: Vec<String> = transport
        .host_requests()
        .into_iter()
        .filter(|(kind, _)| kind == "assistant_say")
        .map(|(_, line)| line)
        .collect();
    assert_eq!(
        said,
        [
            "user\t1\topen youtube",
            "step\t0\tOpen YouTube",
            "system\t1\tStopped"
        ]
    );
}

/// After a task the dock receives a structured status payload with
/// `running: true`, never the legacy `assistant_dock_status` string.
#[tokio::test]
async fn a_finished_turn_resets_the_dock_to_listening() {
    let (mut session, transport, _dir) = live_rig();
    session
        .post_assistant_task_status("Listening", "described the screen")
        .await;
    let requests = transport.host_requests();
    assert!(
        !requests
            .iter()
            .any(|(kind, _)| kind == "assistant_dock_status" || kind == "daemon_body"),
        "obsolete host requests must never be sent: {requests:?}"
    );
    let status = requests
        .iter()
        .find(|(kind, _)| kind == "assistant_status")
        .map(|(_, payload)| payload.clone())
        .expect("assistant_status is pushed");
    let json: serde_json::Value =
        serde_json::from_str(&status).expect("assistant_status is structured JSON");
    assert_eq!(
        json.get("label").and_then(|v| v.as_str()),
        Some("Listening")
    );
    assert_eq!(json.get("running").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        json.get("last_result").and_then(|v| v.as_str()),
        Some("described the screen")
    );
}

#[tokio::test]
async fn vision_routes_are_explicit_and_keep_text_models_image_free() {
    let mut rig = AssistantRig::new();
    let session = &mut rig.session;
    let text = session.screen_input("local-gguf", "text.gguf").unwrap();
    assert!(!text.direct && text.reader.is_none());

    for name in ["reader.gguf", "mmproj.gguf"] {
        let file = session.local_llm_ensure(name.into()).unwrap().request.path;
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, b"GGUF").unwrap();
    }
    session.assistant.settings.screen_model = "reader.gguf".into();
    session.assistant.settings.screen_projector = "mmproj.gguf".into();
    let vision = session.screen_input("local-gguf", "reader.gguf").unwrap();
    assert!(vision.direct && vision.local && vision.reader.is_none());
    for provider in ["local-llm", "cli-deepseek"] {
        let route = session.screen_input(provider, "text.gguf").unwrap();
        assert!(!route.direct && route.reader.is_none(), "{provider}");
    }
    for provider in ["cli-claude", "cli-agy"] {
        let route = session.screen_input(provider, "model").unwrap();
        assert!(route.direct && route.sparing && !route.local, "{provider}");
    }
    for describe_only in [true, false] {
        session.assistant.settings.describe_only = describe_only;
        let route = session.screen_input("openai", "model").unwrap();
        assert_eq!(route.direct, !describe_only);
        assert!(route.reader.is_none());
    }
    session.assistant.settings.screen_projector = "missing.gguf".into();
    assert!(session.vision_engine().is_err());
    rig.shutdown();
}

#[tokio::test]
async fn local_planner_is_ready_for_commands_before_inference_loads() {
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, transport, _dir) = live_rig();
    session.assistant.settings.disclosure_accepted = true;
    session.assistant.settings.provider_id = "local-gguf".to_owned();
    session.assistant.settings.model_id = "qwen2.5-3b.gguf".to_owned();
    session.assistant.settings.capture_source = mesa_proto::AssistantCaptureSource::Shizuku;
    session
        .start_assistant(
            AssistantMode::Guide,
            AssistantBackendKind::Planner,
            String::new(),
        )
        .await;
    assert!(
        !session.assistant.status.error.contains("API key"),
        "a local model must not need a cloud key: {}",
        session.assistant.status.error
    );
    assert!(session.assistant.is_running());
    assert_eq!(session.assistant.status.label, "Ready");
    assert!(!session.shared.local_llm().is_running());
    let requests = transport.host_requests();
    assert!(requests
        .iter()
        .any(|(kind, payload)| kind == "assistant_dock_show" && payload == "1"));
    session.stop_assistant().await;
}

#[tokio::test]
async fn a_media_projection_start_asks_the_host_for_capture() {
    use mesa_proto::{AssistantBackendKind, AssistantCaptureSource, AssistantMode};

    let (mut session, transport, _dir) = live_rig();
    session.assistant.settings.disclosure_accepted = true;
    session.assistant.settings.provider_id = "local-gguf".to_owned();
    session.assistant.settings.model_id = "qwen2.5-3b.gguf".to_owned();
    session.assistant.settings.capture_source = AssistantCaptureSource::MediaProjection;
    session
        .start_assistant(
            AssistantMode::Guide,
            AssistantBackendKind::Planner,
            String::new(),
        )
        .await;
    let requests = transport.host_requests();
    assert!(
        requests
            .iter()
            .any(|(kind, _)| kind == "assistant_capture_start"),
        "Screen Share capture must ask the host: {requests:?}"
    );
    let ring = session.assistant.active_ring().unwrap();
    assert!(ring.projection_only());
    session
        .on_pilot_action("assistant_capture_stopped".into())
        .await;
    assert!(!session.assistant.is_running());
    assert!(ring.is_held().is_some());
}

#[tokio::test]
async fn a_start_announces_status_before_doing_any_work() {
    use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    session.assistant.settings.disclosure_accepted = true;
    session.assistant.settings.provider_id = "local-gguf".to_owned();
    session
        .start_assistant(
            AssistantMode::Guide,
            AssistantBackendKind::Planner,
            String::new(),
        )
        .await;
    let bodies = drain_bodies(&mut outbound);
    let first_status = bodies
        .iter()
        .position(|body| matches!(body, DaemonBody::AssistantStatus(_)));
    assert!(
        first_status.is_some(),
        "a start always reports status: {bodies:?}"
    );
    session.stop_assistant().await;
}

#[tokio::test]
async fn stale_worker_event_after_stop_is_ignored() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    let (run_id, _cancel) = session
        .assistant
        .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
    session.stop_assistant().await;
    let _ = drain_bodies(&mut outbound);

    session
        .on_assistant_worker_event(AssistantWorkerEvent::Reply {
            run_id,
            task_id: 1,
            text: "late reply from stopped run".to_owned(),
            final_turn: true,
        })
        .await;
    assert!(!session.assistant.is_running());
    assert!(drain_bodies(&mut outbound).is_empty());
}

#[tokio::test]
async fn an_expired_prompt_clears_its_card_and_leaves_the_assistant_ready() {
    use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    let (run_id, _cancel) = session
        .assistant
        .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
    let (tx, rx) = tokio::sync::oneshot::channel();
    session
        .assistant
        .install_confirm(
            run_id,
            "expired".to_owned(),
            "tap #1".to_owned(),
            "risky".to_owned(),
            60,
            tx,
        )
        .expect("install");
    drop(rx);
    session.on_assistant_tick().await;
    assert!(session.assistant.pending_confirm.is_none());
    let bodies = drain_bodies(&mut outbound);
    assert!(bodies.iter().any(|b| matches!(
        b,
        DaemonBody::AssistantControls {
            voice_on: false,
            input_enabled: true,
            confirm_id: None,
        }
    )));
    session.stop_assistant().await;
}

#[tokio::test]
async fn renderer_reconnect_replays_recent_and_pending_confirm() {
    use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    let (run_id, _cancel) = session
        .assistant
        .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
    session
        .emit_assistant_transcript("assistant", "Hello user".to_owned(), true)
        .await;
    let (tx, _rx) = tokio::sync::oneshot::channel();
    session
        .assistant
        .install_confirm(
            run_id,
            "c-replay".to_owned(),
            "tap #1".to_owned(),
            "risky button".to_owned(),
            45,
            tx,
        )
        .expect("install confirm");
    let _ = drain_bodies(&mut outbound);

    session.replay_assistant_state().await;
    let bodies = drain_bodies(&mut outbound);
    assert!(bodies.iter().any(|b| matches!(
        b,
        DaemonBody::AssistantTranscript { text, .. } if text == "Hello user"
    )));
    assert!(bodies.iter().any(|b| matches!(
        b,
        DaemonBody::AssistantConfirmRequest(card) if card.confirm_id == "c-replay"
    )));
    assert!(bodies.iter().any(|b| matches!(
        b,
        DaemonBody::AssistantControls {
            input_enabled: false,
            confirm_id: Some(id),
            ..
        } if id == "c-replay"
    )));
    assert!(bodies.iter().any(|b| matches!(
        b,
        DaemonBody::AssistantStatus(status) if status.running
    )));
    session.stop_assistant().await;
}

#[tokio::test]
async fn repeated_stop_is_idempotent_and_clears_run_id() {
    let (mut session, _transport, _dir) = live_rig();
    let (run_id, _cancel) = session.assistant.begin_run(
        mesa_proto::AssistantMode::Guide,
        mesa_proto::AssistantBackendKind::Planner,
    );
    session.shared.set_assistant_run_id(run_id);
    session.stop_assistant().await;
    assert_eq!(session.shared.active_assistant_run_id(), 0);
    assert!(!session.assistant.is_running());
    session.stop_assistant().await;
    assert_eq!(session.shared.active_assistant_run_id(), 0);
    assert!(!session.assistant.is_running());
}

#[tokio::test]
async fn immediate_start_after_stop_isolates_runs() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, mut outbound, _dir) = live_rig_with_outbound();
    let (run1, _) = session
        .assistant
        .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
    session.stop_assistant().await;
    let (run2, _) = session
        .assistant
        .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
    assert_ne!(run1, run2);
    let _ = drain_bodies(&mut outbound);

    session
        .on_assistant_worker_event(AssistantWorkerEvent::Reply {
            run_id: run1,
            task_id: 1,
            text: "from run 1".to_owned(),
            final_turn: true,
        })
        .await;
    assert!(drain_bodies(&mut outbound).is_empty());
    session.stop_assistant().await;
}

#[tokio::test]
async fn forged_settings_cannot_revoke_existing_consent() {
    use mesa_proto::AssistantSettings;

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .accept_assistant_disclosure(vec!["opencode".to_owned()])
        .await;
    let stale = AssistantSettings {
        disclosure_accepted: false,
        disclosed_providers: Vec::new(),
        spoken_replies: true,
        ..AssistantSettings::default()
    };
    session.set_assistant_settings(stale).await;
    assert!(session.assistant.settings.disclosure_accepted);
    assert_eq!(session.assistant.settings.disclosed_providers, ["opencode"]);
    assert!(session.assistant.settings.spoken_replies);
}

#[tokio::test]
async fn audio_state_started_sets_listening_and_denied_preserves_error() {
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    let (run_id, _) = session
        .assistant
        .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
    session
        .on_assistant_audio_state(run_id, 1, "started".to_owned(), String::new())
        .await;
    assert_eq!(session.assistant.status.label, "Listening");
    assert!(session.assistant.is_recording());

    session
        .on_assistant_audio_state(
            run_id,
            2,
            "permission_denied".to_owned(),
            "RECORD_AUDIO denied".to_owned(),
        )
        .await;
    assert!(!session.assistant.is_recording());
    assert_eq!(session.assistant.status.label, "Ready");
    assert!(session
        .assistant
        .status
        .error
        .contains("RECORD_AUDIO denied"));
    session.stop_assistant().await;
}

#[tokio::test]
async fn continuous_voice_resumes_listening_after_task_and_after_tts_done() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.settings.spoken_replies = false;
    let (run_id, _) = session
        .assistant
        .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
    session
        .on_assistant_audio_state(run_id, 1, "started".to_owned(), String::new())
        .await;
    assert!(session.assistant.voice_continuous);
    assert!(session.assistant.is_recording());

    // Simulate utterance endpointing -> task running -> task completing.
    let _ = session.assistant.finish_recording();
    session
        .on_assistant_worker_event(AssistantWorkerEvent::TaskStarted { run_id, task_id: 1 })
        .await;
    assert_eq!(session.assistant.status.label, "Thinking");

    session
        .on_assistant_worker_event(AssistantWorkerEvent::TaskCompleted {
            run_id,
            task_id: 1,
            summary: "Opened TikTok.".to_owned(),
            label: "Ready".to_owned(),
            error: String::new(),
            keeps_ready: true,
            timing: String::new(),
        })
        .await;
    assert_eq!(
        session.assistant.status.label, "Listening",
        "continuous voice must auto-resume Listening after opening TikTok"
    );
    assert!(session.assistant.is_recording());

    // Now with spoken_replies on: stays Speaking until Android emits `tts_done`.
    session.assistant.settings.spoken_replies = true;
    let _ = session.assistant.finish_recording();
    session
        .on_assistant_worker_event(AssistantWorkerEvent::Reply {
            run_id,
            task_id: 2,
            text: "Scrolled down.".to_owned(),
            final_turn: true,
        })
        .await;
    assert!(session.assistant.tts_speaking);
    session
        .on_assistant_worker_event(AssistantWorkerEvent::TaskCompleted {
            run_id,
            task_id: 2,
            summary: "Scrolled down.".to_owned(),
            label: "Ready".to_owned(),
            error: String::new(),
            keeps_ready: true,
            timing: String::new(),
        })
        .await;
    assert_eq!(session.assistant.status.label, "Speaking");
    assert!(!session.assistant.is_recording());

    session
        .on_assistant_audio_state(
            run_id,
            session.assistant.tts_request,
            "tts_done".to_owned(),
            String::new(),
        )
        .await;
    assert!(!session.assistant.tts_speaking);
    assert_eq!(session.assistant.status.label, "Listening");
    assert!(session.assistant.is_recording());
    session.stop_assistant().await;
}

#[tokio::test]
async fn an_error_is_told_while_the_microphone_is_on() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, transport, _dir) = live_rig();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    let (run_id, _) = session
        .assistant
        .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
    session
        .on_assistant_audio_state(run_id, 1, "started".to_owned(), String::new())
        .await;
    session
        .on_assistant_worker_event(AssistantWorkerEvent::TaskCompleted {
            run_id,
            task_id: 1,
            summary: String::new(),
            label: String::new(),
            error: "No network".to_owned(),
            keeps_ready: true,
            timing: String::new(),
        })
        .await;
    let requests = transport.host_requests();
    let told = requests
        .iter()
        .any(|(kind, status)| kind == "assistant_status" && status.contains("No network"));
    assert!(told, "{requests:?}");
    assert_eq!(session.assistant.status.label, "Listening");
    assert_eq!(session.assistant.status.error, "");
    session.stop_assistant().await;
}

#[tokio::test]
async fn continuous_voice_recovers_silently_from_empty_speech() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    let (run_id, _) = session
        .assistant
        .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
    session
        .on_assistant_audio_state(run_id, 1, "started".to_owned(), String::new())
        .await;
    let _ = session.assistant.finish_recording();
    session
        .on_assistant_worker_event(AssistantWorkerEvent::VoiceFailed {
            run_id,
            reason: "No speech recognized".to_owned(),
        })
        .await;
    assert!(session.assistant.voice_continuous);
    assert_eq!(session.assistant.status.label, "Listening");
    assert!(session.assistant.is_recording());
    assert!(session.assistant.status.error.is_empty());
    session.stop_assistant().await;
}

/// The microphone also hears Mesa's own voice. What somebody else says meanwhile counts, and
/// then Mesa is silent.
#[tokio::test]
async fn the_user_may_talk_over_an_answer() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut tasks = session.assistant.attach_task_channel().unwrap();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.voice_continuous = true;
    let run_id = session.assistant.active_run_id();
    let heard = |text: &str, done| AssistantWorkerEvent::SpeechText {
        run_id,
        text: text.into(),
        done,
        over: true,
    };
    let answer = "The weather in Duhok is sunny today, with 14 degrees.";

    session.read_aloud(run_id, answer.to_owned());
    for own in ["The weather in", "The weather in the hook is sunny."] {
        session.on_assistant_worker_event(heard(own, false)).await;
        session.on_assistant_worker_event(heard(own, true)).await;
        assert!(session.assistant.tts_speaking, "{own}");
        assert!(tasks.try_recv().is_err(), "{own}");
    }

    let both = "The weather in Duhok is open YouTube";
    session.on_assistant_worker_event(heard(both, false)).await;
    assert!(!session.assistant.tts_speaking);
    assert!(tasks.try_recv().is_err(), "the sentence is not over");
    session
        .on_assistant_worker_event(heard("The weather in Duhok is open YouTube please.", true))
        .await;
    assert_eq!(tasks.try_recv().unwrap().0, "open YouTube please.");

    // Whoever writes has heard enough, too.
    session.read_aloud(run_id, answer.to_owned());
    session.send_assistant_text("Open Maps".to_owned()).await;
    assert!(!session.assistant.tts_speaking);
}

#[tokio::test]
async fn late_audio_cannot_replace_or_finish_the_current_reply() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, transport, dir) = live_rig();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let run_id = session.assistant.active_run_id();
    let answer = "The task is finished.";
    session.read_aloud(run_id, answer.to_owned());
    let old = session.assistant.tts_request;
    session.hush();
    session.read_aloud(run_id, answer.to_owned());
    let current = session.assistant.tts_request;
    assert_ne!(old, current);
    let requests = transport.host_requests();
    let path = dir.path().join("old.wav");
    std::fs::write(&path, b"stale").unwrap();
    session
        .on_tts_wav_ready(old, Ok(path.clone()), answer.into())
        .await;
    assert!(!path.exists());
    session
        .on_tts_wav_ready(old, Err("late".into()), answer.into())
        .await;
    assert_eq!(transport.host_requests(), requests);
    session
        .on_assistant_audio_state(0, old, "tts_done".into(), String::new())
        .await;
    session
        .on_assistant_worker_event(AssistantWorkerEvent::TtsTimeout {
            run_id,
            request_id: old,
        })
        .await;
    assert!(session.assistant.tts_speaking);
    session
        .on_tts_wav_ready(current, Err("fallback".into()), answer.into())
        .await;
    assert_eq!(
        transport.host_requests().last(),
        Some(&("assistant_tts_speak".into(), format!("{current}\t{answer}")))
    );
    session
        .on_assistant_audio_state(0, current, "tts_done".into(), String::new())
        .await;
    assert!(!session.assistant.tts_speaking);
}

#[tokio::test]
async fn a_spoken_correction_only_dispatches_and_remembers_the_final_goal() {
    use crate::assistant::AssistantWorkerEvent;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut tasks = session.assistant.attach_task_channel().unwrap();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.settings.mode = AssistantMode::Act;
    session.assistant.voice_continuous = true;
    let run_id = session.assistant.active_run_id();
    let heard = |text: &str, done| AssistantWorkerEvent::SpeechText {
        run_id,
        text: text.to_owned(),
        done,
        over: false,
    };
    let actual = "Open calculator, no open clock instead.";
    for partial in ["Open calculator", "Open calculator, no, open clock"] {
        session
            .on_assistant_worker_event(heard(partial, false))
            .await;
        assert!(tasks.try_recv().is_err());
    }
    session.on_assistant_worker_event(heard(actual, true)).await;
    let launch = tasks.try_recv().unwrap();
    assert_eq!(launch.0, "open clock");
    assert_eq!(session.assistant.last_task, "open clock");
    assert_eq!(
        session.assistant.recent_entries().last().unwrap().text,
        actual
    );
    assert!(tasks.try_recv().is_err());
    session
        .on_assistant_worker_event(heard("I meant Maps.", true))
        .await;
    assert!(launch.1.is_cancelled());
    assert_eq!(tasks.try_recv().unwrap().0, "open Maps.");
    assert!(tasks.try_recv().is_err());
}

#[tokio::test]
async fn spoken_stop_during_a_reply_leaves_the_mic_and_pilot_running() {
    use crate::assistant::AssistantWorkerEvent;
    use crate::session::assistant_ops::AssistantLifecycleState;
    use mesa_proto::{AssistantBackendKind, AssistantMode};

    let (mut session, _outbound, _dir) = live_rig_with_outbound();
    let pilot = session.shared.pilot();
    let call = pilot.begin_call();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    let mut tasks = session.assistant.attach_task_channel().unwrap();
    session.assistant.settings.backend = AssistantBackendKind::Planner;
    session.assistant.voice_continuous = true;
    let run_id = session.assistant.active_run_id();
    let heard = |done, over| AssistantWorkerEvent::SpeechText {
        run_id,
        text: "Stop.".into(),
        done,
        over,
    };
    session.read_aloud(run_id, "Water evaporates and rises.".into());
    session
        .assistant
        .transition(AssistantLifecycleState::Speaking, None, None);
    let task = session
        .assistant
        .active_run
        .as_ref()
        .unwrap()
        .playback
        .epoch
        .clone();
    session.on_assistant_worker_event(heard(false, true)).await;
    assert!(!session.assistant.tts_speaking);
    session.on_assistant_worker_event(heard(true, true)).await;
    assert!(task.is_cancelled());
    assert!(tasks.try_recv().is_err());
    assert!(session.assistant.is_running());
    assert_eq!(session.assistant.status.label, "Listening");
    assert!(!call.is_cancelled());

    // An idle stop can still end Assistant. Only Pilot's own Stop cancels the call.
    session.on_assistant_worker_event(heard(true, false)).await;
    assert!(!session.assistant.is_running());
    assert!(!call.is_cancelled());
    session.apply_user_stop().await;
    assert!(call.is_cancelled());
}

/// Banks are locked until the user says otherwise, and any other app only if they say so.
#[tokio::test]
async fn banks_are_locked_and_the_user_decides_about_all_apps() {
    use mesa_proto::{ClientBody, DaemonBody};

    let mut rig = AssistantRig::new();
    let apps = "apps\tcom.example.fib\tFIB\ncom.example.maps\tMaps";
    rig.session.on_pilot_action(apps.to_owned()).await;
    let locked = |rig: &mut AssistantRig| -> Vec<(String, bool)> {
        let frames = rig.frames().into_iter().rev();
        let mut told = frames.filter_map(|frame| match frame.body {
            DaemonBody::PhoneApps(apps) => Some(apps),
            _ => None,
        });
        let apps = told.next().expect("the page learns about it").into_iter();
        apps.map(|app| (app.name, app.locked)).collect()
    };
    let is = |fib, maps| vec![("FIB".to_owned(), fib), ("Maps".to_owned(), maps)];
    assert_eq!(locked(&mut rig), is(true, false));

    for (package, is_locked) in [("com.example.fib", false), ("com.example.maps", true)] {
        rig.send(ClientBody::LockApp {
            package: package.to_owned(),
            locked: is_locked,
        })
        .await;
    }
    assert_eq!(locked(&mut rig), is(false, true));

    // What is as usual need not be remembered.
    for (package, is_locked) in [("com.example.fib", true), ("com.example.maps", false)] {
        rig.send(ClientBody::LockApp {
            package: package.to_owned(),
            locked: is_locked,
        })
        .await;
    }
    assert_eq!(locked(&mut rig), is(true, false));
    let settings = &rig.session.assistant.settings;
    assert!(settings.locked_apps.is_empty() && settings.unlocked_apps.is_empty());
}
