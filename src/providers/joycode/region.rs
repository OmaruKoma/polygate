//! JoyCode deployment constants.
//!
//! Evidence: `reference-joycode-upstream.md`, reverse engineered from the desktop client
//! on 2026-12-03: only one public endpoint (`api-ai.jd.com`) is reachable outside JD LAN;
//! inner/saas gateways resolve to internal IPs or require JD network access.

use crate::config::Region;

/// Public gateway (HMAC-signed). All model calls go here.
pub const BASE: &str = "https://api-ai.jd.com";

/// Chat completions path with query params appended by the HTTP client.
pub const CHAT_PATH: &str = "/api";

/// Model catalogue path. Returns a JSON array of five `-agent` slugs.
pub const MODEL_OPTIONS_PATH: &str = "/api?appid=joycode_ide&functionId=joycode_modelList";

/// Product-wide constant shipped inside the client. It identifies "this is a
/// JoyCode client"; the account identity rides on `ptKey`.
pub const CLIENT_API_KEY: &str = "joycode_ide";

/// HMAC key recovered from the client's main.js bundle (2026-12-03).
pub const HMAC_KEY: &str = "0691a3f0b37b4a85aeb63ad0fc7db3ed";

/// Default app version sent in headers.
pub const DEFAULT_APP_VERSION: &str = "0.8.6";

/// Request timeout for chat and SSE.
pub const REQUEST_TIMEOUT_SECONDS: u64 = 300;
/// Request timeout for JSON endpoints (model list, quota).
pub const JSON_TIMEOUT_SECONDS: u64 = 30;

const MAX_JSON_BODY_BYTES: usize = 4 * 1024 * 1024;

pub fn max_json_body() -> usize {
    MAX_JSON_BODY_BYTES
}

/// The only supported region.
pub fn supported(region: Region) -> bool {
    region == Region::Cn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_chinese_deployment_exists() {
        assert!(supported(Region::Cn));
        assert!(!supported(Region::Intl));
    }
}
