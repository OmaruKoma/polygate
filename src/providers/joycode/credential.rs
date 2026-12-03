//! JoyCode credential normalization.
//!
//! The account token is `ptKey` (JD SSO), imported from `~/.joycode/auth.json`.
//! Three auth heads are required: `ptKey`, `loginType` (default `PIN_JD_CLOUD`),
//! and `tenant` (encodeURIComponent). The token is a secret: zeroized on drop
//! and never printed.

use std::fmt;

use zeroize::Zeroize;

use crate::accounts::Credential;
use crate::error::GatewayError;

use super::region;

#[derive(Clone, PartialEq, Eq)]
pub struct JoycodeCredential {
    pub pt_key: String,
    pub login_type: String,
    pub tenant: String,
    pub app_version: String,
}

impl fmt::Debug for JoycodeCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoycodeCredential")
            .field("pt_key", &"<redacted>")
            .field("login_type", &self.login_type)
            .field("tenant", &self.tenant)
            .field("app_version", &self.app_version)
            .finish()
    }
}

impl Drop for JoycodeCredential {
    fn drop(&mut self) {
        self.pt_key.zeroize();
    }
}

impl JoycodeCredential {
    pub fn from_credential(credential: &Credential) -> Result<Self, GatewayError> {
        let value = credential.to_json();
        let pt_key = first_string(
            value,
            &[
                "pt_key",
                "ptKey",
                "access_token",
                "accessToken",
                "token",
                "encryptedToken",
            ],
        )
        .ok_or_else(|| {
            GatewayError::auth_invalid(
                "JoyCode credential has no pt_key; import from ~/.joycode/auth.json",
            )
        })?;
        let pt_key = pt_key.trim().to_string();
        if pt_key.is_empty() {
            return Err(GatewayError::auth_invalid("JoyCode pt_key is empty"));
        }
        let login_type = first_string(value, &["login_type", "loginType", "login_type"])
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "PIN_JD_CLOUD".to_string());
        let tenant = first_string(value, &["tenant", "tenant_id", "tenantId"])
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "JD".to_string());
        let app_version = first_string(value, &["app_version", "appVersion", "version"])
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| region::DEFAULT_APP_VERSION.to_string());
        Ok(Self {
            pt_key,
            login_type,
            tenant,
            app_version,
        })
    }

    /// Account hint for the admin list: tenant + last 8 chars of pt_key hash.
    pub fn fingerprint(&self) -> String {
        let tenant = &self.tenant;
        let tail: String = {
            use sha2::digest::{Digest, FixedOutput};
            let mut hasher = sha2::Sha256::default();
            hasher.update(self.pt_key.as_bytes());
            let digest = hasher.finalize_fixed();
            let reversed: String = digest
                .iter()
                .rev()
                .take(8)
                .map(|b| format!("{:02x}", b))
                .collect();
            reversed.chars().rev().collect()
        };
        format!("{tenant}:{tail}")
    }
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
    fn a_pt_key_is_accepted() {
        let credential = Credential::from_value(json!({
            "pt_key": "179626...cmJR",
            "tenant": "tenant_jd_4e555398e292c",
            "login_type": "PIN_JD_CLOUD",
        }));
        let parsed = JoycodeCredential::from_credential(&credential).expect("credential");
        assert_eq!(parsed.pt_key.len(), 13); // redacted length
        assert_eq!(parsed.login_type, "PIN_JD_CLOUD");
        assert_eq!(parsed.tenant, "tenant_jd_4e555398e292c");
    }

    #[test]
    fn a_missing_pt_key_is_rejected() {
        let credential = Credential::from_value(json!({"tenant": "JD"}));
        let error = JoycodeCredential::from_credential(&credential).expect_err("reject");
        assert!(error.message.contains("no pt_key"));
    }
}
