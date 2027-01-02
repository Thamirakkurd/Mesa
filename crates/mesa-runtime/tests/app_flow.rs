//! Host-only checks of Phase 1 app state, session CRUD and the key vault.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mesa_daemon::{MesaDaemon, RecordingTransport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AppPatch, AppSnapshot, ClientBody, ClientFrame,
    DaemonBody, ThinkingLevel,
};

const WAIT: Duration = Duration::from_secs(3);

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

fn patches(transport: &RecordingTransport) -> Vec<AppPatch> {
    bodies(transport)
        .into_iter()
        .filter_map(|body| match body {
            DaemonBody::AppPatch(patch) => Some(patch),
            _ => None,
        })
        .collect()
}

fn wait_for_patch(
    transport: &RecordingTransport,
    predicate: impl Fn(&AppPatch) -> bool,
    timeout: Duration,
) -> Option<AppPatch> {
    let started = Instant::now();
    loop {
        if let Some(patch) = patches(transport).into_iter().find(|p| predicate(p)) {
            return Some(patch);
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
    let created = wait_for_patch(
        &transport,
        |p| matches!(p, AppPatch::ActiveSession { session: Some(s), .. } if s.title == "New chat"),
        WAIT,
    )
    .expect("an active-session patch with the new session");
    let (session, active_id) = match &created {
        AppPatch::ActiveSession {
            active_session_id,
            session,
            ..
        } => (
            session.clone().expect("session row"),
            active_session_id.clone(),
        ),
        other => panic!("expected ActiveSession patch, got {other:?}"),
    };
    let id = session.id.clone();
    assert_eq!(session.provider_id, "anthropic");
    assert_eq!(session.thinking_level, ThinkingLevel::Low);
    assert_eq!(active_id.as_deref(), Some(id.as_str()));

    send(
        &daemon,
        epoch,
        2,
        ClientBody::RenameSession {
            session_id: id.clone(),
            title: "  Renamed chat  ".to_owned(),
        },
    );
    assert!(wait_for_patch(
        &transport,
        |p| matches!(p, AppPatch::SessionUpdated(s) if s.title == "Renamed chat"),
        WAIT,
    )
    .is_some());

    send(
        &daemon,
        epoch,
        3,
        ClientBody::DeleteSession {
            session_id: id.clone(),
        },
    );
    assert!(wait_for_patch(
        &transport,
        |p| matches!(p, AppPatch::SessionRemoved { session_id } if session_id == &id),
        WAIT,
    )
    .is_some());
    assert!(wait_for_patch(
        &transport,
        |p| matches!(
            p,
            AppPatch::ActiveSession {
                active_session_id: None,
                ..
            }
        ),
        WAIT,
    )
    .is_some());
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
    let with_session = wait_for_patch(
        &transport,
        |p| {
            matches!(p, AppPatch::ActiveSession { session: Some(s), .. }
                if s.project_id.as_deref() == Some(project.id.as_str()))
        },
        WAIT,
    )
    .expect("active-session patch for the session in the active project");
    let _ = with_session;

    send(
        &daemon,
        epoch,
        3,
        ClientBody::SelectProject {
            project_id: String::new(),
        },
    );
    wait_for_patch(
        &transport,
        |p| {
            matches!(
                p,
                AppPatch::ProjectSwitched {
                    active_project_id: None,
                    ..
                }
            )
        },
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
    let created = wait_for_patch(
        &transport,
        |p| matches!(p, AppPatch::ActiveSession { session: Some(s), .. } if s.title == "Switch me"),
        WAIT,
    )
    .expect("an active-session patch with the new session");
    let (row, id) = match &created {
        AppPatch::ActiveSession { session, .. } => {
            let row = session.clone().expect("session row");
            let id = row.id.clone();
            (row, id)
        }
        other => panic!("expected ActiveSession patch, got {other:?}"),
    };
    assert_eq!(row.provider_id, "anthropic");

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
    let switched = wait_for_patch(
        &transport,
        |p| {
            matches!(p, AppPatch::SessionUpdated(s)
                if s.id == id
                    && s.provider_id == "openai"
                    && s.model_id == "gpt-5"
                    && s.thinking_level == ThinkingLevel::High)
        },
        WAIT,
    )
    .expect("session row switched by SetSessionModel");
    let AppPatch::SessionUpdated(row) = switched else {
        unreachable!("wait_for_patch matched SessionUpdated");
    };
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
    assert!(wait_for_patch(
        &transport,
        |p| {
            matches!(p, AppPatch::ProviderUpdated(info)
                if info.config.provider_id == "openai" && info.has_api_key)
        },
        WAIT,
    )
    .is_some());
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
    assert!(wait_for_patch(
        &transport,
        |p| matches!(p, AppPatch::SettingChanged { key, value_json }
            if key == "has_git_pat" && value_json == "true"),
        WAIT,
    )
    .is_some());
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
    assert!(wait_for_patch(
        &transport,
        |p| matches!(p, AppPatch::SettingChanged { key, value_json }
            if key == "has_git_pat" && value_json == "false"),
        WAIT,
    )
    .is_some());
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

#[test]
fn multi_pick_stages_every_file_under_one_request_id() {
    let transport = Arc::new(RecordingTransport::new());
    let (dir, path) = db("multi_pick.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    wait_for_snapshot(&transport, |_| true, WAIT).expect("an app snapshot on attach");

    send(&daemon, epoch, 1, ClientBody::PickFile);
    let started = Instant::now();
    let id = loop {
        if let Some((_, id)) = transport
            .host_requests()
            .into_iter()
            .find(|(kind, _)| kind == "pick_file")
        {
            break id;
        }
        assert!(
            started.elapsed() < WAIT,
            "the pick request never reached the host"
        );
        thread::sleep(Duration::from_millis(10));
    };

    let attachments = |transport: &RecordingTransport| {
        bodies(transport)
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::AttachmentsUpdated { items } => Some(items.len()),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    };
    for name in ["one.txt", "two.txt"] {
        let file = dir.path().join(name);
        std::fs::write(&file, name).unwrap();
        daemon.report_file_picked(
            id.clone(),
            file.to_string_lossy().into_owned(),
            name.to_owned(),
            "text/plain".to_owned(),
        );
    }
    let started = Instant::now();
    while attachments(&transport) < 2 {
        assert!(started.elapsed() < WAIT, "both files should be staged");
        thread::sleep(Duration::from_millis(10));
    }

    // A reply for some other id stages nothing.
    let stale = dir.path().join("stale.txt");
    std::fs::write(&stale, "stale").unwrap();
    daemon.report_file_picked(
        "file-stale".to_owned(),
        stale.to_string_lossy().into_owned(),
        "stale.txt".to_owned(),
        "text/plain".to_owned(),
    );
    thread::sleep(Duration::from_millis(300));
    assert_eq!(attachments(&transport), 2);
    daemon.shutdown();
}

#[test]
fn import_skill_from_file_installs_and_cleans_up_staged_file() {
    let transport = Arc::new(RecordingTransport::new());
    let (dir, path) = db("skill_file_import.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    wait_for_snapshot(&transport, |_| true, WAIT).expect("an app snapshot on attach");

    send(&daemon, epoch, 1, ClientBody::ImportSkillFromFile);
    let started = Instant::now();
    let id = loop {
        if let Some((_, id)) = transport
            .host_requests()
            .into_iter()
            .find(|(kind, id)| kind == "pick_file" && id.starts_with("skill-"))
        {
            break id;
        }
        assert!(
            started.elapsed() < WAIT,
            "the skill pick request never reached the host"
        );
        thread::sleep(Duration::from_millis(10));
    };

    let staged = dir.path().join("SKILL.md");
    std::fs::write(
        &staged,
        concat!(
            "---\n",
            "name: My Local Skill\n",
            "description: Imported directly from disk.\n",
            "category: Rust\n",
            "tags:\n",
            "  - local\n",
            "  - md\n",
            "---\n\n",
            "# Steps\n\n- Do the thing.\n",
        ),
    )
    .unwrap();
    daemon.report_file_picked(
        id.clone(),
        staged.to_string_lossy().into_owned(),
        "SKILL.md".to_owned(),
        "text/markdown".to_owned(),
    );

    let started = Instant::now();
    let imported = loop {
        if let Some(summary) = bodies(&transport).into_iter().find_map(|body| match body {
            DaemonBody::AppPatch(mesa_proto::AppPatch::SkillUpdated(skill))
                if skill.slug == "my-local-skill" =>
            {
                Some(skill)
            }
            _ => None,
        }) {
            break summary;
        }
        assert!(started.elapsed() < WAIT, "imported skill never appeared");
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(imported.name, "My Local Skill");
    assert_eq!(imported.description, "Imported directly from disk.");
    assert_eq!(imported.category, "Rust");
    assert!(imported.source_url.is_empty());
    assert!(imported.enabled);
    assert!(!staged.exists(), "staged temp file should be deleted");

    // Inspect confirms the rendered SKILL.md was written to disk.
    send(
        &daemon,
        epoch,
        2,
        ClientBody::InspectSkill {
            slug: "my-local-skill".to_owned(),
        },
    );
    let started = Instant::now();
    let detail = loop {
        if let Some(detail) = bodies(&transport).into_iter().find_map(|body| match body {
            DaemonBody::SkillDetail(detail) if detail.slug == "my-local-skill" => Some(detail),
            _ => None,
        }) {
            break detail;
        }
        assert!(started.elapsed() < WAIT, "skill detail never arrived");
        thread::sleep(Duration::from_millis(10));
    };
    assert!(detail.raw_markdown.contains("# Steps"));

    // Picking a duplicate or malformed file reports a skills-scoped error notice.
    let bad = dir.path().join("bad.md");
    std::fs::write(&bad, "no frontmatter here").unwrap();
    daemon.report_file_picked(
        id,
        bad.to_string_lossy().into_owned(),
        "bad.md".to_owned(),
        "text/markdown".to_owned(),
    );
    let started = Instant::now();
    loop {
        let saw_error = bodies(&transport).into_iter().any(|body| {
            matches!(
                body,
                DaemonBody::Notice(notice)
                    if notice.scope == "skills" && !notice.ok && notice.text.contains("Invalid SKILL.md")
            )
        });
        if saw_error {
            break;
        }
        assert!(
            started.elapsed() < WAIT,
            "invalid file notice never arrived"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!bad.exists(), "invalid staged temp file should be deleted");

    daemon.shutdown();
}
