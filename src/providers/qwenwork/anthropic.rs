//! Internal protocol ↔ Anthropic Messages (`/v1/messages`).
//!
//! QwenWork's frontier models (`qwen4-max`, `minimax-m3.1-flash`) speak the
//! Anthropic Messages wire format, including `thinking` blocks. The gateway's
//! internal model has no system-role message (Anthropic wants a top-level
//! `system` string), so instruction turns are concatenated there.
//!
//! Deliberate choices:
//! * `max_tokens` is mandatory upstream; a missing caller value becomes 4096.
//! * `thinking` is not injected — measured: the upstream returns thinking
//!   blocks without any request-side knob.
//! * tool results are moved into a `user` turn as `tool_result` blocks, which
//!   is what Anthropic expects.

use serde_json::{json, Map, Value};

use crate::error::GatewayError;
use crate::protocol::{
    ChatMessage, ChatRequest, ChatResponse, ContentBlock, FinishReason, MessageRole, ToolCall,
    ToolChoice, Usage,
};
use crate::providers::is_image_media;

const DEFAULT_MAX_TOKENS: u64 = 4096;

pub fn build_body(request: &ChatRequest, stream: bool) -> Result<Value, GatewayError> {
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("stream".into(), json!(stream));
    body.insert(
        "max_tokens".into(),
        json!(request.max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS)),
    );

    let mut system = String::new();
    let mut messages: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message.role {
            MessageRole::System | MessageRole::Developer => {
                let text = message.text_content();
                if !text.is_empty() {
                    if !system.is_empty() {
                        system.push_str("\n\n");
                    }
                    system.push_str(&text);
                }
            }
            MessageRole::User => messages.push(json!({
                "role": "user",
                "content": anthropic_content(&message.content)?,
            })),
            MessageRole::Assistant => {
                let blocks = anthropic_assistant_blocks(&message.content)?;
                if !blocks.is_empty() {
                    messages.push(json!({"role": "assistant", "content": blocks}));
                }
            }
            MessageRole::Tool => {
                let blocks = anthropic_tool_results(&message.content)?;
                if !blocks.is_empty() {
                    messages.push(json!({"role": "user", "content": blocks}));
                }
            }
        }
    }
    if !system.is_empty() {
        body.insert("system".into(), json!(system));
    }
    body.insert("messages".into(), Value::Array(messages));

    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = request.top_p {
        body.insert("top_p".into(), json!(top_p));
    }
    if !request.stop.is_empty() {
        body.insert("stop_sequences".into(), json!(request.stop));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                let mut value = json!({
                    "name": tool.name,
                    "input_schema": tool.parameters.clone().unwrap_or_else(|| json!({"type":"object"})),
                });
                if let Some(description) = &tool.description {
                    value["description"] = json!(description);
                }
                value
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(choice) = &request.tool_choice {
        body.insert(
            "tool_choice".into(),
            match choice {
                ToolChoice::Auto => json!({"type": "auto"}),
                ToolChoice::None => json!({"type": "none"}),
                ToolChoice::Required => json!({"type": "any"}),
                ToolChoice::Tool(name) => json!({"type": "tool", "name": name}),
            },
        );
    }
    Ok(Value::Object(body))
}

fn anthropic_content(blocks: &[ContentBlock]) -> Result<Value, GatewayError> {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text } => parts.push(json!({"type": "text", "text": text})),
            ContentBlock::Reasoning { .. } => {}
            ContentBlock::Unsupported { media_type, data } if is_image_media(media_type) => {
                parts.push(anthropic_image(data)?);
            }
            ContentBlock::Unsupported { media_type, .. } => {
                return Err(GatewayError::new(
                    crate::error::ErrorKind::Unsupported,
                    format!("QwenWork adapter cannot forward `{media_type}` content blocks"),
                ));
            }
            ContentBlock::ToolCall(call) => {
                return Err(GatewayError::new(
                    crate::error::ErrorKind::BadRequest,
                    format!("tool call `{}` cannot appear in a user turn", call.id),
                ));
            }
            ContentBlock::ToolResult(_) => {}
        }
    }
    Ok(Value::Array(parts))
}

/// OpenAI-style `image_url` parts → Anthropic `image` blocks.
fn anthropic_image(data: &Value) -> Result<Value, GatewayError> {
    let url = data
        .pointer("/image_url/url")
        .and_then(Value::as_str)
        .or_else(|| data.get("url").and_then(Value::as_str))
        .unwrap_or_default();
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',').ok_or_else(|| {
            GatewayError::bad_request("image data url is missing its payload separator")
        })?;
        let media_type = meta.strip_suffix(";base64").unwrap_or(meta);
        return Ok(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": media_type, "data": payload},
        }));
    }
    Ok(json!({"type": "image", "source": {"type": "url", "url": url}}))
}

fn anthropic_assistant_blocks(blocks: &[ContentBlock]) -> Result<Vec<Value>, GatewayError> {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text } => {
                if !text.is_empty() {
                    parts.push(json!({"type": "text", "text": text}));
                }
            }
            ContentBlock::ToolCall(call) => parts.push(json!({
                "type": "tool_use",
                "id": call.id,
                "name": call.name,
                "input": serde_json::from_str::<Value>(&call.arguments)
                    .unwrap_or_else(|_| json!({})),
            })),
            ContentBlock::Reasoning { .. } | ContentBlock::ToolResult(_) => {}
            ContentBlock::Unsupported { media_type, .. } => {
                return Err(GatewayError::new(
                    crate::error::ErrorKind::Unsupported,
                    format!("QwenWork adapter cannot send `{media_type}` in an assistant turn"),
                ));
            }
        }
    }
    Ok(parts)
}

fn anthropic_tool_results(blocks: &[ContentBlock]) -> Result<Vec<Value>, GatewayError> {
    let mut parts = Vec::new();
    for block in blocks {
        if let ContentBlock::ToolResult(result) = block {
            parts.push(json!({
                "type": "tool_result",
                "tool_use_id": result.tool_call_id,
                "content": result.content,
                "is_error": result.is_error,
            }));
        }
    }
    Ok(parts)
}

pub fn parse_response(
    id: String,
    model: &str,
    value: &Value,
) -> Result<ChatResponse, GatewayError> {
    let content = value
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| GatewayError::upstream_server("QwenWork response has no `content` array"))?;
    let mut blocks = Vec::new();
    for block in content {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    blocks.push(ContentBlock::text(text));
                }
            }
            Some("thinking") => {
                if let Some(text) = block.get("thinking").and_then(Value::as_str) {
                    blocks.push(ContentBlock::reasoning(text));
                }
            }
            Some("tool_use") => {
                let call_id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let arguments = block
                    .get("input")
                    .map(|input| input.to_string())
                    .unwrap_or_else(|| "{}".to_string());
                blocks.push(ContentBlock::ToolCall(ToolCall::new(
                    call_id, name, arguments,
                )));
            }
            _ => {}
        }
    }
    let finish = FinishReason::from_upstream(
        value
            .get("stop_reason")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let mut response = ChatResponse::new(
        id,
        model,
        ChatMessage::new(MessageRole::Assistant, blocks),
        finish,
    );
    response.usage = parse_usage(value.get("usage"));
    Ok(response)
}

pub fn parse_usage(usage: Option<&Value>) -> Option<Usage> {
    let usage = usage?;
    let input = usage.get("input_tokens").and_then(Value::as_u64);
    let output = usage.get("output_tokens").and_then(Value::as_u64);
    if input.is_none() && output.is_none() {
        return None;
    }
    let mut parsed = Usage::new(input.unwrap_or(0), output.unwrap_or(0));
    parsed.cached_input_tokens = usage.get("cache_read_input_tokens").and_then(Value::as_u64);
    Some(parsed)
}

/// Translate Anthropic SSE `data:` payloads into gateway stream events.
pub struct AnthropicStream {
    model: String,
    started: bool,
    id: String,
    /// content block index → tool call id, for argument fragments.
    tool_blocks: std::collections::BTreeMap<u64, String>,
    usage: Option<Usage>,
    finished: bool,
}

impl AnthropicStream {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            started: false,
            id: String::new(),
            tool_blocks: Default::default(),
            usage: None,
            finished: false,
        }
    }

    pub fn push(&mut self, value: &Value) -> Vec<crate::protocol::StreamEvent> {
        use crate::protocol::StreamEvent;
        let mut events = Vec::new();
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !self.started && kind == "message_start" {
            self.started = true;
            self.id = value
                .pointer("/message/id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let model = value
                .pointer("/message/model")
                .and_then(Value::as_str)
                .unwrap_or(&self.model)
                .to_string();
            self.usage = parse_usage(value.pointer("/message/usage"));
            events.push(StreamEvent::start(self.id.clone(), None, model));
            return events;
        }
        match kind {
            "content_block_start" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = value.get("content_block").cloned().unwrap_or(Value::Null);
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        self.tool_blocks.insert(index, id.clone());
                        events.push(StreamEvent::ToolCallStart {
                            id,
                            name,
                            index: Some(index as u32),
                        });
                    }
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                events.push(StreamEvent::text_delta(text));
                            }
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let delta = value.get("delta").cloned().unwrap_or(Value::Null);
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            events.push(StreamEvent::text_delta(text));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                            events.push(StreamEvent::reasoning_delta(text));
                        }
                    }
                    Some("input_json_delta") => {
                        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                        if let Some(id) = self.tool_blocks.get(&index) {
                            if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            {
                                events.push(StreamEvent::ToolCallArgsDelta {
                                    id: id.clone(),
                                    delta: partial.to_string(),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(usage) = parse_usage(value.get("usage")) {
                    self.merge_usage(usage);
                }
                let stop = value
                    .pointer("/delta/stop_reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !stop.is_empty() {
                    // Anthropic reports output tokens here, after the text;
                    // emit usage first so clients see it before the finish.
                    if let Some(usage) = self.usage.take() {
                        events.push(StreamEvent::Usage { usage });
                    }
                    events.push(StreamEvent::Finish {
                        reason: FinishReason::from_upstream(stop),
                    });
                    self.finished = true;
                }
            }
            "message_stop" => {
                if !self.finished {
                    if let Some(usage) = self.usage.take() {
                        events.push(StreamEvent::Usage { usage });
                    }
                    events.push(StreamEvent::Finish {
                        reason: FinishReason::Stop,
                    });
                    self.finished = true;
                }
            }
            "error" => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("QwenWork stream error");
                events.push(StreamEvent::Error {
                    error: crate::protocol::StreamError::new(
                        crate::error::ErrorKind::UpstreamServer,
                        message,
                    ),
                });
                self.finished = true;
            }
            _ => {}
        }
        events
    }

    /// Emit the trailing events when the upstream closed without a stop
    /// reason: usage (if any) followed by a finish.
    pub fn finish(&mut self) -> Vec<crate::protocol::StreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        if let Some(usage) = self.usage.take() {
            events.push(crate::protocol::StreamEvent::Usage { usage });
        }
        events.push(crate::protocol::StreamEvent::Finish {
            reason: FinishReason::Unknown,
        });
        events
    }

    fn merge_usage(&mut self, delta: Usage) {
        let usage = self.usage.get_or_insert(delta);
        if delta.input_tokens > 0 {
            usage.input_tokens = delta.input_tokens;
        }
        if delta.output_tokens > 0 {
            usage.output_tokens = delta.output_tokens;
        }
        if delta.cached_input_tokens.is_some() {
            usage.cached_input_tokens = delta.cached_input_tokens;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::StreamEvent;
    use serde_json::json;

    fn request() -> ChatRequest {
        ChatRequest::new(
            "qwen4-max",
            vec![ChatMessage::system("be brief"), ChatMessage::user("hi")],
        )
    }

    #[test]
    fn the_system_turn_becomes_a_top_level_string() {
        let body = build_body(&request(), false).expect("body");
        assert_eq!(body["system"], json!("be brief"));
        assert_eq!(body["messages"][0]["role"], json!("user"));
        assert_eq!(body["max_tokens"], json!(4096));
    }

    #[test]
    fn a_text_response_maps_with_usage() {
        let value = json!({
            "id": "msg_1",
            "model": "qwen4-max",
            "stop_reason": "end_turn",
            "content": [
                {"type": "thinking", "thinking": "hmm"},
                {"type": "text", "text": "ok"}
            ],
            "usage": {"input_tokens": 5, "output_tokens": 2}
        });
        let response = parse_response("id".into(), "qwen4-max", &value).expect("response");
        assert_eq!(response.message.content.len(), 2);
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert_eq!(response.usage.expect("usage").input_tokens, 5);
    }

    #[test]
    fn a_streamed_message_yields_deltas_and_finish() {
        let mut stream = AnthropicStream::new("qwen4-max");
        let events: Vec<StreamEvent> = [
            json!({"type":"message_start","message":{"id":"msg_1","model":"qwen4-max","usage":{"input_tokens":3}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ]
        .iter()
        .flat_map(|value| stream.push(value))
        .collect();
        assert!(matches!(events[0], StreamEvent::Start { .. }));
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta { .. })));
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::Finish { .. })));
    }
}
