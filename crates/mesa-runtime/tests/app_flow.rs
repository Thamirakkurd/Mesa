//! Host-only checks of Phase 1 app state, session CRUD and the key vault.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mesa_daemon::{MesaDaemon, RecordingTransport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AppSnapshot, ClientBody, ClientFrame, DaemonBody,
    ThinkingLevel,
};

const WAIT: Duration = Duration::from_secs(3);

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

fn snapshots(transport: &RecordingTransport) -> Vec<AppSnapshot> {
    bodies(transport)
        .into_iter()
        .filter_map(|body| match body {
            DaemonBody::AppSnapshot(snapshot) => Some(snapshot),
            _ => None,
        })
        .collect()
}

fn wait_for_snapshot(
    transport: &RecordingTransport,
    predicate: impl Fn(&AppSnapshot) -> bool,
    timeout: Duration,
) -> Option<AppSnapshot> {
    let started = Instant::now();
    loop {
        if let Some(snapshot) = snapshots(transport).into_iter().find(|s| predicate(s)) {
            return Some(snapshot);
        }
        if started.elapsed() >= timeout {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn has_key(snapshot: &AppSnapshot, provider_id: &str) -> bool {
    snapshot
        .providers
        .iter()
        .any(|p| p.config.provider_id == provider_id && p.has_api_key)
}

fn titled(snapshot: &AppSnapshot, title: &str) -> bool {
    snapshot.sessions.iter().any(|s| s.title == title)
}

fn db(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    (dir, path)
}

#[test]
fn attach_replays_providers_and_daemon_sha() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("app_attach.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    daemon.attach_client();

    let snapshot =
        wait_for_snapshot(&transport, |_| true, WAIT).expect("an app snapshot on attach");
    // Five seeded providers plus the synthesized keyless `local-gguf` row
    // (disabled until a GGUF model is installed).
    assert_eq!(snapshot.providers.len(), 6);
    let local = snapshot
        .providers
        .iter()
        .find(|p| p.config.provider_id == "local-gguf")
        .expect("local-gguf synthesized row");
    assert!(!local.config.enabled);
    assert!(snapshot.providers.iter().all(|p| !p.has_api_key));
    assert!(!snapshot.daemon_sha.is_empty());
    assert!(snapshot.sessions.is_empty());
    daemon.shutdown();
}

#[test]
fn create_rename_and_delete_session_round_trip() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("app_sessions.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::CreateSession {
            title: String::new(),
            provider_id: "not-a-provider".to_owned(),
            model_id: "model-1".to_owned(),
            thinking_level: ThinkingLevel::Low,
        },
    );
    let created = wait_for_snapshot(&transport, |s| s.sessions.len() == 1, WAIT)
        .expect("a snapshot with the new session");
    let session = &created.sessions[0];
    let id = session.id.clone();
    assert_eq!(session.title, "New chat");
    assert_eq!(session.provider_id, "anthropic");
    assert_eq!(session.thinking_level, ThinkingLevel::Low);
    assert_eq!(created.active_session_id.as_deref(), Some(id.as_str()));

    send(
        &daemon,
        epoch,
        2,
        ClientBody::RenameSession {
            session_id: id.clone(),
            title: "  Renamed chat  ".to_owned(),
        },
    );
    assert!(wait_for_snapshot(&transport, |s| titled(s, "Renamed chat"), WAIT).is_some());

    send(
        &daemon,
        epoch,
        3,
        ClientBody::DeleteSession { session_id: id },
    );
    let deleted =
        wait_for_snapshot(&transport, |s| s.sessions.is_empty(), WAIT).expect("post-delete state");
    assert!(deleted.active_session_id.is_none());
    daemon.shutdown();
}

#[test]
fn project_create_select_and_delete_round_trip() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("app_projects.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::CreateProject {
            name: "My App!".to_owned(),
        },
    );
    let created =
        wait_for_snapshot(&transport, |s| s.projects.len() == 1, WAIT).expect("project snapshot");
    let project = &created.projects[0];
    assert_eq!(project.name, "My App!");
    assert_eq!(project.root_path, "my-app");
    assert_eq!(
        created.active_project_id.as_deref(),
        Some(project.id.as_str())
    );

    send(
        &daemon,
        epoch,
        2,
        ClientBody::CreateSession {
            title: String::new(),
            provider_id: "anthropic".to_owned(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::Off,
        },
    );
    let with_session = wait_for_snapshot(&transport, |s| s.sessions.len() == 1, WAIT)
        .expect("session in the active project");
    assert_eq!(
        with_session.sessions[0].project_id.as_deref(),
        Some(project.id.as_str())
    );

    send(
        &daemon,
        epoch,
        3,
        ClientBody::SelectProject {
            project_id: String::new(),
        },
    );
    wait_for_snapshot(
        &transport,
        |s| s.projects.len() == 1 && s.active_project_id.is_none(),
        WAIT,
    )
    .expect("cleared active project");

    send(
        &daemon,
        epoch,
        4,
        ClientBody::DeleteProject {
            project_id: project.id.clone(),
            delete_files: false,
        },
    );
    let deleted = wait_for_snapshot(
        &transport,
        |s| s.projects.is_empty() && s.sessions.len() == 1,
        WAIT,
    )
    .expect("deleted project");
    assert!(deleted
        .sessions
        .iter()
        .all(|session| session.project_id.is_none()));
    daemon.shutdown();
}

#[test]
fn header_model_switch_updates_the_session_row() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("app_model_switch.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::CreateSession {
            title: "Switch me".to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-sonnet-5-5".to_owned(),
            thinking_level: ThinkingLevel::Off,
        },
    );
    let created = wait_for_snapshot(&transport, |s| s.sessions.len() == 1, WAIT)
        .expect("a snapshot with the new session");
    let id = created.sessions[0].id.clone();
    assert_eq!(created.sessions[0].provider_id, "anthropic");

    send(
        &daemon,
        epoch,
        2,
        ClientBody::SetSessionModel {
            session_id: id.clone(),
            provider_id: "openai".to_owned(),
            model_id: "gpt-5".to_owned(),
            thinking_level: ThinkingLevel::High,
        },
    );
    let switched = wait_for_snapshot(
        &transport,
        |snapshot| {
            snapshot.sessions.iter().any(|session| {
                session.id == id
                    && session.provider_id == "openai"
                    && session.model_id == "gpt-5"
                    && session.thinking_level == ThinkingLevel::High
            })
        },
        WAIT,
    )
    .expect("session row switched by SetSessionModel");
    let row = switched.sessions.iter().find(|s| s.id == id).unwrap();
    assert_eq!(row.provider_id, "openai");
    assert_eq!(row.model_id, "gpt-5");
    daemon.shutdown();
}

#[test]
fn provider_key_is_vaulted_without_leaking_into_frames() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("app_keys.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::SetProviderApiKey {
            provider_id: "openai".to_owned(),
            api_key: "sk-test-SECRET".to_owned(),
        },
    );
    assert!(wait_for(
        || snapshots(&transport).iter().any(|s| has_key(s, "openai")),
        WAIT,
    ));
    assert!(transport
        .key_events()
        .contains(&("openai".to_owned(), true)));

    let needle: &[u8] = b"sk-test-SECRET";
    for frame in transport.frames() {
        assert!(!frame.windows(needle.len()).any(|window| window == needle));
    }
    daemon.shutdown();
}

#[test]
fn git_pat_is_persisted_as_a_secret_slot_and_never_echoed() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("app_git_pat.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    assert!(wait_for_snapshot(&transport, |_| true, WAIT).is_some());

    send(
        &daemon,
        epoch,
        1,
        ClientBody::SetGitPat {
            pat: "ghp_SECRET_VALUE".to_owned(),
        },
    );
    assert!(wait_for_snapshot(&transport, |snapshot| snapshot.has_git_pat, WAIT).is_some());
    assert!(transport
        .key_events()
        .contains(&("git_pat".to_owned(), true)));
    let needle: &[u8] = b"ghp_SECRET_VALUE";
    for frame in transport.frames() {
        assert!(!frame.windows(needle.len()).any(|window| window == needle));
    }

    send(
        &daemon,
        epoch,
        2,
        ClientBody::SetGitPat { pat: String::new() },
    );
    assert!(wait_for(
        || snapshots(&transport).last().is_some_and(|s| !s.has_git_pat),
        WAIT,
    ));
    assert!(transport
        .key_events()
        .contains(&("git_pat".to_owned(), false)));
    daemon.shutdown();
}

#[test]
fn host_key_load_republishes_status_without_re_persisting() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("app_key_load.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    daemon.attach_client();
    assert!(wait_for_snapshot(&transport, |_| true, WAIT).is_some());

    assert!(daemon.set_provider_key("gemini", "k"));
    assert!(!daemon.set_provider_key("not-a-provider", "k"));
    assert!(wait_for_snapshot(&transport, |s| has_key(s, "gemini"), WAIT).is_some());
    assert!(transport.key_events().is_empty());
    daemon.shutdown();
}
