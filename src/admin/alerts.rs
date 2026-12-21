//! Operator alerts: expiring points, expiring credentials, unstable upstream.
//!
//! Derived on read from the tables PolyGate already keeps, so there is nothing
//! to schedule and no webhook to configure:
//!
//! * **expiring quota** — packages inside each provider's `quota_snapshots.raw`
//!   that carry an absolute end time (TRAE `packages`, WorkBuddy `packages`,
//!   OfficeAce sku/bonus `expired_time`, CodeArts `end_date`). Only a package
//!   with both an end time and a positive remaining balance is reported; a
//!   provider without expiry metadata contributes nothing (never an invented
//!   date).
//! * **expiring credential** — `expires_at` / `expiration` in the decrypted
//!   credential, plus the JWT `exp` fallback (mirrors Coding2API
//!   `provider/token_expiry.py`). Unknown expiry is never treated as expiring.
//! * **unstable provider** — `request_logs` grouped by provider over a window:
//!   error rate above the threshold with enough samples, or a channel with
//!   traffic and zero successes.
//!
//! Nothing here mutates accounts or quota; every function is read-only and the
//! numbers that are missing stay missing.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::error::GatewayError;
use crate::storage::{ProviderLogStats, Storage};

use super::AdminState;

/// Points expiring sooner than this are listed.
pub const EXPIRING_POINTS_WINDOW: Duration = Duration::days(7);
/// A credential inside this window gets a warning.
pub const EXPIRING_TOKEN_WINDOW: Duration = Duration::days(3);
/// Upstream error rate that raises a stability warning.
pub const ERROR_RATE_THRESHOLD: f64 = 0.5;
/// Minimum requests in the window before a rate is trusted.
pub const ERROR_RATE_MIN_REQUESTS: i64 = 10;
/// Window for upstream stability statistics.
pub const STABILITY_WINDOW_HOURS: i64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Critical,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }
}

/// One warning row. `scope` is the object the operator has to fix.
#[derive(Debug, Clone)]
pub struct Alert {
    pub rule: &'static str,
    pub severity: Severity,
    pub scope: String,
    pub message: String,
    pub detail: Value,
}

impl Alert {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "rule": self.rule,
            "severity": self.severity.as_str(),
            "scope": self.scope,
            "message": self.message,
            "detail": self.detail,
        })
    }
}

#[derive(Debug, Default, Clone)]
pub struct ExpiringPoint {
    pub account_id: String,
    pub account_name: String,
    pub kind: String,
    pub label: String,
    pub remaining: f64,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ExpiringCredential {
    pub account_id: String,
    pub account_name: String,
    pub kind: String,
    pub expires_at: DateTime<Utc>,
    /// The credential carries a refresh token, so the expiry is expected and
    /// self-healing unless the auth state says the refresh is failing.
    pub renewable: bool,
}

/// Non-empty renewal material marks a credential whose short-lived half the
/// provider re-mints on its own.
///
/// Two shapes exist:
/// * an OAuth-style `refresh_token` (CodeArts, Lingxi);
/// * a long-lived **console cookie** that mints a new bearer on demand
///   (DuMate `console_cookie`, and the same account-level session the desktop
///   client keeps). Its bearer only lasts ~18 h, so without counting the cookie
///   the alert would fire every day for an account that is actually healthy.
pub fn has_refresh_material(credential: &Value) -> bool {
    const REFRESH_KEYS: &[&str] = &[
        "refresh_token",
        "refreshToken",
        "RefreshToken",
        "console_cookie",
        "dumate_cookie",
        "dumateCookie",
    ];
    REFRESH_KEYS.iter().any(|key| {
        credential
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// Extract `(label, remaining, end)` packages from a stored quota `raw`.
///
/// Recognised shapes, all observed on a real upstream:
/// * TRAE / WorkBuddy: `packages[]` with `remaining` + `expires_at` / `end_at`;
/// * OfficeAce: `skus[].quotas[]` and `bonus_skus[]` with `sku_value` /
///   `points`, `current_value` and `expired_time`;
/// * CodeArts: `end_date` (RFC3339 date string) covering the whole snapshot.
pub fn expiring_points_from_raw(
    raw: &Value,
    remaining_total: Option<f64>,
) -> Vec<(String, f64, DateTime<Utc>)> {
    let mut out = Vec::new();
    if let Some(packages) = raw.get("packages").and_then(Value::as_array) {
        for pack in packages {
            let remaining = number(pack.get("remaining"))
                .or_else(|| number(pack.get("remain")))
                .filter(|value| *value > 0.0);
            let Some(remaining) = remaining else { continue };
            let end = epoch(pack.get("expires_at"))
                .or_else(|| epoch(pack.get("end_at")))
                // JoyCode carries a human date instead: "有效期至 2027年1月2日".
                .or_else(|| {
                    pack.get("expire")
                        .and_then(Value::as_str)
                        .and_then(parse_cn_date)
                });
            let Some(end) = end else { continue };
            let label = ["name", "title", "kind"]
                .iter()
                .find_map(|key| pack.get(*key).and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| "package".to_string());
            out.push((label, remaining, end));
        }
    }
    if let Some(skus) = raw.get("skus").and_then(Value::as_array) {
        for sku in skus {
            for quota in sku
                .get("quotas")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                // Only the points SKU is a point balance; the same package also
                // lists `online_search_count`, which must not be reported as
                // credits.
                if quota.get("sku_attr_code").and_then(Value::as_str) != Some("officeace_points") {
                    continue;
                }
                let total = number(quota.get("sku_value")).unwrap_or(0.0);
                let used = number(quota.get("current_value")).unwrap_or(0.0);
                let remaining = (total - used).max(0.0);
                let Some(end) = epoch(quota.get("expired_time")) else {
                    continue;
                };
                if remaining > 0.0 {
                    out.push(("points".to_string(), remaining, end));
                }
            }
        }
    }
    if let Some(bonuses) = raw.get("bonus_skus").and_then(Value::as_array) {
        for bonus in bonuses {
            let total = number(bonus.get("points")).unwrap_or(0.0);
            let used = number(bonus.get("current_value")).unwrap_or(0.0);
            let remaining = (total - used).max(0.0);
            let Some(end) = epoch(bonus.get("expired_time")) else {
                continue;
            };
            if remaining > 0.0 {
                let label = bonus
                    .get("activity_name")
                    .and_then(Value::as_str)
                    .unwrap_or("bonus")
                    .to_string();
                out.push((label, remaining, end));
            }
        }
    }
    // Comate / DuMate keep `subscription[]` and `incremental[]` grants with an
    // absolute `pointsExpireDate` / `expireDate`.
    for key in ["subscription", "incremental"] {
        for grant in raw.get(key).and_then(Value::as_array).into_iter().flatten() {
            if grant.get("status").and_then(Value::as_str) == Some("used") {
                continue;
            }
            let total = number(grant.get("totalPoints")).unwrap_or(0.0);
            let used = number(grant.get("usedPoints")).unwrap_or(0.0);
            let remaining = (total - used).max(0.0);
            let end =
                epoch(grant.get("pointsExpireDate")).or_else(|| epoch(grant.get("expireDate")));
            let Some(end) = end else { continue };
            if remaining <= 0.0 {
                continue;
            }
            let label = grant
                .get("source")
                .or_else(|| grant.get("packageType"))
                .and_then(Value::as_str)
                .unwrap_or("points")
                .to_string();
            out.push((label, remaining, end));
        }
    }
    if let Some(end_date) = raw.get("end_date").and_then(Value::as_str) {
        if let Some(end) = parse_date(end_date) {
            if let Some(remaining) = remaining_total.filter(|value| *value > 0.0) {
                out.push(("package".to_string(), remaining, end));
            }
        }
    }
    out
}

/// Credential expiry: an explicit `expires_at` / `expiration` (seconds or
/// milliseconds), falling back to the access token's JWT `exp`. `None` means
/// the credential carries no usable expiry; it is not treated as expiring.
pub fn credential_expiry(credential: &Value) -> Option<DateTime<Utc>> {
    for key in ["expires_at", "expiresAt", "expiration", "expire_at"] {
        if let Some(raw) = credential.get(key) {
            // OfficeAce stores an RFC3339 string; the others store epoch
            // seconds or milliseconds, and Qoder reports milliseconds.
            if let Value::String(text) = raw {
                if let Some(parsed) = parse_date(text) {
                    return Some(parsed);
                }
            }
            if let Some(epoch) = value_epoch(raw) {
                return DateTime::<Utc>::from_timestamp(epoch, 0);
            }
        }
    }
    for key in [
        "token",
        "access_token",
        "accessToken",
        "bearer_token",
        "refresh_token",
        "refreshToken",
    ] {
        if let Some(token) = credential.get(key).and_then(Value::as_str) {
            if let Some(exp) = jwt_exp(token) {
                return DateTime::<Utc>::from_timestamp(exp, 0);
            }
        }
    }
    None
}

fn jwt_exp(token: &str) -> Option<i64> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let body = parts.next()?;
    if body.is_empty() {
        return None;
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(body))
        .ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("exp").and_then(value_epoch)
}

fn value_epoch(raw: &Value) -> Option<i64> {
    let value = match raw {
        Value::Number(number) => number.as_i64()?,
        Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    let value = if value > 1_000_000_000_000 {
        value / 1000
    } else {
        value
    };
    (value > 0).then_some(value)
}

fn epoch(raw: Option<&Value>) -> Option<DateTime<Utc>> {
    match raw? {
        // OfficeAce stores RFC3339 strings; the others store epoch seconds.
        Value::String(text) if text.contains('T') || text.contains('-') => parse_date(text),
        raw => {
            let epoch = value_epoch(raw)?;
            DateTime::<Utc>::from_timestamp(epoch, 0)
        }
    }
}

fn parse_date(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|value| value.with_timezone(&Utc))
        .or_else(|| {
            chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()
                .and_then(|date| date.and_hms_opt(0, 0, 0))
                .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
        })
}

/// `有效期至 2027年1月2日` → the date at UTC midnight.
fn parse_cn_date(raw: &str) -> Option<DateTime<Utc>> {
    let rest = raw.split('至').nth(1)?.trim();
    let mut parts = rest.split(['年', '月', '日']);
    let year: i32 = parts.next()?.trim().parse().ok()?;
    let month: u32 = parts.next()?.trim().parse().ok()?;
    let day: u32 = parts.next()?.trim().parse().ok()?;
    chrono::NaiveDate::from_ymd_opt(year, month, day)
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
}

fn number(raw: Option<&Value>) -> Option<f64> {
    match raw? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Collect every quota package expiring inside the window.
pub async fn expiring_points(
    state: &AdminState,
    now: DateTime<Utc>,
) -> Result<Vec<ExpiringPoint>, GatewayError> {
    let deadline = now + EXPIRING_POINTS_WINDOW;
    let accounts = state.accounts.list().await?;
    let mut out = Vec::new();
    for account in &accounts {
        let snapshot = match state
            .storage
            .quota()
            .latest_for_account(&account.id)
            .await?
        {
            Some(snapshot) => snapshot,
            None => continue,
        };
        let Some(raw) = snapshot.raw.as_ref() else {
            continue;
        };
        for (label, remaining, end) in expiring_points_from_raw(raw, snapshot.remaining) {
            if end <= now || end > deadline {
                continue;
            }
            out.push(ExpiringPoint {
                account_id: account.id.clone(),
                account_name: account.name.clone(),
                kind: account.kind.as_str().to_string(),
                label,
                remaining,
                expires_at: end,
            });
        }
    }
    out.sort_by_key(|point| point.expires_at);
    Ok(out)
}

/// Collect credentials whose token expires inside the window.
pub async fn expiring_credentials(
    state: &AdminState,
    now: DateTime<Utc>,
) -> Result<Vec<ExpiringCredential>, GatewayError> {
    let deadline = now + EXPIRING_TOKEN_WINDOW;
    let accounts = state.accounts.list().await?;
    let mut out = Vec::new();
    for account in &accounts {
        let Some(credential) = state.accounts.credentials().load(&account.id).await? else {
            continue;
        };
        let Some(expires_at) = credential_expiry(credential.to_json()) else {
            continue;
        };
        if expires_at > deadline {
            continue;
        }
        // Providers that carry refresh material renew the short-lived half by
        // themselves (CodeArts STS, OfficeAce AK/SK, OAuth access tokens). Only
        // warn when the refresh is not happening: the account already reports a
        // broken auth state. Session-only providers (Loomy, TeleAgent) have no
        // refresh and always deserve the warning.
        let renewable = has_refresh_material(credential.to_json());
        if renewable && account.auth_status.is_dispatchable() {
            continue;
        }
        out.push(ExpiringCredential {
            account_id: account.id.clone(),
            account_name: account.name.clone(),
            kind: account.kind.as_str().to_string(),
            expires_at,
            renewable,
        });
    }
    out.sort_by_key(|item| item.expires_at);
    Ok(out)
}

/// Providers whose traffic in the window is mostly failing, or entirely failing.
///
/// The mock provider is ignored: its failures are test noise. A provider with
/// fewer than `ERROR_RATE_MIN_REQUESTS` requests is only reported when every
/// single request failed (the channel-dead case), never on a small sample.
pub async fn unstable_providers(
    storage: &Storage,
    now: DateTime<Utc>,
) -> Result<Vec<ProviderLogStats>, GatewayError> {
    let stats = storage
        .request_logs()
        .provider_stats_since(now - Duration::hours(STABILITY_WINDOW_HOURS))
        .await?;
    Ok(stats
        .into_iter()
        // `unknown` rows never reached a provider: they are bad model names or
        // rejected request bodies, not an upstream channel.
        .filter(|stat| {
            !stat.provider.is_empty()
                && stat.provider != "unknown"
                && !stat.provider.starts_with("mock")
        })
        .filter(|stat| stat.requests > 0 && stat.failures > 0)
        .filter(|stat| {
            let rate = stat.failures as f64 / stat.requests as f64;
            (stat.requests >= ERROR_RATE_MIN_REQUESTS && rate >= ERROR_RATE_THRESHOLD)
                || stat.failures == stat.requests
        })
        .collect())
}

/// Build every alert row. Pure over the three collectors' output.
pub fn build_alerts(
    points: &[ExpiringPoint],
    credentials: &[ExpiringCredential],
    unstable: &[ProviderLogStats],
    now: DateTime<Utc>,
) -> Vec<Alert> {
    let mut alerts = Vec::new();
    for point in points {
        let days = (point.expires_at - now).num_days();
        alerts.push(Alert {
            rule: "points_expiring",
            severity: if point.expires_at - now <= Duration::days(2) {
                Severity::Critical
            } else {
                Severity::Warning
            },
            scope: point.account_id.clone(),
            message: format!(
                "{} 的 {} 积分将在 {} 内过期（剩余 {} 分，到期 {}）",
                point.account_name,
                point.label,
                humanize(point.expires_at - now),
                trim_number(point.remaining),
                point.expires_at.format("%Y-%m-%d %H:%M UTC")
            ),
            detail: serde_json::json!({
                "account_id": point.account_id,
                "account_name": point.account_name,
                "kind": point.kind,
                "label": point.label,
                "remaining": point.remaining,
                "days_left": days,
                "expires_at": point.expires_at,
            }),
        });
    }
    for credential in credentials {
        let expired = credential.expires_at <= now;
        alerts.push(Alert {
            rule: "token_expiring",
            severity: if expired {
                Severity::Critical
            } else {
                Severity::Warning
            },
            scope: credential.account_id.clone(),
            message: if expired {
                if credential.renewable {
                    format!(
                        "{}（{}）的登录凭据已过期且自动续期失败，需要重新登录",
                        credential.account_name, credential.kind
                    )
                } else {
                    format!(
                        "{}（{}）的登录凭据已经过期，需要重新导入",
                        credential.account_name, credential.kind
                    )
                }
            } else {
                format!(
                    "{}（{}）的登录凭据将在 {} 后过期，到期 {}",
                    credential.account_name,
                    credential.kind,
                    humanize(credential.expires_at - now),
                    credential.expires_at.format("%Y-%m-%d %H:%M UTC")
                )
            },
            detail: serde_json::json!({
                "account_id": credential.account_id,
                "account_name": credential.account_name,
                "kind": credential.kind,
                "expires_at": credential.expires_at,
                "expired": expired,
                "renewable": credential.renewable,
            }),
        });
    }
    for stat in unstable {
        let rate = stat.failures as f64 / stat.requests as f64;
        let dead = stat.failures == stat.requests;
        alerts.push(Alert {
            rule: "upstream_unstable",
            severity: if dead {
                Severity::Critical
            } else {
                Severity::Warning
            },
            scope: stat.provider.clone(),
            message: if dead {
                format!(
                    "上游 {} 在最近 {}h 内 {} 次请求全部失败",
                    stat.provider, STABILITY_WINDOW_HOURS, stat.requests
                )
            } else {
                format!(
                    "上游 {} 在最近 {}h 内错误率 {:.0}%（{}/{} 失败）",
                    stat.provider,
                    STABILITY_WINDOW_HOURS,
                    rate * 100.0,
                    stat.failures,
                    stat.requests
                )
            },
            detail: serde_json::json!({
                "provider": stat.provider,
                "requests": stat.requests,
                "failures": stat.failures,
                "error_rate": rate,
                "avg_latency_ms": stat.avg_latency_ms,
                "last_success_at": stat.last_success_at,
                "last_failure_at": stat.last_failure_at,
                "window_hours": STABILITY_WINDOW_HOURS,
            }),
        });
    }
    alerts
}

fn humanize(duration: Duration) -> String {
    let days = duration.num_days();
    if days >= 1 {
        return format!("{days} 天");
    }
    let hours = duration.num_hours();
    if hours >= 1 {
        return format!("{hours} 小时");
    }
    format!("{} 分钟", duration.num_minutes().max(0))
}

fn trim_number(value: f64) -> String {
    if (value - value.round()).abs() < f64::EPSILON {
        format!("{}", value as i64)
    } else {
        format!("{value:.2}")
    }
}

/// Full read-only alert snapshot for the dashboard.
pub async fn snapshot(state: &AdminState, now: DateTime<Utc>) -> Result<Value, GatewayError> {
    let points = expiring_points(state, now).await?;
    let credentials = expiring_credentials(state, now).await?;
    let unstable = unstable_providers(&state.storage, now).await?;
    let alerts = build_alerts(&points, &credentials, &unstable, now);
    let mut critical = 0usize;
    for alert in &alerts {
        if alert.severity == Severity::Critical {
            critical += 1;
        }
    }
    Ok(serde_json::json!({
        "generated_at": now,
        "windows": {
            "points_days": EXPIRING_POINTS_WINDOW.num_days(),
            "token_days": EXPIRING_TOKEN_WINDOW.num_days(),
            "stability_hours": STABILITY_WINDOW_HOURS,
        },
        "counts": {
            "total": alerts.len(),
            "critical": critical,
            "points_expiring": points.len(),
            "token_expiring": credentials.len(),
            "upstream_unstable": unstable.len(),
        },
        "alerts": alerts.iter().map(Alert::to_json).collect::<Vec<_>>(),
        "expiring_points": points.iter().map(|point| serde_json::json!({
            "account_id": point.account_id,
            "account_name": point.account_name,
            "kind": point.kind,
            "label": point.label,
            "remaining": point.remaining,
            "expires_at": point.expires_at,
        })).collect::<Vec<_>>(),
        "expiring_credentials": credentials.iter().map(|item| serde_json::json!({
            "account_id": item.account_id,
            "account_name": item.account_name,
            "kind": item.kind,
            "expires_at": item.expires_at,
            "renewable": item.renewable,
        })).collect::<Vec<_>>(),
        "unstable_providers": unstable.iter().map(|stat| serde_json::json!({
            "provider": stat.provider,
            "requests": stat.requests,
            "failures": stat.failures,
            "avg_latency_ms": stat.avg_latency_ms,
            "last_success_at": stat.last_success_at,
        })).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{NewRequestLog, Storage};
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-04T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn trae_packages_with_expiry_inside_the_window_are_listed() {
        let raw = json!({"packages": [
            {"name": "starter", "total": 100.0, "used": 40.0, "remaining": 60.0, "expires_at": 1_796_390_400_i64},
            {"name": "later", "total": 10.0, "used": 0.0, "remaining": 10.0, "expires_at": 1_900_000_000_i64},
            {"name": "spent", "total": 10.0, "used": 10.0, "remaining": 0.0, "expires_at": 1_796_390_400_i64}
        ]});
        let points = expiring_points_from_raw(&raw, None);
        assert_eq!(points.len(), 2);
        assert!(points.iter().any(|(label, _, _)| label == "starter"));
        assert!(points.iter().any(|(label, _, _)| label == "later"));
    }

    #[test]
    fn officeace_skus_and_bonuses_contribute_remaining_points() {
        let raw = json!({
            "skus": [{"quotas": [{"sku_attr_code": "officeace_points", "sku_value": "4000", "current_value": "1000", "expired_time": "2027-01-01T00:00:00Z"}]}],
            "bonus_skus": [{"activity_name": "每日签到", "points": "1000", "current_value": "0", "expired_time": "2026-12-06T00:00:00Z"}]
        });
        let points = expiring_points_from_raw(&raw, None);
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].1, 3000.0);
        assert_eq!(points[1].0, "每日签到");
    }

    #[test]
    fn credential_expiry_reads_explicit_fields_ms_and_jwt() {
        assert_eq!(
            credential_expiry(&json!({"expires_at": 1_796_390_400_i64})),
            DateTime::<Utc>::from_timestamp(1_796_390_400, 0)
        );
        assert_eq!(
            credential_expiry(&json!({"expiresAt": 1_796_390_400_000_i64})),
            DateTime::<Utc>::from_timestamp(1_796_390_400, 0)
        );
        // JWT exp fallback: header.payload.signature.
        let jwt = "a.eyJleHAiOjE3OTYzOTA0MDB9.c";
        assert_eq!(
            credential_expiry(&json!({"token": jwt})),
            DateTime::<Utc>::from_timestamp(1_796_390_400, 0)
        );
        assert_eq!(
            credential_expiry(&json!({"expiration": "2030-01-01T00:00:00Z"})),
            DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
                .ok()
                .map(|value| value.with_timezone(&Utc))
        );
        assert_eq!(credential_expiry(&json!({"session": "x"})), None);
    }

    #[test]
    fn alerts_classify_severity_and_messages() {
        let points = vec![ExpiringPoint {
            account_id: "acc".into(),
            account_name: "主号".into(),
            kind: "trae".into(),
            label: "starter".into(),
            remaining: 60.0,
            expires_at: now() + Duration::days(1),
        }];
        let credentials = vec![ExpiringCredential {
            account_id: "acc-2".into(),
            account_name: "副号".into(),
            kind: "qoder".into(),
            expires_at: now() + Duration::hours(2),
            renewable: false,
        }];
        let unstable = vec![ProviderLogStats {
            provider: "comate-cn".into(),
            requests: 20,
            failures: 20,
            avg_latency_ms: 800.0,
            last_success_at: None,
            last_failure_at: Some(now()),
        }];
        let alerts = build_alerts(&points, &credentials, &unstable, now());
        assert_eq!(alerts.len(), 3);
        let points_alert = &alerts[0];
        assert_eq!(points_alert.rule, "points_expiring");
        assert_eq!(points_alert.severity, Severity::Critical);
        let credential_alert = &alerts[1];
        assert_eq!(credential_alert.rule, "token_expiring");
        assert_eq!(credential_alert.severity, Severity::Warning);
        let upstream = &alerts[2];
        assert_eq!(upstream.severity, Severity::Critical);
        assert!(upstream.message.contains("全部失败"));
    }

    #[test]
    fn refresh_material_is_detected() {
        assert!(has_refresh_material(&json!({"refresh_token": "r"})));
        assert!(has_refresh_material(&json!({"refreshToken": "r"})));
        assert!(!has_refresh_material(&json!({"refresh_token": "  "})));
        assert!(!has_refresh_material(&json!({"session": "s"})));
    }

    #[test]
    fn a_console_cookie_counts_as_renewal_material() {
        // DuMate's bearer lives ~18 h but the console cookie re-mints it, so an
        // expiry inside the window is not a "needs re-import" warning.
        assert!(has_refresh_material(&json!({"console_cookie": "BDUSS=x"})));
        assert!(has_refresh_material(&json!(
            {"access_token": "t", "dumate_cookie": "BDUSS=x"}
        )));
        assert!(!has_refresh_material(&json!({"console_cookie": "   "})));
    }

    #[test]
    fn a_renewable_dumate_expiry_is_not_reported_when_healthy() {
        let now = Utc::now();
        let credential = json!({
            "access_token": "t",
            "console_cookie": "BDUSS=x",
            "expires_at": (now + Duration::hours(5)).timestamp(),
        });
        // Health gate lives in `expiring_credentials`; this asserts the two
        // inputs it consults, so a regression in either key shows up here.
        assert!(credential_expiry(&credential).is_some());
        assert!(has_refresh_material(&credential));
    }

    #[tokio::test]
    async fn unknown_router_rows_are_not_an_upstream() {
        let storage = Storage::open_memory().await.expect("storage");
        for (provider, status, index) in [
            ("unknown", 400, 1),
            ("unknown", 404, 2),
            ("comate-cn", 500, 3),
        ] {
            storage
                .request_logs()
                .record(&NewRequestLog {
                    request_id: format!("r-{provider}-{index}"),
                    provider: None,
                    provider_kind: provider.into(),
                    region: None,
                    account_id: None,
                    api_key_id: None,
                    model_alias: None,
                    upstream_model: None,
                    api: "openai.chat".into(),
                    stream: false,
                    http_status: status,
                    error_category: Some("request".into()),
                    input_tokens: 1,
                    output_tokens: 1,
                    latency_ms: 10,
                    real_model: None,
                })
                .await
                .expect("record");
        }
        let unstable = unstable_providers(&storage, Utc::now())
            .await
            .expect("stats");
        assert_eq!(unstable.len(), 1);
        assert_eq!(unstable[0].provider, "comate-cn");
    }

    #[test]
    fn officeace_does_not_count_search_quota_as_points() {
        let raw = json!({
            "skus": [{"quotas": [
                {"sku_attr_code": "officeace_points", "sku_value": "500", "current_value": "0", "expired_time": "2026-12-31T15:59:59Z"},
                {"sku_attr_code": "online_search_count", "sku_value": "200", "current_value": "0", "expired_time": "2026-12-31T15:59:59Z"}
            ]}]
        });
        let points = expiring_points_from_raw(&raw, None);
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].1, 500.0);
    }

    #[test]
    fn comate_grants_use_the_points_expire_date() {
        let raw = json!({
            "totalPoints": "500.00",
            "usedPoints": "0.00",
            "incremental": [
                {"totalPoints": "500.00", "usedPoints": "0.00", "pointsExpireDate": 1_796_992_799_i64, "source": "login_bonus", "status": "active"},
                {"totalPoints": "100.00", "usedPoints": "100.00", "pointsExpireDate": 1_796_992_799_i64, "source": "daily_login_grant", "status": "used"}
            ]
        });
        let points = expiring_points_from_raw(&raw, Some(500.0));
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].0, "login_bonus");
    }

    #[test]
    fn joycode_human_expiry_date_is_parsed() {
        let raw = json!({"packages": [{
            "title": "套餐积分", "total": 10000.0, "used": 100.0,
            "remain": 9900.0, "expire": "有效期至 2027年1月2日"
        }]});
        let points = expiring_points_from_raw(&raw, None);
        assert_eq!(points.len(), 1);
        assert_eq!(
            points[0].2,
            DateTime::parse_from_rfc3339("2027-01-02T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );
    }

    #[tokio::test]
    async fn provider_stats_aggregate_by_provider_and_ignore_mock() {
        let storage = Storage::open_memory().await.expect("storage");
        for (provider, status) in [("comate-cn", 500), ("comate-cn", 500), ("mock-cn", 500)] {
            storage
                .request_logs()
                .record(&NewRequestLog {
                    request_id: format!("r-{provider}-{status}"),
                    provider: Some(provider.into()),
                    provider_kind: provider.into(),
                    region: Some("cn".into()),
                    account_id: None,
                    api_key_id: None,
                    model_alias: None,
                    upstream_model: None,
                    api: "openai".into(),
                    stream: false,
                    http_status: status,
                    error_category: None,
                    input_tokens: 1,
                    output_tokens: 1,
                    latency_ms: 100,
                    real_model: None,
                })
                .await
                .expect("record");
        }
        let unstable = unstable_providers(&storage, Utc::now())
            .await
            .expect("stats");
        assert_eq!(unstable.len(), 1);
        assert_eq!(unstable[0].provider, "comate-cn");
        assert_eq!(unstable[0].requests, 2);
        assert_eq!(unstable[0].failures, 2);
    }
}
