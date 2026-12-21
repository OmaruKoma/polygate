//! Comate deployment constants (single CN public-cloud deployment).
//!
//! Evidence: `docs/COMATE_CLI_REVERSED.md` §2/§4 and live probes 2026-12-06/07.
//! Everything is public (`comate.baidu.com`); no intranet host is involved.

use crate::config::Region;

/// Public SaaS host. The autowork endpoints hang off `API_PREFIX`; the model
/// catalogue is an absolute path on the same host.
pub const HOST: &str = "https://comate.baidu.com";
pub const API_PREFIX: &str = "/api/aidevops/autocomate";
pub const CATALOG_PATH: &str = "/api/v2/api/models/available";
pub const CONVERSATION_PATH: &str = "/rest/autowork/v2/conversation";
pub const TASK_PATH: &str = "/rest/autowork/v2/task";
pub const EXECUTE_PATH: &str = "/rest/autowork/v2/execute";

/// Ask (`agentId=8`): plain answers; with a tool manifest the model answers in
/// the text tool_calls form instead of picking a built-in tool.
pub const ASK_AGENT_ID: u32 = 8;
/// `agentName` sent for Ask turns.
pub const ASK_AGENT_NAME: &str = "Ask";
/// Client identity strings. The upstream does not validate the versions, but
/// sending a plausible client shape keeps the request out of "unknown client"
/// heuristics.
pub const IDE: &str = "zulucli";
pub const IDE_VERSION: &str = "1.7.16";
pub const PLUGIN_VERSION: &str = "4.13.0";
pub const CLIENT_UA: &str = "super-agent/1.0";

/// Inference is SSE; the total duration is unbounded (long answers), the idle
/// watchdog is what bounds a stalled stream.
pub const STREAM_IDLE_SECONDS: u64 = 180;
pub const JSON_TIMEOUT_SECONDS: u64 = 30;
/// Handshake calls are quick; keep them short so a dead account fails fast.
pub const HANDSHAKE_TIMEOUT_SECONDS: u64 = 30;

const MAX_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;

pub fn max_json_body() -> usize {
    MAX_JSON_BODY_BYTES
}

/// Single CN deployment.
pub fn supported(region: Region) -> bool {
    matches!(region, Region::Cn)
}
