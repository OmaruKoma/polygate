//! Lingxi (灵犀AI助手) provider: identity, catalogue, inference and quota.
//!
//! Evidence: protocol fact-sheet measured 2026-12-05 against
//! `https://ai.soho.komect.com`. Lingxi's inference wire is plain OpenAI chat
//! completions; inference and the account family are both on one host.
//!
//! The credential is an access/refresh chain minted by the desktop client's
//! SSO login. It is **single-chain**: every refresh rotates both tokens and
//! invalidates the old pair at once, so a refresh must be persisted atomically
//! (CAS) and guarded by a cross-process lease — see [`LingxiProvider::refresh`].
//! A SMS-login seed carries no model channel and answers
//! `model_not_supported` to every chat; operators must seed only from a
//! desktop-client instance that can converse.
//!
//! Capabilities: authentication (refresh + expiry probe), model discovery,
//! quota (`compute_credit`), chat and streaming. Tools are declared for the
//! OpenAI wire but not verified against a live model, so they are reported as
//! unverified; vision is read from the catalogue.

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
use super::credential::LingxiCredential;
use super::error::classify_transport;
use super::events::{parse_frame, SseDecoder, StreamTranslator};
use super::http::{LingxiHttp, RefreshedPair};
use super::models::parse_catalog;
use super::quota::parse_balance;
use super::region;

/// A stream that produces no bytes for this long is treated as interrupted.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Refresh this long before the access token expires.
const REFRESH_SKEW_SECONDS: i64 = 600;
/// Cross-process lease lifetime for one refresh call.
const REFRESH_LEASE_SECONDS: i64 = 60;
/// While another process holds the refresh lease, poll for its result.
const REFRESH_WAIT_STEP: Duration = Duration::from_millis(250);
const REFRESH_WAIT_STEPS: usize = 20;

pub struct LingxiProvider {
    info: ProviderInfo,
    http: Arc<LingxiHttp>,
    stream_idle: Duration,
    store: Option<Arc<dyn CredentialStore>>,
    refresh_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Identifies this process in the shared refresh lease.
    refresh_owner: String,
    refresh_wait_steps: usize,
    refresh_wait_step: Duration,
}

impl std::fmt::Debug for LingxiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LingxiProvider")
            .field("id", &self.info.id)
            .field("base", &self.http.base())
            .finish_non_exhaustive()
    }
}

impl LingxiProvider {
    pub fn new(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
    ) -> Self {
        let info = ProviderInfo {
            id: id.into(),
            kind: ProviderKind::Lingxi,
            region,
            display_name: format!(
                "{} ({})",
                ProviderKind::Lingxi.display_name(),
                region.as_str().to_uppercase()
            ),
            version: env!("CARGO_PKG_VERSION").to_string(),
            verification: verification.into(),
            enabled: true,
        };
        Self {
            info,
            http: Arc::new(LingxiHttp::new(client)),
            stream_idle: STREAM_IDLE_TIMEOUT,
            store: None,
            refresh_locks: Mutex::new(HashMap::new()),
            refresh_owner: uuid::Uuid::new_v4().to_string(),
            refresh_wait_steps: REFRESH_WAIT_STEPS,
            refresh_wait_step: REFRESH_WAIT_STEP,
        }
    }

    /// Tests only: point every endpoint at one local mock server.
    pub fn with_base(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
        base: impl Into<String>,
    ) -> Self {
        let mut provider = Self::new(id, region, verification, client.clone());
        provider.http = Arc::new(LingxiHttp::with_base(client, base));
        provider
    }

    /// Tests only: shorten the wait for another process's refresh.
    #[cfg(test)]
    pub fn with_refresh_wait(mut self, steps: usize, step: Duration) -> Self {
        self.refresh_wait_steps = steps;
        self.refresh_wait_step = step;
        self
    }

    pub fn with_credentials_store(mut self, store: Arc<dyn CredentialStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Whether the given region has a Lingxi deployment (only CN).
    pub fn region_supported(region: Region) -> bool {
        region::supported(region)
    }

    fn credential(&self, credential: &Credential) -> Result<LingxiCredential, GatewayError> {
        LingxiCredential::from_credential(credential, self.info.region)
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

    /// Refresh an expiring credential once per account and persist it with CAS.
    ///
    /// Without an account id the refresh cannot be persisted, so an expiring
    /// credential is used as-is and an expired one is reported honestly.
    async fn credential_for(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<LingxiCredential, GatewayError> {
        self.credential_for_with(context, credential, false).await
    }

    /// `force` refreshes even when the access token looks valid; it is used for
    /// a single retry after the upstream rejected an otherwise unexpired token.
    async fn credential_for_with(
        &self,
        context: &ProviderContext,
        credential: &Credential,
        force: bool,
    ) -> Result<LingxiCredential, GatewayError> {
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
                    "Lingxi credential expired; no credential store is available to persist a refresh",
                ));
            }
            return Ok(parsed);
        };
        if !parsed.can_refresh(now) {
            if expired {
                return Err(GatewayError::new(
                    ErrorKind::AuthExpired,
                    "Lingxi credential expired and has no usable refresh token",
                ));
            }
            return Ok(parsed);
        }

        let lock = self.refresh_lock(account_id);
        let _guard = lock.lock_owned().await;

        // Another request may have refreshed while this one waited.
        let (latest, revision) = match store.load_credential(account_id).await? {
            Some(value) => value,
            None => (credential.clone(), context.credential_revision.unwrap_or(0)),
        };
        let latest = self.credential(&latest)?;
        let now = self.now();
        if !force && !latest.needs_refresh(now, REFRESH_SKEW_SECONDS) {
            return Ok(latest);
        }
        if !latest.can_refresh(now) {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Lingxi credential expired and has no usable refresh token",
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

        let refreshed: LingxiCredential = match self.http.refresh(&latest.refresh_token).await {
            Ok(pair) => self.pair_to_credential(pair, &latest),
            Err(error) => {
                let _ = store
                    .release_refresh_lease(account_id, &self.refresh_owner)
                    .await;
                return Err(error);
            }
        };
        let secret = Credential::from_value(refreshed.to_json());
        let outcome = store.update_credential(account_id, revision, &secret).await;
        // Release only after the write: a second process must reload the new
        // value, not replay the rotated refresh token.
        let _ = store
            .release_refresh_lease(account_id, &self.refresh_owner)
            .await;
        match outcome {
            Ok(_) => Ok(refreshed),
            Err(update_error) => {
                // A concurrent writer won. If it stored a fresh credential use
                // that; never refresh twice, the refresh token may have rotated.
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
                    "Lingxi credential refresh was not persisted; authorize the account again",
                ))
            }
        }
    }

    fn pair_to_credential(
        &self,
        pair: RefreshedPair,
        previous: &LingxiCredential,
    ) -> LingxiCredential {
        LingxiCredential {
            access_token: pair.access_token,
            refresh_token: pair.refresh_token,
            access_expires_at: pair.access_expires_at,
            refresh_expires_at: pair.refresh_expires_at,
            account: previous.account.clone(),
            gw_base: previous.gw_base.clone(),
            region: previous.region,
        }
    }

    /// Another process owns the refresh lease. Poll for its persisted result
    /// instead of sending a second refresh with the same rotating token.
    async fn wait_for_other_refresh(
        &self,
        store: &dyn CredentialStore,
        account_id: &str,
    ) -> Result<LingxiCredential, GatewayError> {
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
            "another PolyGate process is refreshing this Lingxi account; retry shortly",
        ))
    }

    /// Refuse to spend a request on a credential known to be dead.
    fn ensure_usable(&self, credential: &LingxiCredential) -> Result<(), GatewayError> {
        if credential.is_expired(self.now()) {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Lingxi credential expired; refresh or re-authorize the account",
            ));
        }
        Ok(())
    }

    async fn open_stream_with(
        &self,
        credential: LingxiCredential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let body = convert::build_body(&request, true)?;
        let body = serde_json::to_vec(&body)
            .map_err(|_| GatewayError::internal("Lingxi body serialization failed"))?;
        let response = self.http.open_stream(&credential, &body).await?;
        let translator = StreamTranslator::new(request.model.clone());
        let state = StreamState {
            body: Some(response),
            decoder: SseDecoder::new(),
            translator,
            frames: Default::default(),
            queue: Default::default(),
            done: false,
            eof: false,
            idle: self.stream_idle,
        };
        let events = stream::unfold(state, |mut state| async move {
            state.next().await.map(|item| (item, state))
        });
        Ok(Box::pin(events))
    }

    async fn chat_with(
        &self,
        credential: LingxiCredential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let body = convert::build_body(&request, false)?;
        let body = serde_json::to_vec(&body)
            .map_err(|_| GatewayError::internal("Lingxi body serialization failed"))?;
        let value = self.http.chat_json(&credential, &body).await?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        convert::parse_response(id, &request.model, &value)
    }

    fn error_from_probe(error: GatewayError) -> Result<AuthStatus, GatewayError> {
        match error.kind {
            ErrorKind::AuthExpired => Ok(AuthStatus::Expired),
            ErrorKind::AuthInvalid => Ok(AuthStatus::Invalid),
            ErrorKind::RateLimited => Ok(AuthStatus::Restricted),
            _ => Err(error),
        }
    }
}

struct StreamState {
    body: Option<reqwest::Response>,
    decoder: SseDecoder,
    translator: StreamTranslator,
    frames: VecDeque<String>,
    queue: VecDeque<StreamItem>,
    done: bool,
    eof: bool,
    idle: Duration,
}

impl StreamState {
    /// Consume whatever is left of the response in the background so hyper can
    /// return the connection to the pool.
    fn drain(&mut self) {
        let Some(body) = self.body.take() else {
            return;
        };
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), body.bytes()).await;
        });
    }

    fn finish_events(&mut self) -> Option<StreamItem> {
        self.done = true;
        self.drain();
        self.queue
            .extend(self.translator.finish().into_iter().map(Ok));
        self.queue.pop_front()
    }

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
                    Ok(super::events::Frame::Done) => return self.finish_events(),
                    Ok(super::events::Frame::Data(value)) => {
                        self.queue
                            .extend(self.translator.push(&value).into_iter().map(Ok));
                        if let Some(item) = self.queue.pop_front() {
                            return Some(item);
                        }
                        continue;
                    }
                    Err(error) => {
                        self.done = true;
                        return Some(Err(error));
                    }
                }
            }
            if self.eof {
                return self.finish_events();
            }
            let chunk =
                match tokio::time::timeout(self.idle, self.body.as_mut().unwrap().chunk()).await {
                    Ok(result) => result,
                    Err(_) => {
                        self.done = true;
                        return Some(Err(GatewayError::timeout(
                            "Lingxi stream went idle before the response finished",
                        )));
                    }
                };
            match chunk {
                Ok(Some(bytes)) => match self.decoder.push(&bytes) {
                    Ok(frames) => self.frames.extend(frames),
                    Err(error) => {
                        self.done = true;
                        return Some(Err(error));
                    }
                },
                Ok(None) => {
                    self.eof = true;
                    if let Ok(frames) = self.decoder.finish() {
                        self.frames.extend(frames);
                    }
                }
                Err(error) => {
                    self.done = true;
                    return Some(Err(classify_transport(&error)));
                }
            }
        }
    }
}

#[async_trait]
impl Provider for LingxiProvider {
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

    /// Read-only probe: `getUserInfo` answers a 3xxx business code for a dead
    /// token. Local expiry is checked first so an expired token never makes a
    /// pointless upstream call.
    async fn auth_status(&self, credential: &Credential) -> Result<AuthStatus, GatewayError> {
        let credential = self.credential(credential)?;
        if credential.is_expired(self.now()) {
            return Ok(AuthStatus::Expired);
        }
        match self.http.userinfo(&credential).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) => Self::error_from_probe(error),
        }
    }

    /// Refresh an expiring credential when an account id is available, then
    /// report the resulting state.
    async fn auth_status_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<AuthStatus, GatewayError> {
        match self.credential_for(context, credential).await {
            Ok(credential) if credential.is_expired(self.now()) => Ok(AuthStatus::Expired),
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) => match error.kind {
                ErrorKind::AuthExpired => Ok(AuthStatus::Expired),
                ErrorKind::AuthInvalid => Ok(AuthStatus::Invalid),
                ErrorKind::ChannelRestricted => Ok(AuthStatus::Restricted),
                _ => Err(error),
            },
        }
    }

    async fn list_models(
        &self,
        credential: &Credential,
    ) -> Result<Vec<UpstreamModel>, GatewayError> {
        let credential = self.credential(credential)?;
        self.ensure_usable(&credential)?;
        let value = self.http.models(&credential).await?;
        parse_catalog(&value)
    }

    async fn quota(&self, credential: &Credential) -> Result<QuotaSnapshot, GatewayError> {
        let credential = self.credential(credential)?;
        self.ensure_usable(&credential)?;
        let value = self.http.balance(&credential).await?;
        let account_id = "unknown".to_string();
        Ok(parse_balance(&account_id, &value))
    }

    async fn quota_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<QuotaSnapshot, GatewayError> {
        let current = self.credential_for(context, credential).await?;
        match self.http.balance(&current).await {
            Err(error) if error.kind == ErrorKind::AuthExpired => {
                let retry = self.credential_for_with(context, credential, true).await?;
                let value = self.http.balance(&retry).await?;
                let account_id = context.account_id.clone().unwrap_or_default();
                Ok(parse_balance(&account_id, &value))
            }
            other => {
                let value = other?;
                let account_id = context.account_id.clone().unwrap_or_default();
                Ok(parse_balance(&account_id, &value))
            }
        }
    }

    async fn chat(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let credential = self.credential(credential)?;
        self.ensure_usable(&credential)?;
        self.chat_with(credential, request).await
    }

    async fn chat_stream(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let credential = self.credential(credential)?;
        self.ensure_usable(&credential)?;
        self.open_stream_with(credential, request).await
    }

    async fn chat_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let current = self.credential_for(context, credential).await?;
        match self.chat_with(current, request.clone()).await {
            Err(error) if error.kind == ErrorKind::AuthExpired => {
                // One forced refresh, only after the previous attempt failed
                // before returning content. A second failure is final.
                let retry = self.credential_for_with(context, credential, true).await?;
                self.chat_with(retry, request).await
            }
            other => other,
        }
    }

    async fn chat_stream_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let current = self.credential_for(context, credential).await?;
        match self.open_stream_with(current, request.clone()).await {
            Err(error) if error.kind == ErrorKind::AuthExpired => {
                let retry = self.credential_for_with(context, credential, true).await?;
                self.open_stream_with(retry, request).await
            }
            other => other,
        }
    }
}
