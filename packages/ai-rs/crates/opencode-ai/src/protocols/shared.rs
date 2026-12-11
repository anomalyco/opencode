//! Pure protocol helpers shared across all wire API implementations.

use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

use crate::error::{AiError, Result};
use crate::schema::events::{StreamEvent, ToolCallEvent, ToolInputErrorEvent};
use crate::schema::options::{NativeMetadata, NativeOptions, deep_merge_json};
use crate::schema::tools::{ToolDefinition, ToolEntry};

/// Merge unknown `native` keys under the protocol-encoded request body (`Protocol.withNative`).
///
/// Keys listed in `typed_keys` are owned by the protocol's encoder and are not copied blindly;
/// every other key in `native` passes through unchanged to the provider wire body.
pub fn with_native(
    encoded: Map<String, Value>,
    native: &NativeOptions,
    typed_keys: &[&str],
    native_field: Option<&str>,
) -> Map<String, Value> {
    if native.is_empty() {
        return encoded;
    }
    let mut extras = Map::new();
    for (k, v) in native {
        if !typed_keys.contains(&k.as_str()) {
            extras.insert(k.clone(), v.clone());
        }
    }
    if extras.is_empty() {
        return encoded;
    }
    if let Some(field) = native_field {
        let mut out = encoded;
        let mut merged = extras;
        if let Some(Value::Object(existing)) = out.remove(field) {
            deep_merge_json(&mut merged, existing);
        }
        out.insert(field.to_owned(), Value::Object(merged));
        return out;
    }
    // Unknown native keys merge under the protocol-built body so protocol fields win on conflicts;
    // callers wanting to override protocol fields use `http.body`.
    let mut out = extras;
    deep_merge_json(&mut out, encoded);
    out
}

/// Flatten nested [`ToolEntry`] namespaces into a flat list of [`ToolDefinition`]s,
/// preserving declaration order for prompt-cache stability.
pub fn flatten_tools(entries: &[ToolEntry]) -> Vec<ToolDefinition> {
    fn walk(entries: &[ToolEntry], prefix: Option<&str>, out: &mut Vec<ToolDefinition>) {
        for entry in entries {
            match entry {
                ToolEntry::Tool(def) => {
                    let mut cloned = (**def).clone();
                    if let Some(ns) = prefix {
                        cloned.name = format!("{ns}_{}", def.name);
                    }
                    out.push(cloned);
                }
                ToolEntry::Namespace(ns) => {
                    let next = match prefix {
                        Some(p) => format!("{p}_{}", ns.name),
                        None => ns.name.clone(),
                    };
                    walk(&ns.tools, Some(&next), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, None, &mut out);
    out
}

/// Join `base_url` and `path` cleanly and append `query` parameters.
pub fn join_url(base_url: &str, path: &str, query: &BTreeMap<String, String>) -> Result<String> {
    let base_trimmed = base_url.trim_end_matches('/');
    let path_trimmed = path.trim_start_matches('/');
    let combined = if path_trimmed.is_empty() {
        base_trimmed.to_owned()
    } else {
        format!("{base_trimmed}/{path_trimmed}")
    };
    let mut parsed = url::Url::parse(&combined).map_err(|err| {
        AiError::invalid_request(format!("Invalid request URL `{combined}`: {err}"))
    })?;
    if !query.is_empty() {
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Ok(parsed.to_string())
}

/// Parse a tool call's accumulated JSON argument string into either `ToolCall` or `ToolInputError`.
///
/// Empty text decodes as `{}` (matching `StreamEvent.toolCallText` in TS).
pub fn tool_call_from_json_text(
    id: String,
    name: String,
    namespace: Option<String>,
    raw_arguments: String,
    provider_executed: Option<bool>,
    native: Option<NativeMetadata>,
) -> StreamEvent {
    let text = if raw_arguments.is_empty() {
        "{}"
    } else {
        raw_arguments.as_str()
    };
    match serde_json::from_str::<Value>(text) {
        Ok(input) => StreamEvent::ToolCall(ToolCallEvent {
            id,
            name,
            namespace,
            input,
            provider_executed,
            native,
        }),
        Err(_) => StreamEvent::ToolInputError(ToolInputErrorEvent {
            id,
            name,
            namespace,
            raw: raw_arguments,
        }),
    }
}

/// Encode an `f64` as a JSON number using JS-compatible integer representation for whole numbers
/// (e.g. `0.0` -> `0`, `0.5` -> `0.5`).
pub fn json_number_f64(value: f64) -> Option<Value> {
    if !value.is_finite() {
        return None;
    }
    if value.fract() == 0.0 && value >= (i64::MIN as f64) && value <= (i64::MAX as f64) {
        return Some(Value::Number(Number::from(value as i64)));
    }
    Number::from_f64(value).map(Value::Number)
}

pub fn sum_tokens(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0).saturating_add(y.unwrap_or(0))),
    }
}

pub fn subtract_tokens(total: Option<u64>, part: Option<u64>) -> Option<u64> {
    total.map(|t| t.saturating_sub(part.unwrap_or(0)))
}
