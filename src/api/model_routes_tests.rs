//! Alias + multi-target routing over the real Axum router.
//!
//! Two mock provider instances expose the same native model id. Nothing here
//! touches a network or a real credential.

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{router, ApiKeyAuth, ApiState};
use crate::config::Region;
use crate::model_service::{create_target, ModelRouteService};
use crate::providers::{
    FaultInjection, FaultMode, MockConfig, MockProvider, MockReply, ProviderRegistry, UpstreamModel,
};
use crate::storage::Storage;

const KEY: &str = "routes-test-key";

struct RoutesApp {
    app: Router,
    registry: Arc<ProviderRegistry>,
    catalog: crate::api::ModelCatalog,
    storage: Storage,
}

async fn routes_app() -> RoutesApp {
    routes_app_with_cn("from-cn", None).await
}

async fn routes_app_with_cn_fault(fault: Option<FaultInjection>) -> RoutesApp {
    routes_app_with_cn("from-cn", fault).await
}

async fn routes_app_with_cn(reply: &str, fault: Option<FaultInjection>) -> RoutesApp {
    let mut cn_config = MockConfig {
        id: "mock-cn".into(),
        models: vec![UpstreamModel::new("shared")],
        reply: MockReply::fixed(reply),
        ..MockConfig::default()
    };
    if let Some(fault) = fault {
        cn_config = cn_config.with_fault(fault);
    }
    let cn = Arc::new(MockProvider::new(cn_config));
    let intl = Arc::new(MockProvider::new(MockConfig {
        id: "mock-intl".into(),
        region: Region::Intl,
        models: vec![UpstreamModel::new("shared")],
        reply: MockReply::fixed("from-intl"),
        ..MockConfig::default()
    }));
    let registry = Arc::new(ProviderRegistry::new());
    registry.register(cn).expect("register cn");
    registry.register(intl).expect("register intl");
    let catalog = super::ModelCatalog::discover(
        &registry,
        &crate::accounts::Credential::from_value(json!({})),
    )
    .await;
    let storage = Storage::open_memory().await.expect("storage");
    let service = Arc::new(ModelRouteService::new(storage.clone()));
    let state = ApiState::new(
        Arc::clone(&registry),
        catalog.clone(),
        ApiKeyAuth::new(vec![KEY.to_string()]).expect("key"),
    )
    .with_model_routes(service, storage.clone());
    RoutesApp {
        app: router(state),
        registry,
        catalog,
        storage,
    }
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Vec<u8>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    (status, body.to_vec())
}

fn chat(model: &str) -> Request<Body> {
    chat_with(model, "hi")
}

fn chat_with(model: &str, text: &str) -> Request<Body> {
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": text}],
    });
    Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request")
}

async fn reply_text(harness: &RoutesApp, model: &str, text: &str) -> String {
    let (status, body) = send(&harness.app, chat_with(model, text)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("json");
    body["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn duplicate_native_ids_are_ambiguous_until_disambiguated() {
    let harness = routes_app().await;
    let (status, body) = send(&harness.app, chat("shared")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).expect("json");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("several providers"), "{message}");
    assert!(message.contains("mock-cn") && message.contains("mock-intl"));

    let (status, body) = send(&harness.app, chat("mock-intl::shared")).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(body["model"], "shared");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        Value::String("from-intl".into())
    );
}

async fn add_target(
    harness: &RoutesApp,
    alias: &str,
    provider: &str,
    upstream: &str,
    priority: i64,
    capabilities: Value,
) {
    create_target(
        &harness.storage,
        &harness.registry,
        &harness.catalog,
        crate::model_service::NewTarget {
            alias: alias.to_string(),
            provider: provider.to_string(),
            upstream_model: upstream.to_string(),
            display_name: None,
            priority,
            weight: 1,
            capabilities,
        },
    )
    .await
    .expect("create target");
}

async fn add_weighted_target(
    harness: &RoutesApp,
    alias: &str,
    provider: &str,
    upstream: &str,
    priority: i64,
    weight: u32,
) {
    create_target(
        &harness.storage,
        &harness.registry,
        &harness.catalog,
        crate::model_service::NewTarget {
            alias: alias.to_string(),
            provider: provider.to_string(),
            upstream_model: upstream.to_string(),
            display_name: None,
            priority,
            weight,
            capabilities: Value::Null,
        },
    )
    .await
    .expect("create target");
}

#[tokio::test]
async fn alias_routes_by_priority_and_echoes_the_alias() {
    let harness = routes_app().await;
    add_target(
        &harness,
        "coding-auto",
        "mock-intl",
        "shared",
        0,
        Value::Null,
    )
    .await;
    add_target(
        &harness,
        "coding-auto",
        "mock-cn",
        "shared",
        10,
        Value::Null,
    )
    .await;

    let (status, body) = send(&harness.app, chat("coding-auto")).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(body["model"], "coding-auto");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        Value::String("from-cn".into())
    );
}

#[tokio::test]
async fn a_failing_target_falls_through_to_the_next_one() {
    let harness = routes_app().await;
    // The first target names a model the provider does not serve; that is a
    // safe pre-content failure, so the next target must be tried.
    add_target(
        &harness,
        "fallback",
        "mock-cn",
        "missing-model",
        10,
        Value::Null,
    )
    .await;
    add_target(&harness, "fallback", "mock-intl", "shared", 0, Value::Null).await;
    let (status, body) = send(&harness.app, chat("fallback")).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        Value::String("from-intl".into())
    );
}

#[tokio::test]
async fn an_error_in_the_first_sse_frame_falls_through_to_the_next_target() {
    // Qoder (112), JoyCode and Comate all accept the request, start the SSE
    // body, and only then report a request-level refusal. The alias must not
    // surface that frame to the client when a healthy target remains.
    let harness = routes_app_with_cn_fault(Some(
        FaultInjection::new(FaultMode::UpstreamServer).after_events(1),
    ))
    .await;
    add_target(
        &harness,
        "mix-fallback",
        "mock-cn",
        "shared",
        10,
        Value::Null,
    )
    .await;
    add_target(
        &harness,
        "mix-fallback",
        "mock-intl",
        "shared",
        0,
        Value::Null,
    )
    .await;

    let body = json!({
        "model": "mix-fallback",
        "messages": [{"role": "user", "content": "hi"}],
        "stream": true,
    });
    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let (status, body) = send(&harness.app, request).await;
    assert_eq!(status, StatusCode::OK);
    let body = String::from_utf8_lossy(&body);
    assert!(!body.contains("upstream_error"), "{body}");
    let text: String = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|frame| *frame != "[DONE]")
        .filter_map(|frame| serde_json::from_str::<Value>(frame).ok())
        .filter_map(|frame| {
            frame["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(text, "from-intl");
}

#[tokio::test]
async fn an_empty_completion_falls_through_to_the_next_target() {
    // Qoder/JoyCode can answer HTTP 200 with a terminal frame and no content.
    // Relaying that as success makes the client show an empty turn ("it just
    // stopped"); the alias must try the next target instead.
    let harness = routes_app_with_cn("", None).await;
    add_target(
        &harness,
        "empty-fallback",
        "mock-cn",
        "shared",
        10,
        Value::Null,
    )
    .await;
    add_target(
        &harness,
        "empty-fallback",
        "mock-intl",
        "shared",
        0,
        Value::Null,
    )
    .await;

    let body = json!({
        "model": "empty-fallback",
        "messages": [{"role": "user", "content": "hi"}],
        "stream": true,
    });
    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let (status, body) = send(&harness.app, request).await;
    assert_eq!(status, StatusCode::OK);
    let body = String::from_utf8_lossy(&body);
    assert!(!body.contains("empty completion"), "{body}");
    let text: String = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|frame| *frame != "[DONE]")
        .filter_map(|frame| serde_json::from_str::<Value>(frame).ok())
        .filter_map(|frame| {
            frame["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(text, "from-intl");
}

#[tokio::test]
async fn an_empty_non_streaming_completion_falls_through_to_the_next_target() {
    let harness = routes_app_with_cn("", None).await;
    add_target(
        &harness,
        "empty-json-fallback",
        "mock-cn",
        "shared",
        10,
        Value::Null,
    )
    .await;
    add_target(
        &harness,
        "empty-json-fallback",
        "mock-intl",
        "shared",
        0,
        Value::Null,
    )
    .await;

    let body = json!({
        "model": "empty-json-fallback",
        "messages": [{"role": "user", "content": "hi"}],
        "stream": false,
    });
    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let (status, body) = send(&harness.app, request).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        Value::String("from-intl".into())
    );
}

#[tokio::test]
async fn capability_gaps_refuse_instead_of_routing_tools_to_a_models_that_lacks_them() {
    let harness = routes_app().await;
    add_target(
        &harness,
        "no-tools",
        "mock-cn",
        "shared",
        0,
        json!({"tools": false}),
    )
    .await;
    let body = json!({
        "model": "no-tools",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{
            "type": "function",
            "function": {"name": "f", "parameters": {"type": "object"}}
        }]
    });
    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let (status, body) = send(&harness.app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).expect("json");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("tool calling"), "{message}");
}

#[tokio::test]
async fn an_alias_cannot_shadow_a_native_model_id() {
    let harness = routes_app().await;
    let error = create_target(
        &harness.storage,
        &harness.registry,
        &harness.catalog,
        crate::model_service::NewTarget {
            alias: "shared".into(),
            provider: "mock-cn".into(),
            upstream_model: "shared".into(),
            display_name: None,
            priority: 0,
            weight: 1,
            capabilities: Value::Null,
        },
    )
    .await
    .expect_err("alias must not shadow a native id");
    assert!(error.message.contains("conflicts with a native model id"));
}

#[tokio::test]
async fn same_priority_targets_are_spread_by_session() {
    let harness = routes_app().await;
    add_target(&harness, "spread", "mock-cn", "shared", 0, Value::Null).await;
    add_target(&harness, "spread", "mock-intl", "shared", 0, Value::Null).await;

    let mut cn = 0;
    let mut intl = 0;
    for index in 0..120 {
        match reply_text(&harness, "spread", &format!("task {index}"))
            .await
            .as_str()
        {
            "from-cn" => cn += 1,
            "from-intl" => intl += 1,
            other => panic!("unexpected reply {other}"),
        }
    }
    assert!(cn > 40 && intl > 40, "cn={cn} intl={intl}");
}

#[tokio::test]
async fn one_session_keeps_its_target_inside_a_tier() {
    let harness = routes_app().await;
    add_target(&harness, "pinned", "mock-cn", "shared", 0, Value::Null).await;
    add_target(&harness, "pinned", "mock-intl", "shared", 0, Value::Null).await;

    let first = reply_text(&harness, "pinned", "conversation opener").await;
    assert!(first == "from-cn" || first == "from-intl", "{first}");
    for _ in 0..5 {
        assert_eq!(
            reply_text(&harness, "pinned", "conversation opener").await,
            first
        );
    }
}

#[tokio::test]
async fn weights_decide_the_share_inside_a_tier() {
    let harness = routes_app().await;
    add_weighted_target(&harness, "weighted", "mock-cn", "shared", 0, 3).await;
    add_weighted_target(&harness, "weighted", "mock-intl", "shared", 0, 1).await;

    let mut cn = 0;
    let mut intl = 0;
    for index in 0..240 {
        match reply_text(&harness, "weighted", &format!("job {index}"))
            .await
            .as_str()
        {
            "from-cn" => cn += 1,
            "from-intl" => intl += 1,
            other => panic!("unexpected reply {other}"),
        }
    }
    assert!(cn > 140 && intl > 30, "cn={cn} intl={intl}");
}

#[tokio::test]
async fn model_listing_includes_usable_aliases() {
    let harness = routes_app().await;
    add_target(&harness, "coding-auto", "mock-cn", "shared", 0, Value::Null).await;
    let request = Request::builder()
        .method("GET")
        .uri("/v1/models")
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Body::empty())
        .expect("request");
    let (status, body) = send(&harness.app, request).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).expect("json");
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("list")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(ids.contains(&"coding-auto"));
    assert!(ids.contains(&"shared"));
}
