//! JoyCode model catalogue parsing.
//!
//! Evidence: re-verified 2026-12-03. The upstream returns `{"code":0,"data":[...]}` with five
//! entries keyed by `chatApiModel`; `maxTotalTokens`/`respMaxTokens` carry the real windows
//! and `features` lists `vision` where supported. Provider options still act as overrides.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::providers::UpstreamModel;

/// Operator-declared limits for models whose upstream entry is `null`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub context: Option<u64>,
    pub max_output: Option<u64>,
}

pub fn parse_catalog(value: &Value) -> Result<Vec<UpstreamModel>, GatewayError> {
    parse_catalog_with(value, Limits::default(), &[])
}

pub fn parse_catalog_with(
    value: &Value,
    limits: Limits,
    extra: &[String],
) -> Result<Vec<UpstreamModel>, GatewayError> {
    // Live shape (2026-12-03): `{"code":0,"data":[{chatApiModel,label,maxTotalTokens,...}]}`.
    // Tolerate a bare array, `data.models`, or `models` for older captures.
    let items: &[Value] = if let Some(arr) = value.as_array() {
        arr
    } else if let Some(obj) = value.as_object() {
        let data = obj.get("data");
        if let Some(arr) = data.and_then(Value::as_array) {
            arr
        } else if let Some(arr) = data
            .and_then(|data| data.get("models"))
            .and_then(Value::as_array)
        {
            arr
        } else if let Some(arr) = obj.get("models").and_then(Value::as_array) {
            arr
        } else {
            return Err(GatewayError::new(
                ErrorKind::UpstreamServer,
                "JoyCode model catalogue has no data array",
            ));
        }
    } else {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "JoyCode model catalogue is not an array or object",
        ));
    };

    let mut models = Vec::with_capacity(items.len());
    for item in items {
        if let Some(obj) = item.as_object() {
            let hidden = ["isHidden", "hidden"]
                .iter()
                .any(|key| obj.get(*key).and_then(Value::as_bool) == Some(true));
            if hidden {
                continue;
            }
        }
        let id = if let Some(obj) = item.as_object() {
            obj.get("chatApiModel")
                .or_else(|| obj.get("model"))
                .or_else(|| obj.get("id"))
                .or_else(|| obj.get("label"))
                .and_then(Value::as_str)
        } else {
            item.as_str()
        };
        let Some(id) = id.map(str::trim).filter(|id| !id.is_empty()) else {
            continue;
        };
        let display_name = item
            .as_object()
            .and_then(|obj| {
                obj.get("label")
                    .or_else(|| obj.get("display_name"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let vision = item
            .as_object()
            .and_then(|obj| obj.get("features").and_then(Value::as_array))
            .is_some_and(|features| features.iter().any(|f| f.as_str() == Some("vision")));
        let mut model = UpstreamModel::new(id);
        if let Some(name) = display_name {
            model = model.with_display_name(name);
        }
        model = model.with_vision(vision);
        let upstream_context = item.as_object().and_then(|obj| {
            obj.get("maxTotalTokens")
                .or_else(|| obj.get("context_limit"))
                .and_then(Value::as_u64)
        });
        let upstream_output = item.as_object().and_then(|obj| {
            obj.get("respMaxTokens")
                .or_else(|| obj.get("max_output"))
                .and_then(Value::as_u64)
        });
        model.context_window = upstream_context.or(limits.context).or(Some(200_000));
        model.max_output = upstream_output.or(limits.max_output).or(Some(32_000));
        models.push(model);
    }

    for id in extra {
        let id = id.trim();
        if id.is_empty() || models.iter().any(|model| model.id == id) {
            continue;
        }
        let mut model = UpstreamModel::new(id);
        model.context_window = limits.context;
        model.max_output = limits.max_output;
        models.push(model);
    }

    if models.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "JoyCode model catalogue is empty",
        ));
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_catalogue_maps_ids_and_the_documented_window() {
        let models = parse_catalog(&json!([
            {"model": "GLM-5.3-agent", "display_name": "智谱 GLM-5.3"},
            {"model": "Kimi-K3.1-agent", "display_name": "月之暗面 Kimi"},
            {"model": "DeepSeek-V4.1-Flash-1017-agent", "display_name": "深度求索 DeepSeek"},
            {"model": "Qwen-3.8-Max-agent", "display_name": "通义千问 Qwen"},
            {"model": "MiniMax-M3-agent", "display_name": "MiniMax M3"}
        ]))
        .expect("catalogue");
        assert_eq!(models.len(), 5);
        assert_eq!(models[0].id, "GLM-5.3-agent");
        assert_eq!(models[0].context_window, Some(200_000));
        assert_eq!(models[0].max_output, Some(32_000));
    }

    #[test]
    fn the_live_shape_maps_chat_api_model_and_features() {
        let models = parse_catalog(&json!({
            "code": 0,
            "data": [
                {"chatApiModel": "GLM-5.3-agent", "label": "GLM-5.3",
                 "maxTotalTokens": 200000, "respMaxTokens": 64000,
                 "features": ["function_call", "agent"], "isHidden": false},
                {"chatApiModel": "Kimi-K3.1-agent", "label": "Kimi-K3.1-Pro-Highspeed",
                 "maxTotalTokens": 200000, "respMaxTokens": 64000,
                 "features": ["function_call", "agent", "vision"], "isHidden": false},
                {"chatApiModel": "hidden-agent", "label": "Hidden", "isHidden": true}
            ]
        }))
        .expect("catalogue");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "GLM-5.3-agent");
        assert_eq!(models[0].display_name.as_deref(), Some("GLM-5.3"));
        assert_eq!(models[0].context_window, Some(200_000));
        assert_eq!(models[0].max_output, Some(64_000));
        assert!(!models[0].supports_vision);
        assert!(models[1].supports_vision);
    }

    #[test]
    fn an_operator_limit_wins_over_the_documented_window() {
        let models = parse_catalog_with(
            &json!([
                {"model": "GLM-5.3-agent", "context_limit": null},
                {"model": "Kimi-K3.1-agent", "context_limit": null}
            ]),
            Limits {
                context: Some(1_000_000),
                max_output: None,
            },
            &[],
        )
        .expect("catalogue");
        for model in &models {
            assert_eq!(model.context_window, Some(1_000_000), "{}", model.id);
        }
    }
}
