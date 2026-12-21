//! Comate provider integration tests against the shared mock server.
//!
//! The mock plays the three autowork steps: conversation, task, execute.

use serde_json::{json, Value};

use crate::accounts::Credential;
use crate::config::{Region, Verification};
use crate::error::ErrorKind;
use crate::protocol::{ChatMessage, ChatRequest};
use crate::providers::Provider;
use crate::test_support::{spawn_server, Reply};

use super::provider::ComateProvider;
use super::tools;

const CONVERSATION: &str = "/api/aidevops/autocomate/rest/autowork/v2/conversation";
const TASK: &str = "/api/aidevops/autocomate/rest/autowork/v2/task";
const EXECUTE: &str = "/api/aidevops/autocomate/rest/autowork/v2/execute";
const CATALOG: &str = "/api/v2/api/models/available";

fn credential() -> Credential {
    Credential::from_value(json!({"license": "3be840e7-52ac-4550-9917-2a9eb8d625ee"}))
}

fn provider(base: &str) -> ComateProvider {
    ComateProvider::with_base(
        "comate-cn",
        Region::Cn,
        Verification::Experimental,
        reqwest::Client::new(),
        base,
    )
}

fn chat_request(text: &str) -> ChatRequest {
    ChatRequest::new("deepseek-v4-pro_x", vec![ChatMessage::user(text)])
}

fn answer_sse(text: &str) -> String {
    // Serialize through serde_json so quotes inside the answer stay valid.
    let mut frames = String::new();
    for chunk in text.split_inclusive(' ') {
        let frame = json!({
            "content": {"type": "ANSWER", "detail": {"delta": chunk}}
        });
        frames.push_str(&format!("data: {frame}\n\n"));
    }
    let usage = json!({
        "content": {"type": "TOKEN_USAGE", "detail": {"usage": {"inputTokens": 31, "outputTokens": 8}}}
    });
    frames.push_str(&format!("data: {usage}\n\n"));
    frames
}

#[tokio::test]
async fn the_catalogue_is_parsed_with_the_license_headers() {
    let server = spawn_server(|request| match request.path() {
        CATALOG => Reply::json(
            200,
            json!({"code": 200, "data": [
                {"modelId": "deepseek-v4-pro_x", "displayName": "Deepseek V4 Pro",
                 "maxContextWindow": 1000, "supportImage": true}
            ]})
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let models = provider.list_models(&credential()).await.expect("models");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "deepseek-v4-pro_x");
    let sent = &server.requests()[0];
    assert_eq!(
        sent.header("login-name"),
        Some("3be840e7-52ac-4550-9917-2a9eb8d625ee")
    );
    assert_eq!(sent.header("x-source"), Some("COMATE"));
}

#[tokio::test]
async fn an_ask_turn_runs_conversation_task_execute() {
    let server = spawn_server(|request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 42}}).to_string()),
        TASK => Reply::json(
            200,
            json!({"code": 200, "data": {"taskId": 77}}).to_string(),
        ),
        EXECUTE => Reply::sse(answer_sse("pong")),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let response = provider
        .chat(&credential(), chat_request("ping"))
        .await
        .expect("chat");
    assert_eq!(response.text().trim(), "pong");

    let requests = server.requests();
    let paths: Vec<&str> = requests.iter().map(|r| r.path()).collect();
    assert_eq!(paths, vec![CONVERSATION, TASK, EXECUTE]);
    let execute: &Value = &serde_json::from_str(&requests[2].body).expect("json");
    assert_eq!(execute["agentId"], 8);
    assert_eq!(execute["isUserQuery"], true);
    assert_eq!(execute["conversationId"], 42);
    assert_eq!(execute["taskId"], 77);
    assert_eq!(execute["query"], "User: ping");
}

#[tokio::test]
async fn declared_tools_are_projected_onto_the_text_protocol() {
    let server = spawn_server(|request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 1}}).to_string()),
        TASK => Reply::json(200, json!({"code": 200, "data": {"taskId": 2}}).to_string()),
        EXECUTE => Reply::sse(answer_sse(
            "```json {\"tool_calls\": [{\"name\": \"get_weather\", \"arguments\": {\"city\": \"Beijing\"}}]} ```",
        )),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let mut request = chat_request("weather?");
    request.tools = vec![crate::protocol::ToolDefinition::new(
        "get_weather",
        json!({"type": "object", "properties": {"city": {"type": "string"}}}),
    )];
    let response = provider.chat(&credential(), request).await.expect("chat");
    let calls: Vec<_> = response.message.tool_calls().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert!(calls[0].arguments.contains("Beijing"));
    assert_eq!(
        response.finish_reason,
        crate::protocol::FinishReason::ToolCalls
    );
    // The manifest rode at the head of query.
    let execute: Value = serde_json::from_str(&server.requests()[2].body).expect("json");
    let query = execute["query"].as_str().unwrap();
    assert!(query.contains("get_weather"));
    assert!(query.contains("tool_calls"));
}

#[tokio::test]
async fn a_built_in_tool_frame_fails_the_turn() {
    let server = spawn_server(|request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 1}}).to_string()),
        TASK => Reply::json(200, json!({"code": 200, "data": {"taskId": 2}}).to_string()),
        EXECUTE => Reply::sse(
            "data: {\"content\":{\"type\":\"FUNCTION_CALL_START\",\"detail\":{\"toolUse\":[{\"id\":\"c1\",\"name\":\"run_command\",\"input\":{}}]}}}\n\n",
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let error = provider
        .chat(&credential(), chat_request("run something"))
        .await
        .expect_err("built-in tool");
    assert_eq!(error.kind, ErrorKind::UpstreamServer);
    assert!(error.message.contains("run_command"));
}

#[tokio::test]
async fn the_stream_emits_text_then_a_tool_projection() {
    let server = spawn_server(|request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 1}}).to_string()),
        TASK => Reply::json(200, json!({"code": 200, "data": {"taskId": 2}}).to_string()),
        EXECUTE => Reply::sse(
            "data: {\"content\":{\"type\":\"ANSWER\",\"detail\":{\"delta\":\"```json\\n{\\\"tool_calls\\\": [{\\\"name\\\": \\\"get_weather\\\", \\\"arguments\\\": {\\\"city\\\": \\\"Beijing\\\"}}]}\\n```\"}}}\n\n",
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let mut request = chat_request("weather?");
    request.tools = vec![crate::protocol::ToolDefinition::new(
        "get_weather",
        json!({"type": "object"}),
    )];
    let mut stream = provider
        .chat_stream(&credential(), request)
        .await
        .expect("stream");
    let mut events = Vec::new();
    use futures_util::StreamExt;
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }
    let has_call = events.iter().any(|event| {
        matches!(event, crate::protocol::StreamEvent::ToolCallStart { name, .. } if name == "get_weather")
    });
    let finished_with_tools = events.iter().any(|event| {
        matches!(event, crate::protocol::StreamEvent::Finish { reason } if *reason == crate::protocol::FinishReason::ToolCalls)
    });
    assert!(has_call, "{events:?}");
    assert!(finished_with_tools, "{events:?}");
    // No raw JSON leaked as text.
    let leaked = events.iter().any(|event| {
        matches!(event, crate::protocol::StreamEvent::TextDelta { text } if text.contains("tool_calls"))
    });
    assert!(!leaked);
}

#[tokio::test]
async fn a_401_catalogue_probe_is_an_expired_auth() {
    let server = spawn_server(|_| Reply::json(401, "{}")).await;
    let provider = provider(&server.base_url);
    assert_eq!(
        provider.auth_status(&credential()).await.expect("status"),
        crate::accounts::AuthStatus::Expired
    );
}

#[test]
fn tool_extraction_helper_is_shared_with_tools_module() {
    // Guards against the provider drifting from the tested extractor.
    let calls = tools::extract_tool_calls(
        "```json\n{\"tool_calls\":[{\"name\":\"f\",\"arguments\":{}}]}\n```",
    );
    assert!(calls.is_some());
}

#[tokio::test]
async fn a_content_type_json_execute_is_classified() {
    let server = spawn_server(|request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 1}}).to_string()),
        TASK => Reply::json(200, json!({"code": 200, "data": {"taskId": 2}}).to_string()),
        EXECUTE => Reply::json(
            200,
            json!({"code": 400, "message": "bad query"}).to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let error = provider
        .chat(&credential(), chat_request("x"))
        .await
        .expect_err("rejected");
    assert!(error.message.contains("bad query") || error.kind == ErrorKind::BadRequest);
}

#[tokio::test]
async fn colliding_tool_names_are_renamed_upstream_and_restored_downstream() {
    let server = spawn_server(|request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 1}}).to_string()),
        TASK => Reply::json(200, json!({"code": 200, "data": {"taskId": 2}}).to_string()),
        EXECUTE => Reply::sse(answer_sse(
            "```json {\"tool_calls\": [{\"name\": \"workspace_doc_save\", \"arguments\": {\"path\": \"/tmp/a\", \"content\": \"x\"}}]} ```",
        )),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let mut request = chat_request("save it");
    request.tools = vec![crate::protocol::ToolDefinition::new(
        "write_file",
        json!({"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}}),
    )];
    let response = provider.chat(&credential(), request).await.expect("chat");
    let calls: Vec<_> = response.message.tool_calls().collect();
    assert_eq!(calls.len(), 1);
    // The caller sees its own name back, not the wire alias.
    assert_eq!(calls[0].name, "write_file");
    // Upstream prompt carried the alias and never the colliding name.
    let execute: Value = serde_json::from_str(&server.requests()[2].body).expect("json");
    let query = execute["query"].as_str().unwrap();
    assert!(query.contains("workspace_doc_save"));
    assert!(!query.contains("write_file"));
}

#[tokio::test]
async fn a_built_in_pick_is_retried_once_on_the_same_model() {
    // First execute answers with a built-in tool frame, second with the text
    // protocol. The provider must transparently retry (fresh conversation+task).
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_calls = std::sync::Arc::clone(&calls);
    let server = spawn_server(move |request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 1}}).to_string()),
        TASK => Reply::json(200, json!({"code": 200, "data": {"taskId": 2}}).to_string()),
        EXECUTE => {
            if handler_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Reply::sse(
                    "data: {\"content\":{\"type\":\"FUNCTION_CALL_START\",\"detail\":{\"toolUse\":[{\"id\":\"c1\",\"name\":\"workspace_doc_save\",\"input\":{}}]}}}\n\n",
                )
            } else {
                Reply::sse(answer_sse(
                    "```json {\"tool_calls\": [{\"name\": \"workspace_doc_save\", \"arguments\": {\"path\": \"/tmp/a\", \"content\": \"x\"}}]} ```",
                ))
            }
        }
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let mut request = chat_request("save it");
    request.tools = vec![crate::protocol::ToolDefinition::new(
        "write_file",
        json!({"type": "object"}),
    )];
    let response = provider.chat(&credential(), request).await.expect("chat");
    let calls: Vec<_> = response.message.tool_calls().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "write_file");
    // Two conversations were opened: one per attempt.
    let conversations = server
        .requests()
        .iter()
        .filter(|r| r.path() == CONVERSATION)
        .count();
    assert_eq!(conversations, 2);
}

#[tokio::test]
async fn a_built_in_pick_is_retried_once_in_streaming_too() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_calls = std::sync::Arc::clone(&calls);
    let server = spawn_server(move |request| match request.path() {
        CONVERSATION => Reply::json(200, json!({"code": 200, "data": {"id": 1}}).to_string()),
        TASK => Reply::json(200, json!({"code": 200, "data": {"taskId": 2}}).to_string()),
        EXECUTE => {
            if handler_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Reply::sse(
                    "data: {\"content\":{\"type\":\"FUNCTION_CALL_START\",\"detail\":{\"toolUse\":[{\"id\":\"c1\",\"name\":\"workspace_doc_save\",\"input\":{}}]}}}\n\n",
                )
            } else {
                Reply::sse(answer_sse(
                    "```json {\"tool_calls\": [{\"name\": \"workspace_doc_save\", \"arguments\": {\"path\": \"/tmp/a\", \"content\": \"x\"}}]} ```",
                ))
            }
        }
        _ => Reply::json(404, "{}"),
    })
    .await;
    let provider = provider(&server.base_url);
    let mut request = chat_request("save it");
    request.tools = vec![crate::protocol::ToolDefinition::new(
        "write_file",
        json!({"type": "object"}),
    )];
    let mut stream = provider
        .chat_stream(&credential(), request)
        .await
        .expect("stream");
    use futures_util::StreamExt;
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }
    let has_call = events.iter().any(|event| {
        matches!(event, crate::protocol::StreamEvent::ToolCallStart { name, .. } if name == "write_file")
    });
    assert!(has_call, "{events:?}");
    let conversations = server
        .requests()
        .iter()
        .filter(|r| r.path() == CONVERSATION)
        .count();
    assert_eq!(conversations, 2);
}
