//! Raccoon adapter tests. Every test talks to a local mock server; none reaches
//! a real upstream or holds a real credential.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::accounts::{AuthStatus, Credential};
use crate::config::{Region, Verification};
use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{
    ChatMessage, ChatRequest, ContentBlock, FinishReason, MessageRole, StreamEvent,
};
use crate::providers::{CredentialStore, Provider, ProviderContext};
use crate::test_support::{spawn_server, Reply};

use super::provider::RaccoonProvider;

const CHAT: &str = "/api/web/llm/v2/chat/completions";
const BALANCE: &str = "/api/web/points/v1/balance";
const REFRESH: &str = "/api/web/auth/v1/refresh";

// ---------------------------------------------------------------------------
// Refresh lifecycle
// ---------------------------------------------------------------------------

/// In-memory credential store: asserts the refresh persists through CAS.
struct MemoryStore {
    current: Mutex<(Credential, i64)>,
    updates: AtomicUsize,
    leased: AtomicBool,
}

impl MemoryStore {
    fn new(credential: Credential) -> Self {
        Self {
            current: Mutex::new((credential, 0)),
            updates: AtomicUsize::new(0),
            leased: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl CredentialStore for MemoryStore {
    async fn update_credential(
        &self,
        _account_id: &str,
        expected_revision: i64,
        credential: &Credential,
    ) -> Result<i64, GatewayError> {
        self.updates.fetch_add(1, Ordering::SeqCst);
        *self.current.lock().expect("store") = (credential.clone(), expected_revision + 1);
        Ok(expected_revision + 1)
    }

    async fn load_credential(
        &self,
        _account_id: &str,
    ) -> Result<Option<(Credential, i64)>, GatewayError> {
        Ok(Some(self.current.lock().expect("store").clone()))
    }

    async fn acquire_refresh_lease(
        &self,
        _account_id: &str,
        _owner: &str,
        _now: i64,
        _ttl: i64,
    ) -> Result<bool, GatewayError> {
        Ok(!self.leased.swap(true, Ordering::SeqCst))
    }

    async fn release_refresh_lease(
        &self,
        _account_id: &str,
        _owner: &str,
    ) -> Result<(), GatewayError> {
        self.leased.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn expiring_credential() -> Credential {
    // Access token expires in one hour, refresh chain is present.
    let soon = chrono::Utc::now().timestamp() + 3600;
    Credential::from_value(json!({
        "access_token": "old-access",
        "refresh_token": "old-refresh",
        "uid": "u-1",
        "expires_at": soon,
    }))
}

fn account_context() -> ProviderContext {
    ProviderContext {
        account_id: Some("acc-1".into()),
        credential_revision: Some(0),
        ..ProviderContext::default()
    }
}

fn credential() -> Credential {
    Credential::from_value(json!({
        "access_token": "eyJhbGciOi.eyJ1aWQiOiJ1LTkifQ.sig",
        "uid": "u-1",
    }))
}

fn provider(base: &str) -> RaccoonProvider {
    RaccoonProvider::with_base(
        "raccoon-cn",
        Region::Cn,
        Verification::Experimental,
        reqwest::Client::new(),
        base,
    )
}

fn catalogue() -> Value {
    json!({
        "data": {"categories": [{"models": [
            {"name": "sn-glm-5-3", "tags": ["vision", "reasoning"], "billing_effective_multiplier": 1},
            {"name": "sn-sensenova-6-8-flash", "tags": [], "billing_effective_multiplier": 0}
        ]}]}
    })
}

fn chat_request() -> ChatRequest {
    ChatRequest::new(
        "sn-glm-5-3",
        vec![ChatMessage::new(
            MessageRole::User,
            vec![ContentBlock::text("hello")],
        )],
    )
}

fn frame(value: Value) -> String {
    format!("data: {value}\n\n")
}

#[tokio::test]
async fn the_chat_call_carries_the_bearer_and_device_headers() {
    let server = spawn_server(|request| match request.path() {
        CHAT => Reply::json(
            200,
            json!({
                "id": "resp-1", "model": "sn-glm-5-3",
                "choices": [{"finish_reason": "stop",
                            "message": {"role": "assistant", "content": "pong"}}]
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    provider(&server.base_url)
        .chat(&credential(), chat_request())
        .await
        .expect("chat");

    let sent: &crate::test_support::Recorded = &server.requests()[0];
    assert_eq!(sent.method, "POST");
    assert_eq!(
        sent.header("authorization"),
        Some("Bearer eyJhbGciOi.eyJ1aWQiOiJ1LTkifQ.sig")
    );
    assert!(sent.header("x-client-device-id").is_some());
    // The identity family is the desktop app's, sent on every request.
    assert_eq!(
        sent.header("x-client-name"),
        Some("@raccoon/office-desktop")
    );
    assert_eq!(
        sent.header("x-client-platform"),
        Some("desktop-windows-x64")
    );
    assert_eq!(sent.header("x-client-version"), Some("v1.1.0"));
    assert_eq!(sent.header("x-client-channel"), Some("official"));
    assert!(sent
        .header("user-agent")
        .is_some_and(|ua| ua.contains("RaccoonDesktop/")));
}

#[tokio::test]
async fn the_catalogue_is_exposed_verbatim() {
    let server = spawn_server(|_| Reply::json(200, catalogue().to_string())).await;
    let models = provider(&server.base_url)
        .list_models(&credential())
        .await
        .expect("catalogue");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "sn-glm-5-3");
    assert!(models[0].supports_vision);
}

#[tokio::test]
async fn a_rejected_token_maps_to_expired_not_a_hard_error() {
    let server = spawn_server(|_| Reply::json(401, r#"{"message":"token invalid"}"#)).await;
    let status = provider(&server.base_url)
        .auth_status(&credential())
        .await
        .expect("probe");
    assert_eq!(status, AuthStatus::Expired);
}

#[tokio::test]
async fn risk_control_is_a_long_account_park_not_a_dead_credential() {
    let server = spawn_server(|_| {
        Reply::json(
            429,
            r#"{"type":"rate_limit_error","code":200108,"message":"存在异常调用"}"#,
        )
    })
    .await;
    // A flagged session is temporary (the upstream lifts it after hours), so the
    // auth probe must not report the credential as dead.
    let status = provider(&server.base_url)
        .auth_status(&credential())
        .await
        .expect("probe");
    assert_eq!(status, AuthStatus::Restricted);
    let error = provider(&server.base_url)
        .chat(&credential(), chat_request())
        .await
        .expect_err("chat must fail");
    assert_eq!(error.kind, ErrorKind::RateLimited);
    assert!(error.retry_after.is_some_and(|secs| secs >= 3600));
}

#[tokio::test]
async fn a_non_streaming_chat_returns_text_and_usage() {
    let server = spawn_server(|request| match request.path() {
        CHAT => Reply::json(
            200,
            json!({
                "id": "resp-1",
                "model": "sn-glm-5-3",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "pong"}
                }],
                "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let response = provider(&server.base_url)
        .chat(&credential(), chat_request())
        .await
        .expect("chat");
    assert_eq!(response.finish_reason, FinishReason::Stop);
    let text: String = response
        .message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "pong");

    let sent = &server.requests()[0];
    let body: Value = serde_json::from_str(&sent.body).expect("json body");
    assert_eq!(body["stream"], false);
}

#[tokio::test]
async fn a_streamed_chat_yields_deltas_and_a_finish() {
    let body = [
        frame(json!({
            "id": "resp-1", "model": "sn-glm-5-3",
            "choices": [{"delta": {"role": "assistant", "content": ""}, "finish_reason": null}]
        })),
        frame(json!({
            "choices": [{"delta": {"content": "po"}, "finish_reason": null}]
        })),
        frame(json!({
            "choices": [{"delta": {"content": "ng"}, "finish_reason": "stop"}]
        })),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let server = spawn_server(move |_| Reply::sse(body.clone())).await;

    let mut stream = provider(&server.base_url)
        .chat_stream(&credential(), chat_request())
        .await
        .expect("stream");
    let mut text = String::new();
    let mut finish = None;
    while let Some(item) = stream.next().await {
        match item.expect("event") {
            StreamEvent::TextDelta { text: delta } => text.push_str(&delta),
            StreamEvent::Finish { reason } => finish = Some(reason),
            _ => {}
        }
    }
    assert_eq!(text, "pong");
    assert_eq!(finish, Some(FinishReason::Stop));
}

#[tokio::test]
async fn a_silent_model_fallback_is_refused() {
    let server = spawn_server(|_| {
        Reply::json(
            200,
            json!({
                "id": "resp-1",
                "model": "sn-default-model",
                "choices": [{"finish_reason": "stop",
                            "message": {"role": "assistant", "content": "wrong"}}]
            })
            .to_string(),
        )
    })
    .await;
    let error = provider(&server.base_url)
        .chat(&credential(), chat_request())
        .await
        .expect_err("fallback");
    assert_eq!(error.kind, ErrorKind::ModelUnavailable);
}

#[tokio::test]
async fn a_streamed_fallback_is_refused_on_the_first_frame() {
    let body = frame(json!({
        "id": "resp-1", "model": "sn-default-model",
        "choices": [{"delta": {"content": "wrong"}, "finish_reason": null}]
    }));
    let server = spawn_server(move |_| Reply::sse(body.clone())).await;
    let mut stream = provider(&server.base_url)
        .chat_stream(&credential(), chat_request())
        .await
        .expect("stream");
    let item = stream
        .next()
        .await
        .expect("first item")
        .expect_err("mismatch");
    assert_eq!(item.kind, ErrorKind::ModelUnavailable);
}

#[tokio::test]
async fn a_json_error_returned_with_200_never_becomes_a_stream() {
    let server = spawn_server(|_| {
        Reply::json(
            200,
            json!({"error":{"code":"user_model_rate_limited","message":"slow down"}}).to_string(),
        )
    })
    .await;
    match provider(&server.base_url)
        .chat_stream(&credential(), chat_request())
        .await
    {
        Ok(_) => panic!("a JSON error body must not become a stream"),
        Err(error) => assert_eq!(error.kind, ErrorKind::RateLimited),
    }
}

/// The chat must send the stored bound device id, not the per-uid derivation.
#[tokio::test]
async fn chat_sends_the_bound_device_when_one_is_stored() {
    let server = spawn_server(|request| match request.path() {
        CHAT => Reply::json(
            200,
            json!({
                "id": "resp-1", "model": "sn-glm-5-3",
                "choices": [{"finish_reason": "stop",
                            "message": {"role": "assistant", "content": "pong"}}]
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let bound = Credential::from_value(json!({
        "access_token": "eyJhbGciOi.eyJ1aWQiOiJ1LTkifQ.sig",
        "uid": "u-1",
        "device_id": "dev661e0f47fa0c97-bound-x",
    }));
    provider(&server.base_url)
        .chat(&bound, chat_request())
        .await
        .expect("chat");
    let sent = &server.requests()[0];
    assert_eq!(
        sent.header("x-client-device-id"),
        Some("dev661e0f47fa0c97-bound-x")
    );
}

#[tokio::test]
async fn points_become_a_credits_snapshot() {
    let server = spawn_server(|request| match request.path() {
        BALANCE => Reply::json(200, json!({"data": {"available_points": 1234}}).to_string()),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let context = ProviderContext {
        account_id: Some("acc-1".into()),
        ..Default::default()
    };
    let snapshot = provider(&server.base_url)
        .quota_with_context(&context, &credential())
        .await
        .expect("quota");
    assert_eq!(snapshot.account_id, "acc-1");
    assert_eq!(snapshot.remaining, Some(1234.0));
}

#[tokio::test]
async fn exhausted_points_are_classified_before_the_body_is_parsed() {
    let server = spawn_server(|_| Reply::json(402, r#"{"message":"no points"}"#)).await;
    let error = provider(&server.base_url)
        .quota_with_context(&ProviderContext::default(), &credential())
        .await
        .expect_err("exhausted");
    assert_eq!(error.kind, ErrorKind::QuotaExhausted);
}

/// Dropping the returned stream must cancel the upstream connection, not leave
/// it running to completion. The mock server records a failed follow-up write
/// as a real client-side disconnect.
#[tokio::test]
async fn dropping_the_stream_cancels_the_upstream_connection() {
    let body = [
        frame(json!({
            "id": "resp-1", "model": "sn-glm-5-3",
            "choices": [{"delta": {"content": "po"}, "finish_reason": null}]
        })),
        frame(json!({
            "choices": [{"delta": {"content": "ng"}, "finish_reason": "stop"}]
        })),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    // Flush the first frame, then hold the rest open: a cancelled stream never
    // reads it, so the server's follow-up write fails.
    let split = body.find("\n\n").map(|at| at + 2).expect("frame boundary");
    let server = spawn_server(move |_| {
        Reply::sse_stalled(body.clone(), split, std::time::Duration::from_secs(5))
    })
    .await;

    let mut stream = provider(&server.base_url)
        .chat_stream(&credential(), chat_request())
        .await
        .expect("stream");
    // Read until the first payload frame; `Start` may precede it.
    let mut saw_text = false;
    for _ in 0..4 {
        match stream.next().await {
            Some(Ok(StreamEvent::TextDelta { .. })) => {
                saw_text = true;
                break;
            }
            Some(Ok(_)) => continue,
            Some(Err(error)) => panic!("unexpected error: {}", error.message),
            None => break,
        }
    }
    assert!(
        saw_text,
        "the first payload frame must arrive before cancelling"
    );
    drop(stream);

    // The server should observe the close well before its 5 s pause ends.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while server.disconnects() == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        server.disconnects(),
        1,
        "dropping the stream must close the upstream connection"
    );
}

/// A pair inside the refresh window is rotated before use and persisted through
/// CAS, the same way Lingxi/DuMate do it. The chat then carries the new token.
#[tokio::test]
async fn an_expiring_pair_is_rotated_and_persisted_before_use() {
    let server = spawn_server(|request| match request.path() {
        REFRESH => Reply::json(
            200,
            json!({
                "code": 0,
                "data": {
                    "access_token": "new-access",
                    "refresh_token": "new-refresh",
                    "expires_at": (chrono::Utc::now().timestamp() + 3600) * 1000
                }
            })
            .to_string(),
        ),
        CHAT => Reply::json(
            200,
            json!({
                "id": "resp-1", "model": "sn-glm-5-3",
                "choices": [{"finish_reason": "stop",
                            "message": {"role": "assistant", "content": "pong"}}]
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let store = std::sync::Arc::new(MemoryStore::new(expiring_credential()));
    let provider = provider(&server.base_url).with_credentials_store(store.clone());
    let request = ChatRequest::new(
        "sn-glm-5-3",
        vec![ChatMessage::new(
            MessageRole::User,
            vec![ContentBlock::text("hello")],
        )],
    );
    provider
        .chat_with_context(&account_context(), &expiring_credential(), request)
        .await
        .expect("chat");
    assert_eq!(store.updates.load(Ordering::SeqCst), 1, "refresh persisted");
    let (stored, revision) = store
        .load_credential("acc-1")
        .await
        .expect("load")
        .expect("some");
    assert_eq!(revision, 1);
    assert_eq!(stored.get("access_token"), Some("new-access"));
    assert_eq!(stored.get("refresh_token"), Some("new-refresh"));
    // The upstream chat saw the rotated token, not the old one.
    let chat = server
        .requests()
        .into_iter()
        .find(|sent| sent.path() == CHAT)
        .expect("chat request");
    assert_eq!(chat.header("authorization"), Some("Bearer new-access"));
}

/// A refresh that mints a nearly-expired ticket is the IAM ceiling: the account
/// is marked capped and asked to re-login rather than refreshed forever.
#[tokio::test]
async fn a_capped_iam_session_is_reported_not_refreshed_again() {
    let server = spawn_server(|request| match request.path() {
        REFRESH => Reply::json(
            200,
            json!({
                "code": 0,
                "data": {
                    "access_token": "short",
                    "refresh_token": "short-r",
                    "expires_at": (chrono::Utc::now().timestamp() + 60) * 1000
                }
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let store = std::sync::Arc::new(MemoryStore::new(expiring_credential()));
    let provider = provider(&server.base_url).with_credentials_store(store.clone());
    let request = ChatRequest::new(
        "sn-glm-5-3",
        vec![ChatMessage::new(
            MessageRole::User,
            vec![ContentBlock::text("hi")],
        )],
    );
    let error = provider
        .chat_with_context(&account_context(), &expiring_credential(), request)
        .await
        .expect_err("capped");
    assert_eq!(error.kind, ErrorKind::AuthExpired);
    let (stored, _) = store
        .load_credential("acc-1")
        .await
        .expect("load")
        .expect("some");
    assert_eq!(
        stored
            .to_json()
            .get("session_capped")
            .and_then(Value::as_bool),
        Some(true)
    );
}

/// A browser JWT (no refresh token) is used as-is until it expires; an expired
/// one is reported honestly instead of being refreshed.
#[tokio::test]
async fn a_browser_jwt_without_a_refresh_token_is_used_until_expired() {
    let soon = chrono::Utc::now().timestamp() + 3600;
    let credential = Credential::from_value(json!({
        "access_token": "eyJhbGciOi.eyJ1aWQiOiJ1LTkifQ.sig",
        "uid": "u-9",
        "expires_at": soon,
    }));
    let server = spawn_server(|request| match request.path() {
        CHAT => Reply::json(
            200,
            json!({
                "id": "resp-1", "model": "sn-glm-5-3",
                "choices": [{"finish_reason": "stop",
                            "message": {"role": "assistant", "content": "ok"}}]
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let request = ChatRequest::new(
        "sn-glm-5-3",
        vec![ChatMessage::new(
            MessageRole::User,
            vec![ContentBlock::text("hi")],
        )],
    );
    // Inside the refresh window but no refresh token: still usable (not expired).
    provider(&server.base_url)
        .chat_with_context(&account_context(), &credential, request)
        .await
        .expect("chat works while valid");
}
