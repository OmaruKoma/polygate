//! JoyCode provider: identity, catalogue, quota and inference.

use std::collections::VecDeque;
use std::sync::Arc;

use async_trait::async_trait;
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
use super::credential::JoycodeCredential;
use super::events::{parse_frame, Frame, SseDecoder, StreamTranslator};
use super::http::JoycodeHttp;
use super::models::{parse_catalog_with, Limits};
use super::quota::parse_user_center;

const STREAM_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

pub struct JoycodeProvider {
    info: ProviderInfo,
    http: Arc<JoycodeHttp>,
    stream_idle: std::time::Duration,
    limits: Limits,
    extra_models: Vec<String>,
}

impl std::fmt::Debug for JoycodeProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoycodeProvider")
            .field("id", &self.info.id)
            .field("base", &self.http.base())
            .finish_non_exhaustive()
    }
}

impl JoycodeProvider {
    pub fn new(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
    ) -> Self {
        Self::build(id, region, verification, JoycodeHttp::new(client))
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
            JoycodeHttp::with_base(client, base),
        )
    }

    fn build(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        http: JoycodeHttp,
    ) -> Self {
        let info = ProviderInfo {
            id: id.into(),
            kind: ProviderKind::Joycode,
            region,
            display_name: ProviderKind::Joycode.display_name().to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            verification: verification.into(),
            enabled: true,
        };
        Self {
            info,
            http: Arc::new(http),
            stream_idle: STREAM_IDLE_TIMEOUT,
            limits: Limits::default(),
            extra_models: Vec::new(),
        }
    }

    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_extra_models(mut self, ids: Vec<String>) -> Self {
        self.extra_models = ids;
        self
    }

    fn credential(&self, credential: &Credential) -> Result<JoycodeCredential, GatewayError> {
        JoycodeCredential::from_credential(credential)
    }

    async fn open_stream_with(
        &self,
        credential: JoycodeCredential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let body = serde_json::to_vec(&convert::build_body(&request, true)?)
            .map_err(|_| GatewayError::internal("JoyCode body serialization failed"))?;
        let response = self.http.open_stream(&credential, &body).await?;
        let state = StreamState {
            body: Some(response),
            decoder: SseDecoder::new(),
            frames: VecDeque::new(),
            queue: VecDeque::new(),
            translator: StreamTranslator::new(request.model.clone()),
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
impl Provider for JoycodeProvider {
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

    async fn auth_status(&self, credential: &Credential) -> Result<AuthStatus, GatewayError> {
        let credential = self.credential(credential)?;
        match self.http.get_model_options(&credential).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) if error.kind == ErrorKind::AuthExpired => Ok(AuthStatus::Expired),
            Err(error) if error.kind == ErrorKind::AuthInvalid => Ok(AuthStatus::Invalid),
            Err(error) if error.kind == ErrorKind::RateLimited => Ok(AuthStatus::Restricted),
            Err(error) => Err(error),
        }
    }

    async fn list_models(
        &self,
        credential: &Credential,
    ) -> Result<Vec<UpstreamModel>, GatewayError> {
        let credential = self.credential(credential)?;
        let value = self.http.get_model_options(&credential).await?;
        parse_catalog_with(&value, self.limits, &self.extra_models)
    }

    async fn quota_with_context(
        &self,
        context: &ProviderContext,
        credential: &Credential,
    ) -> Result<QuotaSnapshot, GatewayError> {
        let credential = self.credential(credential)?;
        let value = self.http.get_newpoint(&credential).await?;
        let account_id = context.account_id.clone().unwrap_or_default();
        Ok(parse_user_center(&account_id, &value))
    }

    async fn chat(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let credential = self.credential(credential)?;
        let body = serde_json::to_vec(&convert::build_body(&request, false)?)
            .map_err(|_| GatewayError::internal("JoyCode body serialization failed"))?;
        let value = self.http.post_chat_json(&credential, &body).await?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        convert::parse_response(id, &request.model, &value)
    }

    async fn chat_stream(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let credential = self.credential(credential)?;
        self.open_stream_with(credential, request).await
    }
}

struct StreamState {
    body: Option<reqwest::Response>,
    decoder: SseDecoder,
    frames: VecDeque<Frame>,
    queue: VecDeque<StreamItem>,
    translator: StreamTranslator,
    done: bool,
    eof: bool,
    idle: std::time::Duration,
}

impl StreamState {
    fn drain(&mut self) {
        let Some(body) = self.body.take() else {
            return;
        };
        tokio::spawn(async move {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), body.bytes()).await;
        });
    }

    /// Queue every event produced by one frame, then hand the caller the next
    /// pending item. The translator emits Start, deltas, tool fragments,
    /// Usage and finally Finish; Usage must reach the logging wrapper so
    /// streamed requests are accounted, and Finish must reach the relay or it
    /// reports "stream ended without a terminal event".
    async fn next(&mut self) -> Option<StreamItem> {
        if let Some(item) = self.queue.pop_front() {
            return Some(item);
        }
        if self.done {
            return None;
        }
        loop {
            if let Some(frame) = self.frames.pop_front() {
                match frame {
                    Frame::Data(value) => {
                        for event in self.translator.push(&value) {
                            self.queue.push_back(Ok(event));
                        }
                    }
                    Frame::Done => {
                        self.done = true;
                        self.drain();
                        if let Some(event) = self.translator.finish() {
                            self.queue.push_back(Ok(event));
                        }
                    }
                }
                if let Some(item) = self.queue.pop_front() {
                    return Some(item);
                }
                if self.done {
                    return None;
                }
                continue;
            }
            if self.eof {
                self.done = true;
                if let Some(event) = self.translator.finish() {
                    self.queue.push_back(Ok(event));
                }
                if let Some(item) = self.queue.pop_front() {
                    return Some(item);
                }
                return None;
            }
            let Some(body) = self.body.as_mut() else {
                self.done = true;
                return None;
            };
            let chunk = match tokio::time::timeout(self.idle, body.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => {
                    self.eof = true;
                    match self.decoder.finish() {
                        Ok(raw_frames) => {
                            for raw in raw_frames {
                                match parse_frame(&raw) {
                                    Ok(frame) => self.frames.push_back(frame),
                                    Err(error) => {
                                        self.done = true;
                                        return Some(Err(error));
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            self.done = true;
                            return Some(Err(error));
                        }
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
                        "JoyCode stream went idle",
                    )));
                }
            };
            match self.decoder.push(&chunk) {
                Ok(raw_frames) => {
                    for raw in raw_frames {
                        match parse_frame(&raw) {
                            Ok(frame) => self.frames.push_back(frame),
                            Err(error) => {
                                self.done = true;
                                return Some(Err(error));
                            }
                        }
                    }
                }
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

    fn provider() -> JoycodeProvider {
        JoycodeProvider::new(
            "joycode-cn",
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
        assert_eq!(info.kind, ProviderKind::Joycode);
        assert_eq!(info.region, Region::Cn);
    }
}
