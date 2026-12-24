//! CodeArts balance parsing.
//!
//! Endpoint: `GET {snap}/snap-manager/v1/statistics/plugin` (the `snap-manager`
//! prefix is required; `/v1/ops/*` is the opposite — see
//! `docs/CHECKIN_RESEARCH.md`). The same response carries one of two quota
//! models depending on the account's package:
//!
//! * **Credit** packages (paid) expose `metrics[].name == "usageTotalPackageCredit"`
//!   with `package_credit_amount` / `package_credit_remaining` (Coding2API
//!   `client.py::parse_credits`, 2026-10-15).
//! * **Token** packages (trial / education / benefit) expose
//!   `metrics[].name == "usageTokenChatMessages"` with `usage_token_num` (used)
//!   and `package_token_amount` (total), plus a `package` object and a
//!   `model_metrics[]` list (local `codearts2api` `subscription.py` / `.go`).
//!
//! Both are checked; credits win when both are present. A missing budget is
//! **unknown**, never zero.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

const TOTAL_METRIC: &str = "usageTotalPackageCredit";
const TOKEN_METRIC: &str = "usageTokenChatMessages";

pub fn parse_quota(account_id: &str, payload: &Value, now: DateTime<Utc>) -> QuotaSnapshot {
    let Some(metrics) = payload.get("metrics").and_then(Value::as_array) else {
        return QuotaSnapshot::unknown(
            account_id,
            "CodeArts statistics response has no metrics array",
        );
    };

    // Credit model first (paid packages); the token model is the trial fallback.
    if let Some(snapshot) = parse_credit_package(account_id, payload, metrics, now) {
        return snapshot;
    }
    if let Some(snapshot) = parse_token_package(account_id, payload, metrics, now) {
        return snapshot;
    }
    QuotaSnapshot::unknown(
        account_id,
        "CodeArts statistics response has no credit or token usage metric",
    )
}

/// Paid package: `usageTotalPackageCredit` holds the account totals; the other
/// `usage*PackageCredit` entries are sub-packages kept in `raw.packages`.
fn parse_credit_package(
    account_id: &str,
    payload: &Value,
    metrics: &[Value],
    now: DateTime<Utc>,
) -> Option<QuotaSnapshot> {
    let total = metrics
        .iter()
        .find(|item| item.get("name").and_then(Value::as_str) == Some(TOTAL_METRIC))?;
    let remaining = number(total.get("package_credit_remain"));
    let total_amount = number(total.get("package_credit_amount"));
    if remaining.is_none() && total_amount.is_none() {
        return None;
    }
    let end_date = payload.get("end_date").and_then(Value::as_str);
    let mut packages = Vec::new();
    for item in metrics {
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        if name.is_empty() || name == TOTAL_METRIC {
            continue;
        }
        let amount = number(item.get("package_credit_amount"));
        let used = number(item.get("package_credit_used"));
        if amount.is_none() && used.is_none() {
            continue;
        }
        packages.push(json!({
            "name": name,
            "total": amount,
            "used": used,
            "end": end_date,
            "expiring": number(item.get("package_credit_expiring_amount")),
        }));
    }
    Some(QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Credits,
        total: total_amount,
        remaining,
        status: QuotaStatus::Known,
        raw: Some(json!({
            "end_date": end_date,
            "packages": packages,
        })),
        error: None,
        refreshed_at: now,
    })
}

/// Trial / education / benefit package: `usageTokenChatMessages` carries the
/// used/total token budget. Remaining is `total - used` (never below zero);
/// without a total there is no meaningful remainder, so it stays unknown.
fn parse_token_package(
    account_id: &str,
    payload: &Value,
    metrics: &[Value],
    now: DateTime<Utc>,
) -> Option<QuotaSnapshot> {
    let usage = metrics
        .iter()
        .find(|item| item.get("name").and_then(Value::as_str) == Some(TOKEN_METRIC))?;
    let total_tokens = number(usage.get("package_token_amount"));
    let used = number(usage.get("usage_token_num"));
    // A missing total means the remainder cannot be derived; report unknown
    // rather than inventing a budget.
    let total_tokens = total_tokens?;
    let remaining = (total_tokens - used.unwrap_or(0.0)).max(0.0);

    let package = payload.get("package");
    let package_name = package
        .and_then(|p| {
            p.get("package_name_en")
                .and_then(Value::as_str)
                .or_else(|| p.get("package_name_zh_cn").and_then(Value::as_str))
        })
        .unwrap_or_default();
    let mut models = Vec::new();
    for item in payload
        .get("model_metrics")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let model_id = item
            .get("model_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if model_id.is_empty() {
            continue;
        }
        models.push(json!({
            "model_id": model_id,
            "model_type": item.get("model_type").and_then(Value::as_str).unwrap_or_default(),
            "usage_token_num": number(item.get("usage_token_num")),
            "model_quota_num": number(item.get("model_quota_num")),
        }));
    }
    Some(QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Tokens,
        total: Some(total_tokens),
        remaining: Some(remaining),
        status: QuotaStatus::Known,
        error: None,
        refreshed_at: now,
        raw: Some(json!({
            "package_name": package_name,
            "package_status": package
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
                .unwrap_or_default(),
            "start_date": payload.get("start_date").and_then(Value::as_str),
            "end_date": payload.get("end_date").and_then(Value::as_str),
            "used_tokens": used,
            "model_metrics": models,
        })),
    })
}

fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    if value.is_boolean() {
        return None;
    }
    value.as_f64().map(|value| value.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_metric_wins_and_packages_are_kept() {
        let payload = json!({
            "end_date": "2026-11-02",
            "metrics": [
                {"name": "usageTotalPackageCredit", "package_credit_amount": 30000, "package_credit_used": 12000, "package_credit_remain": 18000},
                {"name": "usageBasicPackageCredit", "package_credit_amount": 20000, "package_credit_used": 5000, "package_credit_expiring_amount": 1000},
                {"name": "usageBonusPackageCredit", "package_credit_amount": "bad"}
            ]
        });
        let quota = parse_quota("acct", &payload, Utc::now());
        assert_eq!(quota.status, QuotaStatus::Known);
        assert_eq!(quota.unit, QuotaUnit::Credits);
        assert_eq!(quota.total, Some(30_000.0));
        assert_eq!(quota.remaining, Some(18_000.0));
        let raw = quota.raw.expect("raw");
        assert_eq!(raw["end_date"], "2026-11-02");
        assert_eq!(raw["packages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn missing_total_is_unknown_not_zero() {
        let payload =
            json!({"metrics": [{"name": "usageBasicPackageCredit", "package_credit_amount": 10}]});
        let quota = parse_quota("acct", &payload, Utc::now());
        assert_eq!(quota.status, QuotaStatus::Unknown);
        assert_eq!(quota.remaining, None);
        assert_eq!(quota.total, None);
    }

    #[test]
    fn numeric_strings_are_not_invented_as_amounts() {
        let payload = json!({"metrics": [{"name": "usageTotalPackageCredit", "package_credit_amount": "30000", "package_credit_remain": true}]});
        let quota = parse_quota("acct", &payload, Utc::now());
        assert_eq!(quota.status, QuotaStatus::Unknown);
    }

    // Real Intl trial shape (local codearts2api subscription.py): token package
    // reports used `usage_token_num` against `package_token_amount`, with an
    // empty `metrics` credit total. 1455 / 5,000,000 ~= 0.03%.
    #[test]
    fn token_package_reports_remaining_as_total_minus_used() {
        let payload = json!({
            "start_date": "2026-12-01",
            "end_date": "2027-01-01",
            "package": {"package_name_en": "Trial", "package_name_zh_cn": "体验版", "status": "normal", "spec_code": "codearts.trial"},
            "metrics": [
                {"name": "usageTokenChatMessages", "usage_token_num": 1455, "package_token_amount": 5_000_000}
            ],
            "model_metrics": [
                {"model_id": "deepseek-v4.1-flash-1017", "model_type": "chat", "usage_token_num": 1455, "model_quota_num": 2_500_000, "enable": true, "status": "ok"}
            ]
        });
        let quota = parse_quota("acct", &payload, Utc::now());
        assert_eq!(quota.status, QuotaStatus::Known);
        assert_eq!(quota.unit, QuotaUnit::Tokens);
        assert_eq!(quota.total, Some(5_000_000.0));
        assert_eq!(quota.remaining, Some(4_998_545.0));
        let raw = quota.raw.expect("raw");
        assert_eq!(raw["package_name"], "Trial");
        assert_eq!(raw["used_tokens"], 1455.0);
        assert_eq!(raw["model_metrics"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn token_package_without_a_total_stays_unknown() {
        let payload = json!({
            "metrics": [{"name": "usageTokenChatMessages", "usage_token_num": 1455}]
        });
        let quota = parse_quota("acct", &payload, Utc::now());
        assert_eq!(quota.status, QuotaStatus::Unknown);
        assert_eq!(quota.remaining, None);
    }

    #[test]
    fn credit_metric_wins_when_both_present() {
        let payload = json!({
            "metrics": [
                {"name": "usageTotalPackageCredit", "package_credit_amount": 9000, "package_credit_remain": 7000},
                {"name": "usageTokenChatMessages", "usage_token_num": 100, "package_token_amount": 500}
            ]
        });
        let quota = parse_quota("acct", &payload, Utc::now());
        assert_eq!(quota.unit, QuotaUnit::Credits);
        assert_eq!(quota.remaining, Some(7000.0));
    }
}
