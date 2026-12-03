//! JoyCode SSE stream handling.
//!
//! Evidence: `reference-joycode-upstream.md` §3. The upstream speaks standard SSE with
//! `data:` lines and `[DONE]` terminator; all models return `reasoning_content`.

use crate::error::{ErrorKind, GatewayError};
use crate::protocol::{FinishReason, StreamEvent};
use crate::providers::StreamItem;

/// SSE frame parser. Buffers partial frames and emits complete ones.
pub struct SseDecoder {
    buffer: String,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self {
            buffer: String::new(),
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, GatewayError> {
        let text = String::from_utf8_lossy(chunk);
        self.buffer.push_str(&text);
        let mut frames = Vec::new();
        while let Some(pos) = self.buffer.find('\n') {
            let line = self.buffer.drain(..pos + 1).collect::<String>();
            if line.starts_with("data:") || line.trim() == "[DONE]" {
                frames.push(line.trim_end_matches('\n').to_string());
            } else if !line.trim().is_empty()
                && !line.starts_with("event:")
                && !line.starts_with("id:")
            {
                // Ignore other SSE fields (comment, retry, etc.)
            }
        }
        Ok(frames)
    }

    /// Drain remaining buffer without consuming self.
    pub fn drain_buffer(&mut self) -> Vec<String> {
        if self.buffer.is_empty() {
            Vec::new()
        } else {
            vec![std::mem::take(&mut self.buffer)]
        }
    }
}

/// Parse an SSE frame into a StreamItem.
pub fn parse_frame(frame: &str) -> Result<StreamItem, GatewayError> {
    use serde_json::Value;

    if frame.trim() == "[DONE]" {
        return Ok(Ok(StreamEvent::Finish {
            reason: FinishReason::Stop,
        }));
    }
    if !frame.starts_with("data:") {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "JoyCode SSE frame does not start with data:",
        ));
    }
    let data = frame.trim_start_matches("data:").trim();
    if data.is_empty() {
        return Ok(Ok(StreamEvent::Finish {
            reason: FinishReason::Stop,
        }));
    }
    let value: Value = serde_json::from_str(data).map_err(|_| {
        GatewayError::new(ErrorKind::UpstreamServer, "JoyCode SSE frame is not JSON")
    })?;
    if let Some(error) = value.get("error").and_then(Value::as_object) {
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
    let choices = value
        .get("choices")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            GatewayError::new(
                ErrorKind::UpstreamServer,
                "JoyCode SSE frame has no choices",
            )
        })?;
    if choices.is_empty() {
        return Ok(Ok(StreamEvent::Finish {
            reason: FinishReason::Stop,
        }));
    }
    let choice = &choices[0];
    let delta_obj = choice.get("delta").and_then(Value::as_object);
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .unwrap_or_default();

    // Accumulate text and reasoning from delta
    let mut text = String::new();
    let mut reasoning = String::new();
    if let Some(obj) = delta_obj {
        if let Some(c) = obj.get("content").and_then(Value::as_str) {
            text = c.to_string();
        }
        if let Some(r) = obj.get("reasoning_content").and_then(Value::as_str) {
            reasoning = r.to_string();
        }
    }

    // Build StreamEvent based on content
    if !text.is_empty() {
        Ok(Ok(StreamEvent::text_delta(text)))
    } else if !reasoning.is_empty() {
        Ok(Ok(StreamEvent::reasoning_delta(reasoning)))
    } else if !finish_reason.is_empty() {
        Ok(Ok(StreamEvent::Finish {
            reason: FinishReason::from_upstream(&finish_reason),
        }))
    } else {
        Ok(Ok(StreamEvent::Finish {
            reason: FinishReason::Stop,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sse_decoder_emits_complete_frames() {
        let mut decoder = SseDecoder::new();
        let frames = decoder.push(b"data: {\"test\": true}\n").expect("push");
        assert_eq!(frames.len(), 1);
        let done = decoder.push(b"[DONE]\n").expect("done");
        assert_eq!(done.len(), 1);
    }
}
