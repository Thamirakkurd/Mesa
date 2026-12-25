use std::sync::Mutex;

use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;

use super::super::gemini::Gemini;
use super::*;

/// Gemini's language, spoken to a server on this machine.
struct Local {
    gemini: Gemini,
    url: String,
}

impl Protocol for Local {
    fn address(&self) -> Address {
        Address {
            url: self.url.clone(),
            headers: Vec::new(),
        }
    }
    fn open(&mut self, brief: &Brief) -> Vec<Value> {
        self.gemini.open(brief)
    }
    fn audio(&mut self, pcm: &[u8]) -> Value {
        self.gemini.audio(pcm)
    }
    fn picture(&mut self, jpeg: &[u8]) -> Vec<Value> {
        self.gemini.picture(jpeg)
    }
    fn picture_gap(&self) -> Option<Duration> {
        self.gemini.picture_gap()
    }
    fn text(&mut self, text: &str) -> Option<Vec<Value>> {
        self.gemini.text(text)
    }
    fn result(&mut self, call: &ToolCall, output: &str) -> Vec<Value> {
        self.gemini.result(call, output)
    }
    fn read(&mut self, message: &Value, out: &mut Vec<Value>) -> Vec<LiveEvent> {
        self.gemini.read(message, out)
    }
}

#[derive(Default)]
struct Host {
    updates: Mutex<Vec<LiveUpdate>>,
    played: Mutex<Vec<u8>>,
    calls: Mutex<Vec<(String, bool)>>,
}

impl LiveHost for Host {
    fn play(&self, pcm: Vec<u8>) {
        self.played.lock().unwrap().extend(pcm);
    }
    fn hush(&self) {}
    fn update(&self, update: LiveUpdate) -> BoxFuture<'_, ()> {
        self.updates.lock().unwrap().push(update);
        Box::pin(async {})
    }
    fn screen(&self) -> BoxFuture<'_, String> {
        Box::pin(async { String::new() })
    }
    fn run(&self, call: ToolCall, _: String, stop: CancellationToken) -> BoxFuture<'_, String> {
        Box::pin(async move {
            if call.args["commands"] == "wait" {
                stop.cancelled().await;
            }
            let stopped = stop.is_cancelled();
            self.calls.lock().unwrap().push((call.id, stopped));
            "Done.".to_owned()
        })
    }
}

impl Host {
    async fn until(&self, wanted: impl Fn(&LiveUpdate) -> bool) {
        let seen = async {
            while !self.updates.lock().unwrap().iter().any(&wanted) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), seen)
            .await
            .unwrap_or_else(|_| panic!("only saw {:?}", self.updates.lock().unwrap()));
    }
}

type Server = WebSocketStream<TcpStream>;

async fn accept(listener: &TcpListener) -> Server {
    let (stream, _) = listener.accept().await.unwrap();
    accept_async(stream).await.unwrap()
}

/// The next message that is not of the ignored kind.
async fn next(server: &mut Server) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(10), server.next()).await;
    let text = message.unwrap().unwrap().unwrap().into_text().unwrap();
    serde_json::from_str(&text).unwrap()
}

async fn say(server: &mut Server, message: Value) {
    let text = message.to_string();
    server.send(Message::Text(text.into())).await.unwrap();
}

async fn start(task: Option<&str>) -> (TcpListener, Arc<Host>, LiveSession) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let protocol = Local {
        gemini: Gemini::new("k", false),
        url: format!("ws://{}", listener.local_addr().unwrap()),
    };
    let host = Arc::new(Host::default());
    let brief = Brief {
        task: task.map(str::to_owned),
        ..Brief::default()
    };
    let session = LiveSession::start(
        Box::new(protocol),
        brief,
        host.clone(),
        FrameRing::default(),
        CancellationToken::new(),
    );
    (listener, host, session)
}

#[tokio::test]
async fn nothing_said_before_the_connection_is_ready_gets_lost() {
    let (listener, host, session) = start(Some("open maps")).await;
    session.hear(vec![1, 0, 2, 0], 0);
    let mut server = accept(&listener).await;
    assert_eq!(next(&mut server).await["event_type"], "interaction.create");
    say(
        &mut server,
        json!({"event_type": "interaction.created", "interaction_id": "i"}),
    )
    .await;
    let sound = next(&mut server).await;
    assert_eq!(sound["event_type"], "input.audio.append");
    assert_eq!(sound["data"], audio::encode(&[1, 0, 2, 0]));
    let typed = next(&mut server).await;
    assert_eq!(typed["content"][0]["text"], "open maps");
    host.until(|update| *update == LiveUpdate::Connected).await;
}

#[tokio::test]
async fn a_lost_connection_continues_the_conversation() {
    let (listener, _host, _session) = start(None).await;
    let mut first = accept(&listener).await;
    next(&mut first).await;
    say(
        &mut first,
        json!({"event_type": "interaction.created", "interaction_id": "i-7"}),
    )
    .await;
    say(
        &mut first,
        json!({"event_type": "interaction.requires_reconnection"}),
    )
    .await;
    first.close(None).await.unwrap();
    let mut second = accept(&listener).await;
    let opened = next(&mut second).await;
    assert_eq!(
        opened,
        json!({"event_type": "interaction.connect", "id": "i-7"})
    );
}

#[tokio::test]
async fn the_phone_works_while_the_conversation_goes_on() {
    let (listener, host, session) = start(None).await;
    let mut server = accept(&listener).await;
    next(&mut server).await;
    say(
        &mut server,
        json!({"event_type": "interaction.created", "interaction_id": "i"}),
    )
    .await;
    say(
        &mut server,
        json!({"event_type": "function_call", "call_id": "slow", "name": "phone",
            "arguments": {"commands": "wait"}}),
    )
    .await;
    host.until(|update| *update == LiveUpdate::Working).await;
    // Sound flows in both directions during the step.
    session.hear(vec![3, 0], 0);
    assert_eq!(next(&mut server).await["event_type"], "input.audio.append");
    say(
        &mut server,
        json!({"event_type": "output.audio.append", "data": audio::encode(&[9, 9])}),
    )
    .await;
    // The first "stop" ends the step and its answer still goes back.
    for (kind, extra) in [
        ("start", json!({"source": "user"})),
        (
            "delta",
            json!({"transcription_type": "final", "text": "stop"}),
        ),
        ("stop", json!({})),
    ] {
        let mut message = extra;
        message["event_type"] = format!("output.transcript.{kind}").into();
        message["transcript_id"] = "t".into();
        say(&mut server, message).await;
    }
    let result = next(&mut server).await;
    assert_eq!(result["event_type"], "function_result");
    assert_eq!(result["call_id"], "slow");
    assert_eq!(*host.calls.lock().unwrap(), [("slow".to_owned(), true)]);
    assert_eq!(*host.played.lock().unwrap(), [9, 9]);
    assert!(!session.stop.is_cancelled());
}

/// The button beside the second screen. The conversation goes on.
#[tokio::test]
async fn work_can_be_ended_without_a_word() {
    let (listener, host, session) = start(None).await;
    let mut server = accept(&listener).await;
    next(&mut server).await;
    for message in [
        json!({"event_type": "interaction.created", "interaction_id": "i"}),
        json!({"event_type": "function_call", "call_id": "slow", "name": "phone",
            "arguments": {"commands": "wait"}}),
    ] {
        say(&mut server, message).await;
    }
    host.until(|update| *update == LiveUpdate::Working).await;
    session.stop_work();
    assert_eq!(next(&mut server).await["event_type"], "function_result");
    assert_eq!(*host.calls.lock().unwrap(), [("slow".to_owned(), true)]);
    assert!(!session.stop.is_cancelled());
}

#[tokio::test]
async fn a_service_that_is_gone_ends_with_its_reason() {
    let (listener, host, _session) = start(None).await;
    for _ in 0..=MAX_LOST {
        let mut server = accept(&listener).await;
        next(&mut server).await;
        say(
            &mut server,
            json!({"event_type": "error", "error": {"code": "unavailable", "message": "busy"}}),
        )
        .await;
        server.close(None).await.unwrap();
    }
    let ended = LiveUpdate::Ended(Some("busy".to_owned()));
    host.until(|update| *update == ended).await;
}

#[tokio::test]
async fn a_refused_key_ends_at_the_first_connection() {
    let (listener, host, _session) = start(None).await;
    let mut server = accept(&listener).await;
    next(&mut server).await;
    let error = json!({"code": "invalid_request", "message": "API key not valid."});
    say(&mut server, json!({"event_type": "error", "error": error})).await;
    let ended = LiveUpdate::Ended(Some("Gemini: API key not valid.".to_owned()));
    host.until(|update| *update == ended).await;
}

#[tokio::test]
async fn the_service_does_not_hear_itself() {
    let (listener, host, session) = start(None).await;
    let mut server = accept(&listener).await;
    next(&mut server).await;
    let created = json!({"event_type": "interaction.created", "interaction_id": "i"});
    say(&mut server, created).await;
    host.until(|update| *update == LiveUpdate::Connected).await;
    // One second of its voice, which then comes back through the microphone.
    let voice = [0, 32].repeat(24_000);
    let answer = json!({"event_type": "output.audio.append", "data": audio::encode(&voice)});
    say(&mut server, answer).await;
    while host.played.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for piece in 0..20 {
        session.hear([0, 8].repeat(320), piece * 20);
    }
    // The first piece may come before the speaker has begun.
    next(&mut server).await;
    for _ in 1..20 {
        let sound = next(&mut server).await;
        assert_eq!(sound["data"], audio::encode(&[0; 640]));
    }
}
