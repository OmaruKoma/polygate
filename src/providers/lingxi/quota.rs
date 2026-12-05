//! `POST /ai/llm/agent/user/getTokenBalance` → quota snapshot.
//!
//! Evidence: protocol fact-sheet 2026-12-05. The balance is
//! `{"code":0,"message":"success","data":{"token":9500000,"compute_credit":950.0,...}}`.
//!
//! The spendable figure is `compute_credit` (算力豆), the same ledger as the
//! Suanlidou order center. `token` is a bookkeeping counter, not a spendable
//! quota, so it is not mapped. The platform reports no purchased total, so
//! `total` stays `None` and the UI shows the remaining balance alone. A missing
//! balance is `unknown`, never 0.

use serde_json::Value;

use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

pub fn parse_balance(account_id: &str, value: &Value) -> QuotaSnapshot {
    let Some(data) = value.get("data").or_else(|| value.get("result")) else {
        return QuotaSnapshot::unknown(account_id, "Lingxi balance response has no `data`");
    };
    let Some(credit) = data.get("compute_credit").and_then(as_f64).or_else(|| {
        data.get("compute_credit")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
    }) else {
        return QuotaSnapshot::unknown(account_id, "Lingxi balance response has no compute_credit");
    };
    QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Credits,
        total: None,
        remaining: Some(credit),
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
    fn the_credit_becomes_known_with_no_total() {
        let snapshot = parse_balance(
            "acct",
            &json!({"code":0,"message":"success",
                    "data":{"token":9500000,"compute_credit":950.0}}),
        );
        assert_eq!(snapshot.status, QuotaStatus::Known);
        assert_eq!(snapshot.unit, QuotaUnit::Credits);
        assert_eq!(snapshot.remaining, Some(950.0));
        assert_eq!(snapshot.total, None);
    }

    #[test]
    fn a_string_credit_is_accepted() {
        let snapshot = parse_balance("acct", &json!({"data":{"compute_credit":"879.33"}}));
        assert_eq!(snapshot.remaining, Some(879.33));
    }

    #[test]
    fn a_missing_credit_stays_unknown() {
        let snapshot = parse_balance("acct", &json!({"data":{"token":1}}));
        assert_eq!(snapshot.status, QuotaStatus::Unknown);
        assert_eq!(snapshot.remaining, None);
    }
}
