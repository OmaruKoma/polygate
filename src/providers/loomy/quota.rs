//! Loomy points accounting.
//!
//! Loomy 2.0 moved the ledger to the workspace host:
//! `GET https://loomy.xunfei.cn/api/workspace/auth/points-summary` returns
//! `{success:true, data:{permanent, daily, dailyCheckIn:{status, amount,
//! businessDate, resetsAt}}}` (verified 2026-12-04 with a real session).
//!
//! * `permanent` — leftover points that never reset;
//! * `daily` — the free daily grant, consumed first and reset each day;
//! * available = `permanent + daily` (the desktop client shows the same sum).
//!
//! The old `points/records` endpoint is gone; a missing number stays `None` —
//! never 0.

use chrono::Utc;
use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

pub fn parse_points(account_id: &str, value: &Value) -> Result<QuotaSnapshot, GatewayError> {
    let data = value.get("data").unwrap_or(value);
    let permanent = number(data, "permanent");
    let daily = number(data, "daily");
    // The 0.9.38 shape is kept as a fallback so an old deployment still parses.
    let balance = permanent.or_else(|| number(data, "balance"));
    let daily = daily.or_else(|| number(data, "dailyBalance"));
    let available = match (balance, daily) {
        (Some(balance), Some(daily)) => Some(balance + daily),
        (Some(balance), None) => Some(balance),
        (None, Some(daily)) => Some(daily),
        (None, None) => None,
    }
    .or_else(|| number(data, "availableBalance"));
    if available.is_none() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Loomy points payload has no balance fields",
        ));
    }
    Ok(QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Credits,
        total: available,
        remaining: available,
        status: QuotaStatus::Known,
        error: None,
        refreshed_at: Utc::now(),
        raw: Some(data.clone()),
    })
}

/// The daily bonus entry the workspace reports, when present.
pub fn daily_check_in(value: &Value) -> Option<DailyCheckIn> {
    let entry = value.get("data")?.get("dailyCheckIn")?;
    let status = entry.get("status").and_then(Value::as_str)?;
    let business_date = entry.get("businessDate").and_then(Value::as_str)?;
    Some(DailyCheckIn {
        status: status.to_string(),
        amount: number(entry, "amount").unwrap_or(0.0),
        business_date: business_date.to_string(),
        resets_at: entry
            .get("resetsAt")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct DailyCheckIn {
    /// `available` / `claimed` / `inactive`.
    pub status: String,
    pub amount: f64,
    pub business_date: String,
    pub resets_at: Option<String>,
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(|raw| match raw {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permanent_plus_daily_is_the_balance() {
        let snapshot = parse_points("acc", &json!({"data": {"permanent": 5500, "daily": 4976}}))
            .expect("parse");
        assert_eq!(snapshot.remaining, Some(10476.0));
        assert_eq!(snapshot.total, Some(10476.0));
        assert_eq!(snapshot.unit, QuotaUnit::Credits);
        assert_eq!(snapshot.status, QuotaStatus::Known);
    }

    #[test]
    fn the_daily_bonus_state_is_read() {
        let state = daily_check_in(&json!({"data": {"dailyCheckIn": {
            "status": "available", "amount": 5000,
            "businessDate": "2026-12-04", "resetsAt": "2026-12-04T16:00:00.000Z"
        }}}))
        .expect("state");
        assert_eq!(state.status, "available");
        assert_eq!(state.amount, 5000.0);
        assert_eq!(state.business_date, "2026-12-04");
    }

    #[test]
    fn numeric_strings_are_accepted() {
        let snapshot = parse_points("acc", &json!({"data": {"permanent": "10", "daily": "2"}}))
            .expect("parse");
        assert_eq!(snapshot.remaining, Some(12.0));
        assert_eq!(snapshot.total, Some(12.0));
    }

    #[test]
    fn a_payload_without_numbers_is_an_error_not_zero() {
        let error = parse_points("acc", &json!({"data": {"records": []}})).expect_err("empty");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
