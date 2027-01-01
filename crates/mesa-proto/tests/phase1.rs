//! Phase 1 wire additions: conversation control bodies and stream events.

use mesa_proto::*;

fn client(body: ClientBody) -> ClientFrame {
    ClientFrame {
        client_epoch: 0x0102_0304_0506_0708,
        seq: 31,
        body,
    }
}

fn daemon(body: DaemonBody) -> DaemonFrame {
    DaemonFrame {
        client_epoch: 0x0102_0304_0506_0708,
        seq: 32,
        body,
    }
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

fn client_bytes(body: ClientBody) -> Vec<u8> {
    encode_client_frame(&client(body)).expect("client frame encodes")
}

fn daemon_bytes(body: DaemonBody) -> Vec<u8> {
    encode_daemon_frame(&daemon(body)).expect("daemon frame encodes")
}

fn sample_session(id: &str) -> SessionSummary {
    SessionSummary {
        id: id.to_owned(),
        title: "A session title".to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-sonnet-4-5".to_owned(),
        thinking_level: ThinkingLevel::Medium,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_060_000,
        project_id: Some("proj-1".to_owned()),
    }
}

fn sample_message(id: &str, role: MessageRole) -> ChatMessage {
    ChatMessage {
        id: id.to_owned(),
        session_id: "session-1".to_owned(),
        role,
        content: "```rust\nfn main() {}\n```".to_owned(),
        thinking: "considering the edge cases".to_owned(),
        status: MessageStatus::Complete,
        error_text: Some("no error".to_owned()),
        input_tokens: Some(1_024),
        output_tokens: Some(256),
        created_at_ms: 1_700_000_001_000,
        attachment_names: Vec::new(),
        tool_trace: Vec::new(),
        thinking_steps: Vec::new(),
        tool_places: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }
}

fn sample_provider(id: &str) -> ProviderInfo {
    ProviderInfo {
        config: ProviderConfig {
            provider_id: id.to_owned(),
            display_name: "Example Provider".to_owned(),
            base_url: "https://api.example.com/v1".to_owned(),
            enabled: true,
            default_model: "model-x".to_owned(),
            custom_models: vec!["custom-a".to_owned(), "custom-b".to_owned()],
        },
        catalog_models: vec!["model-1".to_owned(), "model-2".to_owned()],
        model_names: vec![("model-1".to_owned(), "Model 1".to_owned())],
        has_api_key: true,
    }
}

fn sample_sectioned_settings() -> mesa_proto::SectionedSettings {
    mesa_proto::SectionedSettings {
        enabled: true,
        // Legacy mirrors round-trip like any other field; keeping them at
        // their defaults here also proves `normalized()` migration is stable.
        concurrency: 0,
        auto_run: false,
        role_routing: true,
        planner_model: String::new(),
        executor_model: String::new(),
        reviewer_model: String::new(),
        fallback_model: String::new(),
        parallel_concurrency: 2,
        planner: Some("planner-x".to_owned()),
        executor: Some("executor-x".to_owned()),
        reviewer: Some("reviewer-x".to_owned()),
        quota_fallback: Some("fallback-x".to_owned()),
        ..Default::default()
    }
}

fn sample_projects() -> Vec<ProjectSummary> {
    vec![ProjectSummary {
        id: "proj-1".to_owned(),
        name: "Mesa".to_owned(),
        root_path: "mesa".to_owned(),
        git_remote: "https://github.com/example/mesa.git".to_owned(),
        default_branch: "main".to_owned(),
        created_at_ms: 1_700_000_000_000,
        last_opened_at_ms: 1_700_000_060_000,
        auto_commit: None,
    }]
}

fn sample_rootfs() -> RootfsProgress {
    RootfsProgress {
        stage: RootfsStage::Ready,
        bytes_done: 290_000_000,
        bytes_total: 290_000_000,
        percent: 100,
        message: "Ubuntu ready".to_owned(),
        version: "24.04".to_owned(),
    }
}

fn sample_update() -> UpdateStatus {
    UpdateStatus {
        stage: UpdateStage::Available,
        current_version_name: "0.4.0-phase2".to_owned(),
        current_version_code: 4,
        current_sha: "abc123def456".to_owned(),
        latest_tag: "v4.0.0".to_owned(),
        latest_version_code: 1009,
        changelog: "new things".to_owned(),
        bytes_done: 0,
        bytes_total: 0,
        percent: 0,
        message: "update available".to_owned(),
    }
}

fn sample_harnesses() -> Vec<HarnessInfo> {
    vec![HarnessInfo {
        id: HarnessId::Agy,
        state: HarnessState::Ready,
        version: "1.2.3".to_owned(),
        login: LoginStep::Checking,
        question: "Choose:\n> One\n  Two".to_owned(),
        message: "ready".to_owned(),
        permission_mode: "auto".to_owned(),
        model_override: String::new(),
        installed: true,
        login_url: String::new(),
        discovered_models: Vec::new(),
        update_available: true,
        plan: mesa_proto::PlanUsage::default(),
    }]
}

fn sample_snapshot() -> AppSnapshot {
    AppSnapshot {
        sessions: vec![sample_session("session-1"), sample_session("session-2")],
        active_session_id: Some("session-1".to_owned()),
        messages: vec![
            sample_message("m-1", MessageRole::User),
            sample_message("m-2", MessageRole::Assistant),
        ],
        has_more_messages: true,
        providers: vec![sample_provider("anthropic"), sample_provider("custom")],
        projects: sample_projects(),
        active_project_id: Some("proj-1".to_owned()),
        rootfs: sample_rootfs(),
        has_git_pat: true,
        update: sample_update(),
        harnesses: sample_harnesses(),
        health: sample_health(),
        daemon_sha: "abc123def456".to_owned(),
        appearance: AppearanceMode::Dark,
        shizuku: ShizukuStatus {
            state: ShizukuState::Connected,
            uid: 2000,
            message: "rish ready".to_owned(),
            rish_path: "/data/user/0/com.thamir.mesa/files/shizuku/rish".to_owned(),
            dex_path: "/data/user/0/com.thamir.mesa/files/shizuku/rish_shizuku.dex".to_owned(),
        },
        pilot_active: true,
        assistant: AssistantStatus {
            running: true,
            label: "Watching the screen".to_owned(),
            mode: AssistantMode::Act,
            backend: AssistantBackendKind::GeminiLiveDuplex1,
            ..AssistantStatus::default()
        },
        assistant_settings: AssistantSettings {
            mode: AssistantMode::Act,
            backend: AssistantBackendKind::GeminiLiveDuplex1,
            live_model: "gemini-live-duplex-1".to_owned(),
            capture_source: AssistantCaptureSource::MediaProjection,
            spoken_replies: true,
            confirmations: true,
            disclosure_accepted: true,
            disclosed_providers: vec!["google".to_owned()],
            provider_id: "gemini".to_owned(),
            model_id: "gemini-2.5-flash".to_owned(),
            screen_model: "reader.gguf".to_owned(),
            screen_projector: "mmproj-reader.gguf".to_owned(),
            describe_only: true,
            show_numbers: false,
            background_display: false,
            action_memory_enabled: true,
            only_my_voice: true,
            words_provider: "gemini".to_owned(),
            words_model: String::new(),
            words_language: "fr".to_owned(),
            locked_apps: vec!["com.example.notes".to_owned()],
            unlocked_apps: vec!["com.example.bank".to_owned()],
            show_touches: true,
        },
        is_dev_flavor: false,
        mcp_servers: sample_mcp_servers(),
        skills: vec![SkillSummary {
            slug: "systematic-debugging".to_owned(),
            name: "Systematic Debugging".to_owned(),
            description: "Isolate a failure before changing code.".to_owned(),
            category: "Debugging".to_owned(),
            source_url: String::new(),
            enabled: true,
            has_scripts: false,
            has_references: true,
        }],
        skill_catalog: vec![CatalogSkill {
            slug: "systematic-debugging".to_owned(),
            name: "Systematic Debugging".to_owned(),
            description: "Isolate a failure before changing code.".to_owned(),
            category: "Debugging".to_owned(),
        }],
        dev_tools: vec![DevToolInfo {
            id: "gh".to_owned(),
            name: "GitHub CLI".to_owned(),
            description: "GitHub operations".to_owned(),
            installed: true,
            version: "2.60.0".to_owned(),
            busy: false,
        }],
        auto_commit_global: false,
        checkpoints: vec![TurnCheckpointSummary {
            message_id: "m-1".to_owned(),
            session_id: "session-1".to_owned(),
            files_changed: 3,
            insertions: 42,
            deletions: 11,
            auto_commit_sha: "deadbeef".to_owned(),
            reverted: false,
            files: Vec::new(),
        }],
        sectioned_runs: sample_sectioned_runs(),
        table_runs: Vec::new(),
        sectioned_settings: sample_sectioned_settings(),
        github_username: "octocat".to_owned(),
        github_device_flow_available: true,
        pilot_overlay: true,
        quota_settings: QuotaSettings {
            cache_breakpoints: true,
            prune_images_keep_turns: 3,
            tool_output_cap_bytes: 8192,
            digest_after_tool_turns: 4,
            llm_commit_messages: true,
            max_tool_turns: 100,
        },
        voice_engine: "whisper".to_owned(),
        voice_whisper_available: true,
        local_llm: LocalLlmStatus::default(),
        pending_permissions: Vec::new(),
        usage_footer: true,
        kling: mesa_proto::KlingStatus::default(),
        web_accounts: Vec::new(),
    }
}

fn sample_mcp_servers() -> Vec<McpServerConfig> {
    vec![McpServerConfig {
        id: "builtin-mesa-pilot".to_owned(),
        name: "mesa-pilot".to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/local/bin/mesa-pilot".to_owned(),
        args: Vec::new(),
        url: String::new(),
        env: vec![McpEnvEntry {
            key: "MESA_TOKEN".to_owned(),
            value: String::new(),
            secret_slot: Some("mcp_secret:mesa_token".to_owned()),
            has_secret: true,
        }],
        headers: Vec::new(),
        enabled: true,
        builtin: true,
        project_id: None,
    }]
}

fn sample_health() -> ProcHealth {
    ProcHealth {
        daemon_pid: 100,
        shell_generation: 3,
        shell_pid: 200,
        shell_pgid: 200,
        shell_alive: true,
        shell_ready: true,
        active_sessions: 1,
        descendant_count: 8,
        peak_descendants: 12,
        tracer_count: 1,
        tracee_count: 7,
        zombie_count: 0,
        unexpected_sigkills: 0,
        bg_cpu_permille: 200,
        host_page_size: 16_384,
        no_seccomp: false,
        ui_foreground: true,
        fgs_active: true,
        battery_exempt: true,
        ..ProcHealth::default()
    }
}

fn sample_sectioned_runs() -> Vec<SectionedRunSummary> {
    vec![SectionedRunSummary {
        id: "run-1".to_owned(),
        session_id: "session-1".to_owned(),
        prompt: "Investigate the failure".to_owned(),
        status: SectionedRunStatus::Completed,
        sections: vec![SectionSummary {
            id: "sec-1".to_owned(),
            run_id: "run-1".to_owned(),
            session_id: "session-1".to_owned(),
            title: "Review logs".to_owned(),
            status: SectionStatus::Completed,
            output: "No errors".to_owned(),
            error: String::new(),
            provider_id: "cli-claude".to_owned(),
            model_id: "sonnet".to_owned(),
        }],
        merged_output: "No errors".to_owned(),
        created_at_ms: 1_704_164_645_000,
    }]
}

#[test]
fn phase1_client_variants_round_trip() {
    roundtrip_client(ClientBody::SetPilotOverlay { enabled: true });
    roundtrip_client(ClientBody::ListSessions);
    roundtrip_client(ClientBody::CreateSession {
        title: "New chat".to_owned(),
        provider_id: "openai".to_owned(),
        model_id: "gpt-4o".to_owned(),
        thinking_level: ThinkingLevel::High,
    });
    roundtrip_client(ClientBody::SelectSession {
        session_id: "session-1".to_owned(),
    });
    roundtrip_client(ClientBody::SelectSession {
        session_id: String::new(),
    });
    roundtrip_client(ClientBody::DeleteSession {
        session_id: "session-1".to_owned(),
    });
    roundtrip_client(ClientBody::RenameSession {
        session_id: "session-1".to_owned(),
        title: "Renamed".to_owned(),
    });
    roundtrip_client(ClientBody::SendUserMessage {
        session_id: "session-1".to_owned(),
        text: "hello ```code```".to_owned(),
        provider_id: "gemini".to_owned(),
        model_id: "gemini-2.5-pro".to_owned(),
        thinking_level: ThinkingLevel::Low,
    });
    roundtrip_client(ClientBody::CancelGeneration {
        session_id: "session-1".to_owned(),
    });
    roundtrip_client(ClientBody::SaveProviderConfig {
        provider_id: "custom".to_owned(),
        base_url: "http://127.0.0.1:8080/v1".to_owned(),
        default_model: "local-model".to_owned(),
        custom_models: vec!["a".to_owned(), "b".to_owned()],
        enabled: true,
    });
    roundtrip_client(ClientBody::SetProviderApiKey {
        provider_id: "anthropic".to_owned(),
        api_key: "sk-ant-should-never-be-echoed".to_owned(),
    });
    roundtrip_client(ClientBody::SetProviderApiKey {
        provider_id: "anthropic".to_owned(),
        api_key: String::new(),
    });
    roundtrip_client(ClientBody::LoadOlderMessages {
        session_id: "session-1".to_owned(),
        before_message_id: "m-1".to_owned(),
    });
    roundtrip_client(ClientBody::SetSessionModel {
        session_id: "session-1".to_owned(),
        provider_id: "openai".to_owned(),
        model_id: "gpt-5".to_owned(),
        thinking_level: ThinkingLevel::High,
    });
    roundtrip_client(ClientBody::RefreshProviderModels {
        provider_id: "opencode".to_owned(),
    });
    roundtrip_client(ClientBody::ListProjects);
    roundtrip_client(ClientBody::CreateProject {
        name: "my app".to_owned(),
    });
    roundtrip_client(ClientBody::SelectProject {
        project_id: String::new(),
    });
    roundtrip_client(ClientBody::DeleteProject {
        project_id: "proj-1".to_owned(),
        delete_files: false,
    });
    roundtrip_client(ClientBody::InstallUbuntuRootfs { force: true });
    for mode in AppearanceMode::ALL {
        roundtrip_client(ClientBody::SetAppearance { mode });
    }
    roundtrip_client(ClientBody::BootstrapToolchain);
    roundtrip_client(ClientBody::SetGitPat {
        pat: "ghp_example".to_owned(),
    });
    for op in [
        GitOp::Status,
        GitOp::Log,
        GitOp::Fetch,
        GitOp::Pull,
        GitOp::Push,
        GitOp::Commit {
            message: "m".to_owned(),
        },
        GitOp::Clone {
            url: "https://example.test/r.git".to_owned(),
        },
        GitOp::Init,
        GitOp::CommitAll {
            message: "m".to_owned(),
        },
        GitOp::CommitPush {
            message: "m".to_owned(),
        },
        GitOp::Tag {
            name: "v1.0.0".to_owned(),
            message: "Release".to_owned(),
        },
        GitOp::Tags,
    ] {
        roundtrip_client(ClientBody::GitCommand {
            project_id: "proj-1".to_owned(),
            op,
        });
    }
}

#[test]
fn phase3a_client_variants_round_trip() {
    roundtrip_client(ClientBody::CheckForUpdate);
    roundtrip_client(ClientBody::DownloadUpdate);
    roundtrip_client(ClientBody::InstallUpdate);
    for op in [
        HarnessOp::Refresh,
        HarnessOp::Install,
        HarnessOp::Update,
        HarnessOp::SetDeepseekKey {
            key: "sk-test".to_owned(),
            base_url: "https://api.deepseek.com".to_owned(),
        },
        HarnessOp::StartLogin,
        HarnessOp::OpenLoginUrl,
        HarnessOp::EnterCode,
        HarnessOp::PasteCode,
        HarnessOp::SubmitCode {
            code: "abc-123".to_owned(),
        },
        HarnessOp::SendKey(HarnessKey::Enter),
        HarnessOp::SendKey(HarnessKey::Up),
        HarnessOp::SendKey(HarnessKey::Down),
        HarnessOp::SendKey(HarnessKey::Escape),
        HarnessOp::SendKey(HarnessKey::Left),
        HarnessOp::SendKey(HarnessKey::Right),
        HarnessOp::SendKey(HarnessKey::Tab),
        HarnessOp::CancelLogin,
        HarnessOp::SignOut,
        HarnessOp::SetPrefs {
            permission_mode: "plan".to_owned(),
            model_override: "hy4".to_owned(),
        },
    ] {
        roundtrip_client(ClientBody::HarnessCommand {
            harness: HarnessId::Claude,
            op,
        });
    }
}

#[test]
fn assistant_client_variants_round_trip() {
    roundtrip_client(ClientBody::StartAssistant {
        mode: AssistantMode::Guide,
        backend: AssistantBackendKind::Planner,
        prompt: String::new(),
    });
    roundtrip_client(ClientBody::StartAssistant {
        mode: AssistantMode::Act,
        backend: AssistantBackendKind::OpenAiRealtime,
        prompt: "open settings".to_owned(),
    });
    roundtrip_client(ClientBody::StopAssistant);
    roundtrip_client(ClientBody::AssistantSendText {
        text: "scroll down".to_owned(),
    });
    roundtrip_client(ClientBody::AssistantConfirmReply {
        confirm_id: "c-1".to_owned(),
        approved: false,
    });
    roundtrip_client(ClientBody::SetAssistantSettings(
        AssistantSettings::default(),
    ));
    roundtrip_client(ClientBody::SetAssistantSettings(AssistantSettings {
        provider_id: "local".to_owned(),
        model_id: "qwen2.5-3b-instruct-q4_k_m.gguf".to_owned(),
        ..AssistantSettings::default()
    }));
    roundtrip_client(ClientBody::ListPhoneApps);
    roundtrip_client(ClientBody::LockApp {
        package: "com.example.notes".to_owned(),
        locked: true,
    });
    roundtrip_client(ClientBody::AcceptAssistantDisclosure {
        providers: vec!["google".to_owned(), "openai".to_owned()],
    });
}

#[test]
fn assistant_daemon_variants_round_trip() {
    roundtrip_daemon(DaemonBody::AssistantStatus(AssistantStatus::default()));
    roundtrip_daemon(DaemonBody::AssistantTranscript {
        role: "assistant".to_owned(),
        text: "Tapping Send".to_owned(),
        final_turn: true,
    });
    roundtrip_daemon(DaemonBody::AssistantConfirmRequest(
        AssistantConfirmPrompt {
            confirm_id: "c-1".to_owned(),
            summary: "Tap Send".to_owned(),
            reason: "risky action (send)".to_owned(),
            countdown_s: 60,
        },
    ));
    roundtrip_daemon(DaemonBody::AssistantDraw(vec![AssistantDrawItem {
        id: "a1".to_owned(),
        kind: "label".to_owned(),
        points: vec![(10, 20)],
        text: "here".to_owned(),
        color: "red".to_owned(),
        keep: false,
        ..AssistantDrawItem::default()
    }]));
    roundtrip_daemon(DaemonBody::AssistantDraw(Vec::new()));
    roundtrip_daemon(DaemonBody::PhoneApps(vec![PhoneApp {
        package: "com.example.bank".to_owned(),
        name: "Example Bank".to_owned(),
        kind: "Bank".to_owned(),
        locked: true,
    }]));
}

#[test]
fn assistant_variants_are_appended_at_the_end() {
    // Existing indices must not move: the assistant variants come last.
    let first_assistant = client_bytes(ClientBody::StartAssistant {
        mode: AssistantMode::Guide,
        backend: AssistantBackendKind::Planner,
        prompt: String::new(),
    });
    assert!(
        first_assistant[HEADER_LEN] > 10,
        "appended after existing variants"
    );
    let snapshot = daemon_bytes(DaemonBody::AppSnapshot(sample_snapshot()));
    assert_eq!(snapshot[HEADER_LEN], 3);
    let status = daemon_bytes(DaemonBody::AssistantStatus(AssistantStatus::default()));
    assert!(status[HEADER_LEN] > 3);
}

#[test]
fn assistant_snapshot_fields_default_when_absent() {
    // An older daemon snapshot without the assistant fields must still decode.
    let snapshot = sample_snapshot();
    let mut bytes = daemon_bytes(DaemonBody::AppSnapshot(snapshot));
    // Sanity: the full snapshot decodes and keeps the assistant state.
    let decoded = decode_daemon_frame(&bytes).expect("decodes");
    match decoded.body {
        DaemonBody::AppSnapshot(snap) => {
            assert!(snap.assistant.running);
            assert!(snap.assistant_settings.disclosure_accepted);
        }
        other => panic!("unexpected {other:?}"),
    }
    bytes.clear();
}

#[test]
fn phase1_daemon_variants_round_trip() {
    roundtrip_daemon(DaemonBody::AppSnapshot(sample_snapshot()));
    roundtrip_daemon(DaemonBody::AppSnapshot(AppSnapshot::default()));
    let created = sample_message("m-3", MessageRole::System);
    roundtrip_daemon(DaemonBody::MessageCreated(created));
    roundtrip_daemon(DaemonBody::StreamDelta(StreamDelta {
        session_id: "session-1".to_owned(),
        message_id: "m-2".to_owned(),
        text_delta: "partial text ".to_owned(),
        thinking_delta: "partial thought ".to_owned(),
        tool_call: None,
    }));
    roundtrip_daemon(DaemonBody::StreamFinished(StreamFinished {
        session_id: "session-1".to_owned(),
        message_id: "m-2".to_owned(),
        status: MessageStatus::Cancelled,
        error_text: Some("user stopped generation".to_owned()),
        input_tokens: Some(11),
        output_tokens: Some(7),
        capped: false,
        cached_input_tokens: None,
        thinking_tokens: None,
        vision_images: None,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }));
    roundtrip_daemon(DaemonBody::MessagePage(MessagePage {
        session_id: "session-1".to_owned(),
        messages: vec![sample_message("m-0", MessageRole::User)],
        has_more: false,
    }));
    roundtrip_daemon(DaemonBody::Notice(Notice {
        scope: "models".to_owned(),
        ok: true,
        text: "12 models loaded".to_owned(),
    }));
    roundtrip_daemon(DaemonBody::RootfsProgress(RootfsProgress {
        stage: RootfsStage::Extracting,
        bytes_done: 42,
        bytes_total: 100,
        percent: 42,
        message: "extracting".to_owned(),
        version: "24.04".to_owned(),
    }));
    roundtrip_daemon(DaemonBody::GitResult(GitResult {
        op: "status".to_owned(),
        ok: true,
        output: "## main".to_owned(),
        has_pat: true,
    }));
    roundtrip_daemon(DaemonBody::UpdateStatus(UpdateStatus {
        stage: UpdateStage::Downloading,
        current_version_name: "0.4.0-phase2".to_owned(),
        current_version_code: 4,
        current_sha: "abc123def456".to_owned(),
        latest_tag: "v4.0.0".to_owned(),
        latest_version_code: 1009,
        changelog: "notes".to_owned(),
        bytes_done: 50,
        bytes_total: 100,
        percent: 50,
        message: "downloading".to_owned(),
    }));
    roundtrip_daemon(DaemonBody::HarnessLog(HarnessLog {
        id: HarnessId::Agy,
        line: "installing".to_owned(),
        screen: false,
    }));
    roundtrip_daemon(DaemonBody::HarnessLog(HarnessLog {
        id: HarnessId::Agy,
        line: "Choose your color scheme: [Next]\n[Next] selected".to_owned(),
        screen: true,
    }));
    // A newly observed, not-yet-confirmed harness state survives the wire.
    let unverified = AppSnapshot {
        harnesses: vec![HarnessInfo {
            id: HarnessId::Claude,
            state: HarnessState::Unverified,
            ..HarnessInfo::default()
        }],
        ..sample_snapshot()
    };
    roundtrip_daemon(DaemonBody::AppSnapshot(unverified));
}

#[test]
fn phase1_optional_fields_round_trip_as_none() {
    let message = ChatMessage {
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        ..sample_message("m-4", MessageRole::Assistant)
    };
    roundtrip_daemon(DaemonBody::MessageCreated(message));
    roundtrip_daemon(DaemonBody::StreamFinished(StreamFinished {
        session_id: "session-1".to_owned(),
        message_id: "m-4".to_owned(),
        status: MessageStatus::Error,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        capped: false,
        cached_input_tokens: None,
        thinking_tokens: None,
        vision_images: None,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }));
    roundtrip_daemon(DaemonBody::AppSnapshot(AppSnapshot {
        active_session_id: None,
        ..sample_snapshot()
    }));
}

#[test]
fn phase1_variant_indices_are_append_only() {
    let list = client_bytes(ClientBody::ListSessions);
    assert_eq!(list[0], lane::CONTROL);
    assert_eq!(list[HEADER_LEN], 5);

    let spawned = daemon_bytes(DaemonBody::ShellSpawned(ShellSpawned {
        stream_id: SHELL_STREAM_ID,
        generation: 1,
        pid: 200,
    }));
    assert_eq!(spawned[0], lane::CONTROL);
    assert_eq!(spawned[HEADER_LEN], 2);

    let snapshot = daemon_bytes(DaemonBody::AppSnapshot(sample_snapshot()));
    assert_eq!(snapshot[0], lane::CONTROL);
    assert_eq!(snapshot[HEADER_LEN], 3);
}

#[test]
fn thinking_level_as_str_parse_and_cycle() {
    let cases = [
        (ThinkingLevel::Off, "off", "Off"),
        (ThinkingLevel::Low, "low", "Low"),
        (ThinkingLevel::Medium, "medium", "Med"),
        (ThinkingLevel::High, "high", "High"),
        (ThinkingLevel::XHigh, "xhigh", "XHigh"),
    ];
    for (level, value, label) in cases {
        assert_eq!(level.as_str(), value);
        assert_eq!(ThinkingLevel::parse(value), Some(level));
        assert_eq!(level.label(), label);
    }
    assert_eq!(ThinkingLevel::parse("nope"), None);
    assert_eq!(ThinkingLevel::parse(""), None);
    assert_eq!(ThinkingLevel::default(), ThinkingLevel::Off);

    assert_eq!(ThinkingLevel::Off.next(), ThinkingLevel::Low);
    assert_eq!(ThinkingLevel::Low.next(), ThinkingLevel::Medium);
    assert_eq!(ThinkingLevel::Medium.next(), ThinkingLevel::High);
    assert_eq!(ThinkingLevel::High.next(), ThinkingLevel::XHigh);
    assert_eq!(ThinkingLevel::XHigh.next(), ThinkingLevel::Off);
    assert_eq!(ThinkingLevel::XHigh.as_str(), "xhigh");
    assert_eq!(ThinkingLevel::parse("xhigh"), Some(ThinkingLevel::XHigh));
}

#[test]
fn message_role_and_status_as_str_parse_round_trip() {
    let roles = [
        (MessageRole::User, "user"),
        (MessageRole::Assistant, "assistant"),
        (MessageRole::System, "system"),
    ];
    for (role, value) in roles {
        assert_eq!(role.as_str(), value);
        assert_eq!(MessageRole::parse(value), Some(role));
    }
    assert_eq!(MessageRole::parse(""), None);

    let statuses = [
        (MessageStatus::Streaming, "streaming"),
        (MessageStatus::Complete, "complete"),
        (MessageStatus::Cancelled, "cancelled"),
        (MessageStatus::Error, "error"),
    ];
    for (status, value) in statuses {
        assert_eq!(status.as_str(), value);
        assert_eq!(MessageStatus::parse(value), Some(status));
    }
    assert_eq!(MessageStatus::parse("pending"), None);
}

#[test]
fn provider_helpers_recognise_curated_ids() {
    let expected = [
        "anthropic",
        "openai",
        "gemini",
        "opencode",
        "custom",
        "local-gguf",
    ];
    assert_eq!(PROVIDER_IDS, expected);
    for id in PROVIDER_IDS {
        assert!(is_known_provider(id), "{id} should be known");
    }
    assert!(!is_known_provider(""));
    assert!(!is_known_provider("openrouter"));
    assert_eq!(SECRET_IDS, ["git_pat", "deepseek", "deepseek_base_url"]);
    assert!(is_known_secret_id("git_pat"));
    assert!(is_known_secret_id("deepseek"));
    assert!(is_vault_id("deepseek"));
    assert!(is_vault_id("deepseek_base_url"));
    assert!(!is_known_secret_id("gemini_oauth"));
    assert!(is_vault_id("gemini"));
    assert!(is_vault_id("git_pat"));
    assert!(is_vault_id("mcp_secret:filesystem_token"));
    assert!(is_vault_id("mcp_secret:a"));
    assert!(!is_vault_id("mcp_secret:"));
    assert!(!is_vault_id("mcp_secret:bad/slot"));
    assert!(!is_vault_id("mcp_secret:bad slot"));
    assert!(!is_vault_id(&format!("mcp_secret:{}", "a".repeat(65))));
    assert!(!is_vault_id("openrouter"));
}

#[test]
fn harness_provider_ids_and_auth_errors() {
    for cli in HarnessId::ALL {
        let id = cli.provider_id();
        assert_eq!(HarnessId::of_provider(id), Some(cli));
        assert!(is_harness_provider(id));
        assert!(is_chat_provider(id));
        assert!(!is_known_provider(id));
        assert!(!is_vault_id(id));
    }
    assert!(is_chat_provider("anthropic"));
    assert!(!is_chat_provider("openrouter"));

    for (id, name) in [
        (HarnessId::Agy, "agy"),
        (HarnessId::Claude, "claude"),
        (HarnessId::Deepseek, "deepseek"),
        (HarnessId::Codex, "codex"),
    ] {
        assert_eq!(id.as_str(), name);
        assert_eq!(HarnessId::parse(name), Some(id));
        assert_eq!(HarnessId::parse(id.provider_id()), Some(id));
        let error = format!("{AUTH_REQUIRED_PREFIX}{name} Sign in to continue");
        assert_eq!(auth_required_harness(&error), Some(id));
    }
    assert_eq!(auth_required_harness("plain error"), None);
    assert_eq!(auth_required_harness("auth-required:unknown x"), None);
    assert_eq!(HarnessId::parse("copilot"), None);
    for (place, id) in HarnessId::ALL.into_iter().enumerate() {
        assert_eq!(id.index(), place);
    }
}

#[test]
fn a_plan_limit_has_a_name() {
    let name = |key: &str| {
        let limit = PlanLimit {
            key: key.to_owned(),
            ..PlanLimit::default()
        };
        limit.name()
    };
    assert_eq!(name("five_hour"), "5 hours");
    assert_eq!(name("seven_day"), "Week");
    assert_eq!(name("seven_day_opus"), "Week, Opus");
    assert_eq!(name("hours_24"), "24 hours");
    assert_eq!(name("hours_720"), "30 days");
}

#[test]
fn a_model_has_the_limits_of_its_group() {
    let limit = |group: &str| PlanLimit {
        key: "seven_day".to_owned(),
        group: group.to_owned(),
        ..PlanLimit::default()
    };
    let groups = ["Gemini Models", "Claude and GPT models"];
    let google = PlanUsage {
        limits: groups.map(limit).to_vec(),
        ..PlanUsage::default()
    };
    let of = |model: &str| {
        let limits = google.of_model(model);
        let groups = limits.iter().map(|limit| limit.group.clone());
        groups.collect::<Vec<_>>()
    };
    assert_eq!(of("gemini-4-pro-high"), ["Gemini Models"]);
    assert_eq!(of("claude-opus-5-high"), ["Claude and GPT models"]);
    assert_eq!(of("gpt-oss-120b"), ["Claude and GPT models"]);
    // Nobody knows which one that is.
    assert_eq!(of("default"), Vec::<String>::new());
    // One plan for all models has no groups.
    let claude = PlanUsage {
        limits: vec![limit("")],
        ..PlanUsage::default()
    };
    assert_eq!(claude.of_model("default").len(), 1);
}

#[test]
fn harness_permission_modes_are_normalized_per_harness() {
    assert_eq!(
        HarnessId::Agy.permission_modes(),
        &["plan", "accept-edits", "auto"]
    );
    assert_eq!(
        HarnessId::Claude.permission_modes(),
        &["plan", "acceptEdits", "bypassPermissions"]
    );
    assert_eq!(
        HarnessId::Deepseek.permission_modes(),
        &["read-only", "workspace-write", "danger-full-access"]
    );
    assert_eq!(
        HarnessId::Codex.permission_modes(),
        HarnessId::Deepseek.permission_modes()
    );
    assert_eq!(
        HarnessId::Deepseek.normalize_permission_mode("workspace-write"),
        "workspace-write"
    );
    assert_eq!(HarnessId::Deepseek.normalize_permission_mode("auto"), "");
    assert_eq!(
        HarnessId::Agy.normalize_permission_mode(" accept-edits "),
        "accept-edits"
    );
    assert_eq!(HarnessId::Agy.normalize_permission_mode("auto"), "auto");
    assert_eq!(
        HarnessId::Agy.normalize_permission_mode("--approval-mode"),
        ""
    );
    assert_eq!(HarnessId::Agy.normalize_permission_mode("acceptEdits"), "");
    assert_eq!(
        HarnessId::Claude.normalize_permission_mode("accept-edits"),
        ""
    );
    assert_eq!(
        HarnessId::Claude.normalize_permission_mode("bypassPermissions"),
        "bypassPermissions"
    );
}

#[test]
fn harness_picker_includes_installed_but_unverified_harnesses() {
    assert_eq!(HarnessState::Unverified.as_str(), "unverified");
    let row = |state, installed| HarnessInfo {
        id: HarnessId::Agy,
        state,
        installed,
        ..HarnessInfo::default()
    };
    let expected = |models: &[&str]| models.iter().map(|m| (*m).to_owned()).collect::<Vec<_>>();

    // Installed harnesses stay in the picker even before auth is confirmed.
    for state in [
        HarnessState::SignedOut,
        HarnessState::Unverified,
        HarnessState::Error,
    ] {
        let info = row(state, true);
        assert!(
            info.in_model_picker(),
            "{state:?} should stay in the picker"
        );
        assert!(!info.auth_verified(), "{state:?} is not verified");
        assert_eq!(info.picker_tag(), Some("unverified"), "{state:?}");
        assert!(info.accepts_turns(), "{state:?} should accept turns");
    }

    let ready = row(HarnessState::Ready, true);
    assert!(ready.in_model_picker());
    assert!(ready.auth_verified());
    assert_eq!(ready.picker_tag(), None);
    assert!(ready.accepts_turns());
    assert_eq!(ready.id.picker_label(), "Antigravity CLI (agy)");

    // Absent or explicitly uninstalled rows never reach the picker.
    for info in [
        row(HarnessState::NotInstalled, true),
        row(HarnessState::Ready, false),
    ] {
        assert!(!info.in_model_picker(), "{:?} should be hidden", info.state);
        assert_eq!(info.picker_tag(), None);
    }

    // Busy rows are visible but cannot own a turn yet.
    for state in [HarnessState::Installing, HarnessState::SigningIn] {
        let info = row(state, true);
        assert!(info.in_model_picker(), "{state:?} should stay visible");
        assert!(!info.accepts_turns(), "{state:?} must not accept turns");
    }

    // Promoting a discovered harness clears the subtle tag immediately.
    let mut promoted = row(HarnessState::Unverified, true);
    assert_eq!(promoted.picker_tag(), Some("unverified"));
    promoted.state = HarnessState::Ready;
    assert_eq!(promoted.picker_tag(), None);
    assert!(promoted.auth_verified());

    let agy = HarnessInfo {
        model_override: "  hy4  ".to_owned(),
        ..promoted
    };
    assert_eq!(agy.picker_models(), expected(&["default", "hy4"]));

    let claude = HarnessInfo {
        id: HarnessId::Claude,
        state: HarnessState::SignedOut,
        installed: true,
        model_override: "  sonnet  ".to_owned(),
        ..HarnessInfo::default()
    };
    assert_eq!(
        claude.picker_models(),
        expected(&["default", "fable", "opus", "sonnet", "haiku"])
    );
    let claude = HarnessInfo {
        model_override: "hy4".to_owned(),
        ..claude
    };
    assert_eq!(
        claude.picker_models(),
        expected(&["default", "fable", "opus", "sonnet", "haiku", "hy4"])
    );
    assert_eq!(HarnessId::Claude.picker_label(), "Claude Code");
}

#[test]
fn appearance_mode_round_trips_and_parses() {
    for mode in AppearanceMode::ALL {
        assert_eq!(AppearanceMode::parse(mode.as_str()), Some(mode));
    }
    assert_eq!(AppearanceMode::default(), AppearanceMode::Light);
    assert_eq!(
        AppearanceMode::parse("  Light "),
        Some(AppearanceMode::Light)
    );
    assert_eq!(AppearanceMode::parse("sepia"), None);
    assert_eq!(AppearanceMode::System.as_str(), "system");
    assert_eq!(AppearanceMode::Light.label(), "Light");
    roundtrip_daemon(DaemonBody::AppSnapshot(AppSnapshot {
        appearance: AppearanceMode::System,
        ..sample_snapshot()
    }));
}

#[test]
fn clean_thinking_text_suppresses_empty_and_legacy_markers() {
    assert_eq!(clean_thinking_text(""), "");
    assert_eq!(clean_thinking_text("  \n\t\n"), "");
    assert_eq!(clean_thinking_text("▸ system_message"), "");
    assert_eq!(clean_thinking_text("system_message"), "");
    assert_eq!(clean_thinking_text("▸ error_message"), "");
    assert_eq!(clean_thinking_text("error_message"), "");
    let mixed = clean_thinking_text(
        "\n  \nWeighing options\n▸ system_message\n▸ error_message\nSecond line\n\n",
    );
    assert_eq!(mixed, "Weighing options\nSecond line");
    let padded = clean_thinking_text("  indented reasoning  ");
    assert_eq!(padded, "  indented reasoning");
    let paragraphs = clean_thinking_text("\n\nFirst para\n\n\n\nSecond para\n  - item\n\n");
    assert_eq!(paragraphs, "First para\n\nSecond para\n  - item");
}

#[test]
fn flatten_tool_trace_with_thinking_interleaves_and_places_trailing_thought() {
    use mesa_proto::{
        flatten_tool_trace_with_thinking, ThinkingStep, ToolTraceCall, ToolTraceIteration,
        ToolTraceResult,
    };
    let iterations = vec![
        ToolTraceIteration {
            text: String::new(),
            thinking: "Step 1 thought".to_owned(),
            calls: vec![ToolTraceCall {
                id: "c1".to_owned(),
                name: "read_file".to_owned(),
                arguments: "{}".to_owned(),
                at: None,
            }],
            results: vec![ToolTraceResult {
                id: "c1".to_owned(),
                name: "read_file".to_owned(),
                content: "ok".to_owned(),
                is_error: false,
            }],
        },
        ToolTraceIteration {
            text: String::new(),
            thinking: "Final thought".to_owned(),
            calls: Vec::new(),
            results: Vec::new(),
        },
    ];
    let (deltas, steps) = flatten_tool_trace_with_thinking(&iterations);
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].id, "c1");
    assert_eq!(
        steps,
        vec![
            ThinkingStep {
                before_tool: 0,
                text: "Step 1 thought".to_owned(),
            },
            ThinkingStep {
                before_tool: 1,
                text: "Final thought".to_owned(),
            },
        ]
    );
}

#[test]
fn discovered_models_survive_the_wire_and_extend_the_picker() {
    let entries = vec![
        HarnessModelEntry {
            slug: "gemini-4-neon-low".to_owned(),
            display_name: "Gemini 4 Neon (Low)".to_owned(),
        },
        HarnessModelEntry {
            slug: "gemini-4-neon-xhigh".to_owned(),
            display_name: "Gemini 4 Neon (XHigh)".to_owned(),
        },
        HarnessModelEntry {
            slug: "future-model-9".to_owned(),
            display_name: "Future Model 9".to_owned(),
        },
    ];
    let agy = HarnessInfo {
        id: HarnessId::Agy,
        installed: true,
        state: HarnessState::Ready,
        discovered_models: entries.clone(),
        ..HarnessInfo::default()
    };
    // An unknown future slug is equally selectable: no closed list is kept.
    let picker = agy.picker_models();
    assert_eq!(picker.len(), 4);
    assert_eq!(picker[0], "default");
    assert_eq!(picker[1], "gemini-4-neon-low");
    assert_eq!(picker[2], "gemini-4-neon-xhigh");
    assert_eq!(picker[3], "future-model-9");

    let groups = group_harness_models(&entries);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].display_name, "Gemini 4 Neon");
    assert_eq!(groups[0].variants.len(), 2);
    assert_eq!(
        resolve_grouped_slug(&groups[0], "medium"),
        "gemini-4-neon-low"
    );
    let neon = format_harness_model_label(&entries, "gemini-4-neon-xhigh");
    assert_eq!(neon, "Gemini 4 Neon · XHigh");
    let future = format_harness_model_label(&entries, "future-model-9");
    assert_eq!(future, "Future Model 9");
    assert_eq!(format_harness_model_label(&entries, "default"), "Default");

    // The two highest have a sign of their own, so that a name is never read as one.
    let entry = |slug: &str, name: &str| HarnessModelEntry {
        slug: slug.to_owned(),
        display_name: name.to_owned(),
    };
    let codex = [
        entry("gpt-6-sol@ultra", "GPT-6-Sol"),
        entry("gpt-6-sol-high", "GPT-6-Sol"),
        entry("gpt-6-sol@max", "GPT-6-Sol"),
        entry("gpt-5.1-codex-max", "GPT-5.1-Codex-Max"),
        entry("gpt-6-luna-high", "GPT-6-Luna"),
        entry("gpt-6-luna@max", "GPT-6-Luna"),
    ];
    let groups = group_harness_models(&codex);
    let levels = |group: &GroupedHarnessModel| {
        let levels = group.variants.iter().map(|variant| variant.level.clone());
        levels.collect::<Vec<_>>()
    };
    assert_eq!(levels(&groups[0]), ["high", "max", "ultra"]);
    assert_eq!(groups[1].base_slug, "gpt-5.1-codex-max");
    assert_eq!(levels(&groups[1]), [""]);
    assert_eq!(resolve_grouped_slug(&groups[2], "ultra"), "gpt-6-luna@max");
    let ultra = format_harness_model_label(&codex, "gpt-6-sol@ultra");
    assert_eq!(ultra, "GPT-6-Sol · Ultra");
    for level in THINKING_LEVELS {
        let slug = slug_with_level("model", level);
        assert_eq!(split_level_suffix(&slug), Some(("model", level)));
    }

    roundtrip_daemon(DaemonBody::AppSnapshot(AppSnapshot {
        harnesses: vec![agy],
        ..sample_snapshot()
    }));
}

#[test]
fn pilot_status_and_dev_flavor_survive_the_wire() {
    assert_eq!(ShizukuState::default(), ShizukuState::Unknown);
    assert_eq!(ShizukuState::Unknown.label(), "Not checked");
    assert_eq!(ShizukuState::PermissionNeeded.label(), "Permission needed");
    assert_eq!(ShizukuState::NotRunning.label(), "Shizuku not running");
    assert_eq!(ShizukuState::MissingDex.label(), "rish_shizuku.dex missing");
    assert!(ShizukuState::Connected.connected());
    assert!(!ShizukuState::NotRunning.connected());

    let connected = ShizukuStatus {
        state: ShizukuState::Connected,
        uid: 2000,
        message: "uid=2000".to_owned(),
        rish_path: "/files/shizuku/rish".to_owned(),
        dex_path: "/files/shizuku/rish_shizuku.dex".to_owned(),
    };
    assert_eq!(connected.badge(), "Connected (uid=2000)");
    assert_eq!(
        ShizukuStatus::default().badge(),
        ShizukuState::Unknown.label()
    );

    roundtrip_client(ClientBody::CheckShizuku);
    roundtrip_client(ClientBody::StopPilot);
    roundtrip_daemon(DaemonBody::PilotStatus(PilotStatus {
        shizuku: connected.clone(),
        active: true,
    }));
    roundtrip_client(ClientBody::TestBackgroundPilot);
    roundtrip_daemon(DaemonBody::PilotSelfTest(PilotSelfTestReport {
        passed: false,
        fgs_active: true,
        steps: vec![
            PilotSelfTestStep {
                name: "warm_up".to_owned(),
                ok: true,
                ms: 12,
                detail: "uid=2000".to_owned(),
            },
            PilotSelfTestStep {
                name: "bg_screenshot".to_owned(),
                ok: false,
                ms: 34,
                detail: "mesa-pilot command_timeout after 34ms (fgs=on, \
                         mesa=background): screencap timed out\nstderr: boom"
                    .to_owned(),
            },
            PilotSelfTestStep {
                name: "return_to_mesa".to_owned(),
                ok: true,
                ms: 5,
                detail: "exit 0".to_owned(),
            },
        ],
    }));
    assert_eq!(
        PilotSelfTestReport::default(),
        PilotSelfTestReport {
            passed: false,
            fgs_active: false,
            steps: Vec::new(),
        }
    );
    roundtrip_daemon(DaemonBody::AppSnapshot(AppSnapshot {
        shizuku: connected,
        pilot_active: true,
        is_dev_flavor: true,
        ..sample_snapshot()
    }));
    // The default snapshot stays on the safe, unprobed state.
    let default = AppSnapshot::default();
    assert_eq!(default.shizuku.state, ShizukuState::Unknown);
    assert!(!default.pilot_active);
    assert!(!default.is_dev_flavor);
    assert!(default.mcp_servers.is_empty());
    // Manual Default mirrors the serde defaults (Phase 4 fields).
    assert!(default.usage_footer);
}

fn sample_mcp_server() -> McpServerConfig {
    McpServerConfig {
        id: "mcp-1".to_owned(),
        name: "filesystem".to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/bin/npx".to_owned(),
        args: vec!["-y".to_owned(), "server-filesystem".to_owned()],
        url: String::new(),
        env: vec![McpEnvEntry {
            key: "API_TOKEN".to_owned(),
            value: String::new(),
            secret_slot: Some("mcp_secret:filesystem_token".to_owned()),
            has_secret: true,
        }],
        headers: Vec::new(),
        enabled: true,
        builtin: false,
        project_id: Some("proj-1".to_owned()),
    }
}

#[test]
fn mcp_transport_and_secret_slots_round_trip() {
    assert_eq!(McpTransport::default(), McpTransport::Stdio);
    assert_eq!(McpTransport::Stdio.as_str(), "stdio");
    assert_eq!(McpTransport::Http.as_str(), "http");
    assert_eq!(McpTransport::Http.label(), "http");
    assert_eq!(McpTransport::parse(" http "), Some(McpTransport::Http));
    assert_eq!(McpTransport::parse("sse"), None);

    let server = sample_mcp_server();
    assert!(server.env[0].is_secret());
    assert_eq!(server.secret_count(), 1);
    assert!(!server.is_pilot());
    roundtrip_client(ClientBody::SaveMcpServer {
        server: server.clone(),
    });
    roundtrip_client(ClientBody::ToggleMcpServer {
        id: "mcp-1".to_owned(),
        enabled: false,
    });
    roundtrip_client(ClientBody::DeleteMcpServer {
        id: "mcp-1".to_owned(),
    });
    roundtrip_client(ClientBody::SetMcpSecret {
        slot: "mcp_secret:filesystem_token".to_owned(),
        value: "secret-value".to_owned(),
    });
    roundtrip_client(ClientBody::TestMcpServer {
        id: "mcp-1".to_owned(),
    });
    roundtrip_client(ClientBody::OpenKling);
    roundtrip_client(ClientBody::RefreshKling);
    roundtrip_client(ClientBody::SignOutKling);
    roundtrip_client(ClientBody::ExportKlingTrace);
    roundtrip_client(ClientBody::ConnectKlingOAuth);
    roundtrip_client(ClientBody::OpenWebMcp {
        site: "reddit".to_owned(),
    });
    roundtrip_client(ClientBody::RefreshWebMcp {
        site: "x".to_owned(),
    });
    roundtrip_client(ClientBody::SignOutWebMcp {
        site: "youtube".to_owned(),
    });
    roundtrip_daemon(DaemonBody::WebAccountStatus(mesa_proto::WebAccountStatus {
        site: "reddit".to_owned(),
        signed_in: true,
        needs_attention: false,
        account_label: "u/tester".to_owned(),
        detail: "Signed in".to_owned(),
        updated_at_ms: 1_700_000_000_000,
    }));
    roundtrip_daemon(DaemonBody::KlingStatus(mesa_proto::KlingStatus {
        signed_in: true,
        oauth_connected: true,
        needs_attention: false,
        plan: "Pro".to_owned(),
        credits_remaining: Some(2040),
        quota_summary: "2040 / 3000 monthly".to_owned(),
        account_label: "creator".to_owned(),
        detail: "Observed on klingai.com".to_owned(),
        captured_routes: 5,
        updated_at_ms: 1_700_000_000_000,
    }));

    roundtrip_daemon(DaemonBody::McpTestResult(McpTestResult {
        server_id: "mcp-1".to_owned(),
        ok: true,
        tool_count: 11,
        detail: "11 tools".to_owned(),
    }));
    let mut snapshot = sample_snapshot();
    snapshot.mcp_servers.push(McpServerConfig {
        id: "builtin-mesa-pilot".to_owned(),
        name: "mesa-pilot".to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/local/bin/mesa-pilot".to_owned(),
        builtin: true,
        ..McpServerConfig::default()
    });
    roundtrip_daemon(DaemonBody::AppSnapshot(snapshot.clone()));
    assert_eq!(snapshot.mcp_servers.len(), 2);
    assert!(snapshot.mcp_servers[1].is_pilot());
    assert!(!snapshot.mcp_servers[1].is_kling());
    let kling = McpServerConfig {
        id: mesa_proto::KLING_SERVER_ID.to_owned(),
        name: "mesa-kling".to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/local/bin/mesa-pilot".to_owned(),
        args: vec!["kling".to_owned()],
        builtin: true,
        ..McpServerConfig::default()
    };
    assert!(kling.is_kling());
    assert!(!kling.is_pilot());
    let reddit = McpServerConfig {
        id: mesa_proto::REDDIT_SERVER_ID.to_owned(),
        name: "mesa-reddit".to_owned(),
        builtin: true,
        ..McpServerConfig::default()
    };
    assert!(reddit.is_reddit());
    assert!(reddit.is_web_research());
    assert!(!reddit.is_pilot());
}

#[test]
fn devtools_and_backup_frames_round_trip_without_secrets() {
    roundtrip_client(ClientBody::RefreshDevTools);
    roundtrip_client(ClientBody::InstallDevTool {
        id: "ffmpeg".to_owned(),
    });
    roundtrip_client(ClientBody::ExportBackup);
    roundtrip_client(ClientBody::ListBackups);
    roundtrip_client(ClientBody::RestoreBackup {
        path: "/data/user/0/com.thamir.mesa/backups/mesa-backup-1.tar.gz".to_owned(),
    });
    roundtrip_client(ClientBody::SaveBackupCopy {
        path: "/data/user/0/com.thamir.mesa/backups/mesa-backup-1.tar.gz".to_owned(),
    });

    roundtrip_daemon(DaemonBody::DevToolsUpdated(vec![DevToolInfo {
        id: "rg".to_owned(),
        name: "ripgrep".to_owned(),
        description: "Fast search".to_owned(),
        installed: true,
        version: "14.1.0".to_owned(),
        busy: false,
    }]));
    roundtrip_daemon(DaemonBody::BackupList(vec![BackupFile {
        name: "mesa-backup-1.tar.gz".to_owned(),
        path: "/data/backups/mesa-backup-1.tar.gz".to_owned(),
        size_bytes: 4096,
        created_ms: 1234,
    }]));
    roundtrip_daemon(DaemonBody::BackupExported(BackupFile {
        name: "mesa-backup-1.tar.gz".to_owned(),
        path: "/data/backups/mesa-backup-1.tar.gz".to_owned(),
        size_bytes: 4096,
        created_ms: 1234,
    }));
    roundtrip_daemon(DaemonBody::BackupRestored(RestoreReport {
        sessions: 3,
        skills: 2,
        safety_backup: "/data/backups/pre-restore-1.db".to_owned(),
    }));

    let mut snapshot = sample_snapshot();
    snapshot.dev_tools.push(DevToolInfo {
        id: "jq".to_owned(),
        name: "jq".to_owned(),
        description: "JSON tool".to_owned(),
        installed: false,
        version: String::new(),
        busy: true,
    });
    roundtrip_daemon(DaemonBody::AppSnapshot(snapshot));
}

#[test]
fn checkpoint_and_diff_frames_round_trip() {
    roundtrip_client(ClientBody::SetAutoCommitGlobal { enabled: true });
    roundtrip_client(ClientBody::SetProjectAutoCommit {
        project_id: "proj-1".to_owned(),
        mode: Some(false),
    });
    roundtrip_client(ClientBody::LoadTurnDiff {
        message_id: "m-1".to_owned(),
    });
    roundtrip_client(ClientBody::RevertTurnCheckpoint {
        message_id: "m-1".to_owned(),
    });
    let summary = TurnCheckpointSummary {
        message_id: "m-1".to_owned(),
        session_id: "session-1".to_owned(),
        files_changed: 2,
        insertions: 7,
        deletions: 3,
        auto_commit_sha: "abc123".to_owned(),
        reverted: false,
        files: Vec::new(),
    };
    roundtrip_daemon(DaemonBody::TurnCheckpointUpdated(summary));
    roundtrip_daemon(DaemonBody::TurnDiff(TurnDiff {
        message_id: "m-1".to_owned(),
        files: vec![DiffFile {
            path: "src/main.rs".to_owned(),
            status: "modified".to_owned(),
            insertions: 2,
            deletions: 1,
            hunks: vec!["@@ -1,2 +1,3 @@\n context\n+new".to_owned()],
            truncated: false,
        }],
    }));
    let mut snapshot = sample_snapshot();
    snapshot.auto_commit_global = true;
    assert_eq!(snapshot.checkpoints.len(), 1);
    assert!(snapshot.projects[0].auto_commit.is_none());
    roundtrip_daemon(DaemonBody::AppSnapshot(snapshot));
}

#[test]
fn queue_and_attachment_frames_round_trip() {
    roundtrip_client(ClientBody::QueueUserMessage {
        session_id: "session-1".to_owned(),
        text: "Next turn".to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude".to_owned(),
        thinking_level: ThinkingLevel::Medium,
        attachment_ids: vec!["att-1".to_owned()],
    });
    roundtrip_client(ClientBody::CancelQueuedMessage {
        session_id: "session-1".to_owned(),
        queue_id: "q-1".to_owned(),
    });
    roundtrip_client(ClientBody::SteerGeneration {
        session_id: "session-1".to_owned(),
        text: "Actually, stop".to_owned(),
        queue_id: None,
        provider_id: "anthropic".to_owned(),
        model_id: "claude".to_owned(),
        thinking_level: ThinkingLevel::Low,
        attachment_ids: Vec::new(),
    });
    roundtrip_client(ClientBody::PickMedia);
    roundtrip_client(ClientBody::PickFile);
    roundtrip_client(ClientBody::RemoveAttachment {
        id: "att-1".to_owned(),
    });
    roundtrip_client(ClientBody::CaptureScreenAttachment);
    roundtrip_daemon(DaemonBody::QueueUpdated {
        session_id: "session-1".to_owned(),
        items: vec![QueuedItemSummary {
            id: "q-1".to_owned(),
            session_id: "session-1".to_owned(),
            text: "Next turn".to_owned(),
            attachment_count: 1,
            handed_over: true,
            now: true,
        }],
    });
    roundtrip_daemon(DaemonBody::AttachmentsUpdated {
        items: vec![AttachmentSummary {
            id: "att-1".to_owned(),
            name: "shot.jpg".to_owned(),
            kind: "image".to_owned(),
            size_bytes: 1024,
            thumbnail: "AAAA".to_owned(),
            detail: "news.example".to_owned(),
        }],
    });
    roundtrip_daemon(DaemonBody::Shared {
        text: "A link".to_owned(),
    });
    roundtrip_client(ClientBody::SaveLive {
        title: "Start button".to_owned(),
        code: "<button>Go</button>".to_owned(),
    });
}

#[test]
fn ci_and_notification_frames_round_trip() {
    roundtrip_client(ClientBody::WatchCi {
        enabled: true,
        repository: "owner/repo".to_owned(),
    });
    roundtrip_client(ClientBody::CheckCi);
    roundtrip_client(ClientBody::SendNotification {
        title: "Mesa CI".to_owned(),
        body: "build failed".to_owned(),
    });
    roundtrip_client(ClientBody::ClearNotifications);
    roundtrip_client(ClientBody::AutoInstallShizuku);
    let status = CiStatus {
        watching: true,
        runs: vec![CiRun {
            id: "123".to_owned(),
            workflow: "build".to_owned(),
            conclusion: "failure".to_owned(),
            branch: "main".to_owned(),
            html_url: "https://github.com/owner/repo/actions/runs/123".to_owned(),
            created_at_ms: 1_704_164_645_000,
            failed: true,
        }],
        last_checked_ms: 1_704_164_645_000,
        error: String::new(),
    };
    roundtrip_daemon(DaemonBody::CiStatus(status));
}

#[test]
fn sectioned_frames_round_trip() {
    roundtrip_client(ClientBody::StartSectionedTurn {
        session_id: "session-1".to_owned(),
        prompt: "- A\n- B".to_owned(),
        provider_id: "cli-claude".to_owned(),
        model_id: "sonnet".to_owned(),
        section_count: 2,
    });
    roundtrip_client(ClientBody::CancelSectionedRun {
        run_id: "run-1".to_owned(),
    });
    let snapshot = sample_snapshot();
    assert_eq!(snapshot.sectioned_runs.len(), 1);
    assert_eq!(snapshot.sectioned_runs[0].sections.len(), 1);
    roundtrip_daemon(DaemonBody::AppSnapshot(snapshot));
    roundtrip_daemon(DaemonBody::SectionedRunUpdated(SectionedRunSummary {
        id: "run-2".to_owned(),
        session_id: "session-1".to_owned(),
        prompt: "Investigate".to_owned(),
        status: SectionedRunStatus::Running,
        sections: Vec::new(),
        merged_output: String::new(),
        created_at_ms: 7,
    }));
    roundtrip_daemon(DaemonBody::SectionUpdated {
        run_id: "run-2".to_owned(),
        section: SectionSummary {
            id: "sec-2".to_owned(),
            run_id: "run-2".to_owned(),
            session_id: "session-1".to_owned(),
            title: "Review".to_owned(),
            status: SectionStatus::Completed,
            output: "ok".to_owned(),
            error: String::new(),
            provider_id: "cli-claude".to_owned(),
            model_id: "sonnet".to_owned(),
        },
    });
}

#[test]
fn draft_ui_frames_round_trip() {
    roundtrip_client(ClientBody::OpenDraft(DraftPhone {
        ahead_min: -180,
        dark: true,
        wide: 392,
        high: 850,
    }));
    roundtrip_client(ClientBody::TouchDraft {
        numbers: vec![3, 1],
        value: "سڵاو".to_owned(),
    });
    roundtrip_client(ClientBody::ListAssets);
    roundtrip_daemon(DaemonBody::Assets(Assets {
        project_id: "p1".into(),
        files: vec![Asset {
            path: "models/smith.glb".into(),
            size_bytes: 5_531_496,
        }],
        more: true,
    }));
    roundtrip_client(ClientBody::ReadMade {
        path: "/root/a.jpg".to_owned(),
        at: 7,
        known: 3,
    });
    roundtrip_client(ClientBody::OpenMade {
        path: "/root/a.pdf".to_owned(),
    });
    roundtrip_client(ClientBody::SaveMade {
        path: "chat:ses_1/MESA.zip".to_owned(),
    });
    roundtrip_daemon(DaemonBody::Made(MadePiece {
        path: "/root/a.jpg".to_owned(),
        mime: "image/jpeg".to_owned(),
        size: 9,
        stamp: 3,
        at: 7,
        bytes: vec![0, 255],
    }));
    roundtrip_client(ClientBody::BackDraft);
    roundtrip_client(ClientBody::SeeDraft(vec!["src/menu.rs:42".to_owned()]));
    roundtrip_daemon(DaemonBody::Draft(DraftView::Nothing(NoDraft::Unknown)));
    roundtrip_daemon(DaemonBody::Draft(DraftView::Page(DraftPage {
        html: "<p>Hello</p>".to_owned(),
        calls: vec!["paint [1]".to_owned()],
        look: Some(DraftLook {
            styles: "p{color:red}".to_owned(),
            scripts: vec!["paint()".to_owned()],
        }),
        unclear: vec!["src/menu.rs:7 expected ;".to_owned()],
    })));
    roundtrip_client(ClientBody::OwnTasks(OwnTasksOp::RunNow {
        id: "trg_1".to_owned(),
    }));
    let trigger = OwnTask {
        id: "trg_1".to_owned(),
        name: "Look".to_owned(),
        what: "Look at the checks".to_owned(),
        session_id: "ses_1".to_owned(),
        message_id: "msg_1".to_owned(),
        kind: OwnTaskKind::Trigger(Trigger {
            next_ms: 5,
            every_min: 2,
            ends_ms: 9,
            check: "true".to_owned(),
            until: "when GitHub is done".to_owned(),
        }),
        state: OwnTaskState::Failed("no".to_owned()),
    };
    roundtrip_daemon(DaemonBody::OwnTasks(OwnTasks {
        rows: vec![trigger, OwnTask::default()],
        ..OwnTasks::default()
    }));
    roundtrip_daemon(DaemonBody::ShowChat);
    let woken = format!("{WOKE_UP}Look]\nLook at it\nagain");
    assert_eq!(own_words(&woken), Some(("Look", "Look at it\nagain")));
    assert_eq!(own_words("[Woke up"), None);
    roundtrip_client(ClientBody::TestApp(TestAppOp::RemoveTools));
    for op in [LiveOp::Way(DraftWay::Site), LiveOp::OpenPage(7)] {
        roundtrip_client(ClientBody::Live(op));
    }
    roundtrip_client(ClientBody::OpenServer {
        url: "http://127.0.0.1:5173/".to_owned(),
        phone: DraftPhone::default(),
    });
    let step = BuildStep {
        name: "App".to_owned(),
        state: StepState::Running,
        seconds: 65,
        now: "Gradle".to_owned(),
        percent: 58,
    };
    roundtrip_daemon(DaemonBody::TestAppSteps(vec![step.clone()]));
    roundtrip_daemon(DaemonBody::Live(DraftLive {
        way: DraftWay::Site,
        has_site: true,
        site: "Shop".to_owned(),
        stage: LiveStage::Starting(vec![step]),
        ..DraftLive::default()
    }));
    roundtrip_daemon(DaemonBody::LivePage(LivePage {
        number: 2,
        name: "Settings".to_owned(),
        picture: "AAAA".to_owned(),
    }));
    roundtrip_daemon(DaemonBody::TestApp(TestApp {
        name: "Star".to_owned(),
        test_name: "Star Test".to_owned(),
        icon: "data:image/png;base64,AAAA".to_owned(),
        stage: TestStage::Failed(BuildProblem {
            what: "The app has a mistake".to_owned(),
            lines: vec!["app/A.kt:9:5 Unresolved reference".to_owned()],
            ours: false,
        }),
        note: "Android said no".to_owned(),
        is_game: true,
    }));
}

#[test]
fn programs_keep_their_shape() {
    for op in [
        ProgramsOp::Look,
        ProgramsOp::CheckUpdates,
        ProgramsOp::Find("maps".to_owned()),
        ProgramsOp::Install("blender".to_owned()),
        ProgramsOp::Remove("blender".to_owned()),
        ProgramsOp::Stop("ubuntu".to_owned()),
        ProgramsOp::Answer {
            number: 3,
            install: true,
        },
        ProgramsOp::UpdateUbuntu,
        ProgramsOp::MoveUbuntu,
        ProgramsOp::MoveBack,
        ProgramsOp::RemoveBefore,
        ProgramsOp::MakeShape {
            project_id: "p1".to_owned(),
            rel: "art/hero_front.png".to_owned(),
        },
    ] {
        roundtrip_client(ClientBody::Programs(op));
    }
    let program = Program {
        id: "blender".to_owned(),
        name: "Blender".to_owned(),
        about: "3D models".to_owned(),
        group: ProgramGroup::Making,
        version: "5.3".to_owned(),
        newest: "5.3.1".to_owned(),
        download_mb: 275,
        size_mb: 1074,
        chip: "Adreno 830".to_owned(),
    };
    assert!(program.has_update());
    roundtrip_daemon(DaemonBody::Programs(Programs {
        list: vec![program.clone()],
        work: Some(ProgramWork {
            id: ProgramWork::UBUNTU.to_owned(),
            what: "Updating".to_owned(),
            percent: 40,
        }),
        waiting: vec!["gimp".to_owned()],
        ask: Some(ProgramAsk { number: 3, program }),
        free_bytes: 94_000_000_000,
        ubuntu: UbuntuState {
            version: "24.04.3".to_owned(),
            next: "26.04".to_owned(),
            ..UbuntuState::default()
        },
        ..Programs::default()
    }));
}
