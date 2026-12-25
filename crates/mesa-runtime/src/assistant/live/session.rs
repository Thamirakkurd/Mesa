//! One live conversation, from Start to Stop.
//!
//! A single task owns the connection and waits for whatever comes first: sound from
//! the microphone, a message from the service, a finished step on the phone. Nothing
//! is polled and nothing is locked, so nothing waits for anything else.
//!
//! The microphone may open before the service answers. What the user says meanwhile
//! is kept and sent as soon as the service listens.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use mesa_core::assistant::lens::Wish;
use mesa_core::assistant::safety::is_spoken_stop;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::audio::{self, MIC_RATE};
use super::echo::Echo;
use super::protocol::{Address, Brief, LiveEvent, Protocol, Speaker, ToolCall};
use crate::assistant::planner::BoxFuture;
use crate::assistant::FrameRing;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// Sound kept while the service is not listening yet, in milliseconds.
const KEEP_SOUND: u64 = 8_000;
/// Connections lost in a row before giving up.
const MAX_LOST: u32 = 4;
/// A connection that lived this long was a good one.
const GOOD_CONNECTION: Duration = Duration::from_secs(20);
/// Silence is sent in pieces this long to a service that needs constant sound.
const QUIET: Duration = Duration::from_millis(100);
/// Sentences remembered in case the service forgets the conversation.
const MAX_EARLIER: usize = 8;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// What the conversation needs from the rest of the app.
pub trait LiveHost: Send + Sync {
    /// Play this now: 24 kHz mono samples.
    fn play(&self, pcm: Vec<u8>);
    /// Forget everything that is still waiting to be played.
    fn hush(&self);
    fn update(&self, update: LiveUpdate) -> BoxFuture<'_, ()>;
    /// Mesa plays a game: the voice is silent, needs no pictures, and waits for "stop".
    fn is_playing(&self) -> bool {
        false
    }
    /// The screen in words.
    fn screen(&self) -> BoxFuture<'_, String>;
    /// Do something on the phone. Runs until `stop`.
    fn run(&self, call: ToolCall, heard: String, stop: CancellationToken) -> BoxFuture<'_, String>;
}

/// What the user gets to see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveUpdate {
    Connected,
    Working,
    Waiting,
    /// Something is to be done with the words on the screen.
    Wish(Wish),
    /// Mesa shall play the game that is open.
    Play,
    Words {
        speaker: Speaker,
        text: String,
        last: bool,
    },
    Notice(String),
    /// The user asked to stop, or the service is gone (with the reason).
    Ended(Option<String>),
}

/// The handle the app keeps.
pub struct LiveSession {
    sound: mpsc::Sender<(Vec<u8>, usize)>,
    typed: mpsc::Sender<String>,
    stop: CancellationToken,
    work_stop: Arc<Notify>,
}

impl LiveSession {
    pub fn start(
        protocol: Box<dyn Protocol>,
        brief: Brief,
        host: Arc<dyn LiveHost>,
        frames: FrameRing,
        stop: CancellationToken,
    ) -> Self {
        // Eight seconds of sound: connecting may take a while, and the user already talks.
        let (sound, sound_rx) = mpsc::channel(400);
        let (typed, typed_rx) = mpsc::channel(16);
        let work_stop = Arc::new(Notify::new());
        let talk = Talk {
            work_stop: work_stop.clone(),
            protocol,
            typed_waiting: Vec::new(),
            brief,
            host,
            frames,
            stop: stop.clone(),
            sound: sound_rx,
            echo: Echo::default(),
            typed: typed_rx,
            kept: VecDeque::new(),
            tools: JoinSet::new(),
            tools_stop: stop.child_token(),
            shown_frame: 0,
            heard: String::new(),
            earlier: VecDeque::new(),
            last_error: String::new(),
        };
        tokio::spawn(talk.run());
        Self {
            sound,
            typed,
            stop,
            work_stop,
        }
    }

    /// Microphone samples, and how many milliseconds the speaker had played by then.
    /// Late sound is worse than missing sound, so nothing waits.
    pub fn hear(&self, pcm: Vec<u8>, spoken_ms: usize) {
        let _ = self.sound.try_send((pcm, spoken_ms));
    }

    pub fn type_text(&self, text: String) -> bool {
        !self.stop.is_cancelled() && self.typed.try_send(text).is_ok()
    }

    /// End what it is doing on the phone. The conversation goes on.
    pub fn stop_work(&self) {
        self.work_stop.notify_one();
    }

    pub fn close(&self) {
        self.stop.cancel();
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// How a connection ended.
enum End {
    Stopped,
    /// The service asked to connect again.
    Moving,
    Lost,
    /// Trying again cannot help, for example with a wrong key.
    Refused,
}

struct Talk {
    work_stop: Arc<Notify>,
    protocol: Box<dyn Protocol>,
    brief: Brief,
    host: Arc<dyn LiveHost>,
    frames: FrameRing,
    stop: CancellationToken,
    sound: mpsc::Receiver<(Vec<u8>, usize)>,
    echo: Echo,
    typed: mpsc::Receiver<String>,
    /// Typed before the service was ready.
    typed_waiting: Vec<String>,
    /// Spoken before the service was ready.
    kept: VecDeque<Vec<u8>>,
    tools: JoinSet<(ToolCall, String)>,
    tools_stop: CancellationToken,
    /// The newest picture that was sent.
    shown_frame: u64,
    /// The user's newest sentence.
    heard: String,
    earlier: VecDeque<String>,
    last_error: String,
}

impl Talk {
    async fn run(mut self) {
        let mut lost = 0;
        loop {
            let began = Instant::now();
            let end = self.connection().await;
            if began.elapsed() > GOOD_CONNECTION {
                lost = 0;
            }
            match end {
                End::Stopped => break,
                End::Moving => {}
                End::Lost | End::Refused => {
                    lost += 1;
                    if lost > MAX_LOST || matches!(end, End::Refused) {
                        let reason = std::mem::take(&mut self.last_error);
                        self.host.update(LiveUpdate::Ended(Some(reason))).await;
                        break;
                    }
                    let pause = Duration::from_millis(125 << lost);
                    tokio::select! {
                        () = self.stop.cancelled() => break,
                        () = tokio::time::sleep(pause) => {}
                    }
                }
            }
        }
        self.tools_stop.cancel();
        self.host.hush();
    }

    async fn connection(&mut self) -> End {
        self.brief.earlier = Vec::from_iter(self.earlier.iter().cloned()).join("\n");
        let connecting = connect(self.protocol.address());
        let socket = tokio::select! {
            () = self.stop.cancelled() => return End::Stopped,
            socket = connecting => socket,
        };
        let socket = match socket {
            Ok(socket) => socket,
            Err((end, reason)) => {
                self.note_error(reason);
                return end;
            }
        };
        let (sink, stream) = socket.split();
        let (out, out_rx) = mpsc::channel(256);
        let writer = tokio::spawn(write_all(sink, out_rx));
        let end = self.talk(stream, &out).await;
        drop(out);
        // Let the last messages leave, but never wait for a dead network.
        let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
        end
    }

    async fn talk(&mut self, mut stream: SplitStream<Socket>, out: &mpsc::Sender<Value>) -> End {
        let mut ready = false;
        let mut moving = false;
        let mut said_ready = false;
        for message in self.protocol.open(&self.brief) {
            if out.send(message).await.is_err() {
                return End::Lost;
            }
        }
        let constant = self.protocol.needs_constant_sound();
        let mut quiet = tokio::time::interval(QUIET);
        quiet.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_sound = Instant::now();
        let gap = self.protocol.picture_gap();
        let work_stop = self.work_stop.clone();
        let mut next_picture = Instant::now();
        loop {
            let frames = self.frames.clone();
            let shown = self.shown_frame;
            let picture = async {
                tokio::time::sleep_until(next_picture).await;
                loop {
                    let limit = Duration::from_secs(60);
                    if let Some(frame) = frames.wait_after(shown, true, limit).await {
                        break frame;
                    }
                }
            };
            tokio::select! {
                biased;
                () = self.stop.cancelled() => return End::Stopped,
                () = work_stop.notified() => {
                    self.hush();
                    self.stop_tools();
                }
                message = stream.next() => {
                    let text = match message {
                        Some(Ok(Message::Text(text))) => text.to_string(),
                        Some(Ok(Message::Binary(bytes))) => {
                            String::from_utf8_lossy(&bytes).into_owned()
                        }
                        Some(Ok(Message::Close(frame))) => {
                            if let Some(frame) = frame.filter(|frame| !frame.reason.is_empty()) {
                                self.last_error = frame.reason.to_string();
                            }
                            return if moving { End::Moving } else { End::Lost };
                        }
                        Some(Ok(_)) => continue,
                        Some(Err(err)) => {
                            self.note_error(err.to_string());
                            return if moving { End::Moving } else { End::Lost };
                        }
                        None => return if moving { End::Moving } else { End::Lost },
                    };
                    let Ok(value) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    let mut replies = Vec::new();
                    let events = self.protocol.read(&value, &mut replies);
                    for reply in replies {
                        if out.send(reply).await.is_err() {
                            return End::Lost;
                        }
                    }
                    for event in events {
                        match event {
                            LiveEvent::Ready => {
                                ready = true;
                                if !std::mem::replace(&mut said_ready, true) {
                                    self.host.update(LiveUpdate::Connected).await;
                                    self.catch_up(out).await;
                                }
                            }
                            LiveEvent::Moving => moving = true,
                            LiveEvent::Refused(reason) => {
                                self.note_error(reason);
                                return End::Refused;
                            }
                            event => {
                                if self.on_event(event, out).await {
                                    return End::Stopped;
                                }
                            }
                        }
                    }
                }
                Some((pcm, spoken_ms)) = self.sound.recv() => {
                    last_sound = Instant::now();
                    for pcm in self.echo.hears(pcm, spoken_ms) {
                        if ready {
                            // A stuck network loses sound instead of falling behind.
                            let _ = out.try_send(self.protocol.audio(&pcm));
                        } else {
                            self.keep(pcm);
                        }
                    }
                }
                Some(text) = self.typed.recv() => {
                    if ready {
                        self.send_typed(text, out).await;
                    } else {
                        self.typed_waiting.push(text);
                    }
                }
                Some(done) = self.tools.join_next(), if !self.tools.is_empty() => {
                    let Ok((call, output)) = done else { continue };
                    for message in self.protocol.result(&call, &output) {
                        let _ = out.send(message).await;
                    }
                    if self.tools.is_empty() {
                        self.host.update(LiveUpdate::Waiting).await;
                    }
                }
                frame = picture, if ready && gap.is_some() && !self.host.is_playing() => {
                    self.shown_frame = frame.seq;
                    next_picture = Instant::now() + gap.unwrap_or_default();
                    for message in self.protocol.picture(&frame.jpeg) {
                        let _ = out.try_send(message);
                    }
                }
                _ = quiet.tick(), if ready && constant => {
                    if last_sound.elapsed() >= QUIET {
                        let silence = audio::silence(QUIET.as_millis() as u64);
                        let _ = out.try_send(self.protocol.audio(&silence));
                    }
                }
            }
        }
    }

    /// Returns true when the conversation is over.
    async fn on_event(&mut self, event: LiveEvent, out: &mpsc::Sender<Value>) -> bool {
        match event {
            LiveEvent::Ready | LiveEvent::Moving | LiveEvent::Refused(_) => {}
            LiveEvent::Audio(_) if self.host.is_playing() => {}
            LiveEvent::Audio(pcm) => {
                self.echo.plays(&pcm);
                self.host.play(pcm);
            }
            LiveEvent::Interrupted => self.hush(),
            LiveEvent::Speaking => self.show_screen(out).await,
            LiveEvent::Words {
                speaker,
                text,
                last,
            } => {
                if speaker == Speaker::User {
                    self.heard.clone_from(&text);
                }
                let stop = last && speaker == Speaker::User && is_spoken_stop(&text);
                if last && !text.is_empty() {
                    self.remember(speaker, &text);
                }
                let update = LiveUpdate::Words {
                    speaker,
                    text,
                    last,
                };
                // "Stop" ends the game first, and the next one the conversation.
                let stop = stop && !self.host.is_playing();
                self.host.update(update).await;
                if stop {
                    self.hush();
                    if self.tools.is_empty() {
                        self.host.update(LiveUpdate::Ended(None)).await;
                        return true;
                    }
                    // The first "stop" ends the work, not the conversation.
                    self.stop_tools();
                }
            }
            LiveEvent::Call(call) => {
                self.host.update(LiveUpdate::Working).await;
                let host = self.host.clone();
                let heard = self.heard.clone();
                let stop = self.tools_stop.clone();
                self.tools.spawn(async move {
                    let output = host.run(call.clone(), heard, stop).await;
                    (call, output)
                });
            }
            LiveEvent::Withdrawn(_) => self.stop_tools(),
            LiveEvent::TurnDone => {
                if self.tools.is_empty() {
                    self.host.update(LiveUpdate::Waiting).await;
                }
            }
            LiveEvent::Error(reason) => {
                log::warn!("assistant: live service: {reason}");
                self.last_error.clone_from(&reason);
                self.host.update(LiveUpdate::Notice(reason)).await;
            }
        }
        false
    }

    fn note_error(&mut self, reason: String) {
        log::warn!("assistant: live connection lost: {reason}");
        self.last_error = reason;
    }

    fn hush(&mut self) {
        self.echo.hushed();
        self.host.hush();
    }

    fn stop_tools(&mut self) {
        self.tools_stop.cancel();
        self.tools_stop = self.stop.child_token();
    }

    fn keep(&mut self, pcm: Vec<u8>) {
        self.kept.push_back(pcm);
        let mut bytes: usize = self.kept.iter().map(Vec::len).sum();
        while audio::millis(bytes, MIC_RATE) > KEEP_SOUND {
            bytes -= self.kept.pop_front().map_or(bytes, |old| old.len());
        }
    }

    /// The service listens now: tell it everything it missed.
    async fn catch_up(&mut self, out: &mpsc::Sender<Value>) {
        if let Some(task) = self.brief.task.take() {
            // A service that only listens already got it with the brief.
            if self.protocol.text(&task).is_some() {
                self.typed_waiting.insert(0, task);
            }
        }
        for pcm in std::mem::take(&mut self.kept) {
            let _ = out.send(self.protocol.audio(&pcm)).await;
        }
        for text in std::mem::take(&mut self.typed_waiting) {
            self.send_typed(text, out).await;
        }
    }

    async fn send_typed(&mut self, text: String, out: &mpsc::Sender<Value>) {
        self.heard.clone_from(&text);
        self.show_screen(out).await;
        match self.protocol.text(&text) {
            Some(messages) => {
                self.remember(Speaker::User, &text);
                for message in messages {
                    let _ = out.send(message).await;
                }
            }
            None => {
                let notice = "This voice model only listens. Please say it.".to_owned();
                self.host.update(LiveUpdate::Notice(notice)).await;
            }
        }
    }

    /// Give a service that does not watch the screen its newest state.
    async fn show_screen(&mut self, out: &mpsc::Sender<Value>) {
        if self.protocol.picture_gap().is_some() {
            return;
        }
        let list = self.host.screen().await;
        if !list.is_empty() {
            for message in self.protocol.screen(&list) {
                let _ = out.send(message).await;
            }
        }
        let frame = self.frames.newest_if_fresh();
        if let Some(frame) = frame.filter(|frame| frame.seq != self.shown_frame) {
            self.shown_frame = frame.seq;
            for message in self.protocol.picture(&frame.jpeg) {
                let _ = out.send(message).await;
            }
        }
    }

    fn remember(&mut self, speaker: Speaker, text: &str) {
        let who = match speaker {
            Speaker::User => "User",
            Speaker::Model => "You",
        };
        self.earlier.push_back(format!("{who}: {text}"));
        while self.earlier.len() > MAX_EARLIER {
            self.earlier.pop_front();
        }
    }
}

async fn connect(address: Address) -> Result<Socket, (End, String)> {
    let refused = |reason: String| (End::Refused, reason);
    let testing = cfg!(test) && address.url.starts_with("ws://127.0.0.1:");
    if !testing && !address.url.starts_with("wss://") {
        return Err(refused("the live service must be encrypted".to_owned()));
    }
    let mut request = address
        .url
        .into_client_request()
        .map_err(|err| refused(err.to_string()))?;
    for (name, value) in address.headers {
        // Never put the value into the error: it is a key.
        let value =
            HeaderValue::from_str(&value).map_err(|_| refused(format!("bad {name} header")))?;
        request.headers_mut().insert(name, value);
    }
    let connecting = tokio_tungstenite::connect_async(request);
    match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(err)) => Err(describe(&err)),
        Err(_) => Err((End::Lost, "the live service did not answer".to_owned())),
    }
}

/// A failed connection in words the user can act on.
fn describe(err: &tokio_tungstenite::tungstenite::Error) -> (End, String) {
    use tokio_tungstenite::tungstenite::Error;
    match err {
        Error::Http(response) => match response.status().as_u16() {
            401 | 403 => (
                End::Refused,
                "the key was refused. Check it in Providers & Models".to_owned(),
            ),
            404 => (
                End::Refused,
                "this voice model is not available for this key".to_owned(),
            ),
            429 => (End::Refused, "the limit of this key is used up".to_owned()),
            status => (
                End::Lost,
                format!("the live service answered with error {status}"),
            ),
        },
        Error::Io(_) => (End::Lost, "no connection to the live service".to_owned()),
        err => (End::Lost, err.to_string()),
    }
}

async fn write_all(mut sink: SplitSink<Socket, Message>, mut out: mpsc::Receiver<Value>) {
    while let Some(message) = out.recv().await {
        if sink
            .send(Message::Text(message.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
    }
    let _ = sink.close().await;
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
