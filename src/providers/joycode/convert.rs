//! JoyCode request/response conversion.
//!
//! Verified 2026-12-03: the upstream speaks OpenAI chat completions in both
//! directions — text, tool calls (`finish_reason:"tool_calls"`), tool results
//! and the usual sampling knobs map 1:1. Responses always arrive in the SSE
//! envelope shape, including for `stream:false`: a single complete
//! `choices[0].message` object. All models also return `reasoning_content`.
//!
//! Deliberate omissions:
//! * no `stream_options` — the upstream already emits a trailing usage frame;
//! * a caller's explicit thinking intent is forwarded (see `apply_thinking`).
//!
//! Assistant `reasoning_content` is replayed when the client kept it. JoyCode's
//! thinking models reject a follow-up turn whose assistant history dropped the
//! prior reasoning ("The reasoning_content in the thinking mode must be passed
//! back to the API", observed 2026-12-04), so the field is part of the request
//! contract rather than a response-only artifact.

use serde_json::{json, Map, Value};

use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{
    ChatMessage, ChatRequest, ChatResponse, ContentBlock, FinishReason, MessageRole, ToolCall,
    ToolChoice, Usage,
};
use crate::providers::{is_image_media, openai_content};

/// Build the chat body for JSON or SSE calls.
pub fn build_body(request: &ChatRequest, stream: bool) -> Result<Value, GatewayError> {
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert(
        "messages".into(),
        Value::Array(messages_to_upstream(&request.messages)?),
    );
    body.insert("stream".into(), json!(stream));
    if !request.tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools_to_upstream(request)));
    }
    if let Some(choice) = &request.tool_choice {
        body.insert("tool_choice".into(), tool_choice_to_upstream(choice));
    }
    if let Some(max_tokens) = request.max_output_tokens {
        body.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = request.top_p {
        body.insert("top_p".into(), json!(top_p));
    }
    if !request.stop.is_empty() {
        body.insert("stop".into(), json!(request.stop));
    }
    apply_thinking(&mut body, request);
    Ok(Value::Object(body))
}
/// Spellings a caller may use to mean "do not think".
const THINKING_OFF_SPELLINGS: [&str; 5] = ["off", "none", "disabled", "false", "0"];

fn apply_thinking(body: &mut Map<String, Value>, request: &ChatRequest) {
    let effort = request
        .reasoning_effort
        .as_deref()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    if let Some(effort) = effort {
        if THINKING_OFF_SPELLINGS.contains(&effort.as_str()) {
            body.insert("thinking".into(), json!({"type": "disabled"}));
            body.insert("enable_thinking".into(), json!(false));
        } else {
            body.insert("reasoning_effort".into(), json!(effort));
            body.insert("enable_thinking".into(), json!(true));
        }
        return;
    }
    match request.enable_thinking {
        Some(false) => {
            body.insert("thinking".into(), json!({"type": "disabled"}));
            body.insert("enable_thinking".into(), json!(false));
        }
        Some(true) => {
            body.insert("enable_thinking".into(), json!(true));
        }
        None => {}
    }
}

fn messages_to_upstream(messages: &[ChatMessage]) -> Result<Vec<Value>, GatewayError> {
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        match message.role {
            MessageRole::Tool => {
                let results: Vec<_> = message.tool_results().collect();
                if results.is_empty() {
                    return Err(GatewayError::bad_request(
                        "a `tool` message must carry a tool result",
                    ));
                }
                if message.content.iter().any(|block| {
                    matches!(
                        block,
                        ContentBlock::Unsupported { media_type, .. } if is_image_media(media_type)
                    )
                }) {
                    return Err(GatewayError::new(
                        ErrorKind::Unsupported,
                        "a `tool` message cannot carry image content",
                    ));
                }
                for result in results {
                    out.push(json!({
                        "role": "tool",
                        "tool_call_id": result.tool_call_id,
                        "content": result.content,
                    }));
                }
            }
            MessageRole::Assistant => {
                let text: String = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let reasoning: String = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Reasoning { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let calls: Vec<&ToolCall> = message.tool_calls().collect();
                let mut object = Map::new();
                object.insert("role".into(), json!("assistant"));
                if let Some(name) = &message.name {
                    object.insert("name".into(), json!(name));
                }
                object.insert("content".into(), json!(text));
                if !reasoning.is_empty() {
                    object.insert("reasoning_content".into(), json!(reasoning));
                }
                if !calls.is_empty() {
                    let calls: Vec<Value> = calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": {"name": call.name, "arguments": call.arguments},
                            })
                        })
                        .collect();
                    object.insert("tool_calls".into(), Value::Array(calls));
                }
                out.push(Value::Object(object));
            }
            role => {
                let content = openai_content("JoyCode", &message.content)?;
                let mut object = Map::new();
                object.insert("role".into(), json!(role_name(role)));
                if let Some(name) = &message.name {
                    object.insert("name".into(), json!(name));
                }
                object.insert("content".into(), content);
                out.push(Value::Object(object));
            }
        }
    }
    Ok(out)
}

fn role_name(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Developer => "developer",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}

fn tools_to_upstream(request: &ChatRequest) -> Vec<Value> {
    request
        .tools
        .iter()
        .map(|tool| {
            let mut function = Map::new();
            function.insert("name".into(), json!(tool.name));
            if let Some(description) = &tool.description {
                function.insert("description".into(), json!(description));
            }
            if let Some(parameters) = &tool.parameters {
                function.insert("parameters".into(), parameters.clone());
            }
            json!({"type": "function", "function": Value::Object(function)})
        })
        .collect()
}

fn tool_choice_to_upstream(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Tool(name) => json!({"type": "function", "function": {"name": name}}),
    }
}

/// Parse a complete (non-streaming) response.
pub fn parse_response(
    id: String,
    model: &str,
    value: &Value,
) -> Result<ChatResponse, GatewayError> {
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| GatewayError::new(ErrorKind::UpstreamServer, "No choices in response"))?;
    let message = choice
        .get("message")
        .ok_or_else(|| GatewayError::new(ErrorKind::UpstreamServer, "No message in response"))?;

    let mut content = Vec::new();
    if let Some(reasoning) = message.get("reasoning_content").and_then(Value::as_str) {
        if !reasoning.is_empty() {
            content.push(ContentBlock::reasoning(reasoning));
        }
    }
    if let Some(text) = message.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            content.push(ContentBlock::text(text));
        }
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
            let function = call.get("function").cloned().unwrap_or(Value::Null);
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let arguments = function
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or_default();
            content.push(ContentBlock::ToolCall(ToolCall::new(
                id,
                name,
                arguments.to_string(),
            )));
        }
    }

    let finish = FinishReason::from_upstream(
        choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let usage = value.get("usage").map(parse_usage);
    let model_name = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(model)
        .to_string();

    Ok(ChatResponse {
        id,
        request_id: None,
        model: model_name,
        message: ChatMessage::new(MessageRole::Assistant, content),
        finish_reason: finish,
        usage,
        real_model: None,
        created_at: chrono::Utc::now(),
    })
}

pub fn parse_usage(value: &Value) -> Usage {
    let input = value
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let output = value
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    Usage {
        input_tokens: input,
        output_tokens: output,
        reasoning_tokens: value
            .get("completion_tokens_details")
            .and_then(|details| details.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        cached_input_tokens: value
            .get("prompt_tokens_details")
            .and_then(|details| details.get("cached_tokens"))
            .and_then(Value::as_u64),
        total_tokens: value.get("total_tokens").and_then(Value::as_u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_completed_envelope_parses_the_first_choice_message() {
        let value = json!({
            "id": "chatcmpl-x",
            "choices": [{
                "finish_reason": "stop",
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "pong",
                    "reasoning_content": "thinking"
                }
            }],
            "usage": {"prompt_tokens": 17, "completion_tokens": 14, "total_tokens": 31}
        });
        let response = parse_response("chatcmpl-x".into(), "GLM-5.3-agent", &value).expect("parse");
        assert_eq!(response.usage.as_ref().map(|u| u.output_tokens), Some(14));
        assert!(response
            .message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Text { text } if text == "pong")));
    }

    #[test]
    fn tool_calls_are_kept_verbatim() {
        let value = json!({
            "id": "chatcmpl-x",
            "choices": [{
                "finish_reason": "tool_calls",
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": "{\"city\": \"Beijing\"}"}
                    }]
                }
            }]
        });
        let response = parse_response("chatcmpl-x".into(), "GLM-5.3-agent", &value).expect("parse");
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        let calls: Vec<_> = response.message.tool_calls().collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].name, "get_weather");
        assert_eq!(calls[0].arguments, "{\"city\": \"Beijing\"}");
    }

    #[test]
    fn assistant_reasoning_is_replayed_in_thinking_mode() {
        let request = ChatRequest::new(
            "DeepSeek-V4.1-Flash-1017-agent",
            vec![ChatMessage::new(
                MessageRole::Assistant,
                vec![
                    ContentBlock::reasoning("checked the file"),
                    ContentBlock::text("done"),
                ],
            )],
        );
        let body = build_body(&request, true).expect("body");
        assert_eq!(body["messages"][0]["reasoning_content"], "checked the file");
        assert_eq!(body["messages"][0]["content"], "done");
    }

    #[test]
    fn a_tool_call_turn_keeps_its_reasoning() {
        let mut message = ChatMessage::new(
            MessageRole::Assistant,
            vec![ContentBlock::reasoning("need the weather")],
        );
        message.content.push(ContentBlock::ToolCall(ToolCall::new(
            "call_1", "weather", "{}",
        )));
        let request = ChatRequest::new("DeepSeek-V4.1-Flash-1017-agent", vec![message]);
        let body = build_body(&request, true).expect("body");
        assert_eq!(body["messages"][0]["reasoning_content"], "need the weather");
        assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "call_1");
    }

    #[test]
    fn a_tool_result_round_trips_as_a_tool_message() {
        let request = ChatRequest::new(
            "GLM-5.3-agent",
            vec![ChatMessage::new(
                MessageRole::Tool,
                vec![ContentBlock::ToolResult(crate::protocol::ToolResult::new(
                    "call_1", "42",
                ))],
            )],
        );
        let body = build_body(&request, false).expect("body");
        let message = &body["messages"][0];
        assert_eq!(message["role"], "tool");
        assert_eq!(message["tool_call_id"], "call_1");
        assert_eq!(message["content"], "42");
    }

    fn thinking_req() -> ChatRequest {
        ChatRequest::new(
            "m",
            vec![ChatMessage::new(
                MessageRole::User,
                vec![ContentBlock::text("hi")],
            )],
        )
    }

    #[test]
    fn an_off_effort_maps_to_the_disabled_pair() {
        let mut request = thinking_req();
        request.reasoning_effort = Some("none".into());
        let body = build_body(&request, false).expect("body");
        assert_eq!(body["thinking"]["type"], "disabled");
        assert_eq!(body["enable_thinking"], false);
    }

    #[test]
    fn a_tier_is_forwarded_and_enables_thinking() {
        let mut request = thinking_req();
        request.reasoning_effort = Some("High".into());
        let body = build_body(&request, false).expect("body");
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["enable_thinking"], true);
    }

    #[test]
    fn silence_injects_nothing() {
        let body = build_body(&thinking_req(), false).expect("body");
        assert!(body.get("thinking").is_none());
        assert!(body.get("enable_thinking").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }
}
