//! DuMate (百度 DuMate / qianfan-desktop) provider.
//!
//! Evidence: reverse engineered 2026-12-05 from qianfan-desktop-app 1.0.100 and
//! exercised against the live cloud gateway with a real bearer. The cloud
//! endpoint `https://dumate-svc.baidu.com/gateway/apis/v1` speaks standard
//! OpenAI chat completions, so this adapter is a faithful projection: text,
//! reasoning, tool calls (real `tool_calls`, unlike Comate), and streaming.
//!
//! Capabilities: authentication (local expiry probe), model discovery (cloud
//! `/models`, 55 entries), chat and streaming. Tools are declared because the
//! wire carries them and they were verified live; vision is read from the
//! catalogue `modalities.input`. The inference host has no balance endpoint, so
//! points are read from the Baidu console with the same cookie that mints the
//! bearer; without that cookie quota stays `unknown`, never 0.
//!
//! Credential lifecycle: the bearer is minted from the console cookie session
//! (`GET /api/dumate/app/token/get`) and lasts ~24 h (measured 2026-12-17). When the operator stored
//! the console cookie, the bearer is **re-minted automatically** shortly before
//! expiry (the cookie itself lives far longer — seen valid to 2028) and persisted
//! with CAS, so the account keeps working without a daily re-seed. Without the
//! cookie it reports `AuthExpired` at expiry for a manual re-import.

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
use super::credential::DumateCredential;
use super::error::classify_transport;
use super::events::{parse_frame, SseDecoder, StreamTranslator};
use super::http::DumateHttp;
use super::models::parse_catalog;
use super::region;

/// A stream that produces no bytes for this long is treated as interrupted.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

pub struct DumateProvider {
    info: ProviderInfo,
    http: Arc<DumateHttp>,
    stream_idle: Duration,
    /// Persists a refreshed bearer. Present once wired at registry build.
    store: Option<Arc<dyn CredentialStore>>,
    /// One in-process refresh lock per account, so concurrent requests do not
    /// each mint a token.
    refresh_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl std::fmt::Debug for DumateProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DumateProvider")
            .field("id", &self.info.id)
            .field("base", &self.http.base())
            .finish_non_exhaustive()
    }
}

impl DumateProvider {
    pub fn new(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
    ) -> Self {
        let info = ProviderInfo {
            id: id.into(),
            kind: ProviderKind::Dumate,
            region,
            display_name: format!(
                "{} ({})",
                ProviderKind::Dumate.display_name(),
                region.as_str().to_uppercase()
            ),
            version: env!("CARGO_PKG_VERSION").to_string(),
            verification: verification.into(),
            enabled: true,
        };
        Self {
            info,
            http: Arc::new(DumateHttp::new(client)),
            stream_idle: STREAM_IDLE_TIMEOUT,
            store: None,
            refresh_locks: Mutex::new(HashMap::new()),
        }
    }

    /// Tests only: point the client at one local mock server.
    pub fn with_base(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
        base: impl Into<String>,
    ) -> Self {
        let mut provider = Self::new(id, region, verification, client.clone());
        provider.http = Arc::new(DumateHttp::with_base(client, base));
        provider
    }

    /// Tests only: point the gateway AND the console (mint/points) at the same
    /// mock server so a refresh can be exercised end to end without a network.
    #[cfg(test)]
    pub fn with_mock(mut self, base: impl Into<String>) -> Self {
        let base = base.into();
        self.http = Arc::new(
            DumateHttp::with_base(reqwest::Client::new(), base.clone()).with_console_base(base),
        );
        self
    }

    pub fn with_credentials_store(mut self, store: Arc<dyn CredentialStore>) -> Self {
        self.store = Some(store);
        self
    }

    fn refresh_lock(&self, account_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.refresh_locks.lock();
        Arc::clone(
            locks
                .entry(account_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Resolve a usable credential, re-minting the bearer from the stored
    /// console cookie when it is close to (or past) expiry. Persisted with CAS
    /// so a concurrent refresh does not clobber a newer revision. Without a
    /// store or a console cookie this is a plain pass-through (an expired bearer
    /// then fails later with an honest `AuthExpired`).
    async fn credential_for(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<DumateCredential, GatewayError> {
        let parsed = self.credential(credential)?;
        let now = self.now();
        if !parsed.needs_refresh(now, region::REFRESH_SKEW_SECONDS) {
            return Ok(parsed);
        }
        let (Some(store), Some(account_id)) = (self.store.as_ref(), context.account_id.as_ref())
        else {
            return Ok(parsed);
        };
        if parsed.console_cookie.is_empty() {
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
        if !latest.needs_refresh(self.now(), region::REFRESH_SKEW_SECONDS) {
            return Ok(latest);
        }
        if latest.console_cookie.is_empty() {
            return Ok(latest);
        }

        let (token, expires_at) = self.http.mint_token(&latest.console_cookie).await?;
        // The console returns the SAME bearer until it actually expires. If the
        // mint did not change the token or extend the expiry, there is nothing
        // new to persist (avoids re-writing the credential every request during
        // the pre-expiry skew window).
        if token == latest.access_token && expires_at == latest.expires_at {
            return Ok(latest);
        }
        let refreshed = DumateCredential {
            access_token: token,
            account_id: latest.account_id.clone(),
            device_id: latest.device_id.clone(),
            console_cookie: latest.console_cookie.clone(),
            expires_at,
            region: latest.region,
        };
        let secret = Credential::from_value(refreshed.to_json());
        match store.update_credential(account_id, revision, &secret).await {
            Ok(_) => Ok(refreshed),
            Err(update_error) => {
                // A concurrent writer won; use the stored value if it is fresh.
                if let Some((stored, _)) = store.load_credential(account_id).await? {
                    let stored = self.credential(&stored)?;
                    if !stored.needs_refresh(self.now(), region::REFRESH_SKEW_SECONDS) {
                        return Ok(stored);
                    }
                }
                if update_error.kind == ErrorKind::Storage {
                    return Err(update_error);
                }
                // Keep the freshly minted bearer for this request even if the
                // write lost the race; it is valid right now.
                Ok(refreshed)
            }
        }
    }

    /// Whether the given region has a DuMate deployment (only CN).
    pub fn region_supported(region: Region) -> bool {
        region::supported(region)
    }

    fn credential(&self, credential: &Credential) -> Result<DumateCredential, GatewayError> {
        DumateCredential::from_credential(credential, self.info.region)
    }

    fn now(&self) -> i64 {
        Utc::now().timestamp()
    }

    /// Refuse to spend a request on a bearer known to be expired.
    fn ensure_usable(&self, credential: &DumateCredential) -> Result<(), GatewayError> {
        if credential.is_expired(self.now()) {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "DuMate bearer expired; re-import it from the desktop client",
            ));
        }
        Ok(())
    }

    async fn chat_with(
        &self,
        credential: DumateCredential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let body = convert::build_body(&request, false)?;
        let body = serde_json::to_vec(&body)
            .map_err(|_| GatewayError::internal("DuMate body serialization failed"))?;
        let (value, real_model) = self
            .http
            .chat_json_with_real_model(&credential, &body)
            .await?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let mut response = convert::parse_response(id, &request.model, &value)?;
        // Keep the routed model observable: an alias like `glm-5` may resolve to
        // a concrete upstream model, and only the header says which.
        response.real_model = real_model;
        Ok(response)
    }

    async fn open_stream_with(
        &self,
        credential: DumateCredential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let body = convert::build_body(&request, true)?;
        let body = serde_json::to_vec(&body)
            .map_err(|_| GatewayError::internal("DuMate body serialization failed"))?;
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
                            "DuMate stream went idle before the response finished",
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
impl Provider for DumateProvider {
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

    /// Read-only probe: `GET /models` answers 401 for a dead bearer.
    async fn auth_status(&self, credential: &Credential) -> Result<AuthStatus, GatewayError> {
        let credential = self.credential(credential)?;
        if credential.is_expired(self.now()) {
            return Ok(AuthStatus::Expired);
        }
        match self.http.models(&credential).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) => Self::error_from_probe(error),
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

    /// Context-aware probe: refresh an expiring bearer from the stored cookie
    /// first so the admin "valid" state reflects a token that will actually work.
    async fn auth_status_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<AuthStatus, GatewayError> {
        let credential = match self.credential_for(context, credential).await {
            Ok(credential) => credential,
            Err(error) if error.kind == ErrorKind::AuthExpired => return Ok(AuthStatus::Expired),
            Err(error) => return Err(error),
        };
        if credential.is_expired(self.now()) {
            return Ok(AuthStatus::Expired);
        }
        match self.http.models(&credential).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) => Self::error_from_probe(error),
        }
    }

    /// The inference gateway has no balance endpoint, but DuMate shares one
    /// Baidu points ledger with Comate, read from the console with the console
    /// cookie. Without a cookie quota stays `Unknown`, never 0.
    async fn quota(&self, credential: &Credential) -> Result<QuotaSnapshot, GatewayError> {
        self.quota_with_context(&ProviderContext::default(), credential)
            .await
    }

    async fn quota_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<QuotaSnapshot, GatewayError> {
        let account_id = context.account_id.clone().unwrap_or_default();
        let credential = self.credential(credential)?;
        if credential.console_cookie.is_empty() {
            return Ok(QuotaSnapshot {
                account_id,
                group_id: None,
                model: None,
                unit: crate::quota::QuotaUnit::Credits,
                total: None,
                remaining: None,
                status: crate::quota::QuotaStatus::Unknown,
                error: Some(
                    "DuMate account has no console cookie; re-import it with the console Cookie header to read points".into(),
                ),
                refreshed_at: chrono::Utc::now(),
                raw: None,
            });
        }
        let value = self.http.quota_overview(&credential.console_cookie).await?;
        super::quota::parse_snapshot(&account_id, &value)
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
        let credential = self.credential_for(context, credential).await?;
        self.ensure_usable(&credential)?;
        self.chat_with(credential, request).await
    }

    async fn chat_stream_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let credential = self.credential_for(context, credential).await?;
        self.ensure_usable(&credential)?;
        self.open_stream_with(credential, request).await
    }
}
