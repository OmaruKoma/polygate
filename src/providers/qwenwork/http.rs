//! QwenWork HTTP client: OAuth refresh, MaaS token minting, inference.
//!
//! Measured 2026-11-29:
//! * `POST https://qwenwork.cn/oauth2/token` (form, refresh grant) → new pair;
//! * `GET  https://gateway.qwenwork.cn/api/v1/userinfo` (Bearer) → identity;
//! * `GET  https://gateway.qwenwork.cn/api/desktop/chat-modes` → catalogue;
//! * `POST https://gateway.qwenwork.cn/api/desktop-sessions` (Bearer, `{}`) →
//!   `{access_token, base_url, ttl_ms, expires_at_ms}` — a MaaS token that the
//!   inference host accepts in `x-api-key`;
//! * inference: `POST {base_url}/v1/messages` (Anthropic) or
//!   `/v1/chat/completions` (OpenAI), both with that MaaS token.
//!
//! Minted tokens are cached per access token until shortly before `expires_at`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT,
};
use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::credential::QwenworkCredential;
use super::models::Dialect;
use super::region;

const CLIENT_UA: &str = concat!("polygate/", env!("CARGO_PKG_VERSION"));
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct MintedToken {
    token: String,
    base_url: String,
    expires_at: i64,
}

#[derive(Clone)]
pub struct QwenworkHttp {
    client: reqwest::Client,
    gateway_base: String,
    oauth_base: String,
    maas_default: String,
    timeout: Duration,
    minted: std::sync::Arc<Mutex<HashMap<String, MintedToken>>>,
    refreshed: std::sync::Arc<Mutex<HashMap<String, QwenworkCredential>>>,
}

impl std::fmt::Debug for QwenworkHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QwenworkHttp")
            .field("gateway", &self.gateway_base)
            .finish_non_exhaustive()
    }
}

impl QwenworkHttp {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            gateway_base: region::GATEWAY_BASE.to_string(),
            oauth_base: region::OAUTH_BASE.to_string(),
            maas_default: region::MAAS_DEFAULT_BASE.to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
            minted: Default::default(),
            refreshed: Default::default(),
        }
    }

    /// Tests only.
    pub fn with_bases(
        client: reqwest::Client,
        gateway: impl Into<String>,
        oauth: impl Into<String>,
        maas: impl Into<String>,
    ) -> Self {
        Self {
            client,
            gateway_base: gateway.into().trim_end_matches('/').to_string(),
            oauth_base: oauth.into().trim_end_matches('/').to_string(),
            maas_default: maas.into().trim_end_matches('/').to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
            minted: Default::default(),
            refreshed: Default::default(),
        }
    }

    fn bearer(&self, token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_UA));
        headers
    }

    /// Refresh the OAuth pair when the stored access token is expired.
    ///
    /// Refreshed pairs are cached in memory (keyed by the old refresh token) so
    /// repeated calls in one process do not hammer the OAuth endpoint. Callers
    /// that need the new pair persisted must re-import it; the admin panel
    /// shows the expiry.
    pub async fn ensure_fresh(
        &self,
        credential: &QwenworkCredential,
    ) -> Result<QwenworkCredential, GatewayError> {
        if !credential.needs_refresh() {
            return Ok(credential.clone());
        }
        if let Some(cached) = self
            .refreshed
            .lock()
            .ok()
            .and_then(|map| map.get(&credential.refresh_token).cloned())
        {
            if !cached.needs_refresh() {
                return Ok(cached);
            }
        }
        let refreshed = self.refresh(credential).await?;
        if let Ok(mut map) = self.refreshed.lock() {
            map.retain(|_, value| !value.needs_refresh());
            map.insert(credential.refresh_token.clone(), refreshed.clone());
        }
        Ok(refreshed)
    }

    pub async fn refresh(
        &self,
        credential: &QwenworkCredential,
    ) -> Result<QwenworkCredential, GatewayError> {
        let url = format!("{}{}", self.oauth_base, region::OAUTH_TOKEN_PATH);
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", credential.refresh_token.as_str()),
            ("client_id", region::OAUTH_CLIENT_ID),
        ];
        let response = self
            .client
            .post(url)
            .form(&form)
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(classify_transport)?;
        let status = response.status().as_u16();
        // The mint endpoint answers 201 Created.
        if !(200..300).contains(&status) {
            let body = limited_body(response).await?;
            return Err(classify_status(status, &body));
        }
        let value = limited_json(response).await?;
        let access_token = value
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if access_token.is_empty() {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "QwenWork refresh returned no access token",
            ));
        }
        let refresh_token = value
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| credential.refresh_token.clone());
        let expires_at = value
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|seconds| chrono::Utc::now().timestamp() + seconds)
            .unwrap_or(0);
        Ok(QwenworkCredential {
            access_token,
            refresh_token,
            expires_at,
        })
    }

    pub async fn userinfo(&self, credential: &QwenworkCredential) -> Result<Value, GatewayError> {
        let url = format!("{}{}", self.gateway_base, region::USERINFO_PATH);
        let request = self
            .client
            .get(url)
            .headers(self.bearer(&credential.access_token))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    pub async fn balance(&self, credential: &QwenworkCredential) -> Result<Value, GatewayError> {
        let url = format!("{}{}", self.gateway_base, region::BALANCE_PATH);
        let request = self
            .client
            .get(url)
            .headers(self.bearer(&credential.access_token))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    pub async fn catalog(&self, credential: &QwenworkCredential) -> Result<Value, GatewayError> {
        let url = format!("{}{}", self.gateway_base, region::CHAT_MODES_PATH);
        let request = self
            .client
            .get(url)
            .headers(self.bearer(&credential.access_token))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    /// MaaS token for inference, cached until shortly before expiry.
    pub async fn maas_token(
        &self,
        credential: &QwenworkCredential,
    ) -> Result<(String, String), GatewayError> {
        let key = credential.fingerprint();
        let now = chrono::Utc::now().timestamp();
        if let Some(minted) = self
            .minted
            .lock()
            .ok()
            .and_then(|map| map.get(&key).cloned())
        {
            if minted.expires_at - region::MINT_RENEW_MARGIN_SECONDS > now {
                return Ok((minted.token, minted.base_url));
            }
        }
        let url = format!("{}{}", self.gateway_base, region::MINT_PATH);
        let request = self
            .client
            .post(url)
            .headers(self.bearer(&credential.access_token))
            .header(CONTENT_TYPE, "application/json")
            .body("{}")
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = self.send_json(request).await?;
        let token = value
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if token.is_empty() {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "QwenWork mint returned no inference token",
            ));
        }
        let base_url = value
            .get("base_url")
            .and_then(Value::as_str)
            .filter(|base| base.starts_with("https://"))
            .unwrap_or(&self.maas_default)
            .trim_end_matches('/')
            .to_string();
        let expires_at = value
            .get("expires_at_ms")
            .and_then(Value::as_i64)
            .map(|millis| millis / 1000)
            .unwrap_or_else(|| now + 3600);
        if let Ok(mut map) = self.minted.lock() {
            map.retain(|_, value| value.expires_at > now);
            map.insert(
                key,
                MintedToken {
                    token: token.clone(),
                    base_url: base_url.clone(),
                    expires_at,
                },
            );
        }
        Ok((token, base_url))
    }

    fn inference_headers(&self, token: &str, accept: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(token) {
            headers.insert(HeaderName::from_static("x-api-key"), value);
        }
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static("2023-06-01"),
        );
        headers.insert(
            ACCEPT,
            HeaderValue::from_str(accept).unwrap_or_else(|_| HeaderValue::from_static("*/*")),
        );
        headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_UA));
        headers
    }

    fn dialect_path(dialect: Dialect) -> &'static str {
        match dialect {
            Dialect::Anthropic => region::ANTHROPIC_PATH,
            Dialect::OpenAi => region::OPENAI_PATH,
        }
    }

    pub async fn post_json(
        &self,
        credential: &QwenworkCredential,
        dialect: Dialect,
        body: &[u8],
    ) -> Result<Value, GatewayError> {
        let (token, base) = self.maas_token(credential).await?;
        let url = format!("{}{}", base, Self::dialect_path(dialect));
        let request = self
            .client
            .post(url)
            .headers(self.inference_headers(&token, "application/json"))
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .timeout(self.timeout);
        self.send_json(request).await
    }

    pub async fn open_stream(
        &self,
        credential: &QwenworkCredential,
        dialect: Dialect,
        body: &[u8],
    ) -> Result<reqwest::Response, GatewayError> {
        let (token, base) = self.maas_token(credential).await?;
        let url = format!("{}{}", base, Self::dialect_path(dialect));
        let response = self
            .client
            .post(url)
            .headers(self.inference_headers(&token, "text/event-stream"))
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
        if !(200..300).contains(&status) {
            let body = limited_body(response).await?;
            return Err(classify_status(status, &body));
        }
        if content_type.contains("application/json") {
            let value = limited_json(response).await?;
            return Err(classify_payload(&value));
        }
        Ok(response)
    }

    async fn send_json(&self, request: reqwest::RequestBuilder) -> Result<Value, GatewayError> {
        let response = request.send().await.map_err(classify_transport)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = limited_body(response).await?;
            return Err(classify_status(status, &body));
        }
        limited_json(response).await
    }
}

async fn limited_json(response: reqwest::Response) -> Result<Value, GatewayError> {
    let bytes = response.bytes().await.map_err(classify_transport)?;
    if bytes.len() > region::max_json_body() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "QwenWork returned an oversized JSON body",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "QwenWork returned a body that is not JSON",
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
        GatewayError::new(ErrorKind::Timeout, "QwenWork request timed out")
    } else {
        GatewayError::new(ErrorKind::Transport, "QwenWork request failed")
    }
}

fn classify_status(status: u16, body: &str) -> GatewayError {
    let detail = summarize(body);
    match status {
        401 | 403 => GatewayError::new(
            ErrorKind::AuthExpired,
            format!("QwenWork rejected the token; import a fresh one{detail}"),
        ),
        402 => GatewayError::new(
            ErrorKind::QuotaExhausted,
            format!("QwenWork reports exhausted credits{detail}"),
        ),
        404 => GatewayError::new(
            ErrorKind::ModelUnavailable,
            format!("QwenWork resource was not found{detail}"),
        ),
        429 => GatewayError::new(
            ErrorKind::RateLimited,
            format!("QwenWork rate limited{detail}"),
        ),
        status if status >= 500 => GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("QwenWork upstream error {status}{detail}"),
        ),
        status => GatewayError::new(
            ErrorKind::BadRequest,
            format!("QwenWork rejected the request ({status}){detail}"),
        ),
    }
}

fn classify_payload(value: &Value) -> GatewayError {
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("QwenWork answered with an error envelope");
    GatewayError::new(ErrorKind::UpstreamServer, summarize(message))
}

fn summarize(body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        return String::new();
    }
    let slice: String = body.chars().take(200).collect();
    format!(": {slice}")
}
