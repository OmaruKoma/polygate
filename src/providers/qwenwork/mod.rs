//! QwenWork (千问办公) provider.
//!
//! Evidence: `docs/QWENWORK_MIGRATION.md`, reverse engineered from the desktop
//! client 2.3.3 on 2026-11-29 and exercised against the live upstream.
//!
//! The client keeps an OAuth pair (access JWT ~7 days, `ory_rt_…` refresh ~25
//! days) in Electron `safeStorage` (`auth-v2.dat`, v10 + DPAPI). The operator
//! imports the pair once; this adapter refreshes it in memory when the access
//! token expires, mints a short-lived MaaS token for inference and never
//! generates a device identity.
//!
//! Inference has two wire dialects selected per model by the upstream catalogue
//! (`anthropic/messages` or `openai/chat-completions`); see [`models`].

pub mod anthropic;
mod convert;
pub mod credential;
mod events;
pub mod http;
pub mod login;
pub mod models;
pub mod provider;
pub mod quota;
pub mod region;

pub use credential::QwenworkCredential;
pub use http::QwenworkHttp;
pub use provider::QwenworkProvider;
