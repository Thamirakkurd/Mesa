use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::{
    builtin_tool_specs, ui_dump_notice, ui_dump_unavailable, ui_dump_unavailable_notice,
    PilotServer,
};
use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use crate::pilot::PilotService;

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
            let stdout: Vec<u8> = if cmd == "pm list packages" {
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
async fn initialize_and_tools_list_expose_the_twenty_tools() {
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
    assert_eq!(tools.len(), 20);
    assert_eq!(builtin_tool_specs().len(), 20);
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
        "tap",
        "long_press",
        "swipe",
        "type_text",
        "press_key",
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
    assert_eq!(
        stdin_calls[0].0,
        crate::pilot::apps::install_apk_stdin_command()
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
            "monkey -p 'com.example.app' -c android.intent.category.LAUNCHER 1".to_owned(),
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
