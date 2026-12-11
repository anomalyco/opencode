//! Pure protocol helpers shared across all wire API implementations.

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(feature = "google")]
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Number, Value};

use crate::api::LanguageProtocol;
use crate::error::{AiError, Result};
use crate::schema::events::{StreamEvent, ToolCallEvent, ToolInputErrorEvent};
#[cfg(feature = "google")]
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, EffortPart, Message, SystemPart, ToolCallPart,
    ToolMessage, ToolResultPart,
};
use crate::schema::options::{
    NativeMetadata, NativeOptions, ReasoningEffort, ToolSchemaSanitizer, ToolUpdateKind,
    deep_merge_json,
};
use crate::schema::request::Request;
use crate::schema::tools::{
    ToolChanges, ToolDefinition, ToolEntry, ToolNamespace, ToolResultContentPart, ToolResultValue,
};

const EMPTY_TOOL_OUTPUT: &str = "(no tool output)";
const MISSING_TOOL_RESULT: &str = "Tool result missing";
static MINTED_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Mint a deterministic-format unique item ID (`<prefix>_<hex>`) without external crates.
pub fn mint_item_id(prefix: &str) -> String {
    let seq = MINTED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{seq:016x}")
}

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

/// Project every tool schema in `request.tools` and `Message::System.tools` through
/// `objectRoot` and the selected model/protocol sanitizer (`ToolSchemaProjection` in TS).
pub(crate) fn project_tool_schemas(
    request: &mut Request,
    protocol_sanitizer: Option<ToolSchemaSanitizer>,
) {
    let model_id = request.model.id();
    let sanitizer = request
        .model
        .compatibility()
        .sanitizer
        .or(protocol_sanitizer)
        .or_else(|| {
            let lower = model_id.to_ascii_lowercase();
            if lower.contains("gemini") {
                Some(ToolSchemaSanitizer::Gemini)
            } else if lower.contains("kimi") {
                Some(ToolSchemaSanitizer::Moonshot)
            } else {
                None
            }
        });

    let project_entries = |entries: Vec<ToolEntry>| -> Vec<ToolEntry> {
        entries
            .into_iter()
            .map(|e| project_tool_entry(e, sanitizer))
            .collect()
    };

    if !request.tools.is_empty() {
        let tools = std::mem::take(&mut request.tools);
        request.tools = project_entries(tools);
    }
    for msg in &mut request.messages {
        if let Message::System(sys) = msg
            && let Some(changes) = &mut sys.tools
            && !changes.add.is_empty()
        {
            let add = std::mem::take(&mut changes.add);
            changes.add = project_entries(add);
        }
    }
}

fn project_tool_entry(entry: ToolEntry, sanitizer: Option<ToolSchemaSanitizer>) -> ToolEntry {
    match entry {
        ToolEntry::Tool(mut def) => {
            def.input_schema = project_schema(&def.input_schema, sanitizer);
            ToolEntry::Tool(def)
        }
        ToolEntry::Namespace(ns) => ToolEntry::Namespace(ToolNamespace {
            name: ns.name,
            description: ns.description,
            tools: ns
                .tools
                .into_iter()
                .map(|t| project_tool_entry(t, sanitizer))
                .collect(),
        }),
    }
}

fn project_schema(
    schema: &Map<String, Value>,
    sanitizer: Option<ToolSchemaSanitizer>,
) -> Map<String, Value> {
    match sanitizer {
        Some(ToolSchemaSanitizer::Gemini) => gemini_json_schema_normalize(&object_root(schema)),
        Some(ToolSchemaSanitizer::Moonshot) => moonshot_json_schema_normalize(&object_root(schema)),
        Some(ToolSchemaSanitizer::None) | None => schema.clone(),
    }
}

fn object_root(schema: &Map<String, Value>) -> Map<String, Value> {
    let type_ok = schema.get("type").is_none()
        || schema.get("type").and_then(Value::as_str) == Some("object");
    if type_ok
        && let Some(Value::Object(not)) = schema.get("not")
        && not.len() == 1
        && not.get("type").and_then(Value::as_str) == Some("null")
    {
        let mut out = Map::new();
        out.insert("type".into(), Value::String("object".into()));
        for (k, v) in schema {
            if k != "not" {
                out.insert(k.clone(), v.clone());
            }
        }
        return out;
    }
    if schema.contains_key("type") {
        return schema.clone();
    }
    if let Some(Value::Array(any_of)) = schema.get("anyOf")
        && any_of.iter().any(|branch| {
            branch.as_object().is_some_and(|o| {
                o.len() == 1 && o.get("type").and_then(Value::as_str) == Some("object")
            })
        })
    {
        let mut out = Map::new();
        out.insert("type".into(), Value::String("object".into()));
        for (k, v) in schema {
            if k != "anyOf" {
                out.insert(k.clone(), v.clone());
            }
        }
        return out;
    }
    let mut out = Map::new();
    out.insert("type".into(), Value::String("object".into()));
    for (k, v) in schema {
        out.insert(k.clone(), v.clone());
    }
    out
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

/// Port of `GeminiJsonSchema.normalize` (`packages/ai/src/protocols/utils/gemini-json-schema.ts`).
pub(crate) fn gemini_json_schema_normalize(schema: &Map<String, Value>) -> Map<String, Value> {
    fn normalize_node(value: &Value) -> Value {
        match value {
            Value::Array(arr) => Value::Array(arr.iter().map(normalize_node).collect()),
            Value::Object(obj) => {
                let properties = obj.get("properties").and_then(Value::as_object);
                let excl_min_true =
                    obj.get("exclusiveMinimum").and_then(Value::as_bool) == Some(true);
                let excl_max_true =
                    obj.get("exclusiveMaximum").and_then(Value::as_bool) == Some(true);
                let items_is_array = obj.get("items").is_some_and(Value::is_array);
                let mut out = Map::new();
                for (key, val) in obj {
                    if SCHEMA_VALUES.contains(&key.as_str()) {
                        out.insert(key.clone(), val.clone());
                        continue;
                    }
                    if SCHEMA_MAPS.contains(&key.as_str())
                        && let Some(map) = val.as_object()
                    {
                        let mapped = map
                            .iter()
                            .map(|(k, v)| (k.clone(), normalize_node(v)))
                            .collect();
                        out.insert(key.clone(), Value::Object(mapped));
                        continue;
                    }
                    if key == "required"
                        && let Some(props) = properties
                        && let Some(arr) = val.as_array()
                    {
                        let filtered: Vec<Value> = arr
                            .iter()
                            .filter(|item| {
                                item.as_str().is_some_and(|name| props.contains_key(name))
                            })
                            .cloned()
                            .collect();
                        out.insert(key.clone(), Value::Array(filtered));
                        continue;
                    }
                    if key == "exclusiveMinimum"
                        && let Some(b) = val.as_bool()
                    {
                        if b && let Some(min) = obj.get("minimum").filter(|v| v.is_number()) {
                            out.insert(key.clone(), min.clone());
                        }
                        continue;
                    }
                    if key == "exclusiveMaximum"
                        && let Some(b) = val.as_bool()
                    {
                        if b && let Some(max) = obj.get("maximum").filter(|v| v.is_number()) {
                            out.insert(key.clone(), max.clone());
                        }
                        continue;
                    }
                    if key == "minimum" && excl_min_true {
                        continue;
                    }
                    if key == "maximum" && excl_max_true {
                        continue;
                    }
                    if key == "items"
                        && let Some(arr) = val.as_array()
                    {
                        out.insert(
                            "prefixItems".into(),
                            Value::Array(arr.iter().map(normalize_node).collect()),
                        );
                        continue;
                    }
                    if key == "additionalItems" && items_is_array {
                        out.insert("items".into(), normalize_node(val));
                        continue;
                    }
                    out.insert(key.clone(), normalize_node(val));
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }

    fn cut_loops(value: &Value, target: &str, safe: bool) -> Value {
        match value {
            Value::Array(arr) => Value::Array(
                arr.iter()
                    .map(|item| cut_loops(item, target, safe))
                    .collect(),
            ),
            Value::Object(obj) => {
                if obj.get("$ref").and_then(Value::as_str) == Some(target) && !safe {
                    return Value::Object(Map::new());
                }
                let required: Vec<&str> = obj
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let min_items_gt_zero = obj
                    .get("minItems")
                    .and_then(Value::as_f64)
                    .is_some_and(|n| n > 0.0);
                let mut out = Map::new();
                for (key, val) in obj {
                    if SCHEMA_VALUES.contains(&key.as_str()) {
                        out.insert(key.clone(), val.clone());
                    } else if key == "items" {
                        out.insert(
                            key.clone(),
                            cut_loops(val, target, safe || !min_items_gt_zero),
                        );
                    } else if key == "properties"
                        && let Some(props) = val.as_object()
                    {
                        let mapped = props
                            .iter()
                            .map(|(name, child)| {
                                let child_safe = safe || !required.contains(&name.as_str());
                                (name.clone(), cut_loops(child, target, child_safe))
                            })
                            .collect();
                        out.insert(key.clone(), Value::Object(mapped));
                    } else if SCHEMA_MAPS.contains(&key.as_str())
                        && let Some(map) = val.as_object()
                    {
                        let mapped = map
                            .iter()
                            .map(|(k, child)| (k.clone(), cut_loops(child, target, safe)))
                            .collect();
                        out.insert(key.clone(), Value::Object(mapped));
                    } else {
                        out.insert(key.clone(), cut_loops(val, target, safe));
                    }
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }

    let normalized = normalize_node(&Value::Object(schema.clone()));
    let Value::Object(mut obj) = normalized else {
        return Map::new();
    };
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(defs)) = obj.get(key).cloned() {
            let cut: Map<String, Value> = defs
                .iter()
                .map(|(name, def)| {
                    let target = format!("#/{key}/{name}");
                    (name.clone(), cut_loops(def, &target, false))
                })
                .collect();
            obj.insert(key.into(), Value::Object(cut));
        }
    }
    match cut_loops(&Value::Object(obj), "#", false) {
        Value::Object(result) => result,
        _ => Map::new(),
    }
}

pub(crate) fn moonshot_json_schema_normalize(schema: &Map<String, Value>) -> Map<String, Value> {
    fn enum_type(values: &[Value]) -> Option<Value> {
        let mut types: Vec<&'static str> = Vec::new();
        for v in values {
            let t = match v {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            };
            if !types.contains(&t) {
                types.push(t);
            }
        }
        if types.len() == 1 {
            return Some(Value::String(types[0].into()));
        }
        if types.len() == 2 && types.contains(&"null") {
            let non_null = types.into_iter().find(|t| *t != "null")?;
            return Some(Value::Array(vec![
                Value::String(non_null.into()),
                Value::String("null".into()),
            ]));
        }
        None
    }

    fn tuple_items(items: &[Value]) -> Value {
        let mut projected = items.iter().map(node);
        let Some(first) = projected.next() else {
            return Value::Object(Map::new());
        };
        let rest: Vec<Value> = projected.collect();
        if rest.is_empty() {
            return first;
        }
        let mut all = Vec::with_capacity(rest.len() + 1);
        all.push(first);
        all.extend(rest);
        let mut m = Map::new();
        m.insert("anyOf".into(), Value::Array(all));
        Value::Object(m)
    }

    fn node(value: &Value) -> Value {
        match value {
            Value::Array(arr) => Value::Array(arr.iter().map(node).collect()),
            Value::Object(obj) => {
                if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
                    let mut m = Map::new();
                    m.insert("$ref".into(), Value::String(r.to_owned()));
                    return Value::Object(m);
                }
                let mut out = Map::new();
                if !obj.contains_key("type")
                    && let Some(arr) = obj.get("enum").and_then(Value::as_array)
                    && let Some(t) = enum_type(arr)
                {
                    out.insert("type".into(), t);
                }
                let has_prefix_items = obj.get("prefixItems").is_some_and(Value::is_array);
                for (key, val) in obj {
                    if SCHEMA_VALUES.contains(&key.as_str()) {
                        out.insert(key.clone(), val.clone());
                    } else if SCHEMA_MAPS.contains(&key.as_str())
                        && let Some(map) = val.as_object()
                    {
                        let mapped = map.iter().map(|(k, v)| (k.clone(), node(v))).collect();
                        out.insert(key.clone(), Value::Object(mapped));
                    } else if key == "items" {
                        if has_prefix_items {
                            continue;
                        }
                        if let Some(arr) = val.as_array() {
                            out.insert("items".into(), tuple_items(arr));
                        } else {
                            out.insert("items".into(), node(val));
                        }
                    } else if key == "prefixItems" {
                        if let Some(arr) = val.as_array() {
                            let mut combined = arr.clone();
                            match obj.get("items") {
                                Some(item @ Value::Object(_)) => combined.push(item.clone()),
                                Some(Value::Array(rest)) => combined.extend(rest.iter().cloned()),
                                _ => {}
                            }
                            out.insert("items".into(), tuple_items(&combined));
                        } else if !obj.contains_key("items") {
                            out.insert("items".into(), Value::Object(Map::new()));
                        }
                    } else if key == "unevaluatedItems" {
                        continue;
                    } else {
                        out.insert(key.clone(), node(val));
                    }
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }

    match node(&Value::Object(schema.clone())) {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// All forceable tool names (both `ns.tool` dotted paths and `ns_tool` flattened names),
/// including tools added by mid-conversation `Message::tools(...)` markers.
pub fn forceable_tool_names(request: &Request) -> HashSet<String> {
    fn walk(entries: &[ToolEntry], path: &[&str], out: &mut HashSet<String>) {
        for entry in entries {
            match entry {
                ToolEntry::Tool(def) => {
                    if path.is_empty() {
                        out.insert(def.name.clone());
                    } else {
                        let mut parts = path.to_vec();
                        parts.push(&def.name);
                        out.insert(parts.join("."));
                        out.insert(parts.join("_"));
                    }
                }
                ToolEntry::Namespace(ns) => {
                    let mut next = path.to_vec();
                    next.push(&ns.name);
                    walk(&ns.tools, &next, out);
                }
            }
        }
    }
    let mut out = HashSet::new();
    walk(&request.tools, &[], &mut out);
    for msg in &request.messages {
        if let Message::System(sys) = msg
            && let Some(changes) = &sys.tools
        {
            walk(&changes.add, &[], &mut out);
        }
    }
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

/// Compute inclusive total tokens: prefer `reported`, else `input + output` when either is present.
pub fn total_tokens(input: Option<u64>, output: Option<u64>, reported: Option<u64>) -> Option<u64> {
    reported.or_else(|| sum_tokens(input, output))
}

/// Per-modality token count reported by Google/Gemini APIs.
#[derive(Debug, Clone)]
pub struct ModalityTokens {
    pub modality: String,
    pub tokens: Option<u64>,
}

/// Per-modality token flows (image, audio, video) derived from provider modality breakdowns.
#[derive(Debug, Clone, Default)]
pub struct ModalityUsage {
    pub image: Option<crate::schema::events::UsageFlow<crate::schema::events::ImageMeter>>,
    pub audio: Option<crate::schema::events::UsageFlow<crate::schema::events::AudioMeter>>,
    pub video: Option<crate::schema::events::UsageFlow<crate::schema::events::VideoMeter>>,
}

/// Derive image, audio, and video input/output token meters from modality breakdowns.
pub fn modality_usage(
    input: Option<&[ModalityTokens]>,
    output: Option<&[ModalityTokens]>,
) -> ModalityUsage {
    let count = |counts: Option<&[ModalityTokens]>, target: &str| -> u64 {
        counts
            .unwrap_or(&[])
            .iter()
            .filter(|item| item.modality.eq_ignore_ascii_case(target))
            .map(|item| item.tokens.unwrap_or(0))
            .sum()
    };
    let image_in = count(input, "image");
    let image_out = count(output, "image");
    let audio_in = count(input, "audio");
    let audio_out = count(output, "audio");
    let video_in = count(input, "video");
    let video_out = count(output, "video");

    ModalityUsage {
        image: (image_in > 0 || image_out > 0).then(|| crate::schema::events::UsageFlow {
            input: (image_in > 0).then_some(crate::schema::events::ImageMeter {
                tokens: Some(image_in),
                ..Default::default()
            }),
            output: (image_out > 0).then_some(crate::schema::events::ImageMeter {
                tokens: Some(image_out),
                ..Default::default()
            }),
        }),
        audio: (audio_in > 0 || audio_out > 0).then(|| crate::schema::events::UsageFlow {
            input: (audio_in > 0).then_some(crate::schema::events::AudioMeter {
                tokens: Some(audio_in),
                ..Default::default()
            }),
            output: (audio_out > 0).then_some(crate::schema::events::AudioMeter {
                tokens: Some(audio_out),
                ..Default::default()
            }),
        }),
        video: (video_in > 0 || video_out > 0).then(|| crate::schema::events::UsageFlow {
            input: (video_in > 0).then_some(crate::schema::events::VideoMeter {
                tokens: Some(video_in),
                ..Default::default()
            }),
            output: (video_out > 0).then_some(crate::schema::events::VideoMeter {
                tokens: Some(video_out),
                ..Default::default()
            }),
        }),
    }
}

/// Inline base64 + data URL extracted from a `MediaAsset`.
#[derive(Debug, Clone)]
pub struct InlineMedia {
    pub media_type: String,
    pub base64: String,
    pub data_url: String,
}

/// Require an inline (`Bytes` or `Base64`) media asset; fail with `InvalidRequest` for URL/Ref sources.
pub fn require_inline_media(
    route: &str,
    asset: &crate::schema::media::MediaAsset,
) -> Result<InlineMedia> {
    if let Some(base64) = asset.inline_base64() {
        let data_url = format!("data:{};base64,{base64}", asset.media_type);
        return Ok(InlineMedia {
            media_type: asset.media_type.clone(),
            base64,
            data_url,
        });
    }
    let kind = match &asset.source {
        crate::schema::media::MediaSource::Url { .. } => "url",
        crate::schema::media::MediaSource::Ref { .. } => "ref",
        crate::schema::media::MediaSource::Bytes { .. }
        | crate::schema::media::MediaSource::Base64 { .. } => unreachable!(),
    };
    Err(AiError::invalid_request(format!(
        "{route} requires inline media (bytes or base64); {kind} sources must be materialized first"
    )))
}

/// Wire string referencing a media asset (inline data URL, remote URL, or provider file ref).
pub fn media_reference(
    asset: &crate::schema::media::MediaAsset,
    provider: Option<&str>,
    label: &str,
) -> Result<String> {
    if let Some(data_url) = asset.inline_data_url() {
        return Ok(data_url);
    }
    match &asset.source {
        crate::schema::media::MediaSource::Url { url } => Ok(url.clone()),
        crate::schema::media::MediaSource::Ref {
            provider: ref_provider,
            id,
        } => {
            if provider.is_some_and(|expected| expected == ref_provider) {
                return Ok(id.clone());
            }
            let accepted = match provider {
                Some(p) => format!(", and {p} references"),
                None => String::new(),
            };
            Err(AiError::invalid_request(format!(
                "{label} accepts inline bytes, data URLs, http(s) URLs{accepted}; got {ref_provider}:{id}"
            )))
        }
        crate::schema::media::MediaSource::Bytes { .. }
        | crate::schema::media::MediaSource::Base64 { .. } => unreachable!(),
    }
}

/// Merge two JSON objects with `overlay` winning on conflicts (mirrors TS `mergeJsonRecords`).
pub fn merge_json_records(
    base: &Map<String, Value>,
    overlay: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let mut out = base.clone();
    if let Some(extra) = overlay {
        deep_merge_json(&mut out, extra.clone());
    }
    out
}

/// Validate that a JSON number is a valid probability in `[0.0, 1.0]`.
pub fn validate_probability(value: f64, route: &str, body: &str) -> Result<f64> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        return Ok(value);
    }
    Err(AiError::invalid_output(
        route,
        format!("Expected probability in [0, 1], got {value}"),
        Some(body.to_owned()),
    ))
}

/// Sanitize a replayed tool call/result name when it is not in the declared tool set
/// (mirrors `flattenToolName` in `packages/ai/src/protocols/shared.ts`).
pub fn sanitize_tool_name(
    name: &str,
    namespace: Option<&str>,
    declared: &std::collections::HashSet<String>,
) -> String {
    let flat = match namespace {
        Some(ns) => format!("{ns}_{name}"),
        None => name.to_owned(),
    };
    if declared.contains(&flat) {
        return flat;
    }
    let sanitized: String = flat
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "_".to_owned()
    } else {
        sanitized
    }
}

/// Default OpenAI native options per model ID (port of `packages/ai/src/providers/openai-options.ts`).
///
/// Sets `store: false` for all models and adds GPT-5 stateless reasoning defaults
/// (`reasoningEffort: "medium"`, `reasoningSummary: "auto"`, `include: ["reasoning.encrypted_content"]`)
/// for `gpt-5*` models other than `gpt-5-chat` and `gpt-5-pro`.
pub fn openai_default_options(model_id: &str) -> NativeOptions {
    let mut map = Map::new();
    map.insert("store".into(), Value::Bool(false));
    let id = model_id.to_ascii_lowercase();
    if id.contains("gpt-5") && !id.contains("gpt-5-chat") && !id.contains("gpt-5-pro") {
        map.insert("reasoningEffort".into(), Value::String("medium".into()));
        map.insert("reasoningSummary".into(), Value::String("auto".into()));
        map.insert(
            "include".into(),
            Value::Array(vec![Value::String("reasoning.encrypted_content".into())]),
        );
    }
    map
}

/// Wrap chronological system update parts in `<system-update>` with XML-escaped body text.
pub(crate) fn wrap_system_update(parts: &[SystemPart]) -> String {
    crate::protocols::prepare::wrap_system_update(parts)
}

/// Join text parts with `"\n"` (matching TS `ProviderShared.joinText`).
pub(crate) fn join_text<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts.into_iter().collect::<Vec<_>>().join("\n")
}

/// Lower an unsupported chronological `Message::System` update into visible user text.
pub(crate) fn wrapped_system_update(
    message: &crate::schema::messages::SystemMessage,
) -> crate::schema::messages::TextPart {
    crate::schema::messages::TextPart {
        text: wrap_system_update(&message.content),
        cache: message.content.last().and_then(|p| p.cache.clone()),
        native: None,
    }
}

/// Cap an explicit thinking budget at half the output limit while preserving smaller/sentinel values.
#[cfg(any(feature = "cohere", feature = "google", feature = "openrouter"))]
pub(crate) fn fit_thinking_budget(budget: i64, max_tokens: Option<u64>, minimum: i64) -> i64 {
    let Some(max) = max_tokens else {
        return budget;
    };
    let half = (max / 2).min(i64::MAX as u64) as i64;
    if budget <= half {
        return budget;
    }
    minimum.max(half)
}

pub(crate) const OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH: usize = 64;

/// Whether body-level `prompt_cache_key` may be sent for this request.
pub(crate) fn sends_prompt_cache_key(request: &crate::schema::request::Request) -> bool {
    !matches!(
        request.cache,
        Some(crate::schema::options::CachePolicy::None)
    ) && request.model.capabilities().accepts_affinity() != Some(false)
}

/// Unicode-safe 64-char clamped `prompt_cache_key`, or `None` when disabled/unset.
pub(crate) fn prompt_cache_key(request: &crate::schema::request::Request) -> Option<String> {
    if !sends_prompt_cache_key(request) {
        return None;
    }
    let affinity = request.affinity.as_deref()?;
    let count = affinity.chars().count();
    if count <= OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH {
        return Some(affinity.to_owned());
    }
    Some(
        affinity
            .chars()
            .take(OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH)
            .collect(),
    )
}

/// Format a [`ToolResultPart`] as wire text (matching `ProviderShared.toolResultText`).
pub(crate) fn tool_result_text(part: &ToolResultPart) -> String {
    use crate::schema::tools::ToolResultContentPart;
    match &part.result {
        ToolResultValue::Json { value } => {
            serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
        }
        ToolResultValue::Text { value } | ToolResultValue::Error { value } => match value {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        },
        ToolResultValue::Content { value } => value
            .iter()
            .filter_map(|item| match item {
                ToolResultContentPart::Text { text } => Some(text.as_str()),
                ToolResultContentPart::File { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Convert a [`crate::schema::tools::ToolResultContentPart::File`] into a [`MediaAsset`],
/// preserving `gs://` video URIs as Google provider references and honoring declared MIME types.
#[cfg(feature = "google")]
pub(crate) fn tool_file_media(uri: Option<&str>, data: Option<&str>, mime: &str) -> MediaAsset {
    if let Some(b64) = data {
        return MediaAsset::base64(b64, mime);
    }
    let Some(uri) = uri else {
        return MediaAsset::base64("", mime);
    };
    if mime.to_ascii_lowercase().starts_with("video/") && uri.starts_with("gs://") {
        return MediaAsset::provider_ref("google", uri, mime);
    }
    if let Some(parsed) = MediaAsset::from_data_url(uri) {
        return MediaAsset::base64(parsed.inline_base64().unwrap_or_default(), mime);
    }
    if uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("gs://") {
        return MediaAsset::url(uri, mime);
    }
    MediaAsset::base64(uri, mime)
}

/// Finish reasons for which Gemini / Interactions stop output on safety or policy grounds.
#[cfg(feature = "google")]
pub(crate) fn is_gemini_content_filtered(reason: &str) -> bool {
    matches!(
        reason,
        "IMAGE_SAFETY"
            | "RECITATION"
            | "SAFETY"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "SPII"
            | "MODEL_ARMOR"
            | "IMAGE_PROHIBITED_CONTENT"
            | "IMAGE_RECITATION"
            | "LANGUAGE"
    )
}

#[cfg(feature = "google")]
static TOOL_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generate a globally unique fallback tool-call ID (`tool_<hex>`) matching TS `/^tool_[0-9a-zA-Z]+$/`.
#[cfg(feature = "google")]
pub(crate) fn generate_tool_call_id() -> String {
    let seq = TOOL_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut h1 = std::collections::hash_map::RandomState::new().build_hasher();
    h1.write_u64(seq);
    let a = h1.finish();
    let mut h2 = std::collections::hash_map::RandomState::new().build_hasher();
    h2.write_u64(a ^ seq.rotate_left(17));
    let b = h2.finish();
    format!("tool_{a:016x}{b:016x}")
}

/// Default OpenAI Responses native options per model ID (`statelessResponses` + `openai_default_options`).
pub fn openai_responses_default_options(model_id: &str) -> NativeOptions {
    let mut map = Map::new();
    map.insert("store".into(), Value::Bool(false));
    map.insert(
        "include".into(),
        Value::Array(vec![Value::String("reasoning.encrypted_content".into())]),
    );
    deep_merge_json(&mut map, openai_default_options(model_id));
    map
}

/// Extract provider-reported USD billing from `usage.cost` or `frame.copilot_usage.total_nano_aiu`.
pub(crate) fn reported_billing(
    usage: &Map<String, Value>,
    frames: &[&Value],
) -> Option<crate::schema::events::UsageCost> {
    if let Some(cost) = usage
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        return Some(crate::schema::events::UsageCost {
            usd: cost,
            source: crate::schema::events::UsageCostSource::Provider,
        });
    }
    for frame in frames {
        if let Some(nano) = frame
            .as_object()
            .and_then(|o| o.get("copilot_usage"))
            .and_then(Value::as_object)
            .and_then(|c| c.get("total_nano_aiu"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            return Some(crate::schema::events::UsageCost {
                usd: nano / 100_000_000_000.0,
                source: crate::schema::events::UsageCostSource::Provider,
            });
        }
    }
    None
}

/// Breakpoint counter shared by cache-control emitters (max 4 per request by default).
#[derive(Debug, Clone)]
pub(crate) struct CacheControlBudget {
    remaining: usize,
    pub(crate) dropped: usize,
}

impl CacheControlBudget {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            remaining: cap,
            dropped: 0,
        }
    }

    pub(crate) fn take(
        &mut self,
        cache: Option<&crate::schema::options::CacheHint>,
    ) -> Option<Value> {
        let hint = cache?;
        if self.remaining == 0 {
            self.dropped += 1;
            return None;
        }
        self.remaining -= 1;
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("ephemeral".into()));
        if let Some(ttl) = &hint.ttl {
            obj.insert("ttl".into(), Value::String(ttl.clone()));
        }
        Some(Value::Object(obj))
    }
}

/// Inline cache markers accepted by a gateway model, keyed by the upstream its ID names.
#[cfg(any(feature = "openrouter", feature = "vercel-ai-gateway"))]
pub(crate) fn gateway_cache(
    model_id: &str,
) -> Option<crate::schema::options::ExplicitCacheCapability> {
    use crate::schema::options::{CacheTarget, ExplicitCacheCapability};
    let id = model_id.strip_prefix('~').unwrap_or(model_id);
    if id.starts_with("anthropic/") {
        return Some(ExplicitCacheCapability::All);
    }
    if id.starts_with("qwen/") || id.starts_with("alibaba/qwen") {
        return Some(ExplicitCacheCapability::Configured {
            max_breakpoints: None,
            targets: Some(vec![CacheTarget::System, CacheTarget::Messages]),
        });
    }
    None
}

/// Requested cache lifetime for routes that send it as a request-level option instead of inline markers.
pub(crate) fn request_ttl(request: &crate::schema::request::Request) -> Option<&str> {
    use crate::schema::options::CachePolicy;
    match request.cache.as_ref()? {
        CachePolicy::Custom(obj) => obj.ttl.as_deref(),
        CachePolicy::Auto | CachePolicy::None => None,
    }
}

/// Whether the cache policy places inline markers on this request.
pub(crate) fn places_markers(request: &crate::schema::request::Request) -> bool {
    use crate::schema::options::{
        CacheMessagesPolicy, CachePolicy, CacheTarget, ExplicitCacheCapability,
    };
    let Some(explicit) = request.model.capabilities().explicit_cache.as_ref() else {
        return false;
    };
    let (mut tools, mut system, mut messages) = match &request.cache {
        Some(CachePolicy::None) => return false,
        None | Some(CachePolicy::Auto) => (true, true, true),
        Some(CachePolicy::Custom(obj)) => (
            obj.tools.unwrap_or(true),
            obj.system.unwrap_or(true),
            !matches!(obj.messages, Some(CacheMessagesPolicy::Disabled)),
        ),
    };
    if let ExplicitCacheCapability::Configured {
        targets: Some(targets),
        ..
    } = explicit
    {
        tools = tools && targets.contains(&CacheTarget::Tools);
        system = system && targets.contains(&CacheTarget::System);
        messages = messages && targets.contains(&CacheTarget::Messages);
    }
    tools || system || messages
}

/// Insert OpenAI request-level cache TTL (`prompt_cache_retention` for `"24h"`, else `prompt_cache_options.ttl`).
pub(crate) fn apply_openai_request_ttl(ttl: Option<&str>, body: &mut Map<String, Value>) {
    let Some(ttl) = ttl else {
        return;
    };
    if ttl == "24h" {
        body.insert(
            "prompt_cache_retention".into(),
            Value::String(ttl.to_owned()),
        );
    } else {
        let mut opts = Map::new();
        opts.insert("ttl".into(), Value::String(ttl.to_owned()));
        body.insert("prompt_cache_options".into(), Value::Object(opts));
    }
}

// =============================================================================
// Request preparation: async tools, tool history, tool updates, effort updates
// =============================================================================

/// Whether the request's protocol and model both support async tools.
pub fn async_tools_enabled(request: &Request, protocol: &dyn LanguageProtocol) -> bool {
    protocol.supports_async_tools() && request.model.capabilities().async_tools()
}

/// Whether a system message is a pure reasoning-effort update marker.
pub fn effort_update(message: &Message) -> Option<&EffortPart> {
    match message {
        Message::System(sys) if sys.content.is_empty() && sys.tools.is_none() => {
            sys.effort.as_ref()
        }
        _ => None,
    }
}

/// Whether a system message carries mid-conversation tool changes.
pub fn tools_update(message: &Message) -> Option<&ToolChanges> {
    match message {
        Message::System(sys) => sys.tools.as_ref(),
        _ => None,
    }
}

/// Whether any message marker adds a tool.
pub fn adds_tools(request: &Request) -> bool {
    request
        .messages
        .iter()
        .any(|m| tools_update(m).is_some_and(|c| !c.add.is_empty()))
}

/// Remove all reasoning-effort markers from `request.messages`.
pub fn strip_effort_updates(request: &Request) -> Request {
    let mut next = request.clone();
    next.messages.retain(|m| effort_update(m).is_none());
    next
}

/// Resolve effort updates against the requested top-level `current` effort.
pub fn resolve_effort_updates(
    request: &Request,
    current: Option<ReasoningEffort>,
) -> (Request, Option<ReasoningEffort>) {
    let updates: Vec<&EffortPart> = request.messages.iter().filter_map(effort_update).collect();
    if updates.is_empty() {
        return (request.clone(), current);
    }
    if updates.last().and_then(|u| u.effort.as_ref()) != current.as_ref() {
        return (strip_effort_updates(request), current);
    }
    let initial_effort = updates.first().and_then(|u| u.previous.clone());
    (request.clone(), initial_effort)
}

/// Fold async tool declarations and running results into ordinary calls when async tools are disabled.
pub fn apply_async_tools(request: Request, enabled: bool) -> Request {
    if enabled {
        return request;
    }
    let messages = fold_async_results(request.messages);
    let tools = strip_async_flag_entries(request.tools);
    let messages = messages
        .into_iter()
        .map(|msg| match msg {
            Message::System(mut sys) if sys.tools.is_some() => {
                if let Some(changes) = sys.tools.as_mut() {
                    changes.add = strip_async_flag_entries(std::mem::take(&mut changes.add));
                }
                Message::System(sys)
            }
            other => other,
        })
        .collect();
    Request {
        tools,
        messages,
        ..request
    }
}

fn strip_async_flag_entries(entries: Vec<ToolEntry>) -> Vec<ToolEntry> {
    entries
        .into_iter()
        .map(|entry| match entry {
            ToolEntry::Tool(mut def) => {
                def.is_async = None;
                ToolEntry::Tool(def)
            }
            ToolEntry::Namespace(mut ns) => {
                ns.tools = strip_async_flag_entries(ns.tools);
                ToolEntry::Namespace(ns)
            }
        })
        .collect()
}

fn fold_async_results(messages: Vec<Message>) -> Vec<Message> {
    let mut running = HashSet::new();
    let mut finals: HashMap<String, ToolResultPart> = HashMap::new();
    for msg in &messages {
        if let Message::Tool(tm) = msg {
            for part in &tm.content {
                if part.running == Some(true) {
                    running.insert(part.id.clone());
                } else if running.contains(&part.id) && !finals.contains_key(&part.id) {
                    finals.insert(part.id.clone(), part.clone());
                }
            }
        }
    }
    if running.is_empty() {
        return messages;
    }
    let mut placed = HashSet::new();
    let mut folded: Vec<Message> = Vec::with_capacity(messages.len());
    let mut dropped = false;
    for msg in messages {
        match msg {
            Message::Assistant(am) => {
                if dropped && let Some(Message::Assistant(prev)) = folded.last_mut() {
                    prev.content.extend(am.content);
                } else {
                    folded.push(Message::Assistant(am));
                }
                dropped = false;
            }
            Message::Tool(tm) => {
                let mut content = Vec::new();
                for part in tm.content {
                    if !running.contains(&part.id) {
                        content.push(part);
                        continue;
                    }
                    if !placed.insert(part.id.clone()) {
                        continue;
                    }
                    let mut chosen = finals.get(&part.id).cloned().unwrap_or(part);
                    chosen.running = None;
                    content.push(chosen);
                }
                if content.is_empty() {
                    dropped = true;
                } else {
                    folded.push(Message::Tool(ToolMessage { content }));
                    dropped = false;
                }
            }
            other => {
                folded.push(other);
                dropped = false;
            }
        }
    }
    folded
}

/// Normalize tool history (synthesizing missing tool results, normalizing empty tool outputs,
/// and deferring interleaved system updates until pending tool calls are answered).
pub fn normalize_tool_history(messages: Vec<Message>) -> Vec<Message> {
    let mut normalized: Vec<Message> = Vec::with_capacity(messages.len());
    let mut pending: BTreeMap<usize, ToolCallPart> = BTreeMap::new();
    let mut pending_by_id: HashMap<String, usize> = HashMap::new();
    let mut next_order = 0usize;
    let mut held: Vec<Message> = Vec::new();

    let release_held = |normalized: &mut Vec<Message>,
                        held: &mut Vec<Message>,
                        pending: &BTreeMap<usize, ToolCallPart>| {
        if pending.is_empty() {
            normalized.append(held);
        }
    };

    let append_missing = |normalized: &mut Vec<Message>,
                          held: &mut Vec<Message>,
                          pending: &mut BTreeMap<usize, ToolCallPart>,
                          pending_by_id: &mut HashMap<String, usize>| {
        if !pending.is_empty() {
            let content = pending
                .values()
                .map(|call| {
                    let mut p = ToolResultPart::new(
                        call.id.clone(),
                        call.name.clone(),
                        ToolResultValue::error(MISSING_TOOL_RESULT),
                    );
                    p.namespace = call.namespace.clone();
                    p
                })
                .collect();
            normalized.push(Message::Tool(ToolMessage { content }));
            pending.clear();
            pending_by_id.clear();
        }
        release_held(normalized, held, pending);
    };

    for msg in messages {
        match &msg {
            Message::User(_) | Message::Assistant(_) => {
                append_missing(&mut normalized, &mut held, &mut pending, &mut pending_by_id);
            }
            Message::Tool(_) => {
                if let Message::Tool(tm) = msg {
                    let content: Vec<ToolResultPart> = tm
                        .content
                        .into_iter()
                        .map(|mut part| {
                            if part.provider_executed == Some(true) {
                                return part;
                            }
                            if let Some(order) = pending_by_id.remove(&part.id)
                                && let Some(call) = pending.remove(&order)
                            {
                                part.name = call.name;
                                part.namespace = call.namespace;
                            }
                            normalize_tool_result(part)
                        })
                        .collect();
                    if !content.is_empty() {
                        normalized.push(Message::Tool(ToolMessage { content }));
                    }
                }
                release_held(&mut normalized, &mut held, &pending);
                continue;
            }
            Message::System(_) if !pending.is_empty() => {
                held.push(msg);
                continue;
            }
            Message::System(_) => {}
        }

        if let Message::Assistant(ref am) = msg {
            for part in &am.content {
                if let AssistantContentPart::ToolCall(call) = part
                    && call.provider_executed != Some(true)
                {
                    let ord = next_order;
                    next_order += 1;
                    pending_by_id.insert(call.id.clone(), ord);
                    pending.insert(ord, call.clone());
                }
            }
        }
        normalized.push(msg);
    }

    append_missing(&mut normalized, &mut held, &mut pending, &mut pending_by_id);
    normalized
}

fn normalize_tool_result(mut part: ToolResultPart) -> ToolResultPart {
    match &mut part.result {
        ToolResultValue::Text { value } if value.as_str() == Some("") => {
            *value = Value::String(EMPTY_TOOL_OUTPUT.to_owned());
        }
        ToolResultValue::Error { value } if value.as_str() == Some("") => {
            *value = Value::String(EMPTY_TOOL_OUTPUT.to_owned());
        }
        ToolResultValue::Content { value } => {
            value.retain(
                |item| !matches!(item, ToolResultContentPart::Text { text } if text.is_empty()),
            );
            if value.is_empty() {
                part.result = ToolResultValue::text(EMPTY_TOOL_OUTPUT);
            }
        }
        _ => {}
    }
    part
}

/// Apply one tool-update change: removals first, then additions replace same-named entries in place or append.
pub fn fold_tools(tools: &[ToolEntry], add: &[ToolEntry], remove: &[String]) -> Vec<ToolEntry> {
    let added_map: HashMap<&str, &ToolEntry> = add.iter().map(|t| (t.name(), t)).collect();
    let mut kept: Vec<ToolEntry> = tools
        .iter()
        .filter(|t| !remove.iter().any(|r| r == t.name()))
        .map(|t| {
            added_map
                .get(t.name())
                .map(|&a| a.clone())
                .unwrap_or_else(|| t.clone())
        })
        .collect();
    let kept_names: HashSet<String> = kept.iter().map(|t| t.name().to_owned()).collect();
    for t in add {
        if !kept_names.contains(t.name()) {
            kept.push(t.clone());
        }
    }
    kept
}

fn withdrawn_tools(before: &[ToolEntry], after: &[ToolEntry]) -> Vec<String> {
    let kept: HashSet<String> = flatten_tools(after).into_iter().map(|t| t.name).collect();
    flatten_tools(before)
        .into_iter()
        .map(|t| t.name)
        .filter(|name| !kept.contains(name))
        .collect()
}

/// Fold every `Message::tools(...)` marker into the request's top-level `tools`.
pub fn fold_tool_updates(request: Request) -> Request {
    plan_tool_updates_with(request, &[], |_| true, |_, _| true)
}

/// Plan mid-conversation tool updates according to the protocol & model capabilities.
pub fn plan_tool_updates(request: Request, protocol: &dyn LanguageProtocol) -> Request {
    let proto_kinds = protocol.tool_update_kinds();
    let supported: Vec<ToolUpdateKind> = request
        .model
        .capabilities()
        .tool_updates()
        .iter()
        .copied()
        .filter(|k| proto_kinds.contains(k))
        .collect();
    plan_tool_updates_with(
        request,
        &supported,
        |entry| protocol.tool_update_declarable(entry),
        |req, idx| protocol.tool_update_placeable(req, idx),
    )
}

fn plan_tool_updates_with(
    request: Request,
    supported: &[ToolUpdateKind],
    declarable: impl Fn(&ToolEntry) -> bool,
    placeable: impl Fn(&Request, usize) -> bool,
) -> Request {
    let changes: Vec<(usize, ToolChanges)> = request
        .messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| match m {
            Message::System(sys) => sys.tools.clone().map(|c| (i, c)),
            _ => None,
        })
        .collect();
    if changes.is_empty() {
        return request;
    }
    let first_turn = request
        .messages
        .iter()
        .position(|m| !matches!(m, Message::System(_)));

    struct Step {
        index: usize,
        native: bool,
        tools: Vec<ToolEntry>,
        changes: ToolChanges,
    }

    let mut cur_tools = request.tools.clone();
    let mut declared: HashSet<String> = cur_tools.iter().map(|t| t.name().to_owned()).collect();
    let mut steps: Vec<Step> = Vec::with_capacity(changes.len());

    for (index, change) in changes {
        let added_names: Vec<String> = change.add.iter().map(|t| t.name().to_owned()).collect();
        let removed_entries: Vec<ToolEntry> = cur_tools
            .iter()
            .filter(|t| {
                change.remove.iter().any(|r| r == t.name())
                    && !added_names.iter().any(|a| a == t.name())
            })
            .cloned()
            .collect();
        let next_tools = fold_tools(&cur_tools, &change.add, &change.remove);
        let mut kinds = Vec::new();
        if !removed_entries.is_empty() || !withdrawn_tools(&cur_tools, &next_tools).is_empty() {
            kinds.push(ToolUpdateKind::Remove);
        }
        for name in &added_names {
            if declared.contains(name) {
                kinds.push(ToolUpdateKind::Replace);
            } else {
                kinds.push(ToolUpdateKind::Add);
            }
        }
        let native = first_turn.is_some_and(|ft| index > ft)
            && kinds.iter().all(|k| supported.contains(k))
            && change.add.iter().all(&declarable)
            && removed_entries.iter().all(&declarable)
            && placeable(&request, index);
        for name in added_names {
            declared.insert(name);
        }
        let effective_remove = removed_entries
            .into_iter()
            .map(|t| t.name().to_owned())
            .collect();
        steps.push(Step {
            index,
            native,
            tools: next_tools.clone(),
            changes: ToolChanges {
                add: change.add,
                remove: effective_remove,
            },
        });
        cur_tools = next_tools;
    }

    let cut = steps.iter().rposition(|s| !s.native);
    let final_tools = cut
        .map(|i| steps[i].tools.clone())
        .unwrap_or_else(|| request.tools.clone());
    let start_kept = cut.map(|i| i + 1).unwrap_or(0);
    let kept: HashMap<usize, ToolChanges> = steps[start_kept..]
        .iter()
        .map(|s| (s.index, s.changes.clone()))
        .collect();

    let mut next_messages = Vec::with_capacity(request.messages.len());
    for (idx, msg) in request.messages.into_iter().enumerate() {
        match msg {
            Message::System(mut sys) if sys.tools.is_some() => {
                if let Some(ch) = kept.get(&idx)
                    && (!ch.add.is_empty() || !ch.remove.is_empty())
                {
                    sys.tools = Some(ch.clone());
                    next_messages.push(Message::System(sys));
                } else if !sys.content.is_empty() || sys.effort.is_some() {
                    sys.tools = None;
                    next_messages.push(Message::System(sys));
                }
            }
            other => next_messages.push(other),
        }
    }

    Request {
        tools: final_tools,
        messages: next_messages,
        ..request
    }
}

/// Apply canonical request preparation (async tool folding, tool history normalization,
/// sampling knob capability filtering, tool update planning, and effort update filtering).
pub fn prepare_request(request: &Request, protocol: &dyn LanguageProtocol) -> Request {
    let mut resolved = request.clone();
    // Merge model native defaults under caller native options.
    if !request.model.native_defaults().is_empty() {
        let mut effective = request.model.native_defaults().clone();
        deep_merge_json(&mut effective, request.native.clone());
        resolved.native = effective;
    }
    // Drop sampling knobs that the bundled catalog marks unsupported.
    let caps = resolved.model.capabilities();
    if caps.temperature == Some(false) {
        resolved.temperature = None;
    }
    if caps.top_p == Some(false) {
        resolved.top_p = None;
    }
    if caps.top_k == Some(false) {
        resolved.top_k = None;
    }

    let async_enabled = async_tools_enabled(&resolved, protocol);
    resolved = apply_async_tools(resolved, async_enabled);
    resolved.messages = normalize_tool_history(resolved.messages);
    resolved = plan_tool_updates(resolved, protocol);
    if !protocol.supports_effort_updates(&resolved) {
        resolved = strip_effort_updates(&resolved);
    }
    resolved
}

/// Helper to construct an [`AssistantMessage`] with a single text part (re-exported for protocols).
pub fn assistant_text_message(text: String) -> AssistantMessage {
    AssistantMessage::new(vec![AssistantContentPart::Text(
        crate::schema::messages::TextPart::new(text),
    )])
}
