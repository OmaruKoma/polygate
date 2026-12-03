//! JoyCode credit/seat package parsing.
//!
//! Endpoint: `get_newpoint_ide` on the public HMAC gateway (`api-ai.jd.com`).
//! Verified 2026-12-03 against a real account. The payload is:
//!
//! ```text
//! { "code":0, "data": { "title":"我的额度", "accountRole":"main",
//!     "usageItems":[ { "id":"seat-package", "title":"套餐额度",
//!                      "badge":"团队版（免费）", "type":"seatPackage",
//!                      "total":10000, "used":237, "remain":9763,
//!                      "usedPercent":2, "expireText":"有效期至 2027年1月2日" } ] } }
//! ```
//!
//! The account total is the sum of every `usageItems[]` entry's `total/used/
//! remain`. A missing array or all-numeric-less items is `unknown`, never zero.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

pub fn parse_user_center(account_id: &str, value: &Value) -> QuotaSnapshot {
    parse_user_center_at(account_id, value, Utc::now())
}

pub fn parse_user_center_at(account_id: &str, value: &Value, now: DateTime<Utc>) -> QuotaSnapshot {
    let Some(items) = value
        .get("data")
        .and_then(|data| data.get("usageItems"))
        .and_then(Value::as_array)
    else {
        return QuotaSnapshot::unknown(
            account_id,
            "JoyCode credit response has no data.usageItems array",
        );
    };

    let mut total = 0.0f64;
    let mut used = 0.0f64;
    let mut remaining = 0.0f64;
    let mut observed = false;
    let mut packages = Vec::new();
    for item in items {
        let item_total = number(item.get("total"));
        let item_used = number(item.get("used"));
        let item_remain = number(item.get("remain"));
        if item_total.is_none() && item_used.is_none() && item_remain.is_none() {
            continue;
        }
        observed = true;
        total += item_total.unwrap_or(0.0);
        used += item_used.unwrap_or(0.0);
        remaining += item_remain.unwrap_or(0.0);
        packages.push(json!({
            "id": item.get("id").and_then(Value::as_str),
            "title": item.get("title").and_then(Value::as_str),
            "badge": item.get("badge").and_then(Value::as_str),
            "type": item.get("type").and_then(Value::as_str),
            "total": item_total,
            "used": item_used,
            "remain": item_remain,
            "used_percent": number(item.get("usedPercent")),
            "expire": item.get("expireText").and_then(Value::as_str),
        }));
    }

    if !observed {
        return QuotaSnapshot::unknown(
            account_id,
            "JoyCode credit response has no numeric usage items",
        );
    }

    QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Credits,
        total: Some(total),
        remaining: Some(remaining),
        status: QuotaStatus::Known,
        error: None,
        refreshed_at: now,
        raw: Some(json!({
            "title": value.get("data").and_then(|d| d.get("title")).and_then(Value::as_str),
            "account_role": value.get("data").and_then(|d| d.get("accountRole")).and_then(Value::as_str),
            "used": used,
            "packages": packages,
        })),
    }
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
    fn the_seat_package_maps_total_used_and_remaining() {
        let payload = json!({
            "code": 0,
            "msg": "成功",
            "data": {
                "title": "我的额度",
                "accountRole": "main",
                "usageItems": [{
                    "id": "seat-package",
                    "title": "套餐额度",
                    "badge": "团队版（免费）",
                    "type": "seatPackage",
                    "total": 10000,
                    "used": 237,
                    "remain": 9763,
                    "usedPercent": 2,
                    "expireText": "有效期至 2027年1月2日"
                }]
            }
        });
        let quota = parse_user_center("acct", &payload);
        assert_eq!(quota.status, QuotaStatus::Known);
        assert_eq!(quota.unit, QuotaUnit::Credits);
        assert_eq!(quota.total, Some(10_000.0));
        assert_eq!(quota.remaining, Some(9_763.0));
        let raw = quota.raw.expect("raw");
        assert_eq!(raw["used"], 237.0);
        assert_eq!(raw["packages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn multiple_packages_sum_up() {
        let payload = json!({"data": {"usageItems": [
            {"total": 100, "used": 10, "remain": 90},
            {"total": 50, "used": 50, "remain": 0}
        ]}});
        let quota = parse_user_center("acct", &payload);
        assert_eq!(quota.total, Some(150.0));
        assert_eq!(quota.remaining, Some(90.0));
    }

    #[test]
    fn a_missing_array_is_unknown() {
        let snapshot = parse_user_center("acct", &json!({"code": 401, "msg": "账号未登录"}));
        assert_eq!(snapshot.status, QuotaStatus::Unknown);
        assert!(snapshot.total.is_none() && snapshot.remaining.is_none());
    }
}
