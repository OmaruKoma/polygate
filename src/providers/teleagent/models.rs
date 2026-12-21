//! TeleAgent model catalogue parsing.
//!
//! Evidence: `docs/TELEAGENT_MIGRATION.md` §3. `GET /model-options` answers
//! `{"code":0,"data":{"models":[{"model":"chat-pro", …}]}}` with a display
//! name, a description and a `points_multiplier`; `context_limit` is `null` for
//! every entry, so only the documented chat-pro figures are filled in unless
//! the operator declares a window (`model.context` provider option).
//!
//! Ids are used verbatim upstream (`chat-pro` / `chat-flagship` / `chat-flash`).

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::providers::UpstreamModel;

use super::region;

/// The six models the official client actually shows in its picker
/// (model-options `category` preset/frontier). Internal helper aliases the
/// upstream may still answer (`chat-lite`, `chat-nano`, …) are deliberately NOT
/// exposed: they are not in the official catalogue and their billing/audit is
/// unclear. The operator opted to keep the gateway to the visible set only.
pub const EXPOSED_MODELS: &[&str] = &[
    "chat-pro",
    "chat-flagship",
    "chat-flash",
    "xing4.1-preview",
    "qwen4-max",
    "kimi-k3.1-pro-a",
];

fn is_exposed(id: &str) -> bool {
    EXPOSED_MODELS.iter().any(|m| m.eq_ignore_ascii_case(id))
}

/// Operator-declared limits for models whose upstream entry is `null`
/// (`model.context` / `model.max_output` in the provider options).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub context: Option<u64>,
    pub max_output: Option<u64>,
}

pub fn parse_catalog(value: &Value) -> Result<Vec<UpstreamModel>, GatewayError> {
    parse_catalog_with(value, Limits::default(), &[])
}

/// `extra` lists ids the upstream serves but does not advertise (measured:
/// `chat-lite` answers 200 while `/model-options` omits it).
pub fn parse_catalog_with(
    value: &Value,
    limits: Limits,
    extra: &[String],
) -> Result<Vec<UpstreamModel>, GatewayError> {
    let items = value
        .pointer("/data/models")
        .and_then(Value::as_array)
        .or_else(|| value.get("models").and_then(Value::as_array))
        .ok_or_else(|| {
            GatewayError::new(
                ErrorKind::UpstreamServer,
                "TeleAgent model catalogue has no `data.models` array",
            )
        })?;

    let mut models = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.get("model").and_then(Value::as_str) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() || !is_exposed(id) {
            continue;
        }
        let display_name = item
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let mut model = UpstreamModel::new(id);
        if let Some(name) = display_name {
            model = model.with_display_name(name);
        }
        let upstream = item.get("context_limit").and_then(Value::as_u64);
        if upstream.is_none() {
            let documented = if id == "chat-pro" {
                Some((region::CHAT_PRO_CONTEXT, region::CHAT_PRO_MAX_OUTPUT))
            } else {
                None
            };
            model.context_window = limits.context.or(documented.map(|(ctx, _)| ctx));
            model.max_output = limits.max_output.or(documented.map(|(_, out)| out));
        } else {
            model.context_window = upstream;
            model.max_output = limits.max_output;
        }
        models.push(model);
    }

    for id in extra {
        let id = id.trim();
        if id.is_empty() || !is_exposed(id) || models.iter().any(|model| model.id == id) {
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
            "TeleAgent model catalogue is empty",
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
        let models = parse_catalog(&json!({
            "code": 0,
            "data": {
                "models": [
                    {"model": "chat-pro", "display_name": "智能", "is_default": true, "context_limit": null},
                    {"model": "chat-flash", "display_name": "极速", "context_limit": null}
                ]
            }
        }))
        .expect("catalogue");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "chat-pro");
        assert_eq!(models[0].display_name.as_deref(), Some("智能"));
        assert_eq!(models[0].context_window, Some(400_000));
        assert_eq!(models[0].max_output, Some(64_000));
        assert_eq!(models[1].id, "chat-flash");
        assert_eq!(models[1].context_window, None);
    }

    #[test]
    fn an_operator_limit_wins_over_the_documented_window() {
        let models = parse_catalog_with(
            &json!({
                "code": 0,
                "data": {
                    "models": [
                        {"model": "chat-pro", "context_limit": null},
                        {"model": "chat-flagship", "context_limit": null},
                        {"model": "chat-flash", "context_limit": null}
                    ]
                }
            }),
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
        assert_eq!(models[0].max_output, Some(64_000));
        assert_eq!(models[1].max_output, None);
    }

    #[test]
    fn an_upstream_limit_is_not_overridden() {
        let models = parse_catalog_with(
            &json!({"data": {"models": [{"model": "chat-pro", "context_limit": 200000}]}}),
            Limits {
                context: Some(1_000_000),
                max_output: Some(32_000),
            },
            &[],
        )
        .expect("catalogue");
        assert_eq!(models[0].context_window, Some(200_000));
        assert_eq!(models[0].max_output, Some(32_000));
    }

    #[test]
    fn only_the_six_visible_models_are_exposed() {
        // `chat-lite` / `chat-nano` are internal aliases: not in the official
        // picker, unclear billing. They must never surface, whether they arrive
        // in the catalogue or in `extra`.
        let models = parse_catalog_with(
            &json!({"data": {"models": [
                {"model": "chat-pro", "context_limit": null},
                {"model": "chat-lite", "context_limit": null},
                {"model": "chat-nano", "context_limit": null},
                {"model": "xing4.1-preview", "context_limit": null}
            ]}}),
            Limits::default(),
            &["chat-lite".to_string(), "qwen4-max".to_string()],
        )
        .expect("catalogue");
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["chat-pro", "xing4.1-preview", "qwen4-max"]);
        assert!(models
            .iter()
            .all(|m| m.id != "chat-lite" && m.id != "chat-nano"));
    }

    #[test]
    fn the_exposed_set_is_exactly_the_six_visible_models() {
        assert_eq!(EXPOSED_MODELS.len(), 6);
        for id in [
            "chat-pro",
            "chat-flagship",
            "chat-flash",
            "xing4.1-preview",
            "qwen4-max",
            "kimi-k3.1-pro-a",
        ] {
            assert!(is_exposed(id), "{id}");
        }
        assert!(!is_exposed("chat-lite"));
        assert!(!is_exposed("chat-nano"));
    }

    #[test]
    fn an_empty_catalogue_is_an_upstream_error() {
        let error = parse_catalog(&json!({"code": 0, "data": {"models": []}})).expect_err("empty");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
