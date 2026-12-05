//! Lingxi HTTP client: inference, catalogue, refresh, balance.
//!
//! Evidence: protocol fact-sheet 2026-12-05. All calls carry only
//! `Authorization: Bearer <access>` and `Content-Type: application/json`;
//! there is no X-SOHO signature (that header family is the upgrade/terminal
//! check, not the AI gateway).
//!
//! The account family (refresh/balance/userinfo) answers **HTTP 200 with a body
//! `code`** on failure, so a 2xx is not success by itself: [`LingxiHttp`] parses
//! the body and classifies a non-zero `code` through [`super::error`].

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::credential::LingxiCredential;
use super::error::{business_code, classify_http_status, classify_transport};
use super::region;

const CLIENT_UA: &str = concat!("polygate/", env!("CARGO_PKG_VERSION"));
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct LingxiHttp {
    client: reqwest::Client,
    base: String,
    timeout: Duration,
}

impl std::fmt::Debug for LingxiHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LingxiHttp")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl LingxiHttp {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            base: region::GATEWAY_BASE.to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
        }
    }

    /// Tests only: point every endpoint at one local mock server.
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

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    fn bearer(&self, token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_UA));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers
    }

    fn url(&self, prefix: &str, path: &str) -> String {
        format!("{}{}{}", self.base, prefix, path)
    }

    /// `POST /ai/llm/agent/user/agentRefreshToken {"refresh_token": ...}`.
    ///
    /// The response rotates **both** tokens; the caller must persist the whole
    /// new pair atomically (CAS) or the chain is lost.
    pub async fn refresh(&self, refresh_token: &str) -> Result<RefreshedPair, GatewayError> {
        let url = self.url(region::AGENT_PATH, region::REFRESH_PATH);
        let body = serde_json::json!({"refresh_token": refresh_token});
        let request = self
            .client
            .post(url)
            .headers(self.bearer(""))
            .json(&body)
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = self.send_json(request).await?;
        if let Some(code) = nonzero_code(&value) {
            return Err(super::error::classify_error_envelope(&json_with_code(
                &value, code,
            )));
        }
        let data = value.get("data").unwrap_or(&value);
        let access_token = string_field(data, "access_token").ok_or_else(|| {
            GatewayError::new(
                ErrorKind::AuthExpired,
                "Lingxi refresh returned no access token",
            )
        })?;
        let refresh_token = string_field(data, "refresh_token").unwrap_or_else(|| {
            // Some envelope variants omit the rotated refresh token on success;
            // keep the old one only if the body explicitly says nothing about a
            // refresh token. The fact-sheet says it rotates, so a missing field
            // is treated as an error rather than silently reusing the old one.
            String::new()
        });
        if refresh_token.is_empty() {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "Lingxi refresh returned no rotated refresh token",
            ));
        }
        Ok(RefreshedPair {
            access_token,
            refresh_token,
            access_expires_at: i64_field(data, "access_token_expires_at"),
            refresh_expires_at: i64_field(data, "refresh_token_expires_at"),
        })
    }

    pub async fn models(&self, credential: &LingxiCredential) -> Result<Value, GatewayError> {
        let url = self.url(region::GW_PATH, region::MODELS_PATH);
        let request = self
            .client
            .post(url)
            .headers(self.bearer(&credential.access_token))
            .body("{}")
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    pub async fn balance(&self, credential: &LingxiCredential) -> Result<Value, GatewayError> {
        let url = self.url(region::AGENT_PATH, region::BALANCE_PATH);
        let request = self
            .client
            .post(url)
            .headers(self.bearer(&credential.access_token))
            .body("{}")
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = self.send_json(request).await?;
        if let Some(code) = nonzero_code(&value) {
            return Err(super::error::classify_error_envelope(&json_with_code(
                &value, code,
            )));
        }
        Ok(value)
    }

    pub async fn userinfo(&self, credential: &LingxiCredential) -> Result<Value, GatewayError> {
        let url = self.url(region::AGENT_PATH, region::USERINFO_PATH);
        let request = self
            .client
            .post(url)
            .headers(self.bearer(&credential.access_token))
            .body("{}")
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = self.send_json(request).await?;
        if let Some(code) = nonzero_code(&value) {
            return Err(super::error::classify_error_envelope(&json_with_code(
                &value, code,
            )));
        }
        Ok(value)
    }

    pub async fn chat_json(
        &self,
        credential: &LingxiCredential,
        body: &[u8],
    ) -> Result<Value, GatewayError> {
        let url = self.url(region::GW_PATH, region::CHAT_PATH);
        let request = self
            .client
            .post(url)
            .headers(self.bearer(&credential.access_token))
            .body(body.to_vec())
            .timeout(self.timeout);
        let value = self.send_json(request).await?;
        if let Some(code) = nonzero_code(&value) {
            return Err(super::error::classify_error_envelope(&json_with_code(
                &value, code,
            )));
        }
        Ok(value)
    }

    pub async fn open_stream(
        &self,
        credential: &LingxiCredential,
        body: &[u8],
    ) -> Result<reqwest::Response, GatewayError> {
        let url = self.url(region::GW_PATH, region::CHAT_PATH);
        let mut headers = self.bearer(&credential.access_token);
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let response = self
            .client
            .post(url)
            .headers(headers)
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| classify_transport(&error))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !(200..300).contains(&status) {
            let body = limited_body(response).await?;
            return Err(classify_http_status(status, &body));
        }
        if content_type.contains("application/json") {
            let value = limited_json(response).await?;
            if let Some(code) = nonzero_code(&value) {
                return Err(super::error::classify_error_envelope(&json_with_code(
                    &value, code,
                )));
            }
            return Err(super::error::classify_error_envelope(&value));
        }
        Ok(response)
    }

    async fn send_json(&self, request: reqwest::RequestBuilder) -> Result<Value, GatewayError> {
        let response = request
            .send()
            .await
            .map_err(|error| classify_transport(&error))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = limited_body(response).await?;
            return Err(classify_http_status(status, &body));
        }
        limited_json(response).await
    }
}

/// The rotated pair returned by a successful refresh.
#[derive(Debug, Clone)]
pub struct RefreshedPair {
    pub access_token: String,
    pub refresh_token: String,
    /// Epoch seconds; `0` when the body omitted it.
    pub access_expires_at: i64,
    pub refresh_expires_at: i64,
}

fn nonzero_code(value: &Value) -> Option<i64> {
    business_code(value).filter(|code| *code != 0)
}

/// Rebuild a minimal envelope the classifier understands, preserving message.
fn json_with_code(value: &Value, code: i64) -> Value {
    let message = value
        .get("message")
        .or_else(|| value.get("msg"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    serde_json::json!({"code": code, "message": message})
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn i64_field(value: &Value, key: &str) -> i64 {
    value
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
        .unwrap_or(0)
}

async fn limited_json(response: reqwest::Response) -> Result<Value, GatewayError> {
    let bytes = response
        .bytes()
        .await
        .map_err(|error| classify_transport(&error))?;
    if bytes.len() > region::max_json_body() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Lingxi returned an oversized JSON body",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "Lingxi returned a body that is not JSON",
        )
    })
}

async fn limited_body(response: reqwest::Response) -> Result<String, GatewayError> {
    let bytes = response
        .bytes()
        .await
        .map_err(|error| classify_transport(&error))?;
    let slice = &bytes[..bytes.len().min(MAX_ERROR_BODY_BYTES)];
    Ok(String::from_utf8_lossy(slice).to_string())
}
