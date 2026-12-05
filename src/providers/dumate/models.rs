//! `GET {GW}/models` → model catalogue.
//!
//! Evidence: 2026-12-05 live. The cloud returns a standard OpenAI list:
//! `{"object":"list","data":[{"id":"glm-5","object":"model","limit":{"input":…,
//! "output":…},"modalities":{"input":["text","image"],…},"thinking":{…}}]}`.
//! 55 entries; a handful are non-chat (embedding / reranker / image / ocr /
//! internal routing helpers) — they are kept in the catalogue as reported, the
//! router refuses them by capability when a chat needs text.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::providers::UpstreamModel;

pub fn parse_catalog(value: &Value) -> Result<Vec<UpstreamModel>, GatewayError> {
    let items = value.get("data").and_then(Value::as_array).ok_or_else(|| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "DuMate model catalogue has no `data` array",
        )
    })?;

    let mut models = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let mut model = UpstreamModel::new(id);
        let limit = item.get("limit");
        model.context_window = limit.and_then(|l| l.get("input")).and_then(as_u64);
        model.max_output = limit.and_then(|l| l.get("output")).and_then(as_u64);
        model.supports_vision = item
            .pointer("/modalities/input")
            .and_then(Value::as_array)
            .map(|inputs| inputs.iter().any(|kind| kind.as_str() == Some("image")))
            .unwrap_or(false);
        model.display_name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        models.push(model);
    }

    if models.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "DuMate model catalogue is empty",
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
    fn entries_map_to_models_with_limits_and_vision() {
        let value = json!({"object":"list","data":[
            {"id":"deepseek-v41-flash","object":"model",
             "limit":{"input":1000000,"output":384000},
             "modalities":{"input":["text","image"],"output":["text"]}},
            {"id":"glm-5","object":"model",
             "limit":{"input":1000000,"output":128000},
             "modalities":{"input":["text"],"output":["text"]}},
        ]});
        let models = parse_catalog(&value).expect("catalog");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "deepseek-v41-flash");
        assert_eq!(models[0].context_window, Some(1_000_000));
        assert_eq!(models[0].max_output, Some(384_000));
        assert!(models[0].supports_vision);
        assert!(!models[1].supports_vision);
    }

    #[test]
    fn an_empty_catalogue_is_an_error() {
        let error = parse_catalog(&json!({"data":[]})).expect_err("empty");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
