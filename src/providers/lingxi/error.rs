//! Lingxi upstream error classification.
//!
//! Evidence: protocol fact-sheet 2026-12-05. Lingxi answers most account-family
//! failures with **HTTP 200 + a business `code`** in the body, and the inference
//! family with an OpenAI-shaped `{"error":{...}}` envelope plus a business code.
//!
//! Body codes that matter:
//! * `1018` refresh token expired → the whole chain is dead (`AuthExpired`);
//! * `1014` SMS code expired → same class, re-login required;
//! * `3004` "token 无效或已过期" → access token dead, refresh may still work;
//! * `5006` / `5007` "大模型服务暂时不可用" → upstream transient (`UpstreamServer`);
//! * `model_not_supported` → the model is not entitled/available on this chain.
//!
//! A `401` is the only status mapped to a dead credential. A `400` carrying
//! `model_not_supported` is a model problem, never an account problem, so it
//! does not mark the credential dead.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

const MAX_MESSAGE_CHARS: usize = 512;
/// Business codes that mean the chain (refresh token) is dead.
const CHAIN_DEAD_CODES: &[i64] = &[1018, 1014];
/// Business codes that mean the access token is dead but refresh may recover.
const ACCESS_DEAD_CODES: &[i64] = &[3004];
/// Business codes that mean the inference backend is transiently unavailable.
const TRANSIENT_CODES: &[i64] = &[5006, 5007];

pub fn classify_http_status(status: u16, body: &str) -> GatewayError {
    let value: Option<Value> = serde_json::from_str(body).ok();
    let code = value.as_ref().and_then(business_code);
    let kind = kind_for(status, code, &value);
    GatewayError::new(kind, public_message(status, code, &value, body)).with_upstream_status(status)
}

/// Classify an in-stream `{"error": {...}}` frame with no HTTP status.
pub fn classify_error_envelope(value: &Value) -> GatewayError {
    let code = business_code(value);
    let kind = match code {
        Some(code) if CHAIN_DEAD_CODES.contains(&code) => ErrorKind::AuthExpired,
        Some(code) if ACCESS_DEAD_CODES.contains(&code) => ErrorKind::AuthExpired,
        Some(code) if TRANSIENT_CODES.contains(&code) => ErrorKind::UpstreamServer,
        _ => ErrorKind::UpstreamServer,
    };
    GatewayError::new(kind, public_message(0, code, &Some(value.clone()), ""))
}

pub fn classify_transport(error: &reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        return GatewayError::new(ErrorKind::Timeout, "Lingxi request timed out");
    }
    GatewayError::new(ErrorKind::Transport, "Lingxi transport failure")
}

/// Extract the business `code` from either a top-level `code` or an OpenAI
/// envelope `error.code`.
pub fn business_code(value: &Value) -> Option<i64> {
    value
        .get("code")
        .and_then(|code| code.as_i64().or_else(|| code.as_str()?.parse().ok()))
        .or_else(|| {
            value
                .pointer("/error/code")
                .and_then(|code| code.as_i64().or_else(|| code.as_str()?.parse().ok()))
        })
}

fn kind_for(status: u16, code: Option<i64>, value: &Option<Value>) -> ErrorKind {
    if let Some(code) = code {
        if CHAIN_DEAD_CODES.contains(&code) || ACCESS_DEAD_CODES.contains(&code) {
            return ErrorKind::AuthExpired;
        }
        if TRANSIENT_CODES.contains(&code) {
            return ErrorKind::UpstreamServer;
        }
    }
    if is_model_not_supported(value) {
        return ErrorKind::ModelUnavailable;
    }
    match status {
        401 => ErrorKind::AuthExpired,
        403 => ErrorKind::AccountDisabled,
        402 => ErrorKind::QuotaExhausted,
        404 => ErrorKind::ModelUnavailable,
        429 => ErrorKind::RateLimited,
        status if status >= 500 => ErrorKind::UpstreamServer,
        400 => ErrorKind::BadRequest,
        _ => ErrorKind::UpstreamServer,
    }
}

fn is_model_not_supported(value: &Option<Value>) -> bool {
    let Some(value) = value else {
        return false;
    };
    value
        .pointer("/error/type")
        .and_then(Value::as_str)
        .map(|kind| kind == "model_not_supported")
        .unwrap_or(false)
        || value
            .get("message")
            .and_then(Value::as_str)
            .map(|text| text.contains("暂无权限使用该模型"))
            .unwrap_or(false)
}

fn public_message(status: u16, code: Option<i64>, value: &Option<Value>, body: &str) -> String {
    let detail = value
        .as_ref()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| value.get("message").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(truncate)
        .or_else(|| {
            if body.trim().is_empty() {
                None
            } else {
                Some(truncate(body.trim()))
            }
        })
        .unwrap_or_default();
    let label = match (status, code) {
        (0, Some(code)) => format!("Lingxi code {code}"),
        (0, None) => "Lingxi error".to_string(),
        (status, Some(code)) => format!("Lingxi HTTP {status} code {code}"),
        (status, None) => format!("Lingxi HTTP {status}"),
    };
    if detail.is_empty() {
        label
    } else {
        format!("{label}: {detail}")
    }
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
    use serde_json::json;

    #[test]
    fn a_200_body_with_chain_dead_code_is_auth_expired() {
        let value = json!({"code": 1018, "message": "refresh token expired"});
        let error = classify_error_envelope(&value);
        assert_eq!(error.kind, ErrorKind::AuthExpired);
        assert!(error.message.contains("1018"));
    }

    #[test]
    fn a_200_body_with_access_dead_code_is_auth_expired() {
        let value = json!({"code": 3004, "message": "token 无效或已过期"});
        let error = classify_error_envelope(&value);
        assert_eq!(error.kind, ErrorKind::AuthExpired);
    }

    #[test]
    fn transient_codes_are_upstream_server() {
        for code in [5006, 5007] {
            let value = json!({"code": code, "message": "大模型服务暂时不可用"});
            let error = classify_error_envelope(&value);
            assert_eq!(error.kind, ErrorKind::UpstreamServer, "code {code}");
        }
    }

    #[test]
    fn model_not_supported_is_model_unavailable() {
        let body = r#"{"error":{"message":"您暂无权限使用该模型","type":"model_not_supported"}}"#;
        let error = classify_http_status(400, body);
        assert_eq!(error.kind, ErrorKind::ModelUnavailable);
    }

    #[test]
    fn a_401_is_a_dead_credential() {
        let error = classify_http_status(401, r#"{"error":{"message":"invalid_token"}}"#);
        assert_eq!(error.kind, ErrorKind::AuthExpired);
    }

    #[test]
    fn a_500_is_transient() {
        let error = classify_http_status(500, "");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
