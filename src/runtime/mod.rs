//! Gateway runtime: configuration → security → storage → registry → HTTP.
//!
//! [`Gateway::bind`] performs every fallible startup step (except serving) so a
//! misconfigured process fails before accepting connections:
//!
//! 1. create the data directory,
//! 2. require at least one gateway API key,
//! 3. validate the credential master key (never logged),
//! 4. open SQLite and apply migrations,
//! 5. build the provider registry from explicitly enabled providers,
//! 6. discover models, build API state and the Axum router,
//! 7. bind the TCP listener.
//!
//! [`Gateway::serve`] runs the HTTP server until the shutdown future resolves,
//! then closes the database pool.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use chrono::Utc;
use serde::Deserialize;
use tokio::net::TcpListener;
use tracing::{debug, info, warn};

use crate::account_service::{AccountCredentialStore, AccountService, AuthorizationContext};
use crate::admin::{self, AdminState};
use crate::api::{self, ApiKeyAuth, ApiState, ModelCatalog};
use crate::checkin::{
    AuthRefreshHook, AuthRefreshRequest, CheckinExecutor, CheckinScheduler, CheckinService,
    CodeArtsCheckinExecutor, DumateCheckinExecutor, LingxiCheckinExecutor, LoomyCheckinExecutor,
    MockCheckinExecutor, OfficeAceCheckinExecutor, QoderCheckinExecutor, QuotaRefreshHook,
    QuotaRefreshRequest, RaccoonCheckinExecutor, RoutingCheckinExecutor, TraeCheckinExecutor,
    WorkbuddyCheckinExecutor,
};
use crate::config::{Config, ProviderConfig, ProviderKind, Region};
use crate::error::{ErrorKind, GatewayError};
use crate::providers::profile::Identity;
use crate::providers::qoder::provider::QoderProvider;
use crate::providers::{
    ClientHeaders, CodeArtsHttp, CodeArtsProvider, DoubaoProvider, LoomyProvider, MockConfig,
    MockProvider, MockReply, MockToolCall, OfficeAceProvider, ProviderKey, ProviderRegistry,
    QwenworkProvider, TeleagentProvider, TraeProvider, UpstreamModel, WorkbuddyProvider,
};
use crate::quota::QuotaSnapshot;
use crate::security::SecretBox;
use crate::session_service::{LimitPolicy, SessionBindingService, SessionRouter};
use crate::storage::Storage;

#[cfg(test)]
mod tests;

pub struct Gateway {
    config: Config,
    app: Router,
    registry: Arc<ProviderRegistry>,
    storage: Arc<Storage>,
    accounts: AccountService,
    sessions: SessionBindingService,
    checkin: CheckinService,
    checkin_scheduler: CheckinScheduler,
    listener: TcpListener,
    addr: SocketAddr,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("address", &self.addr)
            .field("providers", &self.registry.len())
            .finish_non_exhaustive()
    }
}

impl Gateway {
    /// Run every startup step and bind the listener. No request is served until
    /// [`Gateway::serve`] is called.
    pub async fn bind(config: Config) -> Result<Self, GatewayError> {
        config.prepare_dirs()?;

        let keys = config.gateway_keys();

        // Fail on an unusable master key now instead of on the first credential
        // write. The key value never reaches a log line or error message.
        let secret_box = Arc::new(SecretBox::from_env_or_file(&config.data_dir)?);

        let storage = Arc::new(
            Storage::open_url(&config.database.url, config.database.max_connections).await?,
        );
        // Config/env keys are the break-glass path. Keys created from the
        // panel live in SQLite and are refreshed on every CRUD request.
        let api_auth = Arc::new(ApiKeyAuth::new(keys)?);
        let persisted = storage
            .api_keys()
            .list()
            .await?
            .into_iter()
            .filter(|row| row.enabled)
            .map(|row| (row.id, row.key_hash))
            .collect::<Vec<_>>();
        api_auth.set_dynamic(persisted);
        if api_auth.enabled_count() == 0 {
            return Err(GatewayError::config(
                "no gateway API key configured; set POLYGATE_API_KEY or auth.api_keys, or create one from the admin panel (minimum 16 characters)",
            ));
        }
        let accounts = AccountService::new((*storage).clone(), Arc::clone(&secret_box));
        // M13: CodeArts-derived session limits, applied per downstream session.
        let sessions = SessionBindingService::new(
            (*storage).clone(),
            accounts.clone(),
            LimitPolicy::codearts(),
        )?
        .with_codearts_policy(codearts_limit_policy(&config)?)?
        .with_provider_intervals(
            std::time::Duration::from_millis(config.scheduler.min_account_interval_ms),
            config
                .scheduler
                .account_interval_ms
                .iter()
                .map(|(id, ms)| (id.clone(), std::time::Duration::from_millis(*ms)))
                .collect(),
        );
        let registry = Arc::new(build_registry(&config, &accounts)?);
        // Rotation/weights/quota/cooldown live in the scheduler; the session
        // router keeps stickiness and per-account concurrency.
        let scheduler = std::sync::Arc::new(crate::scheduler::Scheduler::new(
            config.scheduler.clone(),
            Some((*storage).clone()),
        ));
        let router =
            SessionRouter::with_scheduler(sessions.clone(), accounts.clone(), scheduler.clone());
        let model_routes = std::sync::Arc::new(crate::model_service::ModelRouteService::new(
            (*storage).clone(),
        ));
        // Mock + real check-in executors. CodeArts is registered only when its
        // provider is enabled; mock accounts remain mock-only.
        let executor = build_checkin_executor(&config)?;
        // `checkin.claim_enabled = true` is the opt-in for automated claims;
        // accounts of those providers get a daily schedule without a click.
        let auto_checkin: Vec<(ProviderKind, Region)> = config
            .providers
            .iter()
            .filter(|provider| provider.enabled)
            .filter(|provider| {
                option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"))
            })
            .map(|provider| (provider.kind, provider.region))
            .collect();
        let checkin = CheckinService::new(
            (*storage).clone(),
            accounts.clone(),
            executor,
            Arc::new(LiveQuotaRefresh::new(
                accounts.clone(),
                Arc::clone(&registry),
                (*storage).clone(),
            )),
        )
        .with_auth_refresh(Arc::new(LiveAuthRefresh::new(
            accounts.clone(),
            Arc::clone(&registry),
        )))
        .with_default_schedules(auto_checkin);
        let checkin_scheduler = CheckinScheduler::new(checkin.clone());
        // Discovery uses the first available account per provider. Providers
        // without a usable account contribute no models (never a fake list).
        // The admin panel can re-run this later through the same handle.
        let catalog = api::CatalogHandle::new(
            ModelCatalog::discover_with_accounts(&registry, &accounts).await,
        );
        let state = ApiState::new(
            Arc::clone(&registry),
            ModelCatalog::default(),
            (*api_auth).clone(),
        )
        .with_catalog_handle(catalog.clone())
        .with_cors_origins(config.server.cors_origins.clone())
        .with_max_body_bytes(config.server.max_body_bytes)
        .with_model_list(config.server.model_list)
        .with_router(router)
        .with_model_routes(model_routes, (*storage).clone());

        let bind_addr = config.server.socket_addr()?;
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|e| GatewayError::config(format!("cannot bind {bind_addr}: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| GatewayError::config(format!("cannot read listener address: {e}")))?;

        let mut app = api::router(state);
        if config.admin.enabled {
            let mut admin_state = AdminState::new(
                &config,
                addr.port(),
                (*storage).clone(),
                accounts.clone(),
                Arc::clone(&registry),
                catalog,
                checkin.clone(),
                secret_box,
            );
            admin_state.scheduler = scheduler.clone();
            admin_state.key_auth = api_auth;
            app = app.merge(admin::router(admin_state));
        }
        info!(address = %addr, "gateway listening");

        Ok(Self {
            config,
            app,
            registry,
            storage,
            accounts,
            sessions,
            checkin,
            checkin_scheduler,
            listener,
            addr,
        })
    }

    /// Address actually bound (port 0 resolves to the real port here).
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn registry(&self) -> &Arc<ProviderRegistry> {
        &self.registry
    }

    /// Shared storage handle for diagnostics and tests.
    pub fn storage(&self) -> Arc<Storage> {
        Arc::clone(&self.storage)
    }

    /// Account/credential lifecycle service for this gateway instance.
    pub fn accounts(&self) -> &AccountService {
        &self.accounts
    }

    /// Session binding service (M13): stickiness, CAS updates and bounded
    /// account/session concurrency. HTTP wiring is intentionally absent.
    pub fn sessions(&self) -> &SessionBindingService {
        &self.sessions
    }

    /// Check-in service for this gateway instance (manual runs, schedules,
    /// recovery). HTTP/admin wiring is intentionally absent in M12.
    pub fn checkin(&self) -> &CheckinService {
        &self.checkin
    }

    /// Serve until `shutdown` resolves, then close the database pool.
    ///
    /// The check-in scheduler runs in a sibling task and is stopped after the
    /// HTTP server drains, so an in-flight account completes before the pool is
    /// closed.
    pub async fn serve(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), GatewayError> {
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let retention_task = self.spawn_log_retention(stop_rx.clone());
        let recheck_task = self.spawn_account_recheck(stop_rx.clone());
        let scheduler = self.checkin_scheduler.clone();
        let scheduler_task = tokio::spawn(async move {
            let mut stop_rx = stop_rx;
            let stop = async move {
                let _ = stop_rx.wait_for(|stop| *stop).await;
            };
            scheduler.run(stop).await;
        });

        let result = axum::serve(
            self.listener,
            self.app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown)
        .await;
        let _ = stop_tx.send(true);
        if let Err(error) = scheduler_task.await {
            tracing::warn!(error = %error, "check-in scheduler task failed");
        }
        if let Some(task) = retention_task {
            if let Err(error) = task.await {
                warn!(error = %error, "request-log retention task failed");
            }
        }
        if let Some(task) = recheck_task {
            if let Err(error) = task.await {
                warn!(error = %error, "account recheck task failed");
            }
        }
        info!("http server stopped; closing database pool");
        self.storage.close().await;
        result.map_err(|e| GatewayError::internal(format!("http server failed: {e}")))
    }

    /// Periodic account health sweep (Raccoon and DuMate today).
    ///
    /// Recovers states a request path cannot:
    /// * a **restricted** Raccoon account (risk-control flag) is re-probed so
    ///   the upstream's automatic lift is noticed without an operator click.
    ///   The account is skipped while a retry is not due, so a flagged session
    ///   is never hammered (which is what extends the flag);
    /// * an **expired** DuMate account is re-probed, and because the adapter's
    ///   `auth_status_with_context` re-mints the bearer from the stored console
    ///   cookie, a working account comes back without a re-import. Without this
    ///   a single wrong-model 403 used to park a healthy account forever;
    /// * a **renewable** credential inside its refresh window is rotated early,
    ///   so a 30-day IAM chain does not die idle between two conversations.
    ///
    /// A failed probe keeps the stored status; only a real answer changes it.
    /// Runs every 10 minutes; the first pass is delayed so startup discovery
    /// finishes first.
    fn spawn_account_recheck(
        &self,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let registry = Arc::clone(&self.registry);
        let accounts = self.accounts.clone();
        if !registry.keys().iter().any(|key| sweep_covers(key.kind)) {
            return None;
        }
        Some(tokio::spawn(async move {
            // Let startup discovery and the first requests settle.
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(120)) => {}
                _ = stop.wait_for(|stop| *stop) => return,
            }
            loop {
                for key in registry.keys() {
                    if !sweep_covers(key.kind) {
                        continue;
                    }
                    let Some(provider) = registry.get(&key) else {
                        continue;
                    };
                    let Ok(list) = accounts.list_by_provider(key.kind, key.region).await else {
                        continue;
                    };
                    for account in list {
                        if !account.enabled {
                            continue;
                        }
                        // Raccoon: refresh the bound device's last-seen the way
                        // the desktop client does. Read-mostly and only for a
                        // dispatchable session (never poke a flagged one).
                        if key.kind == ProviderKind::Raccoon
                            && account.auth_status.is_dispatchable()
                        {
                            if let Ok(context) = accounts.authorization_context(&account.id).await {
                                if let Some(credential) = context.credential {
                                    if let Ok(parsed) = crate::providers::raccoon::RaccoonCredential::from_credential(&credential) {
                                        let http = crate::providers::raccoon::RaccoonHttp::new(
                                            provider_http_client(),
                                        );
                                        if let Err(error) = http.heartbeat(&parsed).await {
                                            debug!(
                                                account = %account.id,
                                                error = %error.message,
                                                "raccoon device heartbeat failed"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        if !needs_recheck(&account) {
                            continue;
                        }
                        let Ok(context) = accounts.authorization_context(&account.id).await else {
                            continue;
                        };
                        let Some(credential) = context.credential else {
                            continue;
                        };
                        let provider_context = crate::providers::ProviderContext {
                            account_id: Some(account.id.clone()),
                            credential_revision: context.credential_revision,
                            ..Default::default()
                        };
                        match provider
                            .auth_status_with_context(&provider_context, &credential)
                            .await
                        {
                            Ok(status) if account.auth_status.can_transition_to(status) => {
                                if let Err(error) =
                                    accounts.record_auth_status(&account.id, status, None).await
                                {
                                    warn!(
                                        account = %account.id,
                                        error = %error.message,
                                        "could not persist the rechecked auth status"
                                    );
                                } else if status != account.auth_status {
                                    info!(
                                        account = %account.id,
                                        from = account.auth_status.as_str(),
                                        to = status.as_str(),
                                        "account auth status changed by the periodic recheck"
                                    );
                                }
                            }
                            Ok(_) => {}
                            Err(error) => {
                                debug!(
                                    account = %account.id,
                                    error = %error.message,
                                    "periodic auth recheck failed; keeping the stored status"
                                );
                            }
                        }
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(10 * 60)) => {}
                    _ = stop.wait_for(|stop| *stop) => break,
                }
            }
        }))
    }

    /// Purge request logs older than `metrics.log_retention_days` at startup and
    /// every six hours. Disabled when the option is unset or request logging is
    /// off; a zero value is rejected during config validation.
    fn spawn_log_retention(
        &self,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let days = self.config.metrics.log_retention_days?;
        if !self.config.metrics.request_logs {
            return None;
        }
        let storage = Arc::clone(&self.storage);
        Some(tokio::spawn(async move {
            loop {
                let before = Utc::now() - chrono::Duration::days(i64::from(days));
                match storage.request_logs().purge_before(before).await {
                    Ok(deleted) if deleted > 0 => {
                        info!(deleted, days, "purged request logs past retention");
                    }
                    Ok(_) => {}
                    Err(error) => warn!(error = %error, "request-log retention purge failed"),
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(6 * 3600)) => {}
                    _ = stop.wait_for(|stop| *stop) => break,
                }
            }
        }))
    }
}

/// Providers whose accounts the periodic sweep re-probes.
///
/// Raccoon: recover from a risk-control flag once the upstream lifts it.
/// DuMate: a wrong-model 403 (`model_access_denied`) must not park a healthy
/// account forever; the adapter re-mints from the console cookie on probe, so a
/// sweep also recovers a genuinely expired bearer without a re-import.
fn sweep_covers(kind: ProviderKind) -> bool {
    matches!(kind, ProviderKind::Raccoon | ProviderKind::Dumate)
}

/// Whether the periodic sweep should re-probe this account.
///
/// * `Restricted` (risk-control flag): retry once the backoff window has passed
///   since the last probe, so an automatic upstream lift is noticed. A six-hour
///   gate matches the reference implementation's 4 h park plus slack.
/// * `Expired` / `RefreshRequired`: retry every sweep, so a rotated chain is
///   picked up; the provider's `auth_status_with_context` persists the refresh.
/// * anything else is left alone.
fn needs_recheck(account: &crate::accounts::Account) -> bool {
    use crate::accounts::AuthStatus;
    match account.auth_status {
        AuthStatus::Restricted => account
            .auth_checked_at
            .map(|at| (Utc::now() - at).num_hours() >= 6)
            .unwrap_or(true),
        AuthStatus::Expired | AuthStatus::RefreshRequired => true,
        _ => false,
    }
}

/// HTTP client shared by provider adapters.
///
/// Upstreams close idle keep-alive connections without notice; reusing one of
/// those makes the next request wait for TCP retransmission (measured: ~55 s on
/// a reused connection while a fresh dial took 1 ms). Idle connections are
/// therefore recycled well before a typical 60 s server keep-alive, and TCP
/// keepalive surfaces a dead peer instead of hanging.
fn provider_http_client() -> reqwest::Client {
    // Cross-border providers (WorkBuddy Intl in ap-southeast-1) pay a fresh
    // TCP+TLS handshake per request when the pool drops an idle socket; agent
    // turns are often tens of seconds apart, so keep sockets warm longer.
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .pool_idle_timeout(std::time::Duration::from_secs(120))
        .tcp_keepalive(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_default()
}

/// CodeArts start-window policy. Defaults mirror the reference traces (3 starts
/// per 60 s per account); providers may tune it with `limits.*` options:
/// `limits.max_in_flight`, `limits.max_starts`, `limits.window_secs`,
/// `limits.queue_timeout_secs`, `limits.serialize_session`.
fn codearts_limit_policy(config: &Config) -> Result<LimitPolicy, GatewayError> {
    let mut policy = LimitPolicy::codearts();
    for provider in &config.providers {
        if provider.kind != ProviderKind::Codearts || !provider.enabled {
            continue;
        }
        if let Some(value) = option(provider, "limits.max_in_flight") {
            policy.max_in_flight = value.parse().map_err(|_| {
                GatewayError::config("codearts limits.max_in_flight must be a positive integer")
            })?;
        }
        if let Some(value) = option(provider, "limits.max_starts") {
            policy.max_starts = value.parse().map_err(|_| {
                GatewayError::config("codearts limits.max_starts must be a non-negative integer")
            })?;
        }
        if let Some(value) = option(provider, "limits.window_secs") {
            let secs: u64 = value
                .parse()
                .map_err(|_| GatewayError::config("codearts limits.window_secs must be seconds"))?;
            policy.window = std::time::Duration::from_secs(secs);
        }
        if let Some(value) = option(provider, "limits.queue_timeout_secs") {
            let secs: u64 = value.parse().map_err(|_| {
                GatewayError::config("codearts limits.queue_timeout_secs must be seconds")
            })?;
            policy.queue_timeout = std::time::Duration::from_secs(secs);
        }
        if let Some(value) = option(provider, "limits.serialize_session") {
            policy.serialize_session = match value.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => true,
                "false" | "0" | "no" => false,
                _ => {
                    return Err(GatewayError::config(
                        "codearts limits.serialize_session must be true or false",
                    ))
                }
            };
        }
    }
    Ok(policy)
}

fn build_registry(
    config: &Config,
    accounts: &AccountService,
) -> Result<ProviderRegistry, GatewayError> {
    let registry = ProviderRegistry::new();
    for provider in &config.providers {
        if !provider.enabled {
            info!(provider = %provider.provider_id(), "provider disabled; not registered");
            continue;
        }
        match provider.kind {
            ProviderKind::Mock => {
                registry.register(Arc::new(MockProvider::new(mock_config(provider)?)))?;
            }
            ProviderKind::Codearts => {
                let (base_url, sts_url) = codearts_urls(provider);
                let http = CodeArtsHttp::new(base_url, sts_url)?.with_headers(ClientHeaders {
                    language: option(provider, "language").unwrap_or_else(|| "zh-cn".into()),
                    app_id: option(provider, "app_id").unwrap_or_else(|| "CodeAgent3.0".into()),
                    client_version: option(provider, "client_version")
                        .unwrap_or_else(|| "26.7.2".into()),
                });
                let codearts = CodeArtsProvider::new(
                    provider.provider_id(),
                    provider.region,
                    provider.verification(),
                    http.base_url().to_string(),
                    http.sts_url().to_string(),
                )?
                .with_http(http)
                .with_credentials_store(Arc::new(AccountCredentialStore::new(
                    accounts.credentials().clone(),
                )));
                registry.register(Arc::new(codearts))?;
            }
            ProviderKind::Qoder => {
                let qoder = QoderProvider::new(
                    provider.provider_id(),
                    provider.region,
                    provider.verification(),
                    provider_http_client(),
                )
                .with_identity(identity(provider)?);
                registry.register(Arc::new(qoder))?;
            }
            ProviderKind::Loomy => {
                // One deployment only; a session issued for it is never valid
                // anywhere else, so an `intl` entry is a configuration error.
                if !crate::providers::loomy::region::supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider loomy has no international deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let loomy = match provider.base_url.as_deref() {
                    Some(base) => LoomyProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => LoomyProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                };
                registry.register(Arc::new(loomy))?;
            }
            ProviderKind::Officeace => {
                // One deployment (`cn-southwest-2`); an `intl` entry would need
                // endpoints that do not exist, so it is a configuration error.
                if !crate::providers::officeace::region::supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider officeace has no international deployment; use region = \"cn\"",
                    ));
                }
                let cloud = option(provider, "cloud_url")
                    .unwrap_or_else(|| crate::providers::officeace::region::CLOUD_HOST.into());
                let sts = option(provider, "sts_url")
                    .unwrap_or_else(|| crate::providers::officeace::region::STS_HOST.into());
                let officeace = OfficeAceProvider::with_endpoints(
                    provider.provider_id(),
                    provider.region,
                    provider.verification(),
                    provider_http_client(),
                    cloud,
                    sts,
                )
                .with_credentials_store(Arc::new(AccountCredentialStore::new(
                    accounts.credentials().clone(),
                )));
                registry.register(Arc::new(officeace))?;
            }
            ProviderKind::Doubao => {
                // One deployment; a CN login is never valid anywhere else.
                if !crate::providers::doubao::region::supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider doubao has only one deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let doubao = match provider.base_url.as_deref() {
                    Some(base) => DoubaoProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => DoubaoProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                };
                registry.register(Arc::new(doubao))?;
            }
            ProviderKind::Teleagent => {
                // One deployment; a CN login is never valid anywhere else.
                if !crate::providers::teleagent::region::supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider teleagent has only one deployment; use region = \"cn\"",
                    ));
                }
                // SSE through the reference script and the desktop client is h1;
                // pinning it keeps stream relay predictable across proxies.
                let client = reqwest::Client::builder()
                    .http1_only()
                    .connect_timeout(std::time::Duration::from_secs(10))
                    .tcp_keepalive(std::time::Duration::from_secs(15))
                    .build()
                    .unwrap_or_default();
                let limits = crate::providers::teleagent::models::Limits {
                    context: option(provider, "model.context").and_then(|v| v.parse().ok()),
                    max_output: option(provider, "model.max_output").and_then(|v| v.parse().ok()),
                };
                let teleagent = match provider.base_url.as_deref() {
                    Some(base) => TeleagentProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => TeleagentProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                }
                .with_limits(limits)
                .with_extra_models(
                    option(provider, "model.extra")
                        .map(|value| {
                            value
                                .split(',')
                                .map(str::trim)
                                .filter(|id| !id.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                );
                registry.register(Arc::new(teleagent))?;
            }
            ProviderKind::Qwenwork => {
                // One deployment; the OAuth realm is CN-only.
                if !crate::providers::qwenwork::region::supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider qwenwork has only one deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let qwenwork = match provider.base_url.as_deref() {
                    Some(base) => QwenworkProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => QwenworkProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                };
                registry.register(Arc::new(qwenwork))?;
            }
            ProviderKind::Joycode => {
                // One deployment; the HMAC gateway is CN-only.
                if !crate::providers::joycode::region::supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider joycode has only one deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let joycode = match provider.base_url.as_deref() {
                    Some(base) => crate::providers::joycode::JoycodeProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => crate::providers::joycode::JoycodeProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                };
                registry.register(Arc::new(joycode))?;
            }
            ProviderKind::Lingxi => {
                // One deployment; the AI gateway host is CN-only.
                if !crate::providers::lingxi::LingxiProvider::region_supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider lingxi has only one deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let lingxi = match provider.base_url.as_deref() {
                    Some(base) => crate::providers::lingxi::LingxiProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => crate::providers::lingxi::LingxiProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                }
                .with_credentials_store(Arc::new(AccountCredentialStore::new(
                    accounts.credentials().clone(),
                )));
                registry.register(Arc::new(lingxi))?;
            }
            ProviderKind::Raccoon => {
                // One deployment; the browser session JWT is issued for it only.
                if !crate::providers::raccoon::region::supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider raccoon has no international deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let raccoon = match provider.base_url.as_deref() {
                    Some(base) => crate::providers::raccoon::RaccoonProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => crate::providers::raccoon::RaccoonProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                }
                // Desktop-login imports carry a refresh pair, so an expiring
                // token rotates in-process and persists through CAS.
                .with_credentials_store(Arc::new(AccountCredentialStore::new(
                    accounts.credentials().clone(),
                )))
                .with_client_identity(
                    option(provider, "raccoon.client_version"),
                    option(provider, "raccoon.user_agent"),
                );
                registry.register(Arc::new(raccoon))?;
            }
            ProviderKind::Dumate => {
                // One deployment; the cloud gateway host is CN-only.
                if !crate::providers::dumate::DumateProvider::region_supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider dumate has only one deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let dumate = match provider.base_url.as_deref() {
                    Some(base) => crate::providers::dumate::DumateProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => crate::providers::dumate::DumateProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                }
                .with_credentials_store(Arc::new(AccountCredentialStore::new(
                    accounts.credentials().clone(),
                )));
                registry.register(Arc::new(dumate))?;
            }
            ProviderKind::Workbuddy => {
                let client = provider_http_client();
                let workbuddy = match provider.base_url.as_deref() {
                    Some(base) => WorkbuddyProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => WorkbuddyProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                }
                .with_credentials_store(Arc::new(AccountCredentialStore::new(
                    accounts.credentials().clone(),
                )))
                .with_identity(identity(provider)?);
                registry.register(Arc::new(workbuddy))?;
            }
            ProviderKind::Trae => {
                let client = provider_http_client();
                let trae = match provider.base_url.as_deref() {
                    Some(base) => TraeProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => TraeProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                }
                .with_credentials_store(Arc::new(AccountCredentialStore::new(
                    accounts.credentials().clone(),
                )))
                .with_ug_device_id(option(provider, "checkin.device_id"))
                .with_identity(identity(provider)?);
                registry.register(Arc::new(trae))?;
            }
            ProviderKind::Comate => {
                // One public deployment; Ask-mode chat with prompt-projected tools.
                if !crate::providers::comate::ComateProvider::region_supported(provider.region) {
                    return Err(GatewayError::config(
                        "provider comate has only one deployment; use region = \"cn\"",
                    ));
                }
                let client = provider_http_client();
                let comate = match provider.base_url.as_deref() {
                    Some(base) => crate::providers::comate::ComateProvider::with_base(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                        base,
                    ),
                    None => crate::providers::comate::ComateProvider::new(
                        provider.provider_id(),
                        provider.region,
                        provider.verification(),
                        client,
                    ),
                };
                registry.register(Arc::new(comate))?;
            }
        }
    }
    if registry.is_empty() {
        return Err(GatewayError::config(
            "no enabled providers configured; enable a provider or fix the provider entries",
        ));
    }
    Ok(registry)
}

fn build_checkin_executor(config: &Config) -> Result<Arc<dyn CheckinExecutor>, GatewayError> {
    let mock = Arc::new(MockCheckinExecutor::support_only([ProviderKind::Mock]));
    let mut routing = RoutingCheckinExecutor::new()
        .with(ProviderKind::Mock, Region::Cn, mock.clone())
        .with(ProviderKind::Mock, Region::Intl, mock);
    for provider in &config.providers {
        if !provider.enabled {
            continue;
        }
        match provider.kind {
            ProviderKind::Codearts => {
                let (base_url, sts_url) = codearts_urls(provider);
                routing = routing.with(
                    ProviderKind::Codearts,
                    provider.region,
                    Arc::new(CodeArtsCheckinExecutor::new(base_url, sts_url)?),
                );
            }
            ProviderKind::Officeace => {
                // Claims change account state, so they stay opt-in.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                let cloud = option(provider, "cloud_url")
                    .unwrap_or_else(|| crate::providers::officeace::region::CLOUD_HOST.into());
                let sts = option(provider, "sts_url")
                    .unwrap_or_else(|| crate::providers::officeace::region::STS_HOST.into());
                routing = routing.with(
                    ProviderKind::Officeace,
                    provider.region,
                    Arc::new(OfficeAceCheckinExecutor::new(
                        cloud,
                        sts,
                        claim_enabled,
                        provider_http_client(),
                    )),
                );
            }
            ProviderKind::Qoder => {
                // Reward claims change account state, so they stay opt-in even
                // though the status query itself is read-only.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                // Intl only lists the daily reward for the native device
                // identity; the values come from Qoder's own runtime-info
                // helper and are supplied by the operator.
                let machine = option(provider, "qoder.machine_token")
                    .zip(option(provider, "qoder.machine_type"));
                let mut executor = QoderCheckinExecutor::new(
                    provider.region,
                    claim_enabled,
                    provider_http_client(),
                )
                .with_identity(identity(provider)?);
                if let Some((token, machine_type)) = machine {
                    executor = executor.with_machine_identity(token, machine_type);
                }
                routing = routing.with(ProviderKind::Qoder, provider.region, Arc::new(executor));
            }
            ProviderKind::Teleagent => {
                // Claims change account state, so they stay opt-in like every
                // other adapter; the status probe itself is read-only.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                routing = routing.with(
                    ProviderKind::Teleagent,
                    provider.region,
                    Arc::new(crate::checkin::TeleagentCheckinExecutor::new(
                        claim_enabled,
                        provider_http_client(),
                    )),
                );
            }
            ProviderKind::Workbuddy => {
                // CN only in practice; the executor itself reports `Unsupported`
                // for Intl without sending a request. Claims stay opt-in.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                routing = routing.with(
                    ProviderKind::Workbuddy,
                    provider.region,
                    Arc::new(
                        WorkbuddyCheckinExecutor::new(
                            provider.region,
                            claim_enabled,
                            provider_http_client(),
                        )
                        .with_identity(identity(provider)?),
                    ),
                );
            }
            ProviderKind::Loomy => {
                // Loomy 2.0 has a real daily login bonus; the claim is a write,
                // so it stays opt-in.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                routing = routing.with(
                    ProviderKind::Loomy,
                    provider.region,
                    Arc::new(LoomyCheckinExecutor::new(
                        provider.region,
                        claim_enabled,
                        provider_http_client(),
                    )),
                );
            }
            ProviderKind::Dumate => {
                // DuMate's daily login bonus is a write, so it stays opt-in.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                routing = routing.with(
                    ProviderKind::Dumate,
                    provider.region,
                    Arc::new(DumateCheckinExecutor::new(
                        claim_enabled,
                        provider_http_client(),
                    )),
                );
            }
            ProviderKind::Raccoon => {
                // Raccoon's daily grant is the desktop login bonus; claiming it
                // is a write, so it stays opt-in (`checkin.claim_enabled`). With
                // the flag off the executor only reads the ledger.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                routing = routing.with(
                    ProviderKind::Raccoon,
                    provider.region,
                    Arc::new(RaccoonCheckinExecutor::with_claim(
                        provider.region,
                        claim_enabled,
                        provider_http_client(),
                    )),
                );
            }
            ProviderKind::Lingxi => {
                // The daily campaign claim is a write, so it stays opt-in. The
                // check-in engine refreshes the access chain just before the
                // claim, so each account's rotation is persisted independently.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                routing = routing.with(
                    ProviderKind::Lingxi,
                    provider.region,
                    Arc::new(LingxiCheckinExecutor::new(
                        claim_enabled,
                        provider_http_client(),
                    )),
                );
            }
            ProviderKind::Trae => {
                // CN only. Claims stay opt-in, and a numeric device id must be
                // supplied by the operator; the executor never generates one.
                let claim_enabled = option(provider, "checkin.claim_enabled")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"));
                routing = routing.with(
                    ProviderKind::Trae,
                    provider.region,
                    Arc::new(
                        TraeCheckinExecutor::new(
                            provider.region,
                            claim_enabled,
                            option(provider, "checkin.device_id"),
                            provider_http_client(),
                        )
                        .with_identity(identity(provider)?),
                    ),
                );
            }
            _ => {}
        }
    }
    Ok(Arc::new(routing))
}

/// `client.identity = impersonate` makes the adapter present the official
/// client's header family. Unset keeps the honest headers.
fn identity(provider: &ProviderConfig) -> Result<Identity, GatewayError> {
    let Some(raw) = option(provider, "client.identity") else {
        return Ok(Identity::default());
    };
    raw.parse().map_err(|_| {
        GatewayError::config(format!(
            "provider `{}` has an unknown `client.identity` value `{raw}` (use honest or impersonate)",
            provider.provider_id()
        ))
    })
}

fn option(provider: &ProviderConfig, key: &str) -> Option<String> {
    provider
        .options
        .get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn codearts_urls(provider: &ProviderConfig) -> (String, String) {
    let base_url = provider.base_url.clone().unwrap_or_else(|| {
        match provider.region {
            Region::Cn => "https://snap-access.cn-north-4.myhuaweicloud.com",
            Region::Intl => "https://snap-access.ap-southeast-1.myhuaweicloud.com",
        }
        .to_string()
    });
    // Both commercial profiles use the CN STS endpoint (local codearts2api
    // `app/config.py`, Coding2API `events.py`).
    let sts_url = option(provider, "sts_url")
        .unwrap_or_else(|| "https://sts.cn-north-4.myhuaweicloud.com".to_string());
    (base_url, sts_url)
}

/// Persist a fresh quota snapshot after a successful check-in.
///
/// The hook is provider agnostic: it asks the registered provider for the
/// account's quota and stores the result. Providers without quota support
/// return `Unsupported`, which is reported as a failed refresh without rolling
/// the check-in back.
struct LiveQuotaRefresh {
    accounts: AccountService,
    registry: Arc<ProviderRegistry>,
    storage: Storage,
}

impl LiveQuotaRefresh {
    fn new(accounts: AccountService, registry: Arc<ProviderRegistry>, storage: Storage) -> Self {
        Self {
            accounts,
            registry,
            storage,
        }
    }
}

#[async_trait]
impl QuotaRefreshHook for LiveQuotaRefresh {
    async fn refresh(&self, request: &QuotaRefreshRequest) -> Result<(), GatewayError> {
        let context: AuthorizationContext = self
            .accounts
            .authorization_context_for(&request.account_id, request.kind, request.region)
            .await?;
        let credential = context.credential.ok_or_else(|| {
            GatewayError::new(ErrorKind::AuthInvalid, "account has no credential")
        })?;
        let provider = self
            .registry
            .get(&ProviderKey::new(request.kind, request.region))
            .ok_or_else(|| {
                GatewayError::new(
                    ErrorKind::Unsupported,
                    format!(
                        "provider {}-{} is not registered",
                        request.kind.as_str(),
                        request.region.as_str()
                    ),
                )
            })?;
        if !provider.capabilities().quota {
            return Err(GatewayError::new(
                ErrorKind::Unsupported,
                "provider does not report quota",
            ));
        }
        let provider_context = crate::providers::ProviderContext {
            account_id: Some(request.account_id.clone()),
            credential_revision: context.credential_revision,
            ..Default::default()
        };
        let snapshot = provider
            .quota_with_context(&provider_context, &credential)
            .await?;
        let snapshot = QuotaSnapshot {
            account_id: request.account_id.clone(),
            ..snapshot
        };
        self.storage.quota().save(&snapshot).await?;
        Ok(())
    }
}

/// Freshen an expiring credential before a check-in runs.
///
/// OfficeAce signs quota and check-in calls with a temporary AK/SK that lives
/// about two hours. A daily claim against the stored copy is then rejected with
/// `APIG.0602` ("the security token has expired"), which is what the 2026-10-30
/// run hit. `auth_status_with_context` rotates that half when it is close to
/// expiry and is a no-op probe elsewhere.
struct LiveAuthRefresh {
    accounts: AccountService,
    registry: Arc<ProviderRegistry>,
}

impl LiveAuthRefresh {
    fn new(accounts: AccountService, registry: Arc<ProviderRegistry>) -> Self {
        Self { accounts, registry }
    }
}

#[async_trait]
impl AuthRefreshHook for LiveAuthRefresh {
    async fn refresh(&self, request: &AuthRefreshRequest) -> Result<(), GatewayError> {
        let context = self
            .accounts
            .authorization_context_for(&request.account_id, request.kind, request.region)
            .await?;
        let credential = context.credential.ok_or_else(|| {
            GatewayError::new(ErrorKind::AuthInvalid, "account has no credential")
        })?;
        let provider = self
            .registry
            .get(&ProviderKey::new(request.kind, request.region))
            .ok_or_else(|| {
                GatewayError::new(
                    ErrorKind::Unsupported,
                    format!(
                        "provider {}-{} is not registered",
                        request.kind.as_str(),
                        request.region.as_str()
                    ),
                )
            })?;
        let provider_context = crate::providers::ProviderContext {
            account_id: Some(request.account_id.clone()),
            credential_revision: context.credential_revision,
            ..Default::default()
        };
        provider
            .auth_status_with_context(&provider_context, &credential)
            .await?;
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct MockToolCallSpec {
    id: String,
    name: String,
    #[serde(default)]
    arguments: serde_json::Value,
}

/// Translate one configured provider entry into mock behaviour.
///
/// Two provider options are understood, both development-only:
/// `mock.reply` (fixed reply text) and `mock.tool_calls` (JSON array of
/// `{id, name, arguments}`). Model aliases/`raw_id` are not mapped yet; the
/// configured id is used as both the public and upstream model id.
fn mock_config(provider: &ProviderConfig) -> Result<MockConfig, GatewayError> {
    let mut config = MockConfig::new(provider.provider_id(), provider.region);
    config.display_name = provider.display_name();
    config.enabled = provider.enabled;

    let models: Vec<UpstreamModel> = provider
        .models
        .iter()
        .filter(|model| model.enabled)
        .map(|model| {
            let mut upstream = UpstreamModel::new(model.id.clone());
            upstream.display_name = Some(
                model
                    .display_name
                    .clone()
                    .unwrap_or_else(|| model.id.clone()),
            );
            upstream.context_window = model.context_window;
            upstream.max_output = model.max_output;
            upstream
        })
        .collect();
    if !models.is_empty() {
        config.models = models;
    }

    if let Some(reply) = provider.options.get("mock.reply") {
        config.reply = MockReply::fixed(reply.clone());
    }
    if let Some(raw) = provider.options.get("mock.tool_calls") {
        let calls: Vec<MockToolCallSpec> = serde_json::from_str(raw).map_err(|e| {
            GatewayError::config(format!(
                "invalid mock.tool_calls for provider {}: {e}",
                provider.provider_id()
            ))
        })?;
        config.tool_calls = calls
            .into_iter()
            .map(|call| MockToolCall::new(call.id, call.name, call.arguments))
            .collect();
    }
    Ok(config)
}
