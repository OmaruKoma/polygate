//! Comate (百度文心快码) public-cloud provider.
//!
//! Evidence: client 1.108.2 / extension 4.13.5 traffic and live probes
//! (2026-12-06/07), recorded in `docs/COMATE_CLI_REVERSED.md`:
//!
//! * catalogue: `POST https://comate.baidu.com/api/v2/api/models/available`
//! * handshake: `POST …/rest/autowork/v2/conversation` then `…/v2/task`
//! * inference: `POST …/rest/autowork/v2/execute` (SSE)
//! * auth: `login-name` / `Uuap-login-name` = license, `X-Source: COMATE`
//!
//! Two modes exist upstream: Agent (`agentId=1`) and Ask (`agentId=8`). Agent
//! runs a server-side agent loop whose built-in tools (`run_command`,
//! `list_dir`, `web_search`) cannot be disabled — the model picks them over
//! anything a caller declares. Ask has the same built-ins available but, when
//! the query carries an explicit "reply with a fenced JSON tool_calls block"
//! manifest, it reliably answers in that text form instead (measured 3/3).
//! This adapter therefore uses **Ask only** and projects caller `tools[]` onto
//! that text protocol (prompt-tool, see [`tools`]); a `FUNCTION_CALL` frame in
//! Ask means the model picked a built-in tool and is treated as a failed turn.

pub mod convert;
pub mod credential;
pub mod events;
pub mod http;
pub mod models;
pub mod provider;
pub mod region;
#[cfg(test)]
mod tests;
pub mod tools;

pub use credential::ComateCredential;
pub use provider::ComateProvider;
