//! `POST {GW}/models/getAvailableModels` → model catalogue.
//!
//! Evidence: protocol fact-sheet 2026-12-05. The response is a flat array under
//! `data`; each entry carries `id`, `modelName`, `name`, `extInfo` (limits,
//! `supports_images`, thinking config, credit ratios) and a `billing` field.
//!
//! Three entries share `id: 86` (`auto-cost` / `auto-balanced` / `auto-quality`):
//! these are routing modes the server resolves, not real models, so each is kept
//! as its own `UpstreamModel` with the `modelName` as id.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::providers::UpstreamModel;

pub fn parse_catalog(value: &Value) -> Result<Vec<UpstreamModel>, GatewayError> {
    let items = value.get("data").and_then(Value::as_array).ok_or_else(|| {
        GatewayError::new(
            ErrorKind::UpstreamServer,
            "Lingxi model catalogue has no `data` array",
        )
    })?;

    let mut models = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item
            .get("modelName")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
        else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let ext = item.get("extInfo");
        let limits = ext.and_then(|ext| ext.get("limits"));
        let mut model = UpstreamModel::new(id);
        model.display_name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        model.context_window = limits.and_then(|limits| {
            limits
                .get("max_input_tokens")
                .and_then(Value::as_u64)
                .or_else(|| {
                    limits
                        .get("max_input_tokens")
                        .and_then(Value::as_str)?
                        .parse()
                        .ok()
                })
        });
        model.max_output = limits.and_then(|limits| {
            limits
                .get("max_output_tokens")
                .and_then(Value::as_u64)
                .or_else(|| {
                    limits
                        .get("max_output_tokens")
                        .and_then(Value::as_str)?
                        .parse()
                        .ok()
                })
        });
        model.supports_vision = ext
            .and_then(|ext| ext.get("supports_images"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        models.push(model);
    }

    if models.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Lingxi model catalogue is empty",
        ));
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn entries_map_to_upstream_models_with_their_limits() {
        let value = json!({"data": [
            {"id": 50, "modelName": "ydy-glm-5.4", "name": "GLM-5.4(MoMA)",
             "extInfo": {"supports_images": true,
                         "limits": {"max_input_tokens": 1000000, "max_output_tokens": 128000}}},
            {"id": 51, "modelName": "ydy-deepseek-v4.1-flash", "name": "DeepSeek-V4.1-Flash(MOMA)",
             "extInfo": {"supports_images": true, "limits": {"max_input_tokens": 1000000}}},
        ]});
        let models = parse_catalog(&value).expect("catalog");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "ydy-glm-5.4");
        assert_eq!(models[0].display_name.as_deref(), Some("GLM-5.4(MoMA)"));
        assert_eq!(models[0].context_window, Some(1_000_000));
        assert_eq!(models[0].max_output, Some(128_000));
        assert!(models[0].supports_vision);
        assert_eq!(models[1].max_output, None);
    }

    #[test]
    fn the_shared_id_modes_stay_separate_models() {
        let value = json!({"data": [
            {"id": 86, "modelName": "auto-cost", "name": "成本优先", "extInfo": {}},
            {"id": 86, "modelName": "auto-balanced", "name": "均衡模式", "extInfo": {}},
            {"id": 86, "modelName": "auto-quality", "name": "效果优先", "extInfo": {}},
        ]});
        let models = parse_catalog(&value).expect("catalog");
        assert_eq!(models.len(), 3);
        assert!(models.iter().any(|m| m.id == "auto-balanced"));
    }

    #[test]
    fn an_empty_catalogue_is_an_error() {
        let error = parse_catalog(&json!({"data": []})).expect_err("empty");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
