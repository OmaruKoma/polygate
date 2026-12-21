//! DuMate HTTP client: inference and model catalogue.
//!
//! Evidence: 2026-12-05 live. Every call is standard OpenAI over HTTPS with
//! `Authorization: Bearer <token>`; the two `X-Dumate-*` identifying headers are
//! sent when the operator imported them (a bearer-only call still answers 200,
//! but the client always carries them).
//!
//! The gateway is OpenAI-shaped: a non-2xx carries `{"error":{code,message}}`,
//! classified through [`super::error`].

use std::time::Duration;

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER, USER_AGENT,
};
use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::credential::DumateCredential;
use super::error::{classify_http_status, classify_transport};
use super::region;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
/// DuMate reports an account-level rate limit with this header, in milliseconds.
const GUARD_RETRY_AFTER_MS: &str = "guard-retry-after-ms";
/// Upstream header naming the real model behind an exposed alias.
const GW_REALMODEL: &str = "x-dumate-gw-realmodel";

#[derive(Clone)]
pub struct DumateHttp {
    client: reqwest::Client,
    base: String,
    /// Console origin (points + token mint). Tests point it at the mock server.
    console_base: String,
    timeout: Duration,
}

impl std::fmt::Debug for DumateHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DumateHttp")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl DumateHttp {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            base: region::GATEWAY_BASE.to_string(),
            console_base: region::CONSOLE_BASE.to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
        }
    }

    /// Tests only.
    pub fn with_base(client: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            client,
            base: base.into().trim_end_matches('/').to_string(),
            console_base: region::CONSOLE_BASE.to_string(),
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
        }
    }

    /// Tests only: route the console mint/points calls at the mock server too.
    pub fn with_console_base(mut self, base: impl Into<String>) -> Self {
        self.console_base = base.into().trim_end_matches('/').to_string();
        self
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn headers(&self, credential: &DumateCredential, accept: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer {}", credential.access_token)) {
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static(accept));
        headers.insert(USER_AGENT, HeaderValue::from_static(region::CLIENT_UA));
        if !credential.account_id.is_empty() {
            if let Ok(value) = HeaderValue::from_str(&credential.account_id) {
                headers.insert(
                    reqwest::header::HeaderName::from_static("x-dumate-account-id"),
                    value.clone(),
                );
                headers.insert(
                    reqwest::header::HeaderName::from_static("x-appbuilder-dumate-account-id"),
                    value,
                );
            }
        }
        if !credential.device_id.is_empty() {
            if let Ok(value) = HeaderValue::from_str(&credential.device_id) {
                headers.insert(
                    reqwest::header::HeaderName::from_static("x-dumate-device-id"),
                    value,
                );
            }
        }
        headers.insert(
            reqwest::header::HeaderName::from_static("x-dumate-prd-source"),
            HeaderValue::from_static("personal"),
        );
        headers
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}{}", self.base, region::GW_V1, path)
    }

    pub async fn models(&self, credential: &DumateCredential) -> Result<Value, GatewayError> {
        let request = self
            .client
            .get(self.url(region::MODELS_PATH))
            .headers(self.headers(credential, "application/json"))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    pub async fn chat_json(
        &self,
        credential: &DumateCredential,
        body: &[u8],
    ) -> Result<Value, GatewayError> {
        let request = self
            .client
            .post(self.url(region::CHAT_PATH))
            .headers(self.headers(credential, "application/json"))
            .body(body.to_vec())
            .timeout(self.timeout);
        self.send_json(request).await
    }

    /// The real model the upstream routed a completion to. DuMate answers
    /// `X-Dumate-Gw-Realmodel` (e.g. `glm-5` -> `glm-5.2`, `model-text` ->
    /// `deepseek-v4.1-flash-low-latency-1017`), which the catalogue cannot show
    /// because the exposed name is an alias. Read-only, best effort.
    pub async fn chat_json_with_real_model(
        &self,
        credential: &DumateCredential,
        body: &[u8],
    ) -> Result<(Value, Option<String>), GatewayError> {
        let request = self
            .client
            .post(self.url(region::CHAT_PATH))
            .headers(self.headers(credential, "application/json"))
            .body(body.to_vec())
            .timeout(self.timeout);
        let response = request
            .send()
            .await
            .map_err(|error| classify_transport(&error))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let retry = guard_retry_after(response.headers());
            let body = limited_body(response).await?;
            return Err(with_retry(classify_http_status(status, &body), retry));
        }
        let real_model = response
            .headers()
            .get(GW_REALMODEL)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        Ok((limited_json(response).await?, real_model))
    }

    pub async fn open_stream(
        &self,
        credential: &DumateCredential,
        body: &[u8],
    ) -> Result<reqwest::Response, GatewayError> {
        let response = self
            .client
            .post(self.url(region::CHAT_PATH))
            .headers(self.headers(credential, "text/event-stream"))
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
            let retry = guard_retry_after(response.headers());
            let body = limited_body(response).await?;
            return Err(with_retry(classify_http_status(status, &body), retry));
        }
        if content_type.contains("application/json") {
            // An error envelope sent as a 2xx (rare); classify it.
            let retry = guard_retry_after(response.headers());
            let value = limited_json(response).await?;
            return Err(with_retry(
                classify_http_status(status, &value.to_string()),
                retry,
            ));
        }
        Ok(response)
    }

    /// Mint (or re-mint) the `personal` gateway bearer from the console cookie
    /// session — the same call the desktop client makes at startup. Returns the
    /// bearer and its expiry (epoch seconds; `0` if the upstream omitted it).
    /// No refresh token and no rotation: the cookie is reusable, so this can be
    /// called again whenever the bearer nears expiry.
    pub async fn mint_token(&self, cookie: &str) -> Result<(String, i64), GatewayError> {
        let url = format!("{}{}", self.console_base, region::TOKEN_MINT_PATH);
        let request = self
            .client
            .get(url)
            .header(reqwest::header::COOKIE, cookie)
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(USER_AGENT, HeaderValue::from_static("Mozilla/5.0"))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = self.send_json(request).await?;
        let token = value
            .pointer("/result/token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if token.is_empty() {
            return Err(GatewayError::new(
                ErrorKind::AuthExpired,
                "DuMate console cookie did not yield a token; sign in again in the client",
            ));
        }
        let expires_at = value
            .pointer("/result/expired_at")
            .and_then(Value::as_str)
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|when| when.timestamp())
            .unwrap_or(0);
        Ok((token, expires_at))
    }

    /// Read the shared DuMate/Comate points ledger from the Baidu console.
    ///
    /// DuMate and Comate share one points ledger; the inference gateway has no
    /// balance endpoint, but the console does, authenticated by the console
    /// cookie. Same endpoint Comate uses.
    pub async fn quota_overview(&self, cookie: &str) -> Result<Value, GatewayError> {
        let url = format!(
            "{}{}?timezone=Asia/Shanghai&clientType=desktop&ignoreLoginBonus=true",
            self.console_base,
            region::QUOTA_OVERVIEW_PATH
        );
        let request = self
            .client
            .get(url)
            .header(reqwest::header::COOKIE, cookie)
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(USER_AGENT, HeaderValue::from_static(region::CLIENT_UA))
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        self.send_json(request).await
    }

    async fn send_json(&self, request: reqwest::RequestBuilder) -> Result<Value, GatewayError> {
        let response = request
            .send()
            .await
            .map_err(|error| classify_transport(&error))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let retry = guard_retry_after(response.headers());
            let body = limited_body(response).await?;
            return Err(with_retry(classify_http_status(status, &body), retry));
        }
        limited_json(response).await
    }
}

/// Account-level rate-limit wait from `Guard-Retry-After-Ms` (or `Retry-After`),
/// in whole seconds. DuMate's rate limit is per account, so this is how long the
/// scheduler must keep that account out of rotation.
fn guard_retry_after(headers: &HeaderMap) -> Option<u64> {
    if let Some(value) = headers
        .get(GUARD_RETRY_AFTER_MS)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        return Some(value.div_ceil(1000).max(1));
    }
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn with_retry(error: GatewayError, retry: Option<u64>) -> GatewayError {
    match retry {
        Some(seconds) => error.retry_after(seconds),
        None => error,
    }
}

async fn limited_json(response: reqwest::Response) -> Result<Value, GatewayError> {
    let bytes = response
        .bytes()
        .await
        .map_err(|error| classify_transport(&error))?;
    if bytes.len() > region::max_json_body() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "DuMate returned an oversized JSON body",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "DuMate returned a body that is not JSON",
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

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn guard_retry_after_ms_becomes_whole_seconds() {
        let map = headers(&[("Guard-Retry-After-Ms", "31400000")]);
        assert_eq!(guard_retry_after(&map), Some(31_400));
    }

    #[test]
    fn a_short_guard_value_rounds_up_to_one_second() {
        let map = headers(&[("Guard-Retry-After-Ms", "250")]);
        assert_eq!(guard_retry_after(&map), Some(1));
    }

    #[test]
    fn standard_retry_after_is_a_fallback() {
        let map = headers(&[("Retry-After", "120")]);
        assert_eq!(guard_retry_after(&map), Some(120));
    }

    #[test]
    fn no_headers_yield_no_hint() {
        assert_eq!(guard_retry_after(&HeaderMap::new()), None);
    }

    /// The `gpt-*` catalogue models answer 400 "required headers invalid" unless
    /// both the real device id and the `personal` product-source marker ride
    /// along; every other model accepts a bare bearer. Lock the pair in.
    #[test]
    fn the_device_and_source_headers_are_always_sent() {
        let http = DumateHttp::with_base(reqwest::Client::new(), "http://127.0.0.1:1");
        let credential = DumateCredential {
            access_token: "t".into(),
            account_id: "u1".into(),
            device_id: "1|windows.abc".into(),
            console_cookie: String::new(),
            expires_at: 0,
            region: crate::config::Region::Cn,
        };
        let map = http.headers(&credential, "application/json");
        assert_eq!(
            map.get("x-dumate-device-id").and_then(|v| v.to_str().ok()),
            Some("1|windows.abc")
        );
        assert_eq!(
            map.get("x-dumate-prd-source").and_then(|v| v.to_str().ok()),
            Some("personal")
        );
        assert_eq!(
            map.get("x-dumate-account-id").and_then(|v| v.to_str().ok()),
            Some("u1")
        );
    }

    /// Without a device id nothing is fabricated: the header is simply absent
    /// (a bearer-only import keeps working for non-gpt models).
    #[test]
    fn an_absent_device_id_sends_no_device_header() {
        let http = DumateHttp::with_base(reqwest::Client::new(), "http://127.0.0.1:1");
        let credential = DumateCredential {
            access_token: "t".into(),
            account_id: String::new(),
            device_id: String::new(),
            console_cookie: String::new(),
            expires_at: 0,
            region: crate::config::Region::Cn,
        };
        let map = http.headers(&credential, "application/json");
        assert!(map.get("x-dumate-device-id").is_none());
        assert_eq!(
            map.get("x-dumate-prd-source").and_then(|v| v.to_str().ok()),
            Some("personal")
        );
    }
}
