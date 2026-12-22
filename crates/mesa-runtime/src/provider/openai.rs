//! OpenAI-compatible Chat Completions adapter and SSE parser.
//!
//! Covers OpenAI itself plus OpenRouter, DeepSeek, Groq and local servers: a
//! custom `base_url` is the only difference between those deployments.

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, tool_schemas, validate_request,
    ChatTurn, Dialect, GenerationRequest, HttpRequestSpec, ParsedToolCall, ProviderAdapter,
    ProviderError, SseEvent, StreamEvent, StreamParser,
};

/// Adapter for `POST /chat/completions` on any compatible endpoint.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiCompatibleAdapter;

/// Interprets Chat Completions SSE chunks.
///
/// `delta.tool_calls` fragments are accumulated by their `index` (id and
/// name usually arrive only on the first fragment) and emitted as one
/// completed call set when the choice reports a non-null `finish_reason`.
#[derive(Debug, Clone, Default)]
pub struct OpenAiParser {
    pending: Vec<ParsedToolCall>,
    pending_args: Vec<String>,
    in_think: bool,
    think_buf: String,
}

fn openai_model_known_non_reasoning(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let id = lower.rsplit('/').next().unwrap_or(&lower);
    const LEGACY: [&str; 7] = [
        "gpt-4o",
        "gpt-4-turbo",
        "gpt-4-0",
        "gpt-3.5",
        "claude-3-5",
        "llama-3",
        "mistral-7b",
    ];
    LEGACY.iter().any(|prefix| id.starts_with(prefix))
}

fn partial_tag_suffix(buf: &str, tag: &str) -> usize {
    let max = buf.len().min(tag.len().saturating_sub(1));
    for len in (1..=max).rev() {
        if buf.as_bytes().ends_with(&tag.as_bytes()[..len]) {
            return len;
        }
    }
    0
}

/// Append the results of one iteration: every text-only `tool` message
/// first, in order, then — when any result carries images — a single
/// trailing `user` message holding one `"<name> image(s):"` text part per
/// image-bearing tool followed by its `image_url` parts. Interleaving a
/// `user` message between two `tool` messages (the old per-result shape)
/// makes strict endpoints reject the turn with HTTP 400, so the images
/// always ride after the whole tool batch.
fn tool_result_messages(results: &[super::ToolResultData], out: &mut Vec<Value>) {
    for result in results {
        out.push(json!({
            "role": "tool",
            "tool_call_id": result.id,
            "content": result.content,
        }));
    }
    let mut content: Vec<Value> = Vec::new();
    for result in results {
        if result.images.is_empty() {
            continue;
        }
        content.push(json!({ "type": "text", "text": format!("{} image(s):", result.name) }));
        for (mime, data) in &result.images {
            content.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{mime};base64,{data}") },
            }));
        }
    }
    if !content.is_empty() {
        out.push(json!({ "role": "user", "content": content }));
    }
}

fn message_values(
    turns: &[ChatTurn],
    request: &GenerationRequest,
    screen: Option<&[u8]>,
) -> Vec<Value> {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments)
        .with_screen(screen);
    // Attachments belong to the real prompt turn, never to a later
    // tool-result turn (also role User) appended by the tool loop.
    let last = turns
        .iter()
        .rposition(|turn| turn.role == MessageRole::User && turn.tool_results.is_empty())
        .unwrap_or(usize::MAX);
    let mut out: Vec<Value> = Vec::with_capacity(turns.len());
    for (index, turn) in turns.iter().enumerate() {
        if !turn.tool_results.is_empty() {
            tool_result_messages(&turn.tool_results, &mut out);
            continue;
        }
        if !turn.tool_calls.is_empty() {
            let calls: Vec<Value> = turn
                .tool_calls
                .iter()
                .map(|call| {
                    json!({
                        "id": call.id,
                        "type": "function",
                        "function": {
                            "name": call.name,
                            "arguments": call.arguments.to_string(),
                        },
                    })
                })
                .collect();
            let content = if turn.content.is_empty() {
                Value::Null
            } else {
                json!(turn.content)
            };
            out.push(json!({
                "role": "assistant",
                "content": content,
                "tool_calls": calls,
            }));
            continue;
        }
        let text = if index == last && !parts.note.is_empty() {
            format!("{}\n\n{}", turn.content, parts.note)
        } else {
            turn.content.clone()
        };
        if index == last && !parts.images.is_empty() {
            let mut content = vec![json!({ "type": "text", "text": text })];
            for (mime, data) in &parts.images {
                content.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{mime};base64,{data}") },
                }));
            }
            out.push(json!({ "role": turn.role.as_str(), "content": content }));
        } else {
            out.push(json!({ "role": turn.role.as_str(), "content": text }));
        }
    }
    out
}

impl ProviderAdapter for OpenAiCompatibleAdapter {
    fn build_request_with_screen(
        &self,
        req: &GenerationRequest,
        screen: Option<&[u8]>,
    ) -> Result<HttpRequestSpec, ProviderError> {
        validate_request(req)?;
        let url = join_url(req.base_url.trim_end_matches('/'), "chat/completions");
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        if !req.api_key.is_empty() {
            let key = &req.api_key;
            headers.push(("authorization".to_owned(), format!("Bearer {key}")));
        }
        let mut body = json!({
            "model": req.model,
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": message_values(&req.turns, req, screen),
        });
        // `llama-server` and legacy non-reasoning models have no reasoning-effort
        // knob; never send one there.
        let local = req.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID;
        if local && req.thinking == ThinkingLevel::Off {
            body["chat_template_kwargs"] = json!({ "enable_thinking": false });
        }
        if !local
            && req.thinking != ThinkingLevel::Off
            && !openai_model_known_non_reasoning(&req.model)
        {
            // OpenAI-compatible reasoning efforts top out at `high`; the
            // five-tier UI `xhigh` pill clamps down instead of sending a
            // value an upstream may reject with HTTP 400.
            let effort = if req.thinking == ThinkingLevel::XHigh {
                ThinkingLevel::High
            } else {
                req.thinking
            };
            body["reasoning_effort"] = json!(effort.as_str());
        }
        if let Some(set) = &req.tool_set {
            body["tools"] = tool_schemas(set, Dialect::OpenAi);
            body["tool_choice"] = json!("auto");
        }
        if !local && req.quota.cache_breakpoints {
            super::quota::apply_cache_breakpoints(&mut body, Dialect::OpenAi);
        }
        Ok(HttpRequestSpec { url, headers, body })
    }

    fn parser(&self) -> Box<dyn StreamParser> {
        Box::new(OpenAiParser::default())
    }
}

fn usage_event(value: &Value) -> Option<StreamEvent> {
    let usage = value.get("usage").filter(|usage| !usage.is_null())?;
    let input = token_u32(usage, "prompt_tokens");
    let output = token_u32(usage, "completion_tokens");
    let cached = token_u32(&usage["prompt_tokens_details"], "cached_tokens").unwrap_or(0);
    let thinking = token_u32(&usage["completion_tokens_details"], "reasoning_tokens").unwrap_or(0);
    if input.is_none() && output.is_none() && cached == 0 && thinking == 0 {
        return None;
    }
    Some(StreamEvent::Usage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: cached,
        thinking_tokens: thinking,
    })
}

impl OpenAiParser {
    fn process_content_chunk(&mut self, chunk: &str, out: &mut Vec<StreamEvent>) {
        const OPEN_TAG: &str = "<think>";
        const CLOSE_TAG: &str = "</think>";
        self.think_buf.push_str(chunk);
        while !self.think_buf.is_empty() {
            if self.in_think {
                if let Some(idx) = self.think_buf.find(CLOSE_TAG) {
                    if idx > 0 {
                        out.push(StreamEvent::Thinking(self.think_buf[..idx].to_owned()));
                    }
                    self.think_buf.drain(..idx + CLOSE_TAG.len());
                    self.in_think = false;
                    continue;
                }
                let hold = partial_tag_suffix(&self.think_buf, CLOSE_TAG);
                let emit_len = self.think_buf.len() - hold;
                if emit_len > 0 {
                    out.push(StreamEvent::Thinking(self.think_buf[..emit_len].to_owned()));
                    self.think_buf.drain(..emit_len);
                }
                break;
            }
            if let Some(idx) = self.think_buf.find(OPEN_TAG) {
                if idx > 0 {
                    out.push(StreamEvent::Text(self.think_buf[..idx].to_owned()));
                }
                self.think_buf.drain(..idx + OPEN_TAG.len());
                self.in_think = true;
                continue;
            }
            let hold = partial_tag_suffix(&self.think_buf, OPEN_TAG);
            let emit_len = self.think_buf.len() - hold;
            if emit_len > 0 {
                out.push(StreamEvent::Text(self.think_buf[..emit_len].to_owned()));
                self.think_buf.drain(..emit_len);
            }
            break;
        }
    }

    fn flush_think_buf(&mut self, out: &mut Vec<StreamEvent>) {
        if self.think_buf.is_empty() {
            return;
        }
        let tail = std::mem::take(&mut self.think_buf);
        if self.in_think {
            out.push(StreamEvent::Thinking(tail));
        } else {
            out.push(StreamEvent::Text(tail));
        }
    }

    fn delta_events(&mut self, value: &Value) -> Vec<StreamEvent> {
        let Some(delta) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("delta"))
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            if !content.is_empty() {
                self.process_content_chunk(content, &mut out);
            }
        }
        let direct_reasoning = delta
            .get("reasoning_content")
            .and_then(Value::as_str)
            .or_else(|| delta.get("reasoning").and_then(Value::as_str))
            .filter(|text| !text.is_empty());
        if let Some(text) = direct_reasoning {
            out.push(StreamEvent::Thinking(text.to_owned()));
        }
        if let Some(details) = delta.get("reasoning_details").and_then(Value::as_array) {
            for item in details {
                let text = match item.get("type").and_then(Value::as_str) {
                    Some("reasoning.text") => item.get("text").and_then(Value::as_str),
                    Some("reasoning.summary") => item.get("summary").and_then(Value::as_str),
                    _ => None,
                };
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    if direct_reasoning != Some(text) {
                        out.push(StreamEvent::Thinking(text.to_owned()));
                    }
                }
            }
        }
        out
    }

    /// Absorb one chunk's `delta.tool_calls` fragments into the pending set.
    fn absorb_tool_calls(&mut self, value: &Value) {
        let Some(fragments) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("delta"))
            .and_then(|delta| delta.get("tool_calls"))
            .and_then(Value::as_array)
        else {
            return;
        };
        for fragment in fragments {
            let index = fragment.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            if index >= 64 {
                continue;
            }
            if index >= self.pending.len() {
                self.pending.resize_with(index + 1, ParsedToolCall::default);
                self.pending_args.resize_with(index + 1, String::new);
            }
            if let Some(id) = fragment.get("id").and_then(Value::as_str) {
                if !id.is_empty() {
                    self.pending[index].id = id.to_owned();
                }
            }
            let function = fragment.get("function");
            if let Some(name) = function
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str)
            {
                if !name.is_empty() {
                    self.pending[index].name = name.to_owned();
                }
            }
            if let Some(args) = function
                .and_then(|function| function.get("arguments"))
                .and_then(Value::as_str)
            {
                self.pending_args[index].push_str(args);
            }
        }
    }

    /// The chunk's non-null `finish_reason` (`stop`, `tool_calls`,
    /// `length`, …), when it carries one.
    fn finish_reason(value: &Value) -> Option<String> {
        value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("finish_reason"))
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned)
    }

    /// Drain the pending calls, decoding each accumulated arguments string.
    fn take_pending(&mut self) -> Vec<ParsedToolCall> {
        let args = std::mem::take(&mut self.pending_args);
        let mut calls = std::mem::take(&mut self.pending);
        for (call, raw) in calls.iter_mut().zip(args) {
            call.arguments = if raw.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
            };
        }
        calls
    }
}

impl StreamParser for OpenAiParser {
    fn on_event(&mut self, ev: &SseEvent) -> Vec<StreamEvent> {
        if ev.data.trim() == "[DONE]" {
            // Some compatible gateways close without a finish chunk; surface
            // any trailing text/calls before signalling completion.
            let mut out: Vec<StreamEvent> = Vec::new();
            self.flush_think_buf(&mut out);
            if !self.pending.is_empty() {
                out.push(StreamEvent::ToolCalls(self.take_pending()));
            }
            out.push(StreamEvent::Done);
            return out;
        }
        let Ok(value) = serde_json::from_str::<Value>(&ev.data) else {
            return Vec::new();
        };
        if value.get("error").is_some() {
            return vec![StreamEvent::Error(
                extract_error_message(&ev.data).unwrap_or_else(|| "OpenAI stream error".to_owned()),
            )];
        }
        self.absorb_tool_calls(&value);
        let mut out = self.delta_events(&value);
        let finish = Self::finish_reason(&value);
        if finish.is_some() {
            self.flush_think_buf(&mut out);
        }
        if finish.is_some() && !self.pending.is_empty() {
            out.push(StreamEvent::ToolCalls(self.take_pending()));
        }
        if let Some(reason) = finish {
            out.push(StreamEvent::FinishReason(reason));
        }
        if let Some(usage) = usage_event(&value) {
            out.push(usage);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{OpenAiCompatibleAdapter, OpenAiParser};
    use crate::provider::{
        ChatTurn, GenerationRequest, ProviderAdapter, SseEvent, StreamEvent, StreamParser,
    };
    use mesa_core::{MessageRole, ThinkingLevel};

    fn request(thinking: ThinkingLevel) -> GenerationRequest {
        GenerationRequest {
            provider_id: "openai".to_owned(),
            base_url: "https://api.openai.test/v1/".to_owned(),
            api_key: "sk-test".to_owned(),
            model: "gpt-test".to_owned(),
            thinking,
            turns: vec![ChatTurn::new(MessageRole::User, "hello")],
            session_id: "session-1".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: mesa_proto::QuotaSettings::default(),
        }
    }

    fn ev(data: &str) -> SseEvent {
        SseEvent {
            event: "message".to_owned(),
            data: data.to_owned(),
        }
    }

    #[test]
    fn builds_request_without_a_key() {
        let mut req = request(ThinkingLevel::Off);
        req.api_key.clear();
        let spec = OpenAiCompatibleAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(spec.url, "https://api.openai.test/v1/chat/completions");
        assert_eq!(
            spec.headers[0],
            ("content-type".to_owned(), "application/json".to_owned())
        );
        assert_eq!(spec.headers.len(), 1);
        assert_eq!(spec.body["model"], "gpt-test");
        assert_eq!(spec.body["stream_options"]["include_usage"], true);
        assert_eq!(spec.body["messages"][0]["role"], "user");
        assert!(spec.body.get("reasoning_effort").is_none());
    }

    #[test]
    fn local_gguf_request_has_no_key_reasoning_or_cache_marks() {
        let mut req = request(ThinkingLevel::High);
        req.provider_id = "local-gguf".to_owned();
        req.base_url = mesa_proto::LOCAL_LLM_BASE_URL.to_owned();
        req.api_key.clear();
        req.model = "local-model.gguf".to_owned();
        req.turns = vec![ChatTurn::new(MessageRole::User, "hello")];
        let spec = OpenAiCompatibleAdapter
            .build_request(&req)
            .expect("local request builds");
        assert_eq!(spec.url, "http://127.0.0.1:9931/v1/chat/completions");
        assert_eq!(spec.headers.len(), 1);
        assert!(spec.body.get("reasoning_effort").is_none());
        assert_eq!(spec.body.to_string().matches("cache_control").count(), 0);
    }

    #[test]
    fn local_gguf_disables_thinking_in_chat_template_when_thinking_is_off() {
        let mut off_req = request(ThinkingLevel::Off);
        off_req.provider_id = "local-gguf".to_owned();
        off_req.base_url = mesa_proto::LOCAL_LLM_BASE_URL.to_owned();
        off_req.api_key.clear();
        off_req.model = "qwen3.gguf".to_owned();
        off_req.turns = vec![ChatTurn::new(MessageRole::User, "hi")];
        let off_spec = OpenAiCompatibleAdapter
            .build_request(&off_req)
            .expect("local off request builds");
        assert_eq!(
            off_spec.body["chat_template_kwargs"]["enable_thinking"],
            false
        );

        let mut on_req = request(ThinkingLevel::High);
        on_req.provider_id = "local-gguf".to_owned();
        on_req.base_url = mesa_proto::LOCAL_LLM_BASE_URL.to_owned();
        on_req.api_key.clear();
        on_req.model = "qwen3.gguf".to_owned();
        on_req.turns = vec![ChatTurn::new(MessageRole::User, "hi")];
        let on_spec = OpenAiCompatibleAdapter
            .build_request(&on_req)
            .expect("local high request builds");
        assert!(on_spec.body.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn builds_request_with_key_and_reasoning() {
        let spec = OpenAiCompatibleAdapter
            .build_request(&request(ThinkingLevel::Medium))
            .expect("request builds");
        assert_eq!(
            spec.headers[1],
            ("authorization".to_owned(), "Bearer sk-test".to_owned())
        );
        assert_eq!(spec.body["reasoning_effort"], "medium");
        // XHigh clamps to the highest effort upstream models accept.
        let spec = OpenAiCompatibleAdapter
            .build_request(&request(ThinkingLevel::XHigh))
            .expect("request builds");
        assert_eq!(spec.body["reasoning_effort"], "high");
    }

    #[test]
    fn parses_text_reasoning_and_usage() {
        let mut parser = OpenAiParser::default();
        let data = r#"{"choices":[{"delta":{"content":"Hi","reasoning_content":"Plan"}}]}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![
                StreamEvent::Text("Hi".to_owned()),
                StreamEvent::Thinking("Plan".to_owned()),
            ]
        );
        assert_eq!(
            parser.on_event(&ev(r#"{"choices":[{"delta":{"reasoning":"More"}}]}"#)),
            vec![StreamEvent::Thinking("More".to_owned())]
        );
        let data = r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":9}}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![StreamEvent::Usage {
                input_tokens: Some(7),
                output_tokens: Some(9),
                cached_input_tokens: 0,
                thinking_tokens: 0,
            }]
        );
    }

    #[test]
    fn parses_fragmented_tool_calls_on_finish() {
        let mut parser = OpenAiParser::default();
        let first = r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\":"}}]},"finish_reason":null}]}"#;
        assert!(parser.on_event(&ev(first)).is_empty());
        let second = r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]},"finish_reason":null}]}"#;
        assert!(parser.on_event(&ev(second)).is_empty());
        let finish = r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#;
        let out = parser.on_event(&ev(finish));
        assert_eq!(out.len(), 2);
        assert_eq!(out[1], StreamEvent::FinishReason("tool_calls".to_owned()));
        match &out[0] {
            StreamEvent::ToolCalls(calls) => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].id, "call_1");
                assert_eq!(calls[0].name, "read_file");
                assert_eq!(calls[0].arguments["path"], "a.txt");
            }
            other => panic!("expected ToolCalls, got {other:?}"),
        }
    }

    #[test]
    fn builds_tool_request_and_renders_tool_results() {
        use crate::provider::{tools::ToolSet, ParsedToolCall, ToolResultData};
        let mut req = request(ThinkingLevel::Off);
        req.tool_set = Some(ToolSet::read_only());

        let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
        assistant.tool_calls = vec![ParsedToolCall {
            id: "call_1".to_owned(),
            name: "read_file".to_owned(),
            arguments: serde_json::json!({ "path": "a.txt" }),
            thought_signature: None,
        }];
        let mut results = ChatTurn::new(MessageRole::User, "");
        results.tool_results = vec![ToolResultData {
            id: "call_1".to_owned(),
            name: "read_file".to_owned(),
            content: "file body".to_owned(),
            is_error: false,
            images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
        }];
        req.turns = vec![
            ChatTurn::new(MessageRole::User, "read it"),
            assistant,
            results,
        ];
        let spec = OpenAiCompatibleAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(spec.body["tools"][0]["type"], "function");
        assert_eq!(spec.body["tools"][0]["function"]["name"], "list_dir");
        assert_eq!(spec.body["tools"].as_array().map(Vec::len), Some(5));
        assert_eq!(spec.body["tool_choice"], "auto");
        assert_eq!(spec.body["messages"][1]["role"], "assistant");
        assert_eq!(spec.body["messages"][1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            spec.body["messages"][1]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"a.txt"}"#
        );
        assert_eq!(spec.body["messages"][2]["role"], "tool");
        assert_eq!(spec.body["messages"][2]["tool_call_id"], "call_1");
        assert_eq!(spec.body["messages"][2]["content"], "file body");
        // Images follow as a user message of image_url data URIs.
        assert_eq!(spec.body["messages"][3]["role"], "user");
        assert_eq!(spec.body["messages"][3]["content"][0]["type"], "text");
        assert_eq!(spec.body["messages"][3]["content"][1]["type"], "image_url");
        assert_eq!(
            spec.body["messages"][3]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,QUJD"
        );
        assert_eq!(spec.body["messages"].as_array().map(Vec::len), Some(4));
        let plain = request(ThinkingLevel::Off);
        let spec = OpenAiCompatibleAdapter
            .build_request(&plain)
            .expect("request builds");
        assert!(spec.body.get("tools").is_none());
    }

    #[test]
    fn multi_tool_iteration_emits_all_tool_messages_before_the_image_user_message() {
        use crate::provider::{ParsedToolCall, ToolResultData};
        let mut req = request(ThinkingLevel::Off);

        let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
        assistant.tool_calls = vec![
            ParsedToolCall {
                id: "call_1".to_owned(),
                name: "list_dir".to_owned(),
                arguments: serde_json::json!({ "path": "src" }),
                thought_signature: None,
            },
            ParsedToolCall {
                id: "call_2".to_owned(),
                name: "screenshot".to_owned(),
                arguments: serde_json::json!({}),
                thought_signature: None,
            },
        ];
        let mut results = ChatTurn::new(MessageRole::User, "");
        results.tool_results = vec![
            ToolResultData {
                id: "call_1".to_owned(),
                name: "list_dir".to_owned(),
                content: "main.rs".to_owned(),
                is_error: false,
                images: Vec::new(),
            },
            ToolResultData {
                id: "call_2".to_owned(),
                name: "screenshot".to_owned(),
                content: "captured".to_owned(),
                is_error: false,
                images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
            },
        ];
        req.turns = vec![
            ChatTurn::new(MessageRole::User, "look and shoot"),
            assistant,
            results,
        ];
        let spec = OpenAiCompatibleAdapter
            .build_request(&req)
            .expect("request builds");
        let messages = spec.body["messages"].as_array().expect("messages");
        let roles: Vec<&str> = messages
            .iter()
            .map(|message| message["role"].as_str().unwrap_or_default())
            .collect();
        // Both tool messages stay contiguous; the image-bearing result's
        // pictures ride one trailing user message (a user message wedged
        // between two tool messages is rejected with HTTP 400 upstream).
        assert_eq!(roles, ["user", "assistant", "tool", "tool", "user"]);
        assert_eq!(messages[2]["tool_call_id"], "call_1");
        assert_eq!(messages[3]["tool_call_id"], "call_2");
        assert_eq!(messages[4]["content"][0]["text"], "screenshot image(s):");
        assert_eq!(messages[4]["content"][1]["type"], "image_url");
        assert_eq!(
            messages[4]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,QUJD"
        );
    }

    #[test]
    fn cache_breakpoints_only_for_cacheable_gateway_models() {
        let mut req = request(ThinkingLevel::Off);
        req.model = "anthropic/claude-test".to_owned();
        req.turns = vec![
            ChatTurn::new(MessageRole::System, "sys"),
            ChatTurn::new(MessageRole::User, "hi"),
        ];
        let spec = OpenAiCompatibleAdapter
            .build_request(&req)
            .expect("request builds");
        let marks = spec.body.to_string().matches("cache_control").count();
        assert_eq!(marks, 2, "{}", spec.body);
        assert!(marks <= 4);
        assert_eq!(
            spec.body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        // Plain OpenAI models never carry the marker.
        let plain = OpenAiCompatibleAdapter
            .build_request(&request(ThinkingLevel::Off))
            .expect("request builds");
        assert_eq!(plain.body.to_string().matches("cache_control").count(), 0);
        // The Quota Saver toggle suppresses even cacheable routes.
        req.quota.cache_breakpoints = false;
        let off = OpenAiCompatibleAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(off.body.to_string().matches("cache_control").count(), 0);
    }

    #[test]
    fn parses_done_error_and_junk() {
        let mut parser = OpenAiParser::default();
        assert_eq!(parser.on_event(&ev("[DONE]")), vec![StreamEvent::Done]);
        assert!(parser.on_event(&ev("not json")).is_empty());
        assert_eq!(
            parser.on_event(&ev(r#"{"error":{"message":"quota"}}"#)),
            vec![StreamEvent::Error("quota".to_owned())]
        );
        let empty = r#"{"choices":[{"delta":{"content":""}}]}"#;
        assert!(parser.on_event(&ev(empty)).is_empty());
    }

    #[test]
    fn openai_usage_reads_cached_and_reasoning_details() {
        let mut parser = OpenAiParser::default();
        let data = r#"{"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":9,"prompt_tokens_details":{"cached_tokens":6},"completion_tokens_details":{"reasoning_tokens":4}}}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![StreamEvent::Usage {
                input_tokens: Some(20),
                output_tokens: Some(9),
                cached_input_tokens: 6,
                thinking_tokens: 4,
            }]
        );
    }

    #[test]
    fn parses_openrouter_reasoning_details_and_deduplicates_direct_reasoning() {
        let mut parser = OpenAiParser::default();
        let data = r#"{"choices":[{"delta":{"reasoning":"dup","reasoning_details":[{"type":"reasoning.text","text":"dup"},{"type":"reasoning.summary","summary":"sum"},{"type":"reasoning.text","text":"detail"}]}}]}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![
                StreamEvent::Thinking("dup".to_owned()),
                StreamEvent::Thinking("sum".to_owned()),
                StreamEvent::Thinking("detail".to_owned()),
            ]
        );
    }

    #[test]
    fn extracts_think_tags_across_chunk_boundaries_and_flushes_tail() {
        let mut parser = OpenAiParser::default();
        let mut out = Vec::new();
        for chunk in [
            r#"{"choices":[{"delta":{"content":"Hi <th"}}]}"#,
            r#"{"choices":[{"delta":{"content":"ink>step 1</th"}}]}"#,
            r#"{"choices":[{"delta":{"content":"ink>ok <"}}]}"#,
            "[DONE]",
        ] {
            out.extend(parser.on_event(&ev(chunk)));
        }
        assert_eq!(
            out,
            vec![
                StreamEvent::Text("Hi ".to_owned()),
                StreamEvent::Thinking("step 1".to_owned()),
                StreamEvent::Text("ok ".to_owned()),
                StreamEvent::Text("<".to_owned()),
                StreamEvent::Done,
            ]
        );
    }

    #[test]
    fn non_reasoning_models_omit_reasoning_effort() {
        for model in [
            "gpt-4o",
            "openai/gpt-4o-mini",
            "gpt-4-turbo",
            "gpt-3.5-turbo",
            "anthropic/claude-3-5-sonnet",
            "meta-llama/llama-3-70b",
            "mistral-7b-instruct",
        ] {
            let mut req = request(ThinkingLevel::High);
            req.model = model.to_owned();
            let spec = OpenAiCompatibleAdapter
                .build_request(&req)
                .expect("request builds");
            assert!(
                spec.body.get("reasoning_effort").is_none(),
                "{model} should omit reasoning_effort"
            );
        }
        let mut reasoning_req = request(ThinkingLevel::High);
        reasoning_req.model = "o3-mini".to_owned();
        let spec = OpenAiCompatibleAdapter
            .build_request(&reasoning_req)
            .expect("request builds");
        assert_eq!(spec.body["reasoning_effort"], "high");
    }
}
