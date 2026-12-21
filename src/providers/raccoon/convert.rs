//! Internal protocol <-> Raccoon `/chat/completions` conversion.
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/client.py`
//! (`prepare_body`) and the upstream contract captured 2026-12-05. The upstream
//! speaks standard OpenAI chat completions in both directions, so this adapter
//! is a faithful projection: text, tool calls, tool results and the usual
//! sampling knobs.
//!
//! Deliberate omissions:
//! * assistant `reasoning_content` is observed on responses and never sent back
//!   as an input field;
//! * the model id is sent verbatim; the model echo is validated in the stream
//!   translator because the upstream silently falls back to a default model.
//!
//! Thinking control (measured 2026-12-07 against the live upstream): every
//! `reasoning_effort` tier (`off`/`minimal`/`low`/`medium`/`high`/`max`/`xhigh`)
//! answers 200, so the caller's tier is forwarded verbatim instead of being
//! pinned to a single value. These catalogue models stay thinking-capable
//! (`can_disable: false`), so an `enable_thinking: false` hint maps to `off`
//! rather than a fabricated `thinking.disabled` the model would ignore.

use serde_json::{json, Map, Value};

use crate::error::GatewayError;
use crate::protocol::{
    ChatMessage, ChatRequest, ChatResponse, ContentBlock, FinishReason, MessageRole, ToolCall,
    ToolChoice, Usage,
};
use crate::providers::{is_image_media, openai_content};

#[cfg_attr(not(test), allow(dead_code))]
pub fn build_body(request: &ChatRequest, stream: bool) -> Result<Value, GatewayError> {
    build_body_with(request, stream, 0)
}

/// Output floor: the upstream trims a thinking model's answer to almost
/// nothing when `max_tokens` is small (a code-agent turn asks for 256 and gets
/// a truncated plan). Raising a *caller-supplied* ceiling to this floor is what
/// the reference implementation does (`min_output_tokens`, default 2048); an
/// absent ceiling is left absent so the model keeps its own default.
pub const MIN_OUTPUT_TOKENS: u64 = 2048;

/// Same as [`build_body`] but raises a too-small `max_tokens` to `floor`
/// (0 = no floor). Used by the provider with [`MIN_OUTPUT_TOKENS`].
pub fn build_body_with(
    request: &ChatRequest,
    stream: bool,
    floor: u64,
) -> Result<Value, GatewayError> {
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
        body.insert("max_tokens".into(), json!(max_tokens.max(floor)));
    }
    // Every catalogue model is thinking-capable (`can_disable: false`) and the
    // upstream ignores a caller temperature on the thinking path — sending one
    // is at best noise and at worst a 400 on a strict model variant. Strip it
    // whenever a thinking hint is present (the reference implementation strips
    // it unconditionally; here an explicit non-thinking request keeps it).
    let thinking = request.reasoning_effort.is_some() || request.enable_thinking.is_some();
    if !thinking {
        if let Some(temperature) = request.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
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

/// Spellings a caller may use to mean "do not think". All of them collapse to
/// the upstream `off` tier. Measured 2026-12-07: `off` answers 200, but these
/// catalogue models are `can_disable: false`, so reasoning can still occur —
/// the intent is forwarded rather than turned into a fabricated 400.
const THINKING_OFF_SPELLINGS: [&str; 5] = ["off", "none", "disabled", "false", "0"];

/// Forward the caller's thinking hint as the upstream `reasoning_effort` field.
///
/// The upstream accepts every tier and keeps thinking on regardless (the
/// catalogue marks these models `can_disable: false`), so the tier is passed
/// through verbatim — pinning it to one value would silently downgrade a caller
/// that asked for `max`. An absent hint is omitted so the model keeps its own
/// default.
fn apply_thinking(body: &mut Map<String, Value>, request: &ChatRequest) {
    let effort = request
        .reasoning_effort
        .as_deref()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    if let Some(effort) = effort {
        let effort = if THINKING_OFF_SPELLINGS.contains(&effort.as_str()) {
            "off".to_string()
        } else {
            effort
        };
        body.insert("reasoning_effort".into(), json!(effort));
        return;
    }
    match request.enable_thinking {
        Some(false) => {
            body.insert("reasoning_effort".into(), json!("off"));
        }
        Some(true) => {
            body.insert("reasoning_effort".into(), json!("high"));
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
                        crate::error::ErrorKind::Unsupported,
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
                let content = openai_content("Raccoon", &message.content)?;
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
            GatewayError::new(
                crate::error::ErrorKind::UpstreamServer,
                "Raccoon response has no choices",
            )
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
    use crate::protocol::{ChatMessage, ToolDefinition};

    #[test]
    fn a_request_maps_onto_the_openai_body() {
        let mut request = ChatRequest::new(
            "sn-glm-5-3",
            vec![ChatMessage::system("be brief"), ChatMessage::user("hi")],
        );
        request.max_output_tokens = Some(32);
        request.temperature = Some(0.2);
        request.tools = vec![ToolDefinition::new(
            "get_weather",
            json!({"type": "object"}),
        )];
        request.tool_choice = Some(ToolChoice::Auto);

        let body = build_body(&request, true).expect("body");
        assert_eq!(body["model"], "sn-glm-5-3");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["max_tokens"], 32);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["tools"][0]["function"]["name"], "get_weather");
        assert_eq!(body["tool_choice"], "auto");
    }

    #[test]
    fn a_tiny_max_tokens_is_raised_to_the_floor() {
        let mut request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        request.max_output_tokens = Some(256);
        let body = build_body_with(&request, true, MIN_OUTPUT_TOKENS).expect("body");
        assert_eq!(body["max_tokens"], 2048);
        // A large caller value is kept verbatim.
        request.max_output_tokens = Some(64_000);
        let body = build_body_with(&request, true, MIN_OUTPUT_TOKENS).expect("body");
        assert_eq!(body["max_tokens"], 64_000);
        // Absent ceiling stays absent.
        let request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        let body = build_body_with(&request, true, MIN_OUTPUT_TOKENS).expect("body");
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn temperature_is_stripped_when_thinking_is_requested() {
        let mut request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        request.temperature = Some(0.3);
        request.reasoning_effort = Some("high".into());
        let body = build_body(&request, true).expect("body");
        assert!(body.get("temperature").is_none());
        // A plain request keeps it.
        let mut request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        request.temperature = Some(0.3);
        let body = build_body(&request, true).expect("body");
        assert_eq!(body["temperature"], 0.3);
    }

    #[test]
    fn a_non_streaming_body_omits_stream_options() {
        let request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        let body = build_body(&request, false).expect("body");
        assert_eq!(body["stream"], false);
        assert!(body.get("stream_options").is_none());
    }

    #[test]
    fn a_response_carries_reasoning_text_and_tool_calls() {
        let response = parse_response(
            "id-1".into(),
            "m",
            &json!({
                "model": "sn-glm-5-3",
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "content": "checking",
                        "reasoning_content": "think",
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"city\":\"Beijing\"}"}
                        }]
                    }
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14,
                          "completion_tokens_details": {"reasoning_tokens": 2}}
            }),
        )
        .expect("parse");
        assert_eq!(response.message.content.len(), 3);
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.usage.expect("usage").reasoning_tokens, Some(2));
    }

    #[test]
    fn a_tier_is_forwarded_verbatim() {
        let mut request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        request.reasoning_effort = Some("xhigh".into());
        let body = build_body(&request, false).expect("body");
        assert_eq!(body["reasoning_effort"], "xhigh");
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn off_spellings_collapse_to_the_off_tier() {
        for spelling in ["off", "none", "false", "0", " disabled "] {
            let mut request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
            request.reasoning_effort = Some(spelling.into());
            let body = build_body(&request, false).expect("body");
            assert_eq!(body["reasoning_effort"], "off", "spelling={spelling}");
        }
    }

    #[test]
    fn an_enable_hint_maps_to_a_tier() {
        let mut request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        request.enable_thinking = Some(true);
        let body = build_body(&request, false).expect("body");
        assert_eq!(body["reasoning_effort"], "high");

        let mut request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        request.enable_thinking = Some(false);
        let body = build_body(&request, false).expect("body");
        assert_eq!(body["reasoning_effort"], "off");
    }

    #[test]
    fn an_absent_hint_leaves_the_field_out() {
        let request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        let body = build_body(&request, false).expect("body");
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn a_response_without_choices_is_an_upstream_error() {
        let error = parse_response("id".into(), "m", &json!({"choices": []})).expect_err("empty");
        assert_eq!(error.kind, crate::error::ErrorKind::UpstreamServer);
    }
}
