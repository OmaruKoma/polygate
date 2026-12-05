//! Loomy daily login bonus executor (CN only).
//!
//! Loomy 2.0 moved the bonus to the workspace host and replaced the old
//! points-only shape with a real daily check-in:
//!
//! ```text
//! GET  {workspace}/api/workspace/auth/points-summary
//!      -> data.dailyCheckIn { status: available|claimed|inactive, amount,
//!                             businessDate, resetsAt }
//! POST {workspace}/api/workspace/points/daily-check-in
//!      body {"businessDate":"YYYY-MM-DD"}
//!      -> data.dailyCheckIn { status:"claimed", amount, businessDate, resetsAt }
//! ```
//!
//! Verified 2026-12-04 with a real session: the write is idempotent per
//! business date (a second POST answers `claimed` again), authentication is the
//! login session in the `token` header plus `X-Loomy-Client`, and a genuine
//! free-point grant can additionally demand a captcha
//! (`FREE_REWARD_VERIFICATION_REQUIRED`). That challenge opens in the desktop
//! window and is **not** solved here: a challenge is reported as a failed claim
//! with the reason, never retried blindly.
//!
//! Claims change account state, so they only run when `checkin.claim_enabled`
//! is set for the provider.

use async_trait::async_trait;

use crate::account_service::AuthorizationContext;
use crate::checkin::{
    CheckinErrorCategory, CheckinExecutor, CheckinOutcome, CheckinProbe, CheckinRequest,
    CheckinStatus,
};
use crate::config::{ProviderKind, Region};
use crate::error::GatewayError;

use crate::providers::loomy::{daily_check_in, LoomyCredential, LoomyHttp};

const CAPTCHA_REQUIRED: &str = "FREE_REWARD_VERIFICATION_REQUIRED";

pub struct LoomyCheckinExecutor {
    http: LoomyHttp,
    region: Region,
    claim_enabled: bool,
}

impl LoomyCheckinExecutor {
    pub fn new(region: Region, claim_enabled: bool, client: reqwest::Client) -> Self {
        Self {
            http: LoomyHttp::new(client),
            region,
            claim_enabled,
        }
    }

    /// Tests only: point both hosts at one mock server.
    pub fn with_base(
        region: Region,
        claim_enabled: bool,
        client: reqwest::Client,
        base: impl Into<String>,
    ) -> Self {
        Self {
            http: LoomyHttp::with_base(client, base),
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
    ) -> Result<LoomyCredential, GatewayError> {
        if self.region != authorization.region {
            return Err(GatewayError::unsupported(
                "Loomy check-in is not available for this account's region",
            ));
        }
        let credential = authorization
            .credential
            .as_ref()
            .ok_or_else(|| GatewayError::auth_invalid("Loomy account has no credential"))?;
        LoomyCredential::from_credential(credential)
    }

    /// Business date in Asia/Shanghai, which is the date the workspace reports.
    fn business_date(now: chrono::DateTime<chrono::Utc>) -> String {
        use chrono::FixedOffset;
        let offset = FixedOffset::east_opt(8 * 3600).expect("UTC+8");
        now.with_timezone(&offset).format("%Y-%m-%d").to_string()
    }
}

#[async_trait]
impl CheckinExecutor for LoomyCheckinExecutor {
    fn supports(&self, kind: ProviderKind) -> bool {
        kind == ProviderKind::Loomy
    }

    async fn check_status(
        &self,
        _request: &CheckinRequest,
        authorization: &AuthorizationContext,
    ) -> Result<CheckinProbe, GatewayError> {
        let credential = self.credential(authorization)?;
        let value = self.http.get_points(&credential).await?;
        match daily_check_in(&value) {
            Some(state) if state.status == "claimed" => {
                Ok(CheckinProbe::confirmed(CheckinStatus::AlreadyCheckedIn))
            }
            Some(state) if state.status == "inactive" => Err(GatewayError::unsupported(
                "Loomy reports no active daily bonus for this account",
            )),
            _ => Ok(CheckinProbe::Unknown),
        }
    }

    async fn checkin(
        &self,
        _request: &CheckinRequest,
        authorization: &AuthorizationContext,
    ) -> Result<CheckinOutcome, GatewayError> {
        let credential = self.credential(authorization)?;
        let value = self.http.get_points(&credential).await?;
        let today = Self::business_date(chrono::Utc::now());
        match daily_check_in(&value) {
            Some(state) if state.status == "claimed" => {
                return Ok(CheckinOutcome::AlreadyCheckedIn {
                    summary: format!(
                        "Loomy reports {} as already claimed ({} points)",
                        state.business_date, state.amount
                    ),
                });
            }
            Some(state) if state.status == "inactive" => {
                return Err(GatewayError::unsupported(
                    "Loomy reports no active daily bonus for this account",
                ));
            }
            _ => {}
        }
        if !self.claim_enabled {
            return Ok(CheckinOutcome::Failed {
                category: CheckinErrorCategory::Other,
                summary: "Loomy daily bonus claim is disabled; set the provider option \
                          `checkin.claim_enabled = true` to allow claims"
                    .into(),
            });
        }
        let claimed = match self.http.daily_check_in(&credential, &today).await {
            Ok(value) => value,
            Err(error)
                if error.message.contains(CAPTCHA_REQUIRED) || error.message.contains("验证码") =>
            {
                return Ok(CheckinOutcome::Failed {
                    category: CheckinErrorCategory::Other,
                    summary: "Loomy requires an in-app captcha for today's bonus; \
                              claim it once in the desktop client"
                        .into(),
                });
            }
            Err(error) => return Err(error),
        };
        // The workspace answers a captcha challenge with HTTP 200 and
        // `success:false`; it is not a claim failure to retry blindly.
        if claimed.get("success").and_then(serde_json::Value::as_bool) == Some(false) {
            let code = claimed
                .get("code")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if code == CAPTCHA_REQUIRED {
                return Ok(CheckinOutcome::Failed {
                    category: CheckinErrorCategory::Other,
                    summary: "Loomy requires an in-app captcha for today's bonus;                               claim it once in the desktop client"
                        .into(),
                });
            }
            let message = claimed
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Loomy rejected the claim");
            return Ok(CheckinOutcome::Failed {
                category: CheckinErrorCategory::Upstream,
                summary: message.chars().take(160).collect(),
            });
        }
        match daily_check_in(&claimed) {
            Some(state) if state.status == "claimed" => Ok(CheckinOutcome::Succeeded {
                summary: format!("Loomy daily bonus claimed ({} points)", state.amount),
            }),
            _ => Ok(CheckinOutcome::Failed {
                category: CheckinErrorCategory::Upstream,
                summary: "Loomy accepted the claim but did not confirm it; retry later".into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Credential;
    use crate::test_support::{spawn_server, Reply};
    use serde_json::json;

    const SUMMARY: &str = "/api/workspace/auth/points-summary";
    const CHECKIN: &str = "/api/workspace/points/daily-check-in";

    fn context() -> AuthorizationContext {
        AuthorizationContext {
            account_id: "acc-1".into(),
            provider: "loomy-cn".into(),
            kind: ProviderKind::Loomy,
            region: Region::Cn,
            enabled: true,
            auth_status: crate::accounts::AuthStatus::Valid,
            credential: Some(Credential::from_value(json!({
                "session": "0123456789abcdef0123456789abcdef",
                "userid": "261030131133345791",
            }))),
            credential_revision: Some(0),
        }
    }

    fn request() -> CheckinRequest {
        CheckinRequest {
            account_id: "acc-1".into(),
            kind: ProviderKind::Loomy,
            region: Region::Cn,
            business_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(),
            timezone: "Asia/Shanghai".into(),
            attempt: 1,
        }
    }

    fn summary(status: &str, date: &str) -> String {
        json!({"success": true, "data": {"permanent": 2287, "daily": 4999,
            "dailyCheckIn": {"status": status, "amount": 5000,
                "businessDate": date, "resetsAt": "2026-12-04T16:00:00.000Z"}}})
        .to_string()
    }

    #[tokio::test]
    async fn an_available_bonus_is_claimed() {
        let server = spawn_server(|request| match request.path() {
            SUMMARY => Reply::json(200, summary("available", "2026-12-04")),
            CHECKIN => Reply::json(200, summary("claimed", "2026-12-04")),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let executor = LoomyCheckinExecutor::with_base(
            Region::Cn,
            true,
            reqwest::Client::new(),
            server.base_url.clone(),
        );
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("checkin");
        assert!(
            matches!(outcome, CheckinOutcome::Succeeded { .. }),
            "{outcome:?}"
        );
        let claim = server
            .requests()
            .into_iter()
            .find(|request| request.path() == CHECKIN)
            .expect("claim");
        assert!(claim.header("token").is_some());
        assert_eq!(claim.header("x-loomy-client"), Some("loomy-desktop/2.0.0"));
    }

    #[tokio::test]
    async fn an_already_claimed_bonus_never_writes() {
        let server = spawn_server(|_| Reply::json(200, summary("claimed", "2026-12-04"))).await;
        let executor = LoomyCheckinExecutor::with_base(
            Region::Cn,
            true,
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
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("checkin");
        assert!(matches!(outcome, CheckinOutcome::AlreadyCheckedIn { .. }));
        assert!(server
            .requests()
            .iter()
            .all(|request| request.path() != CHECKIN));
    }

    #[tokio::test]
    async fn a_disabled_claim_only_reads() {
        let server = spawn_server(|_| Reply::json(200, summary("available", "2026-12-04"))).await;
        let executor = LoomyCheckinExecutor::with_base(
            Region::Cn,
            false,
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
                category: CheckinErrorCategory::Other,
                ..
            }
        ));
        assert!(server
            .requests()
            .iter()
            .all(|request| request.path() != CHECKIN));
    }

    #[tokio::test]
    async fn a_captcha_challenge_is_reported_not_retried() {
        let server = spawn_server(|request| match request.path() {
            SUMMARY => Reply::json(200, summary("available", "2026-12-04")),
            CHECKIN => Reply::json(
                200,
                json!({
                    "success": false, "code": "FREE_REWARD_VERIFICATION_REQUIRED",
                    "error": "领取奖励需要完成安全验证"
                })
                .to_string(),
            ),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let executor = LoomyCheckinExecutor::with_base(
            Region::Cn,
            true,
            reqwest::Client::new(),
            server.base_url.clone(),
        );
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("checkin");
        match outcome {
            CheckinOutcome::Failed { summary, .. } => assert!(summary.contains("captcha")),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|request| request.path() == CHECKIN)
                .count(),
            1
        );
    }
}
