//! Lingxi (灵犀AI助手) provider.
//!
//! Evidence: protocol fact-sheet measured 2026-12-05 against
//! `https://ai.soho.komect.com`. The inference wire is plain OpenAI chat
//! completions under `/ai/llm/gw/v1`; the account family (refresh, balance,
//! userinfo) sits under `/ai/llm/agent/user` on the same host.
//!
//! The credential is a single access/refresh chain minted by the desktop
//! client's SSO login. It rotates on every refresh and invalidates the old pair
//! at once, so refreshes are persisted atomically under a cross-process lease
//! (see [`provider::LingxiProvider`]). A seed from SMS login carries no model
//! channel and must not be used.

mod convert;
pub mod credential;
mod error;
mod events;
pub mod http;
pub mod login;
mod models;
mod provider;
mod quota;
pub mod region;

pub use credential::LingxiCredential;
pub use http::LingxiHttp;
pub use provider::LingxiProvider;

#[cfg(test)]
mod tests;
