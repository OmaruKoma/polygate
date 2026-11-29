//! QwenWork (千问办公) provider: identity, catalogue and inference.
//!
//! Evidence: `docs/QWENWORK_MIGRATION.md`, reverse engineered from the desktop
//! client 2.3.3 on 2026-11-29 and exercised against the live upstream.
//!
//! Two wire dialects share one deployment: frontier models declare
//! `anthropic/messages`, the fast ones `openai/chat-completions`. The declared
//! format of `GET /api/desktop/chat-modes` decides which builder and parser is
//! used; the catalogue is cached in memory for a few minutes per credential.
//!
//! There is no device identity on the wire. Authentication is the OAuth access
//! token; inference uses a short-lived MaaS token minted from it (see
//! [`super::http`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::stream;

use crate::accounts::{AuthStatus, Credential};
use crate::config::{ProviderKind, Region, Verification};
use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{ChatRequest, ChatResponse, StreamEvent};
use crate::providers::{
    Capabilities, ChatStream, Provider, ProviderContext, ProviderInfo, StreamItem, UpstreamModel,
};
use crate::quota::QuotaSnapshot;

use super::anthropic::{self, AnthropicStream};
use super::convert;
use super::credential::QwenworkCredential;
use super::events::{parse_frame, Frame, SseDecoder, StreamTranslator};
use super::http::QwenworkHttp;
use super::models::{parse_catalog, Catalog, Dialect};
use super::quota::parse_balance;

/// A stream that produces no bytes for this long is treated as interrupted.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a credential's wire-format map is trusted before re-reading.
const CATALOG_TTL: Duration = Duration::from_secs(600);

struct CatalogEntry {
    fetched_at: Instant,
    /// Model id → wire format. Ids missing here fall back to OpenAI format.
    dialects: HashMap<String, Dialect>,
}

pub struct QwenworkProvider {
    info: ProviderInfo,
    http: Arc<QwenworkHttp>,
    stream_idle: Duration,
    catalog_ttl: Duration,
    catalogs: Arc<Mutex<HashMap<String, CatalogEntry>>>,
}

impl std::fmt::Debug for QwenworkProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QwenworkProvider")
            .field("id", &self.info.id)
            .finish_non_exhaustive()
    }
}

impl QwenworkProvider {
    pub fn new(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
    ) -> Self {
        Self::build(id, region, verification, QwenworkHttp::new(client))
    }

    /// Tests only: point every origin at one local mock server.
    pub fn with_base(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
        base: impl Into<String>,
    ) -> Self {
        let base = base.into();
        let http = QwenworkHttp::with_bases(client, base.clone(), base.clone(), base);
        Self::build(id, region, verification, http)
    }

    fn build(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        http: QwenworkHttp,
    ) -> Self {
        let info = ProviderInfo {
            id: id.into(),
            kind: ProviderKind::Qwenwork,
            region,
            display_name: ProviderKind::Qwenwork.display_name().to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            verification: verification.into(),
            enabled: true,
        };
        Self {
            info,
            http: Arc::new(http),
            stream_idle: STREAM_IDLE_TIMEOUT,
            catalog_ttl: CATALOG_TTL,
            catalogs: Default::default(),
        }
    }

    fn credential(&self, credential: &Credential) -> Result<QwenworkCredential, GatewayError> {
        QwenworkCredential::from_credential(credential)
    }

    /// Normalize, then refresh the OAuth pair if the access token is expired.
    async fn ready(&self, credential: &Credential) -> Result<QwenworkCredential, GatewayError> {
        let credential = self.credential(credential)?;
        self.http.ensure_fresh(&credential).await
    }

    async fn catalog(&self, credential: &QwenworkCredential) -> Result<Catalog, GatewayError> {
        let value = self.http.catalog(credential).await?;
        let catalog = parse_catalog(&value)?;
        self.remember(&credential.fingerprint(), &catalog.dialects);
        Ok(catalog)
    }

    fn remember(&self, key: &str, dialects: &HashMap<String, Dialect>) {
        if let Ok(mut map) = self.catalogs.lock() {
            map.retain(|_, entry| entry.fetched_at.elapsed() < self.catalog_ttl * 6);
            map.insert(
                key.to_string(),
                CatalogEntry {
                    fetched_at: Instant::now(),
                    dialects: dialects.clone(),
                },
            );
        }
    }

    fn cached_dialect(&self, key: &str, model: &str) -> Option<Dialect> {
        let map = self.catalogs.lock().ok()?;
        let entry = map.get(key)?;
        if entry.fetched_at.elapsed() >= self.catalog_ttl {
            return None;
        }
        entry.dialects.get(model).copied()
    }

    async fn dialect_for(
        &self,
        credential: &QwenworkCredential,
        model: &str,
    ) -> Result<Dialect, GatewayError> {
        let key = credential.fingerprint();
        if let Some(dialect) = self.cached_dialect(&key, model) {
            return Ok(dialect);
        }
        let catalog = self.catalog(credential).await?;
        Ok(catalog
            .dialects
            .get(model)
            .copied()
            .unwrap_or(Dialect::OpenAi))
    }

    fn error_from_probe(error: GatewayError) -> Result<AuthStatus, GatewayError> {
        match error.kind {
            ErrorKind::AuthExpired => Ok(AuthStatus::Expired),
            ErrorKind::AuthInvalid => Ok(AuthStatus::Invalid),
            ErrorKind::RateLimited => Ok(AuthStatus::Restricted),
            _ => Err(error),
        }
    }

    async fn open_stream_with(
        &self,
        credential: QwenworkCredential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let dialect = self.dialect_for(&credential, &request.model).await?;
        let body = match dialect {
            Dialect::Anthropic => anthropic::build_body(&request, true),
            Dialect::OpenAi => convert::build_body(&request, true),
        }?;
        let body = serde_json::to_vec(&body)
            .map_err(|_| GatewayError::internal("QwenWork body serialization failed"))?;
        let response = self.http.open_stream(&credential, dialect, &body).await?;
        let translator = match dialect {
            Dialect::Anthropic => {
                Translator::Anthropic(AnthropicStream::new(request.model.clone()))
            }
            Dialect::OpenAi => Translator::OpenAi(StreamTranslator::new(request.model.clone())),
        };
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
}

#[async_trait]
impl Provider for QwenworkProvider {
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

    /// Read-only probe: `GET /api/v1/userinfo` answers 401 for a dead token.
    async fn auth_status(&self, credential: &Credential) -> Result<AuthStatus, GatewayError> {
        let credential = match self.ready(credential).await {
            Ok(credential) => credential,
            Err(error) => return Self::error_from_probe(error),
        };
        match self.http.userinfo(&credential).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) => Self::error_from_probe(error),
        }
    }

    async fn list_models(
        &self,
        credential: &Credential,
    ) -> Result<Vec<UpstreamModel>, GatewayError> {
        let credential = self.ready(credential).await?;
        let catalog = self.catalog(&credential).await?;
        Ok(catalog.models)
    }

    async fn quota(&self, credential: &Credential) -> Result<QuotaSnapshot, GatewayError> {
        self.quota_with_context(&ProviderContext::default(), credential)
            .await
    }

    async fn quota_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<QuotaSnapshot, GatewayError> {
        let credential = self.ready(credential).await?;
        let value = self.http.balance(&credential).await?;
        let account_id = context.account_id.clone().unwrap_or_default();
        Ok(parse_balance(&account_id, &value))
    }

    async fn chat(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let credential = self.ready(credential).await?;
        let dialect = self.dialect_for(&credential, &request.model).await?;
        let body = match dialect {
            Dialect::Anthropic => anthropic::build_body(&request, false),
            Dialect::OpenAi => convert::build_body(&request, false),
        }?;
        let body = serde_json::to_vec(&body)
            .map_err(|_| GatewayError::internal("QwenWork body serialization failed"))?;
        let value = self.http.post_json(&credential, dialect, &body).await?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        match dialect {
            Dialect::Anthropic => anthropic::parse_response(id, &request.model, &value),
            Dialect::OpenAi => convert::parse_response(id, &request.model, &value),
        }
    }

    async fn chat_stream(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let credential = self.ready(credential).await?;
        self.open_stream_with(credential, request).await
    }
}

enum Translator {
    OpenAi(StreamTranslator),
    Anthropic(AnthropicStream),
}

impl Translator {
    fn push(&mut self, value: &serde_json::Value) -> Vec<StreamEvent> {
        match self {
            Translator::OpenAi(translator) => translator.push(value),
            Translator::Anthropic(translator) => translator.push(value),
        }
    }

    fn finish(&mut self) -> Vec<StreamEvent> {
        match self {
            Translator::OpenAi(translator) => translator.finish(),
            Translator::Anthropic(translator) => translator.finish(),
        }
    }
}

struct StreamState {
    body: Option<reqwest::Response>,
    decoder: SseDecoder,
    translator: Translator,
    frames: std::collections::VecDeque<String>,
    queue: std::collections::VecDeque<StreamItem>,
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
                    Ok(Frame::Done) => return self.finish_events(),
                    Ok(Frame::Data(value)) => {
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
            let Some(body) = self.body.as_mut() else {
                return self.finish_events();
            };
            let chunk = match tokio::time::timeout(self.idle, body.chunk()).await {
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
                        "QwenWork stream went idle",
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

    fn provider() -> QwenworkProvider {
        QwenworkProvider::new(
            "qwenwork-cn",
            Region::Cn,
            Verification::Experimental,
            reqwest::Client::new(),
        )
    }

    #[test]
    fn declared_capabilities_match_the_implemented_surface() {
        let caps = provider().capabilities();
        assert!(caps.authentication && caps.model_discovery);
        assert!(caps.chat && caps.streaming && caps.tools && caps.quota);
        assert!(!caps.native_session && !caps.agent_task && !caps.cancellation);
    }

    #[test]
    fn the_provider_reports_its_own_identity() {
        let info = provider().info();
        assert_eq!(info.kind, ProviderKind::Qwenwork);
        assert_eq!(info.region, Region::Cn);
    }

    #[test]
    fn the_dialect_cache_is_used_while_fresh() {
        let provider = provider();
        let mut dialects = HashMap::new();
        dialects.insert("qwen4-max".to_string(), Dialect::Anthropic);
        provider.remember("fp", &dialects);
        assert_eq!(
            provider.cached_dialect("fp", "qwen4-max"),
            Some(Dialect::Anthropic)
        );
        assert_eq!(provider.cached_dialect("fp", "flash"), None);
    }
}
