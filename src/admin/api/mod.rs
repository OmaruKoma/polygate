//! Admin JSON API and the public OAuth callback page.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::accounts::{Account, AuthStatus};
use crate::config::{ProviderKind, Region};
use crate::error::{ErrorKind, GatewayError};
use crate::providers::{Capability, ProviderKey};
use crate::quota::QuotaSnapshot;
use crate::security::{generate_token, hash_token};

use super::account;
use super::{json_error, no_store, AdminState};

// ---------------------------------------------------------------------------
// Dashboard and read-only views
// ---------------------------------------------------------------------------

pub async fn alerts(State(state): State<AdminState>) -> Response {
    match super::alerts::snapshot(&state, chrono::Utc::now()).await {
        Ok(body) => json_ok(body),
        Err(error) => json_error(&error),
    }
}

pub async fn dashboard(State(state): State<AdminState>) -> Response {
    match dashboard_body(&state).await {
        Ok(body) => json_ok(body),
        Err(error) => json_error(&error),
    }
}

#[derive(Default)]
struct ProviderCredits {
    accounts: usize,
    unknown: usize,
    remaining: f64,
    total: f64,
    has_credits: bool,
    has_total: bool,
}

async fn dashboard_body(state: &AdminState) -> Result<Value, GatewayError> {
    let accounts = state.accounts.list().await?;
    let mut enabled = 0usize;
    let mut available = 0usize;
    let mut abnormal = 0usize;
    for account in &accounts {
        let status = state.accounts.credentials().status(&account.id).await?;
        let present = status.as_ref().is_some_and(|status| status.present);
        if account.enabled {
            enabled += 1;
        }
        if account.enabled && account.auth_status.is_dispatchable() && present {
            available += 1;
        }
        if !matches!(account.auth_status, AuthStatus::Unknown | AuthStatus::Valid)
            || account.last_error.is_some()
        {
            abnormal += 1;
        }
    }

    let mut quota_known = 0usize;
    let mut quota_unknown = 0usize;
    // Credits per (provider kind, region). Unknown stays unknown: an account
    // without a numeric credit balance is counted, never summed as zero.
    let mut credit_totals: std::collections::BTreeMap<(String, String), ProviderCredits> =
        std::collections::BTreeMap::new();
    for account in &accounts {
        let snapshot = state
            .storage
            .quota()
            .latest_for_account(&account.id)
            .await?;
        let known = snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.remaining.is_some());
        if known {
            quota_known += 1;
        } else {
            quota_unknown += 1;
        }

        let entry = credit_totals
            .entry((
                account.kind.as_str().to_string(),
                account.region.as_str().to_string(),
            ))
            .or_default();
        entry.accounts += 1;
        if !known {
            entry.unknown += 1;
        }
        if let Some(snapshot) = snapshot {
            if snapshot.unit == crate::quota::QuotaUnit::Credits {
                entry.has_credits = true;
                if let Some(remaining) = snapshot.remaining {
                    entry.remaining += remaining;
                }
                if let Some(total) = snapshot.total {
                    entry.total += total;
                    entry.has_total = true;
                }
            }
        }
    }
    let provider_credits: Vec<Value> = credit_totals
        .into_iter()
        .map(|((kind, region), totals)| {
            json!({
                "kind": kind,
                "region": region,
                "accounts": totals.accounts,
                "unknown": totals.unknown,
                "credits": totals.has_credits.then(|| json!({
                    "remaining": totals.remaining,
                    "total": totals.has_total.then_some(totals.total),
                })),
            })
        })
        .collect();

    let usage = state.storage.usage().summary(None).await?;
    let recent_usage = state.storage.usage().list_recent(5).await?;
    let recent_usage: Vec<Value> = recent_usage
        .into_iter()
        .map(|event| {
            json!({
                "request_id": event.request_id,
                "provider_kind": event.provider_kind,
                "model": event.model,
                "status": event.status,
                "input_tokens": event.input_tokens,
                "output_tokens": event.output_tokens,
                "created_at": event.created_at,
            })
        })
        .collect();

    let since = chrono::Utc::now() - chrono::Duration::hours(24);
    let logs = state.storage.request_logs().summary_since(since).await?;
    let recent_errors: Vec<Value> = state
        .storage
        .request_logs()
        .list_failures(5)
        .await?
        .into_iter()
        .map(|log| {
            json!({
                "request_id": log.request_id,
                "provider_kind": log.provider_kind,
                "model": log.model_alias,
                "api": log.api,
                "http_status": log.http_status,
                "error_category": log.error_category,
                "latency_ms": log.latency_ms,
                "created_at": log.created_at,
            })
        })
        .collect();
    let success_rate = if logs.total > 0 {
        Some((logs.total - logs.failures) as f64 / logs.total as f64)
    } else {
        None
    };

    let mut latest_checkin = None;
    let mut latest_checkin_at = None;
    let mut recent_accounts = Vec::new();
    let mut ordered = accounts.clone();
    ordered.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
    for account in ordered.iter().take(5) {
        recent_accounts.push(account::view(state, account).await);
    }
    for account in &accounts {
        if let Some(run) = state
            .checkin
            .history(&account.id, 1)
            .await?
            .into_iter()
            .next()
        {
            if latest_checkin_at
                .map(|at| run.updated_at > at)
                .unwrap_or(true)
            {
                latest_checkin_at = Some(run.updated_at);
                latest_checkin = Some(json!({
                    "account_id": account.id,
                    "account_name": account.name,
                    "business_date": run.business_date,
                    "status": run.status.as_str(),
                    "summary": run.summary,
                    "completed_at": run.completed_at,
                    "updated_at": run.updated_at,
                }));
            }
        }
    }

    Ok(json!({
        "providers": {
            "total": state.registry.list_all().len(),
            "enabled": state.registry.list_enabled().len(),
            "implemented": state.registry.list_all().iter().map(|info| info.kind.as_str()).collect::<std::collections::BTreeSet<_>>(),
        },
        "accounts": {
            "total": accounts.len(),
            "enabled": enabled,
            "available": available,
            "abnormal": abnormal,
        },
        "quota": {
            "known": quota_known,
            "unknown": quota_unknown,
            "by_provider": provider_credits,
        },
        "requests": {
            "total": usage.requests,
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "recent": recent_usage,
        },
        "routing": {
            "success_rate_24h": success_rate,
            "requests_24h": logs.total,
            "failures_24h": logs.failures,
            "avg_latency_ms_24h": logs.avg_latency_ms,
            "recent_errors": recent_errors,
            "strategy": match state.scheduler.config().strategy {
                crate::config::SchedulerStrategy::RoundRobin => "round_robin",
                crate::config::SchedulerStrategy::SmoothWeightedRoundRobin => "smooth_weighted_round_robin",
                crate::config::SchedulerStrategy::LeastConnections => "least_connections",
            },
        },
        "checkin": {
            "latest": latest_checkin,
        },
        "recent_accounts": recent_accounts,
    }))
}

pub async fn providers(State(state): State<AdminState>) -> Response {
    match providers_body(&state).await {
        Ok(body) => json_ok(body),
        Err(error) => json_error(&error),
    }
}

async fn providers_body(state: &AdminState) -> Result<Value, GatewayError> {
    let accounts = state.accounts.list().await?;
    let mut items = Vec::new();
    for info in state.registry.list_all() {
        let mut account_count = 0usize;
        let mut credential_count = 0usize;
        for account in &accounts {
            if account.kind != info.kind || account.region != info.region {
                continue;
            }
            account_count += 1;
            if state
                .accounts
                .credentials()
                .status(&account.id)
                .await?
                .is_some_and(|status| status.present)
            {
                credential_count += 1;
            }
        }
        let capabilities = state.registry.capabilities(&info.key());
        items.push(json!({
            "id": info.id,
            "kind": info.kind.as_str(),
            "region": info.region.as_str(),
            "display_name": info.display_name,
            "verification": info.verification.as_str(),
            "enabled": info.enabled,
            "account_count": account_count,
            "credential_count": credential_count,
            "capabilities": capabilities.map(|caps| json!({
                "authentication": caps.get(Capability::Authentication),
                "model_discovery": caps.get(Capability::ModelDiscovery),
                "quota": caps.get(Capability::Quota),
                "chat": caps.get(Capability::Chat),
                "streaming": caps.get(Capability::Streaming),
                "tool_calling": caps.get(Capability::ToolCalling),
            })),
        }));
    }
    Ok(json!({"items": items}))
}

pub async fn models(State(state): State<AdminState>) -> Response {
    let catalog = state.catalog.current().await;
    let discovered_at = catalog.discovered_at();
    let items: Vec<Value> = catalog
        .entries()
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "provider": entry.provider.to_string(),
                "kind": entry.provider.kind.as_str(),
                "region": entry.provider.region.as_str(),
                "display_name": entry.display_name,
                "context_window": entry.context_window,
                "max_output": entry.max_output,
                "available": state.registry.is_enabled(&entry.provider),
                "discovered_at": discovered_at,
            })
        })
        .collect();
    json_ok(json!({"items": items, "discovered_at": discovered_at}))
}

/// Re-run discovery for every enabled provider and swap the catalogue.
///
/// Startup discovery is a single shot: a provider whose credential expired
/// while the process was down contributes no models, and only a restart fixed
/// it before. The admin panel calls this instead.
pub async fn refresh_models(State(state): State<AdminState>) -> Response {
    // The admin refresh is interactive: it may wait longer than startup,
    // which must not delay the listener.
    let catalog = crate::api::ModelCatalog::discover_with_accounts_within(
        &state.registry,
        &state.accounts,
        std::time::Duration::from_secs(60),
    )
    .await;
    let mut providers: Vec<Value> = Vec::new();
    for info in state.registry.list_enabled() {
        let key = info.key();
        let count = catalog
            .entries()
            .iter()
            .filter(|entry| entry.provider == key)
            .count();
        if count > 0 {
            providers.push(json!({
                "provider": info.id,
                "kind": key.kind.as_str(),
                "region": key.region.as_str(),
                "models": count,
            }));
        }
    }
    let total = catalog.len();
    let upgraded = state.catalog.replace(catalog).await;
    json_ok(json!({
        "total": total,
        "providers": providers,
        "discovered_at": upgraded.discovered_at(),
    }))
}

// ---------------------------------------------------------------------------
// Model aliases / routes
// ---------------------------------------------------------------------------

pub async fn model_routes(State(state): State<AdminState>) -> Response {
    match model_routes_body(&state).await {
        Ok(body) => json_ok(body),
        Err(error) => json_error(&error),
    }
}

async fn model_routes_body(state: &AdminState) -> Result<Value, GatewayError> {
    let catalog = state.catalog.current().await;
    let aliases = crate::model_service::list_aliases(&state.storage, &state.registry).await?;
    // Grouped by provider (then model id) so the console lists one upstream's
    // models together instead of interleaving whatever order discovery used.
    let mut native: Vec<(String, String, Value)> = catalog
        .entries()
        .iter()
        .map(|entry| {
            let provider_id = state
                .registry
                .get(&entry.provider)
                .map(|info| info.info().id)
                .unwrap_or_else(|| entry.provider.to_string());
            (
                provider_id.clone(),
                entry.id.clone(),
                json!({
                    "id": entry.id,
                    "provider": provider_id,
                    "kind": entry.provider.kind.as_str(),
                    "region": entry.provider.region.as_str(),
                    "display_name": entry.display_name,
                    "context_window": entry.context_window,
                    "supports_vision": entry.supports_vision
                        || crate::model_service::verified_vision(
                            entry.provider.kind,
                            entry.provider.region,
                            &entry.id,
                        ),
                    "available": state.registry.is_enabled(&entry.provider),
                }),
            )
        })
        .collect();
    native.sort_by(|a, b| {
        a.0.to_ascii_lowercase()
            .cmp(&b.0.to_ascii_lowercase())
            .then_with(|| a.1.cmp(&b.1))
    });
    let native: Vec<Value> = native.into_iter().map(|(_, _, value)| value).collect();
    Ok(json!({
        "aliases": aliases,
        "native": native,
        "discovered_at": catalog.discovered_at(),
    }))
}

#[derive(Deserialize)]
pub struct CreateModelRouteRequest {
    pub alias: String,
    pub provider: String,
    pub upstream_model: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub weight: Option<u32>,
    #[serde(default)]
    pub capabilities: Option<Value>,
}

pub async fn create_model_route(
    State(state): State<AdminState>,
    Json(request): Json<CreateModelRouteRequest>,
) -> Response {
    let catalog = state.catalog.current().await;
    match crate::model_service::create_target(
        &state.storage,
        &state.registry,
        &catalog,
        crate::model_service::NewTarget {
            alias: request.alias,
            provider: request.provider,
            upstream_model: request.upstream_model,
            display_name: request.display_name,
            priority: request.priority.unwrap_or(0),
            weight: request.weight.unwrap_or(1),
            capabilities: request.capabilities.unwrap_or(Value::Null),
        },
    )
    .await
    {
        Ok(row) => json_ok(json!({"id": row.id, "alias": row.alias})),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize, Default)]
pub struct PatchModelRouteRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub weight: Option<u32>,
    #[serde(default)]
    pub capabilities: Option<Value>,
}

pub async fn patch_model_route(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(request): Json<PatchModelRouteRequest>,
) -> Response {
    let patch = crate::storage::ModelRoutePatch {
        display_name: request.display_name.map(Some),
        enabled: request.enabled,
        priority: request.priority,
        weight: request.weight,
        capabilities: request.capabilities,
    };
    match crate::model_service::patch_target(&state.storage, &id, &patch).await {
        Ok(row) => json_ok(json!({"id": row.id, "alias": row.alias, "enabled": row.enabled})),
        Err(error) => json_error(&error),
    }
}

pub async fn delete_model_route(
    State(state): State<AdminState>,
    Path(id): Path<String>,
) -> Response {
    match state.storage.model_routes().delete(&id).await {
        Ok(true) => json_ok(json!({"deleted": true})),
        Ok(false) => json_error(&GatewayError::bad_request("model route not found")),
        Err(error) => json_error(&error),
    }
}

pub async fn scheduler(State(state): State<AdminState>) -> Response {
    let accounts = match state.accounts.list().await {
        Ok(accounts) => accounts,
        Err(error) => return json_error(&error),
    };
    let items: Vec<Value> = accounts
        .into_iter()
        .map(|account| {
            let runtime = state.scheduler.runtime(&account.id);
            json!({
                "account_id": account.id,
                "provider": account.provider,
                "kind": account.kind.as_str(),
                "region": account.region.as_str(),
                "enabled": account.enabled,
                "auth_status": account.auth_status.as_str(),
                "weight": account.weight,
                "inflight": runtime.inflight,
                "consecutive_failures": runtime.consecutive_failures,
                "cooling_until": runtime.cooling_until,
                "model_quarantine": runtime.model_quarantine.iter().map(|(model, until)| {
                    json!({"model": model, "until": until})
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    let config = state.scheduler.config();
    json_ok(json!({
        "strategy": match config.strategy {
            crate::config::SchedulerStrategy::RoundRobin => "round_robin",
            crate::config::SchedulerStrategy::SmoothWeightedRoundRobin => "smooth_weighted_round_robin",
            crate::config::SchedulerStrategy::LeastConnections => "least_connections",
        },
        "quota_min_ratio": config.quota_min_ratio,
        "failure_threshold": config.failure_threshold,
        "items": items,
    }))
}

// ---------------------------------------------------------------------------
// Request logs
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct LogsQuery {
    pub limit: Option<i64>,
}

pub async fn request_logs(
    State(state): State<AdminState>,
    Query(query): Query<LogsQuery>,
) -> Response {
    match state
        .storage
        .request_logs()
        .list_recent(query.limit.unwrap_or(100))
        .await
    {
        Ok(logs) => {
            let items: Vec<Value> = logs
                .into_iter()
                .map(|log| {
                    json!({
                        "request_id": log.request_id,
                        "provider": log.provider,
                        "provider_kind": log.provider_kind,
                        "region": log.region,
                        "account_id": log.account_id,
                        "model": log.model_alias,
                        "upstream_model": log.upstream_model,
                        "api": log.api,
                        "stream": log.stream,
                        "http_status": log.http_status,
                        "error_category": log.error_category,
                        "input_tokens": log.input_tokens,
                        "output_tokens": log.output_tokens,
                        "latency_ms": log.latency_ms,
                        "real_model": log.real_model,
                        "created_at": log.created_at,
                    })
                })
                .collect();
            json_ok(json!({
                "items": items,
                "retention_days": state.settings.log_retention_days,
            }))
        }
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize, Default)]
pub struct PurgeLogsRequest {
    /// Delete rows older than this many days.
    pub older_than_days: Option<i64>,
    /// Delete everything. Mutually exclusive with `older_than_days`.
    #[serde(default)]
    pub all: bool,
}

pub async fn purge_request_logs(
    State(state): State<AdminState>,
    Json(request): Json<PurgeLogsRequest>,
) -> Response {
    if request.all {
        return match state.storage.request_logs().delete_all().await {
            Ok(deleted) => json_ok(json!({"deleted": deleted})),
            Err(error) => json_error(&error),
        };
    }
    let Some(days) = request.older_than_days.filter(|days| *days > 0) else {
        return json_error(&GatewayError::bad_request(
            "provide older_than_days > 0 or all = true",
        ));
    };
    let before = chrono::Utc::now() - chrono::Duration::days(days);
    match state.storage.request_logs().purge_before(before).await {
        Ok(deleted) => json_ok(json!({"deleted": deleted, "before": before})),
        Err(error) => json_error(&error),
    }
}

pub async fn checkins(State(state): State<AdminState>) -> Response {
    match checkins_body(&state).await {
        Ok(body) => json_ok(body),
        Err(error) => json_error(&error),
    }
}

async fn checkins_body(state: &AdminState) -> Result<Value, GatewayError> {
    let mut items = Vec::new();
    for account in state.accounts.list().await? {
        let latest = state
            .checkin
            .history(&account.id, 1)
            .await?
            .into_iter()
            .next();
        items.push(json!({
            "account_id": account.id,
            "account_name": account.name,
            "kind": account.kind.as_str(),
            "region": account.region.as_str(),
            // Every kind with a registered executor. Intl variants still answer
            // Unsupported at call time, but the kind itself is supported.
            "supported": matches!(
                account.kind,
                ProviderKind::Codearts
                    | ProviderKind::Qoder
                    | ProviderKind::Workbuddy
                    | ProviderKind::Officeace
                    | ProviderKind::Trae
                    | ProviderKind::Teleagent
                    | ProviderKind::Loomy
                    | ProviderKind::Dumate
                    | ProviderKind::Raccoon
                    | ProviderKind::Lingxi
                    | ProviderKind::Mock
            ),
            "last": latest.map(|run| json!({
                "business_date": run.business_date,
                "status": run.status.as_str(),
                "summary": run.summary,
                "attempt_count": run.attempt_count,
                "completed_at": run.completed_at,
                "error_category": run.error_category.map(|value| value.as_str()),
            })),
        }));
    }
    Ok(json!({"items": items}))
}

/// One-click check-in: run every enabled, dispatchable account that has a
/// stored credential. Accounts are claimed individually by the service, so a
/// repeated click the same day reports `replayed` instead of claiming twice.
pub async fn run_all_checkins(State(state): State<AdminState>) -> Response {
    match state.checkin.checkin_all().await {
        Ok(results) => {
            let items: Vec<Value> = results
                .into_iter()
                .map(|result| {
                    json!({
                        "account_id": result.account_id,
                        "business_date": result.business_date,
                        "status": result.status.as_str(),
                        "summary": result.summary,
                        "replayed": result.replayed,
                        "attempt_count": result.attempt_count,
                        "error_category": result.error_category.map(|value| value.as_str()),
                        "quota_refresh": result.quota_refresh,
                    })
                })
                .collect();
            json_ok(json!({"count": items.len(), "items": items}))
        }
        Err(error) => json_error(&error),
    }
}

pub async fn usage(State(state): State<AdminState>) -> Response {
    match usage_body(&state).await {
        Ok(body) => json_ok(body),
        Err(error) => json_error(&error),
    }
}

async fn usage_body(state: &AdminState) -> Result<Value, GatewayError> {
    let summary = state.storage.usage().summary(None).await?;
    let recent: Vec<Value> = state
        .storage
        .usage()
        .list_recent(20)
        .await?
        .into_iter()
        .map(|event| {
            json!({
                "request_id": event.request_id,
                "provider_kind": event.provider_kind,
                "account_id": event.account_id,
                "model": event.model,
                "input_tokens": event.input_tokens,
                "output_tokens": event.output_tokens,
                "status": event.status,
                "created_at": event.created_at,
            })
        })
        .collect();
    Ok(json!({
        "summary": {
            "requests": summary.requests,
            "input_tokens": summary.input_tokens,
            "output_tokens": summary.output_tokens,
        },
        "items": recent,
    }))
}

// ---------------------------------------------------------------------------
// Gateway API keys
// ---------------------------------------------------------------------------

/// Refresh the in-memory accepted set from SQLite. Called after every create or
/// delete so `/v1` stops accepting a revoked key immediately.
async fn reload_api_keys(state: &AdminState) -> Result<(), GatewayError> {
    let rows = state.storage.api_keys().list().await?;
    state.key_auth.set_dynamic(
        rows.into_iter()
            .filter(|row| row.enabled)
            .map(|row| (row.id, row.key_hash)),
    );
    Ok(())
}

pub async fn api_keys(State(state): State<AdminState>) -> Response {
    match api_keys_body(&state).await {
        Ok(body) => json_ok(body),
        Err(error) => json_error(&error),
    }
}

async fn api_keys_body(state: &AdminState) -> Result<Value, GatewayError> {
    let rows = state.storage.api_keys().list().await?;
    let stats = state.storage.api_keys().stats().await?;
    let unattributed = state.storage.api_keys().unattributed().await?;
    let by_id: std::collections::HashMap<&str, &crate::storage::ApiKeyStats> =
        stats.iter().map(|item| (item.id.as_str(), item)).collect();
    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let usage = by_id.get(row.id.as_str());
            json!({
                "id": row.id,
                "name": row.name,
                "prefix": row.prefix,
                "enabled": row.enabled,
                "created_at": row.created_at,
                "requests": usage.map(|value| value.requests).unwrap_or(0),
                "failures": usage.map(|value| value.failures).unwrap_or(0),
                "input_tokens": usage.map(|value| value.input_tokens).unwrap_or(0),
                "output_tokens": usage.map(|value| value.output_tokens).unwrap_or(0),
                "last_used_at": usage.and_then(|value| value.last_used_at).or(row.last_used_at),
            })
        })
        .collect();
    Ok(json!({
        "items": items,
        "config": {
            "requests": unattributed.requests,
            "failures": unattributed.failures,
            "input_tokens": unattributed.input_tokens,
            "output_tokens": unattributed.output_tokens,
            "last_used_at": unattributed.last_used_at,
        },
        "enabled_keys": state.key_auth.enabled_count(),
    }))
}

fn key_preview(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 16 {
        return "••••••".into();
    }
    let head: String = chars.iter().take(10).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}…{tail}")
}

#[derive(Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
}

pub async fn create_api_key(
    State(state): State<AdminState>,
    Json(request): Json<CreateApiKeyRequest>,
) -> Response {
    let name = request.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return json_error(&GatewayError::bad_request(
            "key name must be 1..=64 characters",
        ));
    }
    let key = generate_token("pgk-");
    let prefix = key_preview(&key);
    match state
        .storage
        .api_keys()
        .insert(name, &hash_token(&key), &prefix)
        .await
    {
        Ok(row) => {
            if let Err(error) = reload_api_keys(&state).await {
                let _ = state.storage.api_keys().delete(&row.id).await;
                return json_error(&error);
            }
            // The only response that ever contains the plaintext.
            json_ok(json!({
                "key": key,
                "item": {
                    "id": row.id,
                    "name": row.name,
                    "prefix": row.prefix,
                    "enabled": row.enabled,
                    "created_at": row.created_at,
                },
            }))
        }
        Err(error) => json_error(&error),
    }
}

pub async fn delete_api_key(State(state): State<AdminState>, Path(id): Path<String>) -> Response {
    let Some(row) = (match state.storage.api_keys().find(&id).await {
        Ok(row) => row,
        Err(error) => return json_error(&error),
    }) else {
        return json_error(&GatewayError::bad_request("api key not found"));
    };
    if state.key_auth.enabled_count() <= 1 {
        return json_error(&GatewayError::bad_request(
            "cannot delete the last usable gateway key",
        ));
    }
    match state.storage.api_keys().delete(&row.id).await {
        Ok(true) => match reload_api_keys(&state).await {
            Ok(()) => json_ok(json!({"deleted": true, "id": row.id})),
            Err(error) => json_error(&error),
        },
        Ok(false) => json_error(&GatewayError::bad_request("api key not found")),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

pub async fn list_accounts(
    State(state): State<AdminState>,
    Query(query): Query<AccountQuery>,
) -> Response {
    let kind = match query.kind.as_deref() {
        Some(value) => match ProviderKind::from_db_str(value) {
            Some(kind) => Some(kind),
            None => return json_error(&GatewayError::bad_request("unknown provider kind")),
        },
        None => None,
    };
    let region = match query.region.as_deref() {
        Some(value) => match Region::from_db_str(value) {
            Some(region) => Some(region),
            None => return json_error(&GatewayError::bad_request("unknown region")),
        },
        None => None,
    };
    let accounts = match state.accounts.list().await {
        Ok(accounts) => accounts,
        Err(error) => return json_error(&error),
    };
    let mut items = Vec::new();
    for account in accounts {
        if kind.is_some_and(|kind| account.kind != kind)
            || region.is_some_and(|region| account.region != region)
        {
            continue;
        }
        items.push(account::view(&state, &account).await);
    }
    json_ok(json!({"items": items, "count": items.len()}))
}

#[derive(Deserialize)]
pub struct CreateAccountRequest {
    #[serde(default)]
    pub kind: Option<String>,
    pub region: String,
    pub name: String,
}

pub async fn create_account(
    State(state): State<AdminState>,
    Json(request): Json<CreateAccountRequest>,
) -> Response {
    let region = match Region::from_db_str(request.region.trim()) {
        Some(region) => region,
        None => return json_error(&GatewayError::bad_request("region must be cn or intl")),
    };
    if let Some(kind) = request.kind.as_deref() {
        if kind != "codearts" {
            return json_error(&GatewayError::new(
                ErrorKind::Unsupported,
                "only CodeArts accounts can be created in this milestone",
            ));
        }
    }
    let name = request.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return json_error(&GatewayError::bad_request(
            "account name must be 1..=64 characters",
        ));
    }
    let mut create =
        crate::account_service::CreateAccount::new(ProviderKind::Codearts, region, name, None);
    create.provider = format!("codearts-{}", region.as_str());
    match state.accounts.create(create).await {
        Ok(account) => json_ok(account::view(&state, &account).await),
        Err(error) => json_error(&error),
    }
}

pub async fn get_account(State(state): State<AdminState>, Path(id): Path<String>) -> Response {
    match load_account(&state, &id).await {
        Ok(account) => json_ok(account::view(&state, &account).await),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize, Default)]
pub struct PatchAccountRequest {
    pub name: Option<String>,
    pub enabled: Option<bool>,
}

pub async fn patch_account(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(request): Json<PatchAccountRequest>,
) -> Response {
    let account = match load_account(&state, &id).await {
        Ok(account) => account,
        Err(error) => return json_error(&error),
    };
    if let Some(name) = request.name {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 {
            return json_error(&GatewayError::bad_request(
                "account name must be 1..=64 characters",
            ));
        }
        match state
            .accounts
            .update(
                &account.id,
                crate::account_service::AccountUpdate {
                    name: Some(name.to_string()),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(_) => {}
            Err(error) => return json_error(&error),
        }
    }
    if let Some(enabled) = request.enabled {
        if let Err(error) = state.accounts.set_enabled(&account.id, enabled).await {
            return json_error(&error);
        }
    }
    match load_account(&state, &id).await {
        Ok(account) => json_ok(account::view(&state, &account).await),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize)]
pub struct DeleteQuery {
    pub confirm: Option<String>,
}

pub async fn delete_account(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    if query.confirm.as_deref() != Some(id.as_str()) {
        return json_error(&GatewayError::bad_request(
            "account removal requires confirm=<account id>",
        ));
    }
    match state.accounts.delete(&id).await {
        Ok(true) => json_ok(json!({"deleted": true, "account_id": id})),
        Ok(false) => json_error(&GatewayError::new(
            ErrorKind::BadRequest,
            "account not found",
        )),
        Err(error) => json_error(&error),
    }
}

pub async fn local_auth_status(
    State(state): State<AdminState>,
    Path(id): Path<String>,
) -> Response {
    match load_account(&state, &id).await {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "auth_status": account.auth_status.as_str(),
            "auth_checked_at": account.auth_checked_at,
            "last_error": account.last_error,
            "credential_present": state
                .accounts
                .credentials()
                .status(&account.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|status| status.present),
        })),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize, Default)]
pub struct AuthProbeRequest {
    #[serde(default)]
    pub probe: bool,
}

pub async fn refresh_auth_status(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(request): Json<AuthProbeRequest>,
) -> Response {
    let account = match load_account(&state, &id).await {
        Ok(account) => account,
        Err(error) => return json_error(&error),
    };
    if !request.probe {
        return json_ok(json!({
            "account_id": account.id,
            "auth_status": account.auth_status.as_str(),
            "auth_checked_at": account.auth_checked_at,
            "last_error": account.last_error,
            "probe": false,
        }));
    }
    let context = match state.accounts.authorization_context(&id).await {
        Ok(context) => context,
        Err(error) => return json_error(&error),
    };
    let Some(credential) = context.credential else {
        return json_error(&GatewayError::bad_request("account has no credential"));
    };
    let key = ProviderKey::new(account.kind, account.region);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider is not registered",
        ));
    };
    // Passing the account context lets an adapter refresh an expiring credential
    // (and persist it) before probing, instead of reporting a dead token.
    let provider_context = crate::providers::ProviderContext {
        account_id: Some(id.clone()),
        credential_revision: context.credential_revision,
        ..Default::default()
    };
    let status = match provider
        .auth_status_with_context(&provider_context, &credential)
        .await
    {
        Ok(status) => status,
        Err(error) => {
            let _ = state.accounts.mark_auth_failure(&id, &error).await;
            return json_error(&error);
        }
    };
    let persisted = if account.auth_status.can_transition_to(status) {
        state
            .accounts
            .record_auth_status(&id, status, None)
            .await
            .is_ok()
    } else {
        false
    };
    json_ok(json!({
        "account_id": id,
        "auth_status": status.as_str(),
        "persisted": persisted,
        "probe": true,
    }))
}

pub async fn get_quota(State(state): State<AdminState>, Path(id): Path<String>) -> Response {
    match state.storage.quota().latest_for_account(&id).await {
        Ok(Some(snapshot)) => json_ok(json!({"quota": snapshot, "unknown": false})),
        Ok(None) => json_ok(json!({"quota": null, "unknown": true})),
        Err(error) => json_error(&error),
    }
}

pub async fn refresh_quota(State(state): State<AdminState>, Path(id): Path<String>) -> Response {
    let account = match load_account(&state, &id).await {
        Ok(account) => account,
        Err(error) => return json_error(&error),
    };
    match refresh_quota_for(&state, &account).await {
        Ok(snapshot) => {
            json_ok(json!({"quota": snapshot, "unknown": snapshot.remaining.is_none()}))
        }
        Err(error) => json_error(&error),
    }
}

/// One-click quota refresh for every enabled account.
///
/// Sequential on purpose: a manual refresh values a clean per-account result
/// over speed, and parallel calls to one upstream invite account-level rate
/// limits. A provider failure is stored as an error snapshot (same contract as
/// the single-account endpoint) and reported in `failed` instead of aborting
/// the batch.
pub async fn refresh_all_quotas(State(state): State<AdminState>) -> Response {
    let accounts = match state.accounts.list().await {
        Ok(accounts) => accounts,
        Err(error) => return json_error(&error),
    };
    let mut items = Vec::new();
    let mut refreshed = 0usize;
    let mut failed = 0usize;
    for account in accounts.into_iter().filter(|account| account.enabled) {
        let entry = match refresh_quota_for(&state, &account).await {
            Ok(snapshot) => {
                if snapshot.remaining.is_none() {
                    failed += 1;
                } else {
                    refreshed += 1;
                }
                json!({
                    "account_id": account.id,
                    "provider": account.provider,
                    "kind": account.kind.as_str(),
                    "region": account.region.as_str(),
                    "unknown": snapshot.remaining.is_none(),
                    "quota": snapshot,
                })
            }
            Err(error) => {
                failed += 1;
                json!({
                    "account_id": account.id,
                    "provider": account.provider,
                    "kind": account.kind.as_str(),
                    "region": account.region.as_str(),
                    "unknown": true,
                    "error": error.message,
                })
            }
        };
        items.push(entry);
    }
    json_ok(json!({
        "count": items.len(),
        "refreshed": refreshed,
        "failed": failed,
        "items": items,
    }))
}

/// Fetch and persist one account's quota. Provider errors become an error
/// snapshot so the console can show why a number is missing.
async fn refresh_quota_for(
    state: &AdminState,
    account: &crate::accounts::Account,
) -> Result<QuotaSnapshot, GatewayError> {
    let context = state.accounts.authorization_context(&account.id).await?;
    let Some(credential) = context.credential else {
        return Err(GatewayError::bad_request("account has no credential"));
    };
    let key = ProviderKey::new(account.kind, account.region);
    let Some(provider) = state.registry.get(&key) else {
        return Err(GatewayError::new(
            ErrorKind::NoCapacity,
            "provider is not registered",
        ));
    };
    let provider_context = crate::providers::ProviderContext {
        account_id: Some(account.id.clone()),
        credential_revision: context.credential_revision,
        ..Default::default()
    };
    let mut snapshot = match provider
        .quota_with_context(&provider_context, &credential)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(error) => QuotaSnapshot::error(&account.id, error.message),
    };
    snapshot.account_id = account.id.clone();
    state.storage.quota().save(&snapshot).await?;
    Ok(snapshot)
}

pub async fn account_checkins(State(state): State<AdminState>, Path(id): Path<String>) -> Response {
    if let Err(error) = load_account(&state, &id).await {
        return json_error(&error);
    }
    match state.checkin.history(&id, 20).await {
        Ok(runs) => {
            let items: Vec<Value> = runs
                .into_iter()
                .map(|run| {
                    json!({
                        "business_date": run.business_date,
                        "status": run.status.as_str(),
                        "summary": run.summary,
                        "attempt_count": run.attempt_count,
                        "completed_at": run.completed_at,
                        "error_category": run.error_category.map(|value| value.as_str()),
                    })
                })
                .collect();
            json_ok(json!({"items": items}))
        }
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Check-in run
// ---------------------------------------------------------------------------

/// Run one account's check-in for its current business date.
///
/// This is a mutating, side-effecting action: it is a POST (CSRF + Origin
/// checked) and the service itself refuses to execute the same account/day
/// twice, so a double click cannot claim twice.
pub async fn run_account_checkin(
    State(state): State<AdminState>,
    Path(id): Path<String>,
) -> Response {
    let account = match load_account(&state, &id).await {
        Ok(account) => account,
        Err(error) => return json_error(&error),
    };
    if !account.enabled {
        return json_error(&GatewayError::bad_request("account is disabled"));
    }
    match state.checkin.checkin(&id).await {
        Ok(result) => json_ok(json!({
            "account_id": result.account_id,
            "business_date": result.business_date,
            "status": result.status.as_str(),
            "summary": result.summary,
            "replayed": result.replayed,
            "attempt_count": result.attempt_count,
            "error_category": result.error_category.map(|value| value.as_str()),
            "quota_refresh": result.quota_refresh,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// CodeArts authorization
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct StartAuthRequest {
    pub region: String,
    #[serde(default)]
    pub name: Option<String>,
    /// TRAE only: operator-supplied device identity. Never generated.
    #[serde(default)]
    pub machine_id: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    /// OfficeAce only: log out of the Huawei cloud session first so the
    /// operator can pick the account being added.
    #[serde(default)]
    pub switch_account: Option<bool>,
}

pub async fn start_codearts_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartAuthRequest>,
) -> Response {
    let region = match Region::from_db_str(request.region.trim()) {
        Some(region) => region,
        None => return json_error(&GatewayError::bad_request("region must be cn or intl")),
    };
    match state.start_codearts_flow(region, request.name).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn codearts_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_codearts_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_codearts_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Qoder device authorization
// ---------------------------------------------------------------------------

pub async fn start_qoder_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartAuthRequest>,
) -> Response {
    let region = match Region::from_db_str(request.region.trim()) {
        Some(region) => region,
        None => return json_error(&GatewayError::bad_request("region must be cn or intl")),
    };
    match state.start_qoder_flow(region, request.name).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn qoder_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.qoder_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_qoder_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_qoder_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// OfficeAce authorization
// ---------------------------------------------------------------------------

pub async fn start_officeace_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartAuthRequest>,
) -> Response {
    if request.region.trim() != "cn" {
        return json_error(&GatewayError::bad_request(
            "OfficeAce only has a CN deployment; use region = cn",
        ));
    }
    match state
        .start_officeace_flow(request.name, request.switch_account.unwrap_or(false))
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn officeace_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.officeace_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_officeace_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_officeace_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// JoyCode OAuth login (local callback server)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct StartJoycodeAuthRequest {
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn start_joycode_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartJoycodeAuthRequest>,
) -> Response {
    match state.start_joycode_flow(request.name).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn joycode_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.joycode_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn complete_joycode_auth(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
    Json(request): Json<CompleteTraeRequest>,
) -> Response {
    match state
        .complete_joycode_flow(&flow_id, request.url.trim())
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_joycode_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_joycode_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Raccoon browser authorization
// ---------------------------------------------------------------------------

pub async fn start_raccoon_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartJoycodeAuthRequest>,
) -> Response {
    match state.start_raccoon_flow(request.name).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn raccoon_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.raccoon_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn complete_raccoon_auth(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
    Json(request): Json<CompleteTraeRequest>,
) -> Response {
    match state
        .complete_raccoon_flow(&flow_id, request.url.trim())
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_raccoon_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_raccoon_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Loomy browser authorization
// ---------------------------------------------------------------------------

pub async fn start_loomy_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartJoycodeAuthRequest>,
) -> Response {
    match state.start_loomy_flow(request.name).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn loomy_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.loomy_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn complete_loomy_auth(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
    Json(request): Json<CompleteTraeRequest>,
) -> Response {
    match state
        .complete_loomy_flow(&flow_id, request.url.trim())
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_loomy_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_loomy_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Lingxi web authorization (QR scan / SMS)
// ---------------------------------------------------------------------------

pub async fn start_lingxi_qr_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartJoycodeAuthRequest>,
) -> Response {
    match state.start_lingxi_qr_flow(request.name).await {
        Ok((view, qr_base64, qr_url)) => json_ok(json!({
            "flow": serde_json::to_value(view).unwrap_or(Value::Null),
            "qr_code_base64": qr_base64,
            "qr_code_url": qr_url,
        })),
        Err(error) => json_error(&error),
    }
}

pub async fn lingxi_qr_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.lingxi_qr_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize)]
pub struct StartLingxiSmsRequest {
    pub phone: String,
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn start_lingxi_sms_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartLingxiSmsRequest>,
) -> Response {
    match state
        .start_lingxi_sms_flow(request.phone, request.name)
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize)]
pub struct CompleteLingxiSmsRequest {
    pub code: String,
}

pub async fn complete_lingxi_sms_auth(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
    Json(request): Json<CompleteLingxiSmsRequest>,
) -> Response {
    match state
        .complete_lingxi_sms_flow(&flow_id, &request.code)
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_lingxi_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_lingxi_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// WorkBuddy device authorization
// ---------------------------------------------------------------------------

pub async fn start_workbuddy_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartAuthRequest>,
) -> Response {
    let region = match Region::from_db_str(request.region.trim()) {
        Some(region) => region,
        None => return json_error(&GatewayError::bad_request("region must be cn or intl")),
    };
    match state.start_workbuddy_flow(region, request.name).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn workbuddy_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.workbuddy_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_workbuddy_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_workbuddy_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// TRAE authorization
// ---------------------------------------------------------------------------

pub async fn start_trae_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartAuthRequest>,
) -> Response {
    let region = match Region::from_db_str(request.region.trim()) {
        Some(region) => region,
        None => return json_error(&GatewayError::bad_request("region must be cn or intl")),
    };
    match state
        .start_trae_flow(region, request.name, request.machine_id, request.device_id)
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn trae_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.trae_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize)]
pub struct CompleteTraeRequest {
    /// The full callback URL copied from the browser address bar.
    pub url: String,
}

pub async fn cancel_active_auth(State(state): State<AdminState>) -> Response {
    match state.cancel_active_flow().await {
        Ok(Some(view)) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Ok(None) => json_ok(Value::Null),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize)]
pub struct CompleteCodeartsRequest {
    /// The full callback URL copied from the browser address bar, or the code.
    pub url: String,
}

pub async fn complete_codearts_auth(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
    Json(request): Json<CompleteCodeartsRequest>,
) -> Response {
    match state
        .complete_codearts_flow(&flow_id, request.url.trim())
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn complete_trae_auth(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
    Json(request): Json<CompleteTraeRequest>,
) -> Response {
    match state.complete_trae_flow(&flow_id, request.url.trim()).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_trae_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_trae_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// QwenWork browser authorization
// ---------------------------------------------------------------------------

pub async fn start_qwenwork_auth(
    State(state): State<AdminState>,
    Json(request): Json<StartAuthRequest>,
) -> Response {
    if request.region.trim() != "cn" {
        return json_error(&GatewayError::bad_request(
            "QwenWork only has a CN deployment; use region = cn",
        ));
    }
    match state.start_qwenwork_flow(request.name).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn qwenwork_flow_status(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.qwenwork_flow_status(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn complete_qwenwork_auth(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
    Json(request): Json<CompleteTraeRequest>,
) -> Response {
    match state
        .complete_qwenwork_flow(&flow_id, request.url.trim())
        .await
    {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

pub async fn cancel_qwenwork_flow(
    State(state): State<AdminState>,
    Path(flow_id): Path<String>,
) -> Response {
    match state.cancel_qwenwork_flow(&flow_id).await {
        Ok(view) => json_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize, Default)]
pub struct CallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
    /// TRAE puts the refresh token on the callback URL. The gateway never
    /// completes the flow from this unauthenticated GET; the page only tells
    /// the operator to paste the address back into the panel.
    #[serde(default, rename = "refreshToken")]
    pub refresh_token: Option<String>,
}

pub async fn oauth_callback(
    State(state): State<AdminState>,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let _ = query.error_description.as_ref();
    if query
        .refresh_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
    {
        return trae_paste_page();
    }
    if query.error.is_some() {
        // Do not let an unauthenticated hit cancel a live flow; it will expire
        // or the administrator can cancel it explicitly.
        return callback_page(false, None, None);
    }
    let Some(code) = query.code.filter(|code| !code.trim().is_empty()) else {
        return callback_page(false, None, None);
    };
    match state.complete_active_flow(&code).await {
        Ok(flow) => callback_page(true, Some(&flow.flow_id), flow.account_id.as_deref()),
        Err(_) => callback_page(false, None, None),
    }
}

/// TRAE 3.4.x lands the browser on `http://127.0.0.1:<port>/authorize` with
/// `authCodeInfo` in the query string. The same rule as `/oauth/callback`
/// applies: never echo the token, never finalize on an unauthenticated GET.
pub async fn oauth_authorize_callback(
    State(_state): State<AdminState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if query
        .get("authCodeInfo")
        .or_else(|| query.get("refreshToken"))
        .is_some_and(|token| !token.trim().is_empty())
    {
        return trae_paste_page();
    }
    callback_page(false, None, None)
}

/// TRAE's callback carries token material in the URL. The browser page never
/// echoes it and never finalizes the flow; it asks the operator to paste the
/// address back into the authenticated panel.
fn trae_paste_page() -> Response {
    let html = r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>请返回 PolyGate 完成授权</title>
<link rel="stylesheet" href="/admin/static/app.css">
</head>
<body class="oauth-page" data-success="false">
<main class="oauth-card">
<div class="oauth-dot ok"></div>
<h1>授权信息已返回</h1>
<p>请复制本页地址栏中的完整链接，粘贴回 PolyGate 的 TRAE 授权窗口完成绑定。链接包含凭据，请勿分享。</p>
<button type="button" class="btn primary" id="oauth-close">关闭窗口</button>
</main>
<script src="/admin/static/oauth-callback.js"></script>
</body></html>"#;
    let mut response = (StatusCode::OK, Html(html)).into_response();
    no_store(&mut response);
    response
}

fn callback_page(success: bool, flow_id: Option<&str>, account_id: Option<&str>) -> Response {
    let title = if success {
        "授权成功"
    } else {
        "授权失败"
    };
    let message = if success {
        "CodeArts 账号已连接，正在返回 PolyGate。"
    } else {
        "CodeArts 授权未完成，请返回 PolyGate 重试。"
    };
    let html = format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · PolyGate</title>
<link rel="stylesheet" href="/admin/static/app.css">
</head>
<body class="oauth-page" data-success="{success}" data-flow-id="{flow}" data-account-id="{account}">
<main class="oauth-card">
<div class="oauth-dot {class}"></div>
<h1>{title}</h1>
<p>{message}</p>
<button type="button" class="btn primary" id="oauth-close">关闭窗口</button>
</main>
<script src="/admin/static/oauth-callback.js"></script>
</body></html>"#,
        success = success,
        class = if success { "ok" } else { "fail" },
        flow = flow_id.unwrap_or_default(),
        account = account_id.unwrap_or_default(),
    );
    let mut response = (StatusCode::OK, Html(html)).into_response();
    no_store(&mut response);
    response
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct AccountQuery {
    pub kind: Option<String>,
    pub region: Option<String>,
}

pub fn json_ok(value: Value) -> Response {
    let mut response = Json(value).into_response();
    no_store(&mut response);
    response
}

async fn load_account(state: &AdminState, id: &str) -> Result<Account, GatewayError> {
    state
        .accounts
        .get(id)
        .await?
        .ok_or_else(|| GatewayError::bad_request("account not found"))
}

// ---------------------------------------------------------------------------
// Doubao session import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct DoubaoSessionRequest {
    /// Cookie string copied from the logged-in desktop client.
    pub cookies: String,
    /// Device identity from the same client. Required: the upstream treats an
    /// unknown device as a risk signal and this gateway never invents one.
    pub device_id: String,
    pub web_id: String,
    pub fp: String,
    #[serde(default)]
    pub ms_token: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a Doubao login and probe it before storing anything.
///
/// The probe opens one tiny stream; a rejected login is never written.
pub async fn import_doubao_session(
    State(state): State<AdminState>,
    Json(request): Json<DoubaoSessionRequest>,
) -> Response {
    let cookies = request.cookies.trim().to_string();
    if cookies.is_empty() {
        return json_error(&GatewayError::bad_request(
            "paste the Doubao cookie string (it must contain `sessionid`)",
        ));
    }
    let key = ProviderKey::new(ProviderKind::Doubao, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider doubao is not enabled in the configuration; add a [[providers]] block with kind = \"doubao\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(json!({
        "cookies": cookies.clone(),
        "device_id": request.device_id.trim(),
        "web_id": request.web_id.trim(),
        "fp": request.fp.trim(),
        "ms_token": request.ms_token.clone().unwrap_or_default(),
    }));
    match provider.auth_status(&candidate).await {
        Ok(crate::accounts::AuthStatus::Valid) => {}
        Ok(status) => {
            return json_error(&GatewayError::new(
                ErrorKind::AuthInvalid,
                format!("Doubao rejected this login ({})", status.as_str()),
            ))
        }
        Err(error) => return json_error(&error),
    }
    match account::persist_doubao_session(
        &state,
        cookies,
        request.device_id.trim().to_string(),
        request.web_id.trim().to_string(),
        request.fp.trim().to_string(),
        request.ms_token,
        request.name.as_deref(),
    )
    .await
    {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "restart_required": true,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Loomy session import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct LoomySessionRequest {
    /// The 32-character login session copied from the client.
    pub session: String,
    #[serde(default)]
    pub userid: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// Unix seconds; defaults to 14 days from now (the documented lifetime).
    #[serde(default)]
    pub expires_at: Option<i64>,
}

/// Import a Loomy login session and probe it before storing anything.
///
/// The probe is `GET /models`, which is read-only: a rejected session is never
/// written to the database, and a valid one is stored only through
/// `CredentialService` (SecretBox + revision CAS).
pub async fn import_loomy_session(
    State(state): State<AdminState>,
    Json(request): Json<LoomySessionRequest>,
) -> Response {
    let session = request.session.trim().to_string();
    if session.len() < 16 || session.len() > 512 || session.chars().any(char::is_whitespace) {
        return json_error(&GatewayError::bad_request(
            "paste the Loomy session value only (one token, no spaces)",
        ));
    }
    let key = ProviderKey::new(ProviderKind::Loomy, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider loomy is not enabled in the configuration; add a [[providers]] block with kind = \"loomy\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(json!({
        "session": session,
        "userid": request.userid.clone().unwrap_or_default(),
    }));
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "Loomy returned an empty model catalogue for this session",
            ));
        }
        Err(error) => return json_error(&error),
    };
    let expires_at = request.expires_at.unwrap_or_else(|| {
        chrono::Utc::now().timestamp() + crate::providers::loomy::region::SESSION_TTL_SECONDS
    });
    match account::persist_loomy_session(
        &state,
        session,
        request.userid,
        expires_at,
        request.name.as_deref(),
    )
    .await
    {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "expires_at": expires_at,
            "models": models.len(),
            // The model catalogue is discovered at startup; a new account only
            // contributes models after a restart.
            "restart_required": true,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// TeleAgent session import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct TeleagentSessionRequest {
    /// `<tenant>:<JWT>` copied from the desktop `token.json`.
    pub token: String,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub install_id: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a TeleAgent login token and probe it before storing anything.
///
/// The probe is `GET /model-options`: it is read-only, so a rejected token is
/// never written to the database. The device identity is optional because the
/// upstream does not validate it (measured), but it is forwarded when present.
pub async fn import_teleagent_session(
    State(state): State<AdminState>,
    Json(request): Json<TeleagentSessionRequest>,
) -> Response {
    let token = request.token.trim().to_string();
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return json_error(&GatewayError::bad_request(
            "paste the `<tenant>:<JWT>` token only (one line, no spaces)",
        ));
    }
    let key = ProviderKey::new(ProviderKind::Teleagent, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider teleagent is not enabled in the configuration; add a [[providers]] block with kind = \"teleagent\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(json!({
        "token": token,
        "device_id": request.device_id.clone().unwrap_or_default(),
        "install_id": request.install_id.clone().unwrap_or_default(),
        "app_version": request.app_version.clone().unwrap_or_default(),
    }));
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "TeleAgent returned an empty model catalogue for this token",
            ))
        }
        Err(error) => return json_error(&error),
    };
    match account::persist_teleagent_session(
        &state,
        token,
        request.device_id.unwrap_or_default(),
        request.install_id.unwrap_or_default(),
        request.app_version,
        request.name.as_deref(),
    )
    .await
    {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "models": models.len(),
            // Discovery runs at startup; refresh it from the models page.
            "restart_required": false,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// QwenWork session import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct QwenworkSessionRequest {
    /// OAuth access token (JWT) from `auth-v2.dat`.
    pub access_token: String,
    /// `ory_rt_…` refresh token from the same file.
    pub refresh_token: String,
    /// Unix seconds; derived from the JWT `exp` when omitted.
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a QwenWork OAuth pair and probe it before storing anything.
///
/// The probe is `GET /api/desktop/chat-modes`: read-only, so a rejected pair is
/// never written to the database. The access token is refreshed first when the
/// stored expiry says it is dead.
pub async fn import_qwenwork_session(
    State(state): State<AdminState>,
    Json(request): Json<QwenworkSessionRequest>,
) -> Response {
    let access_token = request.access_token.trim().to_string();
    let refresh_token = request.refresh_token.trim().to_string();
    if access_token.is_empty() || refresh_token.is_empty() {
        return json_error(&GatewayError::bad_request(
            "paste both the access token and the refresh token from auth-v2.dat",
        ));
    }
    let key = ProviderKey::new(ProviderKind::Qwenwork, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider qwenwork is not enabled in the configuration; add a [[providers]] block with kind = \"qwenwork\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "expires_at": request.expires_at.unwrap_or(0),
    }));
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "QwenWork returned an empty model catalogue for these tokens",
            ))
        }
        Err(error) => return json_error(&error),
    };
    match account::persist_qwenwork_session(
        &state,
        access_token,
        refresh_token,
        request.expires_at.unwrap_or(0),
        request.name.as_deref(),
    )
    .await
    {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "models": models.len(),
            "restart_required": false,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// TRAE session import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct TraeSessionRequest {
    /// The `Cloud-IDE-JWT …` value from the running Trae client's Authorization
    /// header (short-lived, ~8 h). `session_token` is the raw JWT.
    pub session_token: String,
    /// User id (`data.id` in the JWT claims), e.g. `4308331603984217`.
    pub uid: String,
    #[serde(default)]
    pub machine_id: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a TRAE session token and probe a chat call before storing anything.
pub async fn import_trae_session(
    State(state): State<AdminState>,
    Json(request): Json<TraeSessionRequest>,
) -> Response {
    let token = request
        .session_token
        .trim()
        .trim_start_matches("Cloud-IDE-JWT ")
        .trim();
    let uid = request.uid.trim().to_string();
    if token.is_empty() || uid.is_empty() {
        return json_error(&GatewayError::bad_request(
            "paste the session JWT and the user id (data.id in the token claims)",
        ));
    }
    let key = ProviderKey::new(ProviderKind::Trae, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider trae is not enabled in the configuration; add a [[providers]] block with kind = \"trae\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(json!({
        "access_token": token,
        "refresh_token": "",
        "uid": uid,
        "domain": "trae.cn",
        "api_host": "",
        "machine_id": request.machine_id.clone().unwrap_or_default(),
        "device_id": request.device_id.clone().unwrap_or_default(),
        "enterprise_id": "",
        "nickname": "",
        "expires_at": 0,
        "region": "cn",
    }));
    // A readable model list + a cheap chat call proves the session works.
    let probe = crate::protocol::ChatRequest::new(
        "solo_agent",
        vec![crate::protocol::ChatMessage::new(
            crate::protocol::MessageRole::User,
            vec![crate::protocol::ContentBlock::text("ok")],
        )],
    );
    if let Err(error) = provider.chat(&candidate, probe).await {
        return json_error(&error);
    }
    match account::persist_trae_session(
        &state,
        Region::Cn,
        token,
        &uid,
        request.machine_id.as_deref().unwrap_or_default(),
        request.device_id.as_deref().unwrap_or_default(),
        request.name.as_deref(),
    )
    .await
    {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "restart_required": false,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// JoyCode pt_key import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct JoycodeSessionRequest {
    /// `pt_key` taken from `~/.joycode/auth.json` (`tokens.access_token`).
    pub pt_key: String,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub login_type: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a JoyCode SSO `pt_key` and probe `GET /model-options` before storing
/// anything. The probe is read-only, so a rejected key never reaches the DB.
pub async fn import_joycode_session(
    State(state): State<AdminState>,
    Json(request): Json<JoycodeSessionRequest>,
) -> Response {
    let pt_key = request.pt_key.trim().to_string();
    if pt_key.is_empty() || pt_key.chars().any(char::is_whitespace) {
        return json_error(&GatewayError::bad_request(
            "paste the pt_key only (one line, no spaces)",
        ));
    }
    let key = ProviderKey::new(ProviderKind::Joycode, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider joycode is not enabled in the configuration; add a [[providers]] block with kind = \"joycode\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(json!({
        "pt_key": pt_key,
        "tenant": request.tenant.clone().unwrap_or_default(),
        "login_type": request.login_type.clone().unwrap_or_default(),
        "app_version": request.app_version.clone().unwrap_or_default(),
    }));
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "JoyCode returned an empty model catalogue for this pt_key",
            ))
        }
        Err(error) => return json_error(&error),
    };
    match account::persist_joycode_session(
        &state,
        pt_key,
        request.tenant,
        request.login_type,
        request.app_version,
        request.name.as_deref(),
    )
    .await
    {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "models": models.len(),
            "restart_required": false,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Lingxi seed import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct LingxiSessionRequest {
    /// The whole seed (`key=value` lines) exported from the desktop login.
    pub seed: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a Lingxi access/refresh chain and probe the model catalogue before
/// storing anything. The probe is read-only (no refresh), so a bad seed never
/// reaches the DB and the desktop chain is not rotated.
pub async fn import_lingxi_session(
    State(state): State<AdminState>,
    Json(request): Json<LingxiSessionRequest>,
) -> Response {
    let credential = match crate::providers::lingxi::LingxiCredential::from_seed(&request.seed) {
        Ok(credential) => credential,
        Err(error) => return json_error(&error),
    };
    let key = ProviderKey::new(ProviderKind::Lingxi, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider lingxi is not enabled in the configuration; add a [[providers]] block with kind = \"lingxi\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(credential.to_json());
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "Lingxi returned an empty model catalogue for this seed",
            ))
        }
        Err(error) => return json_error(&error),
    };
    match account::upsert_lingxi_credential(&state.accounts, &credential, request.name.as_deref())
        .await
    {
        Ok((account, _)) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "models": models.len(),
            "restart_required": false,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// DuMate bearer import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct DumateSessionRequest {
    /// The whole seed (`key=value` lines): access_token / account_id / device_id.
    pub seed: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a DuMate gateway bearer and probe the model catalogue (read-only)
/// before storing anything. A bad or expired bearer never reaches the DB.
pub async fn import_dumate_session(
    State(state): State<AdminState>,
    Json(request): Json<DumateSessionRequest>,
) -> Response {
    let credential = match crate::providers::dumate::DumateCredential::from_seed(&request.seed) {
        Ok(credential) => credential,
        Err(error) => return json_error(&error),
    };
    let key = ProviderKey::new(ProviderKind::Dumate, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider dumate is not enabled in the configuration; add a [[providers]] block with kind = \"dumate\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(credential.to_json());
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "DuMate returned an empty model catalogue for this bearer",
            ))
        }
        Err(error) => return json_error(&error),
    };
    match account::upsert_dumate_credential(&state.accounts, &credential, request.name.as_deref())
        .await
    {
        Ok(account) => {
            // Prime the console quota so the account list shows points right
            // away; DuMate has no check-in hook that would refresh it later.
            let quota = match refresh_quota_for(&state, &account).await {
                Ok(snapshot) => json!({
                    "unit": snapshot.unit.as_str(),
                    "total": snapshot.total,
                    "remaining": snapshot.remaining,
                    "unknown": snapshot.remaining.is_none(),
                }),
                Err(error) => json!({"unknown": true, "error": error.message}),
            };
            json_ok(json!({
                "account_id": account.id,
                "name": account.name,
                "external_id": account.external_id,
                "models": models.len(),
                "quota": quota,
                "restart_required": false,
            }))
        }
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Comate license import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ComateSessionRequest {
    /// The whole seed (`key=value` lines): license / username.
    pub seed: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a Comate license and probe the model catalogue (read-only) before
/// storing anything. A rejected license never reaches the DB.
pub async fn import_comate_session(
    State(state): State<AdminState>,
    Json(request): Json<ComateSessionRequest>,
) -> Response {
    let credential = match crate::providers::comate::ComateCredential::from_seed(&request.seed) {
        Ok(credential) => credential,
        Err(error) => return json_error(&error),
    };
    let key = ProviderKey::new(ProviderKind::Comate, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider comate is not enabled in the configuration; add a [[providers]] block with kind = \"comate\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(credential.to_json());
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "Comate returned an empty model catalogue for this license",
            ))
        }
        Err(error) => return json_error(&error),
    };
    match account::upsert_comate_credential(&state.accounts, &credential, request.name.as_deref())
        .await
    {
        Ok(account) => json_ok(json!({
            "account_id": account.id,
            "name": account.name,
            "external_id": account.external_id,
            "models": models.len(),
            "restart_required": false,
        })),
        Err(error) => json_error(&error),
    }
}

// ---------------------------------------------------------------------------
// Raccoon session import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct RaccoonSessionRequest {
    /// The browser session JWT (`xhx_token`) or a whole Cookie header. A
    /// desktop-login access token is also accepted; pass `refresh_token` too
    /// when the desktop `auth.json` carries one.
    #[serde(alias = "session")]
    pub token: String,
    #[serde(default, alias = "userid")]
    pub uid: Option<String>,
    /// Desktop-login refresh token: when present the account renews itself
    /// instead of needing a re-import every ~2 h.
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub name: Option<String>,
}

/// Import a Raccoon browser session and probe the model catalogue (read-only)
/// before storing anything. A bad or expired token never reaches the DB.
pub async fn import_raccoon_session(
    State(state): State<AdminState>,
    Json(request): Json<RaccoonSessionRequest>,
) -> Response {
    let mut value = json!({ "token": request.token.trim() });
    if let Some(uid) = request
        .uid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        value["uid"] = json!(uid);
    }
    if let Some(refresh) = request
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        value["refresh_token"] = json!(refresh);
    }
    if let Some(expires_at) = request.expires_at {
        value["expires_at"] = json!(expires_at);
    }
    let credential = match crate::providers::raccoon::RaccoonCredential::from_value(&value) {
        Ok(credential) => credential,
        Err(error) => return json_error(&error),
    };
    let key = ProviderKey::new(ProviderKind::Raccoon, Region::Cn);
    let Some(provider) = state.registry.get(&key) else {
        return json_error(&GatewayError::new(
            ErrorKind::NoCapacity,
            "provider raccoon is not enabled in the configuration; add a [[providers]] block \
             with kind = \"raccoon\" and restart",
        ));
    };
    let candidate = crate::accounts::Credential::from_value(json!({
        "access_token": credential.access_token,
        "uid": credential.uid,
    }));
    let models = match provider.list_models(&candidate).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            return json_error(&GatewayError::new(
                ErrorKind::NoCapacity,
                "Raccoon returned an empty model catalogue for this token",
            ))
        }
        Err(error) => return json_error(&error),
    };
    // Learn the device this session is actually bound to and persist it, so
    // later chats reuse the account's real identity instead of a synthesized
    // one (a synthetic device is a risk signal: code 200109). Read-only probe;
    // a failure here only means the device stays unknown, never a hard error.
    let credential = {
        let http = crate::providers::raccoon::RaccoonHttp::new(reqwest::Client::new());
        match http.visit(&credential).await {
            Ok(value) => {
                let (device, session) =
                    crate::providers::raccoon::credential::trusted_device(&value);
                credential.with_device(device, session)
            }
            Err(_) => credential,
        }
    };
    match account::upsert_raccoon_credential(&state.accounts, &credential, request.name.as_deref())
        .await
    {
        Ok(account) => {
            // Prime the points ledger so the account list shows the balance
            // right away.
            let quota = match refresh_quota_for(&state, &account).await {
                Ok(snapshot) => json!({
                    "unit": snapshot.unit.as_str(),
                    "total": snapshot.total,
                    "remaining": snapshot.remaining,
                    "unknown": snapshot.remaining.is_none(),
                }),
                Err(error) => json!({"unknown": true, "error": error.message}),
            };
            json_ok(json!({
                "account_id": account.id,
                "name": account.name,
                "external_id": account.external_id,
                "models": models.len(),
                "quota": quota,
                "restart_required": false,
            }))
        }
        Err(error) => json_error(&error),
    }
}
