//! DuMate upstream error classification.
//!
//! Evidence: 2026-12-05 live probes. The gateway is OpenAI-shaped:
//! `{"error":{"code":"...","message":"...","type":"..."}}`.
//!
//! Observed codes:
//! * `user_rate_limit_exceeded` (HTTP 429) — account-level rate limit, **not**
//!   a dead credential; carries `Guard-Retry-After-Ms`;
//! * `invalid_request` (HTTP 400) — bad body / wrong endpoint for the model;
//! * `upstream_error` (HTTP 502) — the model's own upstream is unreachable (e.g.
//!   the `gpt-6` family points at an internal `tp.sdns.baidu.com` this account
//!   cannot reach);
//! * `401` / `403` — dead or expired bearer.
//!
//! A `model` rejection is never an account problem, so `400 invalid_request`
//! and `502 upstream_error` do not mark the credential dead.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

const MAX_MESSAGE_CHARS: usize = 512;

pub fn classify_http_status(status: u16, body: &str) -> GatewayError {
    let value: Option<Value> = serde_json::from_str(body).ok();
    let code = value
        .as_ref()
        .and_then(|v| v.pointer("/error/code"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kind = match (status, code) {
        (401 | 403, _) => ErrorKind::AuthExpired,
        (429, _) => ErrorKind::RateLimited,
        (_, "user_rate_limit_exceeded") => ErrorKind::RateLimited,
        (_, "invalid_request") => ErrorKind::BadRequest,
        (_, "model_not_found") | (_, "model_not_available") => ErrorKind::ModelUnavailable,
        (400, _) => ErrorKind::BadRequest,
        (404, _) => ErrorKind::ModelUnavailable,
        (s, _) if s >= 500 => ErrorKind::UpstreamServer,
        _ => ErrorKind::BadRequest,
    };
    let message = value
        .as_ref()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| v.get("error_message").and_then(Value::as_str))
        })
        .map(truncate)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| truncate(body));
    let label = if code.is_empty() {
        format!("DuMate HTTP {status}")
    } else {
        format!("DuMate {code} (HTTP {status})")
    };
    let text = if message.is_empty() {
        label
    } else {
        format!("{label}: {message}")
    };
    GatewayError::new(kind, text).with_upstream_status(status)
}

pub fn classify_transport(error: &reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        return GatewayError::new(ErrorKind::Timeout, "DuMate request timed out");
    }
    GatewayError::new(ErrorKind::Transport, "DuMate transport failure")
}

fn truncate(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_MESSAGE_CHARS {
        return text.to_string();
    }
    text.chars().take(MAX_MESSAGE_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_rate_limit_is_rate_limited() {
        let body = r#"{"error":{"code":"user_rate_limit_exceeded","message":"限流","type":"rate_limit_exceeded"}}"#;
        assert_eq!(classify_http_status(429, body).kind, ErrorKind::RateLimited);
    }

    #[test]
    fn invalid_request_is_bad_request() {
        let body = r#"{"error":{"code":"invalid_request","message":"bad"}}"#;
        assert_eq!(classify_http_status(400, body).kind, ErrorKind::BadRequest);
    }

    #[test]
    fn upstream_error_is_upstream_server() {
        let body = r#"{"error":{"code":"upstream_error","message":"Post \"http://tp\" failed"}}"#;
        assert_eq!(
            classify_http_status(502, body).kind,
            ErrorKind::UpstreamServer
        );
    }

    #[test]
    fn a_401_is_auth_expired() {
        assert_eq!(classify_http_status(401, "{}").kind, ErrorKind::AuthExpired);
    }
}
