//! Raccoon SSE decoding, stream translation and error classification.
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/events.py` and
//! `src/provider/raccoon/client.py`, captured 2026-12-05.
//!
//! The protocol is standard OpenAI streaming (`data: {chat.completion.chunk}`,
//! `data: [DONE]`):
//! * body text in `delta.content`, reasoning in `delta.reasoning_content`;
//! * `usage` only appears on the final frame when `stream_options.include_usage`
//!   was requested;
//! * every chunk echoes `model` — the upstream silently falls back to a default
//!   model for unknown ids, so the first echo is checked against the requested
//!   model;
//! * in-stream errors arrive as `{"error":{"code":"…","message":"…"}}` with a
//!   **string** code (`user_model_rate_limited`) or a numeric business code
//!   (`200108` / `200109`).

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{FinishReason, StreamEvent};

use super::convert::parse_usage;

pub const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Account-level risk-control business codes. Their HTTP status is also 429
/// with `"type":"rate_limit_error"` in the body.
///
/// These are **not** a permanent ban: the upstream message states the limit is
/// lifted automatically after a few hours. So they are classified as an
/// account-wide rate limit with a long back-off (the account is parked, never
/// marked as a dead credential), which also matches the reference
/// implementation's behaviour (`note_rate_limit` + exponential cooldown).
const RISK_CONTROL_CODES: &[u32] = &[200108, 200109];
/// Text markers for the same two states (only these exact phrases, so a user
/// echo containing similar words cannot trigger a whole-account park).
const RISK_CONTROL_PHRASES: &[&str] =
    &["存在异常调用", "检测到异常调用", "非官方客户端", "临时限制"];
/// How long a flagged account is parked before it is tried again. The upstream
/// says "几小时后自动解除"; four hours stays under that without hammering a
/// flagged session every few minutes (which is what extends the flag).
pub const RISK_BACKOFF_SECONDS: u64 = 4 * 3600;
/// 429 frequency-limit marker: an account × model minute-scale window.
const RATE_LIMIT_MARKERS: &[&str] = &[
    "user_model_rate_limited",
    "请求频率超限",
    "limiter_request_error",
    "request exceed max time",
];
/// Upstream queue-full marker (`serviceAvailable:false`).
const BUSY_MARKERS: &[&str] = &["serviceavailable\" : false", "serviceavailable\":false"];
const IDENTITY_MARKERS: &[&str] = &[
    "identity could not be verified",
    "invalid token",
    "token expired",
    "token is expired",
    "unauthorized",
    "token authentication failed",
    "authorization_verify_error",
    "invalid_grant",
    "登录态已失效",
    "凭证已失效",
    "请重新登录",
];
const CREDIT_MARKERS: &[&str] = &[
    "insufficient",
    "balance",
    "points",
    "积分",
    "余额",
    "14018",
    "credit exhausted",
    "credits exhausted",
    "point_exhausted",
];

/// Incremental SSE parser for `data:` frames. Bytes may split anywhere,
/// including inside a multi-byte UTF-8 character.
#[derive(Default)]
pub struct SseDecoder {
    line: Vec<u8>,
    data: String,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, GatewayError> {
        self.line.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some(position) = self.line.iter().position(|byte| *byte == b'\n') {
            let raw: Vec<u8> = self.line.drain(..=position).collect();
            if let Some(frame) = self.feed_line(&raw)? {
                frames.push(frame);
            }
        }
        if self.line.len() > MAX_SSE_LINE_BYTES {
            return Err(GatewayError::new(
                ErrorKind::UpstreamServer,
                "Raccoon SSE line exceeded the gateway limit",
            ));
        }
        Ok(frames)
    }

    pub fn finish(&mut self) -> Result<Vec<String>, GatewayError> {
        let mut frames = Vec::new();
        if !self.line.is_empty() {
            let raw = std::mem::take(&mut self.line);
            if let Some(frame) = self.feed_line(&raw)? {
                frames.push(frame);
            }
        }
        if let Some(frame) = self.flush() {
            frames.push(frame);
        }
        Ok(frames)
    }

    fn feed_line(&mut self, raw: &[u8]) -> Result<Option<String>, GatewayError> {
        let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let line = std::str::from_utf8(raw).map_err(|_| {
            GatewayError::new(
                ErrorKind::UpstreamServer,
                "Raccoon returned invalid UTF-8 in its stream",
            )
        })?;
        if line.is_empty() {
            return Ok(self.flush());
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let rest = rest.strip_prefix(' ').unwrap_or(rest);
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(rest);
        }
        Ok(None)
    }

    fn flush(&mut self) -> Option<String> {
        if self.data.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut self.data))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    Data(Value),
    Done,
}

pub fn parse_frame(frame: &str) -> Result<Frame, GatewayError> {
    let frame = frame.trim();
    if frame == "[DONE]" {
        return Ok(Frame::Done);
    }
    let value: Value = serde_json::from_str(frame).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "Raccoon sent a stream frame that is not JSON",
        )
    })?;
    if let Some(error) = value.get("error").filter(|value| value.is_object()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Raccoon stream error");
        let text = error_text(error);
        let mut error = GatewayError::new(
            classify_body(&text),
            format!("Raccoon stream error: {message}"),
        );
        if let Some(backoff) = risk_backoff(&text, None) {
            error = error.retry_after(backoff);
        }
        return Err(error);
    }
    Ok(Frame::Data(value))
}

/// The text used for error classification: the numeric business codes are only
/// recognised as `{"code": N}` key-value pairs, never as bare digits (a user
/// echo or request id could otherwise trip an account-level ban).
fn error_text(error: &Value) -> String {
    match error.get("code").and_then(Value::as_str) {
        Some(code) if code.trim().parse::<u32>().is_ok() => {
            format!(
                "{{\"code\": {}}} {}",
                code.trim(),
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            )
        }
        Some(code) => {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            format!("{code} {message}")
        }
        None => error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

fn business_codes(text: &str) -> HashSet<u32> {
    let mut codes = HashSet::new();
    let mut rest = text;
    while let Some(start) = rest.find("\"code\"") {
        let tail = rest[start + 6..].trim_start();
        let tail = tail.strip_prefix(':').unwrap_or(tail).trim_start();
        let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(code) = digits.parse::<u32>() {
            codes.insert(code);
        }
        rest = &tail[digits.len()..];
    }
    codes
}

fn lower(text: &str) -> String {
    text.to_ascii_lowercase()
}

fn is_risk_control(text: &str, status: Option<u16>) -> bool {
    if RISK_CONTROL_CODES
        .iter()
        .any(|code| business_codes(text).contains(code))
    {
        return true;
    }
    // Text fallback only for the statuses where risk control actually appears.
    if let Some(status) = status {
        if !matches!(status, 200 | 403 | 429) {
            return false;
        }
    }
    RISK_CONTROL_PHRASES
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// The back-off an error should carry when it is a risk-control flag: an
/// account-wide park, never a credential status change.
pub fn risk_backoff(text: &str, status: Option<u16>) -> Option<u64> {
    is_risk_control(&lower(text), status).then_some(RISK_BACKOFF_SECONDS)
}

/// Classify an error payload or status. Risk control must be checked before the
/// 429 branch: it must become an account-wide park, not a model-level cooldown.
/// A flagged session is *temporary* (the upstream lifts it after hours), so it
/// maps to `RateLimited` — the reference implementation treats it the same way
/// (`note_rate_limit`); marking the credential dead would strand a recoverable
/// account behind a manual reset.
pub fn classify_body(text: &str) -> ErrorKind {
    let lowered = lower(text);
    if is_risk_control(&lowered, None) {
        return ErrorKind::RateLimited;
    }
    if IDENTITY_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
    {
        return ErrorKind::AuthExpired;
    }
    if BUSY_MARKERS.iter().any(|marker| lowered.contains(marker)) {
        return ErrorKind::RateLimited;
    }
    if RATE_LIMIT_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
    {
        return ErrorKind::RateLimited;
    }
    if CREDIT_MARKERS.iter().any(|marker| lowered.contains(marker)) {
        return ErrorKind::QuotaExhausted;
    }
    ErrorKind::UpstreamServer
}

pub fn classify_status(status: u16, body: &str) -> ErrorKind {
    let lowered = lower(body);
    if is_risk_control(&lowered, Some(status)) {
        return ErrorKind::RateLimited;
    }
    match status {
        401 => ErrorKind::AuthExpired,
        403 => {
            if IDENTITY_MARKERS
                .iter()
                .any(|marker| lowered.contains(marker))
            {
                ErrorKind::AuthExpired
            } else {
                ErrorKind::BadRequest
            }
        }
        402 => ErrorKind::QuotaExhausted,
        429 => ErrorKind::RateLimited,
        400 | 404 | 422 => ErrorKind::ModelUnavailable,
        502..=504 => ErrorKind::UpstreamServer,
        status if status >= 500 => ErrorKind::UpstreamServer,
        _ => ErrorKind::BadRequest,
    }
}

/// Maps OpenAI-shaped chunks onto [`StreamEvent`]s, checking the first `model`
/// echo against the requested model.
#[derive(Default)]
pub struct StreamTranslator {
    started: bool,
    finished: bool,
    finish: Option<FinishReason>,
    tool_ids: BTreeMap<i64, (String, bool)>,
    response_id: String,
    model: String,
}

impl StreamTranslator {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            ..Self::default()
        }
    }

    pub fn push(&mut self, value: &Value) -> Result<Vec<StreamEvent>, GatewayError> {
        let mut events = Vec::new();
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            if self.response_id.is_empty() {
                self.response_id = id.to_string();
            }
        }
        if !self.started {
            let model = value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| self.model.clone());
            // The upstream silently falls back to a default model for unknown
            // ids; a mismatch on the first frame is a hard protocol violation.
            if !model.eq_ignore_ascii_case(&self.model) {
                return Err(GatewayError::new(
                    ErrorKind::ModelUnavailable,
                    format!(
                        "Raccoon echoed model {model:?}; the requested model {:?} is not served by this catalogue",
                        self.model
                    ),
                ));
            }
            let id = if self.response_id.is_empty() {
                format!("raccoon-{}", uuid::Uuid::new_v4())
            } else {
                self.response_id.clone()
            };
            events.push(StreamEvent::Start {
                id,
                request_id: None,
                model,
            });
            self.started = true;
        }

        if let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        {
            let delta = choice.get("delta").cloned().unwrap_or(Value::Null);
            if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
                if !reasoning.is_empty() {
                    events.push(StreamEvent::ReasoningDelta {
                        text: reasoning.to_string(),
                    });
                }
            }
            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                if !text.is_empty() {
                    events.push(StreamEvent::TextDelta {
                        text: text.to_string(),
                    });
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let index = call.get("index").and_then(Value::as_i64).unwrap_or(0);
                    let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                    let function = call.get("function").cloned().unwrap_or(Value::Null);
                    let name = function
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let arguments = function
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let entry = self
                        .tool_ids
                        .entry(index)
                        .or_insert_with(|| (String::new(), false));
                    if entry.0.is_empty() && !id.is_empty() {
                        entry.0 = id.to_string();
                    }
                    if !entry.1 && !entry.0.is_empty() && !name.is_empty() {
                        entry.1 = true;
                        events.push(StreamEvent::ToolCallStart {
                            id: entry.0.clone(),
                            name: name.to_string(),
                            index: Some(index as u32),
                        });
                    }
                    if !arguments.is_empty() {
                        let id = if entry.0.is_empty() {
                            format!("call_{index}")
                        } else {
                            entry.0.clone()
                        };
                        events.push(StreamEvent::ToolCallArgsDelta {
                            id,
                            delta: arguments.to_string(),
                        });
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                if !reason.trim().is_empty() {
                    self.finish = Some(FinishReason::from_upstream(reason));
                }
            }
        }

        if let Some(usage) = value.get("usage").filter(|value| value.is_object()) {
            events.push(StreamEvent::Usage {
                usage: parse_usage(usage),
            });
        }
        Ok(events)
    }

    /// Terminal event. A stream that never reported a finish reason is
    /// reported as [`FinishReason::Unknown`], never invented as `stop`.
    pub fn finish(&mut self) -> Option<StreamEvent> {
        if self.finished {
            return None;
        }
        self.finished = true;
        Some(StreamEvent::Finish {
            reason: self.finish.clone().unwrap_or(FinishReason::Unknown),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_decoder_reassembles_frames_split_across_chunks() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"data: {\"a\":").expect("push").is_empty());
        let frames = decoder.push(b"1}\n\n").expect("push");
        assert_eq!(frames, vec!["{\"a\":1}".to_string()]);
        assert!(decoder.finish().expect("finish").is_empty());
    }

    #[test]
    fn risk_control_beats_the_429_classification() {
        // A flagged account is parked (RateLimited + long back-off), not marked
        // dead: the upstream lifts the flag automatically after hours.
        assert_eq!(
            classify_status(
                429,
                r#"{"type":"rate_limit_error","code":200109,"message":"检测到异常调用"}"#
            ),
            ErrorKind::RateLimited
        );
        assert_eq!(
            risk_backoff(r#"{"code":200109,"message":"检测到异常调用"}"#, Some(429)),
            Some(RISK_BACKOFF_SECONDS)
        );
        assert_eq!(
            classify_status(429, r#"{"error":{"code":"user_model_rate_limited"}}"#),
            ErrorKind::RateLimited
        );
        assert_eq!(
            classify_status(402, "insufficient points"),
            ErrorKind::QuotaExhausted
        );
        assert_eq!(
            classify_status(404, "not found"),
            ErrorKind::ModelUnavailable
        );
        assert_eq!(classify_status(401, ""), ErrorKind::AuthExpired);
    }

    #[test]
    fn bare_digits_do_not_trigger_a_park() {
        assert_eq!(
            risk_backoff("request id 200109 echoed by the user", Some(400)),
            None
        );
    }

    #[test]
    fn an_in_stream_error_envelope_is_classified() {
        let error = parse_frame(r#"{"error":{"code":200108,"message":"存在异常调用"}}"#)
            .expect_err("error");
        assert_eq!(error.kind, ErrorKind::RateLimited);
    }

    #[test]
    fn the_model_echo_is_validated_on_the_first_frame() {
        let mut translator = StreamTranslator::new("sn-glm-5-3");
        let error = translator
            .push(&json!({"model": "sn-default", "choices": [{"delta": {}}]}))
            .expect_err("mismatch");
        assert_eq!(error.kind, ErrorKind::ModelUnavailable);
        assert!(translator
            .push(&json!({"model": "sn-glm-5-3", "choices": []}))
            .is_ok());
    }

    #[test]
    fn chunks_become_start_text_and_finish_events() {
        let mut translator = StreamTranslator::new("m");
        let events = translator
            .push(&json!({"id": "r1", "model": "m", "choices": [{"delta": {"content": "hi"}}]}))
            .expect("push");
        assert!(matches!(events[0], StreamEvent::Start { .. }));
        assert!(matches!(events[1], StreamEvent::TextDelta { .. }));
        assert_eq!(
            translator.finish(),
            Some(StreamEvent::Finish {
                reason: FinishReason::Unknown
            })
        );
    }
}
