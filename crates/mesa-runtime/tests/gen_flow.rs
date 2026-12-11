//! Host-only checks of the streaming generation engine against a local SSE server.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mesa_core::{ConversationStore, MessageRole, MessageStatus, SqliteStore};
use mesa_daemon::{MesaDaemon, RecordingTransport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AppSnapshot, ChatMessage, ClientBody, ClientFrame,
    DaemonBody, StreamFinished, ThinkingLevel,
};

const WAIT: Duration = Duration::from_secs(5);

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

fn created(transport: &RecordingTransport) -> Vec<ChatMessage> {
    bodies(transport)
        .into_iter()
        .filter_map(|body| match body {
            DaemonBody::MessageCreated(message) => Some(message),
            _ => None,
        })
        .collect()
}

fn finished(transport: &RecordingTransport) -> Option<StreamFinished> {
    bodies(transport).into_iter().find_map(|body| match body {
        DaemonBody::StreamFinished(event) => Some(event),
        _ => None,
    })
}

fn delta_totals(transport: &RecordingTransport, message_id: &str) -> (String, String) {
    let mut text = String::new();
    let mut thinking = String::new();
    for body in bodies(transport) {
        if let DaemonBody::StreamDelta(delta) = body {
            if delta.message_id == message_id {
                text.push_str(&delta.text_delta);
                thinking.push_str(&delta.thinking_delta);
            }
        }
    }
    (text, thinking)
}

fn any_delta_text(transport: &RecordingTransport) -> String {
    bodies(transport)
        .into_iter()
        .filter_map(|body| match body {
            DaemonBody::StreamDelta(delta) => Some(delta.text_delta),
            _ => None,
        })
        .collect()
}

fn db(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    (dir, path)
}

/// Bind a one-shot local server and return its base URL plus thread handle.
fn serve(response: impl Fn(&mut TcpStream) + Send + 'static) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            read_request(&mut stream);
            response(&mut stream);
        }
    });
    (format!("http://{addr}/v1"), handle)
}

/// Consume the request line, headers and `Content-Length` body.
fn read_request(stream: &mut TcpStream) {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    let header_len = loop {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break buf.len();
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_len]);
    let content_len: usize = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len() < header_len + content_len {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn sse(stream: &mut TcpStream, body: &str) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn wait_for_custom_base_url(transport: &RecordingTransport, base_url: &str) -> bool {
    wait_for(
        || {
            // SaveProviderConfig now answers with a targeted provider
            // patch; an attach snapshot carrying the same row also counts.
            let in_snapshot = snapshots(transport).iter().any(|snapshot| {
                snapshot
                    .providers
                    .iter()
                    .any(|p| p.config.provider_id == "custom" && p.config.base_url == base_url)
            });
            let in_patch = bodies(transport).iter().any(|body| {
                matches!(body, DaemonBody::AppPatch(mesa_proto::AppPatch::ProviderUpdated(info))
                    if info.config.provider_id == "custom" && info.config.base_url == base_url)
            });
            in_snapshot || in_patch
        },
        WAIT,
    )
}

#[test]
fn streams_thinking_and_text_then_persists_complete() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n\n",
        "data: [DONE]\n\n",
    );
    let (base_url, _server) = serve(move |stream| sse(stream, body));
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("gen_complete.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::SaveProviderConfig {
            provider_id: "custom".to_owned(),
            base_url: base_url.clone(),
            default_model: "m".to_owned(),
            custom_models: Vec::new(),
            enabled: true,
        },
    );
    assert!(wait_for_custom_base_url(&transport, &base_url));
    send(
        &daemon,
        epoch,
        2,
        ClientBody::SendUserMessage {
            session_id: String::new(),
            text: "hi".to_owned(),
            provider_id: "custom".to_owned(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::Off,
        },
    );
    assert!(wait_for(
        || created(&transport).len() >= 2 && finished(&transport).is_some(),
        WAIT,
    ));

    let event = finished(&transport).unwrap();
    assert_eq!(event.status, MessageStatus::Complete);
    assert_eq!(
        delta_totals(&transport, &event.message_id),
        ("Hello".to_owned(), "think".to_owned())
    );
    assert_eq!(event.input_tokens, Some(3));
    assert_eq!(event.output_tokens, Some(5));
    daemon.shutdown();
}

#[test]
fn cancel_stops_stream_and_persists_partial_text() {
    let (base_url, _server) = serve(move |stream| {
        sse(
            stream,
            "data: {\"choices\":[{\"delta\":{\"content\":\"Partial\"}}]}\n\n",
        );
        thread::sleep(Duration::from_secs(5));
    });
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("gen_cancel.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::SaveProviderConfig {
            provider_id: "custom".to_owned(),
            base_url: base_url.clone(),
            default_model: "m".to_owned(),
            custom_models: Vec::new(),
            enabled: true,
        },
    );
    assert!(wait_for_custom_base_url(&transport, &base_url));
    send(
        &daemon,
        epoch,
        2,
        ClientBody::SendUserMessage {
            session_id: String::new(),
            text: "hi".to_owned(),
            provider_id: "custom".to_owned(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::Off,
        },
    );
    assert!(wait_for(|| created(&transport).len() >= 2, WAIT));
    let session_id = created(&transport)[0].session_id.clone();
    assert!(wait_for(
        || any_delta_text(&transport).contains("Partial"),
        WAIT
    ));

    send(
        &daemon,
        epoch,
        3,
        ClientBody::CancelGeneration {
            session_id: session_id.clone(),
        },
    );
    assert!(wait_for(
        || finished(&transport).is_some_and(|event| event.status == MessageStatus::Cancelled),
        Duration::from_secs(2),
    ));
    daemon.shutdown();

    let store = SqliteStore::open(&path).unwrap();
    let page = store.latest_messages(&session_id, 10).unwrap();
    let assistant = page
        .messages
        .iter()
        .find(|message| message.role == MessageRole::Assistant)
        .expect("a persisted assistant turn");
    assert_eq!(assistant.status, MessageStatus::Cancelled);
    assert_eq!(assistant.content, "Partial");
}

#[test]
fn missing_key_finishes_with_error() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("gen_no_key.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::SaveProviderConfig {
            provider_id: "openai".to_owned(),
            base_url: "https://api.openai.test/v1".to_owned(),
            default_model: "m".to_owned(),
            custom_models: Vec::new(),
            enabled: true,
        },
    );
    send(
        &daemon,
        epoch,
        2,
        ClientBody::SendUserMessage {
            session_id: String::new(),
            text: "hi".to_owned(),
            provider_id: "openai".to_owned(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::Off,
        },
    );
    assert!(wait_for(
        || finished(&transport).is_some_and(|event| {
            event.status == MessageStatus::Error
                && event
                    .error_text
                    .as_deref()
                    .is_some_and(|text| text.contains("No API key"))
        }),
        WAIT,
    ));
    daemon.shutdown();
}
