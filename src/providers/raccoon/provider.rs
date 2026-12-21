//! Raccoon provider: identity, catalogue, quota, auth refresh and inference.
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/client.py` and the
//! official Electron client's `app.asar`, captured 2026-12-05. Refresh / IAM /
//! risk-control behaviour cross-checked against
//! `niyouqianma/workbuddy2api-hub` v2.7.3 (MIT), 2026-12-16.
//!
//! The model gateway is OpenAI-shaped, so inference is a projection both ways
//! (see [`super::convert`]). There is no upstream session id and no cancel
//! endpoint, so `native_session`, `agent_task` and `cancellation` stay `false`.
//!
//! ## Credential lifecycle
//!
//! A desktop-login import carries an access/refresh pair. The access token is
//! rotated **in-process** (single-flight per account, CAS-persisted through
//! [`CredentialStore`]) once it enters the refresh window; the refresh token
//! rotates with it, so a lost persist would strand the chain. When a refresh
//! returns a ticket valid for < 5 minutes the IAM session has hit its ~30-day
//! ceiling: the account is marked `session_capped` and the operator is asked to
//! log in again (never a refresh storm).
//!
//! An imported browser JWT has no refresh token; it is used as-is until it
//! expires, and the admin shows "re-import" advice.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use futures_util::stream;
use parking_lot::Mutex;

use crate::accounts::{AuthStatus, Credential};
use crate::config::{ProviderKind, Region, Verification};
use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{ChatRequest, ChatResponse};
use crate::providers::{
    Capabilities, ChatStream, CredentialStore, Provider, ProviderContext, ProviderInfo, StreamItem,
    UpstreamModel,
};
use crate::quota::QuotaSnapshot;

use super::convert;
use super::credential::{RaccoonCredential, SESSION_CAP_WINDOW_SECONDS};
use super::events::{parse_frame, Frame, SseDecoder, StreamTranslator};
use super::http::RaccoonHttp;
use super::models::parse_catalog;
use super::quota::parse_points;

/// A stream that produces no bytes for this long is treated as interrupted.
const STREAM_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Refresh this long before the access token expires (six hours, matching the
/// reference implementation: a 30-day IAM session is refreshed well ahead of
/// use so a mid-conversation expiry is rare).
const REFRESH_SKEW_SECONDS: i64 = 6 * 3600;
/// Cross-process lease lifetime for one refresh call.
const REFRESH_LEASE_SECONDS: i64 = 60;
/// While another process holds the refresh lease, poll for its result.
const REFRESH_WAIT_STEP: Duration = Duration::from_millis(250);
const REFRESH_WAIT_STEPS: usize = 20;

pub struct RaccoonProvider {
    info: ProviderInfo,
    http: Arc<RaccoonHttp>,
    stream_idle: std::time::Duration,
    store: Option<Arc<dyn CredentialStore>>,
    refresh_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Identifies this process in the shared refresh lease.
    refresh_owner: String,
    refresh_wait_steps: usize,
    refresh_wait_step: Duration,
}

impl std::fmt::Debug for RaccoonProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RaccoonProvider")
            .field("id", &self.info.id)
            .field("base", &self.http.base())
            .finish_non_exhaustive()
    }
}

impl RaccoonProvider {
    pub fn new(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
    ) -> Self {
        Self::build(id, region, verification, RaccoonHttp::new(client))
    }

    /// Probe the upstream read-only `user_info` and return the device the
    /// session is actually bound to (`trusted_device.device_id`) plus its
    /// session id. Import uses this so chats later carry the identity the
    /// account was created with instead of a synthesized one (risk 200109).
    /// Read-only: it never binds, relogins or claims.
    pub async fn probe_bound_device(
        &self,
        credential: &RaccoonCredential,
    ) -> Result<(String, String), GatewayError> {
        let value = self.http.visit(credential).await?;
        Ok(super::credential::trusted_device(&value))
    }

    /// Attach the credential store so an expiring pair can rotate in-process.
    pub fn with_credentials_store(mut self, store: Arc<dyn CredentialStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Override the client identity the upstream sees. Operators can bump the
    /// version / UA through provider options without a rebuild when the desktop
    /// app ships a new release (`raccoon.client_version` / `raccoon.user_agent`).
    pub fn with_client_identity(
        mut self,
        version: Option<String>,
        user_agent: Option<String>,
    ) -> Self {
        let mut http = (*self.http).clone();
        if let Some(version) = version {
            http = http.with_client_version(version);
        }
        if let Some(agent) = user_agent {
            http = http.with_user_agent(agent);
        }
        self.http = Arc::new(http);
        self
    }

    /// Tests only: point the model gateway at one local mock server.
    pub fn with_base(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
        base: impl Into<String>,
    ) -> Self {
        Self::build(
            id,
            region,
            verification,
            RaccoonHttp::with_base(client, base),
        )
    }

    fn build(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        http: RaccoonHttp,
    ) -> Self {
        let info = ProviderInfo {
            id: id.into(),
            kind: ProviderKind::Raccoon,
            region,
            display_name: ProviderKind::Raccoon.display_name().to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            verification: verification.into(),
            enabled: true,
        };
        Self {
            info,
            http: Arc::new(http),
            stream_idle: STREAM_IDLE_TIMEOUT,
            store: None,
            refresh_locks: Mutex::new(HashMap::new()),
            refresh_owner: uuid::Uuid::new_v4().to_string(),
            refresh_wait_steps: REFRESH_WAIT_STEPS,
            refresh_wait_step: REFRESH_WAIT_STEP,
        }
    }

    fn credential(&self, credential: &Credential) -> Result<RaccoonCredential, GatewayError> {
        RaccoonCredential::from_credential(credential)
    }

    fn now(&self) -> i64 {
        Utc::now().timestamp()
    }

    fn refresh_lock(&self, account_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.refresh_locks.lock();
        Arc::clone(
            locks
                .entry(account_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Return a usable credential, rotating it first if it is inside the
    /// refresh window. [`Self::credential_for_with`] with `force` is the retry
    /// after an upstream rejected an otherwise unexpired token.
    async fn credential_for(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<RaccoonCredential, GatewayError> {
        self.credential_for_with(context, credential, false).await
    }

    async fn credential_for_with(
        &self,
        context: &ProviderContext,
        credential: &Credential,
        force: bool,
    ) -> Result<RaccoonCredential, GatewayError> {
        let parsed = self.credential(credential)?;
        let now = self.now();
        if !force && !parsed.needs_refresh(now, REFRESH_SKEW_SECONDS) {
            return Ok(parsed);
        }
        let expired = parsed.is_expired(now);
        let (Some(store), Some(account_id)) = (self.store.as_ref(), context.account_id.as_ref())
        else {
            if expired {
                return Err(GatewayError::new(
                    ErrorKind::AuthExpired,
                    "Raccoon credential expired; no credential store is attached to refresh it",
                ));
            }
            return Ok(parsed);
        };
        if parsed.session_capped {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Raccoon IAM session reached its ~30-day ceiling; log in again on the desktop",
            ));
        }
        if !parsed.can_refresh() {
            if expired || force {
                return Err(GatewayError::new(
                    ErrorKind::AuthExpired,
                    "Raccoon credential has no usable refresh token (browser JWT); re-import it",
                ));
            }
            return Ok(parsed);
        }

        let lock = self.refresh_lock(account_id);
        let _guard = lock.lock_owned().await;

        // Another request may have rotated the chain while this one waited.
        let (latest, revision) = match store.load_credential(account_id).await? {
            Some(value) => value,
            None => (credential.clone(), context.credential_revision.unwrap_or(0)),
        };
        let latest = self.credential(&latest)?;
        let now = self.now();
        if !force && !latest.needs_refresh(now, REFRESH_SKEW_SECONDS) {
            return Ok(latest);
        }
        if latest.session_capped {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Raccoon IAM session reached its ~30-day ceiling; log in again on the desktop",
            ));
        }
        if !latest.can_refresh() {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Raccoon credential has no usable refresh token (browser JWT); re-import it",
            ));
        }

        match store
            .acquire_refresh_lease(account_id, &self.refresh_owner, now, REFRESH_LEASE_SECONDS)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return self
                    .wait_for_other_refresh(store.as_ref(), account_id)
                    .await
            }
            Err(error) => return Err(error),
        }

        let rotated = match self.http.refresh(&latest.refresh_token).await {
            Ok(pair) => pair,
            Err(error) => {
                let _ = store
                    .release_refresh_lease(account_id, &self.refresh_owner)
                    .await;
                return Err(error);
            }
        };
        let capped =
            rotated.expires_at > 0 && rotated.expires_at - self.now() < SESSION_CAP_WINDOW_SECONDS;
        let mut refreshed = RaccoonCredential {
            access_token: rotated.access_token.clone(),
            refresh_token: if rotated.refresh_token.trim().is_empty() {
                // The upstream normally echoes the rotated token; keep the old
                // one only when the body says nothing about it.
                latest.refresh_token.clone()
            } else {
                rotated.refresh_token.clone()
            },
            uid: if rotated.uid.trim().is_empty() {
                latest.uid.clone()
            } else {
                rotated.uid.clone()
            },
            expires_at: rotated.expires_at,
            refresh_expires_at: latest.refresh_expires_at,
            session_capped: capped,
            device_id: latest.device_id.clone(),
            session_id: latest.session_id.clone(),
        };
        if refreshed.uid != latest.uid && !latest.uid.is_empty() {
            // A refresh token that resolves to another uid is a corrupted
            // import; never overwrite the stored chain with it.
            refreshed.uid = latest.uid.clone();
            let _ = store
                .release_refresh_lease(account_id, &self.refresh_owner)
                .await;
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Raccoon refresh resolved to a different uid; re-import this account",
            ));
        }
        let secret = Credential::from_value(refreshed.to_json());
        let outcome = store.update_credential(account_id, revision, &secret).await;
        // Release only after the write: a second process must reload the new
        // value, not replay the rotated refresh token.
        let _ = store
            .release_refresh_lease(account_id, &self.refresh_owner)
            .await;
        match outcome {
            Ok(_) => {
                if capped {
                    // Persisted as capped; surface the terminal state so the
                    // admin warns instead of retrying forever.
                    tracing::warn!(
                        account = %account_id,
                        "Raccoon IAM session reached its ceiling; the operator must log in again"
                    );
                }
                Ok(refreshed)
            }
            Err(update_error) => {
                if let Some((stored, _)) = store.load_credential(account_id).await? {
                    let stored = self.credential(&stored)?;
                    if !stored.needs_refresh(self.now(), REFRESH_SKEW_SECONDS) {
                        return Ok(stored);
                    }
                }
                if update_error.kind == ErrorKind::Storage {
                    return Err(update_error);
                }
                Err(GatewayError::new(
                    ErrorKind::AuthExpired,
                    "Raccoon credential refresh was not persisted; log in again on the desktop",
                ))
            }
        }
    }

    /// Another process owns the refresh lease. Poll for its persisted result
    /// instead of sending a second refresh with the same rotating token.
    async fn wait_for_other_refresh(
        &self,
        store: &dyn CredentialStore,
        account_id: &str,
    ) -> Result<RaccoonCredential, GatewayError> {
        for _ in 0..self.refresh_wait_steps {
            tokio::time::sleep(self.refresh_wait_step).await;
            if let Some((stored, _)) = store.load_credential(account_id).await? {
                let stored = self.credential(&stored)?;
                if !stored.needs_refresh(self.now(), REFRESH_SKEW_SECONDS) {
                    return Ok(stored);
                }
            }
        }
        Err(GatewayError::timeout(
            "another PolyGate process is refreshing this Raccoon account; retry shortly",
        ))
    }

    /// Refuse to spend a request on a credential known to be dead.
    fn ensure_usable(&self, credential: &RaccoonCredential) -> Result<(), GatewayError> {
        if credential.session_capped {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Raccoon IAM session reached its ~30-day ceiling; log in again on the desktop",
            ));
        }
        if credential.is_expired(self.now()) && !credential.can_refresh() {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Raccoon credential expired; refresh or re-authorize the account",
            ));
        }
        Ok(())
    }

    async fn open_stream_with(
        &self,
        credential: RaccoonCredential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let body = convert::build_body_with(&request, true, convert::MIN_OUTPUT_TOKENS)?;
        let response = self.http.open_stream(&credential, &body).await?;
        let state = StreamState {
            body: response,
            decoder: SseDecoder::new(),
            translator: StreamTranslator::new(request.model.clone()),
            frames: VecDeque::new(),
            queue: VecDeque::new(),
            done: false,
            eof: false,
            idle: self.stream_idle,
        };
        let events = stream::unfold(state, |mut state| async move {
            state.next().await.map(|item| (item, state))
        });
        Ok(Box::pin(events))
    }
}

#[async_trait]
impl Provider for RaccoonProvider {
    fn info(&self) -> ProviderInfo {
        self.info.clone()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            authentication: true,
            model_discovery: true,
            quota: true,
            chat: true,
            streaming: true,
            tools: true,
            native_session: false,
            agent_task: false,
            cancellation: false,
        }
    }

    /// Read-only probe: the catalogue endpoint answers 401 for a dead token.
    async fn auth_status(&self, credential: &Credential) -> Result<AuthStatus, GatewayError> {
        let credential = self.credential(credential)?;
        match self.http.get_models(&credential).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) if error.kind == ErrorKind::AuthExpired => Ok(AuthStatus::Expired),
            Err(error) if error.kind == ErrorKind::AuthInvalid => Ok(AuthStatus::Invalid),
            Err(error) if error.kind == ErrorKind::RateLimited => Ok(AuthStatus::Restricted),
            Err(error) => Err(error),
        }
    }

    /// Context-aware probe. Unlike [`Provider::auth_status`] this rotates the
    /// pair when it is inside the refresh window, which is what lets a
    /// catalogue refresh (or a scheduled check-in) revive an account whose
    /// access token died while the process was idle.
    ///
    /// Errors never downgrade a healthy account: a transport failure is
    /// reported as an error (the caller keeps the stored status), and only an
    /// actual auth rejection becomes `Expired`.
    async fn auth_status_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<AuthStatus, GatewayError> {
        let current = self.credential_for(context, credential).await?;
        match self.http.get_models(&current).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) if error.kind == ErrorKind::AuthExpired => {
                // The token may have died between checks; one forced rotation.
                let retry = self.credential_for_with(context, credential, true).await?;
                match self.http.get_models(&retry).await {
                    Ok(_) => Ok(AuthStatus::Valid),
                    Err(error) if error.kind == ErrorKind::AuthExpired => Ok(AuthStatus::Expired),
                    Err(error) if error.kind == ErrorKind::RateLimited => {
                        Ok(AuthStatus::Restricted)
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) if error.kind == ErrorKind::RateLimited => Ok(AuthStatus::Restricted),
            Err(error) => Err(error),
        }
    }

    async fn list_models(
        &self,
        credential: &Credential,
    ) -> Result<Vec<UpstreamModel>, GatewayError> {
        let credential = self.credential(credential)?;
        let value = self.http.get_models(&credential).await?;
        parse_catalog(&value)
    }

    /// Plain quota probe (no account context): used by the CLI import path and
    /// anything that only has the credential.
    async fn quota(&self, credential: &Credential) -> Result<QuotaSnapshot, GatewayError> {
        self.quota_with_context(&ProviderContext::default(), credential)
            .await
    }

    async fn quota_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<QuotaSnapshot, GatewayError> {
        let current = self.credential_for(context, credential).await?;
        let value = match self.http.get_balance(&current).await {
            Err(error) if error.kind == ErrorKind::AuthExpired => {
                let retry = self.credential_for_with(context, credential, true).await?;
                self.http.get_balance(&retry).await?
            }
            other => other?,
        };
        let account_id = context.account_id.clone().unwrap_or_default();
        parse_points(&account_id, &value)
    }

    async fn chat(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        self.chat_with_context(&ProviderContext::default(), credential, request)
            .await
    }

    async fn chat_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let current = self.credential_for(context, credential).await?;
        self.ensure_usable(&current)?;
        let body = convert::build_body_with(&request, false, convert::MIN_OUTPUT_TOKENS)?;
        let value = match self.http.post_chat_json(&current, &body).await {
            Err(error) if error.kind == ErrorKind::AuthExpired => {
                // A rejected but unexpired token: one forced rotation.
                let retry = self.credential_for_with(context, credential, true).await?;
                self.http.post_chat_json(&retry, &body).await?
            }
            other => other?,
        };
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        // Guard against the silent model fallback on the non-streaming path too.
        if let Some(echoed) = value.get("model").and_then(serde_json::Value::as_str) {
            if !echoed.eq_ignore_ascii_case(&request.model) {
                return Err(GatewayError::new(
                    ErrorKind::ModelUnavailable,
                    format!(
                        "Raccoon echoed model {echoed:?}; the requested model {:?} is not served by this catalogue",
                        request.model
                    ),
                ));
            }
        }
        convert::parse_response(id, &request.model, &value)
    }

    async fn chat_stream(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        self.chat_stream_with_context(&ProviderContext::default(), credential, request)
            .await
    }

    async fn chat_stream_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let current = self.credential_for(context, credential).await?;
        self.ensure_usable(&current)?;
        match self.open_stream_with(current, request.clone()).await {
            Err(error) if error.kind == ErrorKind::AuthExpired => {
                let retry = self.credential_for_with(context, credential, true).await?;
                self.open_stream_with(retry, request).await
            }
            other => other,
        }
    }
}

struct StreamState {
    body: reqwest::Response,
    decoder: SseDecoder,
    translator: StreamTranslator,
    frames: VecDeque<String>,
    queue: VecDeque<StreamItem>,
    done: bool,
    eof: bool,
    idle: std::time::Duration,
}

impl StreamState {
    async fn next(&mut self) -> Option<StreamItem> {
        if let Some(item) = self.queue.pop_front() {
            return Some(item);
        }
        if self.done {
            return None;
        }
        loop {
            if let Some(frame) = self.frames.pop_front() {
                match parse_frame(&frame) {
                    Ok(Frame::Done) => {
                        self.done = true;
                        return self.translator.finish().map(Ok);
                    }
                    Ok(Frame::Data(value)) => match self.translator.push(&value) {
                        Ok(events) => {
                            self.queue.extend(events.into_iter().map(Ok));
                        }
                        Err(error) => {
                            self.done = true;
                            return Some(Err(error));
                        }
                    },
                    Err(error) => {
                        self.done = true;
                        return Some(Err(error));
                    }
                }
                if let Some(item) = self.queue.pop_front() {
                    return Some(item);
                }
                continue;
            }
            if self.eof {
                self.done = true;
                // The upstream closed without `[DONE]`; report what we saw.
                return self.translator.finish().map(Ok);
            }
            let chunk = match tokio::time::timeout(self.idle, self.body.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => {
                    self.eof = true;
                    if let Ok(frames) = self.decoder.finish() {
                        self.frames.extend(frames);
                    }
                    continue;
                }
                Ok(Err(error)) => {
                    self.done = true;
                    return Some(Err(super::http::classify_transport(error)));
                }
                Err(_) => {
                    self.done = true;
                    return Some(Err(GatewayError::new(
                        ErrorKind::Timeout,
                        "Raccoon stream went idle",
                    )));
                }
            };
            match self.decoder.push(&chunk) {
                Ok(frames) => self.frames.extend(frames),
                Err(error) => {
                    self.done = true;
                    return Some(Err(error));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> RaccoonProvider {
        RaccoonProvider::new(
            "raccoon-cn",
            Region::Cn,
            Verification::Experimental,
            reqwest::Client::new(),
        )
    }

    #[test]
    fn declared_capabilities_match_the_implemented_surface() {
        let caps = provider().capabilities();
        assert!(caps.authentication && caps.model_discovery && caps.quota);
        assert!(caps.chat && caps.streaming && caps.tools);
        assert!(!caps.native_session && !caps.agent_task && !caps.cancellation);
    }

    #[test]
    fn the_provider_reports_its_own_identity() {
        let info = provider().info();
        assert_eq!(info.kind, ProviderKind::Raccoon);
        assert_eq!(info.region, Region::Cn);
    }
}
