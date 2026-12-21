//! Internal protocol → Comate autowork request bodies, and back.
//!
//! Comate's wire is an agent protocol, not OpenAI: one `query` string per turn,
//! conversation/task ids, an `agentInfo`, and a `toolUseResults` array. There is
//! no `tools` field, so caller tools are projected through [`super::tools`]:
//! the manifest rides at the head of `query`, and any tool result from the
//! previous round is rendered back into the same text (Ask turns are
//! stateless from our side — we always start a fresh conversation).
//!
//! Response translation lives in [`super::events`]; this module only builds
//! request JSON and renders message history.

use serde_json::{json, Map, Value};

use crate::error::GatewayError;
use crate::protocol::{ChatMessage, ChatRequest, ContentBlock, MessageRole};

use super::region;
use super::tools;

/// Build the `execute` body for one Ask turn. `query` is the full rendered
/// conversation (history is folded in, because a fresh conversation has none).
pub fn build_execute_body(
    request: &ChatRequest,
    model_key: &str,
    conversation_id: i64,
    task_id: i64,
    license: &str,
) -> Result<(Value, tools::ToolAliases), GatewayError> {
    // Colliding tool names are renamed for the upstream prompt (measured: the
    // model hijacks its built-in tool when the declared name matches) and
    // mapped back after parsing.
    let aliases = tools::ToolAliases::plan(&request.tools);
    let manifest = tools::build_manifest_with(&request.tools, &aliases);
    let query = render_query(&request.messages, manifest.as_deref(), &aliases)?;
    let mut body = Map::new();
    body.insert("username".into(), json!(license));
    body.insert("ide".into(), json!(region::IDE));
    body.insert("ideVersion".into(), json!(region::IDE_VERSION));
    body.insert("pluginVersion".into(), json!(region::PLUGIN_VERSION));
    body.insert("taskId".into(), json!(task_id));
    body.insert("conversationId".into(), json!(conversation_id));
    body.insert("agentId".into(), json!(region::ASK_AGENT_ID));
    body.insert(
        "uploadBaseInfo".into(),
        json!({
            "ideType": region::IDE,
            "ideName": region::IDE,
            "ideVersion": region::IDE_VERSION,
            "pluginVersion": region::PLUGIN_VERSION,
            "username": license,
            "license": license,
            "triggerSource": "Ask",
        }),
    );
    body.insert("modelKey".into(), json!(model_key));
    body.insert("query".into(), json!(query));
    // Required by the Ask endpoint: without these the server treats the call
    // as a tool-result continuation and answers "message came through empty".
    body.insert("isUserQuery".into(), json!(true));
    body.insert("contexts".into(), json!([]));
    body.insert("needCompression".into(), json!(false));
    body.insert("toolUseResults".into(), json!([]));
    body.insert("sysInfo".into(), json!({"os": "Windows 11"}));
    Ok((Value::Object(body), aliases))
}

/// Render `messages[]` into the single `query` string: optional manifest, then
/// a plain transcript. Tool results are labelled with their call id so a
/// follow-up turn can connect them to the previous assistant text.
pub fn render_query(
    messages: &[ChatMessage],
    manifest: Option<&str>,
    aliases: &tools::ToolAliases,
) -> Result<String, GatewayError> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(manifest) = manifest {
        parts.push(manifest.to_string());
    }
    for message in messages {
        let label = match message.role {
            MessageRole::System | MessageRole::Developer => "System",
            MessageRole::User => "User",
            MessageRole::Assistant => "Assistant",
            MessageRole::Tool => "Tool result",
        };
        let mut body = String::new();
        for block in &message.content {
            match block {
                ContentBlock::Text { text } => body.push_str(text),
                ContentBlock::Reasoning { .. } => {} // client-side artifact
                ContentBlock::ToolCall(call) => {
                    body.push_str(&format!(
                        "\n[assistant called {} with {}]",
                        call.name, call.arguments
                    ));
                }
                ContentBlock::ToolResult(result) => {
                    body.push_str(&format!(
                        "\n[result of {}]\n{}",
                        result.tool_call_id, result.content
                    ));
                }
                ContentBlock::Unsupported { .. } => {
                    return Err(GatewayError::unsupported(
                        "Comate Ask mode only accepts text content",
                    ));
                }
            }
        }
        let body = aliases.rewrite(body.trim());
        if body.is_empty() {
            continue;
        }
        parts.push(format!("{label}: {body}"));
    }
    if parts.len() == manifest.iter().count() {
        return Err(GatewayError::bad_request("Comate request has no content"));
    }
    Ok(parts.join("\n\n"))
}

/// Fetch the last user text (used by tests and debugging only).
#[cfg(test)]
pub fn last_user_text(messages: &[ChatMessage]) -> String {
    for message in messages.iter().rev() {
        if message.role == MessageRole::User {
            return message.text_content();
        }
    }
    String::new()
}

/// Parse `{"content":{"type":"ANSWER","detail":{"delta":…}}}` and friends.
/// Returns `None` for frames this adapter ignores.
pub fn answer_delta(value: &Value) -> Option<String> {
    let content = value.get("content")?;
    if content.get("type").and_then(Value::as_str)? != "ANSWER" {
        return None;
    }
    content
        .pointer("/detail/delta")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ChatMessage, ToolDefinition};
    use serde_json::json;

    fn request_with_tools() -> ChatRequest {
        let mut request = ChatRequest::new(
            "deepseek-v4-pro_x",
            vec![
                ChatMessage::system("be brief"),
                ChatMessage::user("What is the weather in Beijing?"),
            ],
        );
        request.tools = vec![ToolDefinition::new(
            "get_weather",
            json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        )];
        request
    }

    #[test]
    fn the_execute_body_carries_ask_fields_and_the_manifest() {
        let (body, aliases) =
            build_execute_body(&request_with_tools(), "deepseek-v4-pro_x", 42, 77, "lic")
                .expect("body");
        let _ = aliases;
        assert_eq!(body["agentId"], 8);
        assert_eq!(body["isUserQuery"], true);
        assert_eq!(body["toolUseResults"], json!([]));
        assert_eq!(body["conversationId"], 42);
        assert_eq!(body["taskId"], 77);
        assert_eq!(body["modelKey"], "deepseek-v4-pro_x");
        let query = body["query"].as_str().expect("query");
        assert!(query.contains("get_weather"));
        assert!(query.contains("What is the weather in Beijing?"));
        assert!(query.contains("System: be brief"));
    }

    #[test]
    fn without_tools_no_manifest_is_injected() {
        let request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        let (body, _) = build_execute_body(&request, "m", 1, 2, "lic").expect("body");
        assert!(!body["query"].as_str().unwrap().contains("tool_calls"));
    }

    #[test]
    fn tool_results_are_rendered_with_their_call_id() {
        let messages = vec![
            ChatMessage::user("check"),
            ChatMessage::tool(crate::protocol::ToolResult::new("call_1", "sunny")),
        ];
        let query = render_query(&messages, None, &tools::ToolAliases::default()).expect("query");
        assert!(query.contains("result of call_1"));
        assert!(query.contains("sunny"));
    }

    #[test]
    fn an_empty_request_is_rejected() {
        let error = render_query(&[], None, &tools::ToolAliases::default()).expect_err("empty");
        assert_eq!(error.kind, crate::error::ErrorKind::BadRequest);
    }
}
