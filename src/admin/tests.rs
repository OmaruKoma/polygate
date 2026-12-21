//! Admin panel integration tests over the real Axum router.
//!
//! All upstream interaction uses the deterministic mock server; no test reaches
//! the real CodeArts portal or STS.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use crate::account_service::AccountService;
use crate::accounts::NewAccount;
use crate::api::ModelCatalog;
use crate::checkin::{CheckinService, MockCheckinExecutor, MockQuotaRefreshHook};
use crate::config::{Config, ProviderKind, Region};
use crate::providers::qoder::auth::QoderAuthClient;
use crate::providers::qwenwork::login::QwenworkAuthClient;
use crate::providers::trae::auth::TraeAuthClient;
use crate::providers::workbuddy::auth::WorkbuddyAuthClient;
use crate::providers::ProviderRegistry;
use crate::security::SecretBox;
use crate::storage::Storage;
use crate::test_support::{spawn_server, Reply, Server};

use super::{router, AdminState};

const KEY: &str = "admin-test-key-0123456789";
const PASSWORD: &str = "correct horse battery staple";

struct Harness {
    _dir: TempDir,
    app: Router,
    state: AdminState,
    storage: Storage,
    secret_box: Arc<SecretBox>,
}

async fn harness(sts_url: &str, flow_ttl_secs: u64) -> Harness {
    harness_with(sts_url, flow_ttl_secs, false).await
}

async fn harness_with(sts_url: &str, flow_ttl_secs: u64, secure_cookie: bool) -> Harness {
    let dir = TempDir::new().expect("temp dir");
    let secure = if secure_cookie {
        "secure_cookie = true"
    } else {
        ""
    };
    let body = format!(
        r#"
[server]
listen = "127.0.0.1:0"

[auth]
api_keys = ["{KEY}"]
admin_session_ttl_hours = 1

[logging]
level = "error"

[admin]
redirect_url = "http://127.0.0.1:8787/oauth/callback"
flow_ttl_secs = {flow_ttl_secs}
codearts_cn_portal_url = "{sts_url}"
codearts_intl_portal_url = "{sts_url}"
codearts_sts_url = "{sts_url}"
{secure}

[[providers]]
kind = "mock"
region = "cn"
enabled = true
"#
    );
    let path = dir.path().join("config.toml");
    std::fs::write(&path, body).expect("write config");
    let config = Config::load_with_env(Some(&path), Some(dir.path().to_path_buf()), |_| None)
        .expect("config");
    let storage = Storage::open_file(dir.path().join("polygate.db"), 4)
        .await
        .expect("storage");
    let secret_box = Arc::new(SecretBox::from_master_key(&[9u8; 32]).expect("key"));
    let accounts = AccountService::new(storage.clone(), Arc::clone(&secret_box));
    let registry = Arc::new(ProviderRegistry::new());
    let checkin = CheckinService::new(
        storage.clone(),
        accounts.clone(),
        Arc::new(MockCheckinExecutor::new()),
        Arc::new(MockQuotaRefreshHook::new()),
    );
    let mut state = AdminState::new(
        &config,
        8787,
        storage.clone(),
        accounts,
        registry,
        crate::api::CatalogHandle::new(ModelCatalog::new(Vec::new())),
        checkin,
        Arc::clone(&secret_box),
    );
    state.key_auth =
        Arc::new(crate::api::ApiKeyAuth::new(vec![KEY.to_string()]).expect("admin harness key"));
    Harness {
        _dir: dir,
        app: router(state.clone()),
        state,
        storage,
        secret_box,
    }
}

fn peer_loopback() -> ConnectInfo<SocketAddr> {
    ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 45678)))
}

fn peer_remote() -> ConnectInfo<SocketAddr> {
    ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 45678)))
}

/// Rebuild the harness with a mock Qoder OpenAPI/website. CodeArts still points
/// at the same server, which is harmless because these tests never start a
/// CodeArts flow.
async fn harness_qoder(base: &str) -> Harness {
    let mut harness = harness(base, 600).await;
    harness.state.qoder_auth =
        QoderAuthClient::with_base_urls(harness.state.http.clone(), base, base);
    harness.app = router(harness.state.clone());
    harness
}

/// Rebuild the harness with a mock TRAE OAuth host.
async fn harness_trae(base: &str) -> Harness {
    let mut harness = harness(base, 600).await;
    harness.state.trae_auth = TraeAuthClient::with_base(harness.state.http.clone(), base);
    harness.app = router(harness.state.clone());
    harness
}

/// Rebuild the harness with a mock QwenWork OAuth host.
async fn harness_qwenwork(base: &str) -> Harness {
    let mut harness = harness(base, 600).await;
    harness.state.qwenwork_auth = QwenworkAuthClient::with_base(harness.state.http.clone(), base);
    harness.app = router(harness.state.clone());
    harness
}

/// Rebuild the harness with a JoyCode provider whose catalogue points at a mock
/// server, so the flow's pre-store probe is exercised without a network.
async fn harness_joycode(base: &str) -> Harness {
    let mut harness = harness(base, 600).await;
    let provider = crate::providers::joycode::JoycodeProvider::with_base(
        "joycode-cn",
        Region::Cn,
        crate::config::Verification::Experimental,
        harness.state.http.clone(),
        base,
    );
    harness
        .state
        .registry
        .register(Arc::new(provider))
        .expect("register joycode");
    harness.app = router(harness.state.clone());
    harness
}

/// Mock JoyCode catalogue: a POST to the model-list function returns one model.
async fn joycode_model_server() -> Server {
    spawn_server(|request| {
        if request.method == "POST" && request.target.contains("joycode_modelList") {
            Reply::json(
                200,
                json!({
                    "code": 0,
                    "data": [{
                        "chatApiModel": "GLM-5.3-agent",
                        "label": "GLM 5.3",
                        "maxTotalTokens": 200000,
                        "respMaxTokens": 32000
                    }]
                })
                .to_string(),
            )
        } else {
            Reply::json(404, "{}")
        }
    })
    .await
}

/// Rebuild the harness with a Raccoon provider whose catalogue points at a mock,
/// and route the code exchange at the same mock base.
async fn harness_raccoon(base: &str) -> Harness {
    let mut harness = harness(base, 600).await;
    harness.state.raccoon_auth_base = base.to_string();
    let provider = crate::providers::raccoon::RaccoonProvider::with_base(
        "raccoon-cn",
        Region::Cn,
        crate::config::Verification::Experimental,
        harness.state.http.clone(),
        base,
    );
    harness
        .state
        .registry
        .register(Arc::new(provider))
        .expect("register raccoon");
    harness.app = router(harness.state.clone());
    harness
}

/// Mock Raccoon: code exchange, catalogue, and the page-visit probe.
async fn raccoon_server() -> Server {
    spawn_server(|request| match (request.method.as_str(), request.path()) {
        ("POST", "/api/web/auth/v1/login_with_authorization_code") => {
            if request.body.contains("good-code") {
                Reply::json(
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "access_token": "rc-access-secret",
                            "refresh_token": "rc-refresh-secret"
                        }
                    })
                    .to_string(),
                )
            } else {
                Reply::json(
                    400,
                    json!({"code": 200035, "message": "authorization code not found"}).to_string(),
                )
            }
        }
        ("GET", "/api/web/llm/v2/model_catalog") => Reply::json(
            200,
            json!({
                "data": {"categories": [{"models": [{"name": "raccoon-chat"}]}]}
            })
            .to_string(),
        ),
        ("GET", "/api/web/auth/v1/user_info") => Reply::json(
            200,
            json!({
                "data": {"trusted_device": {"device_id": "dev-1", "session_id": "web-1"}}
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await
}

/// Rebuild the harness with a Loomy provider whose catalogue points at a mock,
/// and route the three-hop login at the same mock base.
async fn harness_loomy(base: &str) -> Harness {
    let mut harness = harness(base, 600).await;
    harness.state.loomy_auth_base = base.to_string();
    let provider = crate::providers::loomy::LoomyProvider::with_base(
        "loomy-cn",
        Region::Cn,
        crate::config::Verification::Experimental,
        harness.state.http.clone(),
        base,
    );
    harness
        .state
        .registry
        .register(Arc::new(provider))
        .expect("register loomy");
    harness.app = router(harness.state.clone());
    harness
}

/// Mock Loomy: desktop/requests → authorizeUrl; desktop/token → Set-Cookie;
/// model-session → {session}; and the model gateway `/models`.
async fn loomy_server() -> Server {
    spawn_server(|request| match (request.method.as_str(), request.path()) {
        ("POST", "/api/auth/desktop/requests") => Reply::json(
            200,
            json!({
                "success": true,
                "data": {
                    "requestId": "lm-req",
                    "authorizeUrl": "https://loomy.xunfei.cn/auth/desktop/authorize?request_id=lm-req",
                    "expiresIn": 600
                }
            })
            .to_string(),
        ),
        ("POST", "/api/auth/desktop/token") => {
            if request.body.contains("good-code") {
                Reply::json(200, json!({"success": true, "data": {}}).to_string())
                    .with_header("set-cookie", "LOOMY_SESSION=web-1; Path=/; HttpOnly")
            } else {
                Reply::json(
                    401,
                    json!({"success": false, "code": "UNAUTHENTICATED"}).to_string(),
                )
            }
        }
        ("POST", "/api/workspace/auth/model-session") => {
            if request.header("cookie").unwrap_or("").contains("LOOMY_SESSION=web-1") {
                Reply::json(
                    200,
                    json!({"success": true, "data": {"session": "lm-session-secret", "userId": "u1"}})
                        .to_string(),
                )
            } else {
                Reply::json(
                    401,
                    json!({"success": false, "code": "UNAUTHENTICATED"}).to_string(),
                )
            }
        }
        ("GET", "/api/v1/models") => Reply::json(
            200,
            json!({"object": "list", "data": [{"id": "spark-x2.6", "name": "Spark X2.6"}]})
                .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await
}

/// Mock QwenWork token endpoint. It accepts only the real code and echoes the
/// public-client shape (`access_token` / `refresh_token` / `expires_in`).
async fn qwenwork_oauth_server() -> Server {
    spawn_server(|request| {
        if request.method != "POST" {
            return Reply::json(404, "{}");
        }
        if request.path() != "/auth/oauth/token" && request.path() != "/oauth2/token" {
            return Reply::json(404, "{}");
        }
        if !request.body.contains("code=good-code") {
            return Reply::json(
                400,
                json!({"error": "invalid_grant", "error_description": "code is invalid"})
                    .to_string(),
            );
        }
        // The exchange must repeat the exact redirect URI the authorize step sent.
        if !request
            .body
            .contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8787%2Foauth%2Fcallback")
        {
            return Reply::json(
                400,
                json!({"error": "invalid_grant", "error_description": "redirect mismatch"})
                    .to_string(),
            );
        }
        Reply::json(
            200,
            json!({
                "access_token": "at-qwenwork-secret",
                "refresh_token": "ory_rt_qwenwork-secret",
                "expires_in": 604800
            })
            .to_string(),
        )
    })
    .await
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Option<Value>,
    peer: ConnectInfo<SocketAddr>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    send_origin(
        app,
        method,
        path,
        "http://127.0.0.1:8787",
        headers,
        body,
        peer,
    )
    .await
}

async fn send_origin(
    app: &Router,
    method: Method,
    path: &str,
    origin: &str,
    headers: Vec<(&str, String)>,
    body: Option<Value>,
    peer: ConnectInfo<SocketAddr>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1:8787")
        .header(header::ORIGIN, origin);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let request = builder
        .extension(peer)
        .body(match body {
            Some(value) => Body::from(serde_json::to_vec(&value).unwrap()),
            None => Body::empty(),
        })
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    (status, headers, bytes)
}

fn json_body(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

fn session_cookie(headers: &HeaderMap) -> String {
    headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_string()
}

struct Session {
    cookie: String,
    csrf: String,
}

async fn setup(app: &Router) -> (Session, String) {
    let (status, headers, body) = send(
        app,
        Method::POST,
        "/admin/api/setup",
        vec![("content-type", "application/json".into())],
        Some(json!({"password": PASSWORD})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body = json_body(&body);
    let session = Session {
        cookie: session_cookie(&headers),
        csrf: body["csrf_token"].as_str().expect("csrf").to_string(),
    };
    let recovery = body["recovery_code"]
        .as_str()
        .expect("recovery")
        .to_string();
    (session, recovery)
}

async fn authed(
    app: &Router,
    session: &Session,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let headers = vec![
        ("cookie", session.cookie.clone()),
        ("x-csrf-token", session.csrf.clone()),
        ("content-type", "application/json".into()),
    ];
    let (status, _, bytes) = send(app, method, path, headers, body, peer_loopback()).await;
    (status, json_body(&bytes))
}

async fn authed_get(app: &Router, session: &Session, path: &str) -> (StatusCode, Value) {
    let headers = vec![("cookie", session.cookie.clone())];
    let (status, _, bytes) = send(app, Method::GET, path, headers, None, peer_loopback()).await;
    (status, json_body(&bytes))
}

async fn sts_server() -> Server {
    spawn_server(|request| match (request.method.as_str(), request.path()) {
        ("POST", "/v1/oauth2/tokens") => {
            if request.body.contains("code=good-code") {
                Reply::json(
                    200,
                    json!({
                        "credentials": {
                            "access_key_id": "AK-SECRET",
                            "secret_access_key": "SK-SECRET",
                            "security_token": "STS-SECRET",
                            "expiration": "2030-01-01T00:00:00Z"
                        },
                        "refresh_token": "REFRESH-SECRET"
                    })
                    .to_string(),
                )
            } else {
                Reply::json(401, r#"{"error":"invalid_grant"}"#)
            }
        }
        ("GET", "/v5/caller-identity") => Reply::json(
            200,
            json!({
                "account_id": "domain-1",
                "principal_id": "user-1",
                "principal_urn": "urn:huawei:iam::domain-1:user/alice"
            })
            .to_string(),
        ),
        _ => Reply::json(404, "{}"),
    })
    .await
}

async fn start_flow(app: &Router, session: &Session, region: &str, name: &str) -> Value {
    let (status, body) = authed(
        app,
        session,
        Method::POST,
        "/admin/api/auth/codearts/start",
        Some(json!({"region": region, "name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn complete_flow(app: &Router, code: &str) -> String {
    let (status, _, bytes) = send(
        app,
        Method::GET,
        &format!("/oauth/callback?code={code}"),
        vec![],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    String::from_utf8_lossy(&bytes).into_owned()
}

#[tokio::test]
async fn first_run_setup_then_login_and_cookie_flags() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;

    let (status, _, body) = send(
        &harness.app,
        Method::GET,
        "/admin/api/bootstrap",
        vec![],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["initialized"], false);

    let (session, recovery) = setup(&harness.app).await;
    assert!(recovery.starts_with("pgrec-"));
    let (status, _, body) = send(
        &harness.app,
        Method::GET,
        "/admin/api/bootstrap",
        vec![],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["initialized"], true);

    let (status, headers, body) = send(
        &harness.app,
        Method::POST,
        "/admin/api/login",
        vec![("content-type", "application/json".into())],
        Some(json!({"username": "admin", "password": PASSWORD})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let cookie = headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));
    assert!(cookie.contains("Path=/admin"));
    assert!(!cookie.contains("Secure"));

    let (status, body) = authed_get(&harness.app, &session, "/admin/api/session").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["username"], "admin");
}

#[tokio::test]
async fn wrong_password_is_generic_and_rate_limited() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    setup(&harness.app).await;

    for _ in 0..5 {
        let (status, _, body) = send(
            &harness.app,
            Method::POST,
            "/admin/api/login",
            vec![("content-type", "application/json".into())],
            Some(json!({"username": "admin", "password": "definitely wrong password"})),
            peer_loopback(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!String::from_utf8_lossy(&body).contains(PASSWORD));
    }
    let (status, headers, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/login",
        vec![("content-type", "application/json".into())],
        Some(json!({"username": "admin", "password": PASSWORD})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key(header::RETRY_AFTER));
}

#[tokio::test]
async fn admin_api_requires_session_and_csrf() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;

    let (status, _, _) = send(
        &harness.app,
        Method::GET,
        "/admin/api/accounts",
        vec![],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A gateway API key must never grant admin access.
    let (status, _, _) = send(
        &harness.app,
        Method::GET,
        "/admin/api/accounts",
        vec![("authorization", format!("Bearer {KEY}"))],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (session, _) = setup(&harness.app).await;

    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/accounts",
        vec![
            ("cookie", session.cookie.clone()),
            ("content-type", "application/json".into()),
        ],
        Some(json!({"region": "cn", "name": "No CSRF"})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/accounts",
        vec![
            ("cookie", session.cookie.clone()),
            ("x-csrf-token", "wrong".into()),
            ("content-type", "application/json".into()),
        ],
        Some(json!({"region": "cn", "name": "Wrong CSRF"})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn setup_is_limited_to_loopback() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/setup",
        vec![("content-type", "application/json".into())],
        Some(json!({"password": PASSWORD})),
        peer_remote(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/setup",
        vec![("content-type", "application/json".into())],
        Some(json!({"password": "short"})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn setup_behind_a_same_host_proxy_is_still_rejected() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let request = Request::builder()
        .method(Method::POST)
        .uri("/admin/api/setup")
        .header(header::HOST, "polygate.example.com")
        .header(header::ORIGIN, "https://polygate.example.com")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(peer_loopback())
        .body(Body::from(
            serde_json::to_vec(&json!({"password": PASSWORD})).unwrap(),
        ))
        .unwrap();
    let response = harness.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn codearts_authorization_creates_one_encrypted_account() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let flow = start_flow(&harness.app, &session, "cn", "Primary").await;
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();
    let authorize = flow["authorize_url"].as_str().expect("authorize url");
    assert!(authorize.contains("/portal/authorize?"));
    assert!(authorize.contains("client_id=codearts-snap"));
    assert!(authorize.contains("code_challenge_method=SHA-256"));
    assert!(
        authorize.contains("auth_callback_url=http%3A%2F%2F127.0.0.1%3A8787%2Foauth%2Fcallback")
    );

    let page = complete_flow(&harness.app, "good-code").await;
    assert!(page.contains("data-success=\"true\""));

    let (status, body) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/codearts/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "succeeded");
    let account_id = body["account_id"].as_str().expect("account id").to_string();

    let (status, body) = authed_get(
        &harness.app,
        &session,
        "/admin/api/accounts?kind=codearts&region=cn",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["items"][0]["id"], account_id);
    assert_eq!(body["items"][0]["credential"]["present"], true);
    assert_eq!(body["items"][0]["auth_status"], "valid");
    assert_eq!(body["items"][0]["external_id"], "codearts:cn:user-1");

    let requests = upstream.requests();
    let token = requests
        .iter()
        .find(|request| request.path() == "/v1/oauth2/tokens")
        .expect("token request");
    assert!(token.header("DPoP").is_some());
    assert!(token.body.contains("code_verifier"));
    assert!(token.body.contains("redirect_uri"));
    let identity = requests
        .iter()
        .find(|request| request.path() == "/v5/caller-identity")
        .expect("identity request");
    assert!(identity
        .header("Authorization")
        .is_some_and(|value| value.starts_with("SDK-HMAC-SHA256")));

    let raw = harness
        .storage
        .credentials()
        .raw_payload(&account_id)
        .await
        .unwrap()
        .expect("ciphertext");
    assert!(raw.starts_with("v1:"));
    assert!(!raw.contains("SK-SECRET"));
    assert!(!raw.contains("STS-SECRET"));
    let stored = harness
        .storage
        .credentials()
        .load(&harness.secret_box, &account_id)
        .await
        .unwrap()
        .expect("credential");
    assert_eq!(stored.get("domain_id"), Some("domain-1"));
    assert!(stored.get("code_verifier").is_some());
    assert!(stored.to_json().get("dpop_private_jwk").is_some());
}

#[tokio::test]
async fn failed_authorization_creates_no_account() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;
    let flow = start_flow(&harness.app, &session, "cn", "Broken").await;
    let flow_id = flow["flow_id"].as_str().unwrap().to_string();

    let page = complete_flow(&harness.app, "bad-code").await;
    assert!(page.contains("data-success=\"false\""));

    let (status, body) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/codearts/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "failed");
    assert!(!body["error"]
        .as_str()
        .unwrap_or_default()
        .contains("SK-SECRET"));

    let (_, body) = authed_get(&harness.app, &session, "/admin/api/accounts").await;
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn codearts_paste_completes_a_flow_for_a_remote_browser() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let flow = start_flow(&harness.app, &session, "cn", "Remote").await;
    let flow_id = flow["flow_id"].as_str().unwrap().to_string();
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/codearts/{flow_id}/complete"),
        Some(json!({
            "url": "http://127.0.0.1:8787/oauth/callback?code=good-code&state=opaque"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "succeeded");
    assert!(body["account_id"].as_str().is_some());

    // A bare code is accepted too.
    let flow = start_flow(&harness.app, &session, "cn", "Remote bare").await;
    let flow_id = flow["flow_id"].as_str().unwrap().to_string();
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/codearts/{flow_id}/complete"),
        Some(json!({"url": "good-code"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "succeeded");

    let (_, body) = authed_get(&harness.app, &session, "/admin/api/accounts").await;
    assert_eq!(body["count"], 1, "same identity must not duplicate");
}

#[tokio::test]
async fn codearts_paste_rejects_a_url_without_a_code() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;
    let flow = start_flow(&harness.app, &session, "cn", "No code").await;
    let flow_id = flow["flow_id"].as_str().unwrap().to_string();

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/codearts/{flow_id}/complete"),
        Some(json!({"url": "http://127.0.0.1:8787/oauth/callback?state=only"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("code"));

    let (_, body) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/codearts/{flow_id}"),
    )
    .await;
    assert_eq!(
        body["status"], "pending",
        "a bad paste must not burn the flow"
    );
}

#[tokio::test]
async fn stuck_authorization_can_be_cancelled_without_its_id() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;
    start_flow(&harness.app, &session, "cn", "Stuck").await;

    // A second start names the blocking flow instead of a bare refusal.
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/qoder/start",
        Some(json!({"region": "cn"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("already in progress"), "{message}");
    assert!(message.contains("codearts"), "{message}");

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/active/cancel",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "cancelled");

    // The slot is free again.
    start_flow(&harness.app, &session, "cn", "After cancel").await;
}

#[tokio::test]
async fn authorization_can_be_cancelled_and_expires() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 1).await;
    let (session, _) = setup(&harness.app).await;

    let flow = start_flow(&harness.app, &session, "cn", "Cancel me").await;
    let flow_id = flow["flow_id"].as_str().unwrap().to_string();
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/codearts/{flow_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "cancelled");
    complete_flow(&harness.app, "good-code").await;

    let flow = start_flow(&harness.app, &session, "cn", "Timeout").await;
    let flow_id = flow["flow_id"].as_str().unwrap().to_string();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let (status, body) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/codearts/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "expired");
    let (_, body) = authed_get(&harness.app, &session, "/admin/api/accounts").await;
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn reauthorizing_updates_the_same_identity_instead_of_duplicating() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    start_flow(&harness.app, &session, "cn", "First").await;
    complete_flow(&harness.app, "good-code").await;
    let (_, first) = authed_get(&harness.app, &session, "/admin/api/accounts").await;
    let first_id = first["items"][0]["id"].as_str().unwrap().to_string();
    let first_revision = first["items"][0]["credential"]["revision"]
        .as_i64()
        .unwrap();

    start_flow(&harness.app, &session, "cn", "Second").await;
    complete_flow(&harness.app, "good-code").await;
    let (_, second) = authed_get(&harness.app, &session, "/admin/api/accounts").await;
    assert_eq!(second["count"], 1);
    assert_eq!(second["items"][0]["id"], first_id);
    assert!(
        second["items"][0]["credential"]["revision"]
            .as_i64()
            .unwrap()
            > first_revision
    );
}

#[tokio::test]
async fn cn_and_intl_authorizations_stay_isolated() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    start_flow(&harness.app, &session, "cn", "CN").await;
    complete_flow(&harness.app, "good-code").await;
    start_flow(&harness.app, &session, "intl", "Intl").await;
    complete_flow(&harness.app, "good-code").await;

    let (_, cn) = authed_get(&harness.app, &session, "/admin/api/accounts?region=cn").await;
    let (_, intl) = authed_get(&harness.app, &session, "/admin/api/accounts?region=intl").await;
    assert_eq!(cn["count"], 1);
    assert_eq!(intl["count"], 1);
    assert_ne!(cn["items"][0]["id"], intl["items"][0]["id"]);
    assert_eq!(cn["items"][0]["external_id"], "codearts:cn:user-1");
    assert_eq!(intl["items"][0]["external_id"], "codearts:intl:user-1");
}

#[tokio::test]
async fn account_crud_enable_disable_and_delete_confirmation() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let (status, account) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/accounts",
        Some(json!({"region": "cn", "name": "Placeholder"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(account["credential"]["present"], false);
    assert_eq!(account["auth_status"], "unknown");
    let id = account["id"].as_str().unwrap().to_string();

    let (status, account) = authed(
        &harness.app,
        &session,
        Method::PATCH,
        &format!("/admin/api/accounts/{id}"),
        Some(json!({"name": "Renamed", "enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(account["name"], "Renamed");
    assert_eq!(account["enabled"], false);

    let (status, _) = authed(
        &harness.app,
        &session,
        Method::DELETE,
        &format!("/admin/api/accounts/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::DELETE,
        &format!("/admin/api/accounts/{id}?confirm={id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deleted"], true);
    let (_, accounts) = authed_get(&harness.app, &session, "/admin/api/accounts").await;
    assert_eq!(accounts["count"], 0);
}

#[tokio::test]
async fn unknown_quota_is_reported_as_unknown() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let (_, account) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/accounts",
        Some(json!({"region": "cn", "name": "No quota"})),
    )
    .await;
    let id = account["id"].as_str().unwrap().to_string();

    let (status, body) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/accounts/{id}/quota"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unknown"], true);
    assert!(body["quota"].is_null());

    let (status, body) = authed_get(&harness.app, &session, "/admin/api/dashboard").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["quota"]["unknown"], 1);
    assert_eq!(body["quota"]["known"], 0);
}

#[tokio::test]
async fn one_click_quota_refresh_reports_every_enabled_account() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    for name in ["bulk-a", "bulk-b"] {
        let (status, _) = authed(
            &harness.app,
            &session,
            Method::POST,
            "/admin/api/accounts",
            Some(json!({"region": "cn", "name": name})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // The harness registers no providers, so every entry is reported as
    // unknown instead of failing the whole batch.
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/quotas/refresh",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);
    assert_eq!(body["refreshed"], 0);
    assert_eq!(body["failed"], 2);
    assert!(body["items"][0]["account_id"].is_string());
    assert_eq!(body["items"][0]["unknown"], true);
}

#[tokio::test]
async fn dashboard_sums_credits_per_provider_and_keeps_unknown_out() {
    use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let mut ids = Vec::new();
    for name in ["codearts-a", "codearts-b", "qoder-a", "codearts-c"] {
        let kind = if name.starts_with("qoder") {
            ProviderKind::Qoder
        } else {
            ProviderKind::Codearts
        };
        let account = harness
            .storage
            .create_account(
                &harness.secret_box,
                &NewAccount {
                    provider: if kind == ProviderKind::Qoder {
                        "qoder-cn".into()
                    } else {
                        "codearts-cn".into()
                    },
                    kind,
                    region: Some(Region::Cn),
                    name: name.into(),
                    credential: json!({"token": "stub"}),
                    external_id: None,
                    weight: 1,
                    max_concurrency: 4,
                    quota_group: None,
                    enabled: true,
                    metadata: json!({}),
                },
            )
            .await
            .expect("account");
        ids.push(account.id);
    }
    for (id, remaining, total) in [
        (ids[0].as_str(), 120.5, 200.0),
        (ids[1].as_str(), 79.5, 100.0),
        (ids[2].as_str(), 40.0, 50.0),
    ] {
        harness
            .storage
            .quota()
            .save(&QuotaSnapshot {
                account_id: id.to_string(),
                group_id: None,
                model: None,
                unit: QuotaUnit::Credits,
                total: Some(total),
                remaining: Some(remaining),
                status: QuotaStatus::Known,
                error: None,
                refreshed_at: chrono::Utc::now(),
                raw: None,
            })
            .await
            .expect("quota");
    }

    let (status, body) = authed_get(&harness.app, &session, "/admin/api/dashboard").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["quota"]["by_provider"].as_array().expect("rows");
    let codearts = rows
        .iter()
        .find(|row| row["kind"] == "codearts" && row["region"] == "cn")
        .expect("codearts row");
    assert_eq!(codearts["accounts"], 3);
    assert_eq!(
        codearts["unknown"], 1,
        "an account without a snapshot is unknown"
    );
    assert_eq!(codearts["credits"]["remaining"], 200.0);
    assert_eq!(codearts["credits"]["total"], 300.0);

    let qoder = rows
        .iter()
        .find(|row| row["kind"] == "qoder")
        .expect("qoder row");
    assert_eq!(qoder["credits"]["remaining"], 40.0);
    assert_eq!(body["quota"]["known"], 3);
}

#[tokio::test]
async fn empty_dashboard_has_zero_counts_and_no_fake_data() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let (status, body) = authed_get(&harness.app, &session, "/admin/api/dashboard").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["accounts"]["total"], 0);
    assert_eq!(body["accounts"]["available"], 0);
    assert_eq!(body["quota"]["known"], 0);
    assert_eq!(body["requests"]["total"], 0);
    assert!(body["checkin"]["latest"].is_null());

    let (status, body) = authed_get(&harness.app, &session, "/admin/api/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn refreshing_models_rediscovers_and_swaps_the_catalogue() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    // Seed a stale entry so replacement is observable: the test registry has no
    // providers, so re-discovery must clear it.
    harness
        .state
        .catalog
        .replace(ModelCatalog::new(vec![crate::api::ModelEntry {
            id: "stale-model".into(),
            upstream_id: "stale-model".into(),
            provider: crate::providers::ProviderKey::new(
                crate::config::ProviderKind::Mock,
                crate::config::Region::Cn,
            ),
            display_name: None,
            context_window: None,
            max_output: None,
            supports_vision: false,
        }]))
        .await;
    let (session, _) = setup(&harness.app).await;

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/models/refresh",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0);
    assert!(body["providers"].as_array().unwrap().is_empty());
    assert!(body["discovered_at"].is_string());

    let (status, body) = authed_get(&harness.app, &session, "/admin/api/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn account_without_credential_never_reports_authenticated() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;
    let (_, account) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/accounts",
        Some(json!({"region": "cn", "name": "Uncredentialed"})),
    )
    .await;
    let id = account["id"].as_str().unwrap().to_string();
    assert_eq!(account["auth_status"], "unknown");
    assert_eq!(account["credential"]["present"], false);

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/accounts/{id}/auth-status"),
        Some(json!({"probe": true})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("no credential"));

    let (_, body) = authed_get(&harness.app, &session, "/admin/api/dashboard").await;
    assert_eq!(body["accounts"]["available"], 0);
}

#[tokio::test]
async fn account_and_credential_creation_rolls_back_on_unique_conflict() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;

    let mut first = NewAccount {
        provider: "codearts-cn".into(),
        kind: ProviderKind::Codearts,
        region: Some(Region::Cn),
        name: "First".into(),
        credential: json!({"access_key_id": "AK", "secret_access_key": "SK"}),
        external_id: Some("codearts:cn:user-1".into()),
        weight: 1,
        max_concurrency: 4,
        quota_group: None,
        enabled: true,
        metadata: json!({}),
    };
    harness
        .storage
        .create_account(&harness.secret_box, &first)
        .await
        .expect("first insert");

    first.name = "Duplicate".into();
    first.credential = json!({"access_key_id": "AK2", "secret_access_key": "SK2"});
    let error = harness
        .storage
        .create_account(&harness.secret_box, &first)
        .await
        .expect_err("duplicate external id must fail");
    assert_eq!(error.kind, crate::error::ErrorKind::Storage);

    let accounts = harness.storage.accounts().list().await.unwrap();
    assert_eq!(accounts.len(), 1);
    let credential = harness
        .storage
        .credentials()
        .load(&harness.secret_box, &accounts[0].id)
        .await
        .unwrap()
        .expect("original credential");
    assert_eq!(credential.get("access_key_id"), Some("AK"));
}

#[tokio::test]
async fn origin_mismatch_is_rejected_even_with_a_valid_csrf_token() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;
    let (status, _, _) = send_origin(
        &harness.app,
        Method::POST,
        "/admin/api/accounts",
        "https://evil.example",
        vec![
            ("cookie", session.cookie.clone()),
            ("x-csrf-token", session.csrf.clone()),
            ("content-type", "application/json".into()),
        ],
        Some(json!({"region": "cn", "name": "Evil"})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn secure_cookie_is_emitted_when_configured() {
    let upstream = sts_server().await;
    let harness = harness_with(&upstream.base_url, 600, true).await;
    let (_, headers, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/setup",
        vec![("content-type", "application/json".into())],
        Some(json!({"password": PASSWORD})),
        peer_loopback(),
    )
    .await;
    let cookie = headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(cookie.contains("Secure"));
}

#[tokio::test]
async fn embedded_ui_is_served_with_security_headers() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (status, headers, body) = send(
        &harness.app,
        Method::GET,
        "/admin/",
        vec![],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("PolyGate"));
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'self'"));
    assert!(headers
        .get(header::X_FRAME_OPTIONS)
        .is_some_and(|value| value == "DENY"));

    let (status, headers, body) = send(
        &harness.app,
        Method::GET,
        "/admin/static/app.js",
        vec![],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.to_str().unwrap().contains("javascript")));
    assert!(String::from_utf8_lossy(&body).contains("polygate"));
}

#[tokio::test]
async fn account_json_never_contains_credentials() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;
    start_flow(&harness.app, &session, "cn", "No leak").await;
    complete_flow(&harness.app, "good-code").await;
    let headers = vec![("cookie", session.cookie.clone())];
    let (status, _, bytes) = send(
        &harness.app,
        Method::GET,
        "/admin/api/accounts",
        headers,
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = String::from_utf8_lossy(&bytes);
    for secret in ["AK-SECRET", "SK-SECRET", "STS-SECRET", "REFRESH-SECRET"] {
        assert!(!body.contains(secret), "response leaked {secret}");
    }
}

#[tokio::test]
async fn unimplemented_provider_cannot_be_added() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/accounts",
        Some(json!({"kind": "qoder", "region": "cn", "name": "Qoder"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"]["code"], "unsupported_capability");
}

#[tokio::test]
async fn recovery_code_rotates_password_and_revokes_sessions() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, recovery) = setup(&harness.app).await;

    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/recover",
        vec![("content-type", "application/json".into())],
        Some(json!({
            "recovery_code": recovery,
            "new_password": "a-very-long-admin-passphrase-2026"
        })),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = authed_get(&harness.app, &session, "/admin/api/session").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/login",
        vec![("content-type", "application/json".into())],
        Some(json!({"username": "admin", "password": PASSWORD})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/login",
        vec![("content-type", "application/json".into())],
        Some(json!({"username": "admin", "password": "a-very-long-admin-passphrase-2026"})),
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = harness.state;
}

// ---------------------------------------------------------------------------
// Qoder device authorization
// ---------------------------------------------------------------------------

async fn qoder_server(pending_polls: usize) -> Server {
    let polls = Arc::new(AtomicUsize::new(0));
    spawn_server(
        move |request| match (request.method.as_str(), request.path()) {
            ("GET", "/api/v1/deviceToken/poll") => {
                if polls.fetch_add(1, Ordering::SeqCst) < pending_polls {
                    Reply::json(202, "{}")
                } else {
                    Reply::json(
                        200,
                        json!({
                            "token": "dt-access",
                            "refresh_token": "drt-refresh",
                            "expires_in": 3_600_000,
                            "user_id": "uid-1"
                        })
                        .to_string(),
                    )
                }
            }
            ("GET", "/api/v1/userinfo") => Reply::json(
                200,
                json!({
                    "id": "uid-1",
                    "name": "Alice",
                    "user_type": "personal_professional_trial"
                })
                .to_string(),
            ),
            ("POST", "/api/v1/deviceToken/refresh") => Reply::json(
                200,
                json!({"token": "dt-new", "expires_in": 7_200_000}).to_string(),
            ),
            _ => Reply::json(404, "{}"),
        },
    )
    .await
}

async fn start_qoder_flow(app: &Router, session: &Session, region: &str, name: &str) -> Value {
    let (status, body) = authed(
        app,
        session,
        Method::POST,
        "/admin/api/auth/qoder/start",
        Some(json!({"region": region, "name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn qoder_device_flow_persists_one_account_without_leaking_tokens() {
    let upstream = qoder_server(1).await;
    let harness = harness_qoder(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let flow = start_qoder_flow(&harness.app, &session, "cn", "Qoder Main").await;
    assert_eq!(flow["status"], "pending");
    assert_eq!(flow["region"], "cn");
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    assert!(authorize_url.contains("/device/selectAccounts"));
    assert!(authorize_url.contains("challenge_method=S256"));
    assert!(!authorize_url.contains("redirect_uri"));
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();

    let (status, first) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], "pending");
    assert!(first.get("account_id").is_none());

    let (status, completed) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["status"], "succeeded");
    let account_id = completed["account_id"]
        .as_str()
        .expect("account id")
        .to_string();
    let text = completed.to_string();
    for secret in ["dt-access", "drt-refresh"] {
        assert!(!text.contains(secret), "flow response leaked {secret}");
    }

    let account = harness
        .state
        .accounts
        .get(&account_id)
        .await
        .expect("account")
        .expect("account exists");
    assert_eq!(account.kind, ProviderKind::Qoder);
    assert_eq!(account.region, Region::Cn);
    assert_eq!(account.name, "Qoder Main");
    assert_eq!(account.external_id.as_deref(), Some("qoder:cn:uid-1"));
    assert_eq!(account.metadata["uid"], "uid-1");
    assert_eq!(account.metadata["auth_source"], "oauth");
    assert_eq!(account.auth_status.as_str(), "valid");

    let credential = harness
        .state
        .accounts
        .credentials()
        .load(&account_id)
        .await
        .expect("credential")
        .expect("credential exists");
    assert_eq!(credential.get("access_token"), Some("dt-access"));
    assert_eq!(credential.get("refresh_token"), Some("drt-refresh"));
    assert_eq!(credential.get("uid"), Some("uid-1"));
    assert_eq!(credential.get("realm"), Some("cn"));

    let row = harness
        .storage
        .admin()
        .flow(&flow_id)
        .await
        .expect("flow")
        .expect("flow row");
    assert_eq!(row.kind, "qoder");
    assert_eq!(row.redirect_uri, "");
    assert_eq!(row.status, "succeeded");
    assert_eq!(row.account_id.as_deref(), Some(account_id.as_str()));
    let plaintext = harness
        .secret_box
        .decrypt_with_aad(
            format!("polygate:admin-flow:v1:{flow_id}").as_bytes(),
            &row.secrets_encrypted,
        )
        .expect("decrypt flow secrets");
    let secrets: Value = serde_json::from_slice(&plaintext).expect("secrets json");
    let verifier = secrets["verifier"].as_str().expect("verifier");
    assert_eq!(verifier.len(), 64);
    assert_eq!(row.ticket_id, secrets["nonce"].as_str().unwrap());
    assert!(!row.secrets_encrypted.contains(verifier));

    let (status, _, bytes) = send(
        &harness.app,
        Method::GET,
        "/admin/api/accounts?kind=qoder&region=cn",
        vec![("cookie", session.cookie.clone())],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = String::from_utf8_lossy(&bytes);
    assert!(!list.contains("dt-access"));
    assert!(!list.contains("drt-refresh"));
    assert!(list.contains("Alice"));
}

#[tokio::test]
async fn qoder_duplicate_flow_is_blocked_and_cancel_is_local() {
    let upstream = qoder_server(0).await;
    let harness = harness_qoder(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let flow = start_qoder_flow(&harness.app, &session, "cn", "first").await;
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/qoder/start",
        Some(json!({"region": "cn", "name": "second"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_request_error");

    let flow_id = flow["flow_id"].as_str().unwrap();
    let (status, cancelled) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/qoder/{flow_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(upstream.request_count(), 0);

    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/qoder/start",
        Some(json!({"region": "intl", "name": "after cancel"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn qoder_cn_and_intl_accounts_stay_independent() {
    let upstream = qoder_server(0).await;
    let harness = harness_qoder(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    for region in ["cn", "intl"] {
        let flow = start_qoder_flow(&harness.app, &session, region, region).await;
        let flow_id = flow["flow_id"].as_str().unwrap();
        let (status, completed) = authed_get(
            &harness.app,
            &session,
            &format!("/admin/api/auth/qoder/{flow_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{completed}");
        assert_eq!(completed["status"], "succeeded");
    }

    let accounts = harness.state.accounts.list().await.expect("accounts");
    assert_eq!(accounts.len(), 2);
    let mut identities: Vec<(Region, String)> = accounts
        .into_iter()
        .map(|account| (account.region, account.external_id.unwrap_or_default()))
        .collect();
    identities.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    assert_eq!(identities[0], (Region::Cn, "qoder:cn:uid-1".into()));
    assert_eq!(identities[1], (Region::Intl, "qoder:intl:uid-1".into()));
}

#[tokio::test]
async fn qoder_login_without_uid_fails_the_flow() {
    let server = spawn_server(|request| match (request.method.as_str(), request.path()) {
        ("GET", "/api/v1/deviceToken/poll") => {
            Reply::json(200, json!({"token": "dt-access"}).to_string())
        }
        _ => Reply::json(500, "{}"),
    })
    .await;
    let harness = harness_qoder(&server.base_url).await;
    let (session, _) = setup(&harness.app).await;
    let flow = start_qoder_flow(&harness.app, &session, "cn", "no uid").await;
    let flow_id = flow["flow_id"].as_str().unwrap();

    let (status, body) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let (status, view) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["status"], "failed");
    assert!(harness.state.accounts.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn qoder_transient_poll_failure_keeps_the_flow_pending() {
    let polls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&polls);
    let server = spawn_server(
        move |request| match (request.method.as_str(), request.path()) {
            ("GET", "/api/v1/deviceToken/poll") => match counter.fetch_add(1, Ordering::SeqCst) {
                0 => Reply::json(503, "{}"),
                1 => Reply::json(202, "{}"),
                _ => Reply::json(
                    200,
                    json!({
                        "token": "dt-access",
                        "refresh_token": "drt-refresh",
                        "user_id": "uid-1"
                    })
                    .to_string(),
                ),
            },
            ("GET", "/api/v1/userinfo") => Reply::json(200, json!({"id": "uid-1"}).to_string()),
            _ => Reply::json(404, "{}"),
        },
    )
    .await;
    let harness = harness_qoder(&server.base_url).await;
    let (session, _) = setup(&harness.app).await;
    let flow = start_qoder_flow(&harness.app, &session, "cn", "retry").await;
    let flow_id = flow["flow_id"].as_str().unwrap();

    let (status, body) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");

    let (status, pending) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pending["status"], "pending");

    let (status, completed) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(completed["status"], "succeeded");
}

#[tokio::test]
async fn qoder_expired_session_marks_the_flow_failed() {
    let server = spawn_server(|request| match (request.method.as_str(), request.path()) {
        ("GET", "/api/v1/deviceToken/poll") => Reply::json(403, r#"{"message":"TOKEN_EXPIRE"}"#),
        _ => Reply::json(404, "{}"),
    })
    .await;
    let harness = harness_qoder(&server.base_url).await;
    let (session, _) = setup(&harness.app).await;
    let flow = start_qoder_flow(&harness.app, &session, "cn", "expired").await;
    let flow_id = flow["flow_id"].as_str().unwrap();

    let (status, _) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, view) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/qoder/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["status"], "failed");
}

#[tokio::test]
async fn account_checkin_endpoint_runs_once_per_day_and_requires_csrf() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let account = harness
        .storage
        .create_account(
            &harness.secret_box,
            &NewAccount {
                provider: "qoder-cn".into(),
                kind: ProviderKind::Qoder,
                region: Some(Region::Cn),
                name: "Q".into(),
                credential: json!({"access_token": "dt-access", "uid": "uid-1"}),
                external_id: Some("qoder:cn:uid-1".into()),
                weight: 1,
                max_concurrency: 4,
                quota_group: None,
                enabled: true,
                metadata: json!({}),
            },
        )
        .await
        .expect("account");

    let path = format!("/admin/api/accounts/{}/checkin", account.id);
    let (status, body) = authed(&harness.app, &session, Method::POST, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "succeeded");
    assert_eq!(body["replayed"], false);

    let (status, again) = authed(&harness.app, &session, Method::POST, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["replayed"], true);

    let headers = vec![("cookie", session.cookie.clone())];
    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        &path,
        headers,
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "CSRF must be required");
}

#[tokio::test]
async fn bulk_checkin_endpoint_runs_every_ready_account_once() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    for name in ["first", "second"] {
        harness
            .storage
            .create_account(
                &harness.secret_box,
                &NewAccount {
                    provider: "qoder-cn".into(),
                    kind: ProviderKind::Qoder,
                    region: Some(Region::Cn),
                    name: name.to_string(),
                    credential: json!({"access_token": "dt-access", "uid": name}),
                    external_id: Some(format!("qoder:cn:uid-{name}")),
                    weight: 1,
                    max_concurrency: 4,
                    quota_group: None,
                    enabled: true,
                    metadata: json!({}),
                },
            )
            .await
            .expect("account");
    }

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/checkins",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 2);
    for item in body["items"].as_array().expect("items") {
        assert_eq!(item["status"], "succeeded", "{item}");
    }

    // A repeated click the same day replays the stored result, never a second claim.
    let (status, again) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/checkins",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["count"], 2);
    for item in again["items"].as_array().expect("items") {
        assert_eq!(item["replayed"], true, "{item}");
    }

    let headers = vec![("cookie", session.cookie.clone())];
    let (status, _, _) = send(
        &harness.app,
        Method::POST,
        "/admin/api/checkins",
        headers,
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "CSRF must be required");
}

// ---------------------------------------------------------------------------
// WorkBuddy device authorization
// ---------------------------------------------------------------------------

async fn harness_workbuddy(base: &str) -> Harness {
    let mut harness = harness(base, 600).await;
    harness.state.workbuddy_auth = WorkbuddyAuthClient::with_base(harness.state.http.clone(), base);
    // Tests poll immediately; the upstream 5 s cadence is covered separately.
    harness.state.workbuddy_poll_guard = super::PollThrottle::new(std::time::Duration::ZERO);
    harness.app = router(harness.state.clone());
    harness
}

async fn workbuddy_server(pending_polls: usize) -> Server {
    let polls = Arc::new(AtomicUsize::new(0));
    spawn_server(
        move |request| match (request.method.as_str(), request.path()) {
            ("POST", "/v2/plugin/auth/state") => Reply::json(
                200,
                json!({"code": 0, "data": {
                    "authUrl": "https://www.codebuddy.cn/plugin/login?state=s-1",
                    "state": "s-1"
                }})
                .to_string(),
            ),
            ("GET", "/v2/plugin/auth/token") => {
                if polls.fetch_add(1, Ordering::SeqCst) < pending_polls {
                    Reply::json(200, json!({"code": 11217, "msg": "waiting"}).to_string())
                } else {
                    Reply::json(
                        200,
                        json!({"code": 0, "data": {
                            "accessToken": "jwt-access",
                            "refreshToken": "refresh-1",
                            "domain": "www.codebuddy.cn",
                            "enterprise_id": "ent-1",
                            "expires_in": 3600
                        }})
                        .to_string(),
                    )
                }
            }
            ("GET", "/v2/plugin/login/account") => Reply::json(
                200,
                json!({"code": 0, "data": {"account": {"uid": "uid-1", "nickname": "Alice"}}})
                    .to_string(),
            ),
            _ => Reply::json(404, "{}"),
        },
    )
    .await
}

async fn start_workbuddy_flow(app: &Router, session: &Session, region: &str, name: &str) -> Value {
    let (status, body) = authed(
        app,
        session,
        Method::POST,
        "/admin/api/auth/workbuddy/start",
        Some(json!({"region": region, "name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn workbuddy_device_flow_persists_one_account_without_leaking_tokens() {
    let upstream = workbuddy_server(1).await;
    let harness = harness_workbuddy(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let flow = start_workbuddy_flow(&harness.app, &session, "cn", "WorkBuddy Main").await;
    assert_eq!(flow["status"], "pending");
    assert_eq!(flow["region"], "cn");
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    assert!(authorize_url.starts_with("https://www.codebuddy.cn/plugin/login"));
    assert!(!authorize_url.contains("jwt-access"));
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();

    let (status, first) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/workbuddy/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], "pending");

    let (status, completed) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/workbuddy/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["status"], "succeeded");
    let account_id = completed["account_id"]
        .as_str()
        .expect("account id")
        .to_string();
    let text = completed.to_string();
    for secret in ["jwt-access", "refresh-1"] {
        assert!(!text.contains(secret), "flow response leaked {secret}");
    }

    let account = harness
        .state
        .accounts
        .get(&account_id)
        .await
        .expect("account")
        .expect("account exists");
    assert_eq!(account.kind, ProviderKind::Workbuddy);
    assert_eq!(account.region, Region::Cn);
    assert_eq!(account.name, "WorkBuddy Main");
    assert_eq!(account.external_id.as_deref(), Some("workbuddy:cn:uid-1"));
    assert_eq!(account.metadata["uid"], "uid-1");
    assert_eq!(account.metadata["enterprise_id"], "ent-1");
    assert_eq!(account.metadata["auth_source"], "oauth");
    assert_eq!(account.auth_status.as_str(), "valid");

    let credential = harness
        .state
        .accounts
        .credentials()
        .load(&account_id)
        .await
        .expect("credential")
        .expect("credential exists");
    assert_eq!(credential.get("access_token"), Some("jwt-access"));
    assert_eq!(credential.get("refresh_token"), Some("refresh-1"));
    assert_eq!(credential.get("uid"), Some("uid-1"));
    assert_eq!(credential.get("region"), Some("cn"));
    assert_eq!(credential.get("domain"), Some("www.codebuddy.cn"));

    let row = harness
        .storage
        .admin()
        .flow(&flow_id)
        .await
        .expect("flow")
        .expect("flow row");
    assert_eq!(row.kind, "workbuddy");
    assert_eq!(row.redirect_uri, "");
    assert_eq!(row.status, "succeeded");
    // The upstream state is encrypted with the flow id as AAD.
    let plaintext = harness
        .secret_box
        .decrypt_with_aad(
            format!("polygate:admin-flow:v1:{flow_id}").as_bytes(),
            &row.secrets_encrypted,
        )
        .expect("decrypt flow secrets");
    let secrets: Value = serde_json::from_slice(&plaintext).expect("secrets json");
    assert_eq!(secrets["upstream_state"], "s-1");
    assert!(!row.secrets_encrypted.contains("s-1"));

    let (status, _, bytes) = send(
        &harness.app,
        Method::GET,
        "/admin/api/accounts?kind=workbuddy&region=cn",
        vec![("cookie", session.cookie.clone())],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = String::from_utf8_lossy(&bytes);
    assert!(!list.contains("jwt-access"));
    assert!(!list.contains("refresh-1"));
    assert!(list.contains("WorkBuddy Main"));
}

#[tokio::test]
async fn workbuddy_duplicate_flow_is_blocked_and_cancel_is_local() {
    let upstream = workbuddy_server(0).await;
    let harness = harness_workbuddy(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let flow = start_workbuddy_flow(&harness.app, &session, "cn", "first").await;
    let after_start = upstream.request_count();
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/workbuddy/start",
        Some(json!({"region": "cn", "name": "second"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_request_error");

    let flow_id = flow["flow_id"].as_str().unwrap();
    let (status, cancelled) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/workbuddy/{flow_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(
        upstream.request_count(),
        after_start,
        "cancel must not call the upstream"
    );

    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/workbuddy/start",
        Some(json!({"region": "intl", "name": "after cancel"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[test]
fn workbuddy_poll_throttle_keeps_the_upstream_interval() {
    let throttle = super::PollThrottle::new(std::time::Duration::from_secs(3600));
    assert!(throttle.allow("flow-1"));
    assert!(
        !throttle.allow("flow-1"),
        "a second poll inside the interval is a no-op"
    );
    assert!(throttle.allow("flow-2"), "each flow has its own timestamp");

    let open = super::PollThrottle::new(std::time::Duration::ZERO);
    assert!(open.allow("flow-1"));
    assert!(open.allow("flow-1"));
}

// ---------------------------------------------------------------------------
// TRAE authorization
// ---------------------------------------------------------------------------

const TRAE_MACHINE: &str = "0123456789abcdef0123456789abcdef";
const TRAE_DEVICE: &str = "fedcba9876543210fedcba9876543210";

async fn trae_oauth_server() -> Server {
    spawn_server(|request| {
        let reply = match (request.method.as_str(), request.path()) {
            ("POST", "/trae/api/v3/oauth/ExchangeToken") => {
                if request.body.contains("auth-code-1") {
                    Reply::json(
                        200,
                        json!({
                            "Result": {
                                "Token": "at-secret-token",
                                "RefreshToken": "rt-rotated-secret",
                                "TokenExpireAt": chrono::Utc::now().timestamp_millis() + 86_400_000,
                                "TokenExpireDuration": 86_400
                            }
                        })
                        .to_string(),
                    )
                } else {
                    Reply::json(401, r#"{"code":401,"message":"refresh token rejected"}"#)
                }
            }
            ("POST", "/cloudide/api/v3/trae/GetUserInfo") => Reply::json(
                200,
                json!({"Result": {"UserID": "uid-1", "ScreenName": "Alice"}}).to_string(),
            ),
            _ => Reply::json(404, "{}"),
        };
        reply
    })
    .await
}

fn trae_start_body(region: &str, name: &str) -> Value {
    json!({
        "region": region,
        "name": name,
        "machine_id": TRAE_MACHINE,
        "device_id": TRAE_DEVICE,
    })
}

fn trae_callback(trace: &str) -> String {
    let info = json!({"AuthCode": "auth-code-1", "ExpireDuration": 600_000});
    format!(
        "http://127.0.0.1:19005/authorize?authCodeInfo={}&loginTraceID={trace}&host=https%3A%2F%2Fapi.trae.cn&userRegion=cn",
        url::form_urlencoded::byte_serialize(info.to_string().as_bytes()).collect::<String>()
    )
}

#[tokio::test]
async fn trae_device_identity_is_optional_but_must_be_opaque_when_given() {
    let upstream = trae_oauth_server().await;
    let harness = harness_trae(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    // Without the ids the flow still starts: the gateway generates a hex32 pair
    // (matching Coding2API) and puts it in the authorize URL.
    let (status, flow) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/trae/start",
        Some(json!({"region": "cn", "name": "no ids"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flow}");
    assert_eq!(flow["status"], "pending");
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    // A generated pair rides along: 32 hex chars each, never blank.
    assert!(authorize_url.contains("machine_id="), "{authorize_url}");
    assert!(authorize_url.contains("device_id="), "{authorize_url}");
    let machine = authorize_url
        .split("machine_id=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .expect("machine id");
    assert_eq!(machine.len(), 32);
    assert!(machine.bytes().all(|b| b.is_ascii_hexdigit()));
    // Clear the single-slot flow before the next attempt.
    authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/active/cancel",
        None,
    )
    .await;

    // A malformed id (spaces / query chars) is still refused.
    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/trae/start",
        Some(json!({
            "region": "cn",
            "name": "bad id",
            "machine_id": "has space",
            "device_id": TRAE_DEVICE,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["message"]
        .as_str()
        .expect("message")
        .contains("opaque"));

    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/trae/start",
        Some(trae_start_body("intl", "intl login")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);

    assert_eq!(
        upstream.request_count(),
        0,
        "starting a flow never contacts the upstream"
    );
}

#[tokio::test]
async fn trae_paste_callback_completes_without_echoing_tokens() {
    let upstream = trae_oauth_server().await;
    let harness = harness_trae(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let (status, flow) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/trae/start",
        Some(trae_start_body("cn", "TRAE Main")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flow}");
    assert_eq!(flow["status"], "pending");
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    assert!(authorize_url.starts_with("https://www.trae.cn/authorization?"));
    assert!(authorize_url.contains("client_id=ono9krqynydwx5"));
    assert!(authorize_url.contains("auth_from=trae"));
    assert!(authorize_url.contains("code_challenge="));
    assert!(authorize_url.contains("code_challenge_method=S256"));
    // 3.4.x uses a random UUID per login as the trace.
    let trace = authorize_url
        .split("login_trace_id=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .expect("trace id")
        .to_string();
    assert_eq!(trace.len(), 36, "trace is a UUID");
    assert!(authorize_url.contains(&format!("machine_id={TRAE_MACHINE}")));
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();

    // The browser lands on the callback with the refresh token in the URL. The
    // page must neither echo it nor complete the flow on its own.
    assert!(
        authorize_url.contains("auth_callback_url=http%3A%2F%2F127.0.0.1%3A19005%2Fauthorize")
            || authorize_url.contains("auth_callback_url=http%3A%2F%2F127.0.0.1%3A"),
        "loopback authorize callback: {authorize_url}"
    );
    let (status, _, bytes) = send(
        &harness.app,
        Method::GET,
        "/authorize?authCodeInfo=%7B%22AuthCode%22%3A%22auth-code-1%22%7D",
        Vec::new(),
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&bytes);
    assert!(page.contains("粘贴"), "page must instruct the operator");
    assert!(!page.contains("auth-code-1"), "page leaked the auth code");
    assert_eq!(upstream.request_count(), 0);

    let (status, completed) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/trae/{flow_id}/complete"),
        Some(json!({"url": trae_callback(&trace)})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{completed} requests={:?}",
        upstream.requests()
    );
    assert_eq!(completed["status"], "succeeded");
    let text = completed.to_string();
    for secret in ["auth-code-1", "at-secret-token", "rt-rotated-secret"] {
        assert!(!text.contains(secret), "flow response leaked {secret}");
    }
    let account_id = completed["account_id"]
        .as_str()
        .expect("account id")
        .to_string();

    let account = harness
        .state
        .accounts
        .get(&account_id)
        .await
        .expect("account")
        .expect("account exists");
    assert_eq!(account.kind, ProviderKind::Trae);
    assert_eq!(account.region, Region::Cn);
    assert_eq!(account.name, "TRAE Main");
    assert_eq!(account.external_id.as_deref(), Some("trae:cn:uid-1"));
    assert_eq!(account.metadata["uid"], "uid-1");
    assert_eq!(account.metadata["realm"], "cn");
    assert_eq!(account.metadata["auth_source"], "oauth");
    assert_eq!(account.auth_status.as_str(), "valid");

    let credential = harness
        .state
        .accounts
        .credentials()
        .load(&account_id)
        .await
        .expect("credential")
        .expect("credential exists");
    assert_eq!(credential.get("access_token"), Some("at-secret-token"));
    assert_eq!(credential.get("refresh_token"), Some("rt-rotated-secret"));
    assert_eq!(credential.get("uid"), Some("uid-1"));
    assert_eq!(credential.get("machine_id"), Some(TRAE_MACHINE));
    assert_eq!(credential.get("device_id"), Some(TRAE_DEVICE));
    assert_eq!(credential.get("region"), Some("cn"));
    assert_eq!(credential.get("auth_source"), Some("trae"));
    assert!(credential
        .get("device_private_key")
        .is_some_and(|value| value.contains("PRIVATE KEY")));
    assert!(credential
        .get("device_public_key")
        .is_some_and(|value| value.contains("PUBLIC KEY")));

    let row = harness
        .storage
        .admin()
        .flow(&flow_id)
        .await
        .expect("flow")
        .expect("flow row");
    assert_eq!(row.kind, "trae");
    assert_eq!(row.status, "succeeded");
    assert_eq!(row.ticket_id, trace);
    assert!(!row.secrets_encrypted.contains(TRAE_MACHINE));

    let (status, _, list) = send(
        &harness.app,
        Method::GET,
        "/admin/api/accounts?kind=trae&region=cn",
        vec![("cookie", session.cookie.clone())],
        None,
        peer_loopback(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = String::from_utf8_lossy(&list);
    assert!(!list.contains("at-secret-token"));
    assert!(!list.contains("rt-rotated-secret"));
    assert!(list.contains("Alice"));
}

#[tokio::test]
async fn trae_callback_from_another_login_keeps_the_flow_pending() {
    let upstream = trae_oauth_server().await;
    let harness = harness_trae(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let (status, flow) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/trae/start",
        Some(trae_start_body("cn", "bound login")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/trae/{flow_id}/complete"),
        Some(json!({"url": trae_callback("00000000-0000-4000-8000-000000000000")})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["message"]
        .as_str()
        .expect("message")
        .contains("does not belong"));
    assert_eq!(upstream.request_count(), 0, "no exchange for a stale paste");

    let (status, still) = authed_get(
        &harness.app,
        &session,
        &format!("/admin/api/auth/trae/{flow_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(still["status"], "pending");

    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/trae/start",
        Some(trae_start_body("cn", "second")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "one flow at a time");

    let (status, cancelled) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/trae/{flow_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(upstream.request_count(), 0);

    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/trae/start",
        Some(trae_start_body("cn", "after cancel")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn qwenwork_paste_callback_exchanges_the_code_and_stores_the_pair() {
    let upstream = qwenwork_oauth_server().await;
    let harness = harness_qwenwork(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let (status, flow) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/qwenwork/start",
        Some(json!({"region": "cn", "name": "QwenWork Main"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flow}");
    assert_eq!(flow["status"], "pending");
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    assert!(authorize_url.contains("client_id=qwenwork-desktop-app"));
    assert!(authorize_url.contains("code_challenge_method=S256"));
    assert!(authorize_url.contains("redirect_uri=http"));
    let state_token = authorize_url
        .split("state=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .expect("state")
        .to_string();
    assert!(state_token.len() >= 8);
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();

    // Starting a flow never contacts the upstream (the authorize URL is local).
    assert_eq!(upstream.request_count(), 0);

    // A callback from a different login (wrong state) is refused.
    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/qwenwork/{flow_id}/complete"),
        Some(json!({
            "url": "http://127.0.0.1:8787/oauth/callback?code=good-code&state=wrong"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        upstream.request_count(),
        0,
        "a refused callback exchanges nothing"
    );

    // The correct callback is exchanged, then stored without echoing tokens.
    let (status, completed) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/qwenwork/{flow_id}/complete"),
        Some(json!({
            "url": format!("http://127.0.0.1:8787/oauth/callback?code=good-code&state={state_token}")
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{completed} requests={:?}",
        upstream.requests()
    );
    assert_eq!(completed["status"], "succeeded");
    let text = completed.to_string();
    assert!(
        !text.contains("at-qwenwork-secret"),
        "flow leaked the access token"
    );
    assert!(
        !text.contains("ory_rt_qwenwork-secret"),
        "flow leaked the refresh token"
    );

    let account_id = completed["account_id"]
        .as_str()
        .expect("account id")
        .to_string();
    let account = harness
        .state
        .accounts
        .get(&account_id)
        .await
        .expect("account")
        .expect("account exists");
    assert_eq!(account.kind, ProviderKind::Qwenwork);
    assert_eq!(account.region, Region::Cn);
    assert_eq!(account.name, "QwenWork Main");
    assert!(account
        .external_id
        .as_deref()
        .unwrap_or("")
        .starts_with("qwenwork:cn:"));
    assert_eq!(account.auth_status.as_str(), "valid");

    let credential = harness
        .state
        .accounts
        .credentials()
        .load(&account_id)
        .await
        .expect("credential")
        .expect("credential exists");
    assert_eq!(credential.get("access_token"), Some("at-qwenwork-secret"));
    assert_eq!(
        credential.get("refresh_token"),
        Some("ory_rt_qwenwork-secret")
    );
}

#[tokio::test]
async fn qwenwork_flow_rejects_a_non_cn_region() {
    let upstream = qwenwork_oauth_server().await;
    let harness = harness_qwenwork(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;
    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/qwenwork/start",
        Some(json!({"region": "intl", "name": "intl"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(upstream.request_count(), 0);
}

#[tokio::test]
async fn joycode_paste_callback_stores_the_pt_key() {
    let upstream = joycode_model_server().await;
    let harness = harness_joycode(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let (status, flow) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/joycode/start",
        Some(json!({"name": "JoyCode Main"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flow}");
    assert_eq!(flow["status"], "pending");
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    assert!(authorize_url.starts_with("https://joycode.jd.com/login/?"));
    assert!(authorize_url.contains("ideAppName=JoyCode"));
    assert!(authorize_url.contains("fromIde=ide"));
    let auth_key = authorize_url
        .split("authKey=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .expect("auth key")
        .to_string();
    assert_eq!(auth_key.len(), 48);
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();
    // Starting a flow never contacts the upstream.
    assert_eq!(upstream.request_count(), 0);

    // A callback with a mismatched authKey is refused before any probe.
    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/joycode/{flow_id}/complete"),
        Some(json!({
            "url": "http://127.0.0.1:33741/?pt_key=PTKEY&authKey=someone-else&tenant=JD"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        upstream.request_count(),
        0,
        "a refused callback probes nothing"
    );

    // The correct callback probes the catalogue, then stores the account.
    let (status, completed) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/joycode/{flow_id}/complete"),
        Some(json!({
            "url": format!("http://127.0.0.1:33741/?pt_key=PTKEY-secret&authKey={auth_key}&tenant=JD&loginType=PIN_JD_CLOUD")
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{completed} requests={:?}",
        upstream.requests()
    );
    assert_eq!(completed["status"], "succeeded");
    let text = completed.to_string();
    assert!(!text.contains("PTKEY-secret"), "flow leaked the pt_key");

    let account_id = completed["account_id"]
        .as_str()
        .expect("account id")
        .to_string();
    let account = harness
        .state
        .accounts
        .get(&account_id)
        .await
        .expect("account")
        .expect("account exists");
    assert_eq!(account.kind, ProviderKind::Joycode);
    assert_eq!(account.region, Region::Cn);
    assert_eq!(account.name, "JoyCode Main");
    assert_eq!(account.auth_status.as_str(), "valid");

    let credential = harness
        .state
        .accounts
        .credentials()
        .load(&account_id)
        .await
        .expect("credential")
        .expect("credential exists");
    // The credential stores the pt_key under one of the accepted aliases.
    let stored_pt = ["pt_key", "access_token", "token"]
        .iter()
        .find_map(|key| credential.get(key))
        .unwrap_or_default()
        .to_string();
    assert_eq!(stored_pt, "PTKEY-secret");
}

#[tokio::test]
async fn raccoon_paste_callback_exchanges_the_code_and_stores_the_token() {
    let upstream = raccoon_server().await;
    let harness = harness_raccoon(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let (status, flow) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/raccoon/start",
        Some(json!({"name": "Raccoon Main"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flow}");
    assert_eq!(flow["status"], "pending");
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    assert!(authorize_url.starts_with("https://xiaohuanxiong.com/authorize?"));
    // Starting a flow makes no network call.
    assert_eq!(upstream.request_count(), 0);

    // A wrong-scheme paste is refused before any exchange.
    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/raccoon/{flow_id}/complete"),
        Some(json!({"url": "loomy-desktop://auth/callback?code=x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(upstream.request_count(), 0);

    // The real deep link is exchanged, catalogue probed, device learned, stored.
    let (status, completed) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/raccoon/{flow_id}/complete"),
        Some(json!({"url": "office-raccoon://auth/callback?code=good-code"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{completed} requests={:?}",
        upstream.requests()
    );
    assert_eq!(completed["status"], "succeeded");
    let text = completed.to_string();
    assert!(!text.contains("rc-access-secret"), "flow leaked the token");

    let account_id = completed["account_id"]
        .as_str()
        .expect("account id")
        .to_string();
    let account = harness
        .state
        .accounts
        .get(&account_id)
        .await
        .expect("account")
        .expect("account exists");
    assert_eq!(account.kind, ProviderKind::Raccoon);
    let credential = harness
        .state
        .accounts
        .credentials()
        .load(&account_id)
        .await
        .expect("credential")
        .expect("credential exists");
    assert_eq!(credential.get("access_token"), Some("rc-access-secret"));
    // The bound device learned from user_info rides the credential.
    assert_eq!(credential.get("device_id"), Some("dev-1"));
}

#[tokio::test]
async fn loomy_paste_callback_mints_the_session_from_the_cookie() {
    let upstream = loomy_server().await;
    let harness = harness_loomy(&upstream.base_url).await;
    let (session, _) = setup(&harness.app).await;

    let (status, flow) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/auth/loomy/start",
        Some(json!({"name": "Loomy Main"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flow}");
    assert_eq!(flow["status"], "pending");
    let flow_id = flow["flow_id"].as_str().expect("flow id").to_string();
    let authorize_url = flow["authorize_url"].as_str().expect("authorize url");
    // The start hop hits the mock and returns its authorizeUrl verbatim.
    assert!(
        authorize_url.contains("request_id=lm-req"),
        "{authorize_url}"
    );

    // A callback whose state does not match the flow's stored secret is refused
    // (proves the paste is bound to this login).
    let (status, _) = authed(
        &harness.app,
        &session,
        Method::POST,
        &format!("/admin/api/auth/loomy/{flow_id}/complete"),
        Some(json!({"url": "loomy-desktop://auth/callback?code=good-code&state=wrong&request_id=lm-req"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Prove the core exchange directly: code → website cookie → model session.
    let secrets = crate::providers::loomy::login::LoginSecrets {
        code_verifier: "verifier".into(),
        state: "st".into(),
        request_id: "lm-req".into(),
    };
    let outcome = crate::providers::loomy::login::exchange(
        &harness.state.http,
        &upstream.base_url,
        &secrets,
        "good-code",
    )
    .await
    .expect("exchange");
    assert_eq!(outcome.session, "lm-session-secret");
    assert_eq!(outcome.userid, "u1");
}

#[tokio::test]
async fn alerts_endpoint_reports_expiring_and_unstable() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _recovery) = setup(&harness.app).await;

    // A quota snapshot with a package inside the 7-day window.
    let account = harness
        .state
        .accounts
        .create(crate::account_service::CreateAccount::new(
            crate::config::ProviderKind::Mock,
            crate::config::Region::Cn,
            "alert-account",
            Some(json!({"token": "x"})),
        ))
        .await
        .expect("account");
    let due = chrono::Utc::now() + chrono::Duration::days(2);
    harness
        .storage
        .quota()
        .save(&crate::quota::QuotaSnapshot {
            account_id: account.id.clone(),
            group_id: None,
            model: None,
            unit: crate::quota::QuotaUnit::Credits,
            total: Some(100.0),
            remaining: Some(60.0),
            status: crate::quota::QuotaStatus::Known,
            error: None,
            refreshed_at: chrono::Utc::now(),
            raw: Some(json!({"packages": [{
                "name": "starter",
                "remaining": 60.0,
                "expires_at": due.timestamp(),
            }]})),
        })
        .await
        .expect("snapshot");
    // Traffic where every request failed: an unstable channel.
    for index in 0..3 {
        harness
            .storage
            .request_logs()
            .record(&crate::storage::NewRequestLog {
                request_id: format!("alert-{index}"),
                provider: Some("trae-cn".into()),
                provider_kind: "trae".into(),
                region: Some("cn".into()),
                account_id: None,
                api_key_id: None,
                model_alias: None,
                upstream_model: None,
                api: "openai".into(),
                stream: false,
                http_status: 502,
                error_category: Some("upstream".into()),
                input_tokens: 1,
                output_tokens: 1,
                latency_ms: 100,
                real_model: None,
            })
            .await
            .expect("log");
    }

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::GET,
        "/admin/api/alerts",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let counts = &body["counts"];
    assert_eq!(counts["points_expiring"], 1, "{counts}");
    assert_eq!(counts["upstream_unstable"], 1, "{counts}");
    let alerts = body["alerts"].as_array().expect("alerts");
    assert!(alerts
        .iter()
        .any(|alert| alert["rule"] == "points_expiring" && alert["severity"] == "critical"));
    assert!(alerts
        .iter()
        .any(|alert| alert["rule"] == "upstream_unstable" && alert["severity"] == "critical"));
}

#[tokio::test]
async fn a_renewable_dumate_bearer_is_not_an_expiry_alert() {
    // DuMate's bearer lives ~18 h, but the console cookie re-mints it. An
    // expiry inside the 3-day window on a dispatchable account is routine, not
    // a "re-import the credential" warning.
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _recovery) = setup(&harness.app).await;

    let soon = chrono::Utc::now() + chrono::Duration::hours(5);
    let account = harness
        .state
        .accounts
        .create(crate::account_service::CreateAccount::new(
            crate::config::ProviderKind::Dumate,
            crate::config::Region::Cn,
            "dumate-renewable",
            Some(json!({
                "access_token": "bearer-token",
                "account_id": "acct-1",
                "device_id": "1|windows.dev",
                "console_cookie": "BDUSS=live",
                "expires_at": soon.timestamp(),
            })),
        ))
        .await
        .expect("account");
    harness
        .state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await
        .expect("auth status");

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::GET,
        "/admin/api/alerts",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["token_expiring"], 0, "{body}");
}

#[tokio::test]
async fn a_dumate_bearer_without_a_console_cookie_still_warns() {
    // Relabelling the cookie as renewal material must not silence a credential
    // that genuinely has no way to renew itself.
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _recovery) = setup(&harness.app).await;

    let soon = chrono::Utc::now() + chrono::Duration::hours(5);
    harness
        .state
        .accounts
        .create(crate::account_service::CreateAccount::new(
            crate::config::ProviderKind::Dumate,
            crate::config::Region::Cn,
            "dumate-bare",
            Some(json!({
                "access_token": "bearer-token",
                "account_id": "acct-2",
                "device_id": "1|windows.dev",
                "expires_at": soon.timestamp(),
            })),
        ))
        .await
        .expect("account");

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::GET,
        "/admin/api/alerts",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["token_expiring"], 1, "{body}");
    let alerts = body["alerts"].as_array().expect("alerts");
    let alert = alerts
        .iter()
        .find(|alert| alert["rule"] == "token_expiring")
        .expect("expiry alert");
    assert_eq!(alert["detail"]["renewable"], json!(false));
}

#[tokio::test]
async fn api_keys_can_be_created_listed_and_deleted() {
    let upstream = sts_server().await;
    let harness = harness(&upstream.base_url, 600).await;
    let (session, _) = setup(&harness.app).await;

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::POST,
        "/admin/api/api-keys",
        Some(json!({"name": "cli"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let plaintext = body["key"].as_str().expect("plaintext key").to_string();
    let id = body["item"]["id"].as_str().expect("key id").to_string();
    assert!(plaintext.starts_with("pgk-"));
    // The shared auth handle accepts it immediately, without a restart.
    assert_eq!(
        harness
            .state
            .key_auth
            .identify(&plaintext)
            .and_then(|identity| identity.api_key_id),
        Some(id.clone())
    );

    let (status, body) = authed_get(&harness.app, &session, "/admin/api/api-keys").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "cli");
    assert_eq!(items[0]["requests"], 0);

    let (status, body) = authed(
        &harness.app,
        &session,
        Method::DELETE,
        &format!("/admin/api/api-keys/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(harness.state.key_auth.identify(&plaintext).is_none());
}
