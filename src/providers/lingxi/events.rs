//! Lingxi OpenAI-format SSE decoding and stream translation.
//!
//! Lingxi emits plain OpenAI SSE frames (`data: {...}` / `data: [DONE]`). The
//! final frame may carry `usage` (including `reasoning_tokens`). Reasoning and
//! content arrive as separate `delta` fields and are mapped onto distinct
//! `StreamEvent`s.
//!
//! This module is pure: no HTTP, no tokio, no provider state.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{FinishReason, StreamEvent};

use super::convert::parse_usage;

pub const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;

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
                "Lingxi SSE line exceeded the gateway limit",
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
                "Lingxi returned invalid UTF-8 in its stream",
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
            "Lingxi sent a stream frame that is not JSON",
        )
    })?;
    if let Some(error) = value.get("error") {
        if error.is_object() {
            return Err(super::error::classify_error_envelope(&value));
        }
        let message = error.as_str().unwrap_or("Lingxi stream error");
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("Lingxi stream error: {message}"),
        ));
    }
    // A business-code envelope with no `error` key: `{"code":3004,"message":...}`.
    if let Some(code) = super::error::business_code(&value).filter(|code| *code != 0) {
        let envelope = serde_json::json!({
            "code": code,
            "message": value.get("message").and_then(Value::as_str).unwrap_or_default(),
        });
        return Err(super::error::classify_error_envelope(&envelope));
    }
    Ok(Frame::Data(value))
}

/// Maps OpenAI-shaped chunks onto [`StreamEvent`]s.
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

    pub fn push(&mut self, value: &Value) -> Vec<StreamEvent> {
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
            let id = if self.response_id.is_empty() {
                format!("lingxi-{}", uuid::Uuid::new_v4())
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

        let choice = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first());
        if let Some(choice) = choice {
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
        events
    }

    /// Terminal events. A stream that never reported a finish reason is
    /// reported as [`FinishReason::Unknown`], never invented as `stop`.
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        vec![StreamEvent::Finish {
            reason: self.finish.clone().unwrap_or(FinishReason::Unknown),
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn data_and_done_frames_are_parsed() {
        assert_eq!(parse_frame("[DONE]").unwrap(), Frame::Done);
        match parse_frame(r#"{"id":"x"}"#).unwrap() {
            Frame::Data(value) => assert_eq!(value["id"], "x"),
            Frame::Done => panic!("expected data"),
        }
    }

    #[test]
    fn an_error_frame_is_classified() {
        let error = parse_frame(r#"{"code":3004,"message":"token 无效"}"#);
        assert!(error.is_err());
        assert_eq!(error.unwrap_err().kind, ErrorKind::AuthExpired);
    }

    #[test]
    fn the_translator_emits_start_deltas_and_finish() {
        let mut translator = StreamTranslator::new("ydy-glm-5.4");
        let mut events =
            translator.push(&json!({"id":"c1","model":"m","choices":[{"delta":{"content":"hi"}}]}));
        assert!(matches!(events.remove(0), StreamEvent::Start { .. }));
        assert_eq!(
            events.remove(0),
            StreamEvent::TextDelta { text: "hi".into() }
        );

        let events = translator.push(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]}));
        assert!(events.is_empty());
        let events = translator.finish();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            StreamEvent::Finish {
                reason: FinishReason::Stop
            }
        ));
    }
}
