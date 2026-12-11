//! Shared helpers for Tier 2 regional multi-API providers:
//! - Thinking budget fitting (`fit_thinking_budget`)
//! - Moonshot tool schema projection (`sanitize_tool_definition` / `sanitize_tool_schema`)
//! - Magic-byte media type sniffing (`detect_media_type`)
//! - Boundary parsers for strict typed dialect options

use serde_json::{Map, Value};

use crate::error::{AiError, Result};
use crate::schema::options::ToolSchemaSanitizer;
use crate::schema::tools::ToolDefinition;

/// Cap an explicit thinking budget at half of `max_tokens` (matching TS `fitThinkingBudget`).
///
/// Smaller budgets, non-positive sentinel values, and requests without `max_tokens` pass through
/// unchanged.
pub fn fit_thinking_budget(budget: i64, max_tokens: Option<u64>, minimum: i64) -> i64 {
    let Some(max_tokens) = max_tokens else {
        return budget;
    };
    let half = (max_tokens / 2) as i64;
    if budget <= half {
        budget
    } else {
        half.max(minimum)
    }
}

/// Sanitize one tool definition according to model/provider compatibility rules
/// (port of `packages/ai/src/protocols/utils/tool-schema.ts`).
pub fn sanitize_tool_definition(
    def: &ToolDefinition,
    sanitizer: Option<ToolSchemaSanitizer>,
    model_id: &str,
) -> ToolDefinition {
    ToolDefinition {
        input_schema: sanitize_tool_schema(&def.input_schema, sanitizer, model_id),
        ..def.clone()
    }
}

/// Ensure an object root and apply the effective tool schema sanitizer (e.g. Moonshot).
pub fn sanitize_tool_schema(
    schema: &Map<String, Value>,
    sanitizer: Option<ToolSchemaSanitizer>,
    model_id: &str,
) -> Map<String, Value> {
    let root = object_root(schema);
    let effective = sanitizer.unwrap_or_else(|| {
        if model_id.to_ascii_lowercase().contains("kimi") {
            ToolSchemaSanitizer::Moonshot
        } else {
            ToolSchemaSanitizer::None
        }
    });
    match effective {
        ToolSchemaSanitizer::Moonshot => match moonshot_node(&Value::Object(root)) {
            Value::Object(m) => m,
            _ => Map::new(),
        },
        ToolSchemaSanitizer::None | ToolSchemaSanitizer::Gemini => root,
    }
}

fn object_root(schema: &Map<String, Value>) -> Map<String, Value> {
    let is_untyped_or_object = schema.get("type").is_none()
        || schema.get("type").and_then(Value::as_str) == Some("object");
    if is_untyped_or_object
        && let Some(Value::Object(not)) = schema.get("not")
        && not.len() == 1
        && not.get("type").and_then(Value::as_str) == Some("null")
    {
        return std::iter::once(("type".to_owned(), Value::String("object".into())))
            .chain(
                schema
                    .iter()
                    .filter(|(k, _)| k.as_str() != "not")
                    .map(|(k, v)| (k.clone(), v.clone())),
            )
            .collect();
    }
    if schema.contains_key("type") {
        return schema.clone();
    }
    if let Some(Value::Array(branches)) = schema.get("anyOf")
        && branches.iter().any(|b| {
            b.as_object().is_some_and(|o| {
                o.len() == 1 && o.get("type").and_then(Value::as_str) == Some("object")
            })
        })
    {
        return std::iter::once(("type".to_owned(), Value::String("object".into())))
            .chain(
                schema
                    .iter()
                    .filter(|(k, _)| k.as_str() != "anyOf")
                    .map(|(k, v)| (k.clone(), v.clone())),
            )
            .collect();
    }
    std::iter::once(("type".to_owned(), Value::String("object".into())))
        .chain(schema.iter().map(|(k, v)| (k.clone(), v.clone())))
        .collect()
}

const SCHEMA_MAPS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];
const SCHEMA_VALUES: &[&str] = &["const", "default", "enum", "examples", "dependentRequired"];

fn tuple_items_schema(items: &[Value]) -> Value {
    let mut projected = items.iter().map(moonshot_node);
    match (projected.next(), projected.next()) {
        (None, _) => Value::Object(Map::new()),
        (Some(only), None) => only,
        (Some(first), Some(second)) => {
            let all: Vec<Value> = [first, second].into_iter().chain(projected).collect();
            let mut m = Map::new();
            m.insert("anyOf".into(), Value::Array(all));
            Value::Object(m)
        }
    }
}

fn enum_type(values: &[Value]) -> Option<Value> {
    let mut types: Vec<&'static str> = Vec::new();
    for ty in values.iter().map(|v| match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }) {
        if !types.contains(&ty) {
            types.push(ty);
        }
    }
    match types.as_slice() {
        [single] => Some(Value::String((*single).to_owned())),
        [a, b] if *a == "null" || *b == "null" => {
            let non_null = if *a == "null" { *b } else { *a };
            Some(Value::Array(vec![
                Value::String(non_null.to_owned()),
                Value::String("null".to_owned()),
            ]))
        }
        _ => None,
    }
}

fn moonshot_node(schema: &Value) -> Value {
    match schema {
        Value::Array(arr) => Value::Array(arr.iter().map(moonshot_node).collect()),
        Value::Object(obj) => {
            if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
                return Value::Object(
                    std::iter::once(("$ref".to_owned(), Value::String(ref_str.to_owned())))
                        .collect(),
                );
            }
            let inferred_type = (!obj.contains_key("type"))
                .then(|| {
                    obj.get("enum")
                        .and_then(Value::as_array)
                        .and_then(|e| enum_type(e))
                })
                .flatten()
                .map(|ty| ("type".to_owned(), ty));
            let has_array_prefix_items = obj.get("prefixItems").is_some_and(Value::is_array);

            let entries = obj.iter().filter_map(|(k, v)| match k.as_str() {
                key if SCHEMA_VALUES.contains(&key) => Some((k.clone(), v.clone())),
                key if SCHEMA_MAPS.contains(&key) => match v {
                    Value::Object(map_val) => Some((
                        k.clone(),
                        Value::Object(
                            map_val
                                .iter()
                                .map(|(mk, mv)| (mk.clone(), moonshot_node(mv)))
                                .collect(),
                        ),
                    )),
                    _ => Some((k.clone(), moonshot_node(v))),
                },
                "items" => {
                    if has_array_prefix_items {
                        None
                    } else if let Value::Array(arr) = v {
                        Some((k.clone(), tuple_items_schema(arr)))
                    } else {
                        Some((k.clone(), moonshot_node(v)))
                    }
                }
                "prefixItems" => match v {
                    Value::Array(prefix) => {
                        let rest: Vec<Value> = match obj.get("items") {
                            Some(item @ Value::Object(_)) => vec![item.clone()],
                            Some(Value::Array(arr)) => arr.clone(),
                            _ => Vec::new(),
                        };
                        let combined: Vec<Value> = prefix.iter().cloned().chain(rest).collect();
                        Some(("items".to_owned(), tuple_items_schema(&combined)))
                    }
                    _ if !obj.contains_key("items") => {
                        Some(("items".to_owned(), Value::Object(Map::new())))
                    }
                    _ => None,
                },
                "unevaluatedItems" => None,
                _ => Some((k.clone(), moonshot_node(v))),
            });

            Value::Object(inferred_type.into_iter().chain(entries).collect())
        }
        other => other.clone(),
    }
}

/// Sniff a media type from leading magic bytes (port of `packages/ai/src/utils/media-type.ts`).
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" {
        return match &bytes[8..12] {
            b"WEBP" => Some("image/webp"),
            b"WAVE" => Some("audio/wav"),
            b"AVI " => Some("video/x-msvideo"),
            _ => None,
        };
    }
    if bytes.len() >= 12
        && &bytes[0..4] == b"FORM"
        && (&bytes[8..12] == b"AIFF" || &bytes[8..12] == b"AIFC")
    {
        return Some("audio/aiff");
    }
    if bytes.starts_with(b"%PDF") {
        return Some("application/pdf");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        let box_len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let box_end = box_len.min(bytes.len());
        let has_compat = |target: &[u8; 4]| {
            bytes[16..box_end]
                .chunks_exact(4)
                .any(|chunk| chunk == target)
        };
        let generic = brand == b"mif1" || brand == b"msf1";
        if brand == b"avif"
            || brand == b"avis"
            || (generic && (has_compat(b"avif") || has_compat(b"avis")))
        {
            return Some("image/avif");
        }
        if generic || matches!(brand, b"heic" | b"heix" | b"hevc" | b"hevx") {
            return Some("image/heic");
        }
        if brand == b"qt  " {
            return Some("video/quicktime");
        }
        if brand == b"M4A " {
            return Some("audio/mp4");
        }
        return Some("video/mp4");
    }
    if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        let window = &bytes[4..bytes.len().min(64)];
        if window.windows(11).any(|w| w == b"\x42\x82\x88matroska") {
            return Some("video/x-matroska");
        }
        return Some("video/webm");
    }
    if bytes.len() >= 4 && &bytes[0..3] == b"ID3" && (2..=4).contains(&bytes[3]) {
        return Some("audio/mpeg");
    }
    if bytes.starts_with(b"OggS\x00") {
        if bytes.len() >= 35 && &bytes[28..35] == b"\x80theora" {
            return Some("video/ogg");
        }
        return Some("audio/ogg");
    }
    if bytes.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    None
}

// =============================================================================
// Boundary parsers for strict typed dialect options
// =============================================================================

pub fn parse_opt_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected boolean, got {other}"
        ))),
    }
}

pub fn parse_opt_i64(map: &Map<String, Value>, key: &str) -> Result<Option<i64>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_i64().map(Some).ok_or_else(|| {
            AiError::invalid_request(format!("Invalid option `{key}`: expected integer, got {n}"))
        }),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected integer, got {other}"
        ))),
    }
}

pub fn parse_opt_f64(map: &Map<String, Value>, key: &str) -> Result<Option<f64>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_f64().map(Some).ok_or_else(|| {
            AiError::invalid_request(format!("Invalid option `{key}`: expected number, got {n}"))
        }),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected number, got {other}"
        ))),
    }
}

pub fn parse_opt_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected string, got {other}"
        ))),
    }
}

pub fn parse_opt_obj<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a Map<String, Value>>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) => Ok(Some(o)),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected object, got {other}"
        ))),
    }
}
