//! Internal protocol <-> Lingxi `/chat/completions` (OpenAI format) conversion.
//!
//! Lingxi's inference wire is plain OpenAI chat completions in both directions,
//! so this adapter is a faithful projection: text, tool calls, tool results,
//! reasoning (observed on responses, never echoed back) and the usual sampling
//! knobs.
//!
//! Thinking control (measured 2026-12-06): the upstream reads the flat
//! `reasoning_effort` (`low`/`high`/`max`) and **refuses to turn thinking off**
//! ("该模型始终思考，不支持关闭思考"). A tier is forwarded; an off spelling is
//! omitted instead of being sent as `thinking.disabled` (which would 400).
//!
//! Other deliberate omissions:
//! * assistant `reasoning_content` is observed and never sent back as input;
//! * `auto-*` routing modes are forwarded verbatim as `model` (the server
//!   resolves them).

use serde_json::{json, Map, Value};

use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{
    ChatMessage, ChatRequest, ChatResponse, ContentBlock, FinishReason, MessageRole, ToolCall,
    ToolChoice, Usage,
};
use crate::providers::{is_image_media, openai_content};

pub fn build_body(request: &ChatRequest, stream: bool) -> Result<Value, GatewayError> {
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert(
        "messages".into(),
        Value::Array(messages_to_upstream(&request.messages)?),
    );
    body.insert("stream".into(), json!(stream));
    if stream {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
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
    // Measured 2026-12-06: Lingxi rejects an "off" request outright —
    // `400 该模型始终思考，不支持关闭思考；请使用 low、high 或 max`. So an off
    // intent is *omitted* (the model then uses its own default) rather than sent
    // as `thinking.disabled`, which would turn an otherwise valid call into 400.
    if let Some(effort) = effort {
        if !THINKING_OFF_SPELLINGS.contains(&effort.as_str()) {
            body.insert("reasoning_effort".into(), json!(effort));
            body.insert("enable_thinking".into(), json!(true));
        }
        return;
    }
    if request.enable_thinking == Some(true) {
        body.insert("enable_thinking".into(), json!(true));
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
                let calls: Vec<&ToolCall> = message.tool_calls().collect();
                let mut object = Map::new();
                object.insert("role".into(), json!("assistant"));
                if let Some(name) = &message.name {
                    object.insert("name".into(), json!(name));
                }
                object.insert("content".into(), json!(text));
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
                let content = openai_content("Lingxi", &message.content)?;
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

pub fn parse_response(
    id: String,
    model: &str,
    value: &Value,
) -> Result<ChatResponse, GatewayError> {
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| {
            GatewayError::new(ErrorKind::UpstreamServer, "Lingxi response has no choices")
        })?;
    let message = choice.get("message").cloned().unwrap_or(Value::Null);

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
    use crate::protocol::{ChatMessage, ContentBlock};
    use serde_json::json;

    fn request() -> ChatRequest {
        ChatRequest::new(
            "ydy-glm-5.4",
            vec![ChatMessage::new(
                MessageRole::User,
                vec![ContentBlock::text("hello")],
            )],
        )
    }

    #[test]
    fn the_body_is_openai_shaped() {
        let body = build_body(&request(), false).expect("body");
        assert_eq!(body["model"], "ydy-glm-5.4");
        assert_eq!(body["stream"], false);
        assert_eq!(body["messages"][0]["role"], "user");
    }

    #[test]
    fn a_streaming_body_requests_usage() {
        let body = build_body(&request(), true).expect("body");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn a_completion_parses_reasoning_content_and_usage() {
        let value = json!({
            "id": "cmpl-1", "model": "ydy-glm-5.4",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "ok",
                                     "reasoning_content": "thinking"}}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 3,
                      "completion_tokens_details": {"reasoning_tokens": 2}}
        });
        let response = parse_response("cmpl-1".into(), "ydy-glm-5.4", &value).expect("response");
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert_eq!(response.usage.as_ref().unwrap().reasoning_tokens, Some(2));
        let has_reasoning = response
            .message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Reasoning { .. }));
        assert!(has_reasoning);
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
    fn an_off_effort_is_omitted_not_refused() {
        // Lingxi answers 400 for any "turn thinking off" request, so an off
        // intent must send neither field (the model keeps its default).
        for off in ["off", "none", "disabled", "false", "0"] {
            let mut request = thinking_req();
            request.reasoning_effort = Some(off.into());
            let body = build_body(&request, false).expect("body");
            assert!(body.get("thinking").is_none(), "effort={off}");
            assert!(body.get("enable_thinking").is_none(), "effort={off}");
            assert!(body.get("reasoning_effort").is_none(), "effort={off}");
        }
    }

    #[test]
    fn enable_thinking_false_is_also_omitted() {
        let mut request = thinking_req();
        request.enable_thinking = Some(false);
        let body = build_body(&request, false).expect("body");
        assert!(body.get("thinking").is_none());
        assert!(body.get("enable_thinking").is_none());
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
