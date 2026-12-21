//! Raccoon daily login bonus (CN only).
//!
//! The daily points grant (`biz_type="daily_grant"`, ~300 points, valid 7 days)
//! is issued on the day's **first login** — the desktop entry point additionally
//! exposes an explicit claim (`POST /api/web/desktop/v1/login/points/grant`),
//! mirroring what the official app calls on launch. The reference
//! implementation (`niyouqianma/workbuddy2api-hub` v2.7.3 `_claim_desktop_grant`)
//! uses exactly that endpoint.
//!
//! Two modes:
//! * **read-only** (default) — read the income ledger and report success if
//!   today already has a `daily_grant` row; otherwise report the account as
//!   needing a fresh web login. Never writes upstream state.
//! * **claim** (`checkin.claim_enabled = true`) — additionally POST the desktop
//!   grant. This is a state-changing write, so it stays opt-in.
//!
//! ```text
//! GET  {host}/api/web/auth/v1/user_info            -> trusted_device, session state
//! GET  {host}/api/web/points/v2/bills?type=income  -> daily_grant rows
//! POST {host}/api/web/desktop/v1/login/points/grant -> {granted: bool}
//! ```
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/{client,activity}.py`,
//! captured 2026-12-05; claim endpoint and read/claim split cross-checked
//! against `niyouqianma/workbuddy2api-hub` v2.7.3, 2026-12-16.

use async_trait::async_trait;
use serde_json::Value;

use crate::account_service::AuthorizationContext;
use crate::checkin::{
    CheckinErrorCategory, CheckinExecutor, CheckinOutcome, CheckinProbe, CheckinRequest,
    CheckinStatus,
};
use crate::config::{ProviderKind, Region};
use crate::error::GatewayError;

use crate::providers::raccoon::{RaccoonCredential, RaccoonHttp};

pub struct RaccoonCheckinExecutor {
    http: RaccoonHttp,
    region: Region,
    /// When true, a missing daily grant is claimed through the desktop grant
    /// endpoint. A write from the gateway, so it is opt-in.
    claim_enabled: bool,
}

impl RaccoonCheckinExecutor {
    pub fn new(region: Region, client: reqwest::Client) -> Self {
        Self {
            http: RaccoonHttp::new(client),
            region,
            claim_enabled: false,
        }
    }

    /// Claim mode: a missing grant is claimed through the desktop endpoint.
    pub fn with_claim(region: Region, claim_enabled: bool, client: reqwest::Client) -> Self {
        Self {
            http: RaccoonHttp::new(client),
            region,
            claim_enabled,
        }
    }

    /// Tests only: point the client at one mock server.
    pub fn with_base(region: Region, client: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            http: RaccoonHttp::with_base(client, base),
            region,
            claim_enabled: false,
        }
    }

    /// Tests only: base + claim mode.
    pub fn with_base_claim(
        region: Region,
        client: reqwest::Client,
        base: impl Into<String>,
        claim_enabled: bool,
    ) -> Self {
        Self {
            http: RaccoonHttp::with_base(client, base),
            region,
            claim_enabled,
        }
    }

    pub fn claim_enabled(&self) -> bool {
        self.claim_enabled
    }

    fn credential(
        &self,
        authorization: &AuthorizationContext,
    ) -> Result<RaccoonCredential, GatewayError> {
        if self.region != authorization.region {
            return Err(GatewayError::unsupported(
                "Raccoon check-in is not available for this account's region",
            ));
        }
        let credential = authorization
            .credential
            .as_ref()
            .ok_or_else(|| GatewayError::auth_invalid("Raccoon account has no credential"))?;
        RaccoonCredential::from_credential(credential)
    }

    /// Business date in Asia/Shanghai (the date the upstream grants on).
    fn business_date(now: chrono::DateTime<chrono::Utc>) -> String {
        use chrono::FixedOffset;
        let offset = FixedOffset::east_opt(8 * 3600).expect("UTC+8");
        now.with_timezone(&offset).format("%Y-%m-%d").to_string()
    }
}

/// Whether the income ledger has a `daily_grant` row for `business_date`.
pub fn has_today_grant(bills: &Value, business_date: &str) -> bool {
    let Some(items) = bills
        .get("data")
        .and_then(|data| data.get("items"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    items.iter().any(|item| {
        let kind = item
            .get("biz_type")
            .or_else(|| item.get("bizType"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind != "daily_grant" {
            return false;
        }
        let created = item
            .get("created_at")
            .or_else(|| item.get("createdAt"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        created.starts_with(business_date)
    })
}

#[async_trait]
impl CheckinExecutor for RaccoonCheckinExecutor {
    fn supports(&self, kind: ProviderKind) -> bool {
        kind == ProviderKind::Raccoon
    }

    async fn check_status(
        &self,
        _request: &CheckinRequest,
        authorization: &AuthorizationContext,
    ) -> Result<CheckinProbe, GatewayError> {
        let credential = self.credential(authorization)?;
        let bills = self.http.get_income_bills(&credential).await?;
        let today = Self::business_date(chrono::Utc::now());
        if has_today_grant(&bills, &today) {
            return Ok(CheckinProbe::confirmed(CheckinStatus::AlreadyCheckedIn));
        }
        Ok(CheckinProbe::Unknown)
    }

    async fn checkin(
        &self,
        _request: &CheckinRequest,
        authorization: &AuthorizationContext,
    ) -> Result<CheckinOutcome, GatewayError> {
        let credential = self.credential(authorization)?;
        // Session state first: a flagged/foreign-device session gets no grant
        // no matter how often we read, and must be re-imported after a web login.
        let user_info = self.http.visit(&credential).await?;
        if session_needs_relogin(&user_info) {
            return Ok(CheckinOutcome::Failed {
                category: CheckinErrorCategory::Auth,
                summary: "Raccoon session is bound to another device or flagged; sign in \
                          in the browser again and re-import the xhx_token"
                    .into(),
            });
        }
        let bills = self.http.get_income_bills(&credential).await?;
        let today = Self::business_date(chrono::Utc::now());
        if has_today_grant(&bills, &today) {
            // Claim mode still confirms idempotency cheaply: the upstream grant
            // is a no-op once credited, so skip the write and report already.
            return Ok(CheckinOutcome::AlreadyCheckedIn {
                summary: format!("Raccoon already granted today's daily bonus ({today})"),
            });
        }
        if self.claim_enabled {
            // The desktop login bonus is the upstream's own claim path; the
            // upstream is idempotent per day, so a second POST answers
            // `granted: false` without a second credit.
            match self.http.claim_desktop_grant(&credential).await {
                Ok(true) => {
                    return Ok(CheckinOutcome::Succeeded {
                        summary: format!("Raccoon desktop daily bonus claimed ({today})"),
                    });
                }
                Ok(false) => {
                    // Not granted (already claimed today, or the account is not
                    // eligible) — re-read the ledger to decide honestly.
                    if let Ok(bills) = self.http.get_income_bills(&credential).await {
                        if has_today_grant(&bills, &today) {
                            return Ok(CheckinOutcome::AlreadyCheckedIn {
                                summary: format!(
                                    "Raccoon already granted today's daily bonus ({today})"
                                ),
                            });
                        }
                    }
                    return Ok(CheckinOutcome::Failed {
                        category: CheckinErrorCategory::Upstream,
                        summary: format!(
                            "Raccoon did not grant today's daily bonus ({today}); the account \
                             may be ineligible or the grant window has not opened"
                        ),
                    });
                }
                Err(error) if error.kind == crate::error::ErrorKind::AuthExpired => {
                    return Ok(CheckinOutcome::Failed {
                        category: CheckinErrorCategory::Auth,
                        summary: "Raccoon session expired; log in again and re-import".into(),
                    });
                }
                Err(error) => return Err(error),
            }
        }
        // Read-only mode: no grant and the session is healthy. The grant only
        // appears on a fresh login, which this gateway never performs on the
        // user's behalf.
        Ok(CheckinOutcome::Failed {
            category: CheckinErrorCategory::Upstream,
            summary: format!(
                "Raccoon has not granted today's daily bonus ({today}); it is issued on the \
                 first login of the day — open the client/web once, or enable \
                 `checkin.claim_enabled` to let the gateway claim it"
            ),
        })
    }
}

/// `user_info` marks `needs_relogin` / `device_session_mismatch` for sessions
/// bound to another device or flagged by risk control.
fn session_needs_relogin(value: &Value) -> bool {
    let data = value.get("data").unwrap_or(value);
    if data.get("needs_relogin").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let state = data
        .get("device_bind_state")
        .or_else(|| data.get("trusted_device"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    state == "suspicious" || state == "device_session_mismatch"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Credential;
    use crate::test_support::{spawn_server, Reply};
    use serde_json::json;

    const USER_INFO: &str = "/api/web/auth/v1/user_info";
    const BILLS: &str = "/api/web/points/v2/bills";

    fn context() -> AuthorizationContext {
        AuthorizationContext {
            account_id: "acc-1".into(),
            provider: "raccoon-cn".into(),
            kind: ProviderKind::Raccoon,
            region: Region::Cn,
            enabled: true,
            auth_status: crate::accounts::AuthStatus::Valid,
            credential: Some(Credential::from_value(json!({
                "access_token": "eyJhbGciOi.eyJ1aWQiOiJ1LTkifQ.sig",
                "uid": "u-1",
            }))),
            credential_revision: Some(0),
        }
    }

    fn request() -> CheckinRequest {
        CheckinRequest {
            account_id: "acc-1".into(),
            kind: ProviderKind::Raccoon,
            region: Region::Cn,
            business_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            timezone: "Asia/Shanghai".into(),
            attempt: 1,
        }
    }

    fn healthy() -> String {
        json!({"data": {"trusted_device": "trusted", "needs_relogin": false}}).to_string()
    }

    fn bills(today_grant: bool) -> String {
        let today = RaccoonCheckinExecutor::business_date(chrono::Utc::now());
        let mut items = vec![json!({
            "biz_type": "daily_grant", "created_at": format!("{today}T00:05:00Z"), "points": 300
        })];
        if !today_grant {
            items.clear();
            items.push(json!({"biz_type": "daily_grant", "created_at": "2026-01-01T00:05:00Z"}));
        }
        json!({"data": {"items": items}}).to_string()
    }

    #[tokio::test]
    async fn a_today_grant_reads_as_already_checked_in() {
        let server = spawn_server(|request| match request.path() {
            BILLS => Reply::json(200, bills(true)),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let executor = RaccoonCheckinExecutor::with_base(
            Region::Cn,
            reqwest::Client::new(),
            server.base_url.clone(),
        );
        let probe = executor
            .check_status(&request(), &context())
            .await
            .expect("status");
        assert_eq!(
            probe,
            CheckinProbe::confirmed(CheckinStatus::AlreadyCheckedIn)
        );
    }

    #[tokio::test]
    async fn a_missing_grant_is_a_failure_with_the_relogin_reason() {
        let server = spawn_server(|request| match request.path() {
            USER_INFO => Reply::json(200, healthy()),
            BILLS => Reply::json(200, bills(false)),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let executor = RaccoonCheckinExecutor::with_base(
            Region::Cn,
            reqwest::Client::new(),
            server.base_url.clone(),
        );
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("checkin");
        match outcome {
            CheckinOutcome::Failed { summary, .. } => {
                assert!(summary.contains("first login of the day"), "{summary}");
                assert!(summary.contains("checkin.claim_enabled"), "{summary}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn claim_mode_claims_the_desktop_grant() {
        let server = spawn_server(|request| match request.path() {
            USER_INFO => Reply::json(200, healthy()),
            BILLS => Reply::json(200, bills(false)),
            "/api/web/desktop/v1/login/points/grant" => {
                Reply::json(200, json!({"data": {"granted": true}}).to_string())
            }
            _ => Reply::json(404, "{}"),
        })
        .await;
        let executor = RaccoonCheckinExecutor::with_base_claim(
            Region::Cn,
            reqwest::Client::new(),
            server.base_url.clone(),
            true,
        );
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("checkin");
        assert!(
            matches!(outcome, CheckinOutcome::Succeeded { .. }),
            "unexpected {outcome:?}"
        );
        assert!(server
            .requests()
            .iter()
            .any(|sent| sent.path() == "/api/web/desktop/v1/login/points/grant"));
    }

    #[tokio::test]
    async fn a_flagged_session_reports_relogin() {
        let server = spawn_server(|request| match request.path() {
            USER_INFO => Reply::json(
                200,
                json!({"data": {"device_bind_state": "device_session_mismatch"}}).to_string(),
            ),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let executor = RaccoonCheckinExecutor::with_base(
            Region::Cn,
            reqwest::Client::new(),
            server.base_url.clone(),
        );
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("checkin");
        assert!(matches!(
            outcome,
            CheckinOutcome::Failed {
                category: CheckinErrorCategory::Auth,
                ..
            }
        ));
    }
}
