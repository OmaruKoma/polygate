//! DuMate daily login bonus executor (CN only).
//!
//! The bonus endpoints authenticate with the Baidu console cookie jar that the
//! DuMate account stores next to its gateway bearer. There is no license
//! involved (the retired Comate IDE integration never had access to them).
//!
//! ```text
//! GET  {console}/api/dumate/points/loginBonusInfo
//! POST {console}/api/dumate/points/loginBonus   body {}
//! ```
//!
//! Captured 2026-12-04 from qianfan-desktop-app 1.0.100. Facts this adapter
//! depends on:
//!
//! * the write carries a `csrftoken: <timestamp>|<hex>` header whose value is
//!   exactly the `bce-user-info` cookie (quoted there); a self-generated token
//!   is rejected with "登录凭证已过期". The executor derives the header from
//!   the cookie instead of asking for a second secret;
//! * the claim is idempotent per day: a second POST answers `result: true`
//!   without granting again, so the pre-read (`hasIssued`) decides between
//!   `AlreadyCheckedIn` and a real claim;
//! * the daily award is 500 points (`signInDays` gains one entry, `totalTimes`
//!   increments by one);
//! * no device header is required for this endpoint (verified live without
//!   `X-Dumate-Device-Id`).
//!
//! The cookie is a secret: it is read from the account credential
//! (`console_cookie`) and never logged. Claims change account state, so they
//! only run when `checkin.claim_enabled` is set for the provider.

use async_trait::async_trait;
use serde_json::Value;

use crate::account_service::AuthorizationContext;
use crate::checkin::{
    CheckinErrorCategory, CheckinExecutor, CheckinOutcome, CheckinProbe, CheckinRequest,
    CheckinStatus,
};
use crate::config::{ProviderKind, Region};
use crate::error::GatewayError;

const DEFAULT_CONSOLE: &str = "https://console.bce.baidu.com";
const INFO_PATH: &str = "/api/dumate/points/loginBonusInfo";
const CLAIM_PATH: &str = "/api/dumate/points/loginBonus";

/// The console rejects the write with this message when the session or the
/// derived CSRF header is not accepted.
const EXPIRED_MARKER: &str = "登录凭证已过期";

pub struct DumateCheckinExecutor {
    http: reqwest::Client,
    console: String,
    claim_enabled: bool,
}

impl DumateCheckinExecutor {
    pub fn new(claim_enabled: bool, client: reqwest::Client) -> Self {
        Self {
            http: client,
            console: DEFAULT_CONSOLE.to_string(),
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
            console: base.into(),
            claim_enabled,
        }
    }

    pub fn claim_enabled(&self) -> bool {
        self.claim_enabled
    }

    fn cookie(authorization: &AuthorizationContext) -> Result<String, GatewayError> {
        let credential = authorization
            .credential
            .as_ref()
            .ok_or_else(|| GatewayError::auth_invalid("DuMate account has no credential"))?;
        crate::providers::dumate::credential::console_cookie(credential).map_err(|error| {
            if error.kind == crate::error::ErrorKind::Unsupported {
                error
            } else {
                GatewayError::auth_invalid(
                    "DuMate cookie is invalid; copy the full console Cookie header including \
                     bce-user-info after signing in again",
                )
            }
        })
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        cookie: &str,
        csrf: &str,
    ) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.console))
            .header("Cookie", cookie)
            .header("Content-Type", "application/json")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Origin", DEFAULT_CONSOLE)
            .header("X-Dumate-Client-Type", "desktop")
            .header("dumate-version", "1.0.100")
            .header("X-Dumate-Channel", "default")
            .header("csrftoken", csrf)
            .header("Referer", format!("{DEFAULT_CONSOLE}/"))
            .header(reqwest::header::USER_AGENT, "qianfan-desktop-app/1.0.100")
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        stage: &str,
        cookie: &str,
        body: Option<&Value>,
    ) -> Result<Value, GatewayError> {
        let csrf = crate::providers::dumate::credential::console_csrf(cookie).ok_or_else(|| {
            GatewayError::auth_invalid(
                "DuMate cookie has no bce-user-info entry; copy the full console Cookie header \
                 after signing in again",
            )
        })?;
        let mut request = self.request(method, path, cookie, &csrf);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| transport_error(&error, stage))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|error| transport_error(&error, stage))?;
        if status == 401 || status == 403 {
            return Err(GatewayError::auth_invalid(
                "DuMate rejected the cookie; sign in again and re-import it",
            ));
        }
        if status == 429 {
            return Err(GatewayError::new(
                crate::error::ErrorKind::RateLimited,
                "DuMate rate limited the check-in request",
            ));
        }
        if status >= 500 {
            return Err(GatewayError::upstream_server(format!(
                "DuMate {stage} failed (HTTP {status})"
            )));
        }
        let payload: Value = serde_json::from_str(&body).map_err(|_| {
            GatewayError::upstream_server(format!(
                "DuMate {stage} returned a response that is not JSON"
            ))
            .with_upstream_status(status)
        })?;
        envelope(payload, stage)
    }

    async fn info(&self, cookie: &str) -> Result<Value, GatewayError> {
        self.send(reqwest::Method::GET, INFO_PATH, "status", cookie, None)
            .await
    }

    async fn claim(&self, cookie: &str) -> Result<Value, GatewayError> {
        let empty = Value::Object(Default::default());
        self.send(
            reqwest::Method::POST,
            CLAIM_PATH,
            "claim",
            cookie,
            Some(&empty),
        )
        .await
    }
}

fn envelope(payload: Value, stage: &str) -> Result<Value, GatewayError> {
    let success = payload
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if success {
        return Ok(payload.get("result").cloned().unwrap_or(Value::Null));
    }
    let message = message_of(&payload);
    if message.contains(EXPIRED_MARKER) {
        return Err(GatewayError::auth_invalid(
            "DuMate session expired; sign in to the DuMate client again and re-import the cookie",
        ));
    }
    Err(GatewayError::upstream_server(format!(
        "DuMate {stage} was rejected{}",
        if message.is_empty() {
            String::new()
        } else {
            format!(": {message}")
        }
    )))
}

/// `message` is a string on most responses and `{ "global": "..." }` on the
/// login-bonus write.
fn message_of(payload: &Value) -> String {
    match payload.get("message") {
        Some(Value::String(message)) => message.trim().to_string(),
        Some(Value::Object(map)) => map
            .get("global")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

fn has_issued(info: &Value) -> bool {
    info.get("hasIssued")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn transport_error(error: &reqwest::Error, stage: &str) -> GatewayError {
    if error.is_timeout() {
        GatewayError::new(
            crate::error::ErrorKind::Timeout,
            format!("DuMate {stage} timed out"),
        )
    } else if error.is_connect() {
        GatewayError::new(
            crate::error::ErrorKind::Transport,
            "DuMate connection failed",
        )
    } else {
        GatewayError::new(crate::error::ErrorKind::Transport, "DuMate transport error")
    }
}

#[async_trait]
impl CheckinExecutor for DumateCheckinExecutor {
    fn supports(&self, kind: ProviderKind) -> bool {
        kind == ProviderKind::Dumate
    }

    async fn check_status(
        &self,
        _request: &CheckinRequest,
        authorization: &AuthorizationContext,
    ) -> Result<CheckinProbe, GatewayError> {
        if authorization.region != Region::Cn {
            return Err(GatewayError::unsupported(
                "DuMate daily bonus is only available on the CN console",
            ));
        }
        let cookie = Self::cookie(authorization)?;
        let info = self.info(&cookie).await?;
        if has_issued(&info) {
            return Ok(CheckinProbe::confirmed(CheckinStatus::AlreadyCheckedIn));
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
        let cookie = Self::cookie(authorization)?;
        // The pre-read is a GET: if it fails, nothing was claimed and the day is
        // definitively *not* done. Report `Failed` (auto-retryable) instead of
        // letting the error path mark the day `Unknown`, which the scheduler
        // never retries — that is how a single connect blip at 00:05 used to
        // strand the whole day.
        let info = match self.info(&cookie).await {
            Ok(info) => info,
            Err(error) if error.kind.blames_account() => {
                // An auth rejection must reach the service's error path so the
                // account is flagged, not be flattened into a retryable failure.
                return Err(error);
            }
            Err(error) => {
                let category = CheckinErrorCategory::from_error_kind(error.kind);
                return Ok(CheckinOutcome::Failed {
                    category,
                    summary: format!(
                        "DuMate daily bonus status could not be read ({}); nothing was \
                         claimed, retrying",
                        error.message
                    )
                    .chars()
                    .take(200)
                    .collect(),
                });
            }
        };
        if has_issued(&info) {
            return Ok(CheckinOutcome::AlreadyCheckedIn {
                summary: "DuMate reports today's login bonus as already claimed".into(),
            });
        }
        if !self.claim_enabled {
            return Ok(CheckinOutcome::Failed {
                category: CheckinErrorCategory::Other,
                summary: "DuMate daily bonus claim is disabled; set the provider option \
                          `checkin.claim_enabled = true` to allow claims"
                    .into(),
            });
        }
        let result = self.claim(&cookie).await?;
        if result.as_bool() == Some(true) {
            return Ok(CheckinOutcome::Succeeded {
                summary: "DuMate daily login bonus claimed (+500 points)".into(),
            });
        }
        Ok(CheckinOutcome::Failed {
            category: CheckinErrorCategory::Upstream,
            summary: "DuMate accepted the claim request but did not confirm it; retry later".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::accounts::Credential;
    use crate::test_support::{spawn_server, Reply};

    const COOKIE: &str = "BDUSS=secret; bce-user-info=\"2026-12-04T04:46:22Z|cd17fc5c699fc1b66f879e3b0c4bd74a\"; bce-locale=zh-cn";

    fn context(cookie: Option<&str>) -> AuthorizationContext {
        let mut value = json!({ "access_token": "b6517840-4e9a-464e-ae17-3325c34f8973", "account_id": "5c85f4ddc1624cfda4c3953aa5fe74b7", "device_id": "1|windows.x" });
        if let Some(cookie) = cookie {
            value["console_cookie"] = json!(cookie);
        }
        AuthorizationContext {
            account_id: "acct-1".into(),
            provider: "dumate-cn".into(),
            kind: ProviderKind::Dumate,
            region: Region::Cn,
            enabled: true,
            auth_status: crate::accounts::AuthStatus::Valid,
            credential: Some(Credential::from_value(value)),
            credential_revision: Some(0),
        }
    }

    fn request() -> CheckinRequest {
        CheckinRequest {
            account_id: "acct-1".into(),
            kind: ProviderKind::Dumate,
            region: Region::Cn,
            business_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(),
            timezone: "Asia/Shanghai".into(),
            attempt: 1,
        }
    }

    fn info(issued: bool) -> String {
        let days = if issued {
            json!(["2026-12-03", "2026-12-04"])
        } else {
            json!(["2026-12-03"])
        };
        json!({
            "code": 0,
            "success": true,
            "result": {
                "totalTimes": if issued { 2 } else { 1 },
                "totalPoints": if issued { 1000 } else { 500 },
                "hasIssued": issued,
                "signInDays": days,
            }
        })
        .to_string()
    }

    fn claimed() -> String {
        json!({"code": 0, "message": "", "success": true, "result": true}).to_string()
    }

    #[tokio::test]
    async fn a_pending_bonus_is_claimed_with_the_cookie_csrf_header() {
        let server = spawn_server(|request| match request.path() {
            INFO_PATH => Reply::json(200, info(false)),
            CLAIM_PATH => Reply::json(200, claimed()),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let executor =
            DumateCheckinExecutor::with_base(server.base_url.clone(), true, reqwest::Client::new());

        let outcome = executor
            .checkin(&request(), &context(Some(COOKIE)))
            .await
            .expect("checkin");
        assert!(
            matches!(outcome, CheckinOutcome::Succeeded { .. }),
            "{outcome:?}"
        );
        let claim = server
            .requests()
            .into_iter()
            .find(|request| request.path() == CLAIM_PATH)
            .expect("claim request");
        assert_eq!(claim.method, "POST");
        assert_eq!(claim.body, "{}");
        assert_eq!(
            claim.header("csrftoken"),
            Some("2026-12-04T04:46:22Z|cd17fc5c699fc1b66f879e3b0c4bd74a")
        );
        assert!(claim
            .header("cookie")
            .unwrap_or_default()
            .contains("BDUSS=secret"));
    }

    #[tokio::test]
    async fn an_already_claimed_bonus_never_writes() {
        let server = spawn_server(|_| Reply::json(200, info(true))).await;
        let executor =
            DumateCheckinExecutor::with_base(server.base_url.clone(), true, reqwest::Client::new());

        let probe = executor
            .check_status(&request(), &context(Some(COOKIE)))
            .await
            .expect("status");
        assert_eq!(
            probe,
            CheckinProbe::confirmed(CheckinStatus::AlreadyCheckedIn)
        );
        let outcome = executor
            .checkin(&request(), &context(Some(COOKIE)))
            .await
            .expect("checkin");
        assert!(matches!(outcome, CheckinOutcome::AlreadyCheckedIn { .. }));
        assert!(server
            .requests()
            .iter()
            .all(|request| request.path() != CLAIM_PATH));
    }

    #[tokio::test]
    async fn a_disabled_claim_only_reads_status() {
        let server = spawn_server(|_| Reply::json(200, info(false))).await;
        let executor = DumateCheckinExecutor::with_base(
            server.base_url.clone(),
            false,
            reqwest::Client::new(),
        );
        let outcome = executor
            .checkin(&request(), &context(Some(COOKIE)))
            .await
            .expect("checkin");
        assert!(matches!(
            outcome,
            CheckinOutcome::Failed {
                category: CheckinErrorCategory::Other,
                ..
            }
        ));
        assert!(outcome.summary().contains("checkin.claim_enabled"));
        assert!(server
            .requests()
            .iter()
            .all(|request| request.path() != CLAIM_PATH));
    }

    #[tokio::test]
    async fn a_failed_pre_read_is_a_definitive_retryable_failure() {
        // Nothing has been claimed when the read-only status GET fails, so the
        // day must settle as `Failed` (auto-retryable), not `Unknown` (never
        // retried). A closed port reproduces the connect blip seen at 00:05.
        let executor =
            DumateCheckinExecutor::with_base("http://127.0.0.1:1", true, reqwest::Client::new());
        let outcome = executor
            .checkin(&request(), &context(Some(COOKIE)))
            .await
            .expect("outcome");
        match outcome {
            CheckinOutcome::Failed { category, summary } => {
                assert_eq!(category, CheckinErrorCategory::Transport);
                assert!(summary.contains("could not be read"), "{summary}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_expired_session_is_an_auth_error() {
        let expired = json!({
            "success": false,
            "message": {"global": "登录凭证已过期，请重新登录"}
        })
        .to_string();
        let server = spawn_server(move |_| Reply::json(200, expired.clone())).await;
        let executor =
            DumateCheckinExecutor::with_base(server.base_url.clone(), true, reqwest::Client::new());
        let error = executor
            .checkin(&request(), &context(Some(COOKIE)))
            .await
            .expect_err("expired");
        assert_eq!(error.kind, crate::error::ErrorKind::AuthInvalid);
        assert!(error.message.contains("re-import"));
    }

    #[tokio::test]
    async fn a_cookie_without_bce_user_info_is_refused_before_any_request() {
        let server = spawn_server(|_| Reply::json(200, info(false))).await;
        let executor =
            DumateCheckinExecutor::with_base(server.base_url.clone(), true, reqwest::Client::new());
        let error = executor
            .checkin(&request(), &context(Some("BDUSS=secret; bce-locale=zh-cn")))
            .await
            .expect_err("no csrf cookie");
        assert_eq!(error.kind, crate::error::ErrorKind::AuthInvalid);
        assert!(server.requests().is_empty());
    }

    #[tokio::test]
    async fn an_account_without_a_cookie_is_unsupported_with_a_reason() {
        let executor = DumateCheckinExecutor::new(true, reqwest::Client::new());
        let error = executor
            .checkin(&request(), &context(None))
            .await
            .expect_err("no cookie");
        assert_eq!(error.kind, crate::error::ErrorKind::Unsupported);
        assert!(error.message.contains("DuMate cookie"));
    }
}
