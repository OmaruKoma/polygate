//! Account routing on top of session bindings.
//!
//! Two routing modes, chosen per provider kind:
//!
//! * **sticky** (CodeArts) — an upstream session id continues a conversation,
//!   so a binding `(client session, provider kind, region)` is created once and
//!   every later request for that key reuses the same account and id;
//! * **stateless** (every other provider) — the upstream has no session id, so
//!   the scheduler picks an account per request and nothing is persisted. This
//!   is what spreads traffic across a pool instead of draining one account.
//!
//! Common to both:
//!
//! 1. the account/session permits are held for the whole request (including the
//!    lifetime of an SSE stream);
//! 2. failures are classified and either reset the upstream session (sticky,
//!    same account) or update the account auth status. A busy account never
//!    causes a silent rebind.
//! 3. a binding whose TTL has passed is discarded and bound afresh: the
//!    upstream session is already gone, so there is nothing to carry over and
//!    a one-shot client must not inherit a permanent error.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::account_service::AccountService;
use crate::accounts::Credential;
use crate::config::ProviderKind;
use crate::error::{redact_secrets, ErrorKind, GatewayError};
use crate::providers::ProviderContext;
use crate::scheduler::Scheduler;

use super::service::{
    classify_session_failure, AccountSlot, SessionBindingService, SessionFailure, SessionKey,
    SessionLease,
};

const MAX_REASON_CHARS: usize = 512;

/// Providers whose upstream continues a conversation from a session id. Only
/// CodeArts sends that id; everything else resends the full history, so
/// pinning an account for the binding TTL only drains one account.
fn default_sticky_kinds() -> Vec<ProviderKind> {
    vec![ProviderKind::Codearts]
}

/// In-memory affinity binding: the account a conversation is pinned to.
///
/// These are deliberately **not** persisted. Writing a row per request turned
/// 20 concurrent alias calls into 20 inserts plus 20 updates on the router's
/// flash (measured 18–56 s wall); the only thing worth remembering is which
/// account served the last turn, and the upstream prompt cache that makes that
/// worthwhile is short-lived anyway.
struct AffinityEntry {
    account_id: String,
    expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone)]
pub struct SessionRouter {
    sessions: SessionBindingService,
    accounts: AccountService,
    scheduler: Arc<Scheduler>,
    sticky_kinds: Vec<ProviderKind>,
    affinity: Arc<Mutex<HashMap<String, AffinityEntry>>>,
}

impl SessionRouter {
    pub fn new(sessions: SessionBindingService, accounts: AccountService) -> Self {
        Self::with_scheduler(sessions, accounts, Arc::new(Scheduler::default()))
    }

    /// Attach the runtime scheduler (rotation, weights, quota and cooldown
    /// awareness). Without it the router still works but always picks the
    /// lowest account id.
    pub fn with_scheduler(
        sessions: SessionBindingService,
        accounts: AccountService,
        scheduler: Arc<Scheduler>,
    ) -> Self {
        Self {
            sessions,
            accounts,
            scheduler,
            sticky_kinds: default_sticky_kinds(),
            affinity: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Override which provider kinds keep a session binding. Every other kind
    /// is routed per request by the scheduler.
    pub fn with_sticky_kinds(mut self, kinds: Vec<ProviderKind>) -> Self {
        self.sticky_kinds = kinds;
        self
    }

    fn is_sticky(&self, kind: ProviderKind) -> bool {
        self.sticky_kinds.contains(&kind)
    }

    pub fn sessions(&self) -> &SessionBindingService {
        &self.sessions
    }

    pub fn scheduler(&self) -> &Arc<Scheduler> {
        &self.scheduler
    }

    /// Park one (account, model) pair for the configured quarantine window.
    /// Delegates to the scheduler, which owns the per-account model map.
    pub fn quarantine_model(&self, account_id: &str, model: Option<&str>) {
        self.scheduler.quarantine_model(account_id, model);
    }

    /// Resolve (creating if necessary) the binding for this key and acquire all
    /// concurrency permits. The returned lease must be kept until the upstream
    /// call — or the SSE body — is finished.
    pub async fn open(&self, key: SessionKey) -> Result<RouteLease, GatewayError> {
        self.open_excluding(key, &[], None).await
    }

    /// Same as [`open`], but pins the account for kinds without a native
    /// upstream session. Aliases use it so one conversation stays on one
    /// provider *and* one account: switching either one wastes the upstream
    /// prompt cache and changes the answer quality mid-task.
    ///
    /// `model` is the upstream model this attempt targets. Accounts parked for
    /// that model only (DuMate's per-model rate limit) are skipped, and a pin or
    /// binding on such an account is dropped instead of being reused.
    ///
    /// The pin lives in memory for `scheduler.session_ttl_secs`; it is never
    /// written to the database, so repeated turns cost no storage round trip.
    pub async fn open_affine(
        &self,
        key: SessionKey,
        excluded: &[String],
        model: Option<&str>,
    ) -> Result<RouteLease, GatewayError> {
        key_validate(&key)?;
        let map_key = format!(
            "{}:{}:{}",
            key.kind.as_str(),
            key.region.as_str(),
            key.client_session_id
        );
        let now = chrono::Utc::now();
        let ttl = chrono::Duration::seconds(
            i64::try_from(self.scheduler.config().session_ttl_secs).unwrap_or(86_400),
        );

        let pinned = {
            let mut map = self.affinity.lock().expect("affinity map");
            map.retain(|_, entry| entry.expires_at > now);
            map.get(&map_key)
                .filter(|entry| !excluded.contains(&entry.account_id))
                .map(|entry| entry.account_id.clone())
        };

        // A pin must not outlive the account's ability to serve. Operators
        // disable an exhausted account and credentials expire; without this
        // check a stateless pin would keep sending the conversation to it for
        // the whole TTL even though the scheduler would never select it.
        // Scheduler health matters too: a cooling account or a known-exhausted
        // quota is rejected by `select`, so the pin must be dropped as well.
        let pinned = match pinned {
            Some(account_id) => match self.accounts.get(&account_id).await? {
                Some(account)
                    if account.enabled
                        && account.auth_status.is_dispatchable()
                        && self.scheduler.accepts_pin(&account_id).await
                        && !self.scheduler.model_cooling_for(
                            &account_id,
                            model,
                            chrono::Utc::now().timestamp(),
                        ) =>
                {
                    Some(account_id)
                }
                _ => {
                    self.affinity.lock().expect("affinity map").remove(&map_key);
                    None
                }
            },
            None => None,
        };

        let account_id = match pinned {
            Some(account_id) => account_id,
            None => {
                let account = self.select_account(&key, excluded, model).await?;
                let account_id = account.id.clone();
                self.affinity.lock().expect("affinity map").insert(
                    map_key,
                    AffinityEntry {
                        account_id: account_id.clone(),
                        expires_at: now + ttl,
                    },
                );
                account_id
            }
        };

        let account = self.accounts.get(&account_id).await?.ok_or_else(|| {
            GatewayError::new(
                ErrorKind::NoCapacity,
                format!("the pinned account {account_id} no longer exists"),
            )
        })?;
        let slot = self.sessions.acquire_slot(&key, &account).await?;
        let authorization = self
            .accounts
            .authorization_context_for(&account_id, key.kind, key.region)
            .await?;
        let credential = authorization.credential.ok_or_else(|| {
            GatewayError::new(
                ErrorKind::AuthInvalid,
                format!("account {account_id} has no stored credential"),
            )
        })?;
        self.scheduler.acquired(&account_id);
        Ok(RouteLease {
            key,
            held: HeldLease::Slot(slot),
            account_id,
            credential,
            credential_revision: authorization.credential_revision,
            upstream_session_id: String::new(),
            model: std::sync::Mutex::new(None),
            failure: Mutex::new(None),
        })
    }

    /// Same as [`open`], but never uses one of the `excluded` accounts. Used to
    /// fail over before any output was produced; the existing binding is moved
    /// with a CAS rebind and its upstream session id is dropped (never carried
    /// across accounts).
    pub async fn open_excluding(
        &self,
        key: SessionKey,
        excluded: &[String],
        model: Option<&str>,
    ) -> Result<RouteLease, GatewayError> {
        key_validate(&key)?;
        if !self.is_sticky(key.kind) {
            return self.open_stateless(key, excluded, model).await;
        }

        let mut binding = self.sessions.get(&key).await?;
        if binding
            .as_ref()
            .is_some_and(|session| session.expires_at <= chrono::Utc::now())
        {
            // The upstream session behind an expired binding is dead. Drop the
            // row so the normal bind path picks an account and a fresh id; a
            // concurrent refresh is left alone because the delete only matches
            // rows that are still expired.
            self.sessions.discard_expired(&key).await?;
            binding = self.sessions.get(&key).await?;
        }
        // An account parked for this model answers nothing useful right now, so
        // a binding on it is rebound instead of reused (same failover path as an
        // explicitly excluded account).
        if let Some(session) = &binding {
            if excluded.contains(&session.account_id)
                || self.scheduler.model_cooling_for(
                    &session.account_id,
                    model,
                    chrono::Utc::now().timestamp(),
                )
            {
                let account = self.select_account(&key, excluded, model).await?;
                self.sessions.rebind(&key, &account.id).await?;
                binding = self.sessions.get(&key).await?;
            }
        }

        let mut upstream = match binding {
            Some(session) => session.upstream_session_id,
            None => {
                let account = self.select_account(&key, excluded, model).await?;
                let generated = new_upstream_id();
                let outcome = self
                    .sessions
                    .bind_if_absent(&key, &account.id, Some(&generated))
                    .await?;
                if excluded.contains(&outcome.session.account_id)
                    || self.scheduler.model_cooling_for(
                        &outcome.session.account_id,
                        model,
                        chrono::Utc::now().timestamp(),
                    )
                {
                    let account = self.select_account(&key, excluded, model).await?;
                    self.sessions.rebind(&key, &account.id).await?;
                    self.sessions
                        .get(&key)
                        .await?
                        .and_then(|session| session.upstream_session_id)
                } else {
                    outcome.session.upstream_session_id
                }
            }
        };

        let lease = self.sessions.acquire(&key).await?;
        if upstream.as_deref().map(str::is_empty).unwrap_or(true) {
            let generated = upstream.unwrap_or_else(new_upstream_id);
            self.sessions
                .attach_upstream(
                    &key,
                    lease.account_id(),
                    lease.session().binding_revision,
                    &generated,
                )
                .await?;
            upstream = Some(generated);
        }

        let account_id = lease.account_id().to_string();
        let authorization = self
            .accounts
            .authorization_context_for(&account_id, key.kind, key.region)
            .await?;
        let credential = authorization.credential.ok_or_else(|| {
            GatewayError::new(
                ErrorKind::AuthInvalid,
                format!("account {account_id} has no stored credential"),
            )
        })?;

        self.scheduler.acquired(&account_id);
        Ok(RouteLease {
            key,
            held: HeldLease::Binding(Box::new(lease)),
            account_id,
            credential,
            credential_revision: authorization.credential_revision,
            upstream_session_id: upstream.unwrap_or_default(),
            model: std::sync::Mutex::new(None),
            failure: Mutex::new(None),
        })
    }

    /// Stateless route: the scheduler picks an account for this request and no
    /// binding row is read or written. `excluded` carries failover progress
    /// within one client request.
    async fn open_stateless(
        &self,
        key: SessionKey,
        excluded: &[String],
        model: Option<&str>,
    ) -> Result<RouteLease, GatewayError> {
        let account = self.select_account(&key, excluded, model).await?;
        let slot = self.sessions.acquire_slot(&key, &account).await?;
        let account_id = account.id.clone();
        let authorization = self
            .accounts
            .authorization_context_for(&account_id, key.kind, key.region)
            .await?;
        let credential = authorization.credential.ok_or_else(|| {
            GatewayError::new(
                ErrorKind::AuthInvalid,
                format!("account {account_id} has no stored credential"),
            )
        })?;
        self.scheduler.acquired(&account_id);
        Ok(RouteLease {
            key,
            held: HeldLease::Slot(slot),
            account_id,
            credential,
            credential_revision: authorization.credential_revision,
            upstream_session_id: String::new(),
            model: std::sync::Mutex::new(None),
            failure: Mutex::new(None),
        })
    }

    /// After a provider error: reset the upstream session for the same account,
    /// update auth status for credential failures, or do nothing for transient
    /// failures. Recovery errors are logged by the caller; they never replace
    /// the original provider error.
    pub async fn report_failure(&self, lease: &RouteLease, error: &GatewayError) {
        if let Ok(mut slot) = lease.failure.lock() {
            *slot = Some(LeaseFailure {
                kind: error.kind,
                retry_after: error.retry_after,
            });
        }
        // A slow, unreachable or no-longer-usable upstream must not keep the
        // whole conversation: drop the alias pin so the next turn can hash to a
        // healthy account. Quota and auth rejections are included because the
        // scheduler will not select that account again.
        if matches!(
            error.kind,
            ErrorKind::Timeout
                | ErrorKind::Transport
                | ErrorKind::QuotaExhausted
                | ErrorKind::AccountDisabled
                | ErrorKind::AuthInvalid
                | ErrorKind::AuthExpired
                | ErrorKind::ChannelRestricted
        ) {
            let map_key = format!(
                "{}:{}:{}",
                lease.key.kind.as_str(),
                lease.key.region.as_str(),
                lease.key.client_session_id
            );
            if let Ok(mut map) = self.affinity.lock() {
                map.remove(&map_key);
            }
        }
        match classify_session_failure(error) {
            SessionFailure::UpstreamSessionInvalid => {
                if !matches!(&lease.held, HeldLease::Binding(_)) {
                    tracing::debug!(
                        account = %lease.account_id,
                        "ignoring an upstream-session error on a stateless route"
                    );
                    return;
                }
                let reason = sanitize(&error.message);
                if let Err(recovery) = self.sessions.reset_upstream(&lease.key, &reason).await {
                    tracing::warn!(
                        account = %lease.account_id,
                        error = %recovery.message,
                        "could not reset the upstream session after an invalid-session error"
                    );
                }
            }
            SessionFailure::AccountUnavailable => {
                if let Err(recovery) = self
                    .accounts
                    .mark_auth_failure(&lease.account_id, error)
                    .await
                {
                    tracing::warn!(
                        account = %lease.account_id,
                        error = %recovery.message,
                        "could not persist the auth status after an upstream rejection"
                    );
                }
            }
            SessionFailure::AccountBusy | SessionFailure::Other => {}
        }
    }

    /// Persist the request count/TTL (sticky) and release the permits.
    pub async fn finish(&self, lease: RouteLease) {
        let failure = lease.failure.lock().ok().and_then(|slot| *slot);
        let model = lease.model_hint();
        match failure {
            Some(failure) => self.scheduler.release_with_retry(
                &lease.account_id,
                Some(failure.kind),
                failure.retry_after,
                model.as_deref(),
            ),
            None => self.scheduler.release(&lease.account_id, None),
        }
        match lease.held {
            HeldLease::Binding(binding) => {
                if let Err(error) = binding.finish().await {
                    tracing::warn!(
                        error = %error.message,
                        "could not finish the session lease"
                    );
                }
            }
            HeldLease::Slot(_slot) => {}
        }
    }

    async fn select_account(
        &self,
        key: &SessionKey,
        excluded: &[String],
        model: Option<&str>,
    ) -> Result<crate::accounts::Account, GatewayError> {
        let mut candidates = self.accounts.list_available(key.kind, key.region).await?;
        candidates.retain(|account| !excluded.contains(&account.id));
        self.scheduler
            .select_for(key.kind, key.region, &candidates, model)
            .await
    }
}

/// What keeps the permits alive until [`SessionRouter::finish`].
enum HeldLease {
    /// Sticky route: a persisted binding owns the account and upstream id.
    Binding(Box<SessionLease>),
    /// Stateless route: account permits only, nothing persisted.
    Slot(AccountSlot),
}

/// One account + credential, with permits held.
pub struct RouteLease {
    key: SessionKey,
    held: HeldLease,
    account_id: String,
    credential: Credential,
    credential_revision: Option<i64>,
    upstream_session_id: String,
    /// Upstream model id this request is being sent to. Used so a per-model rate
    /// limit (`Guard-Retry-After-Ms`) parks only that model, not the account.
    model: std::sync::Mutex<Option<String>>,
    /// Last error observed for this lease; consumed by `finish` so the
    /// scheduler sees one outcome per request. The upstream retry hint travels
    /// with it so an account-level rate limit can park the account for the
    /// duration the upstream named.
    failure: Mutex<Option<LeaseFailure>>,
}

/// One request outcome: the error kind plus an optional upstream cooldown hint.
#[derive(Debug, Clone, Copy)]
pub struct LeaseFailure {
    pub kind: ErrorKind,
    pub retry_after: Option<u64>,
}

impl std::fmt::Debug for RouteLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteLease")
            .field("account_id", &self.account_id)
            .field("client_session_id", &self.key.client_session_id)
            .field("upstream_session_id", &self.upstream_session_id)
            .field("credential_revision", &self.credential_revision)
            .finish_non_exhaustive()
    }
}

impl RouteLease {
    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    pub fn upstream_session_id(&self) -> &str {
        &self.upstream_session_id
    }

    pub fn credential(&self) -> &Credential {
        &self.credential
    }

    /// Record the upstream model this attempt targets, so `finish` can park the
    /// cooldown at model granularity.
    pub fn set_model(&self, model: impl Into<String>) {
        if let Ok(mut slot) = self.model.lock() {
            *slot = Some(model.into());
        }
    }

    fn model_hint(&self) -> Option<String> {
        self.model.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn provider_context(&self) -> ProviderContext {
        ProviderContext {
            account_id: Some(self.account_id.clone()),
            credential_revision: self.credential_revision,
            client_session_id: Some(self.key.client_session_id.clone()),
            upstream_session_id: (!self.upstream_session_id.is_empty())
                .then(|| self.upstream_session_id.clone()),
        }
    }
}

fn key_validate(key: &SessionKey) -> Result<(), GatewayError> {
    if key.client_session_id.trim().is_empty() {
        return Err(GatewayError::bad_request("client session id is empty"));
    }
    Ok(())
}

fn new_upstream_id() -> String {
    // 32 lowercase hex, matching the upstream client's chat_id format.
    uuid::Uuid::new_v4().simple().to_string()
}

fn sanitize(message: &str) -> String {
    let text = redact_secrets(message);
    if text.chars().count() <= MAX_REASON_CHARS {
        return text;
    }
    let mut out: String = text.chars().take(MAX_REASON_CHARS).collect();
    out.push('…');
    out
}
