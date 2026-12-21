//! DuMate (百度 DuMate / qianfan-desktop) provider.
//!
//! Evidence: reverse engineered 2026-12-05 from qianfan-desktop-app 1.0.100 and
//! exercised against the live cloud gateway. The desktop client forwards every
//! model call to `https://dumate-svc.baidu.com/gateway/apis/v1`, which speaks
//! standard OpenAI chat completions (real `tool_calls`, streaming).
//!
//! The credential is a `personal` gateway bearer valid ~24 h (measured 2026-12-17), minted from the
//! console cookie session. This adapter does not re-mint it; an expired bearer
//! is reported so the operator re-seeds. The optional console cookie also
//! powers the points probe and the daily login bonus (replacing the retired
//! Comate IDE integration).

mod convert;
pub mod credential;
mod error;
mod events;
pub mod http;
mod models;
mod provider;
pub mod quota;
mod region;

pub use credential::DumateCredential;
pub use http::DumateHttp;
pub use provider::DumateProvider;

#[cfg(test)]
mod tests;
