//! Raccoon (SenseTime 小浣熊) provider.
//!
//! Evidence: protocol facts captured 2026-12-05 from the MIT reference
//! `RobbsLuo/Coding2API` (`src/provider/raccoon/`) and cross-checked against the
//! official Electron client's `app.asar` in `C:\Program Files\@raccoonoffice-desktop`.
//! Refresh / IAM / risk-control behaviour cross-checked against
//! `niyouqianma/workbuddy2api-hub` v2.7.3 (MIT), 2026-12-16. Only protocol facts
//! were reused; no reference code was copied.
//!
//! What this adapter deliberately does **not** do:
//! * it never logs in with a phone number and password, and never stores one;
//! * it never fabricates a device identity — the device id is the one the
//!   upstream reports as bound (a synthesized value would trip the
//!   account-level risk codes);
//! * it never solves a captcha or redeems rewards on behalf of the user;
//! * the credential is either a desktop-login access/refresh pair (rotated
//!   in-process, persisted with CAS) or a browser-session JWT imported as-is
//!   (an expired one is reported so the operator re-imports it).

mod convert;
pub mod credential;
mod events;
mod http;
pub mod login;
mod models;
mod provider;
mod quota;
pub mod region;

#[cfg(test)]
mod tests;

pub use credential::RaccoonCredential;
pub use http::RaccoonHttp;
pub use provider::RaccoonProvider;
pub use region::{supported, HOST, REQUEST_TIMEOUT_SECONDS};
