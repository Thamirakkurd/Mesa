//! Spike 2 wire additions: shell commands, host actions and `ProcHealth`.

use mesa_proto::*;

fn client(body: ClientBody) -> ClientFrame {
    ClientFrame {
        client_epoch: 0x0102_0304_0506_0708,
        seq: 21,
        body,
    }
}

fn daemon(body: DaemonBody) -> DaemonFrame {
    DaemonFrame {
        client_epoch: 0x0102_0304_0506_0708,
        seq: 22,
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

fn sample_health() -> ProcHealth {
    ProcHealth {
        daemon_pid: 100,
        shell_generation: 3,
        shell_pid: 200,
        shell_pgid: 200,
        shell_alive: true,
        shell_ready: true,
        active_sessions: 2,
        descendant_count: 20,
        peak_descendants: 24,
        tracer_count: 1,
        tracee_count: 19,
        zombie_count: 3,
        unexpected_sigkills: 1,
        bg_cpu_permille: 815,
        host_page_size: 16_384,
        no_seccomp: true,
        ui_foreground: false,
        fgs_active: true,
        battery_exempt: false,
        last_shell_exit: "SIGHUP".to_owned(),
        last_teardown: "HUP -> TERM -> KILL".to_owned(),
        last_os_exit_reason: "REASON_EXCESSIVE_RESOURCE_USAGE".to_owned(),
        shell_setup: "ready".to_owned(),
    }
}

#[test]
fn spike2_client_variants_round_trip() {
    roundtrip_client(ClientBody::SpawnShell {
        stream_id: SHELL_STREAM_ID,
        cols: 120,
        rows: 32,
        no_seccomp: true,
    });
    roundtrip_client(ClientBody::PtyInput {
        stream_id: SHELL_STREAM_ID,
        data: b"\x03".to_vec(),
    });
    roundtrip_client(ClientBody::PtyResize {
        stream_id: SHELL_STREAM_ID,
        cols: 80,
        rows: 24,
    });
    roundtrip_client(ClientBody::KillShell {
        stream_id: SHELL_STREAM_ID,
    });
    roundtrip_client(ClientBody::HostAction(HostAction::RequestBatteryExemption));
}

#[test]
fn ctrl_c_pty_input_survives_round_trip() {
    roundtrip_client(ClientBody::PtyInput {
        stream_id: SHELL_STREAM_ID,
        data: vec![0x03],
    });
}

#[test]
fn proc_health_round_trips_fully_populated() {
    roundtrip_daemon(DaemonBody::ProcHealth(sample_health()));
}

#[test]
fn shell_spawned_round_trips() {
    roundtrip_daemon(DaemonBody::ShellSpawned(ShellSpawned {
        stream_id: SHELL_STREAM_ID,
        generation: 7,
        pid: 4242,
    }));
}

#[test]
fn postcard_variant_indices_are_backward_clean() {
    let stop = client_bytes(ClientBody::StopFlood);
    assert_eq!(stop.len(), HEADER_LEN + 1);
    assert_eq!(stop[0], lane::CONTROL);
    assert_eq!(stop[HEADER_LEN], 3);

    let stats = daemon_bytes(DaemonBody::StatsTick(StatsTick::default()));
    assert_eq!(stats[0], lane::CONTROL);
    assert_eq!(stats[HEADER_LEN], 3);

    let health = daemon_bytes(DaemonBody::ProcHealth(sample_health()));
    assert_eq!(health[0], lane::CONTROL);
    assert_eq!(health[HEADER_LEN], 4);

    let spawned = daemon_bytes(DaemonBody::ShellSpawned(ShellSpawned {
        stream_id: SHELL_STREAM_ID,
        generation: 1,
        pid: 200,
    }));
    assert_eq!(spawned[0], lane::CONTROL);
    assert_eq!(spawned[HEADER_LEN], 5);

    let spawn = client_bytes(ClientBody::SpawnShell {
        stream_id: SHELL_STREAM_ID,
        cols: 132,
        rows: 43,
        no_seccomp: false,
    });
    assert_eq!(spawn[0], lane::CONTROL);
    assert_eq!(spawn[HEADER_LEN], 6);

    assert_eq!(SHELL_STREAM_ID, 2);
}
