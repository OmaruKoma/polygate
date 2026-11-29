//! QwenWork credential normalization.
//!
//! The desktop client stores an OAuth access token (JWT) plus a refresh token
//! (`ory_rt_…`) in `auth-v2.dat` (Electron `safeStorage`: v10 + DPAPI on
//! Windows). `tools/qwenwork-extract.js` decrypts that file; this module only
//! consumes the resulting fields and never logs them.
//!
//! Access tokens live about 7 days, refresh tokens about 25. There is no
//! device identity on the wire: inference authenticates with a MaaS token
//! minted from the access token, so no fingerprint is stored or sent.

use std::fmt;

use zeroize::Zeroize;

use crate::accounts::Credential;
use crate::error::GatewayError;

#[derive(Clone, PartialEq, Eq)]
pub struct QwenworkCredential {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds; `0` means unknown.
    pub expires_at: i64,
}

impl fmt::Debug for QwenworkCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QwenworkCredential")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl Drop for QwenworkCredential {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl QwenworkCredential {
    pub fn from_credential(credential: &Credential) -> Result<Self, GatewayError> {
        let value = credential.to_json();
        let access_token = first_string(value, &["access_token", "token", "accessToken"])
            .ok_or_else(|| {
                GatewayError::auth_invalid(
                    "QwenWork credential has no OAuth access token; import one",
                )
            })?;
        let refresh_token =
            first_string(value, &["refresh_token", "refreshToken"]).ok_or_else(|| {
                GatewayError::auth_invalid("QwenWork credential has no refresh token")
            })?;
        if access_token.trim().is_empty() || refresh_token.trim().is_empty() {
            return Err(GatewayError::auth_invalid(
                "QwenWork tokens must not be empty",
            ));
        }
        let expires_at = value
            .get("expires_at")
            .or_else(|| value.get("expiresAt"))
            .and_then(value_as_seconds)
            .unwrap_or(0);
        Ok(Self {
            access_token: access_token.trim().to_string(),
            refresh_token: refresh_token.trim().to_string(),
            expires_at,
        })
    }

    /// True when the access token is expired (or expires within a minute).
    pub fn needs_refresh(&self) -> bool {
        self.expires_at > 0 && chrono::Utc::now().timestamp() + 60 >= self.expires_at
    }

    /// Stable, non-reversible cache key (first 16 hex of a SHA-256).
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::new_with_prefix(self.access_token.as_bytes()).finalize();
        hex::encode(digest)[..16].to_string()
    }

    /// Stable account identity: the refresh token outlives access-token
    /// rotation, so a re-import updates the same account.
    pub fn identity_fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::new_with_prefix(self.refresh_token.as_bytes()).finalize();
        hex::encode(digest)[..16].to_string()
    }

    /// JWT `exp` as a hint when the stored expiry is missing.
    pub fn jwt_expiry(&self) -> Option<i64> {
        let payload = self.access_token.split('.').nth(1)?;
        let bytes = base64url_decode(payload)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        value.get("exp").and_then(serde_json::Value::as_i64)
    }
}

fn value_as_seconds(value: &serde_json::Value) -> Option<i64> {
    // The desktop client stores ISO-8601 strings (`2026-12-06T07:14:47.365Z`).
    if let Some(text) = value.as_str() {
        return chrono::DateTime::parse_from_rfc3339(text.trim())
            .ok()
            .map(|instant| instant.timestamp());
    }
    let number = value.as_i64()?;
    // Tolerate millisecond values from the desktop client.
    Some(if number > 100_000_000_000 {
        number / 1000
    } else {
        number
    })
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    for byte in input.bytes() {
        if byte == b'=' {
            break;
        }
        let value = ALPHABET.iter().position(|candidate| *candidate == byte)? as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

fn first_string(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(text) = value.get(key).and_then(serde_json::Value::as_str) {
            return Some(text.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_oauth_pair_is_accepted_and_redacted() {
        let credential = Credential::from_value(json!({
            "access_token": "eyJhbGciOi.aaa.bbb",
            "refresh_token": "ory_rt_x",
            "expires_at": 1_796_541_284,
        }));
        let parsed = QwenworkCredential::from_credential(&credential).expect("credential");
        assert_eq!(parsed.expires_at, 1_796_541_284);
        let debug = format!("{parsed:?}");
        assert!(!debug.contains("ory_rt_x"));
        assert!(!debug.contains("eyJhbGciOi"));
    }

    #[test]
    fn milliseconds_are_normalized_to_seconds() {
        let credential = Credential::from_value(json!({
            "access_token": "a.b.c",
            "refresh_token": "r",
            "expiresAt": 1_796_541_284_000_i64,
        }));
        let parsed = QwenworkCredential::from_credential(&credential).expect("credential");
        assert_eq!(parsed.expires_at, 1_796_541_284);
    }

    #[test]
    fn an_iso_expiry_is_accepted() {
        let credential = Credential::from_value(json!({
            "token": "a.b.c",
            "refreshToken": "r",
            "expiresAt": "2026-12-06T07:14:47.365Z",
        }));
        let parsed = QwenworkCredential::from_credential(&credential).expect("credential");
        assert_eq!(parsed.expires_at, 1_796_541_287);
    }

    #[test]
    fn a_missing_refresh_token_is_rejected() {
        let credential = Credential::from_value(json!({"access_token": "a.b.c"}));
        let error = QwenworkCredential::from_credential(&credential).expect_err("reject");
        assert!(error.message.contains("refresh token"));
    }
}
