use std::sync::atomic::AtomicUsize;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use super::*;
use crate::pilot::changes::Settle;
use crate::pilot::rish::{RishFuture, RishOutput};

struct NoShell;

impl RishRunner for NoShell {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async { Ok(RishOutput::default()) })
    }
}

async fn connect(port: u16, hello: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    stream
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .expect("hello");
    stream
}

/// Answer each line with `reply(line)` until the client leaves.
async fn serve(stream: TcpStream, reply: impl Fn(&str) -> Vec<u8>) {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        writer.write_all(&reply(&line)).await.expect("reply");
    }
}

/// The driver's shell: `echo <text>` prints it, `sleep` runs until it is stopped.
async fn run_commands(stream: TcpStream) {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Some(command) = line.strip_prefix("RUN ") else {
            continue;
        };
        let (_limit, command) = command.split_once(' ').expect("limit");
        let command = String::from_utf8(STANDARD.decode(command).expect("base64")).expect("text");
        let answer = if let Some(text) = command.strip_prefix("echo ") {
            format!("EXIT 3 {} 4\n{text}oops", text.len())
        } else {
            while lines.next_line().await.expect("read").expect("line") != "STOP" {}
            "ERR stopped\n".to_owned()
        };
        writer.write_all(answer.as_bytes()).await.expect("reply");
    }
}

/// A client joined to a pretend driver. Returns the events connection too.
async fn joined(
    commands: impl Fn(&str) -> Vec<u8> + Send + 'static,
    frames: impl Fn(&str) -> Vec<u8> + Send + 'static,
) -> (Arc<DriverClient>, TcpStream) {
    let client = Arc::new(DriverClient::new(Arc::new(NoShell), "com.thamir.mesa"));
    let events = attach(&client, commands, frames).await;
    (client, events)
}

async fn attach(
    client: &DriverClient,
    commands: impl Fn(&str) -> Vec<u8> + Send + 'static,
    frames: impl Fn(&str) -> Vec<u8> + Send + 'static,
) -> TcpStream {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let accepted = tokio::spawn(async move {
        accept(listener, "token", Duration::from_secs(5))
            .await
            .expect("accept")
    });
    tokio::spawn(serve(connect(port, "token cmd").await, commands));
    tokio::spawn(serve(connect(port, "token frames").await, frames));
    let events = connect(port, "token events").await;
    tokio::spawn(run_commands(connect(port, "token shell").await));
    client.adopt(accepted.await.expect("join"));
    events
}

fn none(_: &str) -> Vec<u8> {
    Vec::new()
}

#[test]
fn the_token_is_never_in_the_arguments() {
    let command = DriverClient::launch_command("com.thamir.mesa", 43210, "secret");
    assert!(command.contains("MESA_DRIVER_TOKEN='secret'"));
    assert!(command.contains("com.thamir.mesa.driver.Main 43210 >"));
}

#[tokio::test]
async fn a_stranger_cannot_take_the_drivers_place() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let accepted =
        tokio::spawn(async move { accept(listener, "token", Duration::from_secs(5)).await });
    let _stranger = connect(port, "wrong cmd").await;
    let mut _driver = Vec::new();
    for role in ["cmd", "frames", "events", "shell"] {
        _driver.push(connect(port, &format!("token {role}")).await);
    }
    assert!(accepted.await.expect("join").is_ok());
}

#[tokio::test]
async fn commands_and_screenshots_are_answered() {
    let (client, _events) = joined(
        |line| format!("OK {line}\n").into_bytes(),
        |line| {
            assert_eq!(line, "FRAME 512 74 0");
            [b"FRAME 540 1200 4\n".as_slice(), b"\xff\xd8\xff\xd9"].concat()
        },
    )
    .await;
    assert_eq!(
        client.ask("TAP 1 2 0".into()).await.unwrap(),
        "OK TAP 1 2 0"
    );
    let frame = client.frame("FRAME 512 74 0".into()).await.expect("frame");
    assert_eq!((frame.width, frame.height), (540, 1200));
    assert_eq!(frame.jpeg, b"\xff\xd8\xff\xd9");
}

#[tokio::test]
async fn a_shell_command_keeps_output_and_errors_apart() {
    let (client, _events) = joined(none, none).await;
    let cancel = CancellationToken::new();
    let limit = Duration::from_secs(5);
    let output = client.shell("echo line\nو", limit, &cancel).await.unwrap();
    assert_eq!(output.stdout, "line\nو".as_bytes());
    assert_eq!((output.stderr.as_str(), output.code), ("oops", 3));
}

#[tokio::test]
async fn a_stopped_shell_command_leaves_the_connection_usable() {
    let (client, _events) = joined(none, none).await;
    let cancel = CancellationToken::new();
    let limit = Duration::from_secs(5);
    // The caller gives up, and later the user says stop.
    let soon = Duration::from_millis(20);
    assert!(timeout(soon, client.shell("sleep 9", limit, &cancel))
        .await
        .is_err());
    let (stopped, ()) = tokio::join!(client.shell("sleep 9", limit, &cancel), async {
        tokio::time::sleep(soon).await;
        cancel.cancel();
    });
    assert_eq!(stopped, Err(HandsError::Refused("stopped".to_owned())));
    let unsent = client.shell("echo no", limit, &cancel).await.unwrap_err();
    assert!(matches!(unsent, HandsError::NotSent(_)));
    let next = client
        .shell("echo again", limit, &CancellationToken::new())
        .await;
    assert_eq!(next.unwrap().stdout, b"again");
}

#[tokio::test]
async fn an_abandoned_command_does_not_answer_the_next_one() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let accepted = tokio::spawn(async move {
        accept(listener, "token", Duration::from_secs(5))
            .await
            .expect("accept")
    });
    let commands = connect(port, "token cmd").await;
    tokio::spawn(async move {
        let (reader, mut writer) = commands.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let answer = format!("OK {line}\n");
            writer.write_all(answer.as_bytes()).await.expect("reply");
        }
    });
    let _frames = connect(port, "token frames").await;
    let _events = connect(port, "token events").await;
    let _shell = connect(port, "token shell").await;
    let client = DriverClient::new(Arc::new(NoShell), "com.thamir.mesa");
    client.adopt(accepted.await.expect("join"));

    let first = timeout(Duration::from_millis(20), client.ask("FIRST".into())).await;
    assert!(first.is_err(), "the caller gave up");
    assert_eq!(client.ask("SECOND".into()).await.unwrap(), "OK SECOND");
}

#[tokio::test]
async fn a_lost_answer_is_not_reported_as_safe_to_repeat() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let accepted = tokio::spawn(async move {
        accept(listener, "token", Duration::from_secs(5))
            .await
            .expect("accept")
    });
    let commands = connect(port, "token cmd").await;
    let _frames = connect(port, "token frames").await;
    let _events = connect(port, "token events").await;
    let _shell = connect(port, "token shell").await;
    let client = DriverClient::new(Arc::new(NoShell), "com.thamir.mesa");
    client.adopt(accepted.await.expect("join"));
    tokio::spawn(async move {
        let mut line = String::new();
        let mut reader = BufReader::new(commands);
        reader.read_line(&mut line).await.expect("read");
        // The process dies after acting, before it can answer.
    });
    let lost = client.ask("TAP 1 2 0".into()).await.unwrap_err();
    assert!(!lost.may_retry(), "{lost:?}");
    // From now on nothing is sent, so the shell may be used.
    let next = client.ask("TAP 1 2 0".into()).await.unwrap_err();
    assert!(next.may_retry(), "{next:?}");
    assert!(!client.is_connected());
}

#[tokio::test]
async fn notices_wake_a_waiting_step() {
    let (client, mut events) = joined(none, none).await;
    events.write_all(b"V 1\n").await.expect("write");
    let mark = client.changes().mark();
    let waiting = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let wait = Settle {
                first: Duration::from_secs(3),
                quiet: Duration::from_millis(30),
                longest: Duration::from_secs(4),
            };
            client.changes().settle(mark, wait).await
        })
    };
    events.write_all(b"V 2\n").await.expect("write");
    assert!(waiting.await.expect("join"));
    drop(events);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!client.is_connected(), "a closed connection is noticed");
}

/// The floating assistant stands above an open keyboard, also while a model is thinking.
#[tokio::test]
async fn the_app_hears_where_the_keyboard_is() {
    let (client, mut events) = joined(none, none).await;
    let (heard, mut hears) = tokio::sync::mpsc::unbounded_channel();
    client.set_host_request_sink(Some(Arc::new(move |kind: &str, payload: &str| {
        let _ = heard.send(format!("{kind} {payload}"));
    })));
    events
        .write_all(b"V 1\nK 1500\nV 2\n")
        .await
        .expect("write");
    let open = hears.recv().await;
    assert_eq!(open.as_deref(), Some("assistant_dock_keyboard 1500"));
    drop(events);
    let gone = hears.recv().await;
    assert_eq!(gone.as_deref(), Some("assistant_dock_keyboard 0"));
}

/// A shell that plays the driver: it connects back as the real one would.
#[derive(Default)]
struct FakeLauncher {
    starts: AtomicUsize,
}

impl RishRunner for FakeLauncher {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.starts.fetch_add(1, Ordering::Relaxed);
            let token = cmd.split("TOKEN='").nth(1).expect("token");
            let token = token.split('\'').next().expect("token");
            let port = cmd.split("driver.Main ").nth(1).expect("port");
            let port = port.split(' ').next().expect("port");
            let port = port.parse().expect("port number");
            let ok = |_: &str| b"OK\n".to_vec();
            tokio::spawn(serve(connect(port, &format!("{token} cmd")).await, ok));
            let frames = connect(port, &format!("{token} frames")).await;
            let events = connect(port, &format!("{token} events")).await;
            let shell = connect(port, &format!("{token} shell")).await;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                drop((frames, events, shell));
            });
            Ok(RishOutput::default())
        })
    }
}

#[tokio::test]
async fn the_driver_starts_once_and_stays_stopped() {
    let shell = Arc::new(FakeLauncher::default());
    let client = Arc::new(DriverClient::new(shell.clone(), "com.thamir.mesa"));
    client.revive();
    tokio::task::yield_now().await;
    assert_eq!(shell.starts.load(Ordering::Relaxed), 0, "not wanted yet");
    client.prewarm();
    client.prewarm();
    client.start().await.expect("start");
    assert!(client.is_connected());
    assert_eq!(shell.starts.load(Ordering::Relaxed), 1);
    client.stop().await;
    assert!(!client.is_connected());
    client.revive();
    tokio::task::yield_now().await;
    assert_eq!(shell.starts.load(Ordering::Relaxed), 1);
}

mod reactions {
    use super::*;
    use crate::pilot::{mcp::PilotServer, PilotService};
    use mesa_proto::{ShizukuState, ShizukuStatus};
    use serde_json::{json, Value};

    const TREE: &[u8] = b"TREE {\"pkg\":\"org.example.timer\",\"w\":1000,\"h\":2000}\n";

    fn frame(red: bool) -> Vec<u8> {
        let rgb = if red { [255, 0, 0] } else { [0, 0, 255] };
        let picture = image::RgbImage::from_pixel(20, 40, image::Rgb(rgb));
        let mut jpeg = vec![];
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&picture)
            .unwrap();
        [format!("FRAME 20 40 {}\n", jpeg.len()).into_bytes(), jpeg].concat()
    }

    fn rules() -> Value {
        json!({"react":{"package":"org.example.timer","timeout_ms":2000,"rules":[
            {"area":[0,0,500,500],"rgb":[0,255,0],"tolerance":25,"min_percent":80,"tap":[500,500]},
            {"area":[500,0,1000,500],"rgb":[255,0,0],"tolerance":25,"min_percent":80,"swipe":[500,700,800,700,95]}
        ]}})
    }

    async fn batch(service: Arc<PilotService>, actions: Value) -> Value {
        let server = PilotServer::new(service);
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"run_actions","arguments":{"actions":actions}}});
        let result = server.handle_line(&request.to_string()).await.unwrap();
        serde_json::from_str::<Value>(&result).unwrap()["result"].clone()
    }

    /// Pictures that come with a failure are kept here and not beside the code.
    fn folder() -> std::path::PathBuf {
        std::env::temp_dir().join("mesa-pilot-tests")
    }

    fn service() -> Arc<PilotService> {
        Arc::new(PilotService::with_runner(
            &folder(),
            "com.thamir.mesa",
            Arc::new(NoShell),
        ))
    }

    #[tokio::test]
    async fn ordinary_input_and_a_live_cue_go_directly_to_the_driver() {
        let pilot = service();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let seq = AtomicUsize::new(0);
        let _events = attach(
            &pilot.driver(),
            move |line| {
                if line == "TREE 0" {
                    return TREE.to_vec();
                }
                seen.lock().unwrap().push(line.to_owned());
                b"OK\n".to_vec()
            },
            move |_| frame(seq.fetch_add(1, Ordering::Relaxed) > 0),
        )
        .await;
        let got=batch(pilot,json!([{"tap":{"x":4,"y":5}},{"swipe":{"x1":1,"y1":2,"x2":3,"y2":4,"display_id":2}},rules()])).await;
        assert_eq!(got["isError"], false, "{got}");
        assert!(
            got.to_string().contains("rule 2 matched in 2 frame"),
            "{got}"
        );
        assert_eq!(
            *sent.lock().unwrap(),
            [
                "TAP 4 5 0",
                "SWIPE 1 2 3 4 300 2",
                "SWIPE 500 1400 800 1400 95 0"
            ]
        );
    }

    #[tokio::test]
    async fn another_app_after_the_match_prevents_this_and_later_touches() {
        let pilot = service();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let _events = attach(
            &pilot.driver(),
            move |_| {
                if seen.fetch_add(1, Ordering::Relaxed) == 0 {
                    TREE.to_vec()
                } else {
                    b"TREE {\"pkg\":\"org.another.app\",\"w\":1000,\"h\":2000}\n".to_vec()
                }
            },
            |_| frame(true),
        )
        .await;
        let got = batch(pilot, json!([rules(),{"tap":{"x":4,"y":5}}])).await;
        assert!(got.to_string().contains("target app"), "{got}");
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    /// Answers with a cue at once, but only after `slow` pictures that came too late.
    async fn late_pictures(slow: usize, timeout_ms: u32) -> (Value, Vec<String>) {
        let pilot = service();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let count = AtomicUsize::new(0);
        let _events = attach(
            &pilot.driver(),
            move |line| {
                if line == "TREE 0" {
                    return TREE.to_vec();
                }
                seen.lock().unwrap().push(line.to_owned());
                b"OK\n".to_vec()
            },
            move |_| {
                if count.fetch_add(1, Ordering::Relaxed) < slow {
                    std::thread::sleep(Duration::from_millis(170));
                }
                frame(true)
            },
        )
        .await;
        let mut rule = rules();
        rule["react"]["timeout_ms"] = json!(timeout_ms);
        let got = batch(pilot, json!([rule])).await;
        let sent = sent.lock().unwrap().clone();
        (got, sent)
    }

    #[tokio::test]
    async fn a_late_picture_is_looked_at_again_and_touched_once() {
        let (got, sent) = late_pictures(1, 5000).await;
        assert_eq!(got["isError"], false, "{got}");
        assert!(got.to_string().contains("too old"), "{got}");
        assert_eq!(sent, ["SWIPE 500 1400 800 1400 95 0"]);
    }

    #[tokio::test]
    async fn a_phone_that_is_always_late_is_never_touched_and_told_why() {
        let (got, sent) = late_pictures(usize::MAX, 500).await;
        assert_eq!(got["isError"], true, "{got}");
        assert!(
            got.to_string().contains("timed out before a gesture"),
            "{got}"
        );
        assert!(got.to_string().contains("too old"), "{got}");
        assert!(sent.is_empty(), "{sent:?}");
    }

    fn with_shizuku(runner: Arc<dyn RishRunner>, state: ShizukuState) -> Arc<PilotService> {
        let pilot = PilotService::with_runner(&folder(), "com.thamir.mesa", runner);
        let status = pilot.status();
        pilot.set_status(ShizukuStatus { state, ..status });
        Arc::new(pilot)
    }

    #[tokio::test]
    async fn the_first_tap_starts_the_driver_and_later_ones_use_it() {
        let shell = Arc::new(FakeLauncher::default());
        let pilot = with_shizuku(shell.clone(), ShizukuState::Connected);
        let tap = json!([{"tap":{"x":4,"y":5}}]);
        for _ in 0..2 {
            let got = batch(pilot.clone(), tap.clone()).await;
            assert!(got.to_string().contains("-> driver"), "{got}");
        }
        assert_eq!(shell.starts.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_driver_that_does_not_come_leaves_the_tap_to_the_shell() {
        let pilot = with_shizuku(Arc::new(NoShell), ShizukuState::Connected);
        let began = std::time::Instant::now();
        let got = batch(pilot, json!([{"tap":{"x":4,"y":5}}])).await;
        assert!(got.to_string().contains("input tap 4 5 -> exit 0"), "{got}");
        assert!(began.elapsed() < Duration::from_secs(6), "{got}");
    }

    #[tokio::test]
    async fn without_shizuku_nobody_starts_the_driver() {
        let shell = Arc::new(FakeLauncher::default());
        let pilot = with_shizuku(shell.clone(), ShizukuState::NotRunning);
        let call = pilot.begin_call();
        pilot.wake_driver(&call).await;
        assert_eq!(shell.starts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn a_picture_is_drawn_line_by_line_inside_of_its_box() {
        let pilot = service();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let _events = attach(
            &pilot.driver(),
            move |line| {
                seen.lock().unwrap().push(line.to_owned());
                b"OK\n".to_vec()
            },
            none,
        )
        .await;
        let svg = "<svg><path d='M0 0H4V4'/><circle cx='2' cy='2' r='1'/></svg>";
        let got = batch(
            pilot,
            json!([{"draw_path": {"svg": svg, "box": [100, 200, 400, 400], "display_id": 2}}]),
        )
        .await;
        assert_eq!(got["isError"], false, "{got}");
        assert!(got.to_string().contains("drew 2 line(s)"), "{got}");
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0], "TRACE 200 2 100 200 500 200 500 600");
        assert!(sent[1].starts_with("TRACE 157 2 400 400 "), "{}", sent[1]);
    }

    #[tokio::test]
    async fn a_drawing_stops_at_the_first_line_that_fails() {
        let pilot = service();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let _events = attach(
            &pilot.driver(),
            move |_| match seen.fetch_add(1, Ordering::Relaxed) {
                0 => b"OK\n".to_vec(),
                _ => b"ERR locked org.example.bank\n".to_vec(),
            },
            none,
        )
        .await;
        let lines = json!({"strokes": [[[1, 1], [9, 9]], [[2, 2], [8, 8]], [[3, 3], [7, 7]]]});
        let got = batch(pilot, json!([{ "draw_path": lines }])).await;
        assert!(got.to_string().contains("stopped at line 2 of 3"), "{got}");
        assert_eq!(count.load(Ordering::Relaxed), 2, "never by another way");
    }

    #[tokio::test]
    async fn a_batch_opens_an_app_and_goes_on() {
        let actions = json!([{"launch_app": "org.example.paint"}, {"tap": {"x": 4, "y": 5}}]);
        let got = batch(service(), actions).await;
        assert_eq!(got["isError"], false, "{got}");
        let told = got["content"][0]["text"].as_str().unwrap();
        assert!(told.contains("1. launch_app: opened\n2. tap: "), "{told}");
        let bad = json!([{"launch_app": "not a package"}, {"tap": {"x": 4, "y": 5}}]);
        let got = batch(service(), bad).await;
        assert!(
            got.to_string().contains("stopped at action 1 of 2"),
            "{got}"
        );
    }

    #[tokio::test]
    async fn a_tap_by_text_waits_for_a_button_that_comes_later() {
        let pilot = service();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let looks = AtomicUsize::new(0);
        let _events = attach(
            &pilot.driver(),
            move |line| {
                if line != "TREE 0" {
                    seen.lock().unwrap().push(line.to_owned());
                    return b"OK\n".to_vec();
                }
                let label = if looks.fetch_add(1, Ordering::Relaxed) < 3 {
                    "Loading"
                } else {
                    "New drawing"
                };
                let node = json!({"t": label, "b": [100, 200, 300, 400], "ck": true});
                let tree = json!({"pkg": "a.b", "w": 1000, "h": 2000, "nodes": [node]});
                format!("TREE {tree}\n").into_bytes()
            },
            none,
        )
        .await;
        let got = batch(pilot, json!([{"tap": {"text": "New drawing"}}])).await;
        assert_eq!(got["isError"], false, "{got}");
        assert_eq!(*sent.lock().unwrap(), ["TAP 200 300 0"]);
    }

    /// A page that never shows what is waited for. `locked` refuses the picture too.
    async fn never_there(tool: &str, args: Value, locked: bool) -> (Value, Vec<String>, usize) {
        let pilot = service();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let pictures = Arc::new(AtomicUsize::new(0));
        let taken = pictures.clone();
        let _events = attach(
            &pilot.driver(),
            move |line| {
                if line != "TREE 0" {
                    seen.lock().unwrap().push(line.to_owned());
                    return b"OK\n".to_vec();
                }
                let node = json!({"t": "Web View", "b": [0, 100, 1000, 1900], "fc": true});
                let tree = json!({"pkg": "a.b", "w": 1000, "h": 2000, "nodes": [node]});
                format!("TREE {tree}\n").into_bytes()
            },
            move |_| {
                taken.fetch_add(1, Ordering::Relaxed);
                if locked {
                    return b"ERR locked org.example.bank\n".to_vec();
                }
                frame(false)
            },
        )
        .await;
        let server = PilotServer::new(pilot);
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":tool,"arguments":args}});
        let got = server.handle_line(&request.to_string()).await.unwrap();
        let got = serde_json::from_str::<Value>(&got).unwrap()["result"].clone();
        let sent = sent.lock().unwrap().clone();
        (got, sent, pictures.load(Ordering::Relaxed))
    }

    fn waiting_then_tapping() -> Value {
        json!({"actions": [
            {"wait_for": {"text_or_id": "ready", "timeout_sec": 1}},
            {"tap": {"x": 4, "y": 5}},
        ]})
    }

    #[tokio::test]
    async fn a_batch_that_stops_shows_the_screen_and_touches_nothing_more() {
        let (got, sent, pictures) = never_there("run_actions", waiting_then_tapping(), false).await;
        assert_eq!(got["isError"], true, "{got}");
        let told = got["content"][0]["text"].as_str().unwrap();
        assert!(told.contains("stopped at action 1 of 2"), "{told}");
        assert!(told.contains("the screen now: "), "{told}");
        assert!(told.contains("inside of a web page"), "{told}");
        assert_eq!(got["content"][1]["type"], "image", "{got}");
        assert_eq!(pictures, 1);
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[tokio::test]
    async fn a_label_that_does_not_come_shows_the_screen() {
        for (tool, args) in [
            (
                "wait_for_ui",
                json!({"text_or_id": "ready", "timeout_sec": 1}),
            ),
            ("tap", json!({"text": "ready"})),
        ] {
            let (got, sent, pictures) = never_there(tool, args, false).await;
            assert_eq!(got["isError"], true, "{got}");
            assert_eq!(got["content"][1]["type"], "image", "{tool}");
            assert_eq!(pictures, 1, "{tool}");
            assert!(sent.is_empty(), "{sent:?}");
        }
    }

    #[tokio::test]
    async fn a_locked_app_is_never_shown_after_a_failure() {
        let (got, _, _) = never_there("run_actions", waiting_then_tapping(), true).await;
        assert_eq!(got["isError"], true, "{got}");
        let told = got["content"][0]["text"].as_str().unwrap();
        assert!(told.contains("stopped at action 1 of 2"), "{told}");
        assert_eq!(got["content"].as_array().unwrap().len(), 1, "{got}");
    }

    #[tokio::test]
    async fn bad_rule_never_runs_the_first_tap() {
        let mut rule = rules();
        rule["react"]["rules"][1]["area"] = json!([450, 0, 25, 500]);
        let got = batch(service(), json!([{"tap":{"x":4,"y":5}},rule])).await;
        assert!(got.to_string().contains("action 2: react needs"), "{got}");
    }

    #[tokio::test]
    async fn no_match_times_out_without_any_touch() {
        let pilot = service();
        let _events = attach(
            &pilot.driver(),
            |line| {
                assert_eq!(line, "TREE 0");
                TREE.to_vec()
            },
            |_| frame(false),
        )
        .await;
        let mut rule = rules();
        rule["react"]["timeout_ms"] = json!(100);
        let got = batch(pilot, json!([rule])).await;
        assert!(
            got.to_string().contains("timed out before a gesture"),
            "{got}"
        );
    }

    #[tokio::test]
    async fn stop_during_observation_drops_pending_gestures() {
        let pilot = service();
        let signal = Arc::new(tokio::sync::Notify::new());
        let hit = signal.clone();
        let _events = attach(
            &pilot.driver(),
            |line| {
                assert_eq!(line, "TREE 0");
                TREE.to_vec()
            },
            move |_| {
                hit.notify_one();
                frame(false)
            },
        )
        .await;
        let task = tokio::spawn(batch(pilot.clone(), json!([rules(),{"tap":{"x":4,"y":5}}])));
        tokio::time::timeout(Duration::from_secs(3), signal.notified())
            .await
            .unwrap();
        assert!(pilot.stop_active());
        let got = task.await.unwrap();
        assert!(got.to_string().contains("stopped"), "{got}");
    }
}
