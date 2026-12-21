//! JoyCode browser authorization (callback-paste shape).
//!
//! Evidence, decompiled from the JoyCode desktop client
//! (`resources/app.asar`, 2026-12-09): the client's own login starts a loopback
//! HTTP server and the JD SSO page redirects back to
//! `http://127.0.0.1:<authPort>/?pt_key=…&authKey=…&tenant=…&loginType=…`.
//! Because `pt_key` rides the **query string**, the operator can copy the
//! address bar instead of the client having to receive it in-process — the same
//! paste shape CodeArts/TRAE use, and the reason this adapter needs no listener.
//!
//! The authorize page is
//! `https://joycode.jd.com/login/?ideAppName=JoyCode&fromIde=ide&redirect=0&authPort=<port>&authKey=<key>&jcid=<uuid>`.
//! `authKey` binds the callback to this attempt (the client compares it and
//! rejects a mismatch), so it is a fresh per-flow random value.
//!
//! No credential is fabricated: a missing `pt_key` aborts the flow.

use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::config::Region;
use crate::error::{ErrorKind, GatewayError};

use super::region;

pub const LOGIN_HOST: &str = "https://joycode.jd.com";
pub const LOGIN_PATH: &str = "/login/";
const AUTH_KEY_LEN: usize = 24;

/// Secret material held (encrypted) between the authorize redirect and the
/// pasted callback: the `authKey` the callback must echo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginSecrets {
    pub auth_key: String,
    /// The exact callback port embedded in the authorize URL. Only used for the
    /// operator's address bar; the gateway does not listen on it.
    pub callback_port: u16,
}

#[derive(Debug, Clone)]
pub struct LoginStart {
    pub authorize_url: String,
    pub secrets: LoginSecrets,
}

/// A credential recovered from the pasted callback query.
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub pt_key: String,
    pub tenant: Option<String>,
    pub login_type: Option<String>,
}

/// A random hex `authKey` (the client uses `randomBytes(24).toString("hex")`).
fn random_auth_key() -> String {
    let mut bytes = [0u8; AUTH_KEY_LEN];
    rand::thread_rng().fill(&mut bytes);
    hex::encode(bytes)
}

/// A port for the address bar. The gateway never binds it; the value only has to
/// be a plausible loopback port so the JD page builds a well-formed redirect.
fn callback_port() -> u16 {
    40_000 + (rand::thread_rng().gen_range(0u16..20_000))
}

/// Build the authorize URL. `port` is cosmetic (see [`callback_port`]).
pub fn begin(port: u16) -> LoginStart {
    let auth_key = random_auth_key();
    let jcid = uuid::Uuid::new_v4().to_string();
    let url = format!(
        "{LOGIN_HOST}{LOGIN_PATH}?ideAppName=JoyCode&fromIde=ide&redirect=0&authPort={port}&authKey={auth_key}&jcid={jcid}"
    );
    LoginStart {
        authorize_url: url,
        secrets: LoginSecrets {
            auth_key,
            callback_port: port,
        },
    }
}

/// Convenience wrapper with a random port.
pub fn begin_with_random_port() -> LoginStart {
    begin(callback_port())
}

/// Parse the pasted callback: either the whole
/// `http://127.0.0.1:<port>/?pt_key=…&authKey=…` URL or the bare `pt_key`.
///
/// Returns `(pt_key, tenant, login_type, auth_key)`. The `authKey` (when the
/// URL carries one) is checked by the caller against the flow's stored value.
pub fn code_from_callback(
    raw: &str,
    expected_auth_key: &str,
) -> Result<(String, Option<String>, Option<String>), GatewayError> {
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
        let mut pt_key = None;
        let mut tenant = None;
        let mut login_type = None;
        let mut auth_key = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "pt_key" | "ptKey" => pt_key = Some(value.into_owned()),
                "tenant" => tenant = Some(value.into_owned()),
                "loginType" | "login_type" => login_type = Some(value.into_owned()),
                "authKey" => auth_key = Some(value.into_owned()),
                _ => {}
            }
        }
        let pt_key = pt_key.ok_or_else(|| {
            GatewayError::new(
                ErrorKind::BadRequest,
                "the pasted URL has no `pt_key` parameter",
            )
        })?;
        // The upstream compares `authKey`; a mismatched paste is another login.
        if let Some(auth_key) = auth_key {
            if !auth_key.is_empty() && auth_key != expected_auth_key {
                return Err(GatewayError::new(
                    ErrorKind::BadRequest,
                    "the pasted callback does not belong to this login; start a new one",
                ));
            }
        }
        let pt_key = pt_key.trim().to_string();
        if pt_key.is_empty() || pt_key.len() > 4096 {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "the pasted value is not a usable pt_key",
            ));
        }
        return Ok((pt_key, tenant, login_type));
    }
    // A bare pt_key is accepted for friction-free pasting.
    if raw.len() > 4096 || raw.contains(char::is_whitespace) {
        return Err(GatewayError::new(
            ErrorKind::BadRequest,
            "the pasted value is not a usable pt_key",
        ));
    }
    Ok((raw.to_string(), None, None))
}

/// JoyCode is a single CN deployment.
pub fn supported(region: Region) -> bool {
    region::supported(region)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authorize_url_carries_the_client_params() {
        let start = begin(33741);
        let url = url::Url::parse(&start.authorize_url).expect("url");
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs.get("ideAppName").map(String::as_str), Some("JoyCode"));
        assert_eq!(pairs.get("fromIde").map(String::as_str), Some("ide"));
        assert_eq!(pairs.get("authPort").map(String::as_str), Some("33741"));
        assert_eq!(
            pairs.get("authKey").map(String::as_str),
            Some(start.secrets.auth_key.as_str())
        );
        // 24 random bytes → 48 hex chars.
        assert_eq!(start.secrets.auth_key.len(), 48);
    }

    #[test]
    fn a_pasted_callback_yields_the_pt_key() {
        let auth = random_auth_key();
        let url = format!(
            "http://127.0.0.1:33741/?pt_key=PTKEY123&authKey={auth}&tenant=JD&loginType=PIN_JD_CLOUD"
        );
        let (pt_key, tenant, login_type) = code_from_callback(&url, &auth).expect("parse");
        assert_eq!(pt_key, "PTKEY123");
        assert_eq!(tenant.as_deref(), Some("JD"));
        assert_eq!(login_type.as_deref(), Some("PIN_JD_CLOUD"));
    }

    #[test]
    fn a_pasted_callback_from_another_login_is_rejected() {
        let url = "http://127.0.0.1:33741/?pt_key=PTKEY123&authKey=someone-else";
        let error = code_from_callback(url, "expected-key").expect_err("reject");
        assert_eq!(error.kind, ErrorKind::BadRequest);
    }

    #[test]
    fn a_bare_pt_key_is_accepted() {
        let (pt_key, tenant, login_type) = code_from_callback("  PTKEY  ", "any").expect("parse");
        assert_eq!(pt_key, "PTKEY");
        assert_eq!(tenant, None);
        assert_eq!(login_type, None);
    }

    #[test]
    fn an_empty_or_missing_value_is_rejected() {
        assert!(code_from_callback("   ", "k").is_err());
        assert!(code_from_callback("http://127.0.0.1:1/", "k").is_err());
        assert!(code_from_callback("has space", "k").is_err());
    }
}
