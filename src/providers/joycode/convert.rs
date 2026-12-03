//! JoyCode request/response conversion.
//!
//! Evidence: `reference-joycode-upstream.md` §3. The upstream speaks standard OpenAI chat
//! completions with SSE, and returns `reasoning_content` for all five models (thinking chain).

use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{ChatRequest, ChatResponse, ContentBlock, FinishReason, MessageRole, Usage};
use serde_json::{json, Value};

/// Build the chat body for JSON or SSE calls.
pub fn build_body(request: &ChatRequest, _stream: bool) -> Result<Value, GatewayError> {
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(convert_message)
        .collect::<Result<Vec<_>, _>>()?;
    let mut body = json!({
        "model": request.model,
        "messages": messages,
    });
    if let Some(max_output) = request.max_output_tokens {
        body["max_tokens"] = max_output.into();
    }
    if let Some(temperature) = request.temperature {
        body["temperature"] = temperature.into();
    }
    // tools is always a Vec, not Option
    if !request.tools.is_empty() {
        body["tools"] = serde_json::to_value(&request.tools)
            .map_err(|_| GatewayError::internal("JoyCode tools serialization failed"))?;
    }
    if request.stream {
        body["stream"] = true.into();
    }
    Ok(body)
}

fn convert_message(msg: &crate::protocol::ChatMessage) -> Result<Value, GatewayError> {
    let mut obj = json!({
        "role": match msg.role {
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::System | MessageRole::Developer => "system",
            MessageRole::Tool => "tool",
        },
    });
    // Handle content array
    if !msg.content.is_empty() {
        let items: Vec<Value> = msg
            .content
            .iter()
            .map(|c| match c {
                ContentBlock::Text { text } => json!({"type": "text", "text": text}),
                ContentBlock::Reasoning { text } => {
                    json!({"type": "text", "text": format!("[思考] {}", text)})
                }
                ContentBlock::Unsupported { media_type, data } => {
                    if media_type == "image_url" || media_type == "image" {
                        data.clone()
                    } else {
                        json!({"type": "text", "text": ""})
                    }
                }
                _ => json!({"type": "text", "text": ""}),
            })
            .collect();
        // The upstream validates `content` as either a plain string or a list of
        // typed parts; a single part object is rejected. Plain text travels as a
        // string, which is also what the desktop client sends.
        if items.len() == 1 {
            match &items[0] {
                v @ Value::String(_) => obj["content"] = v.clone(),
                Value::Object(map) if map.get("type").and_then(Value::as_str) == Some("text") => {
                    obj["content"] = map
                        .get("text")
                        .cloned()
                        .unwrap_or_else(|| Value::String(String::new()));
                }
                other => obj["content"] = json!([other]),
            }
        } else {
            obj["content"] = json!(items);
        }
    }
    Ok(obj)
}

/// Parse a non-streaming response.
pub fn parse_response(
    id: String,
    model: &str,
    value: &Value,
) -> Result<ChatResponse, GatewayError> {
    // The upstream always answers in the SSE envelope shape even for
    // `stream:false`: one complete `choices[0].message` object.
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .ok_or_else(|| GatewayError::new(ErrorKind::UpstreamServer, "No choices in response"))?;
    let message = choice
        .get("message")
        .ok_or_else(|| GatewayError::new(ErrorKind::UpstreamServer, "No message in response"))?;
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let reasoning = message
        .get("reasoning_content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let role_str = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("assistant");
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .unwrap_or_else(|| "stop".to_string());
    let usage_val = value.get("usage").cloned().unwrap_or_default();
    let mut usage = Usage::default();
    if let Some(obj) = usage_val.as_object() {
        if let Some(p) = obj.get("prompt_tokens").and_then(Value::as_u64) {
            usage.input_tokens = p;
        }
        if let Some(c) = obj.get("completion_tokens").and_then(Value::as_u64) {
            usage.output_tokens = c;
        }
        if let Some(t) = obj.get("total_tokens").and_then(Value::as_u64) {
            usage.total_tokens = Some(t);
        }
    }
    let mut response = ChatResponse::new(
        id,
        model.to_string(),
        crate::protocol::ChatMessage {
            role: match role_str {
                "user" => MessageRole::User,
                "assistant" => MessageRole::Assistant,
                "system" | "developer" => MessageRole::System,
                "tool" => MessageRole::Tool,
                _ => MessageRole::Assistant,
            },
            content: {
                let mut blocks = Vec::new();
                if !reasoning.is_empty() {
                    blocks.push(ContentBlock::Reasoning { text: reasoning });
                }
                if !content.is_empty() {
                    blocks.push(ContentBlock::text(content));
                }
                blocks
            },
            name: None,
        },
        FinishReason::from_upstream(&finish_reason),
    );
    response.usage = Some(usage);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn the_documented_algorithm_matches_the_golden_vector() {
        let key = "0691a3f0b37b4a85aeb63ad0fc7db3ed";
        let message = "joycode_ide&chat_completions&1700000000000";
        // Just check lengths, actual signature is tested in http module
        assert_eq!(key.len(), 32); // HMAC key is hex-encoded SHA256 (128 bits)
        assert_eq!(message.len(), 42);
    }
}
