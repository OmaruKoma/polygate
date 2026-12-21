//! JoyCode (京东科技 Codex-fork IDE) provider.
//!
//! Evidence: `reference-joycode-upstream.md`, reverse engineered from the desktop
//! client on 2026-12-03: HMAC-SHA256 (`appid=joycode_ide`, key `0691a3f0b37b4a85aeb63ad0fc7db3ed`),
//! three auth heads (`ptKey`, `loginType: PIN_JD_CLOUD`, `tenant`), and standard
//! OpenAI chat completions with SSE, tool calls and `reasoning_content`.
//!
//! What this adapter deliberately does **not** do:
//! * it never logs in with phone/password; `ptKey` is imported from `~/.joycode/auth.json`;
//! * it never generates device identities or tokens; upstream only checks the three auth heads;
//! * it never calls the inner gateway (`joycode-api-inner.jd.com`) which is unreachable outside JD LAN.
//!
//! The model catalogue is fixed to five `-agent` slugs; quota is reported as `unknown`
//! because the token-usage endpoint lives behind the inner gateway. Responses are
//! LiveVerified against the live upstream on 2026-12-03.

mod convert;
pub mod credential;
mod events;
pub mod http;
pub mod login;
pub mod models;
pub mod provider;
mod quota;
pub mod region;

pub use credential::JoycodeCredential;
pub use http::JoycodeHttp;
pub use login::{begin, begin_with_random_port, code_from_callback, LoginSecrets, LoginStart};
pub use provider::JoycodeProvider;
