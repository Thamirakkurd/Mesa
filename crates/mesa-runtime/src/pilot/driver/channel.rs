//! The connections between Mesa and its driver process.

use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{timeout, timeout_at, Instant};
use tokio_util::sync::CancellationToken;

use crate::assistant::capture::constant_time_eq;
use crate::pilot::hands::{Frame, HandsError};
use crate::pilot::rish::RishOutput;

/// Longest wait for an answer. A long swipe takes its own duration on top.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);
/// Android itself waits up to 5 s for an app that is busy starting, for each question
/// about its window. Giving up earlier would only cost a new driver.
const TREE_TIMEOUT: Duration = Duration::from_secs(12);
/// A driver that connects must introduce itself at once.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// Time the driver gets to report a command it had to end.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest output accepted from a shell command (the driver keeps 16 MiB of each stream).
const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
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
        let limit = if command.starts_with("TREE") {
            TREE_TIMEOUT
        } else {
            ANSWER_TIMEOUT + touch_time(command)
        };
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

    /// Run one shell command: a header line, then its output, then its errors.
    ///
    /// Cancelling `stop` ends the command, and its answer is still read, so that the
    /// connection stays usable.
    pub(super) async fn ask_shell(
        &mut self,
        command: &str,
        limit: Duration,
        stop: &CancellationToken,
    ) -> Result<RishOutput, HandsError> {
        let lost =
            |err: std::io::Error| HandsError::Unanswered(format!("driver connection lost: {err}"));
        let encoded = STANDARD.encode(command);
        self.writer
            .write_all(format!("RUN {} {encoded}\n", limit.as_millis()).as_bytes())
            .await
            .map_err(|err| HandsError::NotSent(format!("driver connection lost: {err}")))?;
        let mut deadline = Instant::now() + limit + STOP_TIMEOUT;
        let mut stopping = false;
        // One read across the stop: it must not lose half a line.
        let (reader, writer) = (&mut self.reader, &mut self.writer);
        let mut header = String::new();
        let length = {
            let line = reader.read_line(&mut header);
            tokio::pin!(line);
            loop {
                tokio::select! {
                    read = &mut line => break read.map_err(lost)?,
                    () = tokio::time::sleep_until(deadline) => {
                        return Err(HandsError::Unanswered("the driver did not answer".to_owned()));
                    }
                    () = stop.cancelled(), if !stopping => {
                        stopping = true;
                        deadline = Instant::now() + STOP_TIMEOUT;
                        writer.write_all(b"STOP\n").await.map_err(lost)?;
                    }
                }
            }
        };
        if length == 0 {
            return Err(HandsError::Unanswered("the driver stopped".to_owned()));
        }
        let header = header.trim_end();
        if let Some(reason) = header.strip_prefix("ERR ") {
            return Err(HandsError::Refused(reason.to_owned()));
        }
        let broken = || HandsError::Unanswered(format!("unexpected driver answer: {header}"));
        let numbers: Vec<i64> = header
            .strip_prefix("EXIT ")
            .ok_or_else(broken)?
            .split(' ')
            .map_while(|part| part.parse().ok())
            .collect();
        let &[code, output, errors] = numbers.as_slice() else {
            return Err(broken());
        };
        let (output, errors) = (output as usize, errors as usize);
        if output.saturating_add(errors) > MAX_OUTPUT_BYTES {
            return Err(broken());
        }
        let mut bytes = vec![0; output + errors];
        match timeout(ANSWER_TIMEOUT, reader.read_exact(&mut bytes)).await {
            Ok(Ok(_)) => {
                let stderr = String::from_utf8_lossy(&bytes[output..]).into_owned();
                bytes.truncate(output);
                Ok(RishOutput {
                    code: code as i32,
                    stdout: bytes,
                    stderr,
                })
            }
            _ => Err(HandsError::Unanswered("the output was cut off".to_owned())),
        }
    }
}

/// How long the finger is down: `SWIPE x1 y1 x2 y2 <ms> <display>` or
/// `TRACE <ms> <display> x y x y ...`.
fn touch_time(command: &str) -> Duration {
    let mut parts = command.split(' ');
    let ms = match parts.next() {
        Some("SWIPE") => parts.nth(4),
        Some("TRACE") => parts.next(),
        _ => None,
    };
    Duration::from_millis(ms.and_then(|ms| ms.parse().ok()).unwrap_or(0))
}

/// The driver's connections.
pub(super) struct Connections {
    pub commands: Channel,
    pub frames: Channel,
    pub events: Channel,
    pub shell: Channel,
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
    let (mut commands, mut frames, mut events, mut shell) = (None, None, None, None);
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
            "shell" => shell = Some(channel),
            other => log::warn!("the driver opened an unknown connection: {other}"),
        }
        (commands, frames, events, shell) = match (commands, frames, events, shell) {
            (Some(commands), Some(frames), Some(events), Some(shell)) => {
                return Ok(Connections {
                    commands,
                    frames,
                    events,
                    shell,
                });
            }
            waiting => waiting,
        };
    }
}
