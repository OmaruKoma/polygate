//! Lingxi (灵犀AI助手) web authorization: QR scan and SMS login.
//!
//! Evidence, decompiled from the official web app
//! (`https://ai.soho.komect.com/app/assets/nodeAccess-*.js`, 2026-12-09) and
//! confirmed live against the endpoints:
//!
//! * **QR scan** (recommended; the desktop client uses the same `cardSso*`
//!   calls, so the resulting chain carries the model channel):
//!   1. `POST /ai/llm/agent/user/cardSsoCreateQrCode {platform:"web",
//!      agent_code:"lingxiclaw"}` → `{uuid, qr_code_url, qr_code_base64,
//!      expire, poll_interval_ms}`. **No login required.** Live 200.
//!   2. Poll `POST /ai/llm/agent/user/cardSsoStatus {uuid}` → `{state,
//!      state_desc, msisdn_mask, login?}`. `state` ∈ {-3,-1,0,1,2}; on `2`
//!      the body carries `login.{access_token, refresh_token,
//!      access_token_expires_at, refresh_token_expires_at}` — the SAME chain
//!      the model gateway uses.
//!
//! * **SMS**:
//!   1. `POST /ai/llm/agent/user/agentSendSmsCode {phone}`.
//!   2. `POST /ai/llm/agent/user/agentSmsLogin {phone, sms_code, platform:"web",
//!      agent_code:"lingxiclaw", device_uid:"default"}` → `data.{access_token,
//!      refresh_token, *_expires_at, user}`.
//!
//!   **Caveat:** `docs`/`credential.rs` record that an SMS-login chain may carry
//!   no model channel (`model_not_supported`). The admin flow probes the
//!   catalogue before storing, so a channel-less chain is rejected rather than
//!   silently saved. QR scan is the path with a verified model channel.
//!
//! Nothing is fabricated: a missing code, an expired QR or a rejected login
//! aborts the flow.

use std::time::Duration;

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::region;

/// The `agent_code` the web/desktop client sends.
pub const AGENT_CODE: &str = "lingxiclaw";

/// A created QR: what the panel shows and what the status poll keys on.
#[derive(Debug, Clone)]
pub struct QrChallenge {
    pub uuid: String,
    pub qr_code_url: String,
    pub qr_code_base64: String,
    pub expire_seconds: i64,
    pub poll_interval_ms: i64,
}

/// The token chain recovered from a successful login.
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub access_token: String,
    pub refresh_token: String,
    pub access_expires_at: i64,
    pub refresh_expires_at: i64,
    /// Phone (masked or full) for display; never sent upstream.
    pub account: String,
}

impl Drop for LoginOutcome {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

fn url(base: &str, path: &str) -> String {
    format!(
        "{}{}{}",
        base.trim_end_matches('/'),
        region::AGENT_PATH,
        path
    )
}

async fn post_json(
    client: &reqwest::Client,
    base: &str,
    path: &str,
    body: Value,
) -> Result<Value, GatewayError> {
    let request = client
        .post(url(base, path))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json")
        .body(body.to_string())
        .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS));
    let response = request.send().await.map_err(transport)?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(transport)?;
    if !(200..300).contains(&status) {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("Lingxi login returned HTTP {status}"),
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "Lingxi login returned a body that is not JSON",
        )
    })
}

fn transport(error: reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        GatewayError::new(ErrorKind::Timeout, "Lingxi login request timed out")
    } else {
        GatewayError::new(ErrorKind::Transport, "Lingxi login request failed")
    }
}

/// Envelope check: `{code:0, message, data}`. A non-zero `code` is a business
/// error the flow must surface.
fn envelope(value: &Value) -> Result<&Value, GatewayError> {
    let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Lingxi login rejected");
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            message.chars().take(200).collect::<String>(),
        ));
    }
    Ok(value.get("data").unwrap_or(&Value::Null))
}

/// Create a login QR (no session required).
pub async fn create_qr(client: &reqwest::Client, base: &str) -> Result<QrChallenge, GatewayError> {
    let value = post_json(
        client,
        base,
        "/cardSsoCreateQrCode",
        serde_json::json!({"platform": "web", "agent_code": AGENT_CODE}),
    )
    .await?;
    let data = envelope(&value)?;
    let uuid = data
        .get("uuid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let qr_code_url = data
        .get("qr_code_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let qr_code_base64 = data
        .get("qr_code_base64")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if uuid.is_empty() || (qr_code_url.is_empty() && qr_code_base64.is_empty()) {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Lingxi createQrCode returned no uuid/qr image",
        ));
    }
    Ok(QrChallenge {
        uuid,
        qr_code_url,
        qr_code_base64,
        expire_seconds: data.get("expire").and_then(Value::as_i64).unwrap_or(300),
        poll_interval_ms: data
            .get("poll_interval_ms")
            .and_then(Value::as_i64)
            .unwrap_or(1500),
    })
}

/// One poll of the QR status. `Some(outcome)` when the scan confirmed (state 2);
/// `None` while pending. An expired/unknown uuid is a terminal `BadRequest`.
pub async fn poll_qr(
    client: &reqwest::Client,
    base: &str,
    uuid: &str,
) -> Result<Option<LoginOutcome>, GatewayError> {
    let value = post_json(
        client,
        base,
        "/cardSsoStatus",
        serde_json::json!({ "uuid": uuid }),
    )
    .await?;
    let data = envelope(&value)?;
    let state = data.get("state").and_then(Value::as_i64).unwrap_or(0);
    if state != 2 {
        // -3: expired/not found, -1: rejected, 0: waiting, 1: scanned-not-confirmed.
        if state == -3 {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "the login QR expired; refresh to get a new one",
            ));
        }
        return Ok(None);
    }
    let login = data.get("login").cloned().unwrap_or(Value::Null);
    let account = data
        .get("msisdn_mask")
        .and_then(Value::as_str)
        .or_else(|| login.get("phone").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    outcome_from_login(&login, account).map(Some)
}

/// Send an SMS code to `phone`.
pub async fn send_sms_code(
    client: &reqwest::Client,
    base: &str,
    phone: &str,
) -> Result<(), GatewayError> {
    let value = post_json(
        client,
        base,
        "/agentSendSmsCode",
        serde_json::json!({ "phone": phone, "agent_code": AGENT_CODE }),
    )
    .await?;
    envelope(&value)?;
    Ok(())
}

/// Complete an SMS login with the received code.
pub async fn sms_login(
    client: &reqwest::Client,
    base: &str,
    phone: &str,
    sms_code: &str,
) -> Result<LoginOutcome, GatewayError> {
    let value = post_json(
        client,
        base,
        "/agentSmsLogin",
        serde_json::json!({
            "phone": phone,
            "sms_code": sms_code,
            "platform": "web",
            "agent_code": AGENT_CODE,
            "device_uid": "default",
        }),
    )
    .await?;
    let data = envelope(&value)?;
    // The web branch stores `data.access_token/refresh_token/...` directly.
    let account = data
        .get("user")
        .and_then(|u| u.get("phone"))
        .and_then(Value::as_str)
        .or_else(|| data.get("phone").and_then(Value::as_str))
        .unwrap_or(phone)
        .to_string();
    outcome_from_login(data, account)
}

fn outcome_from_login(login: &Value, account: String) -> Result<LoginOutcome, GatewayError> {
    let access_token = login
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let refresh_token = login
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if access_token.is_empty() || refresh_token.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Lingxi login returned no token chain",
        ));
    }
    Ok(LoginOutcome {
        access_token,
        refresh_token,
        access_expires_at: login
            .get("access_token_expires_at")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        refresh_expires_at: login
            .get("refresh_token_expires_at")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        account,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{spawn_server, Reply};

    fn base(server: &crate::test_support::Server) -> String {
        server.base_url.clone()
    }

    #[tokio::test]
    async fn create_qr_reads_the_challenge() {
        let server = spawn_server(|_| {
            Reply::json(
                200,
                serde_json::json!({
                    "code": 0,
                    "data": {"uuid": "u1", "qr_code_url": "https://x/qr", "qr_code_base64": "b64", "expire": 300, "poll_interval_ms": 1500}
                })
                .to_string(),
            )
        })
        .await;
        let qr = create_qr(&reqwest::Client::new(), &base(&server))
            .await
            .expect("qr");
        assert_eq!(qr.uuid, "u1");
        assert_eq!(qr.qr_code_url, "https://x/qr");
        assert_eq!(qr.poll_interval_ms, 1500);
    }

    #[tokio::test]
    async fn poll_returns_none_until_confirmed_then_the_chain() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let h = std::sync::Arc::clone(&hits);
        let server = spawn_server(move |_| {
            let n = h.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Reply::json(200, serde_json::json!({"code":0,"data":{"state":0,"state_desc":"waiting"}}).to_string())
            } else {
                Reply::json(200, serde_json::json!({"code":0,"data":{"state":2,"msisdn_mask":"138****0000","login":{"access_token":"a","refresh_token":"r","access_token_expires_at":100,"refresh_token_expires_at":200}}}).to_string())
            }
        }).await;
        let client = reqwest::Client::new();
        assert!(poll_qr(&client, &base(&server), "u1")
            .await
            .expect("poll1")
            .is_none());
        let outcome = poll_qr(&client, &base(&server), "u1")
            .await
            .expect("poll2")
            .expect("confirmed");
        assert_eq!(outcome.access_token, "a");
        assert_eq!(outcome.refresh_token, "r");
        assert_eq!(outcome.account, "138****0000");
    }

    #[tokio::test]
    async fn expired_qr_is_terminal() {
        let server = spawn_server(|_| {
            Reply::json(
                200,
                serde_json::json!({"code":0,"data":{"state":-3}}).to_string(),
            )
        })
        .await;
        let err = poll_qr(&reqwest::Client::new(), &base(&server), "u1").await;
        assert!(err.is_err());
    }

    #[tokio::test]
    async fn sms_login_returns_the_chain() {
        let server = spawn_server(|req| {
            if req.path().ends_with("agentSendSmsCode") {
                Reply::json(200, serde_json::json!({"code":0,"data":null}).to_string())
            } else {
                Reply::json(200, serde_json::json!({"code":0,"data":{"access_token":"sa","refresh_token":"sr","access_token_expires_at":1,"refresh_token_expires_at":2,"user":{"phone":"139****1111"}}}).to_string())
            }
        })
        .await;
        let client = reqwest::Client::new();
        send_sms_code(&client, &base(&server), "13900001111")
            .await
            .expect("send");
        let outcome = sms_login(&client, &base(&server), "13900001111", "123456")
            .await
            .expect("login");
        assert_eq!(outcome.access_token, "sa");
        assert_eq!(outcome.account, "139****1111");
    }

    #[tokio::test]
    async fn a_business_error_code_is_surfaced() {
        let server = spawn_server(|_| {
            Reply::json(
                200,
                serde_json::json!({"code":1015,"message":"短信验证码错误","data":null}).to_string(),
            )
        })
        .await;
        let err = sms_login(
            &reqwest::Client::new(),
            &base(&server),
            "13800000000",
            "000000",
        )
        .await;
        assert!(err.is_err());
        assert!(err.unwrap_err().message.contains("验证码"));
    }
}
