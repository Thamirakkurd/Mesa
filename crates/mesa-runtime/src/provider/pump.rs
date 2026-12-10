//! Cancellable SSE stream pump shared by all provider adapters.
//!
//! The HTTP layer only has to yield body chunks; framing, parsing, coalescing
//! callbacks and cancellation all happen here, inside the FGS daemon.

use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{SseDecoder, SseEvent, StreamEvent, StreamParser};

/// Yields the next bytes of a response body, or `None` at EOF.
pub trait ChunkSource {
    fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, String>> + Send;
}

/// Why a pump stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum PumpOutcome {
    Completed,
    Cancelled,
    Failed(String),
}

/// Drive one stream event by event until it finishes or is cancelled.
pub async fn pump_sse<C: ChunkSource + Send>(
    source: &mut C,
    parser: &mut dyn StreamParser,
    token: &CancellationToken,
    idle: Duration,
    mut sink: impl FnMut(StreamEvent) + Send,
) -> PumpOutcome {
    let mut decoder = SseDecoder::new();
    loop {
        tokio::select! {
            biased;
            _ = token.cancelled() => return PumpOutcome::Cancelled,
            result = tokio::time::timeout(idle, source.next_chunk()) => match result {
                Ok(Ok(Some(chunk))) => {
                    for event in decoder.push(&chunk) {
                        if let Some(outcome) = feed(parser, &event, &mut sink) {
                            return outcome;
                        }
                    }
                }
                Ok(Ok(None)) => {
                    for event in decoder.finish() {
                        if let Some(outcome) = feed(parser, &event, &mut sink) {
                            return outcome;
                        }
                    }
                    return PumpOutcome::Completed;
                }
                Ok(Err(message)) => return PumpOutcome::Failed(message),
                Err(_) => {
                    let seconds = idle.as_secs();
                    return PumpOutcome::Failed(format!("stream idle for {seconds}s"));
                }
            },
        }
    }
}

/// Feed one SSE event, stopping early when the parser reports Done or Error.
fn feed(
    parser: &mut dyn StreamParser,
    event: &SseEvent,
    sink: &mut impl FnMut(StreamEvent),
) -> Option<PumpOutcome> {
    for stream_event in parser.on_event(event) {
        match stream_event {
            StreamEvent::Done => return Some(PumpOutcome::Completed),
            StreamEvent::Error(message) => return Some(PumpOutcome::Failed(message)),
            other => sink(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::time::Duration;

    use tokio::sync::mpsc::{channel, unbounded_channel, Receiver};
    use tokio_util::sync::CancellationToken;

    use super::{pump_sse, ChunkSource, PumpOutcome};
    use crate::provider::{AnthropicParser, OpenAiParser, StreamEvent};

    /// In-memory stand-in for the future HTTP body stream.
    struct TestSource {
        rx: Receiver<Result<Option<Vec<u8>>, String>>,
    }

    impl ChunkSource for TestSource {
        fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, String>> + Send {
            let rx = &mut self.rx;
            async move { rx.recv().await.unwrap_or(Ok(None)) }
        }
    }

    fn delta_chunk() -> Vec<u8> {
        b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n".to_vec()
    }

    fn unterminated_chunk() -> Vec<u8> {
        b"data: {\"choices\":[{\"delta\":{\"content\":\"Bye\"}}]}".to_vec()
    }

    #[tokio::test]
    async fn completes_when_done_arrives() {
        let (tx, rx) = channel(4);
        tx.send(Ok(Some(delta_chunk()))).await.expect("first send");
        tx.send(Ok(Some(b"data: [DONE]\n\n".to_vec())))
            .await
            .expect("done send");
        let token = CancellationToken::new();
        let mut source = TestSource { rx };
        let mut parser = OpenAiParser::default();
        let mut seen = Vec::new();
        let outcome = pump_sse(
            &mut source,
            &mut parser,
            &token,
            Duration::from_secs(5),
            |event| seen.push(event),
        )
        .await;
        assert_eq!(outcome, PumpOutcome::Completed);
        assert_eq!(seen, vec![StreamEvent::Text("Hi".to_owned())]);
    }

    #[tokio::test]
    async fn cancels_while_source_is_pending() {
        let (tx, rx) = channel(4);
        let (seen_tx, mut seen_rx) = unbounded_channel::<StreamEvent>();
        tx.send(Ok(Some(delta_chunk()))).await.expect("send");
        let token = CancellationToken::new();
        let canceller = token.clone();
        tokio::spawn(async move {
            seen_rx.recv().await.expect("first text was sunk");
            canceller.cancel();
        });
        let mut source = TestSource { rx };
        let mut parser = OpenAiParser::default();
        let outcome = pump_sse(
            &mut source,
            &mut parser,
            &token,
            Duration::from_secs(5),
            |event| {
                let _ = seen_tx.send(event);
            },
        )
        .await;
        assert_eq!(outcome, PumpOutcome::Cancelled);
    }

    #[tokio::test]
    async fn fails_on_anthropic_error_event() {
        let (tx, rx) = channel(4);
        let data = b"data: {\"type\":\"error\",\"error\":{\"message\":\"boom\"}}\n\n";
        tx.send(Ok(Some(data.to_vec()))).await.expect("send");
        let token = CancellationToken::new();
        let mut source = TestSource { rx };
        let mut parser = AnthropicParser::default();
        let outcome = pump_sse(
            &mut source,
            &mut parser,
            &token,
            Duration::from_secs(5),
            |_| {},
        )
        .await;
        assert_eq!(outcome, PumpOutcome::Failed("boom".to_owned()));
    }

    #[tokio::test]
    async fn flushes_pending_data_at_eof() {
        let (tx, rx) = channel(4);
        tx.send(Ok(Some(unterminated_chunk()))).await.expect("send");
        drop(tx);
        let token = CancellationToken::new();
        let mut source = TestSource { rx };
        let mut parser = OpenAiParser::default();
        let mut seen = Vec::new();
        let outcome = pump_sse(
            &mut source,
            &mut parser,
            &token,
            Duration::from_secs(5),
            |event| seen.push(event),
        )
        .await;
        assert_eq!(outcome, PumpOutcome::Completed);
        assert_eq!(seen, vec![StreamEvent::Text("Bye".to_owned())]);
    }
}
