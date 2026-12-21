//! Raccoon model catalogue parsing.
//!
//! Evidence: `RobbsLuo/Coding2API` `src/provider/raccoon/client.py`
//! (`fetch_models` / `_model_from_item`), captured 2026-12-05; the
//! `params`-carried limits cross-checked against
//! `niyouqianma/workbuddy2api-hub` v2.7.3 (`_normalize_catalog_entry`), 2026-12-16.
//!
//! `GET /api/web/llm/v2/model_catalog` returns `data.categories[].models[]`;
//! each entry carries `name` (the id used verbatim upstream), an optional
//! `tags` list (`vision` / `reasoning`) and `billing_effective_multiplier`
//! (0 = free). **Context/output limits** live under `params.context_window`
//! / `params.max_tokens` (or directly on the entry); when neither is present
//! they stay `None` — never guessed.

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::providers::UpstreamModel;

pub fn parse_catalog(value: &Value) -> Result<Vec<UpstreamModel>, GatewayError> {
    let categories = value
        .get("data")
        .and_then(|data| data.get("categories"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            GatewayError::new(
                ErrorKind::UpstreamServer,
                "Raccoon model catalogue has no `data.categories` array",
            )
        })?;

    let mut models: Vec<UpstreamModel> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for category in categories {
        let Some(items) = category.get("models").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let Some(model) = model_from_item(item) else {
                continue;
            };
            if seen.insert(model.id.to_lowercase()) {
                models.push(model);
            }
        }
    }

    if models.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "Raccoon model catalogue is empty",
        ));
    }
    Ok(models)
}

fn model_from_item(item: &Value) -> Option<UpstreamModel> {
    let id = item
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| item.get("model_name").and_then(Value::as_str))?
        .trim();
    if id.is_empty() {
        return None;
    }
    let tags: std::collections::HashSet<String> = item
        .get("tags")
        .and_then(Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .map(str::to_lowercase)
                .collect()
        })
        .unwrap_or_default();
    let mut model = UpstreamModel::new(id);
    model.supports_vision = tags.contains("vision");
    model.display_name = Some(id.to_string());
    model.context_window = limit(item, &["context_window", "contextWindow"]);
    model.max_output = limit(item, &["max_tokens", "maxTokens", "max_output_tokens"]);
    Some(model)
}

/// Read a positive integer limit from the entry or its `params` object. The
/// upstream nests these under `params` on some catalogue versions and puts
/// them directly on the entry on others.
fn limit(item: &Value, keys: &[&str]) -> Option<u64> {
    let params = item.get("params").filter(|value| value.is_object());
    for key in keys {
        for source in [Some(item), params].into_iter().flatten() {
            let Some(value) = source.get(*key) else {
                continue;
            };
            let number = value
                .as_u64()
                .or_else(|| value.as_i64().filter(|n| *n > 0).map(|n| n as u64))
                .or_else(|| {
                    value
                        .as_str()
                        .and_then(|text| text.trim().parse::<u64>().ok())
                });
            if let Some(number) = number.filter(|n| *n > 0) {
                return Some(number);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_categories_shape_is_parsed_and_deduplicated() {
        let models = parse_catalog(&json!({
            "data": {"categories": [
                {"models": [
                    {"name": "sn-glm-5-3", "tags": ["vision", "reasoning"],
                     "billing_effective_multiplier": 1,
                     "params": {"context_window": 200000, "max_tokens": 80000}},
                    {"name": "sn-sensenova-6-8-flash", "tags": [],
                     "billing_effective_multiplier": 0,
                     "context_window": 128000}
                ]},
                {"models": [{"name": "sn-glm-5-3", "tags": ["vision"]}]}
            ]}
        }))
        .expect("parse");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "sn-glm-5-3");
        assert!(models[0].supports_vision);
        assert_eq!(models[0].context_window, Some(200_000));
        assert_eq!(models[0].max_output, Some(80_000));
        assert!(!models[1].supports_vision);
        assert_eq!(models[1].context_window, Some(128_000));
        assert_eq!(models[1].max_output, None);
    }

    #[test]
    fn entries_without_a_name_are_skipped() {
        let models = parse_catalog(&json!({
            "data": {"categories": [{"models": [{"tags": []}, {"name": "ok"}]}]}
        }))
        .expect("parse");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "ok");
    }

    #[test]
    fn a_body_without_categories_is_an_upstream_error() {
        let error = parse_catalog(&json!({"success": false})).expect_err("no catalogue");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
