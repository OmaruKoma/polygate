//! Raccoon credential normalization.
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/credential.py`,
//! captured 2026-12-05; refresh/IAM facts cross-checked against
//! `niyouqianma/workbuddy2api-hub` v2.7.3 `backend/wb_raccoon.py`
//! (`_refresh_once`, `_is_iam_token`, `SESSION_CAP_WINDOW`), 2026-12-16.
//!
//! The upstream has no API-key form: the credential is either a desktop-login
//! **access/refresh pair** or a browser-session JWT (`xhx_token`, ~30 days).
//! Import should be lenient — the operator may paste a bare JWT,
//! `{"access_token":"…"}` / `{"token":…}` / `{"xhx_token":…}`, a whole Cookie
//! header, or a JSON exported by the desktop client (`refresh_token` included).
//!
//! Refresh facts (measured by the reference implementation):
//! * a pair with a real `refresh_token` can rotate indefinitely **until the IAM
//!   session reaches ~30 days**; after that every refresh returns an
//!   already-nearly-expired ticket and the account must re-login. That terminal
//!   state is recorded as `session_capped` and never refreshed again;
//! * a 30-day IAM ticket (`iss` ending in `/iam`) has no refresh chain at all;
//! * `refresh_token == access_token` is a dirty value some exports contain.
//!
//! The chat request must carry a stable device id (`x-client-device-id`); an
//! account bound to one device that then presents an unbound/foreign session is
//! exactly what the upstream risk-control codes `200108`/`200109` catch. The id
//! is derived deterministically from the uid so it never changes per call, and
//! is kept ≤ 64 bytes (a longer value makes `devices_current_bind` fail with a
//! column-overflow `500`).

use std::fmt;

use serde_json::Value;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::accounts::Credential;
use crate::error::GatewayError;

/// Accepted input key names, in priority order.
const TOKEN_KEYS: &[&str] = &["access_token", "token", "jwt", "xhx_token"];

#[derive(Clone, PartialEq, Eq)]
pub struct RaccoonCredential {
    pub access_token: String,
    /// Rotating refresh token from the desktop login exchange. Empty for a
    /// browser-session JWT imported without one (those re-import manually).
    pub refresh_token: String,
    pub uid: String,
    /// Access expiry (epoch seconds); `0` means unknown.
    pub expires_at: i64,
    /// Refresh-token expiry (epoch seconds), when the exchange reported one.
    pub refresh_expires_at: i64,
    /// Set when a refresh came back valid for < 5 minutes: the IAM session has
    /// reached its ~30-day ceiling and refreshing cannot extend it any more
    /// (mirrors `session_capped` in the reference implementation). Never
    /// refreshed again; the operator re-logs in.
    pub session_capped: bool,
    /// The device this session is actually bound to, as reported by the
    /// upstream `user_info.trusted_device.device_id`. This is the identity the
    /// upstream itself recorded at login; a synthesized value presents as
    /// "a bound device with a foreign session" and trips risk code 200109.
    /// Empty when unknown (then a stable per-uid derivation is used).
    pub device_id: String,
    /// The trusted device's upstream session id (`web...`). Informational.
    pub session_id: String,
}

impl fmt::Debug for RaccoonCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RaccoonCredential")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("uid", &self.uid)
            .field("expires_at", &self.expires_at)
            .field("refresh_expires_at", &self.refresh_expires_at)
            .field("session_capped", &self.session_capped)
            .field("device_id", &self.device_id)
            .field("session_id", &self.session_id)
            .finish()
    }
}

impl Drop for RaccoonCredential {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

/// The `session_capped` window: a refresh that mints a token valid for less
/// than this is the IAM session's terminal state, not a fresh grant.
pub const SESSION_CAP_WINDOW_SECONDS: i64 = 300;

impl RaccoonCredential {
    pub fn from_credential(credential: &Credential) -> Result<Self, GatewayError> {
        let value = credential.to_json();
        Self::from_value(value)
    }

    pub fn from_value(value: &Value) -> Result<Self, GatewayError> {
        let token = first_string(value, TOKEN_KEYS)
            .or_else(|| {
                value
                    .get("cookie")
                    .and_then(Value::as_str)
                    .and_then(token_from_cookie)
            })
            .ok_or_else(|| {
                GatewayError::auth_invalid(
                    "Raccoon credential has no xhx_token; paste the value or a Cookie header",
                )
            })?;
        let token = token.trim().to_string();
        if token.is_empty() {
            return Err(GatewayError::auth_invalid("Raccoon token is empty"));
        }
        let claims = jwt_claims(&token);
        let uid = first_string(value, &["uid", "user_id", "sub"])
            .or_else(|| {
                claims
                    .get("sub")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .or_else(|| {
                claims
                    .get("uid")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let expires_at = value
            .get("expires_at")
            .and_then(Value::as_i64)
            .or_else(|| claims.get("exp").and_then(Value::as_i64))
            .unwrap_or(0);
        Ok(Self {
            access_token: token,
            refresh_token: first_string(value, &["refresh_token", "refreshToken"])
                .unwrap_or_default(),
            uid,
            expires_at,
            refresh_expires_at: value
                .get("refresh_expires_at")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            session_capped: value
                .get("session_capped")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            device_id: first_string(value, &["device_id", "deviceId"]).unwrap_or_default(),
            session_id: first_string(value, &["session_id", "sessionId"]).unwrap_or_default(),
        })
    }

    /// Record the upstream-reported trusted device. Called after an import probe
    /// so later chats reuse the identity the account is actually bound to.
    pub fn with_device(mut self, device_id: String, session_id: String) -> Self {
        if !device_id.trim().is_empty() {
            self.device_id = device_id.trim().to_string();
        }
        if !session_id.trim().is_empty() {
            self.session_id = session_id.trim().to_string();
        }
        self
    }

    /// The identity to send on chat/heartbeat: the upstream-reported bound
    /// device when known, otherwise a stable per-uid derivation. Never a random
    /// value — changing device per call is itself a risk signal.
    pub fn effective_device_id(&self) -> String {
        if !self.device_id.trim().is_empty() {
            return self.device_id.trim().to_string();
        }
        derive_device_id(&self.uid)
    }
    /// Alias for [`effective_device_id`]: prefers the bound device, falls back
    /// to the per-uid derivation only when the import did not learn it.
    pub fn device_id(&self) -> String {
        self.effective_device_id()
    }

    /// True when the access token is known to be expired.
    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at > 0 && now >= self.expires_at
    }

    /// True when the access token expires inside `skew` seconds, or when its
    /// lifetime is unknown (an unknown lifetime is refreshed once rather than
    /// sent blind).
    pub fn needs_refresh(&self, now: i64, skew_seconds: i64) -> bool {
        self.expires_at <= 0 || now.saturating_add(skew_seconds) >= self.expires_at
    }

    /// A usable refresh token exists, the access token is not a 30-day IAM
    /// ticket (those carry no rotation), and the refresh chain has not been
    /// marked as capped.
    pub fn can_refresh(&self) -> bool {
        !self.session_capped
            && !self.refresh_token.trim().is_empty()
            && !is_iam_token(&self.access_token)
            && self.refresh_token.trim() != self.access_token.trim()
    }

    /// Signed JSON for persistence. Includes the rotation material so a restart
    /// (or another process) can refresh without a re-login.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "uid": self.uid,
            "expires_at": self.expires_at,
            "refresh_expires_at": self.refresh_expires_at,
            "session_capped": self.session_capped,
            "device_id": self.device_id,
            "session_id": self.session_id,
        })
    }

    /// Non-fatal freshness note for the admin UI.
    pub fn expiry_note(&self, now: i64) -> Option<String> {
        if self.expires_at <= 0 {
            return None;
        }
        let left = self.expires_at - now;
        if left <= 0 {
            Some("Raccoon token is past its recorded expiry; re-import from the browser".into())
        } else if left < 3 * 86_400 {
            Some(format!("Raccoon token expires in {}h", left / 3600))
        } else {
            None
        }
    }
}

/// Deterministic device id of the shape `dev<hex16>-<uuid>`, always ≤ 64 bytes
/// (56 here). Same uid → same id, across processes and restarts.
pub fn derive_device_id(uid: &str) -> String {
    let seed = format!(
        "raccoon-device:{}",
        if uid.is_empty() { "anonymous" } else { uid }
    );
    let digest = Sha256::digest(seed.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let head = &digest[..16];
    let tail = &digest[16..48];
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &tail[0..8],
        &tail[8..12],
        &tail[12..16],
        &tail[16..20],
        &tail[20..32]
    );
    format!("dev{head}-{uuid}")
}

fn first_string(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(text) = value.get(*key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text.to_string());
            }
        }
    }
    None
}

/// Pull `xhx_token` out of a whole Cookie header or a bare `xhx_token=…` string.
pub fn token_from_cookie(raw: &str) -> Option<String> {
    for chunk in raw.split(';') {
        let mut parts = chunk.trim().splitn(2, '=');
        let name = parts.next().unwrap_or_default().trim();
        let value = parts.next().unwrap_or_default();
        if name == "xhx_token" && !value.trim().is_empty() {
            return Some(value.trim().to_string());
        }
    }
    None
}

/// Pull `(device_id, session_id)` from a `user_info` body's `trusted_device`.
/// Both are empty when the field is absent (older accounts before any bind).
pub fn trusted_device(value: &Value) -> (String, String) {
    let td = value
        .pointer("/data/trusted_device")
        .unwrap_or(&Value::Null);
    let device = td
        .get("device_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let session = td
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    (device, session)
}

/// True for a 30-day IAM ticket (`iss` ends with `/iam`): it carries no refresh
/// rotation, so it is imported as-is and re-imported when it dies.
pub fn is_iam_token(token: &str) -> bool {
    let claims = jwt_claims(token);
    claims
        .get("iss")
        .and_then(Value::as_str)
        .map(|iss| {
            iss.trim_end_matches('/')
                .to_ascii_lowercase()
                .ends_with("/iam")
        })
        .unwrap_or(false)
}

/// Decode the middle segment of a JWT without verifying the signature. Returns
/// an empty map when the token is not a well-formed JWT.
pub fn jwt_claims(token: &str) -> Value {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 || parts[1].is_empty() {
        return Value::Null;
    }
    use base64::Engine;
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    // Tolerate padding/standard-alphabet variants.
    let segment = parts[1].replace('-', "+").replace('_', "/");
    let decoded = engine
        .decode(segment.trim_end_matches('='))
        .ok()
        .or_else(|| {
            base64::engine::general_purpose::STANDARD
                .decode(segment.trim_end_matches('='))
                .ok()
        });
    match decoded {
        Some(bytes) => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn credential(value: Value) -> Credential {
        Credential::from_value(value)
    }

    #[test]
    fn a_bare_token_is_accepted() {
        let parsed = RaccoonCredential::from_credential(&credential(json!({
            "access_token": "eyJhbGciOi.eyJ1aWQiOiJ1LTkifQ.sig"
        })))
        .expect("parse");
        assert!(parsed.access_token.starts_with("eyJ"));
    }

    #[test]
    fn a_whole_cookie_yields_the_token() {
        let parsed = RaccoonCredential::from_credential(&credential(json!({
            "cookie": "user_id=abc; xhx_token=eyJ0b2tlbg.sig; other=1"
        })))
        .expect("parse");
        assert_eq!(parsed.access_token, "eyJ0b2tlbg.sig");
    }

    #[test]
    fn jwt_claims_supply_uid_and_expiry() {
        // base64url of {"sub":"u-7","exp":1800000000}
        let claims = jwt_claims("x.eyJzdWIiOiJ1LTciLCJleHAiOjE4MDAwMDAwMDB9.y");
        assert_eq!(claims.get("sub").and_then(Value::as_str), Some("u-7"));
        assert_eq!(
            claims.get("exp").and_then(Value::as_i64),
            Some(1_800_000_000)
        );
    }

    #[test]
    fn a_credential_without_a_token_is_rejected() {
        let error = RaccoonCredential::from_credential(&credential(json!({"uid": "u"})))
            .expect_err("no token");
        assert_eq!(error.kind, crate::error::ErrorKind::AuthInvalid);
    }

    #[test]
    fn the_device_id_is_stable_and_within_the_column_limit() {
        let a = derive_device_id("u-1");
        let b = derive_device_id("u-1");
        assert_eq!(a, b);
        assert!(a.starts_with("dev"));
        assert!(a.len() <= 64, "{} chars", a.len());
        assert_ne!(derive_device_id("u-1"), derive_device_id("u-2"));
    }

    #[test]
    fn the_upstream_bound_device_wins_over_the_derivation() {
        // A stored bound device id is what the account is actually known by;
        // the derived value would look foreign and trip 200109.
        let cred = RaccoonCredential::from_credential(&credential(json!({
            "access_token": "t",
            "uid": "u-1",
            "device_id": "dev661e0f47fa0c97-bound-abc",
            "session_id": "web661e0f47...",
        })))
        .expect("parse");
        assert_eq!(cred.effective_device_id(), "dev661e0f47fa0c97-bound-abc");
        assert_eq!(cred.session_id, "web661e0f47...");
        // The derivation is only the fallback; it must differ from the bound id
        // for the same uid, proving the two are not conflated.
        assert_ne!(cred.effective_device_id(), derive_device_id("u-1"));
    }

    #[test]
    fn without_a_bound_device_the_derivation_is_used() {
        let cred = RaccoonCredential::from_credential(&credential(json!({
            "access_token": "t",
            "uid": "u-9",
        })))
        .expect("parse");
        assert!(cred.device_id.is_empty());
        assert_eq!(cred.effective_device_id(), derive_device_id("u-9"));
    }

    #[test]
    fn trusted_device_extracts_from_a_user_info_body() {
        let body = json!({
            "data": {"trusted_device": {
                "device_id": "dev661e0f47fa0c97-x",
                "session_id": "web-1",
                "bound": true
            }}
        });
        assert_eq!(
            trusted_device(&body),
            ("dev661e0f47fa0c97-x".to_string(), "web-1".to_string())
        );
        assert_eq!(trusted_device(&json!({})), (String::new(), String::new()));
    }

    #[test]
    fn expiry_notes_only_appear_close_to_expiry() {
        let mut cred =
            RaccoonCredential::from_credential(&credential(json!({"access_token": "t"})))
                .expect("parse");
        assert!(cred.expiry_note(1_000).is_none());
        cred.expires_at = 1_000 + 3_600;
        assert!(cred.expiry_note(1_000).is_some_and(|n| n.contains("1h")));
    }
}
