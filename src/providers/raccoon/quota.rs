//! Raccoon points accounting.
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/client.py`
//! (`fetch_quota`), captured 2026-12-05.
//!
//! ```text
//! GET /api/web/points/v1/balance
//!     -> {"data": {"available_points": 1234, ...}}
//! ```
//!
//! Raccoon bills one point per request (independent of token volume); the
//! upstream exposes only a single "available" total, with no total/used split.
//! `total` and `remaining` are therefore both the available number. A payload
//! without the number is an error, **never** 0 or infinite.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::quota::{QuotaSnapshot, QuotaStatus, QuotaUnit};

pub fn parse_points(account_id: &str, value: &Value) -> Result<QuotaSnapshot, GatewayError> {
    let data = value.get("data").unwrap_or(value);
    let available = number(data.get("available_points"));
    let Some(available) = available else {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Raccoon balance payload has no available_points",
        ));
    };
    Ok(QuotaSnapshot {
        account_id: account_id.to_string(),
        group_id: None,
        model: None,
        unit: QuotaUnit::Credits,
        total: Some(available),
        remaining: Some(available),
        status: QuotaStatus::Known,
        error: None,
        refreshed_at: chrono::Utc::now(),
        raw: Some(data.clone()),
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
    fn available_points_become_a_credits_snapshot() {
        let snapshot =
            parse_points("acc", &json!({"data": {"available_points": 1234}})).expect("parse");
        assert_eq!(snapshot.remaining, Some(1234.0));
        assert_eq!(snapshot.total, Some(1234.0));
        assert_eq!(snapshot.unit, QuotaUnit::Credits);
        assert_eq!(snapshot.status, QuotaStatus::Known);
    }

    #[test]
    fn numeric_strings_are_accepted() {
        let snapshot =
            parse_points("acc", &json!({"data": {"available_points": "42"}})).expect("parse");
        assert_eq!(snapshot.remaining, Some(42.0));
    }

    #[test]
    fn a_payload_without_the_number_is_an_error_not_zero() {
        let error = parse_points("acc", &json!({"data": {}})).expect_err("empty");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
