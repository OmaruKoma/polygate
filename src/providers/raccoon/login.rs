//! Raccoon (SenseTime 小浣熊) desktop browser authorization (callback-paste).
//!
//! Evidence, decompiled from the official client
//! (`C:\Program Files\@raccoonoffice-desktop\resources\app.asar`, 2026-12-09):
//!
//! * authorize page: `https://xiaohuanxiong.com/authorize?login_source=desktop&appname=办公小浣熊客户端`
//! * callback: `office-raccoon://auth/callback?code=<one-shot code>` — a custom
//!   scheme, so the operator copies the address bar instead of the gateway
//!   receiving it (same paste shape as CodeArts/TRAE/JoyCode);
//! * exchange: `POST https://xiaohuanxiong.com/api/web/auth/v1/login_with_authorization_code`
//!   `{authorization_code: <code>}` → `{code:0, data:{access_token, refresh_token, …}}`.
//!   A missing/used code answers `code:200035`.
//!
//! The returned `access_token` is the same browser-session JWT the provider
//! already consumes, so a successful flow feeds `RaccoonCredential::from_value`
//! unchanged. No credential is fabricated: a missing code or a rejected
//! exchange aborts the flow.

use std::time::Duration;

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};

use super::region;

pub const AUTH_HOST: &str = "https://xiaohuanxiong.com";
pub const AUTHORIZE_PATH: &str = "/authorize";
pub const EXCHANGE_PATH: &str = "/api/web/auth/v1/login_with_authorization_code";
/// The custom-scheme redirect the operator pastes back.
pub const DESKTOP_CALLBACK: &str = "office-raccoon://auth/callback";
const APPNAME: &str = "办公小浣熊客户端";

/// The authorize URL the operator opens. No network call is made.
pub fn authorize_url() -> String {
    format!(
        "{AUTH_HOST}{AUTHORIZE_PATH}?login_source=desktop&appname={}",
        url::form_urlencoded::byte_serialize(APPNAME.as_bytes()).collect::<String>()
    )
}

/// Pull the one-shot `code` out of a pasted
/// `office-raccoon://auth/callback?code=…` deep link, or accept a bare code.
pub fn code_from_callback(raw: &str) -> Result<String, GatewayError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "paste the callback link from the browser address bar",
        ));
    }
    if raw.starts_with("office-raccoon://") {
        let url = url::Url::parse(raw).map_err(|_| {
            GatewayError::new(
                ErrorKind::BadRequest,
                "the pasted callback link is not valid",
            )
        })?;
        if url.host_str() != Some("auth") || url.path() != "/callback" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "the pasted link is not a Raccoon login callback",
            ));
        }
        let code = url
            .query_pairs()
            .find(|(key, _)| key == "code")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        return validate_code(&code);
    }
    // Any other URL-shaped value (a scheme://... from another app) is not a
    // Raccoon callback; reject it rather than treating it as a bare code.
    if raw.contains("://") || raw.contains('/') {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "paste the office-raccoon:// auth callback link, not another URL",
        ));
    }
    if raw.contains(char::is_whitespace) {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted value is not a usable authorization code",
        ));
    }
    validate_code(raw)
}

fn validate_code(code: &str) -> Result<String, GatewayError> {
    let code = code.trim();
    if code.is_empty() || code.len() > 2048 {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted value is not a usable authorization code",
        ));
    }
    Ok(code.to_string())
}

/// The `access_token` (and optional refresh token) the exchange returns.
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub access_token: String,
    pub refresh_token: String,
}

impl Drop for LoginOutcome {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

/// Exchange the one-shot code for the session JWT. `base` is the auth host
/// (defaults to [`AUTH_HOST`]; tests point it at a mock).
pub async fn exchange(
    client: &reqwest::Client,
    base: &str,
    code: &str,
) -> Result<LoginOutcome, GatewayError> {
    let url = format!("{}{}", base.trim_end_matches('/'), EXCHANGE_PATH);
    let response = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&serde_json::json!({ "authorization_code": code }))
        .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS))
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                GatewayError::new(ErrorKind::Timeout, "Raccoon code exchange timed out")
            } else {
                GatewayError::new(ErrorKind::Transport, "Raccoon code exchange failed")
            }
        })?;
    let status = response.status().as_u16();
    let body = response.bytes().await.map_err(|_| {
        GatewayError::new(ErrorKind::Transport, "Raccoon code exchange body failed")
    })?;
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    // 200035 = authorization code not found / expired / used.
    if value.get("code").and_then(Value::as_i64) == Some(200035) {
        return Err(GatewayError::new(
            ErrorKind::AuthExpired,
            "Raccoon authorization code expired or was already used; start a new login",
        ));
    }
    if !(200..300).contains(&status) || value.get("code").and_then(Value::as_i64) != Some(0) {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("Raccoon rejected the code exchange (HTTP {status})"),
        ));
    }
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    let access_token = data
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if access_token.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Raccoon code exchange returned no access token",
        ));
    }
    let refresh_token = data
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(LoginOutcome {
        access_token,
        refresh_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authorize_url_carries_the_desktop_params() {
        let url = authorize_url();
        assert!(url.starts_with("https://xiaohuanxiong.com/authorize?"));
        assert!(url.contains("login_source=desktop"));
        assert!(url.contains("appname=%E5%8A%9E")); // percent-encoded 办…
    }

    #[test]
    fn a_deep_link_yields_the_code() {
        let code = code_from_callback("office-raccoon://auth/callback?code=ac_XSBzPmOYkV").unwrap();
        assert_eq!(code, "ac_XSBzPmOYkV");
    }

    #[test]
    fn a_bare_code_is_accepted() {
        assert_eq!(code_from_callback("  ac_ABC  ").unwrap(), "ac_ABC");
    }

    #[test]
    fn a_wrong_scheme_or_empty_is_rejected() {
        assert!(code_from_callback("loomy-desktop://auth/callback?code=x").is_err());
        assert!(code_from_callback("office-raccoon://other/callback?code=x").is_err());
        assert!(code_from_callback("office-raccoon://auth/callback").is_err());
        assert!(code_from_callback("   ").is_err());
        assert!(code_from_callback("has space").is_err());
    }

    #[test]
    fn desktop_callback_constant_matches() {
        assert_eq!(DESKTOP_CALLBACK, "office-raccoon://auth/callback");
    }
}
