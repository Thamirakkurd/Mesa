//! Task 06B.1: session-level regression tests for chat ownership.
//!
//! These drive the real [`Session`] actor through `on_queue_command` with a
//! fake writer thread (an in-memory database that records every write) and a
//! `RecordingTransport`, the same pattern as `checkpoint_ops`. Dispatch is
//! observed through the writer: a turn that starts inserts its user message
//! (and, with no API key / no installed CLI, finalizes it with an error), so
//! no network or guest process is ever involved.

use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};

use mesa_core::{AppData, StoreError};
use mesa_proto::{
    ClientBody, DaemonBody, MessageRole, MessageStatus, ProjectSummary, QueuedItemSummary,
    SessionSummary, ThinkingLevel,
};
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::loop_tests::{connected_shizuku, GateRunner};
use super::turn_target::{capture, Mismatch};
use super::{AuxEvent, QueuedTurn, Session};
use crate::attachments::{AttachmentKind, StagedAttachment};
use crate::config::HOST_EVENT_PILOT_ACTIVE;
use crate::conv_writer::{ConvCmd, GenerationContext};
use crate::pilot::rish::{RishRunner, DEFAULT_APP_ID};
use crate::pilot::PilotService;
use crate::shared::Shared;
use crate::transport::RecordingTransport;
use crate::writer::WriterCmd;

/// One write the fake writer thread observed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Logged {
    Created { project_id: Option<String> },
    UserMessage { session_id: String, text: String },
    Failed { error: String },
}

/// The in-memory database behind the fake writer.
#[derive(Default)]
struct Db {
    sessions: Vec<SessionSummary>,
    active_project: Option<String>,
    projects: Vec<ProjectSummary>,
    fail_session_lookup: bool,
    fail_active_lookup: bool,
    /// Counts `GetActiveProject` reads (the target snapshot must not use it).
    active_reads: u32,
    /// Change the chat `s-a` after this many more `GetSession` reads.
    drift: Option<(u32, Drift)>,
    log: Vec<Logged>,
}

/// What happens to chat `s-a` between the queue's validation read and the
/// dispatch read.
#[derive(Debug, Clone)]
enum Drift {
    /// One transient read failure.
    Fail,
    /// The chat moves to another owner project.
    Reown(Option<String>),
    /// The chat is deleted.
    Delete,
}

struct Fixture {
    session: Session,
    db: Arc<Mutex<Db>>,
    transport: Arc<RecordingTransport>,
    outbound: mpsc::Receiver<Vec<u8>>,
    _data: TempDir,
}

fn project(id: &str, root: &str) -> ProjectSummary {
    ProjectSummary {
        id: id.to_owned(),
        name: root.to_owned(),
        root_path: root.to_owned(),
        git_remote: String::new(),
        default_branch: String::new(),
        created_at_ms: 1,
        last_opened_at_ms: 1,
        auto_commit: None,
    }
}

fn chat(id: &str, project_id: Option<&str>) -> SessionSummary {
    SessionSummary {
        id: id.to_owned(),
        title: "New chat".to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "model".to_owned(),
        thinking_level: ThinkingLevel::Off,
        created_at_ms: 1,
        updated_at_ms: 1,
        project_id: project_id.map(str::to_owned),
    }
}

fn attachment(id: &str) -> StagedAttachment {
    StagedAttachment {
        id: id.to_owned(),
        name: format!("{id}.txt"),
        mime: "text/plain".to_owned(),
        size_bytes: 1,
        guest_path: String::new(),
        local_path: String::new(),
        thumbnail: String::new(),
        kind: AttachmentKind::File,
    }
}

fn lock(db: &Arc<Mutex<Db>>) -> std::sync::MutexGuard<'_, Db> {
    db.lock().expect("db lock")
}

/// Project A (`p-a`, chat `s-a`), project B (`p-b`, chat `s-b`) and a General
/// chat `s-g`, with `active` selected.
fn fixture(active: Option<&str>) -> Fixture {
    let data = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(RecordingTransport::new());
    let shared = Arc::new(Shared::new(transport.clone(), data.path().to_path_buf()));
    fixture_on(data, shared, transport, active)
}

/// Like [`fixture`], on a Pilot service that reports Shizuku connected and
/// whose `rish` commands run through `runner`. A held return keeps its session
/// busy until the test applies its completion.
fn fixture_with_pilot(active: Option<&str>, runner: Arc<dyn RishRunner>) -> Fixture {
    let data = tempfile::tempdir().expect("tempdir");
    let pilot = Arc::new(PilotService::with_runner(
        data.path(),
        DEFAULT_APP_ID,
        runner,
    ));
    pilot.set_status(connected_shizuku());
    let transport = Arc::new(RecordingTransport::new());
    let shared = Arc::new(Shared::with_pilot(
        transport.clone(),
        data.path().to_path_buf(),
        pilot,
    ));
    fixture_on(data, shared, transport, active)
}

/// The shared fake-writer database for `shared`, with `active` selected.
fn fixture_on(
    data: TempDir,
    shared: Arc<Shared>,
    transport: Arc<RecordingTransport>,
    active: Option<&str>,
) -> Fixture {
    let db = Arc::new(Mutex::new(Db {
        sessions: vec![
            chat("s-a", Some("p-a")),
            chat("s-b", Some("p-b")),
            chat("s-g", None),
        ],
        active_project: active.map(str::to_owned),
        projects: vec![project("p-a", "alpha"), project("p-b", "beta")],
        ..Db::default()
    }));
    let (writer_tx, writer_rx) = std_mpsc::channel::<WriterCmd>();
    let thread_db = Arc::clone(&db);
    std::thread::spawn(move || {
        while let Ok(cmd) = writer_rx.recv() {
            let WriterCmd::Conv(cmd) = cmd else {
                continue;
            };
            serve(&thread_db, *cmd);
        }
    });
    let (outbound_tx, outbound) = mpsc::channel(4096);
    let session = Session::new(shared, writer_tx, outbound_tx);
    Fixture {
        session,
        db,
        transport,
        outbound,
        _data: data,
    }
}

/// Answer one writer command from the in-memory database.
fn serve(db: &Arc<Mutex<Db>>, cmd: ConvCmd) {
    let mut db = lock(db);
    match cmd {
        ConvCmd::GetSession { id, reply } => {
            if id != "barrier" {
                if let Some((left, drift)) = db.drift.take() {
                    if left > 0 {
                        db.drift = Some((left - 1, drift));
                    } else {
                        match drift {
                            Drift::Fail => {
                                let _ = reply.send(Err(StoreError::Corrupt("once".to_owned())));
                                return;
                            }
                            Drift::Reown(owner) => {
                                for row in db.sessions.iter_mut().filter(|s| s.id == "s-a") {
                                    row.project_id.clone_from(&owner);
                                }
                            }
                            Drift::Delete => db.sessions.retain(|s| s.id != "s-a"),
                        }
                    }
                }
            }
            let result = if db.fail_session_lookup {
                Err(StoreError::Corrupt("injected".to_owned()))
            } else {
                Ok(db.sessions.iter().find(|s| s.id == id).cloned())
            };
            let _ = reply.send(result);
        }
        ConvCmd::GetActiveProject { reply } => {
            db.active_reads += 1;
            let result = if db.fail_active_lookup {
                Err(StoreError::Corrupt("injected".to_owned()))
            } else {
                Ok(db.active_project.clone())
            };
            let _ = reply.send(result);
        }
        ConvCmd::LoadApp { reply } => {
            if db.fail_active_lookup {
                let _ = reply.send(Err(StoreError::Corrupt("injected".to_owned())));
                return;
            }
            let data = AppData {
                sessions: db.sessions.clone(),
                projects: db.projects.clone(),
                active_project_id: db.active_project.clone(),
                ..AppData::default()
            };
            let _ = reply.send(Ok(data));
        }
        ConvCmd::LoadGenerationContext { reply, .. } => {
            let _ = reply.send(Ok(GenerationContext {
                history: Vec::new(),
                stored: None,
                provider: None,
                skills: Vec::new(),
            }));
        }
        ConvCmd::CreateSession(session) => {
            db.log.push(Logged::Created {
                project_id: session.project_id.clone(),
            });
            db.sessions.push(session);
        }
        ConvCmd::InsertMessage(message) if message.role == MessageRole::User => {
            db.log.push(Logged::UserMessage {
                session_id: message.session_id,
                text: message.content,
            });
        }
        ConvCmd::FinalizeMessage(done) => {
            db.log.push(Logged::Failed {
                error: done.error_text.unwrap_or_default(),
            });
        }
        // Every other command's reply sender is dropped, which the session
        // treats as "no data".
        _ => {}
    }
}

impl Fixture {
    fn switch_to(&self, project_id: Option<&str>) {
        lock(&self.db).active_project = project_id.map(str::to_owned);
    }

    fn log(&self) -> Vec<Logged> {
        lock(&self.db).log.clone()
    }

    /// Error text of every turn that failed fast (no key / CLI not installed).
    fn errors(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter_map(|entry| match entry {
                Logged::Failed { error } => Some(error),
                _ => None,
            })
            .collect()
    }

    fn user_messages(&self) -> Vec<(String, String)> {
        self.log()
            .into_iter()
            .filter_map(|entry| match entry {
                Logged::UserMessage { session_id, text } => Some((session_id, text)),
                _ => None,
            })
            .collect()
    }

    /// Wait until the writer has applied everything sent so far (FIFO).
    async fn settle(&self) {
        let _ = self.session.lookup_session("barrier").await;
    }

    async fn send(&mut self, command: ClientBody) {
        self.session.on_queue_command(command).await;
        self.settle().await;
    }

    fn bodies(&mut self) -> Vec<DaemonBody> {
        let mut bodies = Vec::new();
        while let Ok(bytes) = self.outbound.try_recv() {
            if let Ok(frame) = mesa_proto::decode_daemon_frame(&bytes) {
                bodies.push(frame.body);
            }
        }
        bodies
    }

    fn notices(&mut self) -> Vec<String> {
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::Notice(notice) if !notice.ok => Some(notice.text),
                _ => None,
            })
            .collect()
    }

    /// The most recent queue frame published for `session_id`.
    fn last_queue(&mut self, session_id: &str) -> Option<Vec<QueuedItemSummary>> {
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::QueueUpdated {
                    session_id: id,
                    items,
                } if id == session_id => Some(items),
                _ => None,
            })
            .next_back()
    }

    fn stage(&mut self, id: &str) {
        self.session.attachments.push(attachment(id));
    }

    fn chip_ids(&self) -> Vec<String> {
        self.session
            .attachments
            .iter()
            .map(|row| row.id.clone())
            .collect()
    }

    fn queued_ids(&self, session_id: &str) -> Vec<String> {
        self.session
            .book
            .items(session_id)
            .iter()
            .map(|row| row.id.clone())
            .collect()
    }

    /// A running generation of `session_id`, bound to whatever is active now.
    async fn start_running(&mut self, session_id: &str) -> tokio_util::sync::CancellationToken {
        let world = self.session.target_world(session_id).await;
        let target = capture(session_id, &world).expect("running target");
        let handle = self
            .session
            .insert_live_gen("m-live", session_id, "anthropic", "model");
        if let Some(gen) = self.session.gens.get_mut("m-live") {
            gen.target = Some(target);
        }
        handle.token
    }

    fn finish_running(&mut self) {
        self.session.gens.remove("m-live");
    }

    /// Host pilot keep-alive edges so far, in order: `1` when the first
    /// keep-alive starts, `0` when the last one ends.
    fn pilot_edges(&self) -> Vec<u32> {
        self.transport
            .host_events()
            .into_iter()
            .filter(|(kind, _)| *kind == HOST_EVENT_PILOT_ACTIVE)
            .map(|(_, value)| value)
            .collect()
    }
}

fn send_turn(session_id: &str, provider_id: &str, text: &str, chips: &[&str]) -> ClientBody {
    ClientBody::SendTurn {
        session_id: session_id.to_owned(),
        text: text.to_owned(),
        provider_id: provider_id.to_owned(),
        model_id: "model-x".to_owned(),
        thinking_level: ThinkingLevel::Off,
        attachment_ids: chips.iter().map(|id| (*id).to_owned()).collect(),
    }
}

fn queue_turn(session_id: &str, text: &str, chips: &[&str]) -> ClientBody {
    ClientBody::QueueUserMessage {
        session_id: session_id.to_owned(),
        text: text.to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "model-x".to_owned(),
        thinking_level: ThinkingLevel::High,
        attachment_ids: chips.iter().map(|id| (*id).to_owned()).collect(),
    }
}

fn steer_turn(session_id: &str, text: &str, queue_id: Option<&str>, chips: &[&str]) -> ClientBody {
    ClientBody::SteerGeneration {
        session_id: session_id.to_owned(),
        text: text.to_owned(),
        queue_id: queue_id.map(str::to_owned),
        provider_id: "anthropic".to_owned(),
        model_id: "model-x".to_owned(),
        thinking_level: ThinkingLevel::Off,
        attachment_ids: chips.iter().map(|id| (*id).to_owned()).collect(),
    }
}

fn nothing_started(fx: &Fixture) -> bool {
    fx.log().is_empty()
}

#[tokio::test]
async fn project_a_chat_is_refused_while_b_is_active() {
    for command in [
        send_turn("s-a", "anthropic", "hello", &["c1"]),
        queue_turn("s-a", "hello", &["c1"]),
        steer_turn("s-a", "hello", None, &["c1"]),
    ] {
        let mut fx = fixture(Some("p-b"));
        fx.stage("c1");
        fx.send(command).await;
        assert!(nothing_started(&fx), "no turn, chat or message was written");
        assert_eq!(fx.chip_ids(), ["c1"], "the chip was not consumed");
        assert!(fx.queued_ids("s-a").is_empty());
        assert!(fx.queued_ids("s-b").is_empty());
        let notices = fx.notices();
        assert!(
            notices
                .iter()
                .any(|text| text.contains("different project")),
            "{notices:?}"
        );
    }
}

#[tokio::test]
async fn a_chat_never_runs_in_general_or_vice_versa() {
    let mut fx = fixture(None);
    fx.send(send_turn("s-a", "anthropic", "hi", &[])).await;
    assert!(nothing_started(&fx));
    assert!(!fx.notices().is_empty());

    let mut fx = fixture(Some("p-a"));
    fx.send(send_turn("s-g", "anthropic", "hi", &[])).await;
    assert!(nothing_started(&fx));
    assert!(!fx.notices().is_empty());
}

#[tokio::test]
async fn a_deleted_session_never_gets_a_replacement_chat() {
    let mut fx = fixture(Some("p-a"));
    fx.stage("c1");
    fx.send(send_turn("s-deleted", "anthropic", "hi", &["c1"]))
        .await;
    assert!(nothing_started(&fx), "no chat was created");
    assert_eq!(fx.chip_ids(), ["c1"]);
    let notices = fx.notices();
    assert!(notices.iter().any(|text| text.contains("no longer exists")));

    // Even past the capture gate, resolve_session refuses the missing id.
    let resolved = fx
        .session
        .resolve_session_in(
            "s-deleted",
            "hi",
            "anthropic",
            "model-x",
            ThinkingLevel::Off,
            Some("p-a".to_owned()),
        )
        .await;
    fx.settle().await;
    assert_eq!(resolved, None);
    assert!(nothing_started(&fx));
    assert_eq!(lock(&fx.db).sessions.len(), 3);
}

#[tokio::test]
async fn failed_lookups_are_reported_and_never_fall_back() {
    for (fail_session, fail_active, session_id) in [
        (true, false, "s-a"),
        (false, true, "s-a"),
        (false, true, "s-g"),
        (false, true, ""),
    ] {
        let mut fx = fixture(Some("p-a"));
        {
            let mut db = lock(&fx.db);
            db.fail_session_lookup = fail_session;
            db.fail_active_lookup = fail_active;
        }
        fx.stage("c1");
        fx.send(send_turn(session_id, "anthropic", "hi", &["c1"]))
            .await;
        assert!(nothing_started(&fx), "{fail_session} {fail_active}");
        assert_eq!(fx.chip_ids(), ["c1"]);
        let notices = fx.notices();
        assert!(
            notices.iter().any(|text| text.contains("could not verify")),
            "{notices:?}"
        );
    }
}

#[tokio::test]
async fn a_lookup_failure_pauses_a_queue_instead_of_dispatching() {
    let mut fx = fixture(Some("p-a"));
    let running = fx.start_running("s-a").await;
    fx.send(queue_turn("s-a", "later", &[])).await;
    assert_eq!(fx.queued_ids("s-a").len(), 1);
    assert!(!running.is_cancelled());
    fx.finish_running();
    lock(&fx.db).fail_active_lookup = true;
    fx.session.drain_session("s-a").await;
    fx.settle().await;
    assert!(nothing_started(&fx));
    assert_eq!(
        fx.session.book.paused_reason("s-a"),
        Some(&Mismatch::LookupFailed)
    );
    assert_eq!(fx.queued_ids("s-a").len(), 1);
    // Resume while the database is still failing stays paused.
    fx.send(ClientBody::ResumeQueue {
        session_id: "s-a".to_owned(),
    })
    .await;
    assert!(nothing_started(&fx));
    assert_eq!(fx.queued_ids("s-a").len(), 1);
    // Once the database answers, Resume dispatches exactly the held turn.
    lock(&fx.db).fail_active_lookup = false;
    fx.send(ClientBody::ResumeQueue {
        session_id: "s-a".to_owned(),
    })
    .await;
    assert_eq!(fx.user_messages(), [("s-a".to_owned(), "later".to_owned())]);
}

#[tokio::test]
async fn general_and_new_chats_are_created_where_they_were_composed() {
    // General chat, existing: runs in General.
    let mut fx = fixture(None);
    fx.send(send_turn("s-g", "anthropic", "general", &[])).await;
    assert_eq!(
        fx.user_messages(),
        [("s-g".to_owned(), "general".to_owned())]
    );

    // Intentional new chat in General: stored with no project.
    let mut fx = fixture(None);
    fx.send(send_turn("", "anthropic", "fresh", &[])).await;
    assert_eq!(fx.log()[0], Logged::Created { project_id: None });

    // Intentional new chat in project A: stored with A.
    let mut fx = fixture(Some("p-a"));
    fx.send(send_turn("", "anthropic", "fresh", &[])).await;
    assert_eq!(
        fx.log()[0],
        Logged::Created {
            project_id: Some("p-a".to_owned())
        }
    );
    assert!(fx.notices().is_empty());
}

#[tokio::test]
async fn api_dispatch_runs_in_the_chat_s_project_and_consumes_chips() {
    let mut fx = fixture(Some("p-a"));
    fx.stage("c1");
    fx.stage("c2");
    fx.send(send_turn("s-a", "anthropic", "go", &["c1"])).await;
    assert_eq!(fx.user_messages(), [("s-a".to_owned(), "go".to_owned())]);
    // No key in the test vault: the turn fails fast, without any network.
    let errors = fx.errors();
    assert!(errors.iter().any(|text| text.contains("No API key")));
    assert_eq!(fx.chip_ids(), ["c2"], "only the claimed chip was consumed");
}

#[tokio::test]
async fn cli_dispatch_runs_in_the_chat_s_project() {
    let mut fx = fixture(Some("p-b"));
    fx.send(send_turn("s-b", "cli-agy", "go", &[])).await;
    assert_eq!(fx.user_messages(), [("s-b".to_owned(), "go".to_owned())]);
    // The harness path was taken (no API-key failure).
    let errors = fx.errors();
    assert_eq!(errors.len(), 1);
    assert!(!errors[0].contains("API key"), "{errors:?}");
}

#[tokio::test]
async fn a_blocked_queue_keeps_everything_and_resume_dispatches_once() {
    let mut fx = fixture(Some("p-a"));
    let running = fx.start_running("s-a").await;
    fx.stage("c1");
    fx.stage("c2");
    fx.send(queue_turn("s-a", "first", &["c1"])).await;
    fx.send(queue_turn("s-a", "second", &["c2"])).await;
    assert!(!running.is_cancelled());
    let before: Vec<QueuedTurn> = fx.session.book.items("s-a").to_vec();
    assert_eq!(before.len(), 2);
    assert!(fx.chip_ids().is_empty());

    // The user switched to B and the generation finished.
    fx.switch_to(Some("p-b"));
    fx.finish_running();
    fx.session.drain_session("s-a").await;
    fx.settle().await;
    assert!(nothing_started(&fx), "nothing ran in B");
    assert!(fx.queued_ids("s-b").is_empty());
    assert_eq!(
        fx.session.book.paused_reason("s-a"),
        Some(&Mismatch::ProjectSwitched)
    );
    let rows = fx.session.book.items("s-a");
    assert_eq!(rows.len(), 2);
    for (kept, original) in rows.iter().zip(&before) {
        assert_eq!(kept.id, original.id);
        assert_eq!(kept.text, original.text);
        assert_eq!(kept.model_id, "model-x");
        assert_eq!(kept.thinking_level, ThinkingLevel::High);
        assert_eq!(kept.attachments.len(), 1);
        assert_eq!(kept.target, original.target);
    }
    let published = fx.last_queue("s-a").expect("a paused queue frame");
    assert_eq!(published.len(), 2);
    assert!(published.iter().all(|row| !row.paused_reason.is_empty()));

    // Resume in B revalidates and stays paused.
    fx.send(ClientBody::ResumeQueue {
        session_id: "s-a".to_owned(),
    })
    .await;
    assert!(nothing_started(&fx));
    assert_eq!(fx.queued_ids("s-a"), ["q-1", "q-2"]);

    // Back in A: Resume dispatches the held turns once each, in order. The
    // first fails fast (no key) and its drain dispatches the second.
    fx.switch_to(Some("p-a"));
    fx.send(ClientBody::ResumeQueue {
        session_id: "s-a".to_owned(),
    })
    .await;
    assert_eq!(
        fx.user_messages(),
        [
            ("s-a".to_owned(), "first".to_owned()),
            ("s-a".to_owned(), "second".to_owned()),
        ]
    );
    // A duplicate Resume finds nothing held and does nothing.
    fx.send(ClientBody::ResumeQueue {
        session_id: "s-a".to_owned(),
    })
    .await;
    assert_eq!(fx.user_messages().len(), 2);
}

#[tokio::test]
async fn a_deleted_chat_pauses_its_queue_without_creating_another() {
    let mut fx = fixture(Some("p-a"));
    let _running = fx.start_running("s-a").await;
    fx.stage("c1");
    fx.send(queue_turn("s-a", "later", &["c1"])).await;
    fx.finish_running();
    lock(&fx.db).sessions.retain(|s| s.id != "s-a");
    fx.session.drain_session("s-a").await;
    fx.settle().await;
    assert!(nothing_started(&fx), "no replacement chat, no dispatch");
    assert_eq!(
        fx.session.book.paused_reason("s-a"),
        Some(&Mismatch::SessionDeleted)
    );
    assert_eq!(fx.queued_ids("s-a").len(), 1);
}

#[tokio::test]
async fn stale_queue_ids_are_rejected_without_side_effects() {
    let mut fx = fixture(Some("p-a"));
    let running = fx.start_running("s-a").await;
    fx.stage("c1");
    fx.send(queue_turn("s-a", "keep", &[])).await;
    let _ = fx.notices();

    for command in [
        ClientBody::EditQueuedMessage {
            session_id: "s-a".to_owned(),
            queue_id: "q-gone".to_owned(),
            text: "changed".to_owned(),
        },
        ClientBody::ReorderQueuedMessage {
            session_id: "s-a".to_owned(),
            queue_id: "q-gone".to_owned(),
            up: true,
        },
        ClientBody::CancelQueuedMessage {
            session_id: "s-a".to_owned(),
            queue_id: "q-gone".to_owned(),
        },
        steer_turn("s-a", "steer", Some("q-gone"), &["c1"]),
    ] {
        fx.send(command).await;
        let notices = fx.notices();
        assert!(
            notices
                .iter()
                .any(|text| text.contains("no longer waiting")),
            "{notices:?}"
        );
    }
    assert!(!running.is_cancelled(), "a stale steer never cancels");
    assert_eq!(fx.chip_ids(), ["c1"], "a stale steer never eats chips");
    assert_eq!(fx.queued_ids("s-a"), ["q-1"]);
    assert_eq!(fx.session.book.items("s-a")[0].text, "keep");
    assert!(nothing_started(&fx));
}

#[tokio::test]
async fn steering_from_a_blocked_row_validates_before_consuming_or_cancelling() {
    let mut fx = fixture(Some("p-a"));
    let running = fx.start_running("s-a").await;
    fx.stage("c1");
    fx.send(queue_turn("s-a", "row", &[])).await;
    fx.switch_to(Some("p-b"));
    fx.send(steer_turn("s-a", "now", Some("q-1"), &["c1"]))
        .await;
    assert!(!running.is_cancelled(), "the running turn was not touched");
    assert_eq!(fx.chip_ids(), ["c1"], "the chip was not consumed");
    assert_eq!(fx.queued_ids("s-a"), ["q-1"]);
    assert_eq!(
        fx.session.book.paused_reason("s-a"),
        Some(&Mismatch::ProjectSwitched)
    );
    assert!(nothing_started(&fx));
}

#[tokio::test]
async fn an_interrupted_steer_survives_a_switch_and_resume_never_rearms_pilot() {
    let mut fx = fixture(Some("p-a"));
    let running = fx.start_running("s-a").await;
    fx.stage("c1");
    fx.send(steer_turn("s-a", "change course", None, &["c1"]))
        .await;
    assert!(running.is_cancelled(), "the steer interrupted its own turn");
    assert!(fx.chip_ids().is_empty());
    assert!(fx.session.book.has_pending("s-a"));

    // The user switched to B before the cancelled generation finalized.
    fx.switch_to(Some("p-b"));
    fx.finish_running();
    fx.session.drain_session("s-a").await;
    fx.settle().await;
    assert!(nothing_started(&fx));
    let rows = fx.session.book.items("s-a");
    assert_eq!(rows.len(), 1, "the steer moved to the visible queue head");
    assert!(rows[0].text.ends_with("change course"));
    assert_eq!(rows[0].attachments.len(), 1);
    assert!(rows[0].pilot_arm_stop_epoch.is_some());

    // Back in A, but another generation is live: Resume must not dispatch,
    // and the held steer must have lost its Pilot re-arm epoch for good.
    fx.switch_to(Some("p-a"));
    let _other = fx.start_running("s-a").await;
    fx.send(ClientBody::ResumeQueue {
        session_id: "s-a".to_owned(),
    })
    .await;
    assert!(nothing_started(&fx));
    let rows = fx.session.book.items("s-a");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].pilot_arm_stop_epoch, None);
    assert_eq!(fx.session.book.paused_reason("s-a"), None);

    // When that generation ends the steer runs once, in A, with its text.
    fx.finish_running();
    fx.session.drain_session("s-a").await;
    fx.settle().await;
    let sent = fx.user_messages();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "s-a");
    assert!(sent[0].1.ends_with("change course"));
    assert!(!fx.session.book.has_pending("s-a"));
}

#[tokio::test]
async fn cancelling_a_paused_queue_in_another_project_does_not_leak_chips() {
    let mut fx = fixture(Some("p-a"));
    let _running = fx.start_running("s-a").await;
    fx.stage("c1");
    fx.send(queue_turn("s-a", "later", &["c1"])).await;
    fx.switch_to(Some("p-b"));
    fx.finish_running();
    fx.session.drain_session("s-a").await;
    fx.send(ClientBody::CancelPausedQueue {
        session_id: "s-a".to_owned(),
    })
    .await;
    assert!(fx.queued_ids("s-a").is_empty());
    assert!(
        fx.chip_ids().is_empty(),
        "A's files never show in B's composer"
    );
    assert!(nothing_started(&fx));
}

fn resume(session_id: &str) -> ClientBody {
    ClientBody::ResumeQueue {
        session_id: session_id.to_owned(),
    }
}

/// Two queued rows (with chips) for `s-a`, then the running turn finishes.
async fn two_queued(fx: &mut Fixture) -> Vec<QueuedTurn> {
    let _running = fx.start_running("s-a").await;
    fx.stage("c1");
    fx.stage("c2");
    fx.send(queue_turn("s-a", "first", &["c1"])).await;
    fx.send(queue_turn("s-a", "second", &["c2"])).await;
    fx.finish_running();
    fx.session.book.items("s-a").to_vec()
}

fn assert_untouched(fx: &Fixture, before: &[QueuedTurn]) {
    let rows = fx.session.book.items("s-a");
    assert_eq!(rows.len(), before.len());
    for (kept, original) in rows.iter().zip(before) {
        assert_eq!(kept.id, original.id);
        assert_eq!(kept.text, original.text);
        assert_eq!(kept.provider_id, original.provider_id);
        assert_eq!(kept.model_id, original.model_id);
        assert_eq!(kept.thinking_level, original.thinking_level);
        assert_eq!(kept.target, original.target);
        let ids = |turn: &QueuedTurn| -> Vec<String> {
            turn.attachments.iter().map(|a| a.id.clone()).collect()
        };
        assert_eq!(ids(kept), ids(original));
    }
}

#[tokio::test]
async fn a_dispatch_time_change_keeps_every_queued_turn_and_resume_runs_once() {
    // The validation read passes (call 0); the dispatch read (call 1) drifts.
    let cases = [
        (Drift::Fail, Mismatch::LookupFailed),
        (
            Drift::Reown(Some("p-b".to_owned())),
            Mismatch::SessionOtherProject,
        ),
        (Drift::Reown(None), Mismatch::SessionOtherProject),
        (Drift::Delete, Mismatch::SessionDeleted),
    ];
    for (drift, reason) in cases {
        let mut fx = fixture(Some("p-a"));
        let before = two_queued(&mut fx).await;
        assert_eq!(before.len(), 2);
        let restore = matches!(drift, Drift::Delete);
        lock(&fx.db).drift = Some((1, drift.clone()));
        fx.session.drain_session("s-a").await;
        fx.settle().await;

        assert!(nothing_started(&fx), "{drift:?}: nothing was sent");
        assert_eq!(fx.queued_ids("s-a"), ["q-1", "q-2"], "{drift:?}");
        assert_untouched(&fx, &before);
        assert_eq!(fx.session.book.paused_reason("s-a"), Some(&reason));
        assert!(fx.chip_ids().is_empty(), "chips stay on their rows");
        let published = fx.last_queue("s-a").expect("queue frame");
        assert_eq!(published.len(), 2);
        assert!(published.iter().all(|row| !row.paused_reason.is_empty()));

        // Resume while the chat is still wrong stays paused and loses nothing.
        // (A transient failure already healed by itself, so it is skipped.)
        if !matches!(drift, Drift::Fail) {
            fx.send(resume("s-a")).await;
            assert!(nothing_started(&fx), "{drift:?}");
            assert_untouched(&fx, &before);
        }

        // Repair the chat; Resume revalidates and dispatches each turn once.
        {
            let mut db = lock(&fx.db);
            db.drift = None;
            if restore {
                db.sessions.push(chat("s-a", Some("p-a")));
            }
            for row in db.sessions.iter_mut().filter(|s| s.id == "s-a") {
                row.project_id = Some("p-a".to_owned());
            }
        }
        fx.send(resume("s-a")).await;
        assert_eq!(
            fx.user_messages(),
            [
                ("s-a".to_owned(), "first".to_owned()),
                ("s-a".to_owned(), "second".to_owned()),
            ],
            "{drift:?}"
        );
        // A duplicate Resume sends nothing more.
        fx.send(resume("s-a")).await;
        assert_eq!(fx.user_messages().len(), 2);
        assert!(!fx.session.book.has_pending("s-a"));
    }
}

#[tokio::test]
async fn a_held_steer_keeps_order_and_resume_never_rearms_pilot() {
    let mut fx = fixture(Some("p-a"));
    let _running = fx.start_running("s-a").await;
    fx.send(queue_turn("s-a", "later", &[])).await;
    fx.stage("c1");
    fx.send(steer_turn("s-a", "now", None, &["c1"])).await;
    fx.finish_running();
    lock(&fx.db).drift = Some((1, Drift::Fail));
    fx.session.drain_session("s-a").await;
    fx.settle().await;

    assert!(nothing_started(&fx));
    // The interrupting steer returns to the head, ahead of the earlier row.
    let rows = fx.session.book.items("s-a");
    assert_eq!(rows.len(), 2);
    assert!(rows[0].text.ends_with("now"));
    assert_eq!(rows[0].attachments.len(), 1);
    assert_eq!(rows[1].text, "later");
    assert!(rows[0].pilot_arm_stop_epoch.is_some());

    fx.send(resume("s-a")).await;
    let sent = fx.user_messages();
    assert_eq!(sent.len(), 2, "each turn dispatched exactly once");
    assert!(sent[0].1.ends_with("now"));
    assert_eq!(sent[1].1, "later");
    fx.send(resume("s-a")).await;
    assert_eq!(fx.user_messages().len(), 2);
}

#[tokio::test]
async fn resume_clears_the_pilot_rearm_epoch_of_a_held_turn() {
    let mut fx = fixture(Some("p-a"));
    let _running = fx.start_running("s-a").await;
    fx.send(steer_turn("s-a", "now", None, &[])).await;
    fx.finish_running();
    lock(&fx.db).drift = Some((1, Drift::Delete));
    fx.session.drain_session("s-a").await;
    let held = fx.session.book.items("s-a")[0].pilot_arm_stop_epoch;
    assert!(held.is_some());
    // Once the chat is back, a passing revalidation drops the re-arm epoch.
    lock(&fx.db).sessions.push(chat("s-a", Some("p-a")));
    let world = fx.session.target_world("s-a").await;
    assert_eq!(fx.session.book.revalidate("s-a", &world), None);
    assert_eq!(fx.session.book.items("s-a")[0].pilot_arm_stop_epoch, None);
}

#[tokio::test]
async fn the_target_snapshot_reads_the_app_once_not_the_active_project_twice() {
    let fx = fixture(Some("p-a"));
    let world = fx.session.target_world("s-a").await;
    assert_eq!(world.active_project_id.as_deref(), Some("p-a"));
    assert_eq!(world.projects.len(), 2);
    assert_eq!(lock(&fx.db).active_reads, 0);

    let mut fx = fixture(Some("p-a"));
    lock(&fx.db).fail_active_lookup = true;
    let world = fx.session.target_world("s-a").await;
    assert!(world.lookup_failed);
    assert!(world.projects.is_empty());
    assert_eq!(world.active_project_id, None);
    fx.send(send_turn("s-a", "anthropic", "hi", &[])).await;
    assert!(nothing_started(&fx));
}

/// Finish one chat turn whose pilot tool left Mesa, so its return is held.
async fn leave_mesa(fx: &mut Fixture, message_id: &str, session_id: &str) {
    let _ = fx
        .session
        .insert_live_gen(message_id, session_id, "anthropic", "model");
    if let Some(gen) = fx.session.gens.get_mut(message_id) {
        gen.pilot_left_mesa = true;
    }
    fx.session
        .finalize_gen(message_id, MessageStatus::Complete, None)
        .await;
    fx.settle().await;
}

/// Yield, bounded, until the held return's command has reached the runner.
async fn until_entered(runner: &GateRunner) {
    for _ in 0..1_000 {
        if runner.entered() {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// Apply the next completion a return worker reports, as the actor loop
/// would. Returns the hold id and whether the return succeeded.
async fn apply_next_return(fx: &mut Fixture) -> (u64, bool) {
    let aux = fx.session.aux_rx.as_mut().expect("aux receiver");
    let Some(AuxEvent::PilotReturned { hold, result }) = aux.recv().await else {
        panic!("expected a return completion");
    };
    let ok = result.is_ok();
    fx.session.on_pilot_returned(hold, result).await;
    fx.settle().await;
    (hold, ok)
}

/// While a return is held, a queued turn and a fresh Send both wait behind it
/// in order. Releasing it starts each once: the queued turn keeps its chip and
/// the host edge stays up until the last one. A duplicate completion starts nothing.
#[tokio::test]
async fn queued_and_fresh_turns_wait_for_a_held_return_then_start_once_in_order() {
    let (open, runner) = GateRunner::closed();
    let mut fx = fixture_with_pilot(Some("p-a"), runner.clone());
    leave_mesa(&mut fx, "msg-1", "s-a").await;
    until_entered(&runner).await;
    assert!(runner.entered(), "the return never reached the device");
    assert_eq!(
        fx.pilot_edges(),
        [1],
        "the held return must keep the host active",
    );

    fx.stage("c1");
    fx.send(queue_turn("s-a", "queued", &["c1"])).await;
    fx.send(send_turn("s-a", "anthropic", "fresh", &[])).await;
    assert!(
        fx.user_messages().is_empty(),
        "a turn started while the return was held",
    );
    let rows = fx.session.book.items("s-a");
    assert_eq!(rows.len(), 2, "both turns must wait behind the return");
    assert_eq!(rows[0].text, "queued");
    assert_eq!(
        rows[0].attachments.len(),
        1,
        "the queued turn lost its chip",
    );
    assert_eq!(rows[1].text, "fresh");
    assert!(fx.chip_ids().is_empty(), "the queued chip was not claimed");

    assert!(open.send(true).is_ok());
    let (hold, ok) = apply_next_return(&mut fx).await;
    assert!(ok, "the gated return failed");
    assert_eq!(
        fx.user_messages(),
        [
            ("s-a".to_owned(), "queued".to_owned()),
            ("s-a".to_owned(), "fresh".to_owned()),
        ]
    );
    assert!(
        fx.session.book.items("s-a").is_empty(),
        "a started turn stayed queued",
    );
    assert_eq!(
        fx.pilot_edges(),
        [1, 0],
        "the host edge dropped before the last turn",
    );

    fx.session.on_pilot_returned(hold, Ok(String::new())).await;
    fx.settle().await;
    assert_eq!(
        fx.user_messages().len(),
        2,
        "a duplicate completion started a turn",
    );
    assert_eq!(
        fx.pilot_edges(),
        [1, 0],
        "a duplicate completion released a slot",
    );
}

/// A project switch while the return is held pauses the queue when it is
/// released: nothing runs in B, and returning to A starts the turn once.
#[tokio::test]
async fn a_project_switch_during_a_held_return_pauses_the_queue() {
    let (open, runner) = GateRunner::closed();
    let mut fx = fixture_with_pilot(Some("p-a"), runner.clone());
    leave_mesa(&mut fx, "msg-1", "s-a").await;
    fx.send(queue_turn("s-a", "queued", &[])).await;

    fx.switch_to(Some("p-b"));
    assert!(open.send(true).is_ok());
    let (_, ok) = apply_next_return(&mut fx).await;
    assert!(ok, "the gated return failed");
    assert!(
        fx.user_messages().is_empty(),
        "the queue ran after the switch",
    );
    assert_eq!(
        fx.session.book.paused_reason("s-a"),
        Some(&Mismatch::ProjectSwitched),
    );
    assert_eq!(fx.queued_ids("s-a").len(), 1, "the paused turn was lost");

    fx.switch_to(Some("p-a"));
    fx.send(resume("s-a")).await;
    assert_eq!(
        fx.user_messages(),
        [("s-a".to_owned(), "queued".to_owned())],
    );
}

/// A worker error still completes the return: the held turn starts once and
/// the host edge balances, and a duplicate of the failed completion changes nothing.
#[tokio::test]
async fn a_worker_error_still_releases_the_held_queue_exactly_once() {
    let (open, runner) = GateRunner::closed_failing();
    let mut fx = fixture_with_pilot(Some("p-a"), runner.clone());
    leave_mesa(&mut fx, "msg-1", "s-a").await;
    fx.send(queue_turn("s-a", "after-error", &[])).await;
    assert!(fx.user_messages().is_empty());

    assert!(open.send(true).is_ok());
    let (hold, ok) = apply_next_return(&mut fx).await;
    assert!(!ok, "a failing return reported success");
    assert_eq!(
        fx.user_messages(),
        [("s-a".to_owned(), "after-error".to_owned())],
    );
    assert_eq!(fx.pilot_edges(), [1, 0]);

    fx.session
        .on_pilot_returned(hold, Err("late".to_owned()))
        .await;
    fx.settle().await;
    assert_eq!(
        fx.user_messages().len(),
        1,
        "a duplicate started the turn again",
    );
    assert_eq!(fx.pilot_edges(), [1, 0], "a duplicate released a slot");
}

/// Teardown while a return is held and a turn is queued behind it: the return
/// is cancelled and forgotten, the queued turn never starts, and the held slot
/// is released once. The cancelled worker's late completion changes nothing.
#[tokio::test]
async fn teardown_cancels_a_held_return_and_never_starts_the_queued_turn() {
    let (_open, runner) = GateRunner::closed();
    let mut fx = fixture_with_pilot(Some("p-a"), runner.clone());
    leave_mesa(&mut fx, "msg-1", "s-a").await;
    until_entered(&runner).await;
    fx.send(queue_turn("s-a", "queued", &[])).await;

    fx.session.teardown().await;
    assert_eq!(
        fx.pilot_edges(),
        [1, 0],
        "teardown did not release the slot once",
    );
    assert!(!fx.session.session_busy("s-a"));

    let (_, ok) = apply_next_return(&mut fx).await;
    assert!(!ok, "a cancelled return reported success");
    assert!(runner.cancelled(), "teardown did not cancel the return");
    assert_eq!(runner.calls(), 1, "a late command reached the device");
    assert!(
        fx.user_messages().is_empty(),
        "the queued turn started during teardown",
    );
    assert_eq!(
        fx.pilot_edges(),
        [1, 0],
        "the late completion released a slot",
    );
}

/// A completion for a hold that is not pending changes nothing, even while a
/// newer turn is running on the same session.
#[tokio::test]
async fn an_unknown_completion_never_disturbs_a_newer_run() {
    let mut fx = fixture(Some("p-a"));
    let _ = fx
        .session
        .insert_live_gen("m-newer", "s-a", "anthropic", "model");
    assert_eq!(fx.pilot_edges(), [1]);

    fx.session
        .on_pilot_returned(7, Err("stale".to_owned()))
        .await;
    fx.settle().await;
    assert!(
        fx.session.session_busy("s-a"),
        "the newer run lost its session",
    );
    assert_eq!(
        fx.session.pilot.keepalive_count, 1,
        "a stale completion released a slot"
    );
    assert_eq!(fx.pilot_edges(), [1]);
}
