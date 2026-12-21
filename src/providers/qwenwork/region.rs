//! QwenWork (千问办公) deployment constants.
//!
//! Evidence measured 2026-11-29 against the desktop client 2.3.3:
//!
//! * OAuth realm `qwenwork.cn` (`iss=qwenwork.cn`, `aud=oauth_app`,
//!   scope `openid offline_access qwen_work`), refresh via
//!   `POST /oauth2/token` with `grant_type=refresh_token`.
//! * Business API on `gateway.qwenwork.cn` (Bearer access token):
//!   `GET /api/v1/userinfo`, `GET /api/desktop/chat-modes`,
//!   `POST /api/desktop-sessions` (mints a short-lived MaaS token).
//! * Inference on the MaaS host (`api9.qwenwork.cn` by default) with the minted
//!   token in `x-api-key`: `/v1/messages` (Anthropic format) and
//!   `/v1/chat/completions` (OpenAI format).
//!
//! There is no model list on the MaaS host; the catalogue comes from
//! `chat-modes` and each entry declares its wire format.

/// OAuth and business API origin.
pub const GATEWAY_BASE: &str = "https://gateway.qwenwork.cn";
/// OAuth token endpoint lives on the web origin.
pub const OAUTH_BASE: &str = "https://qwenwork.cn";
/// Refresh grant endpoint (measured).
pub const OAUTH_TOKEN_PATH: &str = "/oauth2/token";
/// Authorization-code grant endpoint (published by discovery, 2026-12-09).
pub const TOKEN_PATH: &str = "/auth/oauth/token";
/// Authorization endpoint for the browser PKCE flow.
pub const AUTHORIZE_PATH: &str = "/oauth2/auth";
/// The upstream pins the callback to this literal host + path (any port).
pub const CALLBACK_PATH: &str = "/oauth/callback";
/// Public-client scope the desktop client requests.
pub const SCOPE: &str = "openid offline_access qwen_work";
/// Desktop client id; a public OAuth client (no secret).
pub const OAUTH_CLIENT_ID: &str = "qwenwork-desktop-app";

pub const USERINFO_PATH: &str = "/api/v1/userinfo";
pub const CHAT_MODES_PATH: &str = "/api/desktop/chat-modes";
pub const MINT_PATH: &str = "/api/desktop-sessions";
pub const BALANCE_PATH: &str = "/api/v1/adapter/user/balance";

/// Fallback MaaS origin; the mint response carries the authoritative one.
pub const MAAS_DEFAULT_BASE: &str = "https://api9.qwenwork.cn";

pub const ANTHROPIC_PATH: &str = "/v1/messages";
pub const OPENAI_PATH: &str = "/v1/chat/completions";

/// Renew the MaaS token this long before it expires.
pub const MINT_RENEW_MARGIN_SECONDS: i64 = 300;

/// QwenWork is a single CN deployment; a CN login is valid nowhere else.
pub fn supported(region: crate::config::Region) -> bool {
    matches!(region, crate::config::Region::Cn)
}

pub const REQUEST_TIMEOUT_SECONDS: u64 = 900;
pub const JSON_TIMEOUT_SECONDS: u64 = 30;
const MAX_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;

pub fn max_json_body() -> usize {
    MAX_JSON_BODY_BYTES
}
