//! `/api/desktop/chat-modes` → model catalogue.
//!
//! Measured 2026-11-29: fifteen entries, each declaring the wire format
//! (`anthropic/messages` or `openai/chat-completions`), `max_input_tokens`
//! (1M on every frontier model) and i18n display names. There is no `/models`
//! endpoint on the MaaS host, so this catalogue is the only source.

use std::collections::HashMap;

use serde_json::Value;

use crate::error::{ErrorKind, GatewayError};
use crate::providers::UpstreamModel;

/// Wire format a model expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Anthropic,
    OpenAi,
}

impl Dialect {
    fn from_format(format: &str) -> Option<Self> {
        match format.trim() {
            "anthropic/messages" => Some(Self::Anthropic),
            "openai/chat-completions" => Some(Self::OpenAi),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct Catalog {
    pub models: Vec<UpstreamModel>,
    pub dialects: HashMap<String, Dialect>,
}

pub fn parse_catalog(value: &Value) -> Result<Catalog, GatewayError> {
    let items = value
        .get("catalog")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            GatewayError::new(
                ErrorKind::UpstreamServer,
                "QwenWork chat-modes has no `catalog` array",
            )
        })?;

    let mut models = Vec::with_capacity(items.len());
    let mut dialects = HashMap::new();
    for item in items {
        let Some(id) = item.get("key").and_then(Value::as_str) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() || item.get("enable").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some(format) = item.get("format").and_then(Value::as_str) else {
            continue;
        };
        let Some(dialect) = Dialect::from_format(format) else {
            continue;
        };
        let mut model = UpstreamModel::new(id);
        model.display_name = display_name(item);
        model.context_window = item.get("max_input_tokens").and_then(Value::as_u64);
        model.supports_vision = item.get("is_vl").and_then(Value::as_bool).unwrap_or(false);
        dialects.insert(id.to_string(), dialect);
        models.push(model);
    }

    if models.is_empty() {
        return Err(GatewayError::new(
            ErrorKind::UpstreamServer,
            "QwenWork model catalogue is empty",
        ));
    }
    Ok(Catalog { models, dialects })
}

fn display_name(item: &Value) -> Option<String> {
    let names = item.pointer("/i18n/display_name")?;
    for lang in ["zh", "en"] {
        if let Some(name) = names.get(lang).and_then(Value::as_str) {
            let name = name.trim();
            if !name.is_empty() {
                return Some(name.to_string());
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
    fn both_wire_formats_are_mapped() {
        let catalog = parse_catalog(&json!({
            "catalog": [
                {"key": "qwen4-max", "format": "anthropic/messages", "enable": true,
                 "max_input_tokens": 1000000, "is_vl": true,
                 "i18n": {"display_name": {"zh": "千问 4 Max", "en": "Qwen 4 Max"}}},
                {"key": "flash", "format": "openai/chat-completions", "enable": true,
                 "max_input_tokens": 1000000},
                {"key": "disabled", "format": "openai/chat-completions", "enable": false}
            ]
        }))
        .expect("catalog");
        assert_eq!(catalog.models.len(), 2);
        assert_eq!(catalog.dialects.get("qwen4-max"), Some(&Dialect::Anthropic));
        assert_eq!(catalog.dialects.get("flash"), Some(&Dialect::OpenAi));
        assert_eq!(
            catalog.models[0].display_name.as_deref(),
            Some("千问 4 Max")
        );
        assert!(catalog.models[0].supports_vision);
    }

    #[test]
    fn an_empty_catalogue_is_an_upstream_error() {
        let error = parse_catalog(&json!({"catalog": []})).expect_err("empty");
        assert_eq!(error.kind, ErrorKind::UpstreamServer);
    }
}
