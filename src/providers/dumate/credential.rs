//! DuMate credential normalization.
//!
//! A DuMate account is a `personal` gateway bearer (`Authorization: Bearer
//! <uuid>`) plus the two identifying values the desktop client carries:
//! `X-Dumate-Account-Id` (the Baidu user id) and `X-Dumate-Device-Id`. The
//! bearer is minted from the console cookie session and measured 2026-12-17 at
//! ~24 h (not the ~18 h the first reverse-engineering pass estimated); a mint
//! inside that window returns the same token unchanged, and only an expired
//! one is replaced. With the console cookie stored, the adapter re-mints
//! automatically; without it, expiry is reported for a manual re-import.
//!
//! Nothing is generated here: a missing bearer is an import error, never a
//! fabricated token.

use std::fmt;

use serde_json::{json, Map, Value};
use zeroize::Zeroize;

use crate::accounts::Credential;
use crate::config::Region;
use crate::error::GatewayError;

use super::region;

#[derive(Clone, PartialEq, Eq)]
pub struct DumateCredential {
    /// `Authorization: Bearer <token>` value (a bare uuid).
    pub access_token: String,
    /// `X-Dumate-Account-Id` — the Baidu user id. Optional but recommended.
    pub account_id: String,
    /// `X-Dumate-Device-Id` — the desktop device id (`device_info.node`'s
    /// `deriveDeviceID`, persisted at `qianfan_desk_xdg/data/sts/device_id.json`).
    /// Required by the `gpt-*` catalogue models (400 "required headers invalid"
    /// without it); other models ignore it.
    pub device_id: String,
    /// Console cookie header (shared Baidu points ledger with Comate). Optional;
    /// present enables the quota probe, absent leaves quota `unknown`.
    pub console_cookie: String,
    /// Access expiry (epoch seconds); `0` means unknown.
    pub expires_at: i64,
    pub region: Region,
}

impl fmt::Debug for DumateCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DumateCredential")
            .field("access_token", &"<redacted>")
            .field("account_id", &self.account_id)
            .field("device_id", &self.device_id)
            .field("console_cookie", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("region", &self.region)
            .finish()
    }
}

impl Drop for DumateCredential {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.console_cookie.zeroize();
    }
}

impl DumateCredential {
    pub fn from_credential(credential: &Credential, region: Region) -> Result<Self, GatewayError> {
        if !region::supported(region) {
            return Err(GatewayError::config(
                "DuMate is only supported on the CN region",
            ));
        }
        let value = credential.to_json();
        let access_token = first_string(value, "access_token")
            .or_else(|| first_string(value, "token"))
            .or_else(|| first_string(value, "bearer"))
            .ok_or_else(|| GatewayError::auth_invalid("DuMate credential has no access token"))?;
        if access_token.chars().any(char::is_whitespace) {
            return Err(GatewayError::auth_invalid(
                "DuMate access token must be a single token without whitespace",
            ));
        }
        let device_id = first_string(value, "device_id").unwrap_or_default();
        let account_id = first_string(value, "account_id")
            .or_else(|| first_string(value, "user_domain_id"))
            .unwrap_or_default();
        // The upstream is model-dependent here: `doubao-*` / `minimax-*` answer
        // 400 "required headers invalid" without the identifying set while
        // `glm-5` / `qwen4-max` accept a bare bearer. `device_id` cannot be
        // derived and `account_id` is what the client always carries, so both
        // are required on import: an account is never allowed to create a
        // request that some models reject.
        if device_id.is_empty() {
            return Err(GatewayError::auth_invalid(
                "DuMate credential has no device_id; import the seed produced by \
                 tools/dumate-extract.js (it carries the desktop device id)",
            ));
        }
        if account_id.is_empty() {
            return Err(GatewayError::auth_invalid(
                "DuMate credential has no account_id; re-import the seed produced by \
                 tools/dumate-extract.js",
            ));
        }
        Ok(Self {
            access_token,
            account_id,
            device_id,
            console_cookie: first_string(value, "console_cookie")
                .or_else(|| first_string(value, "dumate_cookie"))
                .or_else(|| first_string(value, "cookie"))
                .unwrap_or_default(),
            expires_at: i64_field(value, "expires_at").unwrap_or(0),
            region,
        })
    }

    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at > 0 && now >= self.expires_at
    }

    /// True only when the expiry is known and falls inside `skew_seconds`.
    ///
    /// An unknown expiry (`0`) does NOT trigger a refresh: the console mint is
    /// idempotent and returns the same bearer until it truly expires, so treating
    /// "unknown" as "refresh now" would cost one mint call per request. The
    /// extract tool always records `expires_at`, so this is the rare fallback.
    pub fn needs_refresh(&self, now: i64, skew_seconds: i64) -> bool {
        self.expires_at > 0 && now.saturating_add(skew_seconds) >= self.expires_at
    }

    /// Account hint for the admin list; the tail of a hash, never the token.
    pub fn fingerprint(&self) -> String {
        use sha2::digest::{Digest, FixedOutput};
        let mut hasher = sha2::Sha256::default();
        hasher.update(self.access_token.as_bytes());
        let digest = hasher.finalize_fixed();
        digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("access_token".into(), json!(self.access_token));
        if !self.account_id.is_empty() {
            map.insert("account_id".into(), json!(self.account_id));
        }
        if !self.device_id.is_empty() {
            map.insert("device_id".into(), json!(self.device_id));
        }
        if !self.console_cookie.is_empty() {
            map.insert("console_cookie".into(), json!(self.console_cookie));
        }
        map.insert("expires_at".into(), json!(self.expires_at));
        Value::Object(map)
    }

    /// Parse the seed the operator exports (`key=value` lines).
    ///
    /// Keys: `access_token` (required), `device_id` (required — the upstream
    /// gates every model on it), `account_id`, `expires_at` (epoch seconds).
    /// Comments/unknown keys are ignored so a seed with a header/notes still
    /// imports.
    pub fn from_seed(seed: &str) -> Result<Self, GatewayError> {
        let mut access_token = String::new();
        let mut account_id = String::new();
        let mut device_id = String::new();
        let mut console_cookie = String::new();
        let mut expires_at = 0i64;
        for line in seed.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "access_token" | "token" | "bearer" => access_token = value.to_string(),
                "account_id" | "user_domain_id" => account_id = value.to_string(),
                "device_id" => device_id = value.to_string(),
                "console_cookie" | "dumate_cookie" | "cookie" => console_cookie = value.to_string(),
                "expires_at" => expires_at = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        if access_token.is_empty() {
            return Err(GatewayError::auth_invalid(
                "DuMate seed has no `access_token=` line",
            ));
        }
        // Every model now rejects a request that lacks the three identifying
        // headers (`required headers invalid`), and `device_id` is the one that
        // cannot be synthesized. Refuse an import that would create an account
        // whose every call is a guaranteed 400.
        if device_id.is_empty() {
            return Err(GatewayError::auth_invalid(
                "DuMate seed has no `device_id=` line; re-run tools/dumate-extract.js \
                 (it reads qianfan_desk_xdg/data/sts/device_id.json) or copy the value \
                 from the signed-in desktop client",
            ));
        }
        if account_id.is_empty() {
            return Err(GatewayError::auth_invalid(
                "DuMate seed has no `account_id=` line; re-run tools/dumate-extract.js",
            ));
        }
        Ok(Self {
            access_token,
            account_id,
            device_id,
            console_cookie,
            expires_at,
            region: Region::Cn,
        })
    }
}

/// The console's CSRF header is the `bce-user-info` cookie value (quoted there).
pub const DUMATE_CSRF_COOKIE: &str = "bce-user-info";

/// Read the console cookie stored next to the bearer.
///
/// Missing means "chat only, no points"; a malformed value is a client error.
pub fn console_cookie(credential: &Credential) -> Result<String, GatewayError> {
    let value = credential.to_json();
    let raw = ["console_cookie", "dumate_cookie", "dumateCookie", "cookie"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .ok_or_else(|| {
            GatewayError::unsupported(
                "DuMate cookie is missing; re-import it with the console Cookie header to \
                 enable points and the daily bonus",
            )
        })?;
    validate_console_cookie(raw)
}

/// Validate a pasted console Cookie header and return it trimmed.
pub fn validate_console_cookie(raw: &str) -> Result<String, GatewayError> {
    let cookie = raw.trim();
    if cookie.is_empty() {
        return Err(GatewayError::bad_request("DuMate cookie is empty"));
    }
    if cookie.contains('\r') || cookie.contains('\n') {
        return Err(GatewayError::bad_request(
            "DuMate cookie must be a single header line",
        ));
    }
    if console_csrf(cookie).is_none() {
        return Err(GatewayError::bad_request(
            "DuMate cookie has no bce-user-info entry; copy the full Cookie header from the \
             signed-in DuMate console",
        ));
    }
    Ok(cookie.to_string())
}

pub fn console_csrf(cookie: &str) -> Option<String> {
    cookie
        .split(';')
        .filter_map(|part| part.split_once('='))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case(DUMATE_CSRF_COOKIE))
        .map(|(_, value)| value.trim().trim_matches('"').to_string())
        .filter(|value| !value.is_empty())
}

fn first_string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn i64_field(value: &Value, key: &str) -> Option<i64> {
    value
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_bearer_with_ids_is_accepted() {
        let credential = Credential::from_value(json!({
            "access_token": "99a56bbf-47f9-470e-8541-21f0dae2f912",
            "account_id": "94e2888425cf4a3a9a4185a2aad5116a",
            "device_id": "1|windows.abc",
            "expires_at": 200,
        }));
        let parsed =
            DumateCredential::from_credential(&credential, Region::Cn).expect("credential");
        assert_eq!(parsed.account_id, "94e2888425cf4a3a9a4185a2aad5116a");
        assert_eq!(parsed.expires_at, 200);
        assert!(!parsed.fingerprint().is_empty());
    }

    #[test]
    fn a_missing_bearer_is_rejected() {
        let credential = Credential::from_value(json!({"account_id": "x"}));
        let error = DumateCredential::from_credential(&credential, Region::Cn).expect_err("reject");
        assert!(error.message.contains("no access token"));
    }

    #[test]
    fn expiry_is_judged_with_skew() {
        let mut parsed = DumateCredential {
            access_token: "t".into(),
            account_id: String::new(),
            device_id: String::new(),
            console_cookie: String::new(),
            expires_at: 200,
            region: Region::Cn,
        };
        assert!(parsed.is_expired(200));
        assert!(!parsed.is_expired(199));
        assert!(parsed.needs_refresh(190, 30));
        parsed.expires_at = 0;
        assert!(!parsed.needs_refresh(0, 300));
    }

    #[test]
    fn from_seed_parses_the_operator_file() {
        let seed = "# header\naccess_token=abc\naccount_id=u1\ndevice_id=1|windows.x\nexpires_at=500\nnote=ignored\n";
        let parsed = DumateCredential::from_seed(seed).expect("seed");
        assert_eq!(parsed.access_token, "abc");
        assert_eq!(parsed.account_id, "u1");
        assert_eq!(parsed.device_id, "1|windows.x");
        assert_eq!(parsed.expires_at, 500);
    }

    #[test]
    fn a_seed_without_token_is_rejected() {
        let error = DumateCredential::from_seed("account_id=1\n").expect_err("no token");
        assert!(error.message.contains("access_token"));
    }

    #[test]
    fn a_seed_without_device_id_is_rejected() {
        // Every model now requires the identifying header set; an account whose
        // device id is empty would 400 on every request.
        let error = DumateCredential::from_seed("access_token=abc\naccount_id=u1\n")
            .expect_err("no device");
        assert!(error.message.contains("device_id"));
    }

    #[test]
    fn a_credential_without_device_id_is_rejected() {
        let credential = Credential::from_value(json!({"access_token": "t"}));
        let error =
            DumateCredential::from_credential(&credential, Region::Cn).expect_err("no device");
        assert!(error.message.contains("device_id"));
    }

    #[test]
    fn a_seed_without_account_id_is_rejected() {
        let error = DumateCredential::from_seed("access_token=abc\ndevice_id=1|windows.x\n")
            .expect_err("no account");
        assert!(error.message.contains("account_id"));
    }

    #[test]
    fn a_bearer_with_whitespace_is_rejected() {
        let credential = Credential::from_value(json!({"access_token": "a b"}));
        let error = DumateCredential::from_credential(&credential, Region::Cn).expect_err("space");
        assert!(error.message.contains("whitespace"));
    }
}
