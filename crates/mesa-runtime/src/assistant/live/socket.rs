//! Shared WebSocket plumbing for the live backends.
//!
//! One socket, one writer: sends go through a bounded [`Outbox`] drained by a
//! writer task, receives go through an event queue filled by a reader task. A
//! `ready` watch channel is the single source of truth for "the socket is
//! handshaked and may accept frames" - nothing is written while it is false.

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::WebSocketStream;

use super::traits::{base64_encode, Outbox};

/// Bounded queue of text frames waiting to be written.
const WRITE_QUEUE: usize = 128;
/// Bounded queue of received frames waiting to be parsed.
const READ_QUEUE: usize = 256;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// A connected WebSocket with supervised reader/writer tasks.
pub struct LiveSocket {
    to_writer: mpsc::Sender<String>,
    from_reader: mpsc::Receiver<String>,
    ready: watch::Sender<bool>,
    reader: tokio::task::JoinHandle<()>,
    writer: tokio::task::JoinHandle<()>,
}

impl LiveSocket {
    /// Connect and start the pumps. `url` must be `wss://`.
    pub async fn connect(url: &str, headers: &[(&str, &str)]) -> Result<Self, String> {
        if !url.starts_with("wss://") {
            return Err(format!("refusing non-wss endpoint {url}"));
        }
        let mut request =
            tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(url)
                .map_err(|err| format!("bad websocket url: {err}"))?;
        for (name, value) in headers {
            let key = tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes())
                .map_err(|err| format!("bad header name {name}: {err}"))?;
            let val = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(value)
                .map_err(|_| format!("bad header value for {name}"))?;
            request.headers_mut().insert(key, val);
        }
        let (socket, _response) = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tokio_tungstenite::connect_async(request),
        )
        .await
        .map_err(|_| "websocket connect timed out".to_owned())?
        .map_err(|err| format!("websocket connect failed: {err}"))?;
        Ok(Self::from_socket(socket))
    }

    /// Wrap an already-open socket (used by tests with a local server).
    pub fn from_socket(socket: Socket) -> Self {
        let (to_writer, mut write_rx) = mpsc::channel::<String>(WRITE_QUEUE);
        let (read_tx, from_reader) = mpsc::channel::<String>(READ_QUEUE);
        let (ready, _ready_rx) = watch::channel(false);
        let (mut sink, mut stream) = socket.split();
        let writer = tokio::spawn(async move {
            let mut outbox: Outbox<String> = Outbox::new(WRITE_QUEUE);
            loop {
                // Drain everything already queued before awaiting more.
                while let Some(item) = outbox.pop() {
                    if sink.send(Message::Text(item.into())).await.is_err() {
                        return;
                    }
                }
                match write_rx.recv().await {
                    Some(item) => outbox.push(item),
                    None => {
                        let _ = sink.close().await;
                        return;
                    }
                }
            }
        });
        let reader = tokio::spawn(async move {
            while let Some(message) = stream.next().await {
                let text = match message {
                    Ok(Message::Text(text)) => text.to_string(),
                    Ok(Message::Binary(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => continue,
                };
                if read_tx.send(text).await.is_err() {
                    break;
                }
            }
        });
        Self {
            to_writer,
            from_reader,
            ready,
            reader,
            writer,
        }
    }

    /// Whether frames may be written right now.
    pub fn is_ready(&self) -> bool {
        *self.ready.borrow()
    }

    /// Mark the handshake complete. Uses `send_replace` so readiness updates
    /// reliably even when no extra receiver is subscribed.
    pub fn set_ready(&self, value: bool) {
        self.ready.send_replace(value);
    }

    /// Queue an initial setup/handshake JSON frame even before readiness is true.
    pub fn send_setup_text(&self, text: String) -> bool {
        self.to_writer.try_send(text).is_ok()
    }

    /// Queue a regular JSON text frame once the handshake is acknowledged.
    pub fn send_text(&self, text: String) -> bool {
        self.is_ready() && self.to_writer.try_send(text).is_ok()
    }

    /// Whether the underlying reader or writer task has exited.
    pub fn is_closed(&self) -> bool {
        self.reader.is_finished() || self.writer.is_finished()
    }

    /// Queue audio as a base64 `realtimeInput`-style payload is the backend's
    /// job; this only encodes bytes.
    pub fn encode_audio(pcm: &[u8]) -> String {
        base64_encode(pcm)
    }

    /// Next received frame, if any.
    pub fn try_recv(&mut self) -> Option<String> {
        self.from_reader.try_recv().ok()
    }

    /// Close the socket and stop both pumps.
    pub async fn close(mut self) {
        self.ready.send_replace(false);
        // Dropping the writer sender ends the writer task, which closes.
        drop(self.to_writer);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), &mut self.writer).await;
        self.reader.abort();
        while self.from_reader.try_recv().is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn non_wss_urls_are_refused() {
        // `LiveSocket` is not `Debug`, so unwrap the result by hand.
        match LiveSocket::connect("ws://insecure.example/x", &[]).await {
            Ok(_) => panic!("plaintext websocket must be refused"),
            Err(err) => assert!(err.contains("non-wss"), "{err}"),
        }
        match LiveSocket::connect("https://example.com", &[]).await {
            Ok(_) => panic!("https is not a websocket url"),
            Err(err) => assert!(err.contains("non-wss"), "{err}"),
        }
    }
}
