//! Raccoon (SenseTime 小浣熊) deployment constants.
//!
//! Evidence: protocol facts captured 2026-12-05 from the MIT reference
//! `RobbsLuo/Coding2API` `src/provider/raccoon/` and cross-checked against the
//! official Electron client's `app.asar` in `C:\Program Files\@raccoonoffice-desktop`.
//! Only protocol facts were reused; no reference code was copied.
//!
//! 2026-12-16: the client identity was re-aligned with the desktop app
//! (`@raccoon/office-desktop`, Chromium UA, `desktop-windows-x64`). The upstream
//! risk engine flags sessions whose UA/client headers do not look like the
//! official desktop client (`200109`), so every request now carries the same
//! identity family the app sends. This mirrors the fix in
//! `niyouqianma/workbuddy2api-hub` v2.7.3 (issue #122/#111).
//!
//! There is exactly one deployment (`xiaohuanxiong.com`); web and API share the
//! same origin. `Region::Cn` is the only accepted region.

use crate::config::Region;

pub const HOST: &str = "https://xiaohuanxiong.com";
pub const CHAT_PATH: &str = "/api/web/llm/v2/chat/completions";
pub const MODELS_PATH: &str = "/api/web/llm/v2/model_catalog";
pub const BALANCE_PATH: &str = "/api/web/points/v1/balance";
pub const BILLS_PATH: &str = "/api/web/points/v2/bills";
pub const USER_INFO_PATH: &str = "/api/web/auth/v1/user_info";
pub const HEARTBEAT_PATH: &str = "/api/web/auth/v1/devices_current_heartbeat";
pub const REFRESH_PATH: &str = "/api/web/auth/v1/refresh";
pub const IAM_CONFIRM_PATH: &str = "/api/web/auth/v1/iam/confirm";
pub const DESKTOP_GRANT_PATH: &str = "/api/web/desktop/v1/login/points/grant";

/// Client identity sent on every request (the desktop app's values).
pub const CLIENT_NAME: &str = "@raccoon/office-desktop";
pub const CLIENT_PLATFORM: &str = "desktop-windows-x64";
pub const CLIENT_CHANNEL: &str = "official";
pub const CLIENT_VERSION: &str = "v1.1.0";
/// Default desktop Electron User-Agent; override with provider option
/// `raccoon.user_agent` when the client bumps its version.
pub const OFFICIAL_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) RaccoonDesktop/1.1.0 Chrome/130.0.6723.118 Electron/33.2.0 Safari/537.36";
/// Language header sent with the device-identifying request family.
pub const LANGUAGE: &str = "zh";

/// The only supported region.
pub fn supported(region: Region) -> bool {
    region == Region::Cn
}

pub const REQUEST_TIMEOUT_SECONDS: u64 = 120;
pub const JSON_TIMEOUT_SECONDS: u64 = 30;
const MAX_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;

pub fn max_json_body() -> usize {
    MAX_JSON_BODY_BYTES
}
