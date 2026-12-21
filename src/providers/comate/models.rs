//! `POST /api/v2/api/models/available` → model catalogue.
//!
//! Evidence: `docs/COMATE_CLI_REVERSED.md` §4 and live probes. Two response
//! shapes exist across client versions and are both accepted:
//!
//! * desktop: `{"data": [ {modelId, displayName, modelType, supportImage,
//!   maxContextWindow, maxOutputTokens, …} ]}`
//! * older server: `{"data": {"models": [ … ]}}`
//!
//! `modelId` is the billing-bearing id and what `execute.modelKey` must carry
//! (§120: sending the bare `modelType` bills as Auto). It is therefore the
//! exposed upstream id here.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::providers::UpstreamModel;

pub fn parse_catalog(value: &Value) -> Result<Vec<UpstreamModel>, GatewayError> {
    let data = value.get("data").ok_or_else(|| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "Comate model catalogue has no `data` field",
        )
    })?;
    let items = match data {
        Value::Array(items) => items.as_slice(),
        Value::Object(object) => object
            .get("models")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .ok_or_else(|| {
                GatewayError::new(
                    ErrorKind::UpstreamServer,
                    "Comate model catalogue has no `data.models` array",
                )
            })?,
        _ => {
            return Err(GatewayError::new(
                ErrorKind::UpstreamServer,
                "Comate model catalogue `data` is neither an array nor an object",
            ))
        }
    };

    let mut models = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item
            .get("modelId")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
        else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        if item.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let mut model = UpstreamModel::new(id);
        model.display_name = item
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        // maxContextWindow is reported in thousands of tokens.
        model.context_window = item
            .get("maxContextWindow")
            .and_then(as_u64)
            .map(|thousands| thousands.saturating_mul(1000));
        model.max_output = item.get("maxOutputTokens").and_then(as_u64);
        model.supports_vision = item
            .get("supportImage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        models.push(model);
    }

    if models.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Comate model catalogue is empty",
        ));
    }
    Ok(models)
}

fn as_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_desktop_array_shape_is_parsed() {
        let value = json!({"code": 200, "data": [
            {"modelId": "deepseek-v4-pro_x", "displayName": "Deepseek V4 Pro",
             "modelType": "deepseek-v4-pro", "supportImage": true,
             "maxContextWindow": 1000, "maxOutputTokens": 128000},
            {"modelId": "glm-5_y", "displayName": "GLM-5", "modelType": "glm-5"},
        ]});
        let models = parse_catalog(&value).expect("catalog");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "deepseek-v4-pro_x");
        assert_eq!(models[0].context_window, Some(1_000_000));
        assert_eq!(models[0].max_output, Some(128_000));
        assert!(models[0].supports_vision);
        assert_eq!(models[1].id, "glm-5_y");
    }

    #[test]
    fn the_older_models_wrapper_is_accepted() {
        let value = json!({"data": {"models": [{"modelId": "m", "displayName": "M"}]}});
        let models = parse_catalog(&value).expect("catalog");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "m");
    }

    #[test]
    fn an_empty_catalogue_is_an_error() {
        let error = parse_catalog(&json!({"data": []})).expect_err("empty");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
