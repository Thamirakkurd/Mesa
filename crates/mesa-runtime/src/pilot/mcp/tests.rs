use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::{
    builtin_tool_specs, ui_dump_notice, ui_dump_unavailable, ui_dump_unavailable_notice,
    PilotServer,
};
use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use crate::pilot::{smooth, PilotService};

#[derive(Default)]
struct MockRunner {
    calls: Mutex<Vec<String>>,
    stdin_calls: Mutex<Vec<(String, Vec<u8>, Duration)>>,
}

impl MockRunner {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    fn stdin_calls(&self) -> Vec<(String, Vec<u8>, Duration)> {
        self.stdin_calls.lock().expect("stdin calls").clone()
    }
}

impl RishRunner for MockRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.calls.lock().expect("calls").push(cmd.to_owned());
            let stdout: Vec<u8> = if cmd.contains("com.example.notinstalled") {
                b"Error: Activity not started, unable to resolve Intent".to_vec()
            } else if cmd == "pm list packages" {
                b"package:com.thamir.mesa\npackage:com.thamir.mesa.dev\n".to_vec()
            } else if cmd.contains("uiautomator dump") {
                let xml = "<hierarchy><node text=\"Go\" class=\"android.widget.Button\" \
                           clickable=\"true\" enabled=\"true\" bounds=\"[10,20][110,60]\"/>\
                           </hierarchy>";
                xml.as_bytes().to_vec()
            } else if cmd.contains("dumpsys package") {
                b"versionName=1.2.3\nversionCode=42 minSdk=24\n".to_vec()
            } else if cmd.contains("dumpsys activity activities") {
                b"topResumedActivity=ActivityRecord{abc u0 \
                  com.example.app/.MainActivity t1}\n"
                    .to_vec()
            } else if cmd == smooth::COMMAND {
                let looks = self.calls.lock().expect("calls");
                let looks = looks.iter().filter(|call| *call == cmd).count();
                format!(
                    "displayRefreshRate = 120 fps\nlayerName = com.example.app/.Main#7\n\
                     present2present histogram is as below:\n16ms={} \n",
                    looks * 300
                )
                .into_bytes()
            } else if cmd == "id" {
                b"uid=2000(shell)".to_vec()
            } else {
                b"ok".to_vec()
            };
            Ok(RishOutput {
                code: 0,
                stdout,
                stderr: String::new(),
            })
        })
    }

    fn run_shell_stdin<'a>(
        &'a self,
        cmd: &'a str,
        stdin: Vec<u8>,
        timeout: Duration,
        _cancel: &'a CancellationToken,
    ) -> RishFuture<'a> {
        Box::pin(async move {
            self.stdin_calls
                .lock()
                .expect("stdin calls")
                .push((cmd.to_owned(), stdin, timeout));
            Ok(RishOutput {
                code: 0,
                stdout: b"Success\npackage:com.thamir.mesa.dev\n".to_vec(),
                stderr: String::new(),
            })
        })
    }
}

fn server() -> (TempDir, Arc<PilotService>, PilotServer, Arc<MockRunner>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(MockRunner::default());
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    let server = PilotServer::new(Arc::clone(&service));
    (dir, service, server, runner)
}

async fn response(server: &PilotServer, request: &str) -> Value {
    let text = server
        .handle_line(request)
        .await
        .expect("a request receives a response");
    serde_json::from_str(&text).expect("response is JSON")
}

#[tokio::test]
async fn initialize_and_tools_list_expose_every_builtin_tool() {
    let (_dir, _service, server, _runner) = server();
    let init = response(
        &server,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
    )
    .await;
    assert_eq!(init["jsonrpc"], "2.0");
    assert_eq!(init["id"].as_i64(), Some(1));
    assert_eq!(init["result"]["serverInfo"]["name"], "mesa-pilot");
    assert!(init["result"]["protocolVersion"].is_string());

    assert!(server
        .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .await
        .is_none());

    let listed = response(&server, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).await;
    let tools = listed["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 25);
    assert_eq!(builtin_tool_specs().len(), 25);
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "install_apk",
        "launch_app",
        "force_stop",
        "uninstall_app",
        "list_packages",
        "watch_logs",
        "ui_snapshot",
        "screenshot",
        "capture_burst",
        "wait_for_stable",
        "tap",
        "long_press",
        "swipe",
        "type_text",
        "show_text",
        "measure_smoothness",
        "press_key",
        "draw_path",
        "run_actions",
        "get_current_activity",
        "wait_for_ui",
        "return_to_mesa",
        "ci_trigger_or_watch",
        "ci_create_release",
        "ci_download_and_install_apk",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    let install = tools
        .iter()
        .find(|tool| tool["name"] == "install_apk")
        .expect("install_apk listed");
    assert_eq!(
        install["inputSchema"]["properties"]["replace_on_signature_mismatch"]["type"],
        "boolean"
    );
    let ci_install = tools
        .iter()
        .find(|tool| tool["name"] == "ci_download_and_install_apk")
        .expect("ci_download_and_install_apk listed");
    let properties = &ci_install["inputSchema"]["properties"];
    assert_eq!(
        properties["replace_on_signature_mismatch"]["type"],
        "boolean"
    );
    assert_eq!(properties["package"]["type"], "string");
}

#[tokio::test]
async fn tool_calls_run_through_the_host_runner() {
    let (_dir, _service, server, runner) = server();
    let listed = response(
        &server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"launch_app","arguments":{"package":"com.thamir.mesa.dev"}}}"#,
    )
    .await;
    assert_eq!(listed["result"]["isError"], false);
    assert!(listed["result"]["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("exit 0"));

    let snapshot = response(
        &server,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
            "name":"ui_snapshot","arguments":{}}}"#,
    )
    .await;
    let text = snapshot["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("[e1]"));
    assert!(text.contains("Button"));

    // ref_id resolves the cached snapshot and never needs x/y.
    let tapped = response(
        &server,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
            "name":"tap","arguments":{"ref_id":"e1"}}}"#,
    )
    .await;
    assert_eq!(tapped["result"]["isError"], false);

    let packages = response(
        &server,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
            "name":"list_packages","arguments":{"filter":"mesa"}}}"#,
    )
    .await;
    let text = packages["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("com.thamir.mesa.dev"));

    // Invalid arguments become isError content, not a protocol error.
    let bad = response(
        &server,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
            "name":"tap","arguments":{}}}"#,
    )
    .await;
    assert_eq!(bad["result"]["isError"], true);

    // Every command reached the host-side runner exactly once.
    let calls = runner.calls();
    assert!(calls.iter().any(|call| call == "pm list packages"));
    assert!(calls.iter().any(|call| call == "input tap 60 40"));
}

#[tokio::test]
async fn stdin_install_and_nav_tools_run_through_the_service() {
    let (dir, service, server, runner) = server();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace dir");
    std::fs::write(workspace.join("app.apk"), b"fake-apk-bytes").expect("apk bytes");

    let installed = response(
        &server,
        r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{
            "name":"install_apk","arguments":{"path":"/workspace/app.apk"}}}"#,
    )
    .await;
    assert_eq!(installed["result"]["isError"], false);
    let text = installed["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("Success"), "{text}");
    assert!(text.contains("versionName=1.2.3"), "{text}");
    assert!(text.contains("versionCode=42"), "{text}");
    let stdin_calls = runner.stdin_calls();
    assert_eq!(stdin_calls.len(), 1);
    // A per-install random staging path, created privately and cleaned up.
    let command = &stdin_calls[0].0;
    assert!(
        command.starts_with("umask 077; cat > /data/local/tmp/mesa-pilot-"),
        "{command}"
    );
    assert!(command.contains(".apk; rc=$?; rm -f /data/local/tmp/mesa-pilot-"));
    let staging = command
        .strip_prefix("umask 077; cat > ")
        .and_then(|rest| rest.split(' ').next())
        .expect("staging path");
    assert_eq!(
        command,
        &crate::pilot::apps::install_apk_stdin_command_at(staging)
    );
    assert_eq!(stdin_calls[0].1, b"fake-apk-bytes");
    assert_eq!(stdin_calls[0].2, Duration::from_secs(60));

    let activity = response(
        &server,
        r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{
            "name":"get_current_activity","arguments":{}}}"#,
    )
    .await;
    assert_eq!(activity["result"]["isError"], false);
    assert!(activity["result"]["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("com.example.app/.MainActivity"));

    // The priority return path requires a Connected bridge status.
    service.set_status(mesa_proto::ShizukuStatus {
        state: mesa_proto::ShizukuState::Connected,
        uid: 2000,
        message: String::new(),
        rish_path: String::new(),
        dex_path: String::new(),
    });
    let returned = response(
        &server,
        r#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{
            "name":"return_to_mesa","arguments":{}}}"#,
    )
    .await;
    assert_eq!(returned["result"]["isError"], false);
    assert!(runner.calls().iter().any(|call| call
        == "am start -n com.thamir.mesa/com.thamir.mesa.MainActivity \
            --activity-reorder-to-front"));

    let found = response(
        &server,
        r#"{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{
            "name":"wait_for_ui","arguments":{"text_or_id":"Go","timeout_sec":2}}}"#,
    )
    .await;
    assert_eq!(found["result"]["isError"], false);
    let text = found["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("[e1]"), "{text}");
    assert!(text.contains("Go"), "{text}");

    let missing = response(
        &server,
        r#"{"jsonrpc":"2.0","id":24,"method":"tools/call","params":{
            "name":"wait_for_ui","arguments":{"text_or_id":"Missing","timeout_sec":1}}}"#,
    )
    .await;
    assert_eq!(missing["result"]["isError"], true);
    assert!(missing["result"]["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("timed out"));
}

#[tokio::test]
async fn capture_burst_rejects_bad_layout_and_trigger_before_recording() {
    let (_dir, _service, server, runner) = server();
    let bad_layout = response(
        &server,
        r#"{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{
            "name":"capture_burst","arguments":{"duration_sec":1.0,"fps":2.0,"layout":"filmstrip"}}}"#,
    )
    .await;
    assert_eq!(bad_layout["result"]["isError"], true);
    assert!(bad_layout["result"]["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("layout"));

    let bad_trigger = response(
        &server,
        r#"{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{
            "name":"capture_burst","arguments":{"trigger_action":{"press_key":"NOPE"}}}}"#,
    )
    .await;
    assert_eq!(bad_trigger["result"]["isError"], true);

    // Validation failed before any host command ran.
    assert!(runner.calls().is_empty());
}

#[tokio::test]
async fn ci_tools_fail_cleanly_without_a_repository() {
    let (_dir, _service, server, _runner) = server();
    let created = response(
        &server,
        r#"{"jsonrpc":"2.0","id":40,"method":"tools/call","params":{
            "name":"ci_create_release","arguments":{"tag":"v1.0.0"}}}"#,
    )
    .await;
    assert_eq!(created["result"]["isError"], true);
    let text = created["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("no GitHub repository"), "{text}");

    let bad_repo = response(
        &server,
        r#"{"jsonrpc":"2.0","id":41,"method":"tools/call","params":{
            "name":"ci_trigger_or_watch","arguments":{"repo":"not a repo"}}}"#,
    )
    .await;
    assert_eq!(bad_repo["result"]["isError"], true);
    let text = bad_repo["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("invalid repo"), "{text}");
}

#[tokio::test]
async fn protocol_errors_are_reported() {
    let (_dir, _service, server, _runner) = server();
    let parse = server.handle_line("{not json").await.expect("response");
    let parse: Value = serde_json::from_str(&parse).expect("json");
    assert_eq!(parse["error"]["code"].as_i64(), Some(-32700));

    let unknown = response(&server, r#"{"jsonrpc":"2.0","id":9,"method":"nope"}"#).await;
    assert_eq!(unknown["error"]["code"].as_i64(), Some(-32601));

    let unknown_tool = response(
        &server,
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"nope"}}"#,
    )
    .await;
    assert_eq!(unknown_tool["error"]["code"].as_i64(), Some(-32602));
}

struct OrderRunner {
    events: Mutex<Vec<String>>,
}

impl RishRunner for OrderRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.events.lock().expect("events").push(cmd.to_owned());
            Ok(RishOutput {
                code: 0,
                stdout: b"ok".to_vec(),
                stderr: String::new(),
            })
        })
    }

    fn warm_up<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move {
            self.events.lock().expect("events").push("warm".to_owned());
            Ok(2000)
        })
    }
}

#[tokio::test]
async fn launch_app_warms_the_persistent_shell_before_launching() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(OrderRunner {
        events: Mutex::new(Vec::new()),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    let server = PilotServer::new(Arc::clone(&service));
    let launched = response(
        &server,
        r#"{"jsonrpc":"2.0","id":50,"method":"tools/call","params":{
            "name":"launch_app","arguments":{"package":"com.example.app"}}}"#,
    )
    .await;
    assert_eq!(launched["result"]["isError"], false);
    // Warm-up lands strictly before the launch command, and the
    // warmed flag keeps `run()` from warming a second time.
    let events = runner.events.lock().expect("events").clone();
    assert_eq!(
        events,
        vec![
            "warm".to_owned(),
            // Rotation snapshot lands after warm-up, before the launch.
            "settings get system accelerometer_rotation; settings get system user_rotation"
                .to_owned(),
            crate::pilot::apps::launch_app_command("com.example.app", None, None)
                .expect("launch command"),
        ]
    );
}

#[test]
fn ui_dump_unavailable_only_for_nonzero_empty_dump() {
    assert!(ui_dump_unavailable(124, ""));
    assert!(ui_dump_unavailable(137, ""));
    assert!(ui_dump_unavailable(1, " \n\t"));
    assert!(ui_dump_unavailable(-1, ""));
    assert!(!ui_dump_unavailable(0, ""));
    assert!(!ui_dump_unavailable(0, "<hierarchy/>"));
    assert!(!ui_dump_unavailable(124, "<hierarchy/>"));
    let notice = ui_dump_unavailable_notice(124, 6001);
    assert_eq!(
        notice,
        "ui_snapshot unavailable: animations prevented uiautomator idle; \
         inspect with screenshot/capture_burst (exit 124, 6001ms)"
    );
}

#[test]
fn ui_dump_notice_blames_animations_only_for_timeout_codes() {
    for code in [124, 137] {
        let notice = ui_dump_notice(code, 6001, "some stderr");
        assert!(notice.contains("animations prevented"), "{code}: {notice}");
        assert!(
            notice.contains(&format!("(exit {code}, 6001ms)")),
            "{notice}"
        );
    }
    let failed = ui_dump_notice(1, 42, "java.lang.SecurityException: permission denied");
    assert!(failed.contains("dump failed (exit 1, 42ms)"), "{failed}");
    assert!(failed.contains("SecurityException"), "{failed}");
    assert!(!failed.contains("animations"), "{failed}");
    let empty = ui_dump_notice(2, 7, "  \n");
    assert!(empty.contains("dump failed (exit 2, 7ms)"), "{empty}");
    assert!(!empty.contains("animations"), "{empty}");
}

/// Runner whose dump always times out (exit 124 + empty stdout, or a
/// rendered command-timeout error) or fails outright (`fail_output`:
/// exit 1 with a permission error on stderr); every other command
/// succeeds.
struct DumpTimeoutRunner {
    calls: Mutex<Vec<String>>,
    timeout_error: bool,
    fail_output: bool,
}

impl RishRunner for DumpTimeoutRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.calls.lock().expect("calls").push(cmd.to_owned());
            if cmd.contains("uiautomator dump") {
                if self.fail_output {
                    return Ok(RishOutput {
                        code: 1,
                        stdout: Vec::new(),
                        stderr: "java.lang.SecurityException: permission denied".to_owned(),
                    });
                }
                if self.timeout_error {
                    return Err("mesa-pilot command_timeout after 10000ms \
                         (fgs=on, mesa=background): device-side timeout killed \
                         the command\nstderr: "
                        .to_owned());
                }
                return Ok(RishOutput {
                    code: 124,
                    stdout: Vec::new(),
                    stderr: String::new(),
                });
            }
            Ok(RishOutput {
                code: 0,
                stdout: b"ok".to_vec(),
                stderr: String::new(),
            })
        })
    }
}

fn dump_timeout_server(
    dir: &std::path::Path,
    timeout_error: bool,
) -> (Arc<PilotService>, PilotServer, Arc<DumpTimeoutRunner>) {
    let runner = Arc::new(DumpTimeoutRunner {
        calls: Mutex::new(Vec::new()),
        timeout_error,
        fail_output: false,
    });
    let service = Arc::new(PilotService::with_runner(
        dir,
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    service.cache_snapshot(vec![crate::pilot::ui_tree::UiElement {
        ref_id: "e7".to_owned(),
        text: "Keep me".to_owned(),
        ..Default::default()
    }]);
    (service.clone(), PilotServer::new(service), runner)
}

fn assert_cached_snapshot_kept(service: &PilotService) {
    let cached = service.cached_snapshot().expect("cached snapshot kept");
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].ref_id, "e7");
}

#[tokio::test]
async fn ui_snapshot_exit_124_is_a_notice_and_followups_still_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (service, server, runner) = dump_timeout_server(dir.path(), false);

    let snapshot = response(
        &server,
        r#"{"jsonrpc":"2.0","id":60,"method":"tools/call","params":{
            "name":"ui_snapshot","arguments":{}}}"#,
    )
    .await;
    assert_eq!(snapshot["result"]["isError"], false);
    let text = snapshot["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        text.starts_with(
            "ui_snapshot unavailable: animations prevented uiautomator idle; \
             inspect with screenshot/capture_burst"
        ),
        "{text}"
    );
    assert!(text.contains("(exit 124,"), "{text}");
    assert_cached_snapshot_kept(&service);

    let logs = response(
        &server,
        r#"{"jsonrpc":"2.0","id":61,"method":"tools/call","params":{
            "name":"watch_logs","arguments":{"package":"com.example.app"}}}"#,
    )
    .await;
    assert_eq!(logs["result"]["isError"], false);

    service.set_status(mesa_proto::ShizukuStatus {
        state: mesa_proto::ShizukuState::Connected,
        uid: 2000,
        message: String::new(),
        rish_path: String::new(),
        dex_path: String::new(),
    });
    let returned = response(
        &server,
        r#"{"jsonrpc":"2.0","id":62,"method":"tools/call","params":{
            "name":"return_to_mesa","arguments":{}}}"#,
    )
    .await;
    assert_eq!(returned["result"]["isError"], false);

    let calls = runner.calls.lock().expect("calls").clone();
    let dump_at = calls
        .iter()
        .position(|call| call.contains("uiautomator dump"))
        .expect("dump ran");
    let logs_at = calls
        .iter()
        .position(|call| call.contains("logcat"))
        .expect("watch_logs ran after the timed-out dump");
    let return_at = calls
        .iter()
        .position(|call| call.contains("am start -n com.thamir.mesa/"))
        .expect("return_to_mesa ran after the timed-out dump");
    assert!(dump_at < logs_at && logs_at < return_at, "{calls:?}");
}

#[tokio::test]
async fn ui_snapshot_command_timeout_error_is_also_a_notice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (service, server, _runner) = dump_timeout_server(dir.path(), true);
    let snapshot = response(
        &server,
        r#"{"jsonrpc":"2.0","id":63,"method":"tools/call","params":{
            "name":"ui_snapshot","arguments":{}}}"#,
    )
    .await;
    assert_eq!(snapshot["result"]["isError"], false);
    let text = snapshot["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("(exit 124,"), "{text}");
    assert_cached_snapshot_kept(&service);
}

#[tokio::test]
async fn ui_snapshot_non_timeout_failure_surfaces_the_real_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let failing = Arc::new(DumpTimeoutRunner {
        calls: Mutex::new(Vec::new()),
        timeout_error: false,
        fail_output: true,
    });
    let failing_service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        failing,
    ));
    failing_service.cache_snapshot(vec![crate::pilot::ui_tree::UiElement {
        ref_id: "e7".to_owned(),
        text: "Keep me".to_owned(),
        ..Default::default()
    }]);
    let server = PilotServer::new(failing_service.clone());
    let snapshot = response(
        &server,
        r#"{"jsonrpc":"2.0","id":65,"method":"tools/call","params":{
            "name":"ui_snapshot","arguments":{}}}"#,
    )
    .await;
    assert_eq!(snapshot["result"]["isError"], false);
    let text = snapshot["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("dump failed (exit 1,"), "{text}");
    assert!(text.contains("SecurityException"), "{text}");
    assert!(!text.contains("animations prevented"), "{text}");
    assert_cached_snapshot_kept(&failing_service);
}

#[tokio::test]
async fn wait_for_ui_treats_unavailable_dump_as_not_yet_visible() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_service, server, runner) = dump_timeout_server(dir.path(), false);
    let waiting = response(
        &server,
        r#"{"jsonrpc":"2.0","id":64,"method":"tools/call","params":{
            "name":"wait_for_ui","arguments":{"text_or_id":"Go","timeout_sec":1}}}"#,
    )
    .await;
    assert_eq!(waiting["result"]["isError"], true);
    let text = waiting["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("timed out after 1s waiting"), "{text}");
    let dumps = runner
        .calls
        .lock()
        .expect("calls")
        .iter()
        .filter(|call| call.contains("uiautomator dump"))
        .count();
    assert!(
        dumps >= 2,
        "polling continued past unavailable dumps: {dumps}"
    );
}

/// Runner whose first stdin install fails with a signature mismatch;
/// every later install succeeds. Shell and stdin calls share one
/// ordered event log so uninstall-then-reinstall order is checkable.
struct SignatureRunner {
    events: Mutex<Vec<String>>,
    stdin_attempts: Mutex<usize>,
}

impl SignatureRunner {
    fn events(&self) -> Vec<String> {
        self.events.lock().expect("events").clone()
    }
}

impl RishRunner for SignatureRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.events.lock().expect("events").push(cmd.to_owned());
            let stdout: Vec<u8> = if cmd.contains("dumpsys package") {
                b"versionName=9.8.7\nversionCode=99 minSdk=24\n".to_vec()
            } else {
                b"Success\n".to_vec()
            };
            Ok(RishOutput {
                code: 0,
                stdout,
                stderr: String::new(),
            })
        })
    }

    fn run_shell_stdin<'a>(
        &'a self,
        cmd: &'a str,
        _stdin: Vec<u8>,
        _timeout: Duration,
        _cancel: &'a CancellationToken,
    ) -> RishFuture<'a> {
        Box::pin(async move {
            self.events
                .lock()
                .expect("events")
                .push(format!("stdin:{cmd}"));
            let mut attempts = self.stdin_attempts.lock().expect("attempts");
            *attempts += 1;
            if *attempts == 1 {
                Ok(RishOutput {
                    code: 1,
                    stdout: b"Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Package \
                              com.bim.kmlgenerator signatures do not match previously \
                              installed version; ignoring!]\n"
                        .to_vec(),
                    stderr: String::new(),
                })
            } else {
                Ok(RishOutput {
                    code: 0,
                    stdout: b"Success\npackage:com.bim.kmlgenerator\n".to_vec(),
                    stderr: String::new(),
                })
            }
        })
    }
}

fn signature_server(dir: &std::path::Path) -> (PilotServer, Arc<SignatureRunner>) {
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace dir");
    std::fs::write(workspace.join("app.apk"), b"fake-apk-bytes").expect("apk bytes");
    let runner = Arc::new(SignatureRunner {
        events: Mutex::new(Vec::new()),
        stdin_attempts: Mutex::new(0),
    });
    let service = Arc::new(PilotService::with_runner(
        dir,
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    (PilotServer::new(service), runner)
}

fn stdin_event_count(events: &[String]) -> usize {
    events
        .iter()
        .filter(|event| event.starts_with("stdin:"))
        .count()
}

#[tokio::test]
async fn signature_mismatch_without_replace_only_hints() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (server, runner) = signature_server(dir.path());
    let failed = response(
        &server,
        r#"{"jsonrpc":"2.0","id":70,"method":"tools/call","params":{
            "name":"install_apk","arguments":{"path":"/workspace/app.apk"}}}"#,
    )
    .await;
    assert_eq!(failed["result"]["isError"], true);
    let text = failed["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        text.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"),
        "{text}"
    );
    assert!(
        text.contains("retry with replace_on_signature_mismatch=true or call uninstall_app"),
        "{text}"
    );
    let events = runner.events();
    assert!(
        !events.iter().any(|event| event.contains("uninstall")),
        "{events:?}"
    );
    assert_eq!(stdin_event_count(&events), 1, "{events:?}");
}

#[tokio::test]
async fn signature_mismatch_with_replace_uninstalls_then_reinstalls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (server, runner) = signature_server(dir.path());
    let replaced = response(
        &server,
        r#"{"jsonrpc":"2.0","id":71,"method":"tools/call","params":{
            "name":"install_apk","arguments":{
                "path":"/workspace/app.apk",
                "replace_on_signature_mismatch":true}}}"#,
    )
    .await;
    assert_eq!(replaced["result"]["isError"], false);
    let text = replaced["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        text.starts_with(
            "replaced com.bim.kmlgenerator (signature mismatch): \
             uninstalled and reinstalled"
        ),
        "{text}"
    );
    assert!(text.contains("versionName=9.8.7"), "{text}");
    let events = runner.events();
    let first_stdin = events
        .iter()
        .position(|event| event.starts_with("stdin:"))
        .expect("first install");
    let uninstall_command =
        crate::pilot::apps::uninstall_command("com.bim.kmlgenerator").expect("command");
    let uninstall = events
        .iter()
        .position(|event| event == &uninstall_command)
        .expect("uninstall ran");
    let second_stdin = events
        .iter()
        .rposition(|event| event.starts_with("stdin:"))
        .expect("retry install");
    assert!(
        first_stdin < uninstall && uninstall < second_stdin,
        "{events:?}"
    );
    assert_eq!(stdin_event_count(&events), 2, "{events:?}");
}

#[tokio::test]
async fn signature_mismatch_replace_refuses_protected_packages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (server, runner) = signature_server(dir.path());
    let refused = response(
        &server,
        r#"{"jsonrpc":"2.0","id":72,"method":"tools/call","params":{
            "name":"install_apk","arguments":{
                "path":"/workspace/app.apk",
                "package":"com.thamir.mesa.dev",
                "replace_on_signature_mismatch":true}}}"#,
    )
    .await;
    assert_eq!(refused["result"]["isError"], true);
    let text = refused["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        text.contains("refused: com.thamir.mesa.dev is protected"),
        "{text}"
    );
    let events = runner.events();
    assert!(
        !events.iter().any(|event| event.contains("uninstall")),
        "{events:?}"
    );
    assert_eq!(stdin_event_count(&events), 1, "{events:?}");
}

#[tokio::test]
async fn uninstall_app_refuses_protected_and_runs_pm_uninstall() {
    let (_dir, _service, server, runner) = server();

    let refused = response(
        &server,
        r#"{"jsonrpc":"2.0","id":73,"method":"tools/call","params":{
            "name":"uninstall_app","arguments":{"package":"com.thamir.mesa.dev"}}}"#,
    )
    .await;
    assert_eq!(refused["result"]["isError"], true);
    let text = refused["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        text.contains("refused: com.thamir.mesa.dev is protected"),
        "{text}"
    );
    // Refused before any host call.
    assert!(runner.calls().is_empty());
    assert!(runner.stdin_calls().is_empty());

    let uninstalled = response(
        &server,
        r#"{"jsonrpc":"2.0","id":74,"method":"tools/call","params":{
            "name":"uninstall_app","arguments":{"package":"com.bim.kmlgenerator"}}}"#,
    )
    .await;
    assert_eq!(uninstalled["result"]["isError"], false);
    let uninstall_command =
        crate::pilot::apps::uninstall_command("com.bim.kmlgenerator").expect("command");
    assert!(runner.calls().iter().any(|call| call == &uninstall_command));
}

#[tokio::test]
async fn it_tells_how_smoothly_an_app_moves_while_it_is_played() {
    let (_dir, _service, server, runner) = server();
    let play = json!({"actions": [{"wait": 1}], "smoothness": "com.example.app"});
    let played = call_tool(&server, "run_actions", play).await;
    let text = played["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.starts_with("ran 1 action(s)"), "{text}");
    assert!(
        text.contains("(300 pictures;") && text.ends_with("SMOOTH."),
        "{text}"
    );
    let bad = json!({"package": "x; reboot"});
    let refused = call_tool(&server, "measure_smoothness", bad).await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    // Android's list is only emptied for an app that is not in it.
    let began = || {
        runner
            .calls()
            .iter()
            .any(|call| call == smooth::BEGIN_AGAIN)
    };
    assert!(!began());
    let play = json!({"actions": [{"wait": 1}], "smoothness": "com.example.new"});
    let played = call_tool(&server, "run_actions", play).await;
    let text = played["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("no new picture of com.example.new"), "{text}");
    assert!(began());
}

#[tokio::test]
async fn a_locked_app_is_neither_seen_nor_touched_but_can_be_left() {
    let (_dir, service, server, runner) = server();
    let fib = ("com.example.app".to_owned(), "FIB".to_owned());
    service.lock_apps([fib].into()).await;
    let call = |name: &str, args: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{
                "name":"{name}","arguments":{args}}}}}"#
        )
    };
    for (name, args) in [
        ("screenshot", "{}"),
        ("ui_snapshot", "{}"),
        ("tap", r#"{"x":10,"y":20}"#),
        ("press_key", r#"{"key":"ENTER"}"#),
        ("run_actions", r#"{"actions":[{"tap":{"x":10,"y":20}}]}"#),
    ] {
        let refused = response(&server, &call(name, args)).await;
        let text = refused["result"]["content"][0]["text"].to_string();
        assert_eq!(refused["result"]["isError"], true, "{name}: {text}");
        assert!(text.contains("FIB is locked"), "{name}: {text}");
    }
    let touched = |call: &String| call.contains("screencap") || call.contains("input ");
    assert!(!runner.calls().iter().any(touched), "{:?}", runner.calls());

    let left = response(&server, &call("press_key", r#"{"key":"HOME"}"#)).await;
    assert_eq!(left["result"]["isError"], false, "{left}");
    service.lock_apps([].into()).await;
    let tapped = response(&server, &call("tap", r#"{"x":10,"y":20}"#)).await;
    assert_eq!(tapped["result"]["isError"], false, "{tapped}");
}

struct BlockingRunner;

impl RishRunner for BlockingRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            cancel.cancelled().await;
            Err(crate::pilot::rish::CANCELLED.to_owned())
        })
    }
}

#[tokio::test]
async fn stop_active_cancels_an_in_flight_tool_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(BlockingRunner),
    ));
    let server = Arc::new(PilotServer::new(Arc::clone(&service)));
    let request =
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_packages"}}"#;
    let task = tokio::spawn(async move { server.handle_line(request).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(service.is_active());
    assert!(service.stop_active());
    let text = task.await.expect("task").expect("response");
    let value: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(value["result"]["isError"], true);
    assert!(value["result"]["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("stopped"));
    assert!(!service.is_active());
    // Nothing was running, so a second stop reports no active work.
    assert!(!service.stop_active());
}

async fn call_tool(server: &PilotServer, name: &str, arguments: Value) -> Value {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    });
    response(server, &request.to_string()).await
}

fn result_text(value: &Value) -> String {
    value["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Runner that fails (exit 3, `Error:` on stderr) every command containing
/// `fail_on`; every other command succeeds with empty output.
struct FailingRunner {
    calls: Mutex<Vec<String>>,
    fail_on: &'static str,
}

impl FailingRunner {
    fn input_calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|call| !call.contains("uiautomator") && *call != "id")
            .cloned()
            .collect()
    }
}

impl RishRunner for FailingRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.calls.lock().expect("calls").push(cmd.to_owned());
            let failed = cmd.contains(self.fail_on);
            Ok(RishOutput {
                code: if failed { 3 } else { 0 },
                stdout: Vec::new(),
                stderr: if failed {
                    "Error: injected failure".to_owned()
                } else {
                    String::new()
                },
            })
        })
    }
}

fn failing_server(fail_on: &'static str) -> (TempDir, PilotServer, Arc<FailingRunner>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(FailingRunner {
        calls: Mutex::new(Vec::new()),
        fail_on,
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    (dir, PilotServer::new(service), runner)
}

#[tokio::test]
async fn run_actions_runs_in_order_and_stops_at_the_first_failure() {
    let (_dir, server, runner) = failing_server("keyevent 4");
    let ok = call_tool(
        &server,
        "run_actions",
        json!({"actions": [
            {"tap": {"x": 1, "y": 2}},
            {"wait": 1},
            {"swipe": {"x1": 0, "y1": 0, "x2": 9, "y2": 9}},
        ]}),
    )
    .await;
    assert_eq!(ok["result"]["isError"], false, "{ok}");
    assert!(result_text(&ok).starts_with("ran 3 action(s)"));
    assert_eq!(
        runner.input_calls(),
        vec!["input tap 1 2".to_owned(), "input swipe 0 0 9 9".to_owned()]
    );

    let failed = call_tool(
        &server,
        "run_actions",
        json!({"actions": [
            {"tap": {"x": 5, "y": 6}},
            {"press_key": "BACK"},
            {"tap": {"x": 7, "y": 8}},
        ]}),
    )
    .await;
    assert_eq!(failed["result"]["isError"], true);
    let text = result_text(&failed);
    assert!(text.contains("2. press_key FAILED"), "{text}");
    assert!(text.contains("stopped at action 2 of 3"), "{text}");
    let calls = runner.input_calls();
    assert!(calls.contains(&"input tap 5 6".to_owned()));
    assert!(!calls.contains(&"input tap 7 8".to_owned()), "{calls:?}");

    // A malformed batch is rejected before anything runs.
    let before = runner.input_calls().len();
    let bad = call_tool(
        &server,
        "run_actions",
        json!({"actions": [{"tap": {"x": 1, "y": 1}}, {"explode": {}}]}),
    )
    .await;
    assert_eq!(bad["result"]["isError"], true);
    assert_eq!(runner.input_calls().len(), before);
}

#[tokio::test]
async fn type_text_never_pastes_when_the_clipboard_write_fails() {
    let (_dir, server, runner) = failing_server("cmd clipboard");
    let typed = call_tool(&server, "type_text", json!({"text": "سڵاو"})).await;
    assert_eq!(typed["result"]["isError"], true);
    let text = result_text(&typed);
    assert!(
        text.contains("type_text failed; 1 later command(s) were not run"),
        "{text}"
    );
    let calls = runner.input_calls();
    assert!(
        !calls.iter().any(|call| call.contains("keyevent 279")),
        "PASTE must not run after a failed clipboard write"
    );

    // Printable ASCII with spaces never touches the clipboard at all.
    let ascii = call_tool(&server, "type_text", json!({"text": "My cat"})).await;
    assert_eq!(ascii["result"]["isError"], false);
    let calls = runner.input_calls();
    assert!(
        calls.contains(&"input text 'My%scat'".to_owned()),
        "{calls:?}"
    );
}

#[tokio::test]
async fn draw_path_sends_one_continuous_gesture_per_stroke() {
    let (_dir, _service, server, runner) = server();
    let drawn = call_tool(
        &server,
        "draw_path",
        json!({"strokes": [[[10, 20], [30, 40]], [[50, 60]]]}),
    )
    .await;
    assert_eq!(drawn["result"]["isError"], false, "{drawn}");
    let text = result_text(&drawn);
    assert!(text.contains("stroke 1 (2 points)"), "{text}");
    assert!(text.contains("stroke 2 (1 points)"), "{text}");
    let calls = runner.calls();
    assert!(calls.contains(
        &"input motionevent DOWN 10 20; input motionevent MOVE 30 40; \
          input motionevent UP 30 40"
            .to_owned()
    ));
    assert!(calls.contains(&"input motionevent DOWN 50 60; input motionevent UP 50 60".to_owned()));
}

#[tokio::test]
async fn tap_by_text_reads_the_ui_and_snapshot_after_returns_fresh_refs() {
    let (_dir, _service, server, runner) = server();
    let tapped = call_tool(
        &server,
        "tap",
        json!({"text": "go", "snapshot_after": true, "settle_ms": 0}),
    )
    .await;
    assert_eq!(tapped["result"]["isError"], false, "{tapped}");
    let text = result_text(&tapped);
    assert!(text.contains("input tap 60 40"), "{text}");
    assert!(text.contains("UI after 0 ms"), "{text}");
    assert!(text.contains("[e1]"), "{text}");
    let calls = runner.calls();
    let dump_index = calls.iter().position(|call| call.contains("uiautomator"));
    let tap_index = calls.iter().position(|call| call == "input tap 60 40");
    assert!(dump_index.is_some() && dump_index < tap_index, "{calls:?}");

    let missing = call_tool(&server, "tap", json!({"text": "Nowhere"})).await;
    assert_eq!(missing["result"]["isError"], true);
    assert!(result_text(&missing).contains("no on-screen element matches text 'Nowhere'"));
}

#[tokio::test]
async fn launch_app_can_verify_the_opened_screen_in_the_same_turn() {
    let (_dir, _service, server, runner) = server();

    // Without after-verify, launching costs exactly the launch command: no
    // snapshot dump the caller has to pay a second turn for.
    let plain = call_tool(&server, "launch_app", json!({"package": "com.example.app"})).await;
    assert_eq!(plain["result"]["isError"], false, "{plain}");
    let calls = runner.calls();
    assert!(
        calls.iter().any(|call| call.contains("com.example.app")),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|call| call.contains("uiautomator dump")),
        "a plain launch_app must not dump the UI: {calls:?}"
    );

    // snapshot_after folds the post-launch hierarchy into the same result.
    let verified = call_tool(
        &server,
        "launch_app",
        json!({"package": "com.example.app", "snapshot_after": true, "settle_ms": 0}),
    )
    .await;
    assert_eq!(verified["result"]["isError"], false, "{verified}");
    let text = result_text(&verified);
    assert!(text.contains("UI after 0 ms:"), "{text}");
    assert!(text.contains("Go"), "{text}");
}

#[tokio::test]
async fn after_verify_options_are_advertised_on_launch_app_and_draw_path() {
    let (_dir, _service, server, _runner) = server();
    let listed = response(&server, r#"{"jsonrpc":"2.0","id":9,"method":"tools/list"}"#).await;
    let tools = listed["result"]["tools"].as_array().expect("tools");
    let properties = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} listed"))["inputSchema"]["properties"]
            .clone()
    };

    let launch = properties("launch_app");
    for key in [
        "snapshot_after",
        "screenshot_after",
        "verify_after",
        "max_width",
        "quality",
        "grid",
        "settle_ms",
    ] {
        assert!(launch.get(key).is_some(), "launch_app lacks {key}");
    }
    assert_eq!(launch["verify_after"]["enum"], json!(["diff"]));

    // draw_path accepts shape objects as well as raw point lists.
    let draw = properties("draw_path");
    assert_eq!(draw["strokes"]["items"]["type"], json!(["array", "object"]));
    let description = draw["strokes"]["items"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(description.contains("circle"), "{description}");
}

#[tokio::test]
async fn show_text_displays_unicode_replaces_and_clears_without_device_input() {
    let (_dir, service, server, runner) = server();
    let messages = Arc::new(Mutex::new(Vec::new()));
    let sent = messages.clone();
    service.set_host_request_sink(Some(Arc::new(move |kind, payload| {
        if kind == "pilot_text" {
            let (id, body) = payload.split_once('\t').expect("request id");
            sent.lock().unwrap().push(body.to_owned());
            let status = if body.ends_with('\t') {
                "cleared"
            } else {
                "shown"
            };
            assert!(crate::pilot::prompt::take_reply(&format!(
                "pilot_text_reply\t{id}\t{status}"
            )));
        }
    })));
    let words = "پایتەختی فەرەنسا چییە؟\nAnswer in Sorani.";
    let shown = call_tool(&server, "show_text", json!({"text":words})).await;
    assert_eq!(shown["result"]["isError"], false, "{shown}");
    assert!(result_text(&shown).contains("30 seconds"));
    assert!(!result_text(&shown).contains(words));
    assert!(!super::is_read_only_tool("show_text"));
    let batch = call_tool(
        &server,
        "run_actions",
        json!({"actions":[
            {"show_text":"Open Calculator"},
            {"show_text":{"text":"Stop", "duration_sec":5, "position":"center"}},
            {"show_text":""}
        ]}),
    )
    .await;
    assert_eq!(batch["result"]["isError"], false, "{batch}");
    assert!(result_text(&batch).contains("Text cleared"));
    assert_eq!(
        *messages.lock().unwrap(),
        [
            format!("30\ttop\t{words}"),
            "30\ttop\tOpen Calculator".to_owned(),
            "5\tcenter\tStop".to_owned(),
            "30\ttop\t".to_owned(),
        ]
    );
    assert!(runner.calls().is_empty(), "{:?}", runner.calls());
    assert!(runner.stdin_calls().is_empty());
}

#[tokio::test]
async fn show_text_validates_batches_before_input() {
    let (_dir, _service, server, runner) = server();
    for invalid in [
        json!({"text": "hi", "position":"left"}),
        json!({"text": "hi", "duration_sec":0}),
        json!({"text": "hi", "duration_sec":121}),
        json!({"text": "hi", "ref_id":"e1"}),
        json!({"text": "a\nb\nc\nd\ne"}),
        json!({"text": "x".repeat(161)}),
        json!({"text": 42}),
        json!({}),
    ] {
        let batch = call_tool(
            &server,
            "run_actions",
            json!({"actions":[
                {"press_key":"BACK"}, {"show_text":invalid}
            ]}),
        )
        .await;
        assert_eq!(batch["result"]["isError"], true, "{batch}");
        assert!(result_text(&batch).contains("action 2"), "{batch}");
    }
    assert!(runner.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn show_text_requires_android_confirmation_and_honors_stop() {
    let (_dir, service, server, runner) = server();
    let missing = call_tool(&server, "show_text", json!({"text":"test"})).await;
    assert_eq!(missing["result"]["isError"], true);
    assert!(result_text(&missing).contains("did not confirm"));
    service.set_host_request_sink(Some(Arc::new(|kind, payload| {
        assert_eq!(kind, "pilot_text");
        let (id, _) = payload.split_once('\t').unwrap();
        crate::pilot::prompt::take_reply(&format!("pilot_text_reply\t{id}\tpermission"));
    })));
    let denied = call_tool(&server, "show_text", json!({"text":"hi"})).await;
    assert_eq!(denied["result"]["isError"], true);
    assert!(result_text(&denied).contains("display over other apps"));
    let call = service.begin_call();
    call.token.cancel();
    let stopped = server
        .dispatch("show_text", &json!({"text":"hi"}), &call)
        .await;
    assert!(stopped.is_error);
    assert_eq!(stopped.text, crate::pilot::rish::NOT_SENT);
    assert!(runner.calls().is_empty());
}

#[tokio::test]
async fn show_text_ignores_late_replies_when_a_call_is_cancelled() {
    let (_dir, service, server, _runner) = server();
    let (requests, mut observed) = tokio::sync::mpsc::unbounded_channel();
    service.set_host_request_sink(Some(Arc::new(move |kind, payload| {
        if kind == "pilot_text" {
            let (id, _) = payload.split_once('\t').unwrap();
            requests.send(id.to_owned()).unwrap();
        }
    })));
    let first = service.begin_call();
    let second = service.begin_call();
    let ack = async {
        let old_id = observed.recv().await.unwrap();
        let new_id = observed.recv().await.unwrap();
        assert_ne!(old_id, new_id);
        first.token.cancel();
        tokio::task::yield_now().await;
        assert!(crate::pilot::prompt::take_reply(&format!(
            "pilot_text_reply\t{old_id}\tpermission"
        )));
        assert!(crate::pilot::prompt::take_reply(&format!(
            "pilot_text_reply\t{new_id}\tshown"
        )));
        assert!(!crate::pilot::prompt::take_reply("a11y_state\t1"));
    };
    let args = json!({"text":"Hello", "position":"bottom", "duration_sec":120});
    let (a, b, ()) = tokio::join!(
        biased;
        server.dispatch("show_text", &args, &first),
        server.dispatch("show_text", &args, &second),
        ack,
    );
    assert!(a.is_error);
    assert!(!b.is_error);
    assert!(b.text.contains("bottom for 120 seconds"));
}

#[tokio::test]
async fn zero_exit_launch_error_stops_pilot_before_the_next_input() {
    let (_dir, _service, server, runner) = server();
    let plain = call_tool(
        &server,
        "launch_app",
        json!({"package":"com.example.notinstalled"}),
    )
    .await;
    assert_eq!(plain["result"]["isError"], true, "{plain}");
    let batch = call_tool(
        &server,
        "run_actions",
        json!({"actions":[
            {"launch_app":"com.example.notinstalled"}, {"press_key":"HOME"}
        ]}),
    )
    .await;
    assert_eq!(batch["result"]["isError"], true, "{batch}");
    assert!(result_text(&batch).contains("unable to resolve"), "{batch}");
    assert!(!runner.calls().iter().any(|cmd| cmd.contains("keyevent")));
}
