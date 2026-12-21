//! Comate autowork HTTP client: catalogue, handshake, execute (SSE).

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Value};

use crate::error::{ErrorKind, GatewayError};

use super::credential::ComateCredential;
use super::events::{classify_envelope, classify_transport};
use super::region;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct ComateHttp {
    client: reqwest::Client,
    host: String,
    handshake_timeout: Duration,
}

impl std::fmt::Debug for ComateHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComateHttp")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl ComateHttp {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            host: region::HOST.to_string(),
            handshake_timeout: Duration::from_secs(region::HANDSHAKE_TIMEOUT_SECONDS),
        }
    }

    /// Tests only.
    pub fn with_host(client: reqwest::Client, host: impl Into<String>) -> Self {
        let mut http = Self::new(client);
        http.host = host.into().trim_end_matches('/').to_string();
        http
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    fn headers(&self, credential: &ComateCredential, accept: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(&credential.license) {
            headers.insert(HeaderName::from_static("login-name"), value.clone());
            headers.insert(HeaderName::from_static("uuap-login-name"), value);
        }
        headers.insert(
            HeaderName::from_static("x-source"),
            HeaderValue::from_static("COMATE"),
        );
        headers.insert(
            HeaderName::from_static("plugin-version"),
            HeaderValue::from_static("zulucli-4.13.0"),
        );
        headers.insert(
            HeaderName::from_static("x-skip-fcnap"),
            HeaderValue::from_static("yes"),
        );
        headers.insert(ACCEPT, HeaderValue::from_static(accept));
        headers.insert(USER_AGENT, HeaderValue::from_static(region::CLIENT_UA));
        if accept == "application/json" {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        headers
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}{}", self.host, region::API_PREFIX, path)
    }

    fn catalog_url(&self) -> String {
        format!("{}{}", self.host, region::CATALOG_PATH)
    }

    /// `POST /api/v2/api/models/available` (read-only catalogue probe).
    /// Measured 2026-12-07: GET answers `{"status":"INTERNAL_SERVER_ERROR"}`;
    /// the desktop body (`username/type/rootRepo/...`) is required. Success is
    /// `{"status":"OK","data":{"reason":"PASS","models":[…]}}`.
    pub async fn models(&self, credential: &ComateCredential) -> Result<Value, GatewayError> {
        let body = json!({
            "username": credential.license,
            "type": "ZULU",
            "rootRepo": "",
            "submodules": [],
            "zuluVersion": region::IDE_VERSION,
            "source": "cli",
            "ideType": region::IDE,
        });
        let request = self
            .client
            .post(self.catalog_url())
            .headers(self.headers(credential, "application/json"))
            .body(body.to_string())
            .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
        let value = self.send_json(request).await?;
        // A non-OK status with a null data object is a business error, not a
        // catalogue (measured: `{"status":"INTERNAL_SERVER_ERROR",…}`).
        let ok = value
            .get("status")
            .and_then(Value::as_str)
            .map(|status| status.eq_ignore_ascii_case("ok"))
            .unwrap_or(true);
        if !ok {
            return Err(classify_envelope(200, &value.to_string()));
        }
        Ok(value)
    }

    /// Create a conversation; returns its id.
    pub async fn create_conversation(
        &self,
        credential: &ComateCredential,
        agent_id: u32,
    ) -> Result<i64, GatewayError> {
        let body = json!({
            "username": credential.license,
            "ide": region::IDE,
            "ideVersion": region::IDE_VERSION,
            "pluginVersion": region::PLUGIN_VERSION,
            "agentId": agent_id,
        });
        let value = self
            .post_json(region::CONVERSATION_PATH, credential, &body)
            .await?;
        value
            .pointer("/data/id")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                GatewayError::new(
                    ErrorKind::UpstreamServer,
                    "Comate conversation response has no id",
                )
            })
    }

    /// Create a task inside one conversation; returns its id.
    pub async fn create_task(
        &self,
        credential: &ComateCredential,
        agent_name: &str,
        agent_id: u32,
        conversation_id: i64,
    ) -> Result<i64, GatewayError> {
        let body = json!({
            "agentInfo": {
                "isProjectAgent": false,
                "agentName": agent_name,
                "canInvokeAgents": false
            },
            "agentId": agent_id,
            "conversationId": conversation_id,
            "username": credential.license,
            "ide": region::IDE,
            "ideVersion": region::IDE_VERSION,
            "pluginVersion": region::PLUGIN_VERSION,
        });
        let value = self.post_json(region::TASK_PATH, credential, &body).await?;
        value
            .pointer("/data/taskId")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                GatewayError::new(
                    ErrorKind::UpstreamServer,
                    "Comate task response has no taskId",
                )
            })
    }

    /// Open the execute SSE stream. `body` is the exact payload (already
    /// carrying conversation/task ids).
    pub async fn open_execute(
        &self,
        credential: &ComateCredential,
        body: &[u8],
    ) -> Result<reqwest::Response, GatewayError> {
        let request = self
            .client
            .post(self.url(region::EXECUTE_PATH))
            .headers(self.headers(credential, "text/event-stream"))
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_vec());
        let response = tokio::time::timeout(self.handshake_timeout, request.send())
            .await
            .map_err(|_| GatewayError::timeout("Comate execute did not answer in time"))?
            .map_err(|error| classify_transport(&error))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if status != 200 {
            let body = limited_body(response).await?;
            return Err(classify_envelope(status, &body));
        }
        if content_type.contains("application/json") {
            // A request-level rejection sent with 200 (measured on prompt
            // failures): classify it instead of pretending it is a stream.
            let value = limited_json(response).await?;
            return Err(classify_envelope(200, &value.to_string()));
        }
        Ok(response)
    }

    async fn post_json(
        &self,
        path: &str,
        credential: &ComateCredential,
        body: &Value,
    ) -> Result<Value, GatewayError> {
        let request = self
            .client
            .post(self.url(path))
            .headers(self.headers(credential, "application/json"))
            .body(body.to_string())
            .timeout(self.handshake_timeout);
        let value = self.send_json(request).await?;
        let code = value.get("code").and_then(|code| {
            code.as_i64()
                .or_else(|| code.as_str().and_then(|text| text.trim().parse().ok()))
        });
        if let Some(code) = code {
            if code != 200 && code != 0 {
                return Err(classify_envelope(200, &value.to_string()));
            }
        }
        Ok(value)
    }

    async fn send_json(&self, request: reqwest::RequestBuilder) -> Result<Value, GatewayError> {
        let response = request
            .send()
            .await
            .map_err(|error| classify_transport(&error))?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = limited_body(response).await?;
            return Err(classify_envelope(status, &body));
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
            "Comate returned an oversized JSON body",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "Comate returned a body that is not JSON",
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
