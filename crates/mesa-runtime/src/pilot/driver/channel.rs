//! The connections between Mesa and its driver process.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{timeout, timeout_at, Instant};

use crate::assistant::capture::constant_time_eq;
use crate::pilot::hands::{Frame, HandsError};

/// Longest wait for an answer. A long swipe takes its own duration on top.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);
/// A driver that connects must introduce itself at once.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// Largest screenshot accepted (8 MiB).
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// One connection that is asked one thing at a time.
pub(super) struct Channel {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Channel {
    pub(super) fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        Self {
            reader: BufReader::new(reader),
            writer,
        }
    }

    /// Read the next line, or `None` when the driver has gone.
    pub(super) async fn line(&mut self) -> std::io::Result<Option<String>> {
        let mut line = String::new();
        if self.reader.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        line.truncate(line.trim_end_matches(['\r', '\n']).len());
        Ok(Some(line))
    }

    /// Send one command and read its one-line answer.
    pub(super) async fn ask(&mut self, command: &str) -> Result<String, HandsError> {
        self.writer
            .write_all(format!("{command}\n").as_bytes())
            .await
            .map_err(|err| HandsError::NotSent(format!("driver connection lost: {err}")))?;
        let limit = ANSWER_TIMEOUT + swipe_time(command);
        match timeout(limit, self.line()).await {
            Ok(Ok(Some(line))) => Ok(line),
            Ok(Ok(None)) => Err(HandsError::Unanswered("the driver stopped".to_owned())),
            Ok(Err(err)) => Err(HandsError::Unanswered(format!(
                "driver connection lost: {err}"
            ))),
            Err(_) => Err(HandsError::Unanswered(
                "the driver did not answer".to_owned(),
            )),
        }
    }

    /// Ask for a screenshot: a header line, then the picture itself.
    pub(super) async fn ask_frame(&mut self, command: &str) -> Result<Frame, HandsError> {
        let header = self.ask(command).await?;
        if let Some(reason) = header.strip_prefix("ERR ") {
            return Err(HandsError::Refused(reason.to_owned()));
        }
        let broken = || HandsError::Unanswered(format!("unexpected driver answer: {header}"));
        let numbers: Vec<u32> = header
            .strip_prefix("FRAME ")
            .ok_or_else(broken)?
            .split(' ')
            .map_while(|part| part.parse().ok())
            .collect();
        let &[width, height, length] = numbers.as_slice() else {
            return Err(broken());
        };
        let length = length as usize;
        if length > MAX_FRAME_BYTES {
            return Err(broken());
        }
        let mut jpeg = vec![0; length];
        match timeout(ANSWER_TIMEOUT, self.reader.read_exact(&mut jpeg)).await {
            Ok(Ok(_)) => Ok(Frame {
                width,
                height,
                jpeg,
            }),
            _ => Err(HandsError::Unanswered(
                "the screenshot was cut off".to_owned(),
            )),
        }
    }
}

/// How long the finger is down: `SWIPE x1 y1 x2 y2 <ms> <display>`.
fn swipe_time(command: &str) -> Duration {
    let ms = command
        .strip_prefix("SWIPE ")
        .and_then(|rest| rest.split(' ').nth(4))
        .and_then(|ms| ms.parse().ok())
        .unwrap_or(0);
    Duration::from_millis(ms)
}

/// The driver's three connections.
pub(super) struct Connections {
    pub commands: Channel,
    pub frames: Channel,
    pub events: Channel,
}

/// Wait for the driver to open its connections.
///
/// Any app can connect to a local port, so a connection without the one-time token
/// is dropped and the wait goes on.
pub(super) async fn accept(
    listener: TcpListener,
    token: &str,
    limit: Duration,
) -> Result<Connections, String> {
    let deadline = Instant::now() + limit;
    let (mut commands, mut frames, mut events) = (None, None, None);
    loop {
        let (stream, _) = timeout_at(deadline, listener.accept())
            .await
            .map_err(|_| "the driver did not start in time".to_owned())?
            .map_err(|err| format!("the driver could not connect: {err}"))?;
        let mut channel = Channel::new(stream);
        let hello = match timeout(HELLO_TIMEOUT, channel.line()).await {
            Ok(Ok(Some(line))) => line,
            _ => continue,
        };
        let (presented, role) = hello.split_once(' ').unwrap_or((&hello, ""));
        if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
            log::warn!("a connection to the driver port had the wrong token");
            continue;
        }
        match role {
            "cmd" => commands = Some(channel),
            "frames" => frames = Some(channel),
            "events" => events = Some(channel),
            other => log::warn!("the driver opened an unknown connection: {other}"),
        }
        (commands, frames, events) = match (commands, frames, events) {
            (Some(commands), Some(frames), Some(events)) => {
                return Ok(Connections {
                    commands,
                    frames,
                    events,
                });
            }
            waiting => waiting,
        };
    }
}
