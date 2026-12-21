//! DuMate adapter tests. Every test talks to a local mock server; none reaches
//! a real upstream or holds a real credential.

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::accounts::Credential;
use crate::config::{Region, Verification};
use crate::error::ErrorKind;
use crate::protocol::{
    ChatMessage, ChatRequest, ContentBlock, FinishReason, MessageRole, StreamEvent,
};
use crate::providers::Provider;
use crate::test_support::{spawn_server, Recorded, Reply};

use super::provider::DumateProvider;

const CHAT: &str = "/gateway/apis/v1/chat/completions";
const MODELS: &str = "/gateway/apis/v1/models";

fn credential() -> Credential {
    Credential::from_value(json!({
        "access_token": "99a56bbf-47f9-470e-8541-21f0dae2f912",
        "account_id": "94e2888425cf4a3a9a4185a2aad5116a",
        "device_id": "1|windows.abc",
        "expires_at": 9_999_999_999i64,
    }))
}

fn expiring_credential() -> Credential {
    Credential::from_value(
        json!({"access_token": "old", "account_id": "acc", "device_id": "1|windows.abc", "expires_at": 1}),
    )
}

fn provider(base: &str) -> DumateProvider {
    DumateProvider::with_base(
        "dumate-cn",
        Region::Cn,
        Verification::Experimental,
        reqwest::Client::new(),
        base,
    )
}

fn chat_request(model: &str) -> ChatRequest {
    ChatRequest::new(
        model,
        vec![ChatMessage::new(
            MessageRole::User,
            vec![ContentBlock::text("hello")],
        )],
    )
}

fn completion() -> Value {
    json!({
        "id": "gd-1",
        "model": "glm-5",
        "choices": [{
            "index": 0,
            "finish_reason": "stop",
            "message": {
                "role": "assistant",
                "content": "ok",
                "reasoning_content": "thinking"
            }
        }],
        "usage": {
            "prompt_tokens": 5,
            "completion_tokens": 3,
            "completion_tokens_details": {"reasoning_tokens": 2},
            "total_tokens": 8
        }
    })
}

fn content_stream() -> String {
    [
        r#"data: {"id":"c1","model":"glm-5","choices":[{"delta":{"reasoning_content":"why"}}]}"#,
        "\n\n",
        r#"data: {"id":"c1","choices":[{"delta":{"content":"Hel"}}]}"#,
        "\n\n",
        r#"data: {"id":"c1","choices":[{"delta":{"content":"lo"}}]}"#,
        "\n\n",
        r#"data: {"id":"c1","choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#,
        "\n\n",
        "data: [DONE]\n\n",
    ]
    .concat()
}

fn catalog() -> Value {
    json!({"object":"list","data":[
        {"id":"deepseek-v41-flash","object":"model",
         "limit":{"input":1000000,"output":384000},
         "modalities":{"input":["text","image"],"output":["text"]}},
        {"id":"glm-5","object":"model",
         "limit":{"input":1000000,"output":128000},
         "modalities":{"input":["text"],"output":["text"]}},
    ]})
}

#[tokio::test]
async fn a_completion_round_trips_over_the_openai_wire() {
    let server = spawn_server(|request: &Recorded| {
        assert_eq!(request.path(), CHAT);
        assert_eq!(
            request.header("authorization"),
            Some("Bearer 99a56bbf-47f9-470e-8541-21f0dae2f912")
        );
        assert_eq!(
            request.header("x-dumate-account-id"),
            Some("94e2888425cf4a3a9a4185a2aad5116a")
        );
        let body: Value = serde_json::from_str(&request.body).expect("body json");
        assert_eq!(body["model"], "glm-5");
        assert_eq!(body["stream"], false);
        Reply::json(200, completion().to_string())
    })
    .await;

    let response = provider(&server.base_url)
        .chat(&credential(), chat_request("glm-5"))
        .await
        .expect("completion");
    assert_eq!(response.finish_reason, FinishReason::Stop);
    assert_eq!(response.message.text_content(), "ok");
    assert_eq!(response.usage.as_ref().unwrap().reasoning_tokens, Some(2));
}

#[tokio::test]
async fn a_tool_call_round_trips() {
    let server = spawn_server(|request: &Recorded| {
        let body: Value = serde_json::from_str(&request.body).expect("body json");
        assert!(body["tools"].is_array());
        Reply::json(
            200,
            json!({
                "id":"gd-2","model":"glm-5",
                "choices":[{"index":0,"finish_reason":"tool_calls","message":{
                    "role":"assistant","content":null,
                    "tool_calls":[{"id":"call_1","type":"function",
                        "function":{"name":"get_weather","arguments":"{\"city\":\"Hangzhou\"}"}}]
                }}]
            })
            .to_string(),
        )
    })
    .await;

    let mut request = chat_request("glm-5");
    request.tools.push(crate::protocol::ToolDefinition::new(
        "get_weather",
        json!({"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}),
    ));
    let response = provider(&server.base_url)
        .chat(&credential(), request)
        .await
        .expect("tool call");
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    let calls: Vec<_> = response.message.tool_calls().collect();
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].arguments, r#"{"city":"Hangzhou"}"#);
}

#[tokio::test]
async fn a_streaming_completion_maps_reasoning_text_and_finish() {
    let server = spawn_server(|_: &Recorded| Reply::sse(content_stream())).await;
    let mut stream = provider(&server.base_url)
        .chat_stream(&credential(), chat_request("glm-5"))
        .await
        .expect("stream");

    let mut reasoning = String::new();
    let mut text = String::new();
    let mut finish = None;
    while let Some(item) = stream.next().await {
        match item.expect("event") {
            StreamEvent::ReasoningDelta { text: t } => reasoning.push_str(&t),
            StreamEvent::TextDelta { text: t } => text.push_str(&t),
            StreamEvent::Finish { reason } => finish = Some(reason),
            _ => {}
        }
    }
    assert_eq!(reasoning, "why");
    assert_eq!(text, "Hello");
    assert_eq!(finish, Some(FinishReason::Stop));
}

#[tokio::test]
async fn the_catalogue_maps_models_limits_and_vision() {
    let server = spawn_server(|request: &Recorded| {
        assert_eq!(request.path(), MODELS);
        Reply::json(200, catalog().to_string())
    })
    .await;

    let models = provider(&server.base_url)
        .list_models(&credential())
        .await
        .expect("models");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "deepseek-v41-flash");
    assert_eq!(models[0].context_window, Some(1_000_000));
    assert!(models[0].supports_vision);
    assert!(!models[1].supports_vision);
}

#[tokio::test]
async fn a_rate_limited_upstream_is_rate_limited() {
    let server = spawn_server(|_: &Recorded| {
        Reply::json(
            429,
            r#"{"error":{"code":"user_rate_limit_exceeded","message":"限流","type":"rate_limit_exceeded"}}"#,
        )
    })
    .await;
    let error = provider(&server.base_url)
        .chat(&credential(), chat_request("glm-5"))
        .await
        .expect_err("rate limited");
    assert_eq!(error.kind, ErrorKind::RateLimited);
}

/// An account-level rate limit carries `Guard-Retry-After-Ms`; the adapter must
/// surface it as `retry_after` seconds so the scheduler can park the account.
#[tokio::test]
async fn an_account_rate_limit_carries_the_guard_retry_hint() {
    let server = spawn_server(|_: &Recorded| {
        Reply::json(
            429,
            r#"{"error":{"code":"user_rate_limit_exceeded","message":"用户级限流","type":"rate_limit_exceeded"}}"#,
        )
        .with_header("Guard-Retry-After-Ms", "31400000")
    })
    .await;
    let error = provider(&server.base_url)
        .chat(&credential(), chat_request("glm-5"))
        .await
        .expect_err("rate limited");
    assert_eq!(error.kind, ErrorKind::RateLimited);
    assert_eq!(error.retry_after, Some(31_400));
}

#[tokio::test]
async fn an_expired_bearer_is_refused_without_a_request() {
    let server = spawn_server(|_: &Recorded| Reply::json(200, completion().to_string())).await;
    let error = provider(&server.base_url)
        .chat(&expiring_credential(), chat_request("glm-5"))
        .await
        .expect_err("expired");
    assert_eq!(error.kind, ErrorKind::AuthExpired);
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn quota_without_a_console_cookie_is_unknown_not_zero() {
    // No console cookie in the credential: quota is Unknown, never an error/0.
    let mut value = credential().to_json().clone();
    value.as_object_mut().unwrap().remove("console_cookie");
    let raw = Credential::from_value(value);
    let snapshot = provider("http://127.0.0.1:1")
        .quota(&raw)
        .await
        .expect("unknown, not error");
    assert_eq!(snapshot.status, crate::quota::QuotaStatus::Unknown);
    assert_eq!(snapshot.remaining, None);
}

#[tokio::test]
async fn the_quota_ledger_is_the_baidu_points_balance() {
    let parsed = super::quota::parse_snapshot(
        "u1",
        &json!({"result":{"totalPoints":"10410.00","usedPoints":"253.98"}}),
    )
    .expect("parse");
    assert_eq!(parsed.remaining, Some(10156.02));
    assert_eq!(parsed.status, crate::quota::QuotaStatus::Known);
}

// ---------------------------------------------------------------------------
// Automatic bearer refresh from the console cookie
// ---------------------------------------------------------------------------

use crate::providers::CredentialStore;
use std::sync::atomic::{AtomicUsize, Ordering};

struct MemoryStore {
    current: parking_lot::Mutex<(Credential, i64)>,
    updates: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl CredentialStore for MemoryStore {
    async fn update_credential(
        &self,
        _account_id: &str,
        expected_revision: i64,
        credential: &Credential,
    ) -> Result<i64, crate::error::GatewayError> {
        self.updates.fetch_add(1, Ordering::SeqCst);
        *self.current.lock() = (credential.clone(), expected_revision + 1);
        Ok(expected_revision + 1)
    }
    async fn load_credential(
        &self,
        _account_id: &str,
    ) -> Result<Option<(Credential, i64)>, crate::error::GatewayError> {
        Ok(Some(self.current.lock().clone()))
    }
}

use std::sync::Arc;

fn expiring_with_cookie() -> Credential {
    Credential::from_value(json!({
        "access_token": "stale-bearer",
        "account_id": "94e2888425cf4a3a9a4185a2aad5116a",
        "device_id": "1|windows.abc",
        "console_cookie": "BDUSS=x; STOKEN=y",
        "expires_at": 1, // long past: forces a refresh
    }))
}

/// A bearer close to expiry is re-minted from the console cookie before use, and
/// the new bearer is persisted (so the next request does not re-mint).
#[tokio::test]
async fn an_expiring_bearer_is_reminted_and_persisted() {
    let server = spawn_server(|request| match request.path() {
        "/api/dumate/app/token/get" => Reply::json(
            200,
            json!({"result": {"token": "fresh-bearer", "expired_at": "2099-01-01T00:00:00Z"}})
                .to_string(),
        ),
        CHAT => Reply::json(
            200,
            json!({
                "id": "resp-1", "model": "glm-5",
                "choices": [{"finish_reason": "stop",
                            "message": {"role": "assistant", "content": "pong"}}]
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;

    let updates = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryStore {
        current: parking_lot::Mutex::new((expiring_with_cookie(), 0)),
        updates: Arc::clone(&updates),
    });
    let provider = provider("unused")
        .with_mock(server.base_url.clone())
        .with_credentials_store(Arc::clone(&store) as Arc<dyn CredentialStore>);
    let context = crate::providers::ProviderContext {
        account_id: Some("acc-1".into()),
        credential_revision: Some(0),
        ..Default::default()
    };

    provider
        .chat_with_context(&context, &expiring_with_cookie(), chat_request("glm-5"))
        .await
        .expect("chat");

    // The mint happened and the bearer was persisted with CAS.
    assert_eq!(updates.load(Ordering::SeqCst), 1);
    // The chat used the fresh bearer, not the stale one.
    let chat = server
        .requests()
        .into_iter()
        .find(|r| r.path() == CHAT)
        .expect("chat request");
    assert_eq!(chat.header("authorization"), Some("Bearer fresh-bearer"));
    // The cookie is forwarded to the mint call.
    let mint = server
        .requests()
        .into_iter()
        .find(|r| r.path() == "/api/dumate/app/token/get")
        .expect("mint request");
    assert!(mint.header("cookie").unwrap_or("").contains("BDUSS="));
}

/// Without a console cookie there is nothing to mint from; an expired bearer is
/// reported honestly instead of looping on a refresh that cannot succeed.
#[tokio::test]
async fn an_expired_bearer_without_cookie_is_refused_not_re_minted() {
    let server = spawn_server(|_| Reply::json(404, "{}")).await;
    let store = Arc::new(MemoryStore {
        current: parking_lot::Mutex::new((
            Credential::from_value(
                json!({"access_token": "old", "account_id": "acc", "device_id": "1|windows.abc", "expires_at": 1}),
            ),
            0,
        )),
        updates: Arc::new(AtomicUsize::new(0)),
    });
    let provider = provider("unused")
        .with_mock(server.base_url.clone())
        .with_credentials_store(Arc::clone(&store) as Arc<dyn CredentialStore>);
    let context = crate::providers::ProviderContext {
        account_id: Some("acc-1".into()),
        ..Default::default()
    };
    let raw = Credential::from_value(
        json!({"access_token": "old", "account_id": "acc", "device_id": "1|windows.abc", "expires_at": 1}),
    );
    let error = provider
        .chat_with_context(&context, &raw, chat_request("glm-5"))
        .await
        .expect_err("expired, no cookie");
    assert_eq!(error.kind, ErrorKind::AuthExpired);
    assert!(
        server.requests().is_empty(),
        "no upstream call for a dead bearer"
    );
}
