//! OpenAI's own service through `POST /responses`.
//!
//! The newest OpenAI models refuse tools over Chat Completions unless they do not
//! think. Nothing is stored at OpenAI: what a model thought before it called a tool
//! comes back sealed, and is handed over again with the result.
//! Reference: <https://developers.openai.com/api/docs/guides/reasoning>

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, tool_schemas, validate_request,
    ChatTurn, Dialect, GenerationRequest, HttpRequestSpec, ParsedToolCall, ProviderAdapter,
    ProviderError, SseEvent, StreamEvent, StreamParser, ThinkingBlock, ToolResultData,
};

const HOST: &str = "api.openai.com";

/// Whether this address is OpenAI itself. Services that only imitate it rarely know
/// more than Chat Completions.
pub fn is_openai_host(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim()).is_ok_and(|url| url.host_str() == Some(HOST))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ResponsesAdapter;

#[derive(Debug, Default)]
pub struct ResponsesParser {
    calls: Vec<ParsedToolCall>,
    thoughts: Vec<ThinkingBlock>,
}

/// How much to think, in the words of this model. `None` leaves it to the model.
fn effort(level: ThinkingLevel, model: &str) -> Option<&'static str> {
    let id = model.trim().to_ascii_lowercase();
    let one_of = |names: &[&str]| names.iter().any(|name| id.starts_with(name));
    if !one_of(&["gpt-5", "gpt-6", "o1", "o3", "o4"]) {
        return None;
    }
    // The others refuse to answer without thinking at all.
    let can_skip = one_of(&["gpt-6-luna", "gpt-6-sol", "gpt-6.1-terra", "gpt-5."]);
    Some(match level {
        ThinkingLevel::Off if can_skip => "none",
        ThinkingLevel::Off => "low",
        ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High | ThinkingLevel::XHigh => "high",
    })
}

fn image(mime: &str, data: &str) -> Value {
    json!({"type": "input_image", "image_url": format!("data:{mime};base64,{data}")})
}

fn results(results: &[ToolResultData], out: &mut Vec<Value>) {
    for result in results {
        out.push(json!({
            "type": "function_call_output",
            "call_id": result.id,
            "output": result.content,
        }));
    }
    let mut content = Vec::new();
    for result in results.iter().filter(|result| !result.images.is_empty()) {
        content.push(json!({"type": "input_text", "text": format!("{} image(s):", result.name)}));
        content.extend(result.images.iter().map(|(mime, data)| image(mime, data)));
    }
    if !content.is_empty() {
        out.push(json!({"role": "user", "content": content}));
    }
}

/// What the model said, thought and asked for in one turn, in its own order.
fn answer(turn: &ChatTurn, out: &mut Vec<Value>) {
    let sealed = turn.thinking_blocks.iter();
    out.extend(sealed.filter_map(|block| serde_json::from_str::<Value>(&block.signature).ok()));
    if !turn.content.is_empty() {
        out.push(json!({"role": "assistant", "content": turn.content}));
    }
    out.extend(turn.tool_calls.iter().map(|call| {
        json!({
            "type": "function_call",
            "call_id": call.id,
            "name": call.name,
            "arguments": call.arguments.to_string(),
        })
    }));
}

fn input(request: &GenerationRequest, screen: Option<&[u8]>) -> Vec<Value> {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments)
        .with_screen(screen);
    // Attachments belong to what the user wrote, not to the tool results after it.
    let last = request
        .turns
        .iter()
        .rposition(|turn| turn.role == MessageRole::User && turn.tool_results.is_empty());
    let mut out = Vec::with_capacity(request.turns.len());
    for (index, turn) in request.turns.iter().enumerate() {
        if !turn.tool_results.is_empty() {
            results(&turn.tool_results, &mut out);
            continue;
        }
        if turn.role == MessageRole::Assistant {
            answer(turn, &mut out);
            continue;
        }
        let newest = Some(index) == last;
        let text = match newest && !parts.note.is_empty() {
            true => format!("{}\n\n{}", turn.content, parts.note),
            false => turn.content.clone(),
        };
        let content = match newest && !parts.images.is_empty() {
            true => {
                let mut content = vec![json!({"type": "input_text", "text": text})];
                content.extend(parts.images.iter().map(|(mime, data)| image(mime, data)));
                Value::Array(content)
            }
            false => json!(text),
        };
        out.push(json!({"role": turn.role.as_str(), "content": content}));
    }
    out
}

/// The same tools as elsewhere, without the extra level Chat Completions has.
fn tools(set: &super::ToolSet) -> Value {
    let Value::Array(tools) = tool_schemas(set, Dialect::OpenAi) else {
        return json!([]);
    };
    let flat = tools.into_iter().map(|mut tool| {
        let mut flat = tool["function"].take();
        flat["type"] = json!("function");
        // The strict kind demands that every parameter is required.
        flat["strict"] = json!(false);
        flat
    });
    Value::Array(flat.collect())
}

impl ProviderAdapter for ResponsesAdapter {
    fn build_request_with_screen(
        &self,
        req: &GenerationRequest,
        screen: Option<&[u8]>,
    ) -> Result<HttpRequestSpec, ProviderError> {
        validate_request(req)?;
        let mut body = json!({
            "model": req.model,
            "stream": true,
            "store": false,
            "input": input(req, screen),
        });
        if let Some(effort) = effort(req.thinking, &req.model) {
            body["reasoning"] = json!({"effort": effort});
        }
        if let Some(set) = &req.tool_set {
            body["tools"] = tools(set);
            body["tool_choice"] = json!("auto");
        }
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        if !req.api_key.is_empty() {
            let bearer = format!("Bearer {}", req.api_key);
            headers.push(("authorization".to_owned(), bearer));
        }
        let url = join_url(&req.base_url, "responses");
        Ok(HttpRequestSpec { url, headers, body })
    }

    fn parser(&self) -> Box<dyn StreamParser> {
        Box::new(ResponsesParser::default())
    }
}

impl ResponsesParser {
    fn item(&mut self, item: &Value) {
        let text = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
        match item["type"].as_str() {
            Some("function_call") => self.calls.push(ParsedToolCall {
                id: text("call_id"),
                name: text("name"),
                arguments: serde_json::from_str(&text("arguments")).unwrap_or_else(|_| json!({})),
                thought_signature: None,
            }),
            Some("reasoning") if !text("encrypted_content").is_empty() => {
                let sealed = json!({
                    "type": "reasoning",
                    "id": item["id"],
                    "summary": item.get("summary").cloned().unwrap_or_else(|| json!([])),
                    "encrypted_content": item["encrypted_content"],
                });
                self.thoughts.push(ThinkingBlock {
                    thinking: String::new(),
                    signature: sealed.to_string(),
                });
            }
            _ => {}
        }
    }

    fn end(&mut self, response: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let usage = &response["usage"];
        if usage.is_object() {
            let detail = |group: &str, key: &str| token_u32(&usage[group], key).unwrap_or(0);
            out.push(StreamEvent::Usage {
                input_tokens: token_u32(usage, "input_tokens"),
                output_tokens: token_u32(usage, "output_tokens"),
                cached_input_tokens: detail("input_tokens_details", "cached_tokens"),
                thinking_tokens: detail("output_tokens_details", "reasoning_tokens"),
            });
        }
        let calls = std::mem::take(&mut self.calls);
        let reason = match response["incomplete_details"]["reason"].as_str() {
            Some("max_output_tokens") => "length",
            Some(other) => other,
            None if calls.is_empty() => "stop",
            None => "tool_calls",
        };
        if !self.thoughts.is_empty() {
            let thoughts = std::mem::take(&mut self.thoughts);
            out.push(StreamEvent::ThinkingBlocks(thoughts));
        }
        if !calls.is_empty() {
            out.push(StreamEvent::ToolCalls(calls));
        }
        out.push(StreamEvent::FinishReason(reason.to_owned()));
        out.push(StreamEvent::Done);
        out
    }
}

impl StreamParser for ResponsesParser {
    fn on_event(&mut self, ev: &SseEvent) -> Vec<StreamEvent> {
        let Ok(value) = serde_json::from_str::<Value>(&ev.data) else {
            return Vec::new();
        };
        let delta = || value["delta"].as_str().unwrap_or_default().to_owned();
        match value["type"].as_str().unwrap_or(&ev.event) {
            "response.output_text.delta" | "response.refusal.delta" => {
                vec![StreamEvent::Text(delta())]
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                vec![StreamEvent::Thinking(delta())]
            }
            "response.output_item.done" => {
                self.item(&value["item"]);
                Vec::new()
            }
            "response.completed" | "response.incomplete" => self.end(&value["response"]),
            "response.failed" => {
                let reason = value["response"]["error"]["message"].as_str();
                let reason = reason.unwrap_or("OpenAI could not finish this answer");
                vec![StreamEvent::Error(reason.to_owned())]
            }
            "error" => {
                let reason = extract_error_message(&ev.data);
                let reason = reason.unwrap_or_else(|| "OpenAI stream error".to_owned());
                vec![StreamEvent::Error(reason)]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(model: &str, turns: Vec<ChatTurn>) -> GenerationRequest {
        GenerationRequest {
            provider_id: "openai".to_owned(),
            base_url: "https://api.openai.com/v1".to_owned(),
            api_key: "sk-test".to_owned(),
            model: model.to_owned(),
            thinking: ThinkingLevel::Medium,
            turns,
            session_id: "session-1".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: mesa_proto::QuotaSettings::default(),
        }
    }

    fn build(request: &GenerationRequest) -> HttpRequestSpec {
        ResponsesAdapter.build_request(request).expect("a request")
    }

    fn feed(parser: &mut ResponsesParser, message: Value) -> Vec<StreamEvent> {
        parser.on_event(&SseEvent {
            event: "message".to_owned(),
            data: message.to_string(),
        })
    }

    #[test]
    fn nothing_is_stored_and_the_key_is_only_a_header() {
        let turns = vec![
            ChatTurn::new(MessageRole::System, "Be brief."),
            ChatTurn::new(MessageRole::User, "hello"),
        ];
        let spec = build(&request("gpt-6.2-sol", turns));
        assert_eq!(spec.url, "https://api.openai.com/v1/responses");
        assert_eq!(spec.body["store"], false);
        assert_eq!(spec.body["reasoning"]["effort"], "medium");
        assert_eq!(
            spec.body["input"],
            json!([
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "hello"},
            ])
        );
        assert!(!spec.body.to_string().contains("sk-test"));
        assert!(!spec.url.contains("sk-test"));
    }

    #[test]
    fn thinking_uses_words_that_the_model_accepts() {
        let off = |model: &str| effort(ThinkingLevel::Off, model);
        assert_eq!(off("gpt-6.2-sol"), Some("low"), "it refuses none");
        assert_eq!(off("gpt-6-astra"), Some("low"), "it refuses none");
        assert_eq!(off("gpt-6-luna"), Some("none"));
        assert_eq!(off("gpt-6.1-terra"), Some("none"));
        assert_eq!(off("gpt-4.1"), None);
        assert_eq!(effort(ThinkingLevel::XHigh, "gpt-6-luna"), Some("high"));
        assert_eq!(effort(ThinkingLevel::High, "gpt-4.1"), None);
    }

    #[test]
    fn a_tool_call_goes_back_with_the_thoughts_before_it() {
        let mut parser = ResponsesParser::default();
        let thought = json!({"type": "reasoning", "id": "rs_1", "summary": [],
            "encrypted_content": "sealed", "status": null});
        let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1",
            "name": "read_file", "arguments": "{\"path\":\"a.txt\"}"});
        for item in [thought, call] {
            let done = json!({"type": "response.output_item.done", "item": item});
            assert!(feed(&mut parser, done).is_empty());
        }
        let end = json!({"type": "response.completed", "response": {"usage": {
            "input_tokens": 20, "output_tokens": 9,
            "input_tokens_details": {"cached_tokens": 5},
            "output_tokens_details": {"reasoning_tokens": 4},
        }}});
        let events = feed(&mut parser, end);
        let [StreamEvent::Usage {
            input_tokens: Some(20),
            output_tokens: Some(9),
            cached_input_tokens: 5,
            thinking_tokens: 4,
        }, StreamEvent::ThinkingBlocks(thoughts), StreamEvent::ToolCalls(calls), StreamEvent::FinishReason(reason), StreamEvent::Done] =
            &events[..]
        else {
            panic!("{events:?}");
        };
        assert_eq!(reason, "tool_calls");
        assert_eq!(calls[0].arguments["path"], "a.txt");

        let mut turns = vec![ChatTurn::new(MessageRole::User, "read it")];
        let result = ToolResultData {
            id: "call_1".to_owned(),
            name: "read_file".to_owned(),
            content: "hi".to_owned(),
            is_error: false,
            images: Vec::new(),
        };
        crate::provider::tool_loop::append_tool_turns(&mut turns, "", calls, &[result], thoughts);
        let spec = build(&request("gpt-6.2-sol", turns));
        let input = spec.body["input"].as_array().unwrap();
        let kinds: Vec<_> = input[1..].iter().map(|item| item["type"].clone()).collect();
        assert_eq!(
            kinds,
            ["reasoning", "function_call", "function_call_output"]
        );
        assert_eq!(input[1]["encrypted_content"], "sealed");
        assert_eq!(input[2]["call_id"], input[3]["call_id"]);
        assert_eq!(input[3]["output"], "hi");
    }

    #[test]
    fn text_is_passed_on_and_every_ending_is_understood() {
        let mut parser = ResponsesParser::default();
        let text = json!({"type": "response.output_text.delta", "delta": "Hi"});
        assert_eq!(
            feed(&mut parser, text),
            [StreamEvent::Text("Hi".to_owned())]
        );
        let cut = json!({"type": "response.incomplete",
            "response": {"incomplete_details": {"reason": "max_output_tokens"}}});
        assert_eq!(
            feed(&mut parser, cut),
            [
                StreamEvent::FinishReason("length".to_owned()),
                StreamEvent::Done
            ]
        );
        for message in [
            json!({"type": "response.failed", "response": {"error": {"message": "overloaded"}}}),
            json!({"type": "error", "message": "overloaded"}),
            json!({"type": "error", "error": {"message": "overloaded"}}),
        ] {
            let [StreamEvent::Error(reason)] = &feed(&mut parser, message)[..] else {
                panic!("an error must be shown");
            };
            assert!(reason.contains("overloaded"), "{reason}");
        }
    }

    #[test]
    fn only_openai_itself_is_asked_this_way() {
        assert!(is_openai_host("https://api.openai.com/v1"));
        assert!(!is_openai_host("https://openrouter.ai/api/v1"));
        assert!(!is_openai_host("https://api.openai.com.example.com/v1"));
        assert!(!is_openai_host(""));
    }
}
