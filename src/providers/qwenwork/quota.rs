//! `GET /api/v1/adapter/user/balance` → quota snapshot.
//!
//! Measured 2026-11-29: `{"code":"ok","data":{"balance":2551.4273,
//! "freeze_credit":0,"admission":{"bypass_balance_check":true}}}`. The number is
//! the spendable credit balance (wallets summed); the platform does not report a
//! purchased total, so `total` stays `None` and the UI shows the balance alone.
//! A missing balance is `unknown`, never 0.

use serde_json::Value;

use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

pub fn parse_balance(account_id: &str, value: &Value) -> QuotaSnapshot {
    let Some(data) = value.get("data") else {
        return QuotaSnapshot::unknown(account_id, "QwenWork balance response has no `data`");
    };
    let Some(balance) = data.get("balance").and_then(as_f64) else {
        return QuotaSnapshot::unknown(account_id, "QwenWork balance response has no `balance`");
    };
    QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Credits,
        total: None,
        remaining: Some(balance),
        status: QuotaStatus::Known,
        error: None,
        refreshed_at: chrono::Utc::now(),
        raw: Some(data.clone()),
    }
}

fn as_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_balance_becomes_known_credits_without_a_total() {
        let snapshot = parse_balance(
            "acct",
            &json!({"code":"ok","data":{"balance":2551.4273,"freeze_credit":0,
                "admission":{"bypass_balance_check":true}}}),
        );
        assert_eq!(snapshot.status, QuotaStatus::Known);
        assert_eq!(snapshot.unit, QuotaUnit::Credits);
        assert_eq!(snapshot.remaining, Some(2551.4273));
        assert_eq!(snapshot.total, None);
    }

    #[test]
    fn a_string_balance_is_accepted() {
        let snapshot = parse_balance("acct", &json!({"data":{"balance":"12.5"}}));
        assert_eq!(snapshot.remaining, Some(12.5));
    }

    #[test]
    fn a_missing_balance_stays_unknown() {
        let snapshot = parse_balance("acct", &json!({"data":{}}));
        assert_eq!(snapshot.status, QuotaStatus::Unknown);
        assert_eq!(snapshot.remaining, None);
    }
}
