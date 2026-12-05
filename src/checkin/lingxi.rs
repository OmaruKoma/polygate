//! Lingxi daily compute-credit claim executor (CN only).
//!
//! Evidence: live probe 2026-12-05. The "AI每日畅想计划" campaign
//! (`campaign_id = 8`, 2026-11-01 ~ 2026-12-31) grants 200 compute-credits once
//! per phone number per calendar day. The claim is a plain Bearer call on the
//! same host as inference — no desktop client, no 18100 gateway:
//!
//! ```text
//! POST {base}/ai/llm/order-center/public/client/v1/marketing-campaigns/claim
//! body {"campaign_id": 8}
//! ```
//!
//! Response facts that matter:
//! * fresh award: `{"code":0,"data":{"message":"领取成功","status":"SUCCESS",
//!   "claim_no":"MKT-8-…"}}`;
//! * already claimed today: `code:0`, `status:SUCCESS`, message contains
//!   `该手机号已领取` (a second POST is harmless but does not grant again);
//! * bad campaign id: `{"code":1011,"message":"campaign_id 非法"}`;
//! * dead access token: a `3xxx` business `code` (same family as inference).
//!
//! There is **no per-user status endpoint**, so [`check_status`] cannot know
//! whether today was already claimed without making the claim itself; it
//! reports `Unknown` and lets the claim's own idempotent response settle the
//! row. The executor requires the access token to be current: the check-in
//! engine runs [`crate::checkin::AuthRefreshHook`] before calling here, which
//! rotates an expiring Lingxi chain and persists it, so a stale token is never
//! presented.
//!
//! The claim is a write, so it stays behind the provider option
//! `checkin.claim_enabled`.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::account_service::AuthorizationContext;
use crate::checkin::{
    CheckinErrorCategory, CheckinExecutor, CheckinOutcome, CheckinProbe, CheckinRequest,
};
use crate::config::{ProviderKind, Region};
use crate::error::{ErrorKind, GatewayError};

const DEFAULT_BASE: &str = "https://ai.soho.komect.com";
const CLAIM_PATH: &str = "/ai/llm/order-center/public/client/v1/marketing-campaigns/claim";
/// "AI每日畅想计划": 200 compute-credits, once per phone per day.
const CAMPAIGN_ID: i64 = 8;

pub struct LingxiCheckinExecutor {
    http: reqwest::Client,
    base: String,
    claim_enabled: bool,
}

impl LingxiCheckinExecutor {
    pub fn new(claim_enabled: bool, client: reqwest::Client) -> Self {
        Self {
            http: client,
            base: DEFAULT_BASE.to_string(),
            claim_enabled,
        }
    }

    /// Tests only.
    pub fn with_base(
        base: impl Into<String>,
        claim_enabled: bool,
        client: reqwest::Client,
    ) -> Self {
        Self {
            http: client,
            base: base.into().trim_end_matches('/').to_string(),
            claim_enabled,
        }
    }

    fn access_token(authorization: &AuthorizationContext) -> Result<String, GatewayError> {
        let credential = authorization
            .credential
            .as_ref()
            .ok_or_else(|| GatewayError::auth_invalid("Lingxi account has no credential"))?;
        let parsed = crate::providers::lingxi::LingxiCredential::from_credential(
            credential,
            authorization.region,
        )?;
        Ok(parsed.access_token.clone())
    }

    async fn claim(&self, token: &str) -> Result<Value, GatewayError> {
        let response = self
            .http
            .post(format!("{}{CLAIM_PATH}", self.base))
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .json(&json!({ "campaign_id": CAMPAIGN_ID }))
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .map_err(|error| transport_error(&error))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|error| transport_error(&error))?;
        if status == 401 || status == 403 {
            return Err(GatewayError::auth_invalid(
                "Lingxi rejected the access token; re-import the chain",
            ));
        }
        if status == 429 {
            return Err(GatewayError::new(
                ErrorKind::RateLimited,
                "Lingxi rate limited the daily claim",
            ));
        }
        if status >= 500 {
            return Err(GatewayError::upstream_server(format!(
                "Lingxi claim failed (HTTP {status})"
            )));
        }
        let payload: Value = serde_json::from_str(&body).map_err(|_| {
            GatewayError::upstream_server("Lingxi claim returned a body that is not JSON")
                .with_upstream_status(status)
        })?;
        let code = payload
            .get("code")
            .and_then(|code| code.as_i64().or_else(|| code.as_str()?.parse().ok()))
            .unwrap_or(-1);
        if code != 0 {
            let message = payload
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // 3xxx is the token family; surface it as an auth error so the
            // account is flagged rather than retried as a generic failure.
            if (3000..=3999).contains(&code) {
                return Err(GatewayError::auth_invalid(format!(
                    "Lingxi claim rejected the token (code {code}); re-import the chain"
                )));
            }
            return Err(GatewayError::upstream_server(format!(
                "Lingxi claim was rejected (code {code}){}{}",
                if message.is_empty() { "" } else { ": " },
                message
            )));
        }
        Ok(payload)
    }
}

/// Classify a `code:0` claim body into an outcome: a fresh award vs an
/// already-claimed day. The two are distinguished by the `data.message`/status
/// text, since both carry `code:0`.
fn classify_claim(payload: &Value) -> CheckinOutcome {
    let data = payload.get("data").cloned().unwrap_or(Value::Null);
    let message = data
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let claim_no = data
        .get("claim_no")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if message.contains("已领取") {
        return CheckinOutcome::AlreadyCheckedIn {
            summary: "Lingxi reports today's compute-credit bonus as already claimed".into(),
        };
    }
    if message.contains("领取成功") || !claim_no.is_empty() {
        let suffix = if claim_no.is_empty() {
            String::new()
        } else {
            format!(" ({claim_no})")
        };
        return CheckinOutcome::Succeeded {
            summary: format!("Lingxi daily bonus claimed (+200 compute-credits){suffix}"),
        };
    }
    CheckinOutcome::Unknown {
        summary: format!(
            "Lingxi accepted the claim but its result is unclear: {}",
            if message.is_empty() {
                "no message"
            } else {
                &message
            }
        ),
    }
}

fn transport_error(error: &reqwest::Error) -> GatewayError {
    if error.is_timeout() {
        GatewayError::new(ErrorKind::Timeout, "Lingxi claim timed out")
    } else if error.is_connect() {
        GatewayError::new(ErrorKind::Transport, "Lingxi claim connection failed")
    } else {
        GatewayError::new(ErrorKind::Transport, "Lingxi claim transport error")
    }
}

#[async_trait]
impl CheckinExecutor for LingxiCheckinExecutor {
    fn supports(&self, kind: ProviderKind) -> bool {
        kind == ProviderKind::Lingxi
    }

    /// No per-user status endpoint: the claim body itself is idempotent per day,
    /// so this reports `Unknown` and the claim settles the row.
    async fn check_status(
        &self,
        _request: &CheckinRequest,
        authorization: &AuthorizationContext,
    ) -> Result<CheckinProbe, GatewayError> {
        if authorization.region != Region::Cn {
            return Err(GatewayError::unsupported(
                "Lingxi check-in is only available on the CN deployment",
            ));
        }
        Ok(CheckinProbe::Unknown)
    }

    async fn checkin(
        &self,
        _request: &CheckinRequest,
        authorization: &AuthorizationContext,
    ) -> Result<CheckinOutcome, GatewayError> {
        if authorization.region != Region::Cn {
            return Ok(CheckinOutcome::Unsupported);
        }
        if !self.claim_enabled {
            return Ok(CheckinOutcome::Failed {
                category: CheckinErrorCategory::Other,
                summary: "Lingxi daily claim is disabled; set the provider option \
                          `checkin.claim_enabled = true` to allow claims"
                    .into(),
            });
        }
        let token = Self::access_token(authorization)?;
        let payload = self.claim(&token).await?;
        Ok(classify_claim(&payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Credential;
    use crate::test_support::{spawn_server, Reply};
    use serde_json::json;

    fn context() -> AuthorizationContext {
        AuthorizationContext {
            account_id: "acct-1".into(),
            provider: "lingxi-cn".into(),
            kind: ProviderKind::Lingxi,
            region: Region::Cn,
            enabled: true,
            auth_status: crate::accounts::AuthStatus::Valid,
            credential: Some(Credential::from_value(json!({
                "access_token": "v2_agent_access",
                "refresh_token": "v2_agent_refresh",
                "access_expires_at": 9_999_999_999i64,
                "refresh_expires_at": 9_999_999_999i64,
            }))),
            credential_revision: Some(1),
        }
    }

    fn request() -> CheckinRequest {
        CheckinRequest {
            account_id: "acct-1".into(),
            kind: ProviderKind::Lingxi,
            region: Region::Cn,
            business_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            timezone: "Asia/Shanghai".into(),
            attempt: 1,
        }
    }

    fn granted() -> String {
        json!({"code":0,"data":{"message":"领取成功","status":"SUCCESS","claim_no":"MKT-8-abc"}})
            .to_string()
    }

    fn already() -> String {
        json!({"code":0,"data":{"message":"该手机号已领取","status":"SUCCESS"}}).to_string()
    }

    #[tokio::test]
    async fn a_fresh_claim_succeeds_and_sends_campaign_8() {
        let server = spawn_server(|request| {
            assert_eq!(request.path(), CLAIM_PATH);
            assert_eq!(request.method, "POST");
            assert_eq!(
                request.header("authorization"),
                Some("Bearer v2_agent_access")
            );
            let body: Value = serde_json::from_str(&request.body).unwrap();
            assert_eq!(body["campaign_id"], 8);
            Reply::json(200, granted())
        })
        .await;
        let executor =
            LingxiCheckinExecutor::with_base(server.base_url.clone(), true, reqwest::Client::new());
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("claim");
        assert!(
            matches!(outcome, CheckinOutcome::Succeeded { .. }),
            "{outcome:?}"
        );
        assert!(outcome.summary().contains("+200"));
    }

    #[tokio::test]
    async fn an_already_claimed_day_is_reported_as_such() {
        let server = spawn_server(|_| Reply::json(200, already())).await;
        let executor =
            LingxiCheckinExecutor::with_base(server.base_url.clone(), true, reqwest::Client::new());
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("claim");
        assert!(matches!(outcome, CheckinOutcome::AlreadyCheckedIn { .. }));
    }

    #[tokio::test]
    async fn a_dead_token_is_an_auth_error() {
        let server = spawn_server(|_| {
            Reply::json(
                200,
                json!({"code":3004,"message":"token 无效或已过期"}).to_string(),
            )
        })
        .await;
        let executor =
            LingxiCheckinExecutor::with_base(server.base_url.clone(), true, reqwest::Client::new());
        let error = executor
            .checkin(&request(), &context())
            .await
            .expect_err("dead token");
        assert_eq!(error.kind, ErrorKind::AuthInvalid);
    }

    #[tokio::test]
    async fn a_disabled_claim_never_writes() {
        let server = spawn_server(|_| Reply::json(200, granted())).await;
        let executor = LingxiCheckinExecutor::with_base(
            server.base_url.clone(),
            false,
            reqwest::Client::new(),
        );
        let outcome = executor
            .checkin(&request(), &context())
            .await
            .expect("claim");
        assert!(matches!(
            outcome,
            CheckinOutcome::Failed {
                category: CheckinErrorCategory::Other,
                ..
            }
        ));
        assert!(outcome.summary().contains("checkin.claim_enabled"));
        assert!(server.requests().is_empty());
    }

    #[tokio::test]
    async fn status_is_unknown_because_there_is_no_per_user_endpoint() {
        let executor = LingxiCheckinExecutor::new(true, reqwest::Client::new());
        let probe = executor
            .check_status(&request(), &context())
            .await
            .expect("status");
        assert_eq!(probe, CheckinProbe::Unknown);
    }
}
