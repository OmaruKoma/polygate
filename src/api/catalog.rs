//! Model catalogue exposed through `GET /v1/models`.
//!
//! The catalogue is built from the *enabled* providers in the registry by
//! asking each one that declares `model_discovery` for its model list. It never
//! invents models, and entries disappear as soon as their provider is disabled.
//!
//! M8 has no account store, so discovery happens once at router construction
//! with a placeholder credential. Providers that need a real credential will
//! report a discovery error (logged, entry skipped) until the account pool is
//! wired in a later stage.

use std::sync::Arc;

use tokio::sync::RwLock;

use crate::account_service::AccountService;
use crate::accounts::Credential;
use crate::config::ProviderKind;
use crate::providers::{ProviderContext, ProviderKey, ProviderRegistry};

/// One model reachable through the gateway.
#[derive(Debug, Clone)]
pub struct ModelEntry {
    /// Public model id clients send.
    pub id: String,
    /// Provider-side model id passed to the adapter.
    pub upstream_id: String,
    /// Provider instance that serves it.
    pub provider: ProviderKey,
    pub display_name: Option<String>,
    pub context_window: Option<u64>,
    pub max_output: Option<u64>,
    /// Upstream catalogue declaration; the gateway still rejects image input
    /// until an adapter implements forwarding.
    pub supports_vision: bool,
}

/// Startup discovery budget per provider. The listener waits for discovery,
/// so this bounds how long one slow upstream can delay the gateway.
pub const DISCOVERY_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Debug, Clone, Default)]
pub struct ModelCatalog {
    entries: Vec<ModelEntry>,
    discovered_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl ModelCatalog {
    pub fn new(entries: Vec<ModelEntry>) -> Self {
        Self {
            entries,
            discovered_at: Some(chrono::Utc::now()),
        }
    }

    pub fn entries(&self) -> &[ModelEntry] {
        &self.entries
    }

    pub fn discovered_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.discovered_at
    }

    /// Discover models from every enabled provider that declares
    /// `model_discovery`. Discovery failures are logged and skipped; they never
    /// remove other providers' entries.
    pub async fn discover(registry: &ProviderRegistry, credential: &Credential) -> Self {
        let mut entries = Vec::new();
        for info in registry.list_enabled() {
            let key = info.key();
            let Some(provider) = registry.get(&key) else {
                continue;
            };
            if !provider.capabilities().model_discovery {
                continue;
            }
            match provider.list_models(credential).await {
                Ok(models) => Self::push_models(&mut entries, key, models),
                Err(err) => err.log("model_discovery"),
            }
        }
        let mut catalog = Self::finish(entries);
        catalog.discovered_at = Some(chrono::Utc::now());
        catalog
    }

    /// Account-aware discovery: every non-mock provider is asked with the
    /// credential of its first available account. A provider without a usable
    /// account contributes no models instead of an invented catalogue.
    pub async fn discover_with_accounts(
        registry: &ProviderRegistry,
        accounts: &AccountService,
    ) -> Self {
        Self::discover_with_accounts_within(registry, accounts, DISCOVERY_BUDGET).await
    }

    /// Same as [`discover_with_accounts`], with an explicit overall budget.
    /// Startup discovery blocks the listener, so a single slow upstream (a
    /// cross-border WorkBuddy handshake, for example) must not delay the
    /// gateway by tens of seconds. Providers that miss the deadline are
    /// reported and left for the admin refresh, which runs without a clock.
    pub async fn discover_with_accounts_within(
        registry: &ProviderRegistry,
        accounts: &AccountService,
        budget: std::time::Duration,
    ) -> Self {
        // Providers are probed concurrently: startup blocks the listener, so the
        // wall clock is the slowest provider, not the sum. Each probe keeps its
        // own account selection and credential rotation.
        let mut tasks = Vec::new();
        for info in registry.list_enabled() {
            let key = info.key();
            let Some(provider) = registry.get(&key) else {
                continue;
            };
            if !provider.capabilities().model_discovery {
                continue;
            }
            let id = info.id.clone();
            let accounts = accounts.clone();
            tasks.push(async move {
                match Self::probe_provider(&provider, key, &id, &accounts, budget).await {
                    Some(models) => (key, Some(models)),
                    None => (key, None),
                }
            });
        }
        let mut entries = Vec::new();
        for (key, models) in futures_util::future::join_all(tasks).await {
            if let Some(models) = models {
                Self::push_models(&mut entries, key, models);
            }
        }
        let mut catalog = Self::finish(entries);
        catalog.discovered_at = Some(chrono::Utc::now());
        catalog
    }

    async fn probe_provider(
        provider: &crate::providers::ProviderRef,
        key: ProviderKey,
        id: &str,
        accounts: &AccountService,
        budget: std::time::Duration,
    ) -> Option<Vec<crate::providers::UpstreamModel>> {
        let credential = if key.kind == ProviderKind::Mock {
            Credential::from_value(serde_json::json!({}))
        } else {
            let Ok(mut available) = accounts.list_available(key.kind, key.region).await else {
                return None;
            };
            available.sort_by(|a, b| a.id.cmp(&b.id));
            let Some(account) = available.into_iter().next() else {
                tracing::info!(provider = %id, "model discovery skipped: no dispatchable account");
                return None;
            };
            let Ok(context) = accounts.authorization_context(&account.id).await else {
                tracing::info!(
                    provider = %id,
                    account = %account.id,
                    "model discovery skipped: authorization context unavailable"
                );
                return None;
            };
            let Some(credential) = context.credential else {
                tracing::info!(
                    provider = %id,
                    account = %account.id,
                    "model discovery skipped: account has no stored credential"
                );
                return None;
            };
            // Let an expiring credential rotate itself first: an STS token that
            // died while the process was down would otherwise remove every model
            // of that provider from the catalogue.
            let probe = ProviderContext {
                account_id: Some(account.id.clone()),
                credential_revision: context.credential_revision,
                ..Default::default()
            };
            let _ = provider.auth_status_with_context(&probe, &credential).await;
            accounts
                .authorization_context(&account.id)
                .await
                .ok()
                .and_then(|fresh| fresh.credential)
                .unwrap_or(credential)
        };
        match tokio::time::timeout(budget, provider.list_models(&credential)).await {
            Ok(Ok(models)) => {
                if models.is_empty() {
                    tracing::warn!(provider = %id, "model discovery returned no models");
                }
                Some(models)
            }
            Ok(Err(err)) => {
                // Name the provider and the reason: a silently missing provider
                // is the hardest kind of catalogue gap to explain.
                tracing::warn!(
                    provider = %id,
                    kind = ?err.kind,
                    detail = %err.message,
                    "model discovery failed"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    provider = %id,
                    "model discovery exceeded the startup budget; refresh models                      from the admin panel to retry"
                );
                None
            }
        }
    }

    fn push_models(
        entries: &mut Vec<ModelEntry>,
        key: ProviderKey,
        models: Vec<crate::providers::UpstreamModel>,
    ) {
        for model in models {
            if model.id.trim().is_empty() {
                continue;
            }
            entries.push(ModelEntry {
                id: model.id.clone(),
                upstream_id: model.id,
                provider: key,
                display_name: model.display_name,
                context_window: model.context_window,
                max_output: model.max_output,
                supports_vision: model.supports_vision,
            });
        }
    }

    fn finish(mut entries: Vec<ModelEntry>) -> Self {
        entries.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.provider.to_string().cmp(&b.provider.to_string()))
        });
        Self {
            entries,
            discovered_at: Some(chrono::Utc::now()),
        }
    }

    /// Resolve a public model id to an enabled provider. Disabled providers are
    /// not routable even if they were enabled at discovery time.
    pub fn resolve<'a>(
        &'a self,
        registry: &ProviderRegistry,
        model: &str,
    ) -> Option<&'a ModelEntry> {
        self.entries
            .iter()
            .find(|entry| entry.id == model && registry.is_enabled(&entry.provider))
    }

    /// Entries of providers that are currently enabled.
    pub fn enabled<'a>(&'a self, registry: &ProviderRegistry) -> Vec<&'a ModelEntry> {
        self.entries
            .iter()
            .filter(|entry| registry.is_enabled(&entry.provider))
            .collect()
    }

    /// Declared limits for one provider's upstream model: input window and
    /// output cap. `None` means the provider published no value; callers must
    /// treat that as unknown, never as unlimited.
    pub fn model_limits(
        &self,
        provider: &ProviderKey,
        upstream_id: &str,
    ) -> (Option<u64>, Option<u64>) {
        self.entries
            .iter()
            .find(|entry| {
                entry.provider == *provider
                    && (entry.upstream_id == upstream_id || entry.id == upstream_id)
            })
            .map(|entry| (entry.context_window, entry.max_output))
            .unwrap_or((None, None))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Shared catalogue that can be replaced at runtime.
///
/// Discovery runs once at startup, but a provider can be missing its models
/// then for a recoverable reason (an STS token that expired while the process
/// was down). The admin panel re-runs discovery through this handle instead of
/// requiring a restart; readers clone the inner `Arc` so the lock is never held
/// across an await.
#[derive(Clone)]
pub struct CatalogHandle(Arc<RwLock<Arc<ModelCatalog>>>);

impl CatalogHandle {
    pub fn new(catalog: ModelCatalog) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(catalog))))
    }

    pub async fn current(&self) -> Arc<ModelCatalog> {
        Arc::clone(&*self.0.read().await)
    }

    pub async fn replace(&self, catalog: ModelCatalog) -> Arc<ModelCatalog> {
        let next = Arc::new(catalog);
        *self.0.write().await = Arc::clone(&next);
        next
    }
}
