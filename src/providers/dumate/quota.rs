//! DuMate points ledger parsing.
//!
//! DuMate's inference host does not expose a balance, but the Baidu console
//! does (the same ledger the Comate IDE used before it was retired):
//!
//! ```text
//! GET {console}/api/dumate/points/quota_overview?timezone=Asia/Shanghai
//!     &clientType=desktop&ignoreLoginBonus=true
//! ```
//!
//! Captured 2026-12-04: `result.totalPoints` is the sum of every grant that is
//! still listed (including a package already partly consumed), and
//! `result.usedPoints` is the cumulative consumption. The balance is therefore
//! `totalPoints - usedPoints`; the top-level numbers already aggregate
//! `subscription[]` and `incremental[]`, so the packages are not re-summed.
//! Values arrive as decimal strings.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

pub fn parse_snapshot(account_id: &str, payload: &Value) -> Result<QuotaSnapshot, GatewayError> {
    let result = payload
        .get("result")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            GatewayError::new(
                ErrorKind::UpstreamServer,
                "DuMate quota overview has no result",
            )
        })?;
    let total = number(result.get("totalPoints")).ok_or_else(|| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "DuMate quota overview has no totalPoints",
        )
    })?;
    let used = number(result.get("usedPoints")).unwrap_or(0.0);
    let remaining = (total - used).max(0.0);
    Ok(QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Credits,
        total: Some(total),
        remaining: Some(remaining),
        status: QuotaStatus::Known,
        error: None,
        refreshed_at: chrono::Utc::now(),
        raw: Some(result.clone()),
    })
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_balance_is_total_minus_used() {
        let payload = json!({
            "success": true,
            "result": {
                "isSubscribed": true,
                "totalPoints": "10410.00",
                "usedPoints": "253.98",
                "subscription": [{"usedPoints": "153.98", "totalPoints": "3000.00"}],
                "incremental": [{"usedPoints": "0.00", "totalPoints": "500.00"}]
            }
        });
        let snapshot = parse_snapshot("acct-1", &payload).expect("parse");
        assert_eq!(snapshot.unit, QuotaUnit::Credits);
        assert_eq!(snapshot.status, QuotaStatus::Known);
        assert_eq!(snapshot.total, Some(10410.0));
        assert_eq!(snapshot.remaining, Some(10156.02));
    }

    #[test]
    fn numeric_fields_are_accepted_too() {
        let payload = json!({"result": {"totalPoints": 500, "usedPoints": 20.5}});
        let snapshot = parse_snapshot("acct-1", &payload).expect("parse");
        assert_eq!(snapshot.total, Some(500.0));
        assert_eq!(snapshot.remaining, Some(479.5));
    }

    #[test]
    fn a_missing_total_is_an_upstream_error_not_zero() {
        let payload = json!({"result": {"usedPoints": "1.00"}});
        let error = parse_snapshot("acct-1", &payload).expect_err("missing total");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
