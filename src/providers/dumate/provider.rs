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
//! and lasts ~18 h; this adapter does **not** re-mint it (that needs the
//! console cookie flow). It reports `AuthExpired` once `expires_at` passes so
//! the operator re-seeds through the admin panel / `import-dumate`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use futures_util::stream;

use crate::accounts::{AuthStatus, Credential};
use crate::config::{ProviderKind, Region, Verification};
use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{ChatRequest, ChatResponse};
use crate::providers::{
    Capabilities, ChatStream, Provider, ProviderContext, ProviderInfo, StreamItem, UpstreamModel,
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
        let value = self.http.chat_json(&credential, &body).await?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        convert::parse_response(id, &request.model, &value)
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
        _context: &ProviderContext,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        self.chat(credential, request).await
    }

    async fn chat_stream_with_context(
        &self,
        _context: &ProviderContext,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        self.chat_stream(credential, request).await
    }
}
