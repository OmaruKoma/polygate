//! Lingxi adapter tests. Every test talks to a local mock server; none reaches
//! a real upstream or holds a real credential.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::accounts::Credential;
use crate::config::{Region, Verification};
use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{
    ChatMessage, ChatRequest, ContentBlock, FinishReason, MessageRole, StreamEvent,
};
use crate::providers::{CredentialStore, Provider, ProviderContext};
use crate::quota::{QuotaStatus, QuotaUnit};
use crate::test_support::{spawn_server, Recorded, Reply};

use super::provider::LingxiProvider;

const CHAT: &str = "/ai/llm/gw/v1/chat/completions";
const MODELS: &str = "/ai/llm/gw/v1/models/getAvailableModels";
const REFRESH: &str = "/ai/llm/agent/user/agentRefreshToken";
const BALANCE: &str = "/ai/llm/agent/user/getTokenBalance";
const USERINFO: &str = "/ai/llm/agent/user/getUserInfo";

fn credential() -> Credential {
    Credential::from_value(json!({
        "access_token": "v2_agent_access",
        "refresh_token": "v2_agent_refresh",
        "access_expires_at": 9_999_999_999i64,
        "refresh_expires_at": 9_999_999_999i64,
        "account": "13616509143",
    }))
}

fn expiring_credential() -> Credential {
    Credential::from_value(json!({
        "access_token": "v2_agent_old_access",
        "refresh_token": "v2_agent_old_refresh",
        "access_expires_at": 1,
        "refresh_expires_at": 9_999_999_999i64,
        "account": "13616509143",
    }))
}

fn provider(base: &str) -> LingxiProvider {
    LingxiProvider::with_base(
        "lingxi-cn",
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
        "id": "cmpl-1",
        "model": "ydy-glm-5.4",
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
        r#"data: {"id":"c1","model":"ydy-glm-5.4","choices":[{"delta":{"reasoning_content":"why"}}]}"#,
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
    json!({"code":0,"data":[
        {"id":50,"modelName":"ydy-glm-5.4","name":"GLM-5.4(MoMA)",
         "extInfo":{"supports_images":true,"limits":{"max_input_tokens":1000000,"max_output_tokens":128000}}},
        {"id":51,"modelName":"ydy-deepseek-v4.1-flash","name":"DeepSeek-V4.1-Flash(MOMA)",
         "extInfo":{"supports_images":true,"limits":{"max_input_tokens":1000000}}},
    ]})
}

// ---------------------------------------------------------------------------
// Inference
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_completion_round_trips_over_the_openai_wire() {
    let server = spawn_server(|request: &Recorded| {
        assert_eq!(request.path(), CHAT);
        assert_eq!(
            request.header("authorization"),
            Some("Bearer v2_agent_access")
        );
        let body: Value = serde_json::from_str(&request.body).expect("body json");
        assert_eq!(body["model"], "ydy-glm-5.4");
        assert_eq!(body["stream"], false);
        Reply::json(200, completion().to_string())
    })
    .await;

    let response = provider(&server.base_url)
        .chat(&credential(), chat_request("ydy-glm-5.4"))
        .await
        .expect("completion");
    assert_eq!(response.finish_reason, FinishReason::Stop);
    assert_eq!(response.message.text_content(), "ok");
    assert_eq!(response.usage.as_ref().unwrap().reasoning_tokens, Some(2));
}

#[tokio::test]
async fn a_model_not_supported_error_does_not_mark_the_credential_dead() {
    let server = spawn_server(|_| {
        Reply::json(
            400,
            r#"{"error":{"message":"您暂无权限使用该模型","type":"model_not_supported"}}"#,
        )
    })
    .await;

    let error = provider(&server.base_url)
        .chat(&credential(), chat_request("ydy-glm-5.4"))
        .await
        .expect_err("model error");
    assert_eq!(error.kind, ErrorKind::ModelUnavailable);
}

#[tokio::test]
async fn a_streaming_completion_maps_reasoning_text_and_finish() {
    let server = spawn_server(|_: &Recorded| Reply::sse(content_stream())).await;

    let mut stream = provider(&server.base_url)
        .chat_stream(&credential(), chat_request("ydy-glm-5.4"))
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
async fn a_tool_call_delta_is_translated() {
    let body = [
        r#"data: {"id":"c1","choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"get_weather","arguments":"{\"ci"}}]}}]}"#,
        "\n\n",
        r#"data: {"id":"c1","choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"ty\":\"HZ\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        "\n\n",
        "data: [DONE]\n\n",
    ]
    .concat();
    let server = spawn_server(move |_| Reply::sse(body.clone())).await;

    let mut stream = provider(&server.base_url)
        .chat_stream(&credential(), chat_request("ydy-glm-5.4"))
        .await
        .expect("stream");
    let mut started = false;
    let mut args = String::new();
    while let Some(item) = stream.next().await {
        match item.expect("event") {
            StreamEvent::ToolCallStart { name, .. } => {
                assert_eq!(name, "get_weather");
                started = true;
            }
            StreamEvent::ToolCallArgsDelta { delta, .. } => args.push_str(&delta),
            _ => {}
        }
    }
    assert!(started);
    assert_eq!(args, r#"{"city":"HZ"}"#);
}

// ---------------------------------------------------------------------------
// Catalogue and quota
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_catalogue_maps_models_and_context() {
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
    assert_eq!(models[0].id, "ydy-glm-5.4");
    assert_eq!(models[0].context_window, Some(1_000_000));
    assert!(models[0].supports_vision);
}

#[tokio::test]
async fn the_balance_maps_to_compute_credit() {
    let server = spawn_server(|request: &Recorded| {
        assert_eq!(request.path(), BALANCE);
        Reply::json(
            200,
            r#"{"code":0,"message":"success","data":{"token":9500000,"compute_credit":879.33}}"#,
        )
    })
    .await;

    let context = ProviderContext {
        account_id: Some("acct-1".into()),
        ..ProviderContext::default()
    };
    let snapshot = provider(&server.base_url)
        .quota_with_context(&context, &credential())
        .await
        .expect("quota");
    assert_eq!(snapshot.status, QuotaStatus::Known);
    assert_eq!(snapshot.unit, QuotaUnit::Credits);
    assert_eq!(snapshot.remaining, Some(879.33));
    assert_eq!(snapshot.account_id, "acct-1");
}

// ---------------------------------------------------------------------------
// Refresh lifecycle
// ---------------------------------------------------------------------------

struct MemoryStore {
    current: Mutex<(Credential, i64)>,
    updates: Mutex<usize>,
    leased: AtomicBool,
    released: AtomicUsize,
}

#[async_trait]
impl CredentialStore for MemoryStore {
    async fn update_credential(
        &self,
        _account_id: &str,
        expected_revision: i64,
        credential: &Credential,
    ) -> Result<i64, GatewayError> {
        *self.updates.lock() += 1;
        *self.current.lock() = (credential.clone(), expected_revision + 1);
        Ok(expected_revision + 1)
    }

    async fn load_credential(
        &self,
        _account_id: &str,
    ) -> Result<Option<(Credential, i64)>, GatewayError> {
        Ok(Some(self.current.lock().clone()))
    }

    async fn acquire_refresh_lease(
        &self,
        _account_id: &str,
        _owner: &str,
        _now: i64,
        _ttl: i64,
    ) -> Result<bool, GatewayError> {
        if self.leased.swap(true, Ordering::SeqCst) {
            return Ok(false);
        }
        Ok(true)
    }

    async fn release_refresh_lease(
        &self,
        _account_id: &str,
        _owner: &str,
    ) -> Result<(), GatewayError> {
        self.leased.store(false, Ordering::SeqCst);
        self.released.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn store(current: Credential, revision: i64) -> Arc<MemoryStore> {
    Arc::new(MemoryStore {
        current: Mutex::new((current, revision)),
        updates: Mutex::new(0),
        leased: AtomicBool::new(false),
        released: AtomicUsize::new(0),
    })
}

fn context() -> ProviderContext {
    ProviderContext {
        account_id: Some("acct-1".into()),
        credential_revision: Some(7),
        ..ProviderContext::default()
    }
}

fn refresh_reply() -> impl Fn(&Recorded) -> Reply + Send + Sync + 'static {
    |request: &Recorded| {
        assert_eq!(request.path(), REFRESH);
        let body: Value = serde_json::from_str(&request.body).expect("refresh body");
        assert_eq!(body["refresh_token"], "v2_agent_old_refresh");
        Reply::json(
            200,
            json!({
                "code": 0,
                "data": {
                    "access_token": "v2_agent_new_access",
                    "refresh_token": "v2_agent_new_refresh",
                    "access_token_expires_at": 9_999_999_999i64,
                    "refresh_token_expires_at": 9_999_999_999i64,
                }
            })
            .to_string(),
        )
    }
}

#[tokio::test]
async fn an_expired_token_is_refreshed_rotated_and_persisted_before_chat() {
    let server = spawn_server(|request: &Recorded| {
        if request.path() == REFRESH {
            return refresh_reply()(request);
        }
        if request.path() == USERINFO {
            return Reply::json(200, r#"{"code":0,"data":{"userId":"u1"}}"#);
        }
        assert_eq!(
            request.header("authorization"),
            Some("Bearer v2_agent_new_access")
        );
        Reply::json(200, completion().to_string())
    })
    .await;

    let store = store(expiring_credential(), 7);
    let provider = provider(&server.base_url).with_credentials_store(store.clone());

    provider
        .chat_with_context(
            &context(),
            &expiring_credential(),
            chat_request("ydy-glm-5.4"),
        )
        .await
        .expect("chat after refresh");

    // The rotated pair was persisted exactly once, and the lease released.
    assert_eq!(*store.updates.lock(), 1);
    assert_eq!(store.released.load(Ordering::SeqCst), 1);
    let (persisted, _) = store.current.lock().clone();
    assert_eq!(persisted.get("access_token"), Some("v2_agent_new_access"));
    assert_eq!(persisted.get("refresh_token"), Some("v2_agent_new_refresh"));
}

#[tokio::test]
async fn a_dead_refresh_chain_reports_auth_expired() {
    let server = spawn_server(|_: &Recorded| {
        Reply::json(200, r#"{"code":1018,"message":"refresh token expired"}"#)
    })
    .await;

    let store = store(expiring_credential(), 7);
    let provider = provider(&server.base_url).with_credentials_store(store.clone());

    let error = provider
        .chat_with_context(
            &context(),
            &expiring_credential(),
            chat_request("ydy-glm-5.4"),
        )
        .await
        .expect_err("dead chain");
    assert_eq!(error.kind, ErrorKind::AuthExpired);
    // Nothing persisted, lease released.
    assert_eq!(*store.updates.lock(), 0);
    assert_eq!(store.released.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn auth_status_uses_userinfo_and_maps_a_dead_token() {
    let server = spawn_server(|request: &Recorded| {
        assert_eq!(request.path(), USERINFO);
        Reply::json(200, r#"{"code":3004,"message":"token 无效或已过期"}"#)
    })
    .await;

    let status = provider(&server.base_url)
        .auth_status(&credential())
        .await
        .expect("status");
    assert_eq!(status, crate::accounts::AuthStatus::Expired);
}

#[tokio::test]
async fn an_image_turn_is_forwarded_as_an_image_url_part() {
    let server = spawn_server(|request: &Recorded| {
        let body: Value = serde_json::from_str(&request.body).expect("body json");
        let content = &body["messages"][0]["content"];
        // The user turn must carry an array with a text part and the original
        // image_url part, not a flattened string.
        assert!(content.is_array(), "content was {content}");
        let types: Vec<&str> = content
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|part| part.get("type").and_then(Value::as_str))
            .collect();
        assert!(types.contains(&"text"), "types {types:?}");
        assert!(types.contains(&"image_url"), "types {types:?}");
        Reply::json(200, completion().to_string())
    })
    .await;

    let image_part = json!({
        "type": "image_url",
        "image_url": {"url": "data:image/png;base64,AAAA"}
    });
    let request = ChatRequest::new(
        "ydy-deepseek-v4.1-flash",
        vec![ChatMessage::new(
            MessageRole::User,
            vec![
                ContentBlock::text("what color"),
                ContentBlock::Unsupported {
                    media_type: "image_url".into(),
                    data: image_part,
                },
            ],
        )],
    );
    provider(&server.base_url)
        .chat(&credential(), request)
        .await
        .expect("completion");
}
