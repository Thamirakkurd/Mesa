//! Host-only end-to-end checks of the daemon, actor and epoch fencing.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mesa_daemon::{global, MesaDaemon, RecordingTransport, Transport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, ClientBody, ClientFrame, DaemonBody, ThinkingLevel,
};

fn wait_for(condition: impl Fn() -> bool, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    condition()
}

fn send(daemon: &MesaDaemon, epoch: u64, seq: u64, body: ClientBody) {
    let frame = ClientFrame {
        client_epoch: epoch,
        seq,
        body,
    };
    let bytes = encode_client_frame(&frame).unwrap();
    assert!(daemon.on_message(bytes));
}

fn bodies(transport: &RecordingTransport) -> Vec<DaemonBody> {
    transport
        .frames()
        .iter()
        .filter_map(|bytes| decode_daemon_frame(bytes).ok().map(|frame| frame.body))
        .collect()
}

/// Whether the page was told of a chat with this name.
fn has_chat(transport: &RecordingTransport, title: &str) -> bool {
    let is_it = |chat: &mesa_proto::SessionSummary| chat.title == title;
    bodies(transport).iter().any(|body| match body {
        DaemonBody::AppSnapshot(app) => app.sessions.iter().any(is_it),
        DaemonBody::AppPatch(mesa_proto::AppPatch::ActiveSession { session, .. }) => {
            session.as_ref().is_some_and(is_it)
        }
        _ => false,
    })
}

fn db(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    (dir, path)
}

#[test]
fn attach_bumps_epoch_and_replays_snapshot() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("attach.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    assert_eq!(daemon.epoch(), 0);
    assert_eq!(daemon.attach_client(), 1);
    assert_eq!(daemon.epoch(), 1);
    assert!(wait_for(
        || bodies(&transport)
            .iter()
            .any(|body| matches!(body, DaemonBody::AppSnapshot(_))),
        Duration::from_secs(3),
    ));
    daemon.shutdown();
}

#[test]
fn stale_epoch_frames_are_dropped_but_current_frames_flow() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("epoch.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    let chat = |title: &str| ClientBody::CreateSession {
        title: title.to_owned(),
        provider_id: String::new(),
        model_id: String::new(),
        thinking_level: ThinkingLevel::Off,
    };
    send(&daemon, 0, 1, chat("From before"));
    send(&daemon, epoch, 2, chat("From now"));
    assert!(wait_for(
        || has_chat(&transport, "From now"),
        Duration::from_secs(3),
    ));
    assert!(!has_chat(&transport, "From before"));
    daemon.shutdown();
}

#[test]
fn global_holder_is_idempotent_and_stop_clears_it() {
    let (_dir, path) = db("global.sqlite3");
    let transport: Arc<dyn Transport> = Arc::new(RecordingTransport::new());
    assert!(global::start(&path, transport.clone()).unwrap());
    assert!(!global::start(&path, transport.clone()).unwrap());
    assert!(global::current().is_some());
    global::stop();
    assert!(global::current().is_none());
}

#[test]
fn general_file_links_read_open_and_save_only_their_own_outputs() {
    use mesa_core::{ConversationStore, SqliteStore};
    use std::fs;
    use std::os::unix::fs::symlink;

    let (dir, path) = db("made.sqlite3");
    let root = dir.path();
    let mut store = SqliteStore::open(&path).unwrap();
    for id in ["first", "second"] {
        store
            .create_session(&mesa_proto::SessionSummary {
                id: id.into(),
                title: id.into(),
                provider_id: "anthropic".into(),
                model_id: "model".into(),
                thinking_level: ThinkingLevel::Off,
                created_at_ms: 1,
                updated_at_ms: 1,
                project_id: None,
            })
            .unwrap();
    }
    store.set_active_session(Some("first")).unwrap();
    // An answer from before per-chat mounts. Its files live in Ubuntu,
    // separately from both the new output directory and the project bind.
    store
        .insert_message(&mesa_proto::ChatMessage {
            id: "reply".into(),
            session_id: "first".into(),
            role: mesa_proto::MessageRole::Assistant,
            content: "[Play](earlier.mp3) [Voice](sandbox:/mnt/data/old.wav)".into(),
            thinking: String::new(),
            status: mesa_proto::MessageStatus::Complete,
            error_text: None,
            input_tokens: Some(1),
            output_tokens: Some(1),
            created_at_ms: 1,
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            tool_places: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        })
        .unwrap();

    let work = root.join("chat-files/first/workspace");
    let sandbox = root.join("chat-files/first/mnt/data");
    let other = root.join("chat-files/second/workspace");
    for folder in [
        &work,
        &sandbox,
        &other,
        &root.join("workspace/project"),
        &root.join("ubuntu-26.04/workspace"),
        &root.join("ubuntu-26.04/mnt/data"),
    ] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(work.join("MESA.mp3"), b"first").unwrap();
    fs::write(work.join("MESA.zip"), b"PK").unwrap();
    fs::write(work.join("Listen.html"), "<html>").unwrap();
    fs::write(sandbox.join("MESA-F5-A.wav"), b"RIFF").unwrap();
    fs::write(other.join("MESA.mp3"), b"second").unwrap();
    fs::write(root.join("workspace/project/MESA.zip"), b"project").unwrap();
    fs::write(root.join("ubuntu.active"), "ubuntu-26.04").unwrap();
    fs::write(root.join("ubuntu-26.04/workspace/unknown.zip"), b"no owner").unwrap();
    fs::write(root.join("ubuntu-26.04/workspace/earlier.mp3"), b"old").unwrap();
    fs::write(root.join("ubuntu-26.04/mnt/data/old.wav"), b"WAVE").unwrap();
    store
        .record_usage(&mesa_core::UsageEvent {
            message_id: "reply".into(),
            session_id: "first".into(),
            created_at_ms: mesa_core::now_ms() + 1000,
            ..Default::default()
        })
        .unwrap();
    drop(store);
    symlink(&other, work.join("escape")).unwrap();
    symlink(other.join("MESA.mp3"), work.join("link.mp3")).unwrap();

    let transport = Arc::new(RecordingTransport::new());
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    let mut seq = 0;
    let mut request = |body| {
        seq += 1;
        send(&daemon, epoch, seq, body);
    };
    let read = |path: &str| ClientBody::ReadMade {
        path: path.into(),
        at: 0,
        known: 0,
    };
    request(read("chat:first/earlier.mp3"));
    request(read("chat:first//mnt/data/old.wav"));
    request(read("chat:first/MESA.mp3"));
    request(read("chat:first//mnt/data/MESA-F5-A.wav"));
    request(ClientBody::OpenMade {
        path: "chat:first/Listen.html".into(),
    });
    request(ClientBody::SaveMade {
        path: "chat:first/MESA.zip".into(),
    });
    request(ClientBody::SaveMade {
        path: "chat:first//mnt/data/MESA-F5-A.wav".into(),
    });
    for path in [
        "chat:second/MESA.mp3",
        "chat:first/../other",
        "chat:first//workspace/project/MESA.zip",
        "chat:first//mnt/data/../../mesa.db",
        "chat:first/escape/MESA.mp3",
        "chat:first/link.mp3",
        "chat:first/unknown.zip",
        "chat:first//etc/passwd",
        "chat:first//mnt/database/x",
        "chat:first/.mesa/attachments/other/file",
        "MESA.zip",
    ] {
        request(ClientBody::SaveMade { path: path.into() });
    }
    request(ClientBody::SelectSession {
        session_id: "second".into(),
    });
    request(read("chat:first/MESA.mp3"));
    request(read("chat:second/earlier.mp3"));
    request(read("chat:second/MESA.mp3"));
    assert!(wait_for(
        || bodies(&transport)
            .iter()
            .filter(|body| matches!(body, DaemonBody::Made(_)))
            .count()
            == 7,
        Duration::from_secs(5)
    ));
    let pieces: Vec<_> = bodies(&transport)
        .into_iter()
        .filter_map(|body| match body {
            DaemonBody::Made(piece) => Some((piece.mime, piece.bytes)),
            _ => None,
        })
        .collect();
    assert_eq!(
        pieces,
        vec![
            ("audio/mpeg".into(), b"old".to_vec()),
            ("audio/wav".into(), b"WAVE".to_vec()),
            ("audio/mpeg".into(), b"first".to_vec()),
            ("audio/wav".into(), b"RIFF".to_vec()),
            (String::new(), Vec::new()),
            (String::new(), Vec::new()),
            ("audio/mpeg".into(), b"second".to_vec()),
        ]
    );
    let files: Vec<_> = transport
        .host_requests()
        .into_iter()
        .filter(|(what, _)| matches!(what.as_str(), "open_file" | "download_file"))
        .map(|(what, json)| {
            (
                what,
                serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            )
        })
        .collect();
    assert_eq!(files.len(), 3, "{files:?}");
    for ((what, asked), (action, path)) in files.iter().zip([
        ("open_file", work.join("Listen.html")),
        ("download_file", work.join("MESA.zip")),
        ("download_file", sandbox.join("MESA-F5-A.wav")),
    ]) {
        assert_eq!(what, action);
        assert_eq!(asked["path"], path.to_str().unwrap());
        assert_eq!(asked["name"], path.file_name().unwrap().to_str().unwrap());
    }
    daemon.shutdown();
}
