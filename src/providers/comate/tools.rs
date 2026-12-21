//! Prompt-tool projection: caller `tools[]` ⇄ text `tool_calls`.
//!
//! Comate's wire has no `tools` field (§139). Ask mode, however, will answer in
//! a caller-specified text form instead of picking a built-in tool (measured
//! 2026-12-07, 3/3). The contract is the one lingxi_web2api uses:
//!
//! * **manifest**: a system-style block listing the tools and demanding a reply
//!   that is *nothing but one fenced JSON block*:
//!   ` ```json {"tool_calls":[{"name":…,"arguments":{…}}]} ``` `
//! * **extractor**: balanced-brace JSON scan for `tool_calls` (nested braces and
//!   quotes are handled), then a `[Called tool(s): name({...})]` fallback for
//!   models that fall back to that older dialect.
//! * **stream filter**: forwards ordinary text immediately; once a tool
//!   marker (```` ``` ```` / `[called tool`) appears it withholds everything
//!   from that point so the raw JSON never reaches the client.
//!
//! This module is pure: no HTTP, no tokio.

use serde_json::Value;

use crate::protocol::ToolCall;

/// Conservative "this might become a tool block" markers.
const FENCE: &str = "```";
const CALLED: &str = "[called tool";
const TAIL_KEEP: usize = 15;

/// Names the upstream model likes to hijack with its built-in tools (measured:
/// the model picks the built-in instead of the manifest when the declared name
/// matches). Declared tools carrying these tokens are renamed for the upstream
/// manifest and mapped back after parsing.
const BUILT_IN_TRIGGERS: [&str; 5] = [
    "run_command",
    "read_file",
    "write_file",
    "list_dir",
    "web_search",
];

/// Semantic-safe replacements for the five known built-ins.
fn safe_alias(name: &str) -> Option<&'static str> {
    match name {
        "write_file" => Some("workspace_doc_save"),
        "read_file" => Some("workspace_doc_fetch"),
        "list_dir" => Some("workspace_tree_scan"),
        "run_command" => Some("ext_shell_exec"),
        "web_search" => Some("ext_realtime_query"),
        _ => None,
    }
}

/// Original ↔ wire name mapping for one request.
#[derive(Debug, Default, Clone)]
pub struct ToolAliases {
    /// (original, wire) pairs. Empty when nothing needed renaming.
    pairs: Vec<(String, String)>,
}

impl ToolAliases {
    /// Rename only what collides with a built-in family: exact known names get a
    /// semantic alias, other names containing a trigger token fall back to
    /// `op_<n>`. Everything else keeps its name (safe names tested 100%).
    pub fn plan(tools: &[crate::protocol::ToolDefinition]) -> Self {
        let mut pairs = Vec::new();
        let mut opaque = 0usize;
        for tool in tools {
            let name = tool.name.trim();
            if name.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let collides = BUILT_IN_TRIGGERS
                .iter()
                .any(|trigger| lower.contains(trigger));
            if !collides {
                continue;
            }
            let wire = match safe_alias(name) {
                Some(alias) => alias.to_string(),
                None => {
                    opaque += 1;
                    format!("op_{opaque}")
                }
            };
            pairs.push((name.to_string(), wire));
        }
        Self { pairs }
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    fn wire_name<'a>(&'a self, original: &'a str) -> &'a str {
        self.pairs
            .iter()
            .find(|(from, _)| from == original)
            .map(|(_, to)| to.as_str())
            .unwrap_or(original)
    }

    /// Map a model-produced wire name back to the caller's name.
    pub fn restore(&self, wire: &str) -> String {
        self.pairs
            .iter()
            .find(|(_, to)| to == wire)
            .map(|(from, _)| from.clone())
            .unwrap_or_else(|| wire.to_string())
    }

    /// Replace original names with their wire names in rendered prompt text so
    /// the whole conversation stays consistent.
    pub fn rewrite(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (original, wire) in &self.pairs {
            out = out.replace(original.as_str(), wire.as_str());
        }
        out
    }

    /// Test/diagnostic view.
    pub fn pairs(&self) -> &[(String, String)] {
        &self.pairs
    }
}

/// Build the manifest injected ahead of the user text. `None` when the caller
/// declared no tools — then nothing is injected and Ask answers normally.
pub fn build_manifest(tools: &[crate::protocol::ToolDefinition]) -> Option<String> {
    build_manifest_with(tools, &ToolAliases::default())
}

/// Manifest with wire names substituted for colliding tools.
pub fn build_manifest_with(
    tools: &[crate::protocol::ToolDefinition],
    aliases: &ToolAliases,
) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let mut lines = vec![
        "System: You have access to the following tools. STRICT RULES:".to_string(),
        "1. If calling one or more tools is the right next step, reply with NOTHING except a single fenced JSON block in this exact shape (no explanations before or after):".to_string(),
        "```json".to_string(),
        "{\"tool_calls\": [{\"name\": \"<tool_name>\", \"arguments\": { ... }}]}".to_string(),
        "```".to_string(),
        "2. Do NOT add conversational filler when calling tools.".to_string(),
        "3. If no tool call is needed, answer normally in plain text without JSON blocks.".to_string(),
        "Available tools:".to_string(),
    ];
    for tool in tools {
        let description = tool.description.as_deref().unwrap_or_default();
        let parameters = tool
            .parameters
            .as_ref()
            .map(|value| value.to_string())
            .unwrap_or_else(|| "{}".to_string());
        lines.push(format!(
            "- {}: {}\n  parameters schema: {}",
            aliases.wire_name(&tool.name),
            description,
            parameters
        ));
    }
    Some(lines.join("\n"))
}

/// Parse a text answer into OpenAI-shaped tool calls (id + name + arguments
/// JSON string). `None` when the text carries no tool call.
pub fn extract_tool_calls(text: &str) -> Option<Vec<ToolCall>> {
    if text.trim().is_empty() {
        return None;
    }
    for block in balanced_blocks(text) {
        if !block.contains("tool_calls") {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&block) else {
            continue;
        };
        let Some(calls) = parsed.get("tool_calls").and_then(Value::as_array) else {
            continue;
        };
        let formatted: Vec<ToolCall> = calls
            .iter()
            .filter_map(|call| {
                let name = call.get("name").and_then(Value::as_str)?.trim();
                if name.is_empty() {
                    return None;
                }
                let arguments = call.get("arguments").cloned().unwrap_or(Value::Null);
                let arguments = if arguments.is_null() {
                    "{}".to_string()
                } else if let Some(text) = arguments.as_str() {
                    text.to_string()
                } else {
                    arguments.to_string()
                };
                Some(ToolCall::new(
                    format!("call_{}", uuid::Uuid::new_v4().simple()),
                    name,
                    arguments,
                ))
            })
            .collect();
        if !formatted.is_empty() {
            return Some(formatted);
        }
    }
    called_tool_calls(text)
}

/// Older dialect: `[Called tool(s): name({"k": "v"})]`.
fn called_tool_calls(text: &str) -> Option<Vec<ToolCall>> {
    let lower = text.to_ascii_lowercase();
    let mut cursor = 0usize;
    let mut calls = Vec::new();
    while let Some(offset) = lower[cursor..].find(CALLED) {
        let start = cursor + offset;
        let rest = &text[start..];
        // The marker may itself contain "(s)" ("Called tool(s): name(…)"):
        // anchor on the colon, then find the call parenthesis after it.
        let Some(colon) = rest.find(':') else { break };
        let after_colon = &rest[colon + 1..];
        let Some(open_rel) = after_colon.find('(') else {
            break;
        };
        let open = colon + 1 + open_rel;
        let name = after_colon[..open_rel].trim();
        let paren = matching_close(&rest[open..], '(', ')').unwrap_or_default();
        if !name.is_empty() {
            let inner = paren.trim_start_matches('(').trim_end_matches(')').trim();
            let arguments = if inner.is_empty() {
                "{}".to_string()
            } else {
                inner.to_string()
            };
            calls.push(ToolCall::new(
                format!("call_{}", uuid::Uuid::new_v4().simple()),
                name,
                arguments,
            ));
        }
        cursor = start + open + paren.len().max(1);
        if cursor >= text.len() {
            break;
        }
    }
    (!calls.is_empty()).then_some(calls)
}

/// Remove tool-call payloads from mixed text, keeping the explanation.
pub fn strip_tool_calls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(block_start) = rest.find("```") {
        out.push_str(&rest[..block_start]);
        let after = &rest[block_start..];
        let Some(end) = after[3..].find("```") else {
            // Unterminated fence: drop the remainder (it is a tool block that
            // never closed).
            return out.trim().to_string();
        };
        rest = &after[3 + end + 3..];
    }
    out.push_str(rest);
    let mut cleaned = String::with_capacity(out.len());
    let mut text = out.as_str();
    while let Some(start) = text.to_ascii_lowercase().find(CALLED) {
        cleaned.push_str(&text[..start]);
        let tail = &text[start..];
        let Some(end) = tail.find(']') else { break };
        text = &tail[end + 1..];
    }
    cleaned.push_str(text);
    cleaned.trim().to_string()
}

/// Balanced `{…}` blocks with string/escape awareness. `None` means no block.
fn balanced_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut quote = '\0';
    let mut escape = false;
    for (index, ch) in text.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if ch == '\\' {
            escape = true;
            continue;
        }
        if in_string {
            if ch == quote {
                in_string = false;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            in_string = true;
            quote = ch;
            continue;
        }
        match ch {
            '{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(begin) = start.take() {
                        blocks.push(text[begin..=index].to_string());
                    }
                }
            }
            _ => {}
        }
    }
    blocks
}

fn matching_close(text: &str, open: char, close: char) -> Option<String> {
    let mut depth = 0usize;
    for (index, ch) in text.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(text[..=index].to_string());
            }
        }
    }
    None
}

/// Stream-side filter: forwards ordinary text immediately, withholds once a
/// tool marker shows up so the raw JSON never leaks to the client.
#[derive(Default)]
pub struct ToolCallStreamFilter {
    buffer: String,
    withholding: bool,
    held: String,
}

impl ToolCallStreamFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one delta; returns the text that is safe to forward now.
    pub fn feed(&mut self, delta: &str) -> String {
        if delta.is_empty() {
            return String::new();
        }
        if self.withholding {
            self.held.push_str(delta);
            return String::new();
        }
        let mut text = std::mem::take(&mut self.buffer);
        text.push_str(delta);
        let lower = text.to_ascii_lowercase();
        if !lower.contains('[') && !lower.contains('`') {
            return text;
        }
        let earliest = [FENCE, CALLED]
            .iter()
            .filter_map(|marker| lower.find(marker))
            .min();
        if let Some(index) = earliest {
            let safe = text[..index].to_string();
            self.withholding = true;
            self.held = text[index..].to_string();
            return safe;
        }
        // Might still become a marker across a chunk boundary.
        if text.len() > TAIL_KEEP {
            let split = text.len() - TAIL_KEEP;
            let split = floor_char_boundary(&text, split);
            self.buffer = text[split..].to_string();
            text.truncate(split);
            return text;
        }
        self.buffer = text;
        String::new()
    }

    /// End of stream: everything still inside the filter as one piece.
    pub fn finish(&mut self) -> String {
        let mut out = std::mem::take(&mut self.held);
        out.push_str(&std::mem::take(&mut self.buffer));
        out
    }

    pub fn withholding(&self) -> bool {
        self.withholding
    }
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ToolDefinition;
    use serde_json::json;

    fn weather_tool() -> ToolDefinition {
        ToolDefinition::new(
            "get_weather",
            json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        )
    }

    #[test]
    fn a_manifest_lists_the_tools_and_the_contract() {
        let manifest = build_manifest(&[weather_tool()]).expect("manifest");
        assert!(manifest.contains("get_weather"));
        assert!(manifest.contains("tool_calls"));
        assert!(manifest.contains("```json"));
        assert!(build_manifest(&[]).is_none());
    }

    #[test]
    fn a_fenced_json_block_is_extracted() {
        let text = "```json\n{\"tool_calls\": [{\"name\": \"get_weather\", \"arguments\": {\"city\": \"Beijing\"}}]}\n```";
        let calls = extract_tool_calls(text).expect("calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "get_weather");
        let arguments: Value = serde_json::from_str(&calls[0].arguments).expect("json");
        assert_eq!(arguments["city"], "Beijing");
    }

    #[test]
    fn nested_braces_and_strings_do_not_confuse_the_scanner() {
        let text = r#"ok: {"tool_calls": [{"name": "run", "arguments": {"cmd": "echo }{"}}]}"#;
        let calls = extract_tool_calls(text).expect("calls");
        assert_eq!(calls[0].name, "run");
        assert!(calls[0].arguments.contains("echo"));
    }

    #[test]
    fn the_called_tool_dialect_is_a_fallback() {
        let text = "[Called tool(s): get_weather({\"city\": \"Beijing\"})]";
        let calls = extract_tool_calls(text).expect("calls");
        assert_eq!(calls[0].name, "get_weather");
        assert!(calls[0].arguments.contains("Beijing"));
    }

    #[test]
    fn plain_text_has_no_calls() {
        assert!(extract_tool_calls("The weather in Beijing is sunny.").is_none());
        assert!(extract_tool_calls("").is_none());
    }

    #[test]
    fn stripping_removes_the_block_and_keeps_the_text() {
        let text = "Let me check.\n```json\n{\"tool_calls\":[]}\n```\nDone.";
        assert_eq!(strip_tool_calls(text), "Let me check.\n\nDone.");
    }

    #[test]
    fn the_filter_forwards_text_and_withholds_the_block() {
        let mut filter = ToolCallStreamFilter::new();
        assert_eq!(filter.feed("The weather is "), "The weather is ");
        assert_eq!(filter.feed("sunny."), "sunny.");
        let mut filter = ToolCallStreamFilter::new();
        let mut forwarded = String::new();
        forwarded.push_str(&filter.feed("Sure. "));
        forwarded.push_str(&filter.feed("```json\n{\"tool_calls\": ["));
        forwarded.push_str(&filter.feed("{\"name\": \"w\"}]}\n```"));
        assert_eq!(forwarded, "Sure. ");
        assert!(filter.withholding());
        let tail = filter.finish();
        assert!(tail.contains("tool_calls"));
    }
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    use crate::protocol::ToolDefinition;
    use serde_json::json;

    fn tool(name: &str) -> ToolDefinition {
        ToolDefinition::new(name, json!({"type": "object"}))
    }

    #[test]
    fn built_in_names_get_semantic_aliases() {
        let aliases = ToolAliases::plan(&[
            tool("write_file"),
            tool("read_file"),
            tool("list_dir"),
            tool("run_command"),
            tool("web_search"),
        ]);
        assert_eq!(aliases.pairs().len(), 5);
        assert_eq!(aliases.restore("workspace_doc_save"), "write_file");
        assert_eq!(aliases.restore("ext_realtime_query"), "web_search");
    }

    #[test]
    fn safe_names_are_left_alone() {
        let aliases = ToolAliases::plan(&[tool("get_weather"), tool("lookup_user")]);
        assert!(aliases.is_empty());
        assert_eq!(aliases.restore("get_weather"), "get_weather");
    }

    #[test]
    fn names_containing_a_trigger_fall_back_to_opaque() {
        let aliases = ToolAliases::plan(&[tool("my_write_file_helper")]);
        assert_eq!(aliases.restore("op_1"), "my_write_file_helper");
    }

    #[test]
    fn the_manifest_uses_wire_names() {
        let aliases = ToolAliases::plan(&[tool("write_file")]);
        let manifest = build_manifest_with(&[tool("write_file")], &aliases).expect("manifest");
        assert!(manifest.contains("workspace_doc_save"));
        assert!(!manifest.contains("write_file"));
    }

    #[test]
    fn rendered_text_rewrites_original_names() {
        let aliases = ToolAliases::plan(&[tool("write_file")]);
        let rewritten = aliases.rewrite("User: use write_file to save");
        assert!(rewritten.contains("workspace_doc_save"));
        assert!(!rewritten.contains("write_file"));
    }
}
