//! QwenWork (千问办公) browser authorization (authorization code + PKCE).
//!
//! Evidence, 2026-12-09 live probes against `https://qwenwork.cn`:
//!
//! * `GET /.well-known/openid-configuration` publishes
//!   `authorization_endpoint` (`/oauth2/auth`) and
//!   `token_endpoint` (`/auth/oauth/token`);
//! * `client_id=qwenwork-desktop-app` is a **public** client
//!   (`token_endpoint_auth_methods_supported` includes `none`), so the code
//!   exchange needs the PKCE verifier and no secret;
//! * the authorize endpoint pins the redirect to
//!   `http://127.0.0.1:<any port>/oauth/callback` — a different host
//!   (`localhost`), a different path or a non-loopback URL is rejected as
//!   `invalid_request`;
//! * `state` shorter than 8 characters is rejected (`invalid_state`).
//!
//! Because the callback is loopback-only and the gateway runs on a different
//! machine than the operator's browser, the flow is completed by **pasting the
//! address bar** back into the panel — the same shape CodeArts uses. The
//! gateway then exchanges the code for the OAuth pair and hands it to
//! `persist_qwenwork_session`, which probes the catalogue before storing.
//!
//! Nothing is fabricated: a missing code, a state mismatch or a rejected
//! exchange aborts the flow.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;
use zeroize::Zeroize;

use crate::error::{ErrorKind, GatewayError};

use super::region;

/// Secret material held (encrypted) between the authorize redirect and the
/// pasted callback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginSecrets {
    /// PKCE `code_verifier`; the token exchange needs it.
    pub code_verifier: String,
    /// The exact redirect URI sent to the authorize endpoint. The exchange must
    /// repeat it byte-for-byte or the upstream answers `invalid_grant`.
    pub redirect_uri: String,
    /// Opaque anti-CSRF value echoed in the callback query.
    pub state: String,
}

impl Drop for LoginSecrets {
    fn drop(&mut self) {
        self.code_verifier.zeroize();
        self.state.zeroize();
    }
}

#[derive(Debug, Clone)]
pub struct LoginStart {
    pub authorize_url: String,
    pub secrets: LoginSecrets,
}

/// The OAuth pair the token endpoint returns.
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds; `0` when the upstream omitted `expires_in`.
    pub expires_at: i64,
    /// Absolute `expires_at` of the refresh token, when reported.
    pub refresh_expires_at: i64,
}

impl Drop for LoginOutcome {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

/// Random URL-safe token of `bytes` entropy (`generate_token` style).
fn random_token(bytes: usize) -> String {
    use rand::RngCore;
    let mut buffer = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

/// Build a loopback redirect URI on a nominal port.
///
/// The upstream accepts any port but pins the host to the literal
/// `127.0.0.1` and the path to `/oauth/callback`; the browser never has to
/// reach this port, because the operator pastes the address bar back.
pub fn redirect_uri(port: u16) -> String {
    format!("http://127.0.0.1:{port}{}", region::CALLBACK_PATH)
}

/// Authorization client; the base is overridable so tests hit a mock server.
#[derive(Clone)]
pub struct QwenworkAuthClient {
    client: reqwest::Client,
    base: String,
}

impl std::fmt::Debug for QwenworkAuthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QwenworkAuthClient")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl QwenworkAuthClient {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            base: region::OAUTH_BASE.to_string(),
        }
    }

    /// Tests only: point authorize/token at one mock server.
    pub fn with_base(client: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            client,
            base: base.into().trim_end_matches('/').to_string(),
        }
    }

    /// Create the authorize URL and the secrets needed to finish the flow.
    ///
    /// `port` is only cosmetic: it is what the operator sees in the address bar,
    /// and the gateway does not listen on it.
    pub fn begin(&self, port: u16) -> LoginStart {
        let verifier = random_token(48);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        // The authorize endpoint rejects a `state` under 8 characters.
        let state = random_token(32);
        let redirect = redirect_uri(port);

        let mut url = url::Url::parse(&format!("{}{}", self.base, region::AUTHORIZE_PATH))
            .unwrap_or_else(|_| {
                url::Url::parse(&format!("{}{}", region::OAUTH_BASE, region::AUTHORIZE_PATH))
                    .expect("static QwenWork authorize URL")
            });
        url.query_pairs_mut()
            .append_pair("client_id", region::OAUTH_CLIENT_ID)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", region::SCOPE)
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");

        LoginStart {
            authorize_url: url.to_string(),
            secrets: LoginSecrets {
                code_verifier: verifier,
                redirect_uri: redirect,
                state,
            },
        }
    }

    /// Exchange the authorization code for the OAuth pair.
    ///
    /// Tries the authorization-code endpoint first, then the legacy
    /// refresh-token endpoint, so an endpoint move does not strand the flow.
    pub async fn exchange(
        &self,
        code: &str,
        secrets: &LoginSecrets,
    ) -> Result<LoginOutcome, GatewayError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", secrets.code_verifier.as_str()),
            ("redirect_uri", secrets.redirect_uri.as_str()),
            ("client_id", region::OAUTH_CLIENT_ID),
        ];
        let mut last = None;
        for path in [region::TOKEN_PATH, region::OAUTH_TOKEN_PATH] {
            let url = format!("{}{}", self.base, path);
            let response = match self
                .client
                .post(url)
                .form(&form)
                .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS))
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    last = Some(transport_error(error));
                    continue;
                }
            };
            let status = response.status().as_u16();
            let body = response.bytes().await.map_err(transport_error)?;
            let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            if !(200..300).contains(&status) {
                // `invalid_grant` is the expected answer for a stale/reused code.
                if let Some(description) = value.get("error_description").and_then(Value::as_str) {
                    last = Some(GatewayError::new(
                        ErrorKind::AuthExpired,
                        format!("QwenWork code exchange rejected: {description}"),
                    ));
                } else {
                    last = Some(GatewayError::new(
                        ErrorKind::UpstreamServer,
                        format!("QwenWork code exchange failed (HTTP {status})"),
                    ));
                }
                continue;
            }
            return outcome_from(value);
        }
        Err(last.unwrap_or_else(|| {
            GatewayError::new(ErrorKind::UpstreamServer, "QwenWork code exchange failed")
        }))
    }
}

/// Pull the authorization code out of a pasted callback URL.
///
/// Accepts a full `http://127.0.0.1:.../oauth/callback?code=…&state=…` URL; a
/// bare code is also accepted for friction-free pasting. The `state` is checked
/// by the caller against the flow's stored value.
pub fn code_from_callback(raw: &str) -> Result<(String, Option<String>), GatewayError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "paste the callback URL from the browser address bar",
        ));
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        let url = url::Url::parse(raw).map_err(|_| {
            GatewayError::new(
                ErrorKind::BadRequest,
                "the pasted callback URL is not valid",
            )
        })?;
        let mut code = None;
        let mut state = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "code" => code = Some(value.into_owned()),
                "state" => state = Some(value.into_owned()),
                "error" => {
                    return Err(GatewayError::new(
                        ErrorKind::BadRequest,
                        "the authorize page reported an error instead of a code",
                    ))
                }
                _ => {}
            }
        }
        let code = code.ok_or_else(|| {
            GatewayError::new(
                ErrorKind::BadRequest,
                "the pasted URL has no `code` parameter",
            )
        })?;
        if code.is_empty() || code.len() > 4096 {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "the pasted value is not a usable authorization code",
            ));
        }
        return Ok((code, state));
    }
    if raw.len() > 4096 || raw.contains(char::is_whitespace) {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted value is not a usable authorization code",
        ));
    }
    Ok((raw.to_string(), None))
}

/// Exchange the authorization code for the OAuth pair.
///
/// Tries the discovered token endpoint first, then the legacy `/oauth2/token`,
/// so a discovery failure does not strand the flow.
fn outcome_from(value: Value) -> Result<LoginOutcome, GatewayError> {
    let access_token = value
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let refresh_token = value
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if access_token.is_empty() || refresh_token.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "QwenWork code exchange returned no OAuth pair",
        ));
    }
    let now = chrono::Utc::now().timestamp();
    let expires_at = value
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|seconds| *seconds > 0)
        .map(|seconds| now + seconds)
        .unwrap_or(0);
    let refresh_expires_at = value
        .get("refresh_token_expires_in")
        .and_then(Value::as_i64)
        .filter(|seconds| *seconds > 0)
        .map(|seconds| now + seconds)
        .unwrap_or(0);
    Ok(LoginOutcome {
        access_token,
        refresh_token,
        expires_at,
        refresh_expires_at,
    })
}

fn transport_error(error: reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        GatewayError::new(ErrorKind::Timeout, "QwenWork code exchange timed out")
    } else {
        GatewayError::new(ErrorKind::Transport, "QwenWork code exchange failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authorize_url_carries_pkce_and_a_loopback_redirect() {
        let client = QwenworkAuthClient::new(reqwest::Client::new());
        let start = client.begin(8787);
        let url = url::Url::parse(&start.authorize_url).expect("url");
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs.get("client_id").map(String::as_str),
            Some(region::OAUTH_CLIENT_ID)
        );
        assert_eq!(pairs.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(
            pairs.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            pairs.get("redirect_uri").map(String::as_str),
            Some("http://127.0.0.1:8787/oauth/callback")
        );
        // The challenge must be the S256 of the stored verifier.
        let expected =
            URL_SAFE_NO_PAD.encode(Sha256::digest(start.secrets.code_verifier.as_bytes()));
        assert_eq!(
            pairs.get("code_challenge").map(String::as_str),
            Some(expected.as_str())
        );
        // `state` must be long enough for the upstream (>= 8 chars).
        assert!(pairs.get("state").map(String::len).unwrap_or(0) >= 8);
        assert_eq!(
            pairs.get("state").map(String::as_str),
            Some(start.secrets.state.as_str())
        );
    }

    #[test]
    fn a_pasted_callback_yields_the_code_and_state() {
        let (code, state) =
            code_from_callback("http://127.0.0.1:23534/oauth/callback?code=abc123&state=xyz")
                .expect("parse");
        assert_eq!(code, "abc123");
        assert_eq!(state.as_deref(), Some("xyz"));
    }

    #[test]
    fn a_bare_code_is_accepted() {
        let (code, state) = code_from_callback("  abc123  ").expect("parse");
        assert_eq!(code, "abc123");
        assert_eq!(state, None);
    }

    #[test]
    fn an_error_callback_is_rejected() {
        let error = code_from_callback("http://127.0.0.1/oauth/callback?error=access_denied")
            .expect_err("reject");
        assert_eq!(error.kind, ErrorKind::BadRequest);
    }

    #[test]
    fn an_empty_or_spaced_value_is_rejected() {
        assert!(code_from_callback("   ").is_err());
        assert!(code_from_callback("has space").is_err());
        assert!(code_from_callback("http://127.0.0.1/oauth/callback").is_err());
    }

    #[test]
    fn a_token_response_without_a_pair_is_rejected() {
        let error = outcome_from(serde_json::json!({"access_token": "a"})).expect_err("no refresh");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
        let outcome = outcome_from(serde_json::json!({
            "access_token": "a",
            "refresh_token": "r",
            "expires_in": 600,
        }))
        .expect("pair");
        assert!(outcome.expires_at > 0);
        assert_eq!(outcome.refresh_expires_at, 0);
    }
}
