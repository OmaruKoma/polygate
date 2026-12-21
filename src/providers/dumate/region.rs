//! DuMate (百度 DuMate / qianfan-desktop) deployment constants.
//!
//! Evidence: reverse engineered 2026-12-05 from qianfan-desktop-app 1.0.100.
//! The desktop client's `dumate-main-server` forwards every model call to a
//! single cloud gateway:
//!
//! ```text
//! POST https://dumate-svc.baidu.com/gateway/apis/v1/chat/completions
//! GET  https://dumate-svc.baidu.com/gateway/apis/v1/models
//! ```
//!
//! The wire is standard OpenAI chat completions (messages / tools /
//! tool_choice / stream, `tool_calls` on the way back). Authentication is a
//! `personal` gateway token (`Authorization: Bearer <uuid>`) minted by the
//! console cookie session; measured 2026-12-17 it lasts ~24 h (the first pass
//! estimated ~18 h) and is reused across restarts.
//! Two identifying headers ride along (`X-Dumate-Account-Id`,
//! `X-Dumate-Device-Id`); a request with only the bearer still answers 200, so
//! they are sent when the operator imported them but never required.

/// Cloud gateway origin. One deployment; CN only.
pub const GATEWAY_BASE: &str = "https://dumate-svc.baidu.com";
/// Inference + model catalogue path prefix.
pub const GW_V1: &str = "/gateway/apis/v1";
pub const CHAT_PATH: &str = "/chat/completions";
pub const MODELS_PATH: &str = "/models";

/// Customer UA the desktop client sends. Not a secret; the gateway accepts a
/// bare UA too, but matching the client avoids any future identity check.
pub const CLIENT_UA: &str = "DumateApp/1.0.100.585";

/// Inference timeout. Reasoning models can be slow; matches the client 1 h.
pub const REQUEST_TIMEOUT_SECONDS: u64 = 900;
/// Catalogue timeout.
pub const JSON_TIMEOUT_SECONDS: u64 = 30;

const MAX_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;

pub fn max_json_body() -> usize {
    MAX_JSON_BODY_BYTES
}

/// DuMate and Comate share one Baidu points ledger, which only the console
/// exposes. The points overview is read with the console cookie.
pub const CONSOLE_BASE: &str = "https://console.bce.baidu.com";
pub const QUOTA_OVERVIEW_PATH: &str = "/api/dumate/points/quota_overview";
/// Mint / re-mint the `personal` gateway bearer from the console cookie session.
/// This is exactly what the desktop client calls at startup; unlike the bearer
/// itself the cookie lives far longer (seen valid to 2028), so the bearer can
/// be refreshed automatically instead of re-seeding every wallet-window expiry (~24 h measured).
pub const TOKEN_MINT_PATH: &str = "/api/dumate/app/token/get";
/// Re-mint this long before the bearer expires.
pub const REFRESH_SKEW_SECONDS: i64 = 1800;

/// Single CN deployment.
pub fn supported(region: crate::config::Region) -> bool {
    matches!(region, crate::config::Region::Cn)
}
