//! Lingxi credential normalization.
//!
//! A Lingxi instance chain is an access/refresh pair minted by the desktop
//! client's SSO login (an agent instance that carries the model channel). The
//! two tokens are `v2_agent_<uuid>`-shaped strings.
//!
//! Lifecycle (measured 2026-12-05):
//! * access TTL ≈ 2 h, refresh TTL ≈ 48 h, both reported as epoch seconds;
//! * every refresh rotates **both** tokens and invalidates the old pair at
//!   once — the pair is a single chain, not two independent secrets.
//!
//! A seed produced by SMS login (`agentSendSmsCode` / `agentSmsLogin`) carries
//! no model channel and answers `model_not_supported` to every chat; the import
//! path cannot distinguish it from the wire, so operators must seed only from a
//! desktop-client instance that can actually converse.

use std::fmt;

use serde_json::{json, Map, Value};
use zeroize::Zeroize;

use crate::accounts::Credential;
use crate::config::Region;
use crate::error::GatewayError;

use super::region;

#[derive(Clone, PartialEq, Eq)]
pub struct LingxiCredential {
    pub access_token: String,
    pub refresh_token: String,
    /// Access expiry (epoch seconds); `0` means unknown.
    pub access_expires_at: i64,
    /// Refresh expiry (epoch seconds); `0` means unknown.
    pub refresh_expires_at: i64,
    /// Account phone / identifier, for display only. Never sent upstream.
    pub account: String,
    /// Inference origin override. Only the official host is accepted.
    pub gw_base: String,
    pub region: Region,
}

impl fmt::Debug for LingxiCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LingxiCredential")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("access_expires_at", &self.access_expires_at)
            .field("refresh_expires_at", &self.refresh_expires_at)
            .field("account", &self.account)
            .field("gw_base", &self.gw_base)
            .field("region", &self.region)
            .finish()
    }
}

impl Drop for LingxiCredential {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl LingxiCredential {
    pub fn from_credential(credential: &Credential, region: Region) -> Result<Self, GatewayError> {
        let value = credential.to_json();
        if !region::supported(region) {
            return Err(GatewayError::config(
                "Lingxi is only supported on the CN region",
            ));
        }
        let access_token = first_string(value, "access_token")
            .or_else(|| first_string(value, "accessToken"))
            .ok_or_else(|| GatewayError::auth_invalid("Lingxi credential has no access token"))?;
        let refresh_token = first_string(value, "refresh_token")
            .or_else(|| first_string(value, "refreshToken"))
            .unwrap_or_default();
        let account = first_string(value, "account")
            .or_else(|| first_string(value, "phone"))
            .unwrap_or_default();
        let gw_base = first_string(value, "gw_base")
            .or_else(|| first_string(value, "base_url"))
            .unwrap_or_default();
        if !gw_base.trim().is_empty() && !official_gw_base(gw_base.trim()) {
            return Err(GatewayError::auth_invalid(
                "Lingxi credential gw_base must be the official ai.soho.komect.com host",
            ));
        }
        Ok(Self {
            access_token,
            refresh_token,
            access_expires_at: i64_field(value, "access_expires_at")
                .or_else(|| i64_field(value, "accessTokenExpiresAt"))
                .unwrap_or(0),
            refresh_expires_at: i64_field(value, "refresh_expires_at")
                .or_else(|| i64_field(value, "refreshTokenExpiresAt"))
                .unwrap_or(0),
            account: account.trim().to_string(),
            gw_base: region::GATEWAY_BASE.to_string(),
            region,
        })
    }

    pub fn token_expires_at(&self) -> i64 {
        self.access_expires_at
    }

    pub fn is_expired(&self, now: i64) -> bool {
        self.access_expires_at > 0 && now >= self.access_expires_at
    }

    /// True when the access token expires inside `skew_seconds`, or when its
    /// lifetime is unknown. An unknown expiry refreshes once rather than
    /// sending a token whose lifetime cannot be judged.
    pub fn needs_refresh(&self, now: i64, skew_seconds: i64) -> bool {
        self.access_expires_at <= 0 || now.saturating_add(skew_seconds) >= self.access_expires_at
    }

    /// True when a usable refresh token exists and has not itself expired.
    pub fn can_refresh(&self, now: i64) -> bool {
        !self.refresh_token.trim().is_empty()
            && (self.refresh_expires_at <= 0 || self.refresh_expires_at > now)
    }

    /// Account hint for the admin list; the tail of a hash, never a token.
    pub fn fingerprint(&self) -> String {
        use sha2::digest::{Digest, FixedOutput};
        let mut hasher = sha2::Sha256::default();
        hasher.update(self.access_token.as_bytes());
        hasher.update(b"|");
        hasher.update(self.refresh_token.as_bytes());
        let digest = hasher.finalize_fixed();
        digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Serialize back into the credential payload for CAS persistence.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("access_token".into(), json!(self.access_token));
        map.insert("refresh_token".into(), json!(self.refresh_token));
        map.insert("access_expires_at".into(), json!(self.access_expires_at));
        map.insert("refresh_expires_at".into(), json!(self.refresh_expires_at));
        if !self.account.is_empty() {
            map.insert("account".into(), json!(self.account));
        }
        map.insert("gw_base".into(), json!(self.gw_base));
        Value::Object(map)
    }

    /// Parse the plain-text seed the operator exports from the desktop login.
    ///
    /// The seed is `key=value` lines (`account=`, `access_token=`,
    /// `access_expires_at=`, `refresh_token=`, `refresh_expires_at=`,
    /// `gw_base=`). Unknown keys and comment lines are ignored so a seed with a
    /// header/notes still imports. Trailing `=` inside a value is preserved.
    pub fn from_seed(seed: &str) -> Result<Self, GatewayError> {
        let mut access_token = String::new();
        let mut refresh_token = String::new();
        let mut access_expires_at = 0i64;
        let mut refresh_expires_at = 0i64;
        let mut account = String::new();
        let mut gw_base = String::new();
        for line in seed.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "access_token" => access_token = value.to_string(),
                "refresh_token" => refresh_token = value.to_string(),
                "access_expires_at" => access_expires_at = value.parse().unwrap_or(0),
                "refresh_expires_at" => refresh_expires_at = value.parse().unwrap_or(0),
                "account" => account = value.to_string(),
                "gw_base" => gw_base = value.to_string(),
                _ => {}
            }
        }
        if access_token.is_empty() {
            return Err(GatewayError::auth_invalid(
                "Lingxi seed has no `access_token=` line",
            ));
        }
        if refresh_token.is_empty() {
            return Err(GatewayError::auth_invalid(
                "Lingxi seed has no `refresh_token=` line",
            ));
        }
        if !gw_base.is_empty() && !official_gw_base(&gw_base) {
            return Err(GatewayError::auth_invalid(
                "Lingxi seed gw_base must be the official ai.soho.komect.com host",
            ));
        }
        Ok(Self {
            access_token,
            refresh_token,
            access_expires_at,
            refresh_expires_at,
            account,
            gw_base: region::GATEWAY_BASE.to_string(),
            region: Region::Cn,
        })
    }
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

/// The operator may hand us the bare host or the full inference prefix
/// (`https://ai.soho.komect.com/ai/llm/gw/v1`). Both name the official origin;
/// anything else is rejected.
fn official_gw_base(gw_base: &str) -> bool {
    let trimmed = gw_base.trim_end_matches('/');
    trimmed == region::GATEWAY_BASE
        || trimmed == format!("{}{}", region::GATEWAY_BASE, region::GW_PATH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn credential() -> Credential {
        Credential::from_value(json!({
            "access_token": "v2_agent_access",
            "refresh_token": "v2_agent_refresh",
            "access_expires_at": 200,
            "refresh_expires_at": 20000,
            "account": "13616509143",
        }))
    }

    #[test]
    fn a_pair_is_normalized_with_both_expiries() {
        let parsed =
            LingxiCredential::from_credential(&credential(), Region::Cn).expect("credential");
        assert_eq!(parsed.access_token, "v2_agent_access");
        assert_eq!(parsed.refresh_token, "v2_agent_refresh");
        assert_eq!(parsed.access_expires_at, 200);
        assert_eq!(parsed.refresh_expires_at, 20000);
        assert_eq!(parsed.account, "13616509143");
    }

    #[test]
    fn expiry_is_judged_with_skew() {
        let parsed =
            LingxiCredential::from_credential(&credential(), Region::Cn).expect("credential");
        assert!(parsed.is_expired(200));
        assert!(!parsed.is_expired(199));
        assert!(parsed.needs_refresh(190, 30));
        assert!(!parsed.needs_refresh(10, 30));
    }

    #[test]
    fn an_unknown_expiry_needs_refresh() {
        let raw = Credential::from_value(json!({"access_token": "a", "refresh_token": "r"}));
        let parsed = LingxiCredential::from_credential(&raw, Region::Cn).expect("credential");
        assert!(parsed.needs_refresh(0, 300));
    }

    #[test]
    fn can_refresh_requires_a_live_refresh_token() {
        let live =
            LingxiCredential::from_credential(&credential(), Region::Cn).expect("credential");
        assert!(live.can_refresh(19999));
        assert!(!live.can_refresh(20001));

        let no_refresh = Credential::from_value(json!({"access_token": "a"}));
        let parsed =
            LingxiCredential::from_credential(&no_refresh, Region::Cn).expect("credential");
        assert!(!parsed.can_refresh(0));
    }

    #[test]
    fn a_foreign_gw_base_is_rejected() {
        let raw = Credential::from_value(json!({
            "access_token": "a", "refresh_token": "r",
            "gw_base": "https://evil.example.com",
        }));
        let error = LingxiCredential::from_credential(&raw, Region::Cn).expect_err("reject");
        assert!(error.message.contains("gw_base"));
    }

    #[test]
    fn the_official_inference_prefix_is_accepted_as_gw_base() {
        let raw = Credential::from_value(json!({
            "access_token": "a", "refresh_token": "r",
            "gw_base": "https://ai.soho.komect.com/ai/llm/gw/v1",
        }));
        let parsed = LingxiCredential::from_credential(&raw, Region::Cn).expect("prefix ok");
        assert_eq!(parsed.gw_base, region::GATEWAY_BASE);
    }

    #[test]
    fn from_seed_parses_the_operator_file() {
        let seed = "account=13616509143\naccess_token=v2_agent_a\naccess_expires_at=100\nrefresh_token=v2_agent_r\nrefresh_expires_at=200\ngw_base=https://ai.soho.komect.com/ai/llm/gw/v1\nnote=ignored\n";
        let parsed = LingxiCredential::from_seed(seed).expect("seed");
        assert_eq!(parsed.access_token, "v2_agent_a");
        assert_eq!(parsed.refresh_token, "v2_agent_r");
        assert_eq!(parsed.access_expires_at, 100);
        assert_eq!(parsed.refresh_expires_at, 200);
        assert_eq!(parsed.account, "13616509143");
        assert_eq!(parsed.region, Region::Cn);
    }

    #[test]
    fn a_seed_without_tokens_is_rejected() {
        let error = LingxiCredential::from_seed("account=1\n").expect_err("no token");
        assert!(error.message.contains("access_token"));
        let error = LingxiCredential::from_seed("access_token=a\n").expect_err("no refresh");
        assert!(error.message.contains("refresh_token"));
    }

    #[test]
    fn the_fingerprint_is_stable_and_token_free() {
        let parsed =
            LingxiCredential::from_credential(&credential(), Region::Cn).expect("credential");
        assert_eq!(parsed.fingerprint(), parsed.fingerprint());
        assert_eq!(parsed.fingerprint().len(), 16);
        assert!(!parsed.fingerprint().contains("v2_agent"));
    }

    #[test]
    fn round_trips_through_json() {
        let parsed =
            LingxiCredential::from_credential(&credential(), Region::Cn).expect("credential");
        let again = LingxiCredential::from_credential(
            &Credential::from_value(parsed.to_json()),
            Region::Cn,
        )
        .expect("round trip");
        assert_eq!(again.access_token, parsed.access_token);
        assert_eq!(again.refresh_token, parsed.refresh_token);
        assert_eq!(again.access_expires_at, parsed.access_expires_at);
    }
}
