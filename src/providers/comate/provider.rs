//! Comate provider: Ask-mode chat with prompt-projected tools.
//!
//! Every turn starts a fresh conversation + task (Ask carries no session
//! semantics we can reuse) and sends the whole rendered history in `query`.
//! `ANSWER` deltas stream through [`super::tools::ToolCallStreamFilter`]; at end
//! of stream the withheld text is parsed for `tool_calls`. A `FUNCTION_CALL_*`
//! frame means the model picked a built-in tool and fails the turn (the caller
//! cannot execute `run_command`/`list_dir`/`web_search`).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;

use crate::accounts::{AuthStatus, Credential};
use crate::config::{ProviderKind, Region, Verification};
use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{
    ChatMessage, ChatRequest, ChatResponse, ContentBlock, FinishReason, MessageRole, StreamEvent,
    Usage,
};
use crate::providers::{
    Capabilities, ChatStream, Provider, ProviderInfo, StreamItem, UpstreamModel,
};

use super::convert;
use super::credential::ComateCredential;
use super::events::{parse_frame, Frame, SseDecoder};
use super::http::ComateHttp;
use super::models::parse_catalog;
use super::region;
use super::tools::{self, ToolAliases, ToolCallStreamFilter};

/// A stream that produces no bytes for this long is treated as interrupted.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(region::STREAM_IDLE_SECONDS);

pub struct ComateProvider {
    info: ProviderInfo,
    http: Arc<ComateHttp>,
}

impl std::fmt::Debug for ComateProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComateProvider")
            .field("id", &self.info.id)
            .field("host", &self.http.host())
            .finish_non_exhaustive()
    }
}

impl ComateProvider {
    pub fn new(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        client: reqwest::Client,
    ) -> Self {
        Self::build(id, region, verification, ComateHttp::new(client))
    }

    /// Tests only: point the client at one local mock server.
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
            ComateHttp::with_host(client, base),
        )
    }

    pub fn region_supported(region: Region) -> bool {
        region::supported(region)
    }

    fn build(
        id: impl Into<String>,
        region: Region,
        verification: Verification,
        http: ComateHttp,
    ) -> Self {
        let info = ProviderInfo {
            id: id.into(),
            kind: ProviderKind::Comate,
            region,
            display_name: format!(
                "{} ({})",
                ProviderKind::Comate.display_name(),
                region.as_str().to_uppercase()
            ),
            version: env!("CARGO_PKG_VERSION").to_string(),
            verification: verification.into(),
            enabled: true,
        };
        Self {
            info,
            http: Arc::new(http),
        }
    }

    fn credential(&self, credential: &Credential) -> Result<ComateCredential, GatewayError> {
        ComateCredential::from_credential(credential, self.info.region)
    }

    /// Open one Ask turn: conversation → task → execute, returning the SSE body.
    async fn open_turn(
        &self,
        credential: &ComateCredential,
        request: &ChatRequest,
    ) -> Result<(reqwest::Response, ToolAliases), GatewayError> {
        let conversation_id = self
            .http
            .create_conversation(credential, region::ASK_AGENT_ID)
            .await?;
        let task_id = self
            .http
            .create_task(
                credential,
                region::ASK_AGENT_NAME,
                region::ASK_AGENT_ID,
                conversation_id,
            )
            .await?;
        let (body, aliases) = convert::build_execute_body(
            request,
            &request.model,
            conversation_id,
            task_id,
            &credential.license,
        )?;
        let body = serde_json::to_vec(&body)
            .map_err(|_| GatewayError::internal("Comate body serialization failed"))?;
        let response = self.http.open_execute(credential, &body).await?;
        Ok((response, aliases))
    }

    /// Aggregate one non-streaming turn.
    async fn turn_response(
        &self,
        credential: &ComateCredential,
        request: &ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let (mut body, aliases) = self.open_turn(credential, request).await?;
        let mut decoder = SseDecoder::new();
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut usage = None;
        loop {
            let chunk = tokio::time::timeout(STREAM_IDLE_TIMEOUT, body.chunk())
                .await
                .map_err(|_| GatewayError::timeout("Comate stream went idle"))?
                .map_err(|error| super::events::classify_transport(&error))?;
            let Some(bytes) = chunk else { break };
            absorb_frames(
                &decoder.push(&bytes)?,
                &mut text,
                &mut reasoning,
                &mut usage,
                &request.tools.is_empty(),
            )?;
        }
        absorb_frames(
            &decoder.finish()?,
            &mut text,
            &mut reasoning,
            &mut usage,
            &request.tools.is_empty(),
        )?;

        let calls = if request.tools.is_empty() {
            None
        } else {
            tools::extract_tool_calls(&text).map(|calls| {
                calls
                    .into_iter()
                    .map(|call| {
                        let name = aliases.restore(&call.name);
                        crate::protocol::ToolCall::new(call.id, name, call.arguments)
                    })
                    .collect::<Vec<_>>()
            })
        };
        let mut content: Vec<ContentBlock> = Vec::new();
        if !reasoning.is_empty() {
            content.push(ContentBlock::reasoning(reasoning));
        }
        let finish = match calls {
            Some(calls) => {
                let visible = tools::strip_tool_calls(&text);
                if !visible.is_empty() {
                    content.push(ContentBlock::text(visible));
                }
                content.extend(calls.into_iter().map(ContentBlock::ToolCall));
                FinishReason::ToolCalls
            }
            None => {
                content.push(ContentBlock::text(text));
                FinishReason::Stop
            }
        };
        let mut response = ChatResponse::new(
            uuid::Uuid::new_v4().to_string(),
            &request.model,
            ChatMessage::new(MessageRole::Assistant, content),
            finish,
        );
        response.usage = usage;
        Ok(response)
    }
}

fn absorb_frames(
    frames: &[String],
    text: &mut String,
    reasoning: &mut String,
    usage: &mut Option<Usage>,
    tools_declared: &bool,
) -> Result<(), GatewayError> {
    for data in frames {
        match parse_frame(data) {
            Frame::Answer { delta } => text.push_str(&delta),
            Frame::Reasoning { delta } => reasoning.push_str(&delta),
            Frame::Usage(value) => *usage = Some(value),
            Frame::BuiltInTool { name } => {
                let _ = tools_declared;
                return Err(built_in_tool_error(&name));
            }
            Frame::Exception(message) => return Err(exception_error(&message)),
            Frame::Ignore => {}
        }
    }
    Ok(())
}

fn is_built_in_tool_error(error: &GatewayError) -> bool {
    error.kind == ErrorKind::UpstreamServer && error.message.contains("built-in tool")
}

fn built_in_tool_error(name: &str) -> GatewayError {
    GatewayError::new(
        ErrorKind::UpstreamServer,
        format!(
            "Comate picked its built-in tool `{name}` instead of answering; the gateway cannot execute it"
        ),
    )
}

fn exception_error(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorKind::UpstreamServer,
        format!("Comate reported an exception: {message}"),
    )
}

enum Prefetch {
    /// Real content (ANSWER/REASON/USAGE) or end-of-stream: commit.
    Payload {
        body: reqwest::Response,
        bytes: Vec<u8>,
    },
    /// The model picked a built-in tool before emitting anything.
    BuiltIn { name: String },
    /// Upstream exception before any payload.
    Exception(String),
}

/// Read frames until the first payload/terminal marker, returning the raw bytes
/// consumed so the stream can replay them through its own decoder.
async fn prefetch_first_payload(
    mut body: reqwest::Response,
    budget: Duration,
    hold_reasoning: bool,
) -> Result<Prefetch, GatewayError> {
    let mut decoder = SseDecoder::new();
    let mut bytes = Vec::new();
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(Prefetch::Payload { body, bytes });
        }
        let chunk = match tokio::time::timeout(remaining, body.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => return Ok(Prefetch::Payload { body, bytes }),
            Ok(Err(error)) => return Err(super::events::classify_transport(&error)),
            Err(_) => return Ok(Prefetch::Payload { body, bytes }),
        };
        bytes.extend_from_slice(&chunk);
        for data in decoder.push(&chunk)? {
            match parse_frame(&data) {
                // With tools declared the model often thinks first and only
                // then picks a built-in tool. Reasoning alone does not commit
                // the stream: its bytes are replayed when the stream starts, so
                // nothing is lost — only its first byte is delayed.
                Frame::Reasoning { .. } if hold_reasoning => continue,
                Frame::Answer { .. } | Frame::Reasoning { .. } | Frame::Usage(_) => {
                    return Ok(Prefetch::Payload { body, bytes });
                }
                Frame::BuiltInTool { name } => {
                    return Ok(Prefetch::BuiltIn { name });
                }
                Frame::Exception(message) => return Ok(Prefetch::Exception(message)),
                Frame::Ignore => continue,
            }
        }
    }
}

struct StreamState {
    body: Option<reqwest::Response>,
    decoder: SseDecoder,
    filter: ToolCallStreamFilter,
    aliases: ToolAliases,
    tools_declared: bool,
    usage: Option<Usage>,
    queue: VecDeque<StreamItem>,
    frames: VecDeque<String>,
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

    fn finish_stream(&mut self) -> Option<StreamItem> {
        self.done = true;
        self.drain();
        let tail = self.filter.finish();
        if self.tools_declared {
            if let Some(calls) = tools::extract_tool_calls(&tail) {
                for call in calls {
                    self.queue.push_back(Ok(StreamEvent::ToolCallStart {
                        id: call.id.clone(),
                        name: self.aliases.restore(&call.name),
                        index: None,
                    }));
                    self.queue.push_back(Ok(StreamEvent::ToolCallArgsDelta {
                        id: call.id,
                        delta: call.arguments,
                    }));
                }
                if let Some(usage) = self.usage.take() {
                    self.queue.push_back(Ok(StreamEvent::Usage { usage }));
                }
                self.queue.push_back(Ok(StreamEvent::Finish {
                    reason: FinishReason::ToolCalls,
                }));
                return self.queue.pop_front();
            }
        }
        if !tail.is_empty() {
            self.queue
                .push_back(Ok(StreamEvent::TextDelta { text: tail }));
        }
        if let Some(usage) = self.usage.take() {
            self.queue.push_back(Ok(StreamEvent::Usage { usage }));
        }
        self.queue.push_back(Ok(StreamEvent::Finish {
            reason: FinishReason::Stop,
        }));
        self.queue.pop_front()
    }

    fn fail(&mut self, error: GatewayError) -> Option<StreamItem> {
        self.done = true;
        self.drain();
        Some(Err(error))
    }

    async fn next(&mut self) -> Option<StreamItem> {
        if let Some(item) = self.queue.pop_front() {
            return Some(item);
        }
        if self.done {
            return None;
        }
        loop {
            if let Some(data) = self.frames.pop_front() {
                match parse_frame(&data) {
                    Frame::Answer { delta } => {
                        let safe = self.filter.feed(&delta);
                        if !safe.is_empty() {
                            return Some(Ok(StreamEvent::TextDelta { text: safe }));
                        }
                        continue;
                    }
                    Frame::Reasoning { delta } => {
                        return Some(Ok(StreamEvent::ReasoningDelta { text: delta }));
                    }
                    Frame::Usage(value) => {
                        self.usage = Some(value);
                        continue;
                    }
                    Frame::BuiltInTool { name } => {
                        return self.fail(built_in_tool_error(&name));
                    }
                    Frame::Exception(message) => {
                        return self.fail(exception_error(&message));
                    }
                    Frame::Ignore => continue,
                }
            }
            if self.eof {
                return self.finish_stream();
            }
            let chunk =
                match tokio::time::timeout(self.idle, self.body.as_mut().unwrap().chunk()).await {
                    Ok(result) => result,
                    Err(_) => {
                        return self.fail(GatewayError::timeout(
                            "Comate stream went idle before the response finished",
                        ))
                    }
                };
            match chunk {
                Ok(Some(bytes)) => match self.decoder.push(&bytes) {
                    Ok(frames) => self.frames.extend(frames),
                    Err(error) => return self.fail(error),
                },
                Ok(None) => {
                    self.eof = true;
                    if let Ok(frames) = self.decoder.finish() {
                        self.frames.extend(frames);
                    }
                }
                Err(error) => {
                    return self.fail(super::events::classify_transport(&error));
                }
            }
        }
    }
}

#[async_trait]
impl Provider for ComateProvider {
    fn info(&self) -> ProviderInfo {
        self.info.clone()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            authentication: true,
            model_discovery: true,
            quota: false,
            chat: true,
            streaming: true,
            // Prompt-projected: caller tools work through the text protocol.
            tools: true,
            native_session: false,
            agent_task: false,
            cancellation: false,
        }
    }

    /// Read-only probe: the catalogue answers 401 for a dead license.
    async fn auth_status(&self, credential: &Credential) -> Result<AuthStatus, GatewayError> {
        let credential = self.credential(credential)?;
        match self.http.models(&credential).await {
            Ok(_) => Ok(AuthStatus::Valid),
            Err(error) => match error.kind {
                ErrorKind::AuthExpired => Ok(AuthStatus::Expired),
                ErrorKind::AuthInvalid => Ok(AuthStatus::Invalid),
                ErrorKind::RateLimited => Ok(AuthStatus::Restricted),
                _ => Err(error),
            },
        }
    }

    async fn list_models(
        &self,
        credential: &Credential,
    ) -> Result<Vec<UpstreamModel>, GatewayError> {
        let credential = self.credential(credential)?;
        let value = self.http.models(&credential).await?;
        parse_catalog(&value)
    }

    async fn chat(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatResponse, GatewayError> {
        let credential = self.credential(credential)?;
        // A built-in-tool pick is stochastic (measured ~20% on v4.1-flash even
        // after name aliasing). One same-model retry recovers most of it before
        // the alias has to fail over to a different upstream.
        match self.turn_response(&credential, &request).await {
            Err(error) if is_built_in_tool_error(&error) => {
                self.turn_response(&credential, &request).await
            }
            other => other,
        }
    }

    async fn chat_stream(
        &self,
        credential: &Credential,
        request: ChatRequest,
    ) -> Result<ChatStream, GatewayError> {
        let credential = self.credential(credential)?;
        // Prefetch the first payload frame before committing the stream: a
        // built-in-tool pick is stochastic, so one same-model retry (fresh
        // conversation+task) is invisible to the client. Once real content has
        // started, the stream is committed and a later pick fails the turn.
        let mut attempt = 0;
        let (response, aliases, prefix) = loop {
            attempt += 1;
            let (response, aliases) = self.open_turn(&credential, &request).await?;
            match prefetch_first_payload(
                response,
                Duration::from_secs(8),
                !request.tools.is_empty(),
            )
            .await?
            {
                Prefetch::Payload { body, bytes } => break (body, aliases, bytes),
                Prefetch::BuiltIn { name } if attempt < 2 => {
                    let _ = name;
                    continue;
                }
                Prefetch::BuiltIn { name } => {
                    return Err(built_in_tool_error(&name));
                }
                Prefetch::Exception(message) => {
                    return Err(exception_error(&message));
                }
            }
        };
        let mut decoder = SseDecoder::new();
        let mut frames = VecDeque::new();
        if !prefix.is_empty() {
            frames.extend(decoder.push(&prefix)?);
        }
        let mut state = StreamState {
            aliases,
            body: Some(response),
            decoder,
            filter: ToolCallStreamFilter::new(),
            tools_declared: !request.tools.is_empty(),
            usage: None,
            queue: VecDeque::new(),
            frames,
            done: false,
            eof: false,
            idle: STREAM_IDLE_TIMEOUT,
        };
        state.queue.push_back(Ok(StreamEvent::Start {
            id: uuid::Uuid::new_v4().to_string(),
            request_id: None,
            model: request.model,
        }));
        let events = stream::unfold(state, |mut state| async move {
            state.next().await.map(|item| (item, state))
        });
        Ok(Box::pin(events))
    }
}
