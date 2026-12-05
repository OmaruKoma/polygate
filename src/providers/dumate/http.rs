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

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::credential::DumateCredential;
use super::error::{classify_http_status, classify_transport};
use super::region;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct DumateHttp {
    client: reqwest::Client,
    base: String,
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
            timeout: Duration::from_secs(region::REQUEST_TIMEOUT_SECONDS),
        }
    }

    /// Tests only.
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
            let body = limited_body(response).await?;
            return Err(classify_http_status(status, &body));
        }
        if content_type.contains("application/json") {
            // An error envelope sent as a 2xx (rare); classify it.
            let value = limited_json(response).await?;
            return Err(classify_http_status(status, &value.to_string()));
        }
        Ok(response)
    }

    /// Read the shared DuMate/Comate points ledger from the Baidu console.
    ///
    /// DuMate and Comate share one points ledger; the inference gateway has no
    /// balance endpoint, but the console does, authenticated by the console
    /// cookie. Same endpoint Comate uses.
    pub async fn quota_overview(&self, cookie: &str) -> Result<Value, GatewayError> {
        let url = format!(
            "{}{}?timezone=Asia/Shanghai&clientType=desktop&ignoreLoginBonus=true",
            region::CONSOLE_BASE,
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
            let body = limited_body(response).await?;
            return Err(classify_http_status(status, &body));
        }
        limited_json(response).await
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
