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
    let client = Arc::new(DriverClient::new(Arc::new(NoShell), "com.thamir.mesa"));
    client.adopt(accepted.await.expect("join"));
    (client, events)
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
