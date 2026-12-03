//! JoyCode SSE decoding and stream translation.
//!
//! The upstream emits OpenAI SSE frames (`data: {...}` / `data: [DONE]`); the
//! trailing frames are a `finish_reason` chunk, a usage-only chunk with an
//! empty `choices` array, then `[DONE]`. Tool calls arrive as
//! `delta.tool_calls[]` fragments keyed by `index`.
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
                "JoyCode SSE line exceeded the gateway limit",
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
                "JoyCode returned invalid UTF-8 in its stream",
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
            "JoyCode sent a stream frame that is not JSON",
        )
    })?;
    if let Some(error) = value.get("error") {
        let message = error
            .get("cause")
            .or_else(|| error.get("message"))
            .or_else(|| error.get("msg"))
            .and_then(Value::as_str)
            .unwrap_or("JoyCode stream failed");
        let slice: String = message.chars().take(200).collect();
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            format!("JoyCode stream error: {slice}"),
        ));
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
                format!("joycode-{}", uuid::Uuid::new_v4())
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
    fn the_sse_decoder_flushes_complete_events() {
        let mut decoder = SseDecoder::new();
        let frames = decoder.push(b"data: {\"test\": true}\n\n").expect("push");
        assert_eq!(frames.len(), 1);
        let done = decoder.push(b"data: [DONE]\n\n").expect("done");
        assert_eq!(done, vec!["[DONE]".to_string()]);
        assert!(decoder.finish().expect("finish").is_empty());
    }

    #[test]
    fn tool_fragments_map_to_start_and_args_deltas() {
        let mut translator = StreamTranslator::new("GLM-5.3-agent");
        let events = translator.push(&json!({
            "id": "chatcmpl-1",
            "model": "GLM-5.3",
            "choices": [{
                "delta": {"tool_calls": [{
                    "index": 0, "id": "call_1",
                    "function": {"name": "get_weather", "arguments": "{\"city\":"}
                }]},
                "finish_reason": null
            }]
        }));
        assert!(matches!(events[1], StreamEvent::ToolCallStart { .. }));
        assert!(matches!(events[2], StreamEvent::ToolCallArgsDelta { .. }));

        let events = translator.push(&json!({
            "choices": [{"delta": {}, "finish_reason": "tool_calls"}]
        }));
        assert!(events.is_empty());
        assert_eq!(
            translator.finish(),
            Some(StreamEvent::Finish {
                reason: FinishReason::ToolCalls
            })
        );
        assert!(translator.finish().is_none());
    }

    #[test]
    fn the_usage_only_chunk_emits_a_usage_event() {
        let mut translator = StreamTranslator::new("GLM-5.3-agent");
        let events = translator.push(&json!({
            "choices": [],
            "usage": {"prompt_tokens": 18, "completion_tokens": 12, "total_tokens": 30}
        }));
        assert!(events.iter().any(
            |event| matches!(event, StreamEvent::Usage { usage } if usage.total_tokens == Some(30))
        ));
    }
}
