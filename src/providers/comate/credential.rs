//! Comate credential normalization.
//!
//! A Comate account is a license (the desktop login id) plus an optional
//! username; both are sent verbatim as `login-name` / `Uuap-login-name`. There
//! is no refresh chain: the license stays valid until the operator logs out.
//! Nothing is synthesized here — a missing license is an import error.

use std::fmt;

use serde_json::{json, Map, Value};
use zeroize::Zeroize;

use crate::accounts::Credential;
use crate::config::Region;
use crate::error::GatewayError;

use super::region;

#[derive(Clone, PartialEq, Eq)]
pub struct ComateCredential {
    /// Desktop login license. Also the wire identity header.
    pub license: String,
    /// Optional display/username from the client profile.
    pub username: String,
    pub region: Region,
}

impl fmt::Debug for ComateCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComateCredential")
            .field("license", &"<redacted>")
            .field("username", &self.username)
            .field("region", &self.region)
            .finish()
    }
}

impl Drop for ComateCredential {
    fn drop(&mut self) {
        self.license.zeroize();
    }
}

impl ComateCredential {
    pub fn from_credential(credential: &Credential, region: Region) -> Result<Self, GatewayError> {
        if !region::supported(region) {
            return Err(GatewayError::config(
                "Comate is only supported on the CN region",
            ));
        }
        let value = credential.to_json();
        let license = first_string(value, "license")
            .or_else(|| first_string(value, "login_name"))
            .ok_or_else(|| GatewayError::auth_invalid("Comate credential has no license"))?;
        if license.chars().any(char::is_whitespace) {
            return Err(GatewayError::auth_invalid(
                "Comate license must be a single token without whitespace",
            ));
        }
        Ok(Self {
            license,
            username: first_string(value, "username").unwrap_or_default(),
            region,
        })
    }

    /// Account hint for the admin list; the tail of a hash, never the license.
    pub fn fingerprint(&self) -> String {
        use sha2::digest::{Digest, FixedOutput};
        let mut hasher = sha2::Sha256::default();
        hasher.update(self.license.as_bytes());
        let digest = hasher.finalize_fixed();
        digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("license".into(), json!(self.license));
        if !self.username.is_empty() {
            map.insert("username".into(), json!(self.username));
        }
        Value::Object(map)
    }

    /// Parse the operator seed (`key=value` lines): `license` (required),
    /// `username` (optional). Comments and unknown keys are ignored.
    pub fn from_seed(seed: &str) -> Result<Self, GatewayError> {
        let mut license = String::new();
        let mut username = String::new();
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
                "license" | "login_name" => license = value.to_string(),
                "username" | "user" => username = value.to_string(),
                _ => {}
            }
        }
        if license.is_empty() {
            return Err(GatewayError::auth_invalid(
                "Comate seed has no `license=` line",
            ));
        }
        Ok(Self {
            license,
            username,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_license_is_accepted() {
        let credential =
            Credential::from_value(json!({"license": "3be840e7-52ac-4550-9917-2a9eb8d625ee"}));
        let parsed =
            ComateCredential::from_credential(&credential, Region::Cn).expect("credential");
        assert_eq!(parsed.license, "3be840e7-52ac-4550-9917-2a9eb8d625ee");
        assert!(!parsed.fingerprint().is_empty());
    }

    #[test]
    fn a_missing_license_is_rejected() {
        let credential = Credential::from_value(json!({"username": "x"}));
        let error = ComateCredential::from_credential(&credential, Region::Cn).expect_err("reject");
        assert!(error.message.contains("no license"));
    }

    #[test]
    fn from_seed_parses_the_operator_file() {
        let seed = "# header\nlicense=abc\nusername=llilybug\nnote=ignored\n";
        let parsed = ComateCredential::from_seed(seed).expect("seed");
        assert_eq!(parsed.license, "abc");
        assert_eq!(parsed.username, "llilybug");
    }

    #[test]
    fn a_seed_without_license_is_rejected() {
        let error = ComateCredential::from_seed("username=1\n").expect_err("no license");
        assert!(error.message.contains("license"));
    }
}
