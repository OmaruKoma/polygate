//! HTTP surface: OpenAI-compatible Chat Completions, model listing and health.
//!
//! Request path: API key → body parsing/validation → model catalogue →
//! provider registry → provider → internal `ChatResponse` → OpenAI JSON/SSE.
//! The API layer never talks to a concrete provider: it resolves handles from
//! the registry and checks declared capabilities before calling.
//!
//! M8 only wires the mock provider. There is no account pool yet, so calls use
//! an empty placeholder credential (mock ignores it); real providers will
//! receive a decrypted account credential in a later stage.

mod anthropic;
mod catalog;
mod logging;
#[cfg(test)]
mod model_routes_tests;
mod openai;
mod responses;
#[cfg(test)]
mod session_tests;
mod sse;
#[cfg(test)]
mod tests;
mod wire;
#[cfg(test)]
mod wire_tests;

use std::sync::Arc;

use axum::{
    extract::{rejection::JsonRejection, Extension, Request, State},
    http::{header, HeaderMap, HeaderValue, Method},
    middleware::{self, Next},
    response::{sse::KeepAlive, IntoResponse, Response, Sse},
    routing::{get, post},
    Json, Router,
};
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use uuid::Uuid;

use crate::accounts::Credential;
use crate::config::ProviderKind;
use crate::error::{openai_error_body, ErrorKind, GatewayError};
use crate::model_service::{ModelRouteService, ResolvedModel, RouteNeeds, RouteTarget};
use crate::protocol::{FinishReason, StreamEvent};
use crate::providers::{Capability, ChatStream, ProviderContext, ProviderRegistry};
use crate::security::{hash_token, verify_token};
use crate::session_service::{RouteLease, SessionKey, SessionRouter};

use logging::{observing_stream, LogContext};
use wire::WireRequest;

pub use catalog::{CatalogHandle, ModelCatalog, ModelEntry};
pub use openai::ChatCompletionRequest;

// ---------------------------------------------------------------------------
// Gateway API keys
// ---------------------------------------------------------------------------

/// Matched gateway key. `api_key_id` is `None` for config/env keys, which are
/// accepted but not rows in the `api_keys` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiKeyIdentity {
    pub api_key_id: Option<String>,
}

#[derive(Clone)]
struct ApiKeyEntry {
    id: Option<String>,
    hash: String,
}

/// Accepted gateway keys, stored as SHA-256 hashes.
///
/// Config/env keys are fixed at startup. Keys created from the admin panel live
/// in SQLite and are folded in through [`ApiKeyAuth::set_dynamic`], so add and
/// delete take effect without a restart.
///
/// Comparison is constant time per key and does not short-circuit on a match,
/// so verification time does not reveal which key matched.
#[derive(Clone, Default)]
pub struct ApiKeyAuth {
    config: Arc<Vec<ApiKeyEntry>>,
    dynamic: Arc<parking_lot::RwLock<Vec<ApiKeyEntry>>>,
}

impl ApiKeyAuth {
    pub fn new(keys: impl IntoIterator<Item = String>) -> Result<Self, GatewayError> {
        let mut config = Vec::new();
        for key in keys {
            let key = key.trim();
            if key.is_empty() {
                return Err(GatewayError::config("gateway API keys must not be empty"));
            }
            config.push(ApiKeyEntry {
                id: None,
                hash: hash_token(key),
            });
        }
        Ok(Self {
            config: Arc::new(config),
            dynamic: Arc::new(parking_lot::RwLock::new(Vec::new())),
        })
    }

    /// Replace the database-backed keys. Config/env keys are untouched.
    pub fn set_dynamic(&self, keys: impl IntoIterator<Item = (String, String)>) {
        *self.dynamic.write() = keys
            .into_iter()
            .map(|(id, hash)| ApiKeyEntry { id: Some(id), hash })
            .collect();
    }

    /// How many keys can currently authenticate. Used to refuse deleting the
    /// last usable key.
    pub fn enabled_count(&self) -> usize {
        self.config.len() + self.dynamic.read().len()
    }

    /// Match a presented key. The full list is always scanned, and the last
    /// match is retained instead of returning early.
    pub fn identify(&self, presented: &str) -> Option<ApiKeyIdentity> {
        if presented.is_empty() {
            return None;
        }
        let dynamic = self.dynamic.read();
        let mut matched: Option<ApiKeyIdentity> = None;
        for entry in self.config.iter().chain(dynamic.iter()) {
            if verify_token(presented, &entry.hash) {
                matched = Some(ApiKeyIdentity {
                    api_key_id: entry.id.clone(),
                });
            }
        }
        matched
    }

    /// Boolean form used by tests and callers that do not need attribution.
    pub fn verify(&self, presented: &str) -> bool {
        self.identify(presented).is_some()
    }
}

/// Extract a presented key. A malformed `Authorization` header rejects the
/// request instead of falling back to `x-api-key`.
fn presented_key(headers: &HeaderMap) -> Option<&str> {
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        let value = value.trim();
        let token = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
            .or_else(|| value.strip_prefix("BEARER "))?;
        let token = token.trim();
        return (!token.is_empty()).then_some(token);
    }
    headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

/// Shared API state.
#[derive(Clone)]
pub struct ApiState {
    registry: Arc<ProviderRegistry>,
    /// Swappable so the admin panel can re-run discovery without a restart.
    catalog: CatalogHandle,
    auth: Arc<ApiKeyAuth>,
    router: Option<SessionRouter>,
    /// Persisted model aliases. Without it only native catalogue ids resolve.
    routes: Option<Arc<ModelRouteService>>,
    storage: Option<crate::storage::Storage>,
    /// Browser origins allowed to call `/v1` from a page (`server.cors_origins`).
    cors_origins: Vec<String>,
    /// Request body ceiling. Screenshot-heavy agent conversations exceed
    /// Axum's 2 MB default, so the server setting is applied explicitly.
    max_body_bytes: usize,
    /// What `GET /v1/models` advertises (`server.model_list`). Resolution is
    /// never affected: a native id is callable bare or as `provider::model`
    /// even when the list only reports aliases.
    model_list: crate::config::ModelListScope,
}

impl ApiState {
    pub fn new(registry: Arc<ProviderRegistry>, catalog: ModelCatalog, auth: ApiKeyAuth) -> Self {
        Self {
            registry,
            catalog: CatalogHandle::new(catalog),
            auth: Arc::new(auth),
            router: None,
            routes: None,
            storage: None,
            cors_origins: Vec::new(),
            max_body_bytes: 16 * 1024 * 1024,
            model_list: crate::config::ModelListScope::All,
        }
    }

    /// Choose what `GET /v1/models` advertises (`server.model_list`).
    pub fn with_model_list(mut self, scope: crate::config::ModelListScope) -> Self {
        self.model_list = scope;
        self
    }

    /// Answer CORS preflight for the given origins instead of relying on a
    /// same-origin proxy. `*` allows any origin; the API key is still required.
    pub fn with_cors_origins(mut self, origins: Vec<String>) -> Self {
        self.cors_origins = origins;
        self
    }

    /// Raise the body ceiling (`server.max_body_bytes`).
    pub fn with_max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    /// Share one catalogue with the admin panel, which owns the refresh button.
    pub fn with_catalog_handle(mut self, catalog: CatalogHandle) -> Self {
        self.catalog = catalog;
        self
    }

    /// Attach account routing. Without it, chat calls still use a placeholder
    /// credential (mock-only behaviour used by API tests).
    pub fn with_router(mut self, router: SessionRouter) -> Self {
        self.router = Some(router);
        self
    }

    /// Attach persisted model aliases and request logging storage.
    pub fn with_model_routes(
        mut self,
        routes: Arc<ModelRouteService>,
        storage: crate::storage::Storage,
    ) -> Self {
        self.routes = Some(routes);
        self.storage = Some(storage);
        self
    }

    /// Discover models from the enabled providers and build the state.
    pub async fn discover(
        registry: Arc<ProviderRegistry>,
        keys: impl IntoIterator<Item = String>,
    ) -> Result<Self, GatewayError> {
        let credential = Credential::from_value(json!({}));
        let catalog = ModelCatalog::discover(&registry, &credential).await;
        Ok(Self::new(registry, catalog, ApiKeyAuth::new(keys)?))
    }
}

pub fn router(state: ApiState) -> Router {
    let cors = cors_layer(&state.cors_origins);
    let protected = Router::new()
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/responses", post(create_response))
        .route("/v1/messages", post(create_message))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_key,
        ));
    let app = Router::new().route("/health", get(health)).merge(protected);
    // Outermost layer: `CorsLayer` answers preflight itself, so a browser
    // probe with a dummy key never reaches `require_api_key`.
    let app = match cors {
        Some(layer) => app.layer(layer),
        None => app,
    };
    let limit = state.max_body_bytes;
    app.layer(axum::extract::DefaultBodyLimit::max(limit))
        .with_state(state)
}

/// `None` keeps the historical same-origin-only behaviour.
fn cors_layer(origins: &[String]) -> Option<CorsLayer> {
    if origins.is_empty() {
        return None;
    }
    let allow = if origins.iter().any(|origin| origin.trim() == "*") {
        AllowOrigin::any()
    } else {
        AllowOrigin::list(
            origins
                .iter()
                .filter_map(|origin| HeaderValue::from_str(origin.trim()).ok()),
        )
    };
    Some(
        CorsLayer::new()
            .allow_origin(allow)
            .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
            // The origin list is the gate; the key check still applies to every
            // call, and browser clients send vendor header names we cannot
            // enumerate (x-api-key, anthropic-*, x-goog-api-key).
            .allow_headers(Any)
            .expose_headers([header::CONTENT_TYPE])
            .max_age(std::time::Duration::from_secs(3600)),
    )
}

async fn require_api_key(
    State(state): State<ApiState>,
    mut request: Request,
    next: Next,
) -> Response {
    let identity = presented_key(request.headers()).and_then(|key| state.auth.identify(key));
    match identity {
        Some(identity) => {
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        None => error_response(&GatewayError::auth_invalid(
            "a valid gateway API key is required",
        )),
    }
}

fn error_response(err: &GatewayError) -> Response {
    let status = err.kind.http_status();
    let mut response = (status, Json(openai_error_body(err))).into_response();
    if let Some(seconds) = err.retry_after {
        if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    response
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "version": crate::VERSION }))
}

async fn list_models(State(state): State<ApiState>) -> Response {
    let mut data = Vec::new();
    let catalog = state.catalog.current().await;
    if let Some(routes) = &state.routes {
        if let Ok(views) =
            crate::model_service::list_aliases(routes.storage(), &state.registry).await
        {
            for view in views {
                if let Some(item) =
                    crate::model_service::alias_model_json(&view, &state.registry, &catalog)
                {
                    data.push(item);
                }
            }
        }
    }
    // `server.model_list = "aliases"` keeps the picker to the multi-target
    // aliases. Native ids stay resolvable (bare or `provider::model`); they are
    // simply not advertised, because the same upstream id appears once per
    // provider and most of those duplicates only resolve after disambiguation.
    // An alias-less deployment falls back to the native list: an empty
    // `/v1/models` would leave a fresh client with nothing to pick.
    if matches!(state.model_list, crate::config::ModelListScope::Aliases) && !data.is_empty() {
        return Json(json!({ "object": "list", "data": data })).into_response();
    }
    for entry in catalog.enabled(&state.registry) {
        let Some(provider) = state.registry.get(&entry.provider) else {
            continue;
        };
        let info = provider.info();
        data.push(json!({
            "id": entry.id,
            "object": "model",
            "created": 0,
            "owned_by": entry.provider.to_string(),
            "display_name": entry.display_name.clone().unwrap_or_else(|| entry.id.clone()),
            "context_window": entry.context_window,
            "max_output": entry.max_output,
            "polygate": {
                "provider": entry.provider.to_string(),
                "kind": entry.provider.kind.as_str(),
                "region": entry.provider.region.as_str(),
                "mock": info.is_mock(),
                "test_model": info.is_mock(),
                "verification": info.verification.as_str(),
                "capabilities": {
                    "vision": entry.supports_vision
                        || crate::model_service::verified_vision(
                            entry.provider.kind,
                            entry.provider.region,
                            &entry.id,
                        ),
                },
            }
        }));
    }
    Json(json!({ "object": "list", "data": data })).into_response()
}

async fn chat_completions(
    State(state): State<ApiState>,
    Extension(identity): Extension<ApiKeyIdentity>,
    headers: HeaderMap,
    payload: Result<Json<ChatCompletionRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match payload {
        Ok(json) => json,
        Err(rejection) => {
            return error_response(&GatewayError::bad_request(format!(
                "invalid request body: {}",
                rejection.body_text()
            )))
        }
    };
    match handle_wire(&state, &identity, &headers, request).await {
        Ok(response) => response,
        Err(err) => error_response(&err),
    }
}

async fn create_response(
    State(state): State<ApiState>,
    Extension(identity): Extension<ApiKeyIdentity>,
    headers: HeaderMap,
    payload: Result<Json<responses::ResponsesRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match payload {
        Ok(json) => json,
        Err(rejection) => {
            return error_response(&GatewayError::bad_request(format!(
                "invalid request body: {}",
                rejection.body_text()
            )))
        }
    };
    match handle_wire(&state, &identity, &headers, request).await {
        Ok(response) => response,
        Err(err) => error_response(&err),
    }
}

async fn create_message(
    State(state): State<ApiState>,
    Extension(identity): Extension<ApiKeyIdentity>,
    headers: HeaderMap,
    payload: Result<Json<anthropic::AnthropicRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match payload {
        Ok(json) => json,
        Err(rejection) => {
            return anthropic_error_response(&GatewayError::bad_request(format!(
                "invalid request body: {}",
                rejection.body_text()
            )))
        }
    };
    match handle_wire(&state, &identity, &headers, request).await {
        Ok(response) => response,
        Err(err) => anthropic_error_response(&err),
    }
}

fn anthropic_error_response(err: &GatewayError) -> Response {
    let status = err.kind.http_status();
    let mut response = (status, Json(crate::error::anthropic_error_body(err))).into_response();
    if let Some(seconds) = err.retry_after {
        if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    response
}

/// Per-target retry budget (same account, recoverable errors). It is NOT a
/// global cap: an alias may list ten targets, and three failures on the first
/// few must not stop the healthy ones from being tried.
const MAX_TARGET_ATTEMPTS: usize = 3;
/// How much upstream input a single client request may spend on failover,
/// relative to one attempt's estimated input. `2` lets one full replay happen
/// (auth/429 on the first target, one healthy retry) but stops a 400k-token
/// conversation from being replayed into five full upstream calls — the cadence
/// upstream risk engines flag as machine traffic.
const RETRY_INPUT_BUDGET_MULTIPLIER: u64 = 2;
/// A rate-limited pool (every account answered 429) is frequently just full,
/// not broken: CodeArts closes a session slightly after the 60 s start window
/// frees the slot, so an immediate retry hits the same wall. Rather than
/// failing the client, wait out the remaining session TTL within this budget.
const RATE_LIMIT_WAIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(40);
const RATE_LIMIT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(3);
/// How long a stream is sniffed for a request-level rejection before the
/// response is committed. This is deliberately short: it is not a first-token
/// timeout, so a slower model is never replaced and clients do not wait on
/// headers for longer than this.
const FIRST_PAYLOAD_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// Idle time between server keep-alive frames. A long prompt spends 10–35 s in
/// upstream prefill before the first content token, and the gateway sends no
/// bytes during that gap. Browsers and middle layers without a read timeout
/// would otherwise abort a request that is merely still thinking; a periodic
/// SSE comment keeps the connection alive and resets those idle timers without
/// touching the payload stream.
const SSE_KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
const SSE_KEEPALIVE_TEXT: &str = "keepalive";

/// Shared pipeline for every wire API: validate → resolve model → dispatch.
async fn handle_wire<W: WireRequest>(
    state: &ApiState,
    identity: &ApiKeyIdentity,
    headers: &HeaderMap,
    request: W,
) -> Result<Response, GatewayError> {
    request.validate()?;
    let streaming = request.streaming();
    let needs = request.route_needs();
    // Resolve before touching any provider: an unknown or ambiguous model must
    // not cause an upstream call.
    let resolved = match resolve_model(state, request.model(), needs).await {
        Ok(resolved) => resolved,
        Err(error) => {
            if let Some(storage) = state.storage.as_ref() {
                LogContext {
                    storage: storage.clone(),
                    request_id: Uuid::new_v4().to_string(),
                    provider: None,
                    provider_kind: "unknown".into(),
                    region: None,
                    account_id: None,
                    api_key_id: identity.api_key_id.clone(),
                    model_alias: request.model().to_string(),
                    upstream_model: String::new(),
                    api: request.api_name(),
                    stream: streaming,
                    real_model: None,
                    started: std::time::Instant::now(),
                }
                .write(error.kind.http_status().as_u16(), Some(error.kind), 0, 0)
                .await;
            }
            return Err(error);
        }
    };
    dispatch(state, identity, headers, &request, &resolved, streaming).await
}

async fn resolve_model(
    state: &ApiState,
    name: &str,
    needs: RouteNeeds,
) -> Result<ResolvedModel, GatewayError> {
    match &state.routes {
        Some(service) => {
            let catalog = state.catalog.current().await;
            service
                .resolve(&state.registry, &catalog, name, needs)
                .await
        }
        None => legacy_resolve(state, name, needs).await,
    }
}

/// Pre-alias behaviour for API tests that build `ApiState` without storage.
async fn legacy_resolve(
    state: &ApiState,
    name: &str,
    needs: RouteNeeds,
) -> Result<ResolvedModel, GatewayError> {
    let catalog = state.catalog.current().await;
    let entry = catalog
        .resolve(&state.registry, name.trim())
        .ok_or_else(|| {
            GatewayError::model_unavailable(format!("model `{name}` is not available"))
        })?;
    let declared = state
        .registry
        .capabilities(&entry.provider)
        .unwrap_or_default();
    let mut capabilities = crate::model_service::RouteCapabilities::default().effective(&declared);
    capabilities.vision |= entry.supports_vision
        || crate::model_service::verified_vision(
            entry.provider.kind,
            entry.provider.region,
            &entry.id,
        );
    if let Some(missing) = needs.missing(&capabilities) {
        return Err(GatewayError::bad_request(format!(
            "model `{name}` does not support {missing}"
        )));
    }
    let provider_id = state
        .registry
        .get(&entry.provider)
        .map(|info| info.info().id)
        .unwrap_or_else(|| entry.provider.to_string());
    Ok(ResolvedModel {
        exposed_id: entry.id.clone(),
        is_alias: false,
        targets: vec![RouteTarget {
            route_id: None,
            provider: entry.provider,
            provider_id,
            upstream_id: entry.upstream_id.clone(),
            display_name: entry.display_name.clone(),
            capabilities,
            priority: 0,
            weight: 1,
        }],
    })
}

fn route_needs(request: &ChatCompletionRequest) -> RouteNeeds {
    let tools = request
        .tools
        .as_ref()
        .map(|tools| !tools.is_empty())
        .unwrap_or(false)
        || request.tool_choice.is_some();
    let vision = request.messages.iter().any(|message| {
        message
            .content
            .as_ref()
            .map(wire::content_has_image)
            .unwrap_or(false)
    });
    RouteNeeds {
        streaming: request.streaming(),
        tools,
        vision,
    }
}

/// Send one internal request through the resolved targets.
///
/// Retry policy: an automatic retry is only allowed while nothing has been
/// sent to the client and the failure class is safe to repeat (auth rejection,
/// 402/429, local no-capacity, model mismatch). Transport failures, timeouts
/// and 5xx are *uncertain* — the upstream may have executed the request — so
/// they are returned instead of duplicated.
async fn dispatch<W: WireRequest>(
    state: &ApiState,
    identity: &ApiKeyIdentity,
    headers: &HeaderMap,
    request: &W,
    resolved: &ResolvedModel,
    streaming: bool,
) -> Result<Response, GatewayError> {
    let started = std::time::Instant::now();
    let session_id = session_id_for(
        headers,
        request.session_hint().or_else(|| request.first_user_text()),
    )
    .unwrap_or_else(|| format!("auto-{}", Uuid::new_v4().simple()));
    let capability = if streaming {
        Capability::Streaming
    } else {
        Capability::Chat
    };
    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<GatewayError> = None;
    let mut final_log: Option<LogContext> = None;
    // Failover is only worth it while the *conversation* stays cheap. A retry
    // resends the whole history, so a 400k-token context retried five times is
    // five full upstream calls — the cadence an upstream risk engine reads as
    // machine traffic (Raccoon 200109). Estimate the request's input once, allow
    // only a small multiple of it across all attempts, and stop switching when
    // that is spent; the client gets the real error instead of a replay storm.
    let estimated_input = request
        .to_chat_request(
            resolved
                .targets
                .first()
                .map(|target| target.upstream_id.as_str())
                .unwrap_or(resolved.exposed_id.as_str()),
            String::new(),
        )
        .map(|internal| crate::providers::estimated_input_tokens(&internal))
        .unwrap_or(0);
    let input_budget = estimated_input.saturating_mul(RETRY_INPUT_BUDGET_MULTIPLIER);
    let mut retried_input: u64 = 0;
    // Context-window guard: an alias may fan out to upstreams whose declared
    // input windows differ by an order of magnitude (a 180k Qoder model beside
    // a 1M one). Sending an 800k prompt to the 180k target is what makes the
    // upstream cut the stream halfway and the client show "output stopped".
    // Prefer the targets that declare room for the estimated prompt; when none
    // does, keep the full list so the upstream still gets a chance to answer
    // (a declared window can be conservative) and the client sees a real error
    // instead of a silent truncation.
    let fitting: Vec<RouteTarget> = if resolved.is_alias && estimated_input > 0 {
        let catalog = state.catalog.current().await;
        let mut fits = Vec::new();
        let mut skipped = Vec::new();
        for target in &resolved.targets {
            let (window, _) = catalog.model_limits(&target.provider, &target.upstream_id);
            match window {
                Some(window) if estimated_input > window => {
                    skipped.push(format!(
                        "{}::{} ({window})",
                        target.provider_id, target.upstream_id
                    ));
                }
                _ => fits.push(target.clone()),
            }
        }
        if !skipped.is_empty() {
            tracing::warn!(
                alias = %resolved.exposed_id,
                estimated_input,
                skipped = %skipped.join(", "),
                "skipping alias targets whose declared context window is too small"
            );
        }
        fits
    } else {
        Vec::new()
    };
    let candidates: &[RouteTarget] = if fitting.is_empty() {
        &resolved.targets
    } else {
        &fitting
    };

    loop {
        for target in order_targets(candidates, &session_id) {
            let provider = match state
                .registry
                .require_capability(&target.provider, capability)
            {
                Ok(provider) => provider,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            let mut attempts = 0usize;
            loop {
                if attempts >= MAX_TARGET_ATTEMPTS {
                    break;
                }
                attempts += 1;
                let route = match (&state.router, target.provider.kind) {
                    (Some(router), kind) if kind != ProviderKind::Mock => {
                        let key = SessionKey::new(session_id.clone(), kind, target.provider.region);
                        // A conversation resolved through an alias is kept on one
                        // provider *and* one account for the binding TTL. Picking a
                        // different account per request throws away the upstream
                        // prompt cache and changes quality mid-task.
                        let opened = if resolved.is_alias {
                            router
                                .open_affine(key, &excluded, Some(&target.upstream_id))
                                .await
                        } else {
                            router
                                .open_excluding(key, &excluded, Some(&target.upstream_id))
                                .await
                        };
                        match opened {
                            Ok(route) => Some(route),
                            Err(error) => {
                                // Keep the upstream failure that triggered the
                                // retry: "no other account" is only a consequence.
                                if last_error.is_none()
                                    || !matches!(error.kind, ErrorKind::NoCapacity)
                                {
                                    last_error = Some(error);
                                }
                                break;
                            }
                        }
                    }
                    _ => None,
                };
                // Park a rate-limit cooldown at model granularity only where the
                // upstream limit really is model-scoped: DuMate's
                // `Guard-Retry-After-Ms` throttles one model (observed: a 429 on
                // deepseek leaves glm answerable), so a 429 there must not take
                // the whole account out of rotation. Other providers publish a
                // generic `Retry-After` whose scope is unknown; they keep the
                // account-wide park.
                let (credential, context) = match &route {
                    Some(route) => {
                        if target.provider.kind == ProviderKind::Dumate {
                            route.set_model(target.upstream_id.clone());
                        }
                        (route.credential().clone(), route.provider_context())
                    }
                    None => (
                        Credential::from_value(json!({})),
                        ProviderContext::default(),
                    ),
                };
                let log = state.storage.as_ref().map(|storage| LogContext {
                    storage: storage.clone(),
                    request_id: Uuid::new_v4().to_string(),
                    provider: Some(target.provider_id.clone()),
                    provider_kind: target.provider.kind.as_str().to_string(),
                    region: Some(target.provider.region.as_str().to_string()),
                    account_id: route.as_ref().map(|route| route.account_id().to_string()),
                    api_key_id: identity.api_key_id.clone(),
                    model_alias: resolved.exposed_id.clone(),
                    upstream_model: target.upstream_id.clone(),
                    api: request.api_name(),
                    stream: streaming,
                    real_model: None,
                    started,
                });
                final_log = log.clone();
                // Every attempt resends the full history. Once the accumulated
                // estimate passes the budget, stop switching: another replay is
                // a full upstream call, which is exactly the cadence a risk
                // engine flags. The client gets the real error instead.
                retried_input = retried_input.saturating_add(estimated_input);
                let internal = match request
                    .to_chat_request(&target.upstream_id, Uuid::new_v4().to_string())
                {
                    Ok(internal) => internal,
                    Err(error) => {
                        if let Some(route) = route {
                            fail_route(state, Some(route), Some(&target.upstream_id), &error).await;
                        }
                        return Err(error);
                    }
                };

                if streaming {
                    match provider
                        .chat_stream_with_context(&context, &credential, internal)
                        .await
                    {
                        Ok(stream) => {
                            // An upstream can accept the request (HTTP 200) and
                            // then reject it in the first SSE frame: Qoder's
                            // `{"code":"112"}` envelope, JoyCode's `error`
                            // object, Comate's EXCEPTION frame. Headers are not
                            // committed yet, so wait for the first content
                            // event and fall over instead of relaying a
                            // provider error to a client that asked for the
                            // alias.
                            let (prefix, stream) = match prefetch_first_payload(stream).await {
                                Ok(Prefetch::Ready(prefix, stream))
                                | Ok(Prefetch::Slow(prefix, stream)) => (prefix, stream),
                                Err(error) => {
                                    let account =
                                        route.as_ref().map(|route| route.account_id().to_string());
                                    let again =
                                        retry_same_target(&error) && retried_input < input_budget;
                                    fail_route(state, route, Some(&target.upstream_id), &error)
                                        .await;
                                    exclude_account(&mut excluded, account);
                                    last_error = Some(error);
                                    if again {
                                        continue;
                                    }
                                    break;
                                }
                            };
                            let stream: ChatStream = if prefix.is_empty() {
                                stream
                            } else {
                                Box::pin(stream::iter(prefix.into_iter().map(Ok)).chain(stream))
                            };
                            let stream = match (state.router.clone(), route) {
                                (Some(router), Some(route)) => leased_stream(stream, router, route),
                                _ => stream,
                            };
                            let stream = match log {
                                Some(log) => observing_stream(stream, log),
                                None => stream,
                            };
                            let translator = request.translator(resolved.exposed_id.clone());
                            let body = sse::to_sse(stream, translator);
                            return Ok(Sse::new(body)
                                .keep_alive(
                                    KeepAlive::new()
                                        .interval(SSE_KEEPALIVE_INTERVAL)
                                        .text(SSE_KEEPALIVE_TEXT),
                                )
                                .into_response());
                        }
                        Err(error) => {
                            let account =
                                route.as_ref().map(|route| route.account_id().to_string());
                            let again = retry_same_target(&error) && retried_input < input_budget;
                            fail_route(state, route, Some(&target.upstream_id), &error).await;
                            exclude_account(&mut excluded, account);
                            last_error = Some(error);
                            if again {
                                continue;
                            }
                            break;
                        }
                    }
                } else {
                    match provider
                        .chat_with_context(&context, &credential, internal)
                        .await
                    {
                        Ok(response) => {
                            if is_empty_completion(&response) {
                                let error = GatewayError::new(
                                    ErrorKind::UpstreamServer,
                                    "provider returned an empty completion",
                                );
                                let account =
                                    route.as_ref().map(|route| route.account_id().to_string());
                                let again =
                                    retry_same_target(&error) && retried_input < input_budget;
                                fail_route(state, route, Some(&target.upstream_id), &error).await;
                                exclude_account(&mut excluded, account);
                                last_error = Some(error);
                                if again {
                                    continue;
                                }
                                break;
                            }
                            if let (Some(router), Some(route)) = (&state.router, route) {
                                router.finish(route).await;
                            }
                            let (input, output) = response
                                .usage
                                .map(|usage| {
                                    (usage.input_tokens as i64, usage.output_tokens as i64)
                                })
                                .unwrap_or((0, 0));
                            let body = match request.render(&response, &resolved.exposed_id) {
                                Ok(body) => body,
                                Err(error) => {
                                    if let Some(log) = log {
                                        log.write(
                                            error.kind.http_status().as_u16(),
                                            Some(error.kind),
                                            input,
                                            output,
                                        )
                                        .await;
                                    }
                                    return Err(error);
                                }
                            };
                            if let Some(log) = log {
                                log.with_real_model(response.real_model.clone())
                                    .write(200, None, input, output)
                                    .await;
                            }
                            record_usage(state, target, &resolved.exposed_id, &response, "ok")
                                .await;
                            return Ok(Json(body).into_response());
                        }
                        Err(error) => {
                            let account =
                                route.as_ref().map(|route| route.account_id().to_string());
                            let again = retry_same_target(&error) && retried_input < input_budget;
                            fail_route(state, route, Some(&target.upstream_id), &error).await;
                            exclude_account(&mut excluded, account);
                            last_error = Some(error);
                            if again {
                                continue;
                            }
                            break;
                        }
                    }
                }
            }
        }

        // Every account answered with a rate limit. Two very different cases
        // land here:
        //
        // * a pool briefly full of upstream slots (CodeArts frees a session a
        //   moment after its start window closes). No account was individually
        //   told to wait, so a short delay is worth it.
        // * an *account-level* limit the upstream parked with an explicit
        //   duration (`DuMate` `Guard-Retry-After-Ms`, `Retry-After`). The
        //   scheduler has already parked those accounts for that long; sleeping
        //   3 s and retrying the same excluded set spins for the whole budget
        //   and still answers 429. Return at once instead, with `Retry-After`.
        let rate_limited = state.router.is_some()
            && matches!(
                last_error.as_ref(),
                Some(error) if error.kind == ErrorKind::RateLimited
            );
        let parked_by_upstream = last_error
            .as_ref()
            .is_some_and(|error| error.retry_after.is_some());
        if rate_limited && !parked_by_upstream && started.elapsed() < RATE_LIMIT_WAIT_BUDGET {
            excluded.clear();
            tokio::time::sleep(RATE_LIMIT_RETRY_DELAY).await;
            continue;
        }
        break;
    }

    let error = last_error.unwrap_or_else(|| {
        GatewayError::model_unavailable(format!(
            "no route target for `{}` could serve the request",
            resolved.exposed_id
        ))
    });
    if let Some(log) = final_log {
        log.write(error.kind.http_status().as_u16(), Some(error.kind), 0, 0)
            .await;
    }
    Err(error)
}

/// Order alias targets for one request.
///
/// Tiers keep the documented failover semantics: every target of a higher
/// `priority` is tried before any lower tier, in the configured order. Inside
/// the highest tier the order is decided per session by weighted rendezvous
/// hashing, so a conversation stays on one provider while separate sessions
/// spread over the group in proportion to `weight`.
fn order_targets<'a>(targets: &'a [RouteTarget], session_id: &str) -> Vec<&'a RouteTarget> {
    let mut ordered = Vec::with_capacity(targets.len());
    let mut rest = targets;
    let mut first_tier = true;
    while let Some(top) = rest.first() {
        let end = rest
            .iter()
            .position(|target| target.priority < top.priority)
            .unwrap_or(rest.len());
        let (tier, tail) = rest.split_at(end);
        if first_tier && tier.len() > 1 {
            let mut ranked: Vec<(f64, &RouteTarget)> = tier
                .iter()
                .map(|target| (rendezvous_score(session_id, target), target))
                .collect();
            ranked.sort_by(|a, b| {
                b.0.total_cmp(&a.0)
                    .then_with(|| a.1.provider_id.cmp(&b.1.provider_id))
            });
            ordered.extend(ranked.into_iter().map(|(_, target)| target));
        } else {
            ordered.extend(tier);
        }
        first_tier = false;
        rest = tail;
    }
    ordered
}

/// Weighted rendezvous score: `u^(1/weight)` with `u` uniform in `(0, 1)`.
/// The largest score wins, so a target's chance of owning a session is
/// proportional to its weight, and adding or removing a target only reshuffles
/// the sessions that hashed to it.
fn rendezvous_score(session_id: &str, target: &RouteTarget) -> f64 {
    let digest = Sha256::new_with_prefix(format!(
        "{session_id}|{}|{}",
        target.provider_id, target.upstream_id
    ))
    .finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let unit = (u64::from_be_bytes(bytes) as f64 + 1.0) / (u64::MAX as f64 + 2.0);
    unit.powf(1.0 / f64::from(target.weight.max(1)))
}

fn exclude_account(excluded: &mut Vec<String>, account: Option<String>) {
    if let Some(account) = account {
        if !excluded.contains(&account) {
            excluded.push(account);
        }
    }
}

/// Failures that another *account* of the same provider may not share. A model
/// mismatch is target-level: it moves to the next configured target instead.
///
/// Timeouts and transport failures deliberately return `false`: the inner loop
/// then breaks out to the next target in the alias. Retrying the same slow
/// cross-border upstream three times would burn 90 s while healthy targets sit
/// later in the list.
fn retry_same_target(error: &GatewayError) -> bool {
    matches!(
        error.kind,
        ErrorKind::AuthExpired
            | ErrorKind::AuthInvalid
            | ErrorKind::AccountDisabled
            | ErrorKind::ChannelRestricted
            | ErrorKind::RateLimited
            | ErrorKind::QuotaExhausted
            | ErrorKind::NoCapacity
    )
}

/// Best-effort request accounting; a logging failure never fails the request.
async fn record_usage(
    state: &ApiState,
    target: &RouteTarget,
    exposed_model: &str,
    response: &crate::protocol::ChatResponse,
    status: &str,
) {
    let Some(storage) = state.storage.as_ref() else {
        return;
    };
    let (input, output) = response
        .usage
        .map(|usage| (usage.input_tokens as i64, usage.output_tokens as i64))
        .unwrap_or((0, 0));
    let event = crate::storage::NewUsageEvent {
        request_id: Uuid::new_v4().to_string(),
        provider_kind: target.provider.kind.as_str().to_string(),
        account_id: None,
        model: Some(exposed_model.to_string()),
        input_tokens: input,
        output_tokens: output,
        status: status.to_string(),
    };
    if let Err(error) = storage.usage().record(&event).await {
        tracing::warn!(error = %error.message, "could not record usage");
    }
}

async fn fail_route(
    state: &ApiState,
    route: Option<RouteLease>,
    model: Option<&str>,
    error: &GatewayError,
) {
    if let (Some(router), Some(route)) = (&state.router, route) {
        // A model-scoped rejection (the account is not entitled to this exact
        // model) parks the pair so the next session skips it instead of
        // burning one upstream call per conversation. Account health is left
        // untouched: the credential is fine, only this model is unusable.
        if matches!(error.kind, ErrorKind::ModelUnavailable) {
            router.quarantine_model(route.account_id(), model);
        }
        router.report_failure(&route, error).await;
        router.finish(route).await;
    }
}

/// True for events that carry model output. `Start`/`Usage` prove the
/// transport works but not that the upstream accepted the *request*; a
/// `Finish` without any output is handled separately as an empty completion.
fn is_payload_event(event: &StreamEvent) -> bool {
    matches!(
        event,
        StreamEvent::TextDelta { .. }
            | StreamEvent::ReasoningDelta { .. }
            | StreamEvent::ToolCallStart { .. }
            | StreamEvent::ToolCallArgsDelta { .. }
    )
}

/// A completed response with no text, reasoning or tool calls is not a usable
/// answer even though its HTTP status is 200. Treat it like a target-level
/// failure so an alias can try the next target; refusals and cancellations are
/// real outcomes and are kept.
fn is_empty_completion(response: &crate::protocol::ChatResponse) -> bool {
    if matches!(
        response.finish_reason,
        FinishReason::ContentFilter | FinishReason::Cancelled
    ) {
        return false;
    }
    if !response.message.text_content().trim().is_empty() {
        return false;
    }
    if response.message.tool_calls().next().is_some() {
        return false;
    }
    !response.message.content.iter().any(|block| {
        matches!(
            block,
            crate::protocol::ContentBlock::Reasoning { text } if !text.trim().is_empty()
        )
    })
}

/// Outcome of the short first-frame inspection.
enum Prefetch {
    /// A content event arrived; the prefix is replayed before the rest.
    Ready(Vec<StreamEvent>, ChatStream),
    /// The sniff budget expired with no content. The attempt proceeds as-is:
    /// slow models must never be replaced just because they think for a while.
    Slow(Vec<StreamEvent>, ChatStream),
}

/// Sniff at most [`FIRST_PAYLOAD_BUDGET`] for a request-level rejection.
///
/// A terminal error before any content becomes an ordinary dispatch error so
/// the alias can move to the next target; `Start`/`Usage` are kept as a prefix.
/// On budget expiry the attempt is returned untouched (prefix + remaining
/// stream), so a slow first token is not mistaken for a failure and clients do
/// not wait longer than the sniff window for response headers.
///
/// A stream that ends before any payload is treated as truncation: callers
/// never saw a `Finish`, and a healthy provider always terminates explicitly.
async fn prefetch_first_payload(stream: ChatStream) -> Result<Prefetch, GatewayError> {
    prefetch_first_payload_within(stream, FIRST_PAYLOAD_BUDGET).await
}

async fn prefetch_first_payload_within(
    mut stream: ChatStream,
    budget: std::time::Duration,
) -> Result<Prefetch, GatewayError> {
    let deadline = tokio::time::Instant::now() + budget;
    let mut prefix = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(Prefetch::Slow(prefix, stream));
        }
        let next = match tokio::time::timeout(remaining, stream.next()).await {
            Ok(next) => next,
            Err(_) => return Ok(Prefetch::Slow(prefix, stream)),
        };
        match next {
            Some(Ok(StreamEvent::Error { error })) => {
                return Err(GatewayError::new(error.kind, error.message));
            }
            // A Finish before any content is an empty completion, not a
            // successful answer: Qoder and JoyCode answer some request-level
            // refusals with HTTP 200, a terminal frame and zero output. The
            // client would render an empty turn ("it just stopped") with no
            // error, so treat it as a target-level failure and fail over.
            Some(Ok(StreamEvent::Finish { reason })) => {
                // A content filter refusal or a client cancellation is a real
                // outcome; retrying it elsewhere would either bypass the
                // filter or duplicate work the caller stopped.
                if matches!(
                    reason,
                    FinishReason::ContentFilter | FinishReason::Cancelled
                ) {
                    prefix.push(StreamEvent::Finish { reason });
                    return Ok(Prefetch::Ready(prefix, stream));
                }
                return Err(GatewayError::new(
                    ErrorKind::UpstreamServer,
                    "provider returned an empty completion",
                ));
            }
            Some(Ok(event)) => {
                let payload = is_payload_event(&event);
                prefix.push(event);
                if payload {
                    return Ok(Prefetch::Ready(prefix, stream));
                }
            }
            Some(Err(error)) => return Err(error),
            None => {
                return Err(GatewayError::new(
                    ErrorKind::UpstreamServer,
                    "provider closed the stream before producing output",
                ));
            }
        }
    }
}

/// Keep the session/account permits for the entire SSE body. A terminal error
/// triggers the same recovery policy as a pre-stream error; EOF (or a dropped
/// client) releases the permits.
fn leased_stream(inner: ChatStream, router: SessionRouter, route: RouteLease) -> ChatStream {
    struct State {
        inner: ChatStream,
        router: SessionRouter,
        route: Option<RouteLease>,
        recovered: bool,
    }

    let state = State {
        inner,
        router,
        route: Some(route),
        recovered: false,
    };
    Box::pin(stream::unfold(state, |mut state| async move {
        match state.inner.next().await {
            Some(Ok(event)) => {
                if let StreamEvent::Error { error } = &event {
                    if !state.recovered {
                        state.recovered = true;
                        if let Some(route) = state.route.take() {
                            let gateway_error =
                                GatewayError::new(error.kind, error.message.clone());
                            state.router.report_failure(&route, &gateway_error).await;
                            state.router.finish(route).await;
                        }
                    }
                }
                Some((Ok(event), state))
            }
            Some(Err(error)) => {
                if !state.recovered {
                    state.recovered = true;
                    if let Some(route) = state.route.take() {
                        state.router.report_failure(&route, &error).await;
                        state.router.finish(route).await;
                    }
                }
                Some((Err(error), state))
            }
            None => {
                if let Some(route) = state.route.take() {
                    state.router.finish(route).await;
                }
                None
            }
        }
    }))
}

/// Stable downstream session id: an explicit header wins; otherwise the first
/// user message plus the public model id gives a deterministic conversation
/// prefix (the CodeArts client has no session header of its own).
/// Conversation identity for affinity.
///
/// The model name is deliberately **not** part of the digest: switching models
/// in the middle of a task must not move the conversation to another provider,
/// which would throw away the upstream prompt cache and change the persona.
/// Without a header or a client-declared user, the first user message is the
/// stable anchor (it does not change as the history grows).
fn session_id_for(headers: &HeaderMap, text: Option<String>) -> Option<String> {
    if let Some(id) = crate::sessions::session_id_from_headers(headers) {
        return Some(id);
    }
    let text = text?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digest = Sha256::new_with_prefix(trimmed.as_bytes()).finalize();
    Some(format!("auto-{}", &hex::encode(digest)[..24]))
}
