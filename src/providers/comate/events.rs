//! Comate autowork SSE decoding.
//!
//! Frame shape (measured 2026-12-06/07):
//!
//! ```text
//! data: {"content":{"type":"ANSWER","detail":{"delta":"…"}}}
//! data: {"content":{"type":"ANSWER","detail":{"reasoningDelta":"…"}}}
//! data: {"content":{"type":"TOKEN_USAGE","detail":{"usage":{"inputTokens":…,"outputTokens":…}}}}
//! data: {"content":{"type":"EXCEPTION","detail":{"exceptionMsg":"…"}}}
//! data: {"content":{"type":"FUNCTION_CALL_START","detail":{"toolUse":[{"id","name","input"}]}}}
//! ```
//!
//! Ask turns answer in `ANSWER` text; a `FUNCTION_CALL_*` family frame means
//! the model picked one of Comate's built-in tools (`run_command`, `list_dir`,
//! `web_search`) — the caller cannot execute those, so the turn is failed
//! instead of relayed.
//!
//! This module is pure: no HTTP, no tokio.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::protocol::Usage;

pub const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;

/// One decoded frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Answer {
        delta: String,
    },
    Reasoning {
        delta: String,
    },
    Usage(Usage),
    /// The model chose a built-in tool; `name` is that tool.
    BuiltInTool {
        name: String,
    },
    /// Upstream-reported failure (`EXCEPTION` frame).
    Exception(String),
    /// Frames this adapter ignores (TITLE, NOTIFICATION…).
    Ignore,
}

/// Incremental `data:` line decoder. Bytes may split anywhere, including inside
/// a multi-byte UTF-8 character.
#[derive(Default)]
pub struct SseDecoder {
    line: Vec<u8>,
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
            if let Some(frame) = frame_from_line(&raw) {
                frames.push(frame);
            }
        }
        if self.line.len() > MAX_SSE_LINE_BYTES {
            return Err(GatewayError::new(
                ErrorKind::UpstreamServer,
                "Comate SSE line exceeded the gateway limit",
            ));
        }
        Ok(frames)
    }

    pub fn finish(&mut self) -> Result<Vec<String>, GatewayError> {
        let mut frames = Vec::new();
        if !self.line.is_empty() {
            let raw = std::mem::take(&mut self.line);
            if let Some(frame) = frame_from_line(&raw) {
                frames.push(frame);
            }
        }
        Ok(frames)
    }
}

fn frame_from_line(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let text = text.trim();
    let data = text.strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    Some(data.to_string())
}

/// Classify one SSE data payload.
pub fn parse_frame(data: &str) -> Frame {
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return Frame::Ignore;
    };
    let Some(content) = value.get("content") else {
        return Frame::Ignore;
    };
    let Some(kind) = content.get("type").and_then(Value::as_str) else {
        return Frame::Ignore;
    };
    match kind {
        "ANSWER" => {
            if let Some(delta) = content
                .pointer("/detail/delta")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                return Frame::Answer {
                    delta: delta.to_string(),
                };
            }
            if let Some(delta) = content
                .pointer("/detail/reasoningDelta")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                return Frame::Reasoning {
                    delta: delta.to_string(),
                };
            }
            Frame::Ignore
        }
        "TOKEN_USAGE" => {
            let usage = content.get("detail").and_then(|detail| {
                let raw = detail.get("usage")?;
                let input = raw
                    .get("inputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                let output = raw
                    .get("outputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                let cached = raw.get("cachedInputTokens").and_then(Value::as_u64);
                Some(Usage {
                    input_tokens: input,
                    output_tokens: output,
                    cached_input_tokens: cached.filter(|value| *value > 0),
                    ..Usage::default()
                })
            });
            usage.map(Frame::Usage).unwrap_or(Frame::Ignore)
        }
        kind if kind.starts_with("FUNCTION_CALL") || kind == "TOOL" => {
            let name = content
                .pointer("/detail/toolUse/0/name")
                .and_then(Value::as_str)
                .unwrap_or("built-in tool")
                .to_string();
            Frame::BuiltInTool { name }
        }
        "EXCEPTION" => {
            let message = content
                .pointer("/detail/exceptionMsg")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or("Comate reported an upstream exception")
                .to_string();
            Frame::Exception(message)
        }
        _ => Frame::Ignore,
    }
}

/// Classify a non-streaming JSON envelope / HTTP error body.
pub fn classify_envelope(status: u16, body: &str) -> GatewayError {
    let value: Option<Value> = serde_json::from_str(body).ok();
    let code = value
        .as_ref()
        .and_then(|v| v.get("code").or_else(|| v.get("status")))
        .and_then(|code| {
            code.as_i64()
                .or_else(|| code.as_str().and_then(|text| text.trim().parse().ok()))
        });
    let message = value
        .as_ref()
        .and_then(|v| v.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    match (status, code) {
        (401 | 403, _) => GatewayError::new(
            ErrorKind::AuthExpired,
            format!("Comate rejected the license; import a fresh one (HTTP {status})"),
        ),
        (429, _) => GatewayError::new(ErrorKind::RateLimited, "Comate rate limited"),
        (_, Some(401 | 403)) => GatewayError::new(
            ErrorKind::AuthExpired,
            "Comate rejected the license; import a fresh one",
        ),
        (_, Some(429)) => GatewayError::new(ErrorKind::RateLimited, "Comate rate limited"),
        (status, _) if status >= 500 => GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("Comate upstream error {status}"),
        ),
        _ => {
            let detail = message.trim();
            let text = if detail.is_empty() {
                format!("Comate rejected the request (HTTP {status})")
            } else {
                format!("Comate rejected the request: {detail}")
            };
            GatewayError::new(ErrorKind::BadRequest, text)
        }
    }
}

pub fn classify_transport(error: &reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        return GatewayError::new(ErrorKind::Timeout, "Comate request timed out");
    }
    GatewayError::new(ErrorKind::Transport, "Comate transport failure")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_and_reasoning_deltas_are_split() {
        let frame = parse_frame(r#"{"content":{"type":"ANSWER","detail":{"delta":"hello"}}}"#);
        assert_eq!(
            frame,
            Frame::Answer {
                delta: "hello".into()
            }
        );
        let frame =
            parse_frame(r#"{"content":{"type":"ANSWER","detail":{"reasoningDelta":"hmm"}}}"#);
        assert_eq!(
            frame,
            Frame::Reasoning {
                delta: "hmm".into()
            }
        );
    }

    #[test]
    fn token_usage_is_parsed() {
        let frame = parse_frame(
            r#"{"content":{"type":"TOKEN_USAGE","detail":{"usage":{"inputTokens":31,"outputTokens":8,"cachedInputTokens":12288}}}}"#,
        );
        match frame {
            Frame::Usage(usage) => {
                assert_eq!(usage.input_tokens, 31);
                assert_eq!(usage.output_tokens, 8);
                assert_eq!(usage.cached_input_tokens, Some(12288));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn function_call_frames_name_the_built_in_tool() {
        let frame = parse_frame(
            r#"{"content":{"type":"FUNCTION_CALL_START","detail":{"toolUse":[{"id":"c1","name":"run_command","input":{}}]}}}"#,
        );
        assert_eq!(
            frame,
            Frame::BuiltInTool {
                name: "run_command".into()
            }
        );
    }

    #[test]
    fn an_exception_frame_carries_its_message() {
        let frame = parse_frame(
            r#"{"content":{"type":"EXCEPTION","detail":{"exceptionMsg":"参数toolUseResults不能为空"}}}"#,
        );
        assert_eq!(frame, Frame::Exception("参数toolUseResults不能为空".into()));
    }

    #[test]
    fn a_split_line_is_reassembled() {
        let mut decoder = SseDecoder::new();
        assert!(decoder
            .push(b"data: {\"content\":{\"type\":\"ANS")
            .expect("push")
            .is_empty());
        let frames = decoder
            .push(b"WER\",\"detail\":{\"delta\":\"hi\"}}}\n")
            .expect("push");
        assert_eq!(frames.len(), 1);
        assert_eq!(
            parse_frame(&frames[0]),
            Frame::Answer { delta: "hi".into() }
        );
    }

    #[test]
    fn envelope_errors_classify() {
        assert_eq!(classify_envelope(401, "{}").kind, ErrorKind::AuthExpired);
        assert_eq!(
            classify_envelope(200, r#"{"code":429,"message":"slow"}"#).kind,
            ErrorKind::RateLimited
        );
    }
}
