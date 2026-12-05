//! Lingxi (灵犀AI助手) deployment constants.
//!
//! Evidence: protocol fact-sheet measured 2026-12-05 against the live upstream
//! `https://ai.soho.komect.com`. All endpoints are on one host; the inference
//! family sits under `/ai/llm/gw/v1`, the account family under
//! `/ai/llm/agent/user`.
//!
//! * inference: `POST {GW}/chat/completions`, `POST {GW}/models/getAvailableModels`;
//! * refresh:  `POST {AGENT}/agentRefreshToken` `{"refresh_token": ...}`;
//! * balance:  `POST {AGENT}/getTokenBalance`;
//! * userinfo: `POST {AGENT}/getUserInfo`.
//!
//! There is a single CN deployment; a Lingxi token is valid nowhere else.

/// Inference + account API origin.
pub const GATEWAY_BASE: &str = "https://ai.soho.komect.com";
/// Inference path prefix (models + chat).
pub const GW_PATH: &str = "/ai/llm/gw/v1";
/// Account path prefix (refresh, balance, userinfo).
pub const AGENT_PATH: &str = "/ai/llm/agent/user";

pub const CHAT_PATH: &str = "/chat/completions";
pub const MODELS_PATH: &str = "/models/getAvailableModels";
pub const REFRESH_PATH: &str = "/agentRefreshToken";
pub const BALANCE_PATH: &str = "/getTokenBalance";
pub const USERINFO_PATH: &str = "/getUserInfo";

/// Inference request timeout. Lingxi models can be slow on long reasoning.
pub const REQUEST_TIMEOUT_SECONDS: u64 = 900;
/// Account-family (refresh/balance/userinfo) timeout.
pub const JSON_TIMEOUT_SECONDS: u64 = 30;

const MAX_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;

pub fn max_json_body() -> usize {
    MAX_JSON_BODY_BYTES
}

/// Lingxi is a single CN deployment; tokens are valid nowhere else.
pub fn supported(region: crate::config::Region) -> bool {
    matches!(region, crate::config::Region::Cn)
}
