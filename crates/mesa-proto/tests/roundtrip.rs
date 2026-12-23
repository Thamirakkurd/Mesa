//! Wire-format tests: every variant round-trips and lane offsets are exact.

use mesa_proto::*;

fn client(body: ClientBody) -> ClientFrame {
    ClientFrame {
        client_epoch: 0x0102_0304_0506_0708,
        seq: 7,
        body,
    }
}

fn daemon(body: DaemonBody) -> DaemonFrame {
    DaemonFrame {
        client_epoch: 0x0102_0304_0506_0708,
        seq: 11,
        body,
    }
}

fn header(lane: u8) -> Vec<u8> {
    let mut bytes = vec![lane];
    bytes.extend_from_slice(&1_234u64.to_le_bytes());
    bytes.extend_from_slice(&9u64.to_le_bytes());
    bytes
}

fn roundtrip_client(body: ClientBody) {
    let frame = client(body);
    let bytes = encode_client_frame(&frame).expect("client frame encodes");
    let decoded = decode_client_frame(&bytes).expect("client frame decodes");
    assert_eq!(decoded, frame);
}

fn roundtrip_daemon(body: DaemonBody) {
    let frame = daemon(body);
    let bytes = encode_daemon_frame(&frame).expect("daemon frame encodes");
    let decoded = decode_daemon_frame(&bytes).expect("daemon frame decodes");
    assert_eq!(decoded, frame);
}

fn client_err(bytes: &[u8]) -> ProtoError {
    decode_client_frame(bytes).expect_err("client frame fails")
}

fn daemon_err(bytes: &[u8]) -> ProtoError {
    decode_daemon_frame(bytes).expect_err("daemon frame fails")
}

fn truncated(err: ProtoError) -> (usize, usize) {
    match err {
        ProtoError::Truncated { needed, got } => (needed, got),
        other => panic!("expected Truncated, got {other:?}"),
    }
}

fn unknown_lane(err: ProtoError) -> u8 {
    match err {
        ProtoError::UnknownLane(lane) => lane,
        other => panic!("expected UnknownLane, got {other:?}"),
    }
}

fn lane_mismatch(err: ProtoError) -> u8 {
    match err {
        ProtoError::LaneMismatch(lane) => lane,
        other => panic!("expected LaneMismatch, got {other:?}"),
    }
}

#[test]
fn client_control_variants_round_trip() {
    roundtrip_client(ClientBody::StartChatFlood {
        tokens_per_sec: 1_000,
        max_tokens: 10_000,
    });
    roundtrip_client(ClientBody::StartPtyFlood { stream_id: 3 });
    roundtrip_client(ClientBody::StopFlood);
    roundtrip_client(ClientBody::TriggerSyntheticCrash);
    roundtrip_client(ClientBody::RequestSnapshot);
}

#[test]
fn ack_round_trip_and_exact_layout() {
    let frame = client(ClientBody::AckCredits(AckCredits {
        stream_id: 0x1122_3344,
        bytes: 0xAABB_CCDD,
    }));
    let bytes = encode_client_frame(&frame).expect("ack encodes");

    assert_eq!(bytes.len(), ACK_FRAME_LEN);
    assert_eq!(bytes[0], lane::ACK);
    assert_eq!(&bytes[1..9], &frame.client_epoch.to_le_bytes());
    assert_eq!(&bytes[9..HEADER_LEN], &frame.seq.to_le_bytes());
    assert_eq!(&bytes[17..21], &0x1122_3344u32.to_le_bytes());
    assert_eq!(&bytes[21..ACK_FRAME_LEN], &0xAABB_CCDDu32.to_le_bytes());
    let decoded = decode_client_frame(&bytes).expect("ack decodes");
    assert_eq!(decoded, frame);
}

#[test]
fn daemon_control_variants_round_trip() {
    let snapshot = StateSnapshot {
        runs: vec![RunSnapshot {
            run_id: 42,
            status: RunStatus::Interrupted,
            text: "```rust\nfn main() {}".to_owned(),
        }],
    };
    roundtrip_daemon(DaemonBody::StateSnapshot(snapshot));
    roundtrip_daemon(DaemonBody::ChatDeltaBatch(ChatDeltaBatch {
        run_id: 42,
        first_token: 17,
        token_count: 3,
        text: "hello world".to_owned(),
        sent_at_ms: 1_700_000_000_123,
    }));
    roundtrip_daemon(DaemonBody::StatsTick(StatsTick::default()));
    roundtrip_daemon(DaemonBody::StatsTick(StatsTick {
        chat_tokens_per_sec: 1_000,
        pty_bytes_per_sec: 2_000_000,
        pty_queue_depth: 12,
        pty_in_flight: 8,
        pty_window: 262_144,
        pty_pause_count: 4,
        outbound_queue_depth: 2,
        dropped_stale: 1,
        dropped_inbound: 3,
        crash_requests: 1,
    }));
}

#[test]
fn pty_chunk_round_trip_and_layout() {
    let chunk = PtyChunk {
        stream_id: 77,
        data: vec![0x1b, b'[', b'3', b'1', b'm', 0x00, 0xff],
    };
    let expected = chunk.data.clone();
    let frame = daemon(DaemonBody::PtyChunk(chunk));
    let bytes = encode_daemon_frame(&frame).expect("pty encodes");

    assert_eq!(bytes[0], lane::PTY);
    assert_eq!(&bytes[17..21], &77u32.to_le_bytes());
    assert_eq!(&bytes[PTY_DATA_OFFSET..], expected.as_slice());
    let decoded = decode_daemon_frame(&bytes).expect("pty decodes");
    assert_eq!(decoded, frame);
}

#[test]
fn control_lane_is_zero() {
    let client_frame = client(ClientBody::StopFlood);
    let client_bytes = encode_client_frame(&client_frame).expect("control encodes");
    assert_eq!(client_bytes[0], lane::CONTROL);

    let daemon_frame = daemon(DaemonBody::StatsTick(StatsTick::default()));
    let daemon_bytes = encode_daemon_frame(&daemon_frame).expect("control encodes");
    assert_eq!(daemon_bytes[0], lane::CONTROL);
}

#[test]
fn truncated_header_is_rejected() {
    assert_eq!(truncated(client_err(&[0; 5])), (HEADER_LEN, 5));
    assert_eq!(truncated(daemon_err(&[0; 5])), (HEADER_LEN, 5));
    assert_eq!(peek_epoch(&[0; 5]), None);
}

#[test]
fn unknown_lane_is_rejected() {
    let bytes = header(9);
    assert_eq!(unknown_lane(client_err(&bytes)), 9);
    assert_eq!(unknown_lane(daemon_err(&bytes)), 9);
}

#[test]
fn wrong_direction_lane_is_rejected() {
    let mut pty = header(lane::PTY);
    pty.extend_from_slice(&1u32.to_le_bytes());
    pty.extend_from_slice(b"x");
    assert_eq!(lane_mismatch(client_err(&pty)), lane::PTY);

    let mut ack = header(lane::ACK);
    ack.extend_from_slice(&1u32.to_le_bytes());
    ack.extend_from_slice(&1u32.to_le_bytes());
    assert_eq!(lane_mismatch(daemon_err(&ack)), lane::ACK);
}

#[test]
fn truncated_lane_payloads_are_rejected() {
    let short_ack = client_err(&header(lane::ACK));
    assert_eq!(truncated(short_ack), (ACK_FRAME_LEN, HEADER_LEN));

    let short_pty = daemon_err(&header(lane::PTY));
    assert_eq!(truncated(short_pty), (PTY_DATA_OFFSET, HEADER_LEN));
}

#[test]
fn app_patch_variants_round_trip() {
    let session = SessionSummary {
        id: "ses-1".to_owned(),
        title: "Kept".to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-test".to_owned(),
        thinking_level: ThinkingLevel::High,
        created_at_ms: 10,
        updated_at_ms: 20,
        project_id: Some("proj-1".to_owned()),
    };
    let message = ChatMessage {
        id: "msg-1".to_owned(),
        session_id: "ses-1".to_owned(),
        role: MessageRole::Assistant,
        content: "hello".to_owned(),
        thinking: "hmm".to_owned(),
        status: MessageStatus::Complete,
        error_text: None,
        input_tokens: Some(12),
        output_tokens: Some(3),
        created_at_ms: 15,
        attachment_names: Vec::new(),
        tool_trace: Vec::new(),
        thinking_steps: Vec::new(),
        tool_places: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    };
    let project = ProjectSummary {
        id: "proj-1".to_owned(),
        name: "Kept project".to_owned(),
        root_path: "kept-project".to_owned(),
        git_remote: String::new(),
        default_branch: "main".to_owned(),
        created_at_ms: 1,
        last_opened_at_ms: 2,
        auto_commit: Some(false),
    };
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::ActiveSession {
        active_session_id: Some("ses-1".to_owned()),
        session: Some(session.clone()),
        messages: vec![message],
        has_more: true,
        sectioned_runs: vec![SectionedRunSummary {
            id: "run-1".to_owned(),
            session_id: "ses-1".to_owned(),
            status: SectionedRunStatus::Failed,
            ..SectionedRunSummary::default()
        }],
        checkpoints: vec![TurnCheckpointSummary {
            message_id: "msg-1".to_owned(),
            session_id: "ses-1".to_owned(),
            files_changed: 2,
            insertions: 10,
            deletions: 3,
            ..TurnCheckpointSummary::default()
        }],
        table_runs: vec![TableRunSummary {
            id: "table-1".to_owned(),
            session_id: "ses-1".to_owned(),
            ..TableRunSummary::default()
        }],
    }));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::ActiveSession {
        active_session_id: None,
        session: None,
        messages: Vec::new(),
        has_more: false,
        sectioned_runs: Vec::new(),
        checkpoints: Vec::new(),
        table_runs: Vec::new(),
    }));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::ProjectSwitched {
        project: Some(project.clone()),
        active_project_id: Some("proj-1".to_owned()),
        sessions: vec![session.clone()],
    }));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::ProjectSwitched {
        project: None,
        active_project_id: None,
        sessions: Vec::new(),
    }));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::SettingChanged {
        key: "from_the_future".to_owned(),
        value_json: "55".to_owned(),
    }));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::ProviderUpdated(
        ProviderInfo {
            config: ProviderConfig {
                provider_id: "anthropic".to_owned(),
                display_name: "Anthropic".to_owned(),
                base_url: "https://api.anthropic.com".to_owned(),
                enabled: true,
                default_model: "claude-test".to_owned(),
                custom_models: vec!["extra".to_owned()],
            },
            catalog_models: vec!["catalog".to_owned()],
            model_names: vec![("model-1".to_owned(), "Model 1".to_owned())],
            has_api_key: true,
        },
    )));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::SessionUpdated(session)));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::SessionRemoved {
        session_id: "ses-1".to_owned(),
    }));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::ProjectUpdated(project)));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::SkillUpdated(SkillSummary {
        slug: "kept-skill".to_owned(),
        name: "Kept skill".to_owned(),
        description: "desc".to_owned(),
        category: "General".to_owned(),
        source_url: String::new(),
        enabled: true,
        has_scripts: true,
        has_references: false,
    })));
    roundtrip_daemon(DaemonBody::AppPatch(AppPatch::SkillRemoved {
        slug: "kept-skill".to_owned(),
    }));
}

#[test]
fn peek_epoch_reads_only_the_header() {
    let frame = client(ClientBody::RequestSnapshot);
    let bytes = encode_client_frame(&frame).expect("encodes");
    assert_eq!(peek_epoch(&bytes), Some(0x0102_0304_0506_0708));
    assert_eq!(peek_epoch(&bytes[..HEADER_LEN - 1]), None);
    assert_eq!(peek_epoch(&[]), None);
}
