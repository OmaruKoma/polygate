//! Loomy (iFlytek) desktop browser authorization (callback-paste, PKCE).
//!
//! Evidence, decompiled from the official client 2.0.0
//! (`C:\Program Files\Loomy\resources\app\src\application\browser-login-service.js`,
//! `src/adapters/auth/{workspace-client,auth-client}.js` and
//! `src/adapters/models/core-fetch.js`, 2026-12-09):
//!
//! 1. `POST https://loomy.xunfei.cn/api/auth/desktop/requests`
//!    `{clientId, redirectUri, state, codeChallenge, codeChallengeMethod}` →
//!    `{request_id, authorizeUrl, expiresIn}`. No cookie needed.
//! 2. Browser signs in at `authorizeUrl`; the callback is
//!    `loomy-desktop://auth/callback?code=…&state=…&request_id=…` — a custom
//!    scheme, so the operator pastes the address-bar link back.
//! 3. `POST /api/auth/desktop/token {requestId, code, codeVerifier, clientId,
//!    redirectUri}` → website session **cookies** (Set-Cookie).
//! 4. `POST /api/workspace/auth/model-session {}` **with those cookies** →
//!    `{data:{session}}`. THAT 32-char session is the model-gateway bearer.
//!
//! So a website login does yield the model session (verified: without a cookie
//! `model-session` answers `401 UNAUTHENTICATED`, and the resulting session
//! drives `https://loomyad.xunfei.cn/api/v1/models`). Nothing is fabricated:
//! a missing code, a state mismatch, or a rejected exchange aborts the flow.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroize;

use crate::error::{ErrorKind, GatewayError};

use super::region;

const CLIENT_ID: &str = "loomy-desktop";
const REDIRECT_URI: &str = "loomy-desktop://auth/callback";
const REQUESTS_PATH: &str = "/api/auth/desktop/requests";
const TOKEN_PATH: &str = "/api/auth/desktop/token";
const MODEL_SESSION_PATH: &str = "/api/workspace/auth/model-session";

/// Secrets held (encrypted) between the authorize redirect and the pasted
/// callback: the PKCE verifier + the anti-CSRF state + the upstream requestId.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginSecrets {
    pub code_verifier: String,
    pub state: String,
    pub request_id: String,
}

impl Drop for LoginSecrets {
    fn drop(&mut self) {
        self.code_verifier.zeroize();
        self.state.zeroize();
        self.request_id.zeroize();
    }
}

#[derive(Debug, Clone)]
pub struct LoginStart {
    pub authorize_url: String,
    pub secrets: LoginSecrets,
}

/// The model-gateway session recovered after the exchange.
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub session: String,
    pub userid: String,
}

impl Drop for LoginOutcome {
    fn drop(&mut self) {
        self.session.zeroize();
    }
}

fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64_url(&bytes)
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    URL_SAFE_NO_PAD.encode(bytes)
}

fn code_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    base64_url(Sha256::digest(verifier.as_bytes()).as_slice())
}

fn client_header() -> HeaderValue {
    HeaderValue::from_static(region::CLIENT_NAME)
}
/// Step 1: create the login request and return the authorize URL.
pub async fn begin(client: &reqwest::Client, base: &str) -> Result<LoginStart, GatewayError> {
    let code_verifier = random_token();
    let challenge = code_challenge(&code_verifier);
    let state = random_token();
    let url = format!("{}{}", base.trim_end_matches('/'), REQUESTS_PATH);
    let body = serde_json::json!({
        "clientId": CLIENT_ID,
        "redirectUri": REDIRECT_URI,
        "state": state,
        "codeChallenge": challenge,
        "codeChallengeMethod": "S256",
    });
    let mut headers = HeaderMap::new();
    headers.insert(HeaderName::from_static("x-loomy-client"), client_header());
    let response = client
        .post(&url)
        .headers(headers)
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, USER_AGENT_DEFAULT)
        .body(body.to_string())
        .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS))
        .send()
        .await
        .map_err(transport)?;
    let value = read_envelope(response).await?;
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    let request_id = data
        .get("requestId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let authorize_url = data
        .get("authorizeUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if request_id.is_empty() || authorize_url.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Loomy login request returned no requestId/authorizeUrl",
        ));
    }
    Ok(LoginStart {
        authorize_url,
        secrets: LoginSecrets {
            code_verifier,
            state,
            request_id,
        },
    })
}

const USER_AGENT_DEFAULT: &str = "loomy-desktop/2.0.0";

/// Parse the pasted `loomy-desktop://auth/callback?code&state&request_id` link.
/// Returns `(code, state, request_id)` (the latter two optional in the raw link
/// but checked by the caller against the stored flow).
pub fn parse_callback(
    raw: &str,
    expected_state: &str,
    expected_request_id: &str,
) -> Result<String, GatewayError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "paste the callback link from the browser address bar",
        ));
    }
    if !raw.starts_with("loomy-desktop://") {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "paste the loomy-desktop:// auth callback link",
        ));
    }
    let url = url::Url::parse(raw).map_err(|_| {
        GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted callback link is not valid",
        )
    })?;
    if url.host_str() != Some("auth") || url.path() != "/callback" {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted link is not a Loomy login callback",
        ));
    }
    let mut code = String::new();
    let mut state = String::new();
    let mut request_id = String::new();
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = value.into_owned(),
            "state" => state = value.into_owned(),
            "request_id" | "requestId" => request_id = value.into_owned(),
            _ => {}
        }
    }
    if state != expected_state || request_id != expected_request_id {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted callback does not belong to this login; start a new one",
        ));
    }
    let code = code.trim().to_string();
    if code.is_empty() || code.len() > 4096 {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted link carries no usable authorization code",
        ));
    }
    Ok(code)
}

/// Steps 3+4: exchange the code for website cookies, then use those cookies to
/// mint the model-gateway session.
pub async fn exchange(
    client: &reqwest::Client,
    base: &str,
    secrets: &LoginSecrets,
    code: &str,
) -> Result<LoginOutcome, GatewayError> {
    let cookie_header = exchange_cookies(client, base, secrets, code).await?;
    model_session(client, base, &cookie_header).await
}

/// Step 3: POST desktop/token, collect the `Set-Cookie` jar into one header.
async fn exchange_cookies(
    client: &reqwest::Client,
    base: &str,
    secrets: &LoginSecrets,
    code: &str,
) -> Result<String, GatewayError> {
    let url = format!("{}{}", base.trim_end_matches('/'), TOKEN_PATH);
    let body = serde_json::json!({
        "requestId": secrets.request_id,
        "code": code,
        "codeVerifier": secrets.code_verifier,
        "clientId": CLIENT_ID,
        "redirectUri": REDIRECT_URI,
    });
    let mut headers = HeaderMap::new();
    headers.insert(HeaderName::from_static("x-loomy-client"), client_header());
    let response = client
        .post(&url)
        .headers(headers)
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, USER_AGENT_DEFAULT)
        .body(body.to_string())
        .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS))
        .send()
        .await
        .map_err(transport)?;
    // Collect cookies before consuming the body.
    let mut jar: Vec<String> = Vec::new();
    for value in response.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(text) = value.to_str() {
            if let Some(pair) = text.split(';').next() {
                let pair = pair.trim();
                if !pair.is_empty() && !pair.eq_ignore_ascii_case("") {
                    jar.push(pair.to_string());
                }
            }
        }
    }
    // The token body is not needed directly (the session comes from step 4),
    // but a non-2xx / success:false must be surfaced.
    let value = read_envelope(response).await?;
    if value.get("success").and_then(Value::as_bool) == Some(false) {
        return Err(GatewayError::new(
            ErrorKind::AuthExpired,
            "Loomy rejected the login code; start a new login",
        ));
    }
    if jar.is_empty() {
        // No Set-Cookie means the token exchange could not establish a website
        // session; step 4 would only get UNAUTHENTICATED.
        return Err(GatewayError::new(
            ErrorKind::AuthExpired,
            "Loomy token exchange returned no website session cookie",
        ));
    }
    Ok(jar.join("; "))
}

/// Step 4: `POST /api/workspace/auth/model-session` with the cookies.
async fn model_session(
    client: &reqwest::Client,
    base: &str,
    cookie_header: &str,
) -> Result<LoginOutcome, GatewayError> {
    let url = format!("{}{}", base.trim_end_matches('/'), MODEL_SESSION_PATH);
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::COOKIE,
        HeaderValue::from_str(cookie_header).map_err(|_| {
            GatewayError::new(
                ErrorKind::BadRequest,
                "the recovered cookie jar is unusable",
            )
        })?,
    );
    headers.insert(HeaderName::from_static("x-loomy-client"), client_header());
    let response = client
        .post(&url)
        .headers(headers)
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, USER_AGENT_DEFAULT)
        .body("{}")
        .timeout(Duration::from_secs(region::JSON_TIMEOUT_SECONDS))
        .send()
        .await
        .map_err(transport)?;
    let value = read_envelope(response).await?;
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    let session = data
        .get("session")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if session.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Loomy model-session returned no session",
        ));
    }
    let userid = data
        .get("userId")
        .and_then(Value::as_str)
        .or_else(|| data.get("userid").and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(LoginOutcome { session, userid })
}

async fn read_envelope(response: reqwest::Response) -> Result<Value, GatewayError> {
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(transport)?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if status == 401 || status == 403 {
        return Err(GatewayError::new(
            ErrorKind::AuthExpired,
            "Loomy authentication expired; start a new login",
        ));
    }
    if value.get("success").and_then(Value::as_bool) == Some(false) {
        let code = value.get("code").and_then(Value::as_str).unwrap_or("ERROR");
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("Loomy rejected the request ({code})"),
        ));
    }
    if !(200..300).contains(&status) {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            format!("Loomy returned HTTP {status}"),
        ));
    }
    Ok(value)
}

fn transport(error: reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        GatewayError::new(ErrorKind::Timeout, "Loomy login request timed out")
    } else {
        GatewayError::new(ErrorKind::Transport, "Loomy login request failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_the_s256_of_the_verifier() {
        let verifier = "abc123";
        let expected = code_challenge(verifier);
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        use sha2::{Digest, Sha256};
        assert_eq!(
            expected,
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()).as_slice())
        );
    }

    #[test]
    fn a_deep_link_is_parsed_and_bound() {
        let code = parse_callback(
            "loomy-desktop://auth/callback?code=zn2NrY&state=st&request_id=rid",
            "st",
            "rid",
        )
        .expect("parse");
        assert_eq!(code, "zn2NrY");
    }

    #[test]
    fn a_mismatched_state_or_request_is_rejected() {
        assert!(parse_callback(
            "loomy-desktop://auth/callback?code=c&state=other&request_id=rid",
            "st",
            "rid"
        )
        .is_err());
        assert!(parse_callback(
            "loomy-desktop://auth/callback?code=c&state=st&request_id=other",
            "st",
            "rid"
        )
        .is_err());
    }

    #[test]
    fn a_wrong_scheme_or_empty_is_rejected() {
        assert!(parse_callback("office-raccoon://auth/callback?code=c", "s", "r").is_err());
        assert!(parse_callback("", "s", "r").is_err());
    }
}
