//! Raccoon upstream HTTP client.
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/client.py`
//! (`request_headers`), captured 2026-12-05; identity family and auth endpoints
//! cross-checked against `niyouqianma/workbuddy2api-hub` v2.7.3
//! (`backend/wb_raccoon.py` `_client_headers`, `_refresh_once`, `confirm_iam`),
//! 2026-12-16.
//!
//! Every request carries the official desktop client identity
//! (`x-client-name: @raccoon/office-desktop`, `desktop-windows-x64`,
//! `v1.1.0`, Electron UA). The upstream risk engine flags sessions whose UA /
//! client headers do not look like the official client (`200109`), so the
//! identity is sent on the catalogue, points, auth and chat calls alike — an
//! OpenAI-SDK UA answers 200 on read endpoints but is flagged once chat volume
//! appears.

use std::time::Duration;

use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT,
};
use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::credential::RaccoonCredential;
use super::events::{classify_body, classify_status};
use super::region;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct RaccoonHttp {
    client: reqwest::Client,
    base: String,
    timeout: Duration,
    /// Client identity. Defaults to the desktop app's values; the runtime can
    /// override the UA/version through provider options without a rebuild.
    client_version: String,
    user_agent: String,
}

impl std::fmt::Debug for RaccoonHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RaccoonHttp")
            .field("base", &self.base)
            .field("client_version", &self.client_version)
            .finish_non_exhaustive()
    }
}

impl RaccoonHttp {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            base: region::HOST.to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
            client_version: region::CLIENT_VERSION.to_string(),
            user_agent: region::OFFICIAL_UA.to_string(),
        }
    }

    /// Tests only: point the client at one local mock server.
    pub fn with_base(client: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            ..Self::new(client)
        }
    }

    /// Override the advertised client version (`raccoon.client_version`).
    pub fn with_client_version(mut self, version: impl Into<String>) -> Self {
        let version = version.into();
        let version = version.trim().to_string();
        if !version.is_empty() {
            self.client_version = if version.starts_with('v') {
                version
            } else {
                format!("v{version}")
            };
        }
        self
    }

    /// Override the User-Agent (`raccoon.user_agent`).
    pub fn with_user_agent(mut self, agent: impl Into<String>) -> Self {
        let agent = agent.into();
        let agent = agent.trim().to_string();
        if !agent.is_empty() {
            self.user_agent = agent;
        }
        self
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    /// The desktop client's identity headers. Sent on **every** call: the risk
    /// engine compares them against the account's trusted device, and a
    /// request without them looks like a script.
    fn client_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let pairs = [
            ("x-client-name", region::CLIENT_NAME),
            ("x-client-platform", region::CLIENT_PLATFORM),
            ("x-client-version", self.client_version.as_str()),
            ("x-client-channel", region::CLIENT_CHANNEL),
        ];
        for (name, value) in pairs {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(name, value);
            }
        }
        headers
    }

    fn headers(&self, credential: &RaccoonCredential, accept: &str) -> HeaderMap {
        self.headers_with_device(credential, accept, "")
    }

    fn headers_with_device(
        &self,
        credential: &RaccoonCredential,
        accept: &str,
        device_id: &str,
    ) -> HeaderMap {
        let mut headers = self.client_headers();
        let bearer = format!("Bearer {}", credential.access_token);
        if let Ok(value) = HeaderValue::from_str(&bearer) {
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(
            ACCEPT,
            HeaderValue::from_str(accept).unwrap_or_else(|_| HeaderValue::from_static("*/*")),
        );
        if let Ok(value) = HeaderValue::from_str(&self.user_agent) {
            headers.insert(USER_AGENT, value);
        }
        if accept == "application/json" {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        if !device_id.is_empty() {
            let pairs = [
                ("accept-language", "zh-CN,zh;q=0.9"),
                ("x-client-device-id", device_id),
                ("x-raccoon-language", region::LANGUAGE),
            ];
            for (name, value) in pairs {
                if let (Ok(name), Ok(value)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_str(value),
                ) {
                    headers.insert(name, value);
                }
            }
            if let Ok(origin) = HeaderValue::from_str(&self.base) {
                headers.insert(HeaderName::from_static("origin"), origin.clone());
                if let Ok(referer) =
                    HeaderValue::from_str(&format!("{}/work/home?lang=zh", self.base))
                {
                    headers.insert(HeaderName::from_static("referer"), referer);
                }
            }
        }
        headers
    }

    pub async fn get_models(&self, credential: &RaccoonCredential) -> Result<Value, GatewayError> {
        let request = self
            .client
            .get(self.url(region::MODELS_PATH))
            .headers(self.headers(credential, "application/json"))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    pub async fn get_balance(&self, credential: &RaccoonCredential) -> Result<Value, GatewayError> {
        let request = self
            .client
            .get(self.url(region::BALANCE_PATH))
            .headers(self.headers(credential, "application/json"))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    /// Read-only page-visit (`user_info`): refreshes the session's last-seen and
    /// exposes `trusted_device`. It never grants the daily bonus by itself.
    /// A freshly issued IAM ticket answers `200901` until `/iam/confirm` runs,
    /// so that one retry is wired in here.
    pub async fn visit(&self, credential: &RaccoonCredential) -> Result<Value, GatewayError> {
        let request = self
            .client
            .get(self.url(region::USER_INFO_PATH))
            .headers(self.headers(credential, "application/json"))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        match self.send_json(request).await {
            Ok(value) => Ok(value),
            Err(error) if is_iam_confirm_required(&error) => {
                self.confirm_iam(credential).await?;
                let request = self
                    .client
                    .get(self.url(region::USER_INFO_PATH))
                    .headers(self.headers(credential, "application/json"))
                    .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
                self.send_json(request).await
            }
            Err(error) => Err(error),
        }
    }

    /// Income ledger (`type=income`): the daily-grant rows used for the check-in
    /// verdict. `all` mixes consumption and pushes grants out of the window.
    pub async fn get_income_bills(
        &self,
        credential: &RaccoonCredential,
    ) -> Result<Value, GatewayError> {
        let request = self
            .client
            .get(self.url(region::BILLS_PATH))
            .query(&[("paging.limit", "60"), ("type", "income")])
            .headers(self.headers(credential, "application/json"))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    /// Rotate an access/refresh pair.
    ///
    /// `POST /api/web/auth/v1/refresh {refresh_token}` → `data.{access_token,
    /// refresh_token, expires_at, user_id}`. A 401/403 means the IAM session is
    /// dead (or the refresh token rotated elsewhere) and requires a re-login.
    pub async fn refresh(&self, refresh_token: &str) -> Result<RefreshedPair, GatewayError> {
        let request = self
            .client
            .post(self.url(region::REFRESH_PATH))
            .headers(self.client_headers())
            .json(&serde_json::json!({ "refresh_token": refresh_token }))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = match self.send_json(request).await {
            Ok(value) => value,
            Err(error) if matches!(error.kind, ErrorKind::AuthExpired | ErrorKind::AuthInvalid) => {
                return Err(GatewayError::new(
                    ErrorKind::AuthExpired,
                    "Raccoon refresh rejected: the IAM session expired or the refresh token was \
                     rotated elsewhere; log in again",
                ));
            }
            Err(error) => return Err(error),
        };
        let data = value.get("data").unwrap_or(&value);
        let access_token = string_field(data, "access_token").ok_or_else(|| {
            GatewayError::new(
                ErrorKind::UpstreamServer,
                "Raccoon refresh returned no access_token",
            )
        })?;
        let refresh_token = string_field(data, "refresh_token").unwrap_or_default();
        Ok(RefreshedPair {
            access_token,
            refresh_token,
            expires_at: expires_at_field(data),
            uid: string_field(data, "user_id")
                .or_else(|| string_field(data, "uid"))
                .unwrap_or_default(),
        })
    }

    /// `POST /api/web/auth/v1/iam/confirm {}` — acknowledge a freshly issued IAM
    /// ticket before other calls accept it (`200901` otherwise).
    pub async fn confirm_iam(&self, credential: &RaccoonCredential) -> Result<(), GatewayError> {
        let request = self
            .client
            .post(self.url(region::IAM_CONFIRM_PATH))
            .headers(self.headers(credential, "application/json"))
            .json(&serde_json::json!({}))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await.map(|_| ())
    }

    /// `POST /api/web/auth/v1/devices_current_heartbeat {}` — keep the bound
    /// device's session alive. Read-mostly: the upstream only bumps last-seen.
    pub async fn heartbeat(&self, credential: &RaccoonCredential) -> Result<Value, GatewayError> {
        let request = self
            .client
            .post(self.url(region::HEARTBEAT_PATH))
            .headers(self.headers_with_device(
                credential,
                "application/json",
                &credential.device_id(),
            ))
            .json(&serde_json::json!({}))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    /// `POST /api/web/desktop/v1/login/points/grant {}` — the desktop login
    /// bonus claim. Returns `data.granted`. A write: only called when the
    /// provider opted into `checkin.claim_enabled`.
    pub async fn claim_desktop_grant(
        &self,
        credential: &RaccoonCredential,
    ) -> Result<bool, GatewayError> {
        let request = self
            .client
            .post(self.url(region::DESKTOP_GRANT_PATH))
            .headers(self.headers_with_device(
                credential,
                "application/json",
                &credential.device_id(),
            ))
            .json(&serde_json::json!({}))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = self.send_json(request).await?;
        let data = value.get("data").unwrap_or(&value);
        Ok(data
            .get("granted")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    /// POST chat/completions and return the JSON body (non-streaming).
    pub async fn post_chat_json(
        &self,
        credential: &RaccoonCredential,
        body: &Value,
    ) -> Result<Value, GatewayError> {
        let request = self
            .client
            .post(self.url(region::CHAT_PATH))
            .headers(self.headers_with_device(
                credential,
                "application/json",
                &credential.device_id(),
            ))
            .json(body)
            .timeout(self.timeout);
        self.send_json(request).await
    }

    /// Open the SSE stream. A JSON error envelope returned with HTTP 200 is
    /// classified here so the caller only ever sees a stream.
    pub async fn open_stream(
        &self,
        credential: &RaccoonCredential,
        body: &Value,
    ) -> Result<reqwest::Response, GatewayError> {
        let response = self
            .client
            .post(self.url(region::CHAT_PATH))
            .headers(self.headers_with_device(
                credential,
                "text/event-stream",
                &credential.device_id(),
            ))
            .json(body)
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
            return Err(wrap_status(status, &body));
        }
        if content_type.contains("application/json") {
            let value = limited_json(response).await?;
            let text = value.to_string();
            let mut error =
                GatewayError::new(classify_body(&text), format!("Raccoon error: {text}"));
            if let Some(backoff) = super::events::risk_backoff(&text, Some(200)) {
                error = error.retry_after(backoff);
            }
            return Err(error);
        }
        Ok(response)
    }

    async fn send_json(&self, request: reqwest::RequestBuilder) -> Result<Value, GatewayError> {
        let response = request.send().await.map_err(classify_transport)?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = limited_body(response).await?;
            return Err(wrap_status(status, &body));
        }
        let value = limited_json(response).await?;
        // Business envelope: `{code, message, data}`. A non-zero `code` on a
        // 200 is a rejection (`200035` used code, `200901` IAM-confirm needed,
        // `14018` credits exhausted …); surfacing it here is what lets the auth
        // paths classify it instead of silently reading an empty `data`.
        if let Some(code) = value.get("code") {
            let nonzero = match code {
                Value::Number(number) => number.as_i64().map(|n| n != 0).unwrap_or(false),
                Value::String(text) => {
                    let trimmed = text.trim();
                    !trimmed.is_empty() && trimmed != "0"
                }
                _ => false,
            };
            if nonzero {
                let message = value
                    .get("message")
                    .or_else(|| value.get("msg"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let text = format!(
                    "code={} {message}",
                    value.get("code").unwrap_or(&Value::Null)
                );
                let mut error =
                    GatewayError::new(classify_body(&text), format!("Raccoon error: {text}"));
                if let Some(backoff) = super::events::risk_backoff(&text, Some(status)) {
                    error = error.retry_after(backoff);
                }
                return Err(error);
            }
        }
        Ok(value)
    }
}

/// One rotated access/refresh pair, straight from the upstream `refresh`.
#[derive(Debug, Clone)]
pub struct RefreshedPair {
    pub access_token: String,
    pub refresh_token: String,
    /// Access expiry (epoch seconds), `0` when unknown.
    pub expires_at: i64,
    /// The uid the upstream says this chain belongs to (a mismatch against the
    /// stored uid means the refresh token belongs to another account).
    pub uid: String,
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// Expiry as epoch **seconds**; the upstream reports millis, so normalise.
fn expires_at_field(value: &Value) -> i64 {
    for key in ["expires_at", "expiresAt", "expire_time", "expireTime"] {
        match value.get(key) {
            Some(Value::Number(number)) => {
                if let Some(raw) = number.as_i64() {
                    return normalise_millis(raw);
                }
            }
            Some(Value::String(text)) => {
                if let Ok(raw) = text.trim().parse::<i64>() {
                    return normalise_millis(raw);
                }
            }
            _ => {}
        }
    }
    // Fall back to the JWT `exp` when the body carried no explicit expiry.
    value
        .get("access_token")
        .and_then(Value::as_str)
        .map(|token| {
            super::credential::jwt_claims(token)
                .get("exp")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

/// Accepts either epoch seconds or epoch millis (the upstream mixes both
/// across endpoints) and always returns epoch seconds.
fn normalise_millis(value: i64) -> i64 {
    if value <= 0 {
        return 0;
    }
    if value < 100_000_000_000 {
        value
    } else {
        value / 1000
    }
}

/// `200901` / "iam_confirm" means the IAM ticket was issued but not confirmed.
fn is_iam_confirm_required(error: &GatewayError) -> bool {
    let text = error.message.to_ascii_lowercase();
    text.contains("200901") || text.contains("iam_confirm") || text.contains("iam confirm")
}

fn wrap_status(status: u16, body: &str) -> GatewayError {
    let kind = classify_status(status, body);
    let detail = summarize(body);
    let message = match kind {
        ErrorKind::AccountDisabled => {
            format!("Raccoon flagged this account (risk control){detail}")
        }
        ErrorKind::AuthExpired => {
            format!("Raccoon rejected the token; re-import from the browser{detail}")
        }
        ErrorKind::QuotaExhausted => format!("Raccoon reports exhausted points{detail}"),
        ErrorKind::RateLimited => format!("Raccoon rate limited the request{detail}"),
        ErrorKind::ModelUnavailable => format!("Raccoon rejected the request ({status}){detail}"),
        _ if status >= 500 => format!("Raccoon upstream error {status}{detail}"),
        _ => format!("Raccoon rejected the request ({status}){detail}"),
    };
    let mut error = GatewayError::new(kind, message).with_upstream_status(status);
    if let Some(backoff) = super::events::risk_backoff(body, Some(status)) {
        error = error.retry_after(backoff);
    }
    error
}

async fn limited_json(response: reqwest::Response) -> Result<Value, GatewayError> {
    let bytes = response.bytes().await.map_err(classify_transport)?;
    if bytes.len() > region::max_json_body() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Raccoon returned an oversized JSON body",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "Raccoon returned a body that is not JSON",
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
        GatewayError::new(ErrorKind::Timeout, "Raccoon request timed out")
    } else if error.is_connect() {
        GatewayError::new(ErrorKind::Transport, "Raccoon connection failed")
    } else {
        GatewayError::new(ErrorKind::Transport, "Raccoon request failed")
    }
}

fn summarize(body: &str) -> String {
    let text = body.trim();
    if text.is_empty() {
        return String::new();
    }
    let clipped: String = text.chars().filter(|c| !c.is_control()).take(160).collect();
    format!(": {clipped}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_onto_the_gateway_taxonomy() {
        assert_eq!(wrapped(401, ""), ErrorKind::AuthExpired);
        assert_eq!(wrapped(402, "insufficient"), ErrorKind::QuotaExhausted);
        assert_eq!(
            wrapped(429, "user_model_rate_limited"),
            ErrorKind::RateLimited
        );
        assert_eq!(wrapped(503, ""), ErrorKind::UpstreamServer);
        assert_eq!(wrapped(400, "bad"), ErrorKind::ModelUnavailable);
        assert_eq!(
            wrapped(429, r#"{"code":200108,"message":"存在异常调用"}"#),
            ErrorKind::RateLimited
        );
    }

    fn wrapped(status: u16, body: &str) -> ErrorKind {
        wrap_status(status, body).kind
    }
}
