//! The real planner model: Mesa's own provider adapters over HTTP SSE.
//!
//! No shell, no PRoot: the request is built by the provider's [`ProviderAdapter`]
//! and the stream is decoded by its [`StreamParser`], exactly like a chat turn.
//! Text deltas are handed to the planner as they arrive, which is what makes
//! line-by-line dispatch possible.

use std::time::Duration;

use futures_util::StreamExt;

use crate::assistant::planner::{BoxFuture, PlannerModel};
use crate::provider::{
    pump_sse, ChatTurn, ChunkSource, GenerationRequest, ProviderAdapter, PumpOutcome, StreamEvent,
};

/// Idle timeout for one model stream.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// Everything needed to talk to one provider.
pub struct ProviderPlannerModel {
    adapter: Box<dyn ProviderAdapter>,
    request: GenerationRequest,
    client: reqwest::Client,
}

impl ProviderPlannerModel {
    /// Build a model for `request` against `adapter`.
    pub fn new(adapter: Box<dyn ProviderAdapter>, request: GenerationRequest) -> Self {
        Self {
            adapter,
            request,
            client: reqwest::Client::new(),
        }
    }
}

impl PlannerModel for ProviderPlannerModel {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut request = self.request.clone();
            // The planner sends the whole instruction each turn.
            request
                .turns
                .push(ChatTurn::new(mesa_core::MessageRole::User, prompt));
            let spec = self
                .adapter
                .build_request(&request)
                .map_err(|err| format!("planner request rejected: {err}"))?;
            let mut builder = self.client.post(&spec.url).json(&spec.body);
            for (name, value) in &spec.headers {
                builder = builder.header(name, value);
            }
            let response = builder
                .send()
                .await
                .map_err(|err| format!("planner request failed: {err}"))?;
            if !response.status().is_success() {
                // Never echo the body: it can contain the key or the prompt.
                return Err(format!("planner provider returned {}", response.status()));
            }
            let mut source = ReqwestByteStream::new(response);
            let mut parser = self.adapter.parser();
            // The planner's own cancellation is checked between turns; a
            // stream that stalls is bounded by the idle timeout.
            let token = tokio_util::sync::CancellationToken::new();
            let outcome = pump_sse(
                &mut source,
                parser.as_mut(),
                &token,
                IDLE_TIMEOUT,
                |event| {
                    if let StreamEvent::Text(text) = event {
                        on_delta(&text);
                    }
                },
            )
            .await;
            match outcome {
                PumpOutcome::Completed => Ok(()),
                PumpOutcome::Cancelled => Err("planner stream cancelled".to_owned()),
                PumpOutcome::Failed(err) => Err(format!("planner stream failed: {err}")),
            }
        })
    }
}

/// A byte source over a reqwest response body.
pub struct ReqwestByteStream {
    stream: futures_util::stream::BoxStream<'static, Result<Vec<u8>, String>>,
}

impl ReqwestByteStream {
    pub fn new(response: reqwest::Response) -> Self {
        let stream = response
            .bytes_stream()
            .map(|item| {
                item.map(|chunk| chunk.to_vec())
                    .map_err(|err| err.to_string())
            })
            .boxed();
        Self { stream }
    }
}

impl ChunkSource for ReqwestByteStream {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        match self.stream.next().await {
            Some(Ok(chunk)) => Ok(Some(chunk)),
            Some(Err(err)) => Err(err),
            None => Ok(None),
        }
    }
}
