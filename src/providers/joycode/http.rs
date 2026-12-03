//! JoyCode HTTP client.
//!
//! Evidence: `reference-joycode-upstream.md` §2–§4, re-verified 2026-12-03 against the
//! desktop client. Signature covers only `appid`, `functionId` and millisecond `t`;
//! the body is NOT signed. Three auth heads (`ptKey`, `loginType`, `tenant`) plus the
//! `X-JoyCode-Caller` / `X-JoyCode-IDE-Version` client heads are required.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::credential::JoycodeCredential;
use super::region;

const CLIENT_UA: &str = concat!("polygate/", env!("CARGO_PKG_VERSION"));
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Simple HMAC-SHA256 signer (inlined to avoid module visibility issues).
fn hmac_sign(key: &str, message: &str) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC accepts any key length");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// URL percent encoder (simple version for ASCII strings).
fn percent_encode(s: &str) -> String {
    s.replace(' ', "%20")
        .replace('!', "%21")
        .replace('*', "%2A")
        .replace("'", "%27")
        .replace("(", "%28")
        .replace(")", "%29")
}

#[derive(Clone)]
pub struct JoycodeHttp {
    client: reqwest::Client,
    base: String,
    timeout: Duration,
}

impl std::fmt::Debug for JoycodeHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoycodeHttp")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl JoycodeHttp {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            base: region::BASE.to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
        }
    }

    /// Tests only: point the adapter at one local mock server.
    pub fn with_base(client: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            client,
            base: base.into().trim_end_matches('/').to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn headers(&self, credential: &JoycodeCredential) -> HeaderMap {
        let mut headers = HeaderMap::new();
        // The upstream requires three auth heads on every call (main.js sends
        // `ptKey`, `loginType`, `tenant`; tenant goes through
        // encodeURIComponent). Header names are lowercase on the wire but HTTP
        // treats them case-insensitively.
        if let Ok(value) = HeaderValue::from_str(&credential.pt_key) {
            headers.insert(HeaderName::from_static("ptkey"), value);
        }
        if let Ok(value) = HeaderValue::from_str(&credential.login_type) {
            headers.insert(HeaderName::from_static("logintype"), value);
        }
        if let Ok(value) = HeaderValue::from_str(&credential.tenant) {
            headers.insert(HeaderName::from_static("tenant"), value);
        }
        if let Ok(value) = HeaderValue::from_str(&credential.app_version) {
            headers.insert(HeaderName::from_static("x-app-version"), value);
        }
        headers.insert(
            ACCEPT,
            HeaderValue::from_str("application/json")
                .unwrap_or_else(|_| HeaderValue::from_static("*/*")),
        );
        headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_UA));
        headers.insert(
            HeaderName::from_static("x-joycode-caller"),
            HeaderValue::from_static("IDE"),
        );
        if let Ok(value) = HeaderValue::from_str(&credential.app_version) {
            headers.insert(HeaderName::from_static("x-joycode-ide-version"), value);
        }
        headers
    }

    /// Build the signed URL. The live-verified scheme (2026-12-03) signs only
    /// `appid`, `functionId` and `t` (milliseconds) — sorted by key, values
    /// joined with `&` — and appends `sign=` last. The body is NOT part of the
    /// signature; `tenant` rides on a header, never on the query.
    fn signed_url(&self, function_id: &str) -> String {
        let timestamp = chrono::Utc::now().timestamp_millis().to_string();
        let mut params: Vec<(&str, String)> = vec![
            ("appid", region::CLIENT_API_KEY.to_string()),
            ("functionId", function_id.to_string()),
            ("t", timestamp),
        ];
        params.sort_by(|a, b| a.0.cmp(b.0));
        let message: String = params
            .iter()
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
            .join("&");
        let signature = hmac_sign(region::HMAC_KEY, &message);
        let query: String = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, percent_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        format!(
            "{}{}?{}&sign={}",
            self.base,
            region::CHAT_PATH,
            query,
            signature
        )
    }

    pub async fn get_model_options(
        &self,
        credential: &JoycodeCredential,
    ) -> Result<Value, GatewayError> {
        let url = self.signed_url("joycode_modelList");
        // The upstream rejects GET on this function (code 500); the IDE posts `{}`.
        let request = self
            .client
            .post(&url)
            .headers(self.headers(credential))
            .header(CONTENT_TYPE, "application/json")
            .body("{}")
            .timeout(self.timeout);
        let response = request.send().await.map_err(classify_transport)?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = limited_body(response).await?;
            return Err(classify_status(status, &body));
        }
        let value = limited_json(response).await?;
        Ok(value)
    }

    /// Fetch the user's credit/seat package summary. The IDE calls the
    /// `get_newpoint_ide` function with an empty body; the payload carries
    /// `usageItems[]` with per-package total/used/remain.
    pub async fn get_newpoint(
        &self,
        credential: &JoycodeCredential,
    ) -> Result<Value, GatewayError> {
        let url = self.signed_url("get_newpoint_ide");
        let request = self
            .client
            .post(&url)
            .headers(self.headers(credential))
            .header(CONTENT_TYPE, "application/json")
            .body("{}")
            .timeout(self.timeout);
        let response = request.send().await.map_err(classify_transport)?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = limited_body(response).await?;
            return Err(classify_status(status, &body));
        }
        let value = limited_json(response).await?;
        if let Some(error) = envelope_error(&value) {
            return Err(error);
        }
        Ok(value)
    }

    /// Signed JSON chat call. `body` is the exact byte payload that was signed.
    pub async fn post_chat_json(
        &self,
        credential: &JoycodeCredential,
        body: &[u8],
    ) -> Result<Value, GatewayError> {
        let url = self.signed_url("chat_completions");
        let request = self
            .client
            .post(&url)
            .headers(self.headers(credential))
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .timeout(self.timeout);
        let response = request.send().await.map_err(classify_transport)?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = limited_body(response).await?;
            return Err(classify_status(status, &body));
        }
        let value = limited_json(response).await?;
        if let Some(error) = envelope_error(&value) {
            return Err(error);
        }
        Ok(value)
    }

    /// Open the SSE stream with the same signature set as the JSON call.
    pub async fn open_stream(
        &self,
        credential: &JoycodeCredential,
        body: &[u8],
    ) -> Result<reqwest::Response, GatewayError> {
        let url = self.signed_url("chat_completions");
        let response = self
            .client
            .post(&url)
            .headers(self.headers(credential))
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .send()
            .await
            .map_err(classify_transport)?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if status != 200 {
            let body = limited_body(response).await?;
            return Err(classify_status(status, &body));
        }
        if content_type.contains("application/json") {
            let value = limited_json(response).await?;
            return Err(classify_payload(&value));
        }
        Ok(response)
    }
}

async fn limited_json(response: reqwest::Response) -> Result<Value, GatewayError> {
    let bytes = response.bytes().await.map_err(classify_transport)?;
    if bytes.len() > region::max_json_body() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "JoyCode returned an oversized JSON body",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "JoyCode returned a body that is not JSON",
        )
    })
}

async fn limited_body(response: reqwest::Response) -> Result<String, GatewayError> {
    let bytes = response.bytes().await.map_err(classify_transport)?;
    let slice = &bytes[..bytes.len().min(MAX_ERROR_BODY_BYTES)];
    Ok(String::from_utf8_lossy(slice).to_string())
}

pub fn classify_transport(error: reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        GatewayError::new(ErrorKind::Timeout, "JoyCode request timed out")
    } else {
        GatewayError::new(ErrorKind::Transport, "JoyCode request failed")
    }
}

/// Upstream error codes (migration note §2).
fn code_error(code: i64, detail: &str) -> GatewayError {
    let lowered = detail.to_ascii_lowercase();
    // `{"code":"1","echo":"content length exceeded 5242880 bytes"}` is a body
    // cap, not an auth failure. Treat it as a target-level shape rejection so
    // the router fails over instead of cooling a healthy account.
    if lowered.contains("content length exceeded") || lowered.contains("too large") {
        return GatewayError::new(
            ErrorKind::Unsupported,
            format!("JoyCode rejected an oversized request{detail}"),
        );
    }
    match code {
        1 => GatewayError::new(
            ErrorKind::AuthInvalid,
            format!("JoyCode invalid signature{detail}"),
        ),
        1032 => GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("JoyCode HTTP exception{detail}"),
        ),
        2002 => GatewayError::new(
            ErrorKind::RateLimited,
            format!("JoyCode rate limited{detail}"),
        ),
        _ => GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("JoyCode returned code {code}{detail}"),
        ),
    }
}

fn classify_status(status: u16, body: &str) -> GatewayError {
    let detail = summarize(body);
    if let Some(code) = body_code(body) {
        let mut error = code_error(code, &detail);
        if status == 429 {
            error = GatewayError::new(ErrorKind::RateLimited, error.message);
        }
        return error;
    }
    match status {
        401 => GatewayError::new(
            ErrorKind::AuthExpired,
            format!("JoyCode rejected the pt_key; import a fresh one{detail}"),
        ),
        403 => GatewayError::new(
            ErrorKind::AuthInvalid,
            format!("JoyCode refused this account{detail}"),
        ),
        404 => GatewayError::new(
            ErrorKind::ModelUnavailable,
            format!("JoyCode resource was not found{detail}"),
        ),
        429 => GatewayError::new(
            ErrorKind::RateLimited,
            format!("JoyCode rate limited{detail}"),
        ),
        status if status >= 500 => GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("JoyCode upstream error {status}{detail}"),
        ),
        status => GatewayError::new(
            ErrorKind::BadRequest,
            format!("JoyCode rejected the request ({status}){detail}"),
        ),
    }
}

/// A `200` carrying an error envelope instead of a payload.
fn classify_payload(value: &Value) -> GatewayError {
    envelope_error(value).unwrap_or_else(|| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "JoyCode answered with an error envelope",
        )
    })
}

/// `{"code": 1, "message": …}` is an error; `code` 0/200 is success.
fn envelope_error(value: &Value) -> Option<GatewayError> {
    // Rejections surface two ways: the legacy `{code,message}` envelope and the
    // newer `{error:{code,cause}}` object the chat functions return with HTTP 200.
    if let Some(error) = value.get("error").and_then(Value::as_object) {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(500);
        let message = error
            .get("cause")
            .or_else(|| error.get("message"))
            .or_else(|| error.get("msg"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kind = if (400..500).contains(&code) {
            ErrorKind::BadRequest
        } else {
            ErrorKind::UpstreamServer
        };
        return Some(GatewayError::new(
            kind,
            format!("JoyCode rejected the request{}", summarize(message)),
        ));
    }
    // The gateway sometimes sends the code as a string (`"code":"1"`).
    let code = match value.get("code")? {
        Value::Number(number) => number.as_i64()?,
        Value::String(text) => text.trim().parse::<i64>().ok()?,
        _ => return None,
    };
    if code == 0 || code == 200 {
        return None;
    }
    // `echo` carries the reason on the gateway's own rejections, e.g.
    // `{"code":"1","echo":"content length exceeded 5242880 bytes"}`.
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.get("msg").and_then(Value::as_str))
        .or_else(|| value.get("echo").and_then(Value::as_str))
        .unwrap_or_default();
    Some(code_error(code, &summarize(message)))
}

fn body_code(body: &str) -> Option<i64> {
    let value: Value = serde_json::from_str(body).ok()?;
    match value.get("code")? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn summarize(body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        return String::new();
    }
    let slice: String = body.chars().take(200).collect();
    format!(": {slice}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_oversized_body_is_not_an_auth_failure() {
        let error = code_error(1, ": content length exceeded 5242880 bytes");
        assert_eq!(error.kind, ErrorKind::Unsupported);
        let error = code_error(1, ": invalid signature");
        assert_eq!(error.kind, ErrorKind::AuthInvalid);
    }

    #[test]
    fn the_gateway_echo_is_read_as_the_reason() {
        let value = serde_json::json!({"code":"1","echo":"content length exceeded 5242880 bytes"});
        let error = envelope_error(&value).expect("error");
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert!(error.message.contains("oversized"));
    }

    use super::*;

    #[test]
    fn a_wrapped_auth_code_becomes_an_auth_error() {
        let error = classify_status(200, r#"{"code":1,"message":"invalid signature"}"#);
        assert_eq!(error.kind, ErrorKind::AuthInvalid);
        let error = classify_status(401, r#"{"code":"1032"}"#);
        // 1032 is HTTP exception, not auth error
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }

    #[test]
    fn a_plain_401_becomes_an_expired_auth_error() {
        assert_eq!(classify_status(401, "").kind, ErrorKind::AuthExpired);
        assert_eq!(classify_status(429, "").kind, ErrorKind::RateLimited);
        assert_eq!(classify_status(503, "").kind, ErrorKind::UpstreamServer);
    }

    #[test]
    fn every_call_carries_the_three_auth_heads() {
        let credential = JoycodeCredential::from_credential(
            &crate::accounts::Credential::from_value(serde_json::json!({
                "pt_key": "ts|tenant|PIN_JD_CLOUD|uid|secret",
                "tenant": "tenant_jd_test",
                "login_type": "PIN_JD_CLOUD",
            })),
        )
        .expect("credential");
        let http = JoycodeHttp::new(reqwest::Client::new());
        let headers = http.headers(&credential);
        assert_eq!(
            headers.get("ptkey").and_then(|v| v.to_str().ok()),
            Some("ts|tenant|PIN_JD_CLOUD|uid|secret")
        );
        assert_eq!(
            headers.get("logintype").and_then(|v| v.to_str().ok()),
            Some("PIN_JD_CLOUD")
        );
        assert_eq!(
            headers.get("tenant").and_then(|v| v.to_str().ok()),
            Some("tenant_jd_test")
        );
    }

    #[test]
    fn a_success_envelope_is_not_an_error() {
        assert!(envelope_error(&serde_json::json!({"code":0,"data":{}})).is_none());
        assert!(envelope_error(&serde_json::json!({"code":200,"data":{}})).is_none());
        assert!(envelope_error(&serde_json::json!({"choices":[]})).is_none());
    }
}
