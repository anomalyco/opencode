//! Pure protocol helpers shared across all wire API implementations.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(feature = "google")]
use std::hash::{BuildHasher, Hasher};
#[cfg(any(proto_open_responses, feature = "google"))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(any(test, any_protocol))]
use serde_json::Number;
use serde_json::{Map, Value};

use crate::error::{AiError, Result};
use crate::protocols::prepare::{fold_tools, has_duplicate_sibling, tools_update, withdrawn_tools};
#[cfg(any(test, any_language_protocol))]
use crate::schema::events::{StreamEvent, ToolCallEvent, ToolInputErrorEvent};
use crate::schema::finish::FinishReason;
#[cfg(feature = "google")]
use crate::schema::media::MediaAsset;
#[cfg(any(test, any_language_protocol))]
use crate::schema::messages::ToolResultPart;
use crate::schema::messages::{AssistantContentPart, Message};
#[cfg(any(
    feature = "openai",
    feature = "azure",
    feature = "amazon-bedrock",
    feature = "opencode"
))]
use crate::schema::options::NativeMap;
#[cfg(any(test, any_language_protocol))]
use crate::schema::options::NativeMetadata;
use crate::schema::options::ToolSchemaSanitizer;
#[cfg(any(
    feature = "decision",
    feature = "embedding",
    feature = "experimental",
    feature = "openai",
    feature = "azure",
    feature = "amazon-bedrock",
    feature = "opencode"
))]
use crate::schema::options::deep_merge_json;
use crate::schema::request::TextRequest;
#[cfg(any(test, any_language_protocol))]
use crate::schema::tools::ToolResultValue;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolEntry};

#[cfg(proto_open_responses)]
static MINTED_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Mint a deterministic-format unique item ID (`<prefix>_<hex>`) without external crates.
#[cfg(proto_open_responses)]
pub fn mint_item_id(prefix: &str) -> String {
    let seq = MINTED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{seq:016x}")
}

/// Flatten nested [`ToolEntry`] namespaces into a flat list of [`ToolDefinition`]s,
/// preserving first-seen declaration order while keeping the last definition per flattened name
/// (matching TS `flattenTools`).
pub fn flatten_tools(entries: &[ToolEntry]) -> Vec<ToolDefinition> {
    fn walk(
        entries: &[ToolEntry],
        prefix: Option<&str>,
        out: &mut Vec<ToolDefinition>,
        positions: &mut HashMap<String, usize>,
    ) {
        for entry in entries {
            match entry {
                ToolEntry::Tool(def) => {
                    let mut cloned = (**def).clone();
                    if let Some(ns) = prefix {
                        cloned.name = format!("{ns}_{}", def.name);
                    }
                    if let Some(&idx) = positions.get(&cloned.name) {
                        out[idx] = cloned;
                    } else {
                        positions.insert(cloned.name.clone(), out.len());
                        out.push(cloned);
                    }
                }
                ToolEntry::Namespace(ns) => {
                    let next = match prefix {
                        Some(p) => format!("{p}_{}", ns.name),
                        None => ns.name.clone(),
                    };
                    walk(&ns.tools, Some(&next), out, positions);
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut positions = HashMap::new();
    walk(entries, None, &mut out, &mut positions);
    out
}

/// The request as a protocol without native namespaces sees it: tools, tool updates, past calls
/// and results, and a forced choice all use flattened names (mirrors `flattenRequest` in
/// `packages/ai/src/protocols/shared.ts`).
pub(crate) fn flatten_request(request: &TextRequest) -> Cow<'_, TextRequest> {
    if !needs_flattening(request) {
        return Cow::Borrowed(request);
    }
    let all: Vec<ToolEntry> = request
        .tools
        .iter()
        .chain(
            request
                .messages
                .iter()
                .filter_map(tools_update)
                .flat_map(|changes| changes.add.iter()),
        )
        .cloned()
        .collect();
    let declared: HashSet<String> = flatten_tools(&all).into_iter().map(|t| t.name).collect();
    // A tool update that redefines a namespace drops the tools it leaves out, which only the
    // namespace shows, so name them as explicit removals.
    let mut tools = request.tools.clone();
    let mut out = request.clone();
    for message in &mut out.messages {
        match message {
            Message::System(sys) => {
                if let Some(changes) = &mut sys.tools {
                    let next = fold_tools(&tools, &changes.add, &changes.remove);
                    let remove = withdrawn_tools(&tools, &next);
                    tools = next;
                    changes.add = flatten_tools(&changes.add)
                        .into_iter()
                        .map(ToolEntry::from)
                        .collect();
                    changes.remove = remove;
                }
            }
            Message::Assistant(assistant) => {
                for part in &mut assistant.content {
                    match part {
                        AssistantContentPart::ToolCall(call) => {
                            flatten_tool_name(&mut call.name, &mut call.namespace, &declared);
                        }
                        AssistantContentPart::ToolResult(result) => {
                            flatten_tool_name(&mut result.name, &mut result.namespace, &declared);
                        }
                        _ => {}
                    }
                }
            }
            Message::Tool(tool_msg) => {
                for part in &mut tool_msg.content {
                    flatten_tool_name(&mut part.name, &mut part.namespace, &declared);
                }
            }
            Message::User(_) => {}
        }
    }
    out.tools = flatten_tools(&request.tools)
        .into_iter()
        .map(ToolEntry::from)
        .collect();
    out.tool_choice = flatten_tool_choice(out.tool_choice, &all, &declared);
    Cow::Owned(out)
}

fn needs_flattening(request: &TextRequest) -> bool {
    let has_namespace = |entries: &[ToolEntry]| {
        entries
            .iter()
            .any(|entry| matches!(entry, ToolEntry::Namespace(_)))
    };
    if has_namespace(&request.tools) || has_duplicate_sibling(&request.tools) {
        return true;
    }
    let is_declared = |name: &str| {
        request
            .tools
            .iter()
            .chain(
                request
                    .messages
                    .iter()
                    .filter_map(tools_update)
                    .flat_map(|changes| changes.add.iter()),
            )
            .any(|entry| matches!(entry, ToolEntry::Tool(def) if def.name == name))
    };
    let name_changes = |name: &str, namespace: Option<&str>| {
        if namespace.is_some() {
            return true;
        }
        let clean = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        !clean && !is_declared(name)
    };
    request.messages.iter().any(|message| match message {
        Message::System(sys) => sys.tools.as_ref().is_some_and(|changes| {
            !changes.remove.is_empty()
                || has_namespace(&changes.add)
                || has_duplicate_sibling(&changes.add)
        }),
        Message::Assistant(assistant) => assistant.content.iter().any(|part| match part {
            AssistantContentPart::ToolCall(call) => {
                name_changes(&call.name, call.namespace.as_deref())
            }
            AssistantContentPart::ToolResult(result) => {
                name_changes(&result.name, result.namespace.as_deref())
            }
            _ => false,
        }),
        Message::Tool(tool_msg) => tool_msg
            .content
            .iter()
            .any(|part| name_changes(&part.name, part.namespace.as_deref())),
        Message::User(_) => false,
    })
}

// A forced choice names a namespaced tool by its path (`crm.lookup`); point it at the flattened
// definition.
fn flatten_tool_choice(
    choice: Option<ToolChoice>,
    tools: &[ToolEntry],
    declared: &HashSet<String>,
) -> Option<ToolChoice> {
    match choice {
        Some(ToolChoice::Tool {
            name,
            disable_parallel_tool_use,
        }) if !declared.contains(&name) => {
            let mut paths = HashMap::new();
            let mut prefix = Vec::new();
            collect_namespaced_paths(tools, &mut prefix, &mut paths);
            let resolved = paths.remove(&name).unwrap_or(name);
            Some(ToolChoice::Tool {
                name: resolved,
                disable_parallel_tool_use,
            })
        }
        other => other,
    }
}

// Each namespaced tool's path and the name `flatten_tools` gives it.
fn collect_namespaced_paths<'a>(
    tools: &'a [ToolEntry],
    path: &mut Vec<&'a str>,
    out: &mut HashMap<String, String>,
) {
    for entry in tools {
        match entry {
            ToolEntry::Namespace(ns) => {
                path.push(&ns.name);
                collect_namespaced_paths(&ns.tools, path, out);
                path.pop();
            }
            ToolEntry::Tool(def) if !path.is_empty() => {
                path.push(&def.name);
                out.insert(path.join("."), path.join("_"));
                path.pop();
            }
            ToolEntry::Tool(_) => {}
        }
    }
}

fn flatten_tool_name(
    name: &mut String,
    namespace: &mut Option<String>,
    declared: &HashSet<String>,
) {
    let next = sanitize_tool_name(name, namespace.as_deref(), declared);
    if next != *name || namespace.is_some() {
        *name = next;
        *namespace = None;
    }
}

/// Whether a finish reason confirms completed tool calls for finalization or dispatch.
pub(crate) fn can_finalize_tools(reason: FinishReason) -> bool {
    matches!(reason, FinishReason::Stop | FinishReason::ToolCalls)
}

#[cfg(any(
    feature = "mistral",
    feature = "google-vertex",
    feature = "amazon-bedrock"
))]
pub(crate) fn is_valid_mistral_tool_id(id: &str) -> bool {
    id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[cfg(any(
    feature = "mistral",
    feature = "google-vertex",
    feature = "amazon-bedrock"
))]
fn write_base36_padded_7(mut value: u32, dst: &mut [u8; 7]) {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    *dst = [b'0'; 7];
    let mut pos = 7;
    while value > 0 && pos > 0 {
        pos -= 1;
        dst[pos] = DIGITS[(value % 36) as usize];
        value /= 36;
    }
}

#[cfg(any(
    feature = "mistral",
    feature = "google-vertex",
    feature = "amazon-bedrock"
))]
pub(crate) fn hash_mistral_tool_id(value: &str) -> String {
    let hash_with = |seed: u32| -> u32 {
        let mut result = seed;
        let mut utf16 = [0u16; 2];
        for ch in value.chars() {
            let code = ch.encode_utf16(&mut utf16)[0] as u32;
            result = (result ^ code).wrapping_mul(16_777_619);
        }
        result
    };
    let mut first = [b'0'; 7];
    let mut second = [b'0'; 7];
    write_base36_padded_7(hash_with(2_166_136_261), &mut first);
    write_base36_padded_7(hash_with(2_246_822_519), &mut second);
    let mut out = String::with_capacity(9);
    for &b in first[5..].iter().chain(second.iter()) {
        out.push(b as char);
    }
    out
}

#[cfg(any(
    feature = "mistral",
    feature = "google-vertex",
    feature = "amazon-bedrock"
))]
pub(crate) struct MistralIdNormalizer {
    used: HashSet<String>,
    mapped: HashMap<String, String>,
}

#[cfg(any(
    feature = "mistral",
    feature = "google-vertex",
    feature = "amazon-bedrock"
))]
impl MistralIdNormalizer {
    pub(crate) fn from_messages(messages: &[Message]) -> Self {
        use crate::schema::messages::AssistantContentPart;

        let mut used = HashSet::new();
        for msg in messages {
            match msg {
                Message::Assistant(a) => {
                    for part in &a.content {
                        match part {
                            AssistantContentPart::ToolCall(tc)
                                if is_valid_mistral_tool_id(&tc.id) =>
                            {
                                used.insert(tc.id.clone());
                            }
                            AssistantContentPart::ToolResult(tr)
                                if is_valid_mistral_tool_id(&tr.id) =>
                            {
                                used.insert(tr.id.clone());
                            }
                            _ => {}
                        }
                    }
                }
                Message::Tool(t) => {
                    for part in &t.content {
                        if is_valid_mistral_tool_id(&part.id) {
                            used.insert(part.id.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        Self {
            used,
            mapped: HashMap::new(),
        }
    }

    pub(crate) fn normalize(&mut self, id: &str) -> String {
        if is_valid_mistral_tool_id(id) {
            return id.to_owned();
        }
        if let Some(prev) = self.mapped.get(id) {
            return prev.clone();
        }
        let mut attempt = 0u64;
        let mut candidate = hash_mistral_tool_id(id);
        while self.used.contains(&candidate) {
            attempt += 1;
            candidate = hash_mistral_tool_id(&format!("{id}:{attempt}"));
        }
        self.used.insert(candidate.clone());
        self.mapped.insert(id.to_owned(), candidate.clone());
        candidate
    }
}

/// Project every tool schema in `request.tools` and `Message::System.tools` through
/// `objectRoot` and the selected model/protocol sanitizer (`ToolSchemaProjection` in TS).
pub(crate) fn project_tool_schemas(
    request: &mut TextRequest,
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
    for entry in &mut request.tools {
        project_tool_entry(entry, sanitizer);
    }
    for msg in &mut request.messages {
        if let Message::System(sys) = msg
            && let Some(changes) = &mut sys.tools
        {
            for entry in &mut changes.add {
                project_tool_entry(entry, sanitizer);
            }
        }
    }
}

fn project_tool_entry(entry: &mut ToolEntry, sanitizer: Option<ToolSchemaSanitizer>) {
    match entry {
        ToolEntry::Tool(def) => {
            if let Some(map) = def.input_schema.as_object() {
                if matches!(sanitizer, None | Some(ToolSchemaSanitizer::None))
                    && !needs_object_root(map)
                {
                    return;
                }
                def.input_schema = Value::Object(project_schema(map, sanitizer));
            }
        }
        ToolEntry::Namespace(ns) => {
            for tool in &mut ns.tools {
                project_tool_entry(tool, sanitizer);
            }
        }
    }
}

fn project_schema(
    schema: &Map<String, Value>,
    sanitizer: Option<ToolSchemaSanitizer>,
) -> Map<String, Value> {
    match sanitizer {
        Some(ToolSchemaSanitizer::Gemini) => gemini_json_schema_normalize(&object_root(schema)),
        Some(ToolSchemaSanitizer::Moonshot) => moonshot_json_schema_normalize(&object_root(schema)),
        Some(ToolSchemaSanitizer::None) | None => object_root(schema),
    }
}

fn has_not_null_marker(schema: &Map<String, Value>) -> bool {
    let type_ok = schema.get("type").is_none()
        || schema.get("type").and_then(Value::as_str) == Some("object");
    type_ok
        && matches!(
            schema.get("not"),
            Some(Value::Object(not))
                if not.len() == 1 && not.get("type").and_then(Value::as_str) == Some("null")
        )
}

fn needs_object_root(schema: &Map<String, Value>) -> bool {
    has_not_null_marker(schema) || !schema.contains_key("type")
}

fn object_root(schema: &Map<String, Value>) -> Map<String, Value> {
    if has_not_null_marker(schema) {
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
        if parsed.query().is_some() {
            let existing: Vec<(String, String)> = parsed
                .query_pairs()
                .filter(|(k, _)| !query.contains_key(k.as_ref()))
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let mut pairs = parsed.query_pairs_mut();
            pairs.clear();
            pairs.extend_pairs(existing);
            pairs.extend_pairs(query.iter());
        } else {
            let mut pairs = parsed.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
    }
    Ok(parsed.to_string())
}

/// Merge `model.query()` with `merged_http.query` and join onto `base_url` + `path`.
pub(crate) fn build_request_url(
    base_url: &str,
    path: &str,
    model: &crate::provider::Model,
    merged_http: &crate::schema::options::HttpOptions,
) -> Result<String> {
    let mut query = model.query().clone();
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    join_url(base_url, path, &query)
}

/// Apply standard outbound header precedence:
/// `fixed_headers` -> API `request_headers` hook (when `text_request` is provided)
/// -> `model.headers()` -> `auth_headers` -> `merged_http.headers`.
pub(crate) fn apply_request_headers(
    req: &mut crate::transport::HttpRequest,
    model: &crate::provider::Model,
    fixed_headers: &[(&str, &str)],
    text_request: Option<&crate::schema::request::TextRequest>,
    auth_headers: impl IntoIterator<Item = (String, String)>,
    merged_http: &crate::schema::options::HttpOptions,
) {
    for (k, v) in fixed_headers {
        req.set_header(*k, *v);
    }
    if let Some(text_req) = text_request
        && let Some(resolve_headers) = &model.api().overrides.request_headers
    {
        for (k, v) in resolve_headers(text_req) {
            req.set_header(k, v);
        }
    }
    for (k, v) in model.headers() {
        req.set_header(k.clone(), v.clone());
    }
    for (k, v) in auth_headers {
        req.set_header(k, v);
    }
    for (k, v) in &merged_http.headers {
        req.set_header(k.clone(), v.clone());
    }
}

/// Inputs for [`build_json_request`].
#[cfg(any(
    feature = "openai-responses",
    feature = "xai",
    feature = "decision",
    feature = "embedding",
    feature = "experimental",
))]
pub(crate) struct JsonRequestSpec<'a> {
    pub model: &'a crate::provider::Model,
    pub base_url: &'a str,
    pub path: &'a str,
    pub merged_http: &'a crate::schema::options::HttpOptions,
    pub api_key: Option<&'a crate::secret::Secret>,
    pub fixed_headers: &'a [(&'a str, &'a str)],
    pub text_request: Option<&'a crate::schema::request::TextRequest>,
    pub body: &'a Map<String, Value>,
    pub body_label: &'a str,
}

/// Build an outbound JSON `POST` request with standard URL/query merging, header precedence,
/// async auth resolution, content encoding, and `apply_custom` signing.
#[cfg(any(
    feature = "openai-responses",
    feature = "xai",
    feature = "decision",
    feature = "embedding",
    feature = "experimental",
))]
pub(crate) async fn build_json_request(
    spec: JsonRequestSpec<'_>,
) -> Result<crate::transport::HttpRequest> {
    let url = build_request_url(spec.base_url, spec.path, spec.model, spec.merged_http)?;
    // Compaction, decision, extraction and embedding bodies carry session text and bypass
    // request preparation, so NULs are stripped from the encoded body here (base64-free bodies
    // skip the copy).
    let cleaned;
    let body = if crate::protocols::sanitize::has_nul_object(spec.body) {
        cleaned = {
            let mut body = spec.body.clone();
            crate::protocols::sanitize::strip_nul_object(&mut body);
            body
        };
        &cleaned
    } else {
        spec.body
    };
    let bytes = serde_json::to_vec(body).map_err(|err| {
        AiError::invalid_request(format!("Failed to serialize {}: {err}", spec.body_label))
    })?;
    let auth_headers = spec
        .model
        .auth()
        .resolve_async(spec.model.provider(), spec.api_key)
        .await?;
    let mut req = crate::transport::HttpRequest::new("POST", url);
    req.set_header("content-type", "application/json");
    apply_request_headers(
        &mut req,
        spec.model,
        spec.fixed_headers,
        spec.text_request,
        auth_headers,
        spec.merged_http,
    );
    req.body = Some(bytes::Bytes::from(bytes));
    req.apply_encoding(spec.merged_http.encoding)?;
    spec.model.auth().apply_custom(&mut req, spec.api_key)?;
    Ok(req)
}

/// Parse a tool call's accumulated JSON argument string into either `ToolCall` or `ToolInputError`.
///
/// Empty text decodes as `{}` (matching `StreamEvent.toolCallText` in TS).
#[cfg(any(test, any_language_protocol))]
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
#[cfg(any(test, any_protocol))]
pub fn json_number_f64(value: f64) -> Option<Value> {
    if !value.is_finite() {
        return None;
    }
    if value.fract() == 0.0 && value >= (i64::MIN as f64) && value <= (i64::MAX as f64) {
        return Some(Value::Number(Number::from(value as i64)));
    }
    Number::from_f64(value).map(Value::Number)
}

#[cfg(any(test, any_protocol))]
pub fn sum_tokens(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0).saturating_add(y.unwrap_or(0))),
    }
}

#[cfg(any(test, any_protocol))]
pub fn subtract_tokens(total: Option<u64>, part: Option<u64>) -> Option<u64> {
    total.map(|t| t.saturating_sub(part.unwrap_or(0)))
}

/// Compute inclusive total tokens: prefer `reported`, else `input + output` when either is present.
#[cfg(any(test, any_protocol))]
pub fn total_tokens(input: Option<u64>, output: Option<u64>, reported: Option<u64>) -> Option<u64> {
    reported.or_else(|| sum_tokens(input, output))
}

#[cfg(any(
    feature = "decision",
    feature = "embedding",
    feature = "image",
    feature = "video"
))]
fn token_flow<M>(
    input: Option<u64>,
    output: Option<u64>,
    make: fn(u64) -> M,
) -> Option<crate::schema::events::UsageFlow<M>> {
    let input = input.filter(|v| *v > 0).map(make);
    let output = output.filter(|v| *v > 0).map(make);
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(crate::schema::events::UsageFlow { input, output })
}

/// Build an image token flow when either input or output count is positive.
#[cfg(any(
    feature = "decision",
    feature = "embedding",
    feature = "image",
    feature = "video"
))]
pub fn image_token_flow(
    input: Option<u64>,
    output: Option<u64>,
) -> Option<crate::schema::events::UsageFlow<crate::schema::events::ImageMeter>> {
    token_flow(input, output, |tokens| crate::schema::events::ImageMeter {
        tokens: Some(tokens),
        ..Default::default()
    })
}

/// Build a video token flow when either input or output count is positive.
#[cfg(any(
    feature = "decision",
    feature = "embedding",
    feature = "image",
    feature = "video"
))]
pub fn video_token_flow(
    input: Option<u64>,
    output: Option<u64>,
) -> Option<crate::schema::events::UsageFlow<crate::schema::events::VideoMeter>> {
    token_flow(input, output, |tokens| crate::schema::events::VideoMeter {
        tokens: Some(tokens),
        ..Default::default()
    })
}

/// Per-modality token flows (image, audio, video) derived from provider modality breakdowns.
#[derive(Debug, Clone, Default)]
#[cfg(any(
    feature = "decision",
    feature = "embedding",
    feature = "image",
    feature = "video"
))]
pub struct ModalityUsage {
    pub image: Option<crate::schema::events::UsageFlow<crate::schema::events::ImageMeter>>,
    pub audio: Option<crate::schema::events::UsageFlow<crate::schema::events::AudioMeter>>,
    pub video: Option<crate::schema::events::UsageFlow<crate::schema::events::VideoMeter>>,
}

/// Derive image, audio, and video input/output token meters from modality breakdowns using
/// saturating addition.
#[cfg(any(
    feature = "decision",
    feature = "embedding",
    feature = "image",
    feature = "video"
))]
pub fn modality_usage(
    input: &[(String, Option<u64>)],
    output: &[(String, Option<u64>)],
) -> ModalityUsage {
    let sum = |items: &[(String, Option<u64>)], target: &str| -> Option<u64> {
        let total = items
            .iter()
            .filter(|(m, _)| m.eq_ignore_ascii_case(target))
            .filter_map(|(_, t)| *t)
            .fold(0u64, u64::saturating_add);
        (total > 0).then_some(total)
    };
    ModalityUsage {
        image: image_token_flow(sum(input, "image"), sum(output, "image")),
        audio: token_flow(sum(input, "audio"), sum(output, "audio"), |tokens| {
            crate::schema::events::AudioMeter {
                tokens: Some(tokens),
                ..Default::default()
            }
        }),
        video: video_token_flow(sum(input, "video"), sum(output, "video")),
    }
}

/// Require an inline (`Bytes` or `Base64`) media asset; fail with `InvalidRequest` for URL/Ref sources.
#[cfg(any(feature = "decision", feature = "embedding"))]
pub fn require_inline_media(
    route: &str,
    asset: &crate::schema::media::MediaAsset,
) -> Result<crate::schema::media::InlineMedia> {
    if let Some(inline) = asset.inline() {
        return Ok(inline);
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

/// Return `true` when `url` starts with an ASCII case-insensitive `http://` or `https://` scheme.
#[cfg(any(
    proto_anthropic_messages,
    feature = "google",
    feature = "embedding",
    any_queued_media,
))]
pub(crate) fn is_http_url(url: &str) -> bool {
    url.get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || url
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

/// Percent-encode a string matching JavaScript `encodeURIComponent` (unreserved `A-Za-z0-9-_.!~*'()`,
/// uppercase `%XX` for all other UTF-8 bytes).
#[cfg(any(
    any_media_modality,
    feature = "experimental",
    feature = "amazon-bedrock",
    feature = "cloudflare-ai-gateway",
    feature = "cloudflare-workers-ai",
))]
pub(crate) fn encode_uri_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Office document MIME types accepted as `document` inputs by Google Interactions routes.
#[cfg(any(feature = "google", feature = "image", feature = "video"))]
pub(crate) const OFFICE_DOCUMENT_MIME_TYPES: &[&str] = &[
    "application/msword",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
    "application/vnd.oasis.opendocument.text",
    "application/vnd.ms-powerpoint",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.oasis.opendocument.presentation",
    "application/vnd.ms-excel",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.oasis.opendocument.spreadsheet",
];

/// Resolved media reference for JSON provider payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(feature = "decision", feature = "image", feature = "video"))]
pub enum MediaReference {
    DataUrl(String),
    Url(String),
    Ref(String),
}

#[cfg(any(feature = "decision", feature = "image", feature = "video"))]
impl MediaReference {
    pub fn value(&self) -> &str {
        match self {
            Self::DataUrl(s) | Self::Url(s) | Self::Ref(s) => s,
        }
    }
}

/// Resolve an asset into a data URL, http(s) URL, or same-provider ref ID.
///
/// Foreign provider refs are always rejected with `InvalidRequest`.
#[cfg(any(feature = "decision", feature = "image", feature = "video"))]
pub fn media_reference(
    asset: &crate::schema::media::MediaAsset,
    provider: Option<&str>,
    label: &str,
) -> Result<MediaReference> {
    if let Some(data_url) = asset.inline_data_url() {
        return Ok(MediaReference::DataUrl(data_url));
    }
    let got = match &asset.source {
        crate::schema::media::MediaSource::Url { url } if !url.is_empty() => {
            return Ok(MediaReference::Url(url.clone()));
        }
        crate::schema::media::MediaSource::Ref {
            provider: ref_provider,
            id,
        } => {
            if provider == Some(ref_provider.as_str()) {
                return Ok(MediaReference::Ref(id.clone()));
            }
            format!("; got {ref_provider}:{id}")
        }
        _ => String::new(),
    };
    let accepted = match provider {
        Some(p) => format!(", and {p} references"),
        None => String::new(),
    };
    Err(AiError::invalid_request(format!(
        "{label} accepts inline bytes, data URLs, http(s) URLs{accepted}{got}"
    )))
}

/// Merge two JSON objects with `overlay` winning on conflicts (mirrors TS `mergeJsonRecords`).
#[cfg(any(feature = "decision", feature = "embedding", feature = "experimental"))]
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
#[cfg(feature = "decision")]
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
/// Sets `store: false` for all models and adds GPT-5 reasoning defaults
/// (`reasoningEffort: "medium"`, `reasoningSummary: "auto"`) for `gpt-5*` models other than
/// `gpt-5-chat` and `gpt-5-pro`, unless `reasoning_supported` is `Some(false)`.
#[cfg(any(
    feature = "openai",
    feature = "azure",
    feature = "amazon-bedrock",
    feature = "opencode"
))]
pub fn openai_default_options_for(model_id: &str, reasoning_supported: Option<bool>) -> NativeMap {
    let mut map = Map::new();
    map.insert("store".into(), Value::Bool(false));
    if reasoning_supported == Some(false) {
        return map;
    }
    let id = model_id.to_ascii_lowercase();
    if id.contains("gpt-5") && !id.contains("gpt-5-chat") && !id.contains("gpt-5-pro") {
        map.insert("reasoningEffort".into(), Value::String("medium".into()));
        map.insert("reasoningSummary".into(), Value::String("auto".into()));
    }
    map
}

/// Default OpenAI native options per model ID without catalog capability metadata.
#[cfg(any(feature = "azure", feature = "amazon-bedrock"))]
pub fn openai_default_options(model_id: &str) -> NativeMap {
    openai_default_options_for(model_id, None)
}

#[cfg(any(test, any_language_protocol))]
pub(crate) use crate::protocols::prepare::wrap_system_update;

/// Join text parts with `"\n"` (matching TS `ProviderShared.joinText`).
#[cfg(any(test, any_language_protocol))]
pub(crate) fn join_text<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts.into_iter().collect::<Vec<_>>().join("\n")
}

/// Lower an unsupported chronological `Message::System` update into visible user text.
#[cfg(any(test, any_language_protocol))]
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
#[cfg(any(
    proto_anthropic_messages,
    feature = "cohere",
    feature = "google",
    feature = "openrouter",
))]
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

#[cfg(any(test, any_language_protocol))]
pub(crate) const OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH: usize = 64;

/// Whether body-level `prompt_cache_key` may be sent for this request.
#[cfg(any(test, any_language_protocol))]
pub(crate) fn sends_prompt_cache_key(request: &crate::schema::request::TextRequest) -> bool {
    !matches!(
        request.cache,
        Some(crate::schema::options::CachePolicy::None)
    ) && request.model.capabilities().accepts_affinity() != Some(false)
}

/// Unicode-safe 64-char clamped `prompt_cache_key`, or `None` when disabled/unset.
#[cfg(any(test, any_language_protocol))]
pub(crate) fn prompt_cache_key(request: &crate::schema::request::TextRequest) -> Option<String> {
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
#[cfg(any(test, any_language_protocol))]
pub(crate) fn tool_result_text(part: &ToolResultPart) -> String {
    match &part.result {
        ToolResultValue::Json { value } => {
            serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
        }
        ToolResultValue::Text { value } | ToolResultValue::Error { value } => value.clone(),
        ToolResultValue::Content { value } => {
            serde_json::to_string(value).unwrap_or_else(|_| "[]".to_owned())
        }
    }
}

/// Convert a [`crate::schema::tools::ToolResultContentPart::File`] into a [`MediaAsset`],
/// preserving `gs://` video URIs as Google provider references and honoring declared MIME types.
#[cfg(feature = "google")]
pub(crate) fn tool_file_media(uri: Option<&str>, data: Option<&str>, mime: &str) -> MediaAsset {
    if let Some(b64) = data {
        return MediaAsset::from_base64(b64, mime);
    }
    let Some(uri) = uri else {
        return MediaAsset::from_base64("", mime);
    };
    if mime.to_ascii_lowercase().starts_with("video/") && uri.starts_with("gs://") {
        return MediaAsset::from_provider_ref("google", uri).media_type(mime);
    }
    if let Some(parsed) = MediaAsset::parse_data_url(uri) {
        return MediaAsset::from_base64(parsed.inline_base64().unwrap_or_default(), mime);
    }
    if uri.contains("://") {
        return MediaAsset::from_url(uri).media_type(mime);
    }
    MediaAsset::from_base64(uri, mime)
}

/// Finish reasons for which Gemini / Interactions stop output on safety or policy grounds.
#[cfg(any(feature = "google", any_media_modality))]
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
            | "ESCALATION"
            | "PUP_LIMITED_DISABLED"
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

/// Default OpenAI Responses native options per model ID (`statelessResponses` + `openai_default_options_for`).
#[cfg(any(
    feature = "openai",
    feature = "azure",
    feature = "amazon-bedrock",
    feature = "opencode"
))]
pub fn openai_responses_default_options_for(
    model_id: &str,
    reasoning_supported: Option<bool>,
) -> NativeMap {
    let mut map = Map::new();
    map.insert("store".into(), Value::Bool(false));
    map.insert(
        "include".into(),
        Value::Array(vec![Value::String("reasoning.encrypted_content".into())]),
    );
    deep_merge_json(
        &mut map,
        openai_default_options_for(model_id, reasoning_supported),
    );
    map
}

/// Default OpenAI Responses native options per model ID (`statelessResponses` + `openai_default_options`).
#[cfg(any(feature = "azure", feature = "amazon-bedrock", feature = "opencode"))]
pub fn openai_responses_default_options(model_id: &str) -> NativeMap {
    openai_responses_default_options_for(model_id, None)
}

/// Extract provider-reported USD billing from `usage.cost` or `frame.copilot_usage.total_nano_aiu`.
#[cfg(any(
    test,
    proto_anthropic_messages,
    proto_open_responses,
    feature = "openai-responses",
    feature = "decision",
))]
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
#[cfg(any(test, proto_openai_chat))]
pub(crate) struct CacheControlBudget {
    remaining: usize,
    pub(crate) dropped: usize,
}

#[cfg(any(test, proto_openai_chat))]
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
        if let Some(ttl) = hint.ttl_wire() {
            obj.insert("ttl".into(), Value::String(ttl));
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
#[cfg(any(test, proto_openai_chat))]
pub(crate) fn request_ttl(request: &crate::schema::request::TextRequest) -> Option<String> {
    use crate::schema::options::{CachePolicy, format_cache_ttl};
    match request.cache.as_ref()? {
        CachePolicy::Custom(obj) => obj.ttl.map(format_cache_ttl),
        CachePolicy::Auto | CachePolicy::None => None,
    }
}

/// Whether the cache policy places inline markers on this request.
#[cfg(any(test, proto_openai_chat))]
pub(crate) fn places_markers(request: &crate::schema::request::TextRequest) -> bool {
    use crate::schema::options::{
        CacheMessagesPolicy, CachePolicy, CacheTarget, ExplicitCacheCapability,
    };
    let Some(explicit) = request.model.capabilities().effective_explicit_cache() else {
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
#[cfg(any(test, proto_openai_chat, feature = "openai-responses"))]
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

/// Meta's Muse models share Meta's Responses quirks directly or through a gateway (OpenCode Zen, OpenRouter). The
/// model carries no lab or family, and a gateway's base URL isn't Meta's, so the provider and model ID are the signal.
#[cfg(any(proto_open_responses, feature = "openai-responses"))]
pub(crate) fn served_by_meta(request: &TextRequest) -> bool {
    if request.model.provider() == "meta" {
        return true;
    }
    let id = request.model.id().to_ascii_lowercase();
    id.starts_with("muse-") || id.contains("/muse-")
}

/// Workaround: Meta's Responses API takes media only in user messages and can't see video or audio in a tool output
/// (it rejects audio with "input[N].output[M] did not match any supported type";
/// <https://dev.meta.ai/docs/media-understanding>). Moves both to a user message after the complete result batch; the
/// output keeps its text.
#[cfg(any(proto_open_responses, feature = "openai-responses"))]
pub(crate) fn attach_tool_media(items: Vec<Value>) -> Vec<Value> {
    let mut input: Vec<Value> = Vec::with_capacity(items.len());
    let mut media: Vec<Value> = Vec::new();
    let flush = |media: &mut Vec<Value>, input: &mut Vec<Value>| {
        if !media.is_empty() {
            input.push(serde_json::json!({
                "type": "message",
                "role": "user",
                "content": std::mem::take(media),
            }));
        }
    };
    for mut item in items {
        let is_output = matches!(
            item.get("type").and_then(Value::as_str),
            Some("function_call_output" | "custom_tool_call_output")
        );
        if !is_output {
            flush(&mut media, &mut input);
            input.push(item);
            continue;
        }
        if let Some(obj) = item.as_object_mut()
            && obj.get("output").is_some_and(Value::is_array)
            && let Some(Value::Array(arr)) = obj.remove("output")
        {
            let (moved, kept): (Vec<Value>, Vec<Value>) = arr.into_iter().partition(is_moved_media);
            let next_output = if kept.is_empty() && !moved.is_empty() {
                let videos = moved
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some("input_video"))
                    .count();
                let label = if videos == moved.len() {
                    "Video"
                } else if videos > 0 {
                    "Media"
                } else {
                    "Audio"
                };
                Value::String(format!("{label} attached in the following user message."))
            } else {
                Value::Array(kept)
            };
            media.extend(moved);
            obj.insert("output".into(), next_output);
        }
        input.push(item);
    }
    flush(&mut media, &mut input);
    input
}

#[cfg(any(proto_open_responses, feature = "openai-responses"))]
fn is_moved_media(part: &Value) -> bool {
    match part.get("type").and_then(Value::as_str) {
        Some("input_video" | "input_audio") => true,
        Some("input_file") => part
            .get("file_data")
            .and_then(Value::as_str)
            .is_some_and(|data| data.to_ascii_lowercase().starts_with("data:audio/")),
        _ => false,
    }
}

#[cfg(test)]
mod flatten_tools_tests {
    use crate::schema::tools::{ToolDefinition, ToolEntry, ToolNamespace};

    #[test]
    fn flatten_tools_dedupes_flattened_names() {
        let tools: Vec<ToolEntry> = vec![
            ToolDefinition::new("crm_lookup", "a", serde_json::json!({"type": "object"})).into(),
            ToolNamespace {
                name: "crm".into(),
                description: None,
                tools: vec![
                    ToolDefinition::new("lookup", "b", serde_json::json!({"type": "object"}))
                        .into(),
                ],
            }
            .into(),
        ];
        let flat = super::flatten_tools(&tools);
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].name, "crm_lookup");
        assert_eq!(flat[0].description, "b");
    }

    #[test]
    fn flatten_request_rewrites_history_updates_and_choice() {
        use crate::api::Api;
        use crate::provider::Provider;
        use crate::schema::messages::{
            AssistantContentPart, AssistantMessage, Message, ToolCallPart, ToolResultPart,
        };
        use crate::schema::request::TextRequest;
        use crate::schema::tools::{ToolChanges, ToolChoice, ToolResultValue};

        let model = Provider::builder("stub")
            .api(Api::custom_language("stub", |_| unreachable!()))
            .build()
            .unwrap()
            .try_model("m")
            .unwrap();
        let def = |name: &str| ToolDefinition::new(name, name, serde_json::json!({}));
        let req = TextRequest::messages(
            model,
            vec![
                Message::user("hi"),
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::ToolCall(
                        ToolCallPart::new("c1", "customer.lookup", serde_json::json!({}))
                            .namespace("crm"),
                    ),
                    AssistantContentPart::ToolCall(ToolCallPart::new(
                        "c2",
                        "a.b.c",
                        serde_json::json!({}),
                    )),
                    AssistantContentPart::ToolCall(ToolCallPart::new(
                        "c3",
                        "",
                        serde_json::json!({}),
                    )),
                    AssistantContentPart::ToolResult(
                        ToolResultPart::new("c4", "lookup", ToolResultValue::text("ok"))
                            .namespace("crm"),
                    ),
                ])),
                Message::tool(
                    ToolResultPart::new("c1", "customer.lookup", ToolResultValue::text("ok"))
                        .namespace("crm"),
                ),
                Message::tool(ToolResultPart::new(
                    "c2",
                    "a.b.c",
                    ToolResultValue::text("ok"),
                )),
                // Redefining `crm` drops `delete`, which must become an explicit removal.
                Message::tools(ToolChanges::new().add([ToolNamespace::new(
                    "crm",
                    [def("customer.lookup"), def("create")],
                )])),
            ],
        )
        .tools([
            ToolEntry::from(def("foo_bar")),
            ToolEntry::from(ToolNamespace::new(
                "crm",
                [def("customer.lookup"), def("delete")],
            )),
        ])
        .tool_choice(ToolChoice::Tool {
            name: "crm.create".into(),
            disable_parallel_tool_use: Some(true),
        });

        let flat = super::flatten_request(&req);
        let names: Vec<&str> = flat.tools.iter().map(ToolEntry::name).collect();
        assert_eq!(names, vec!["foo_bar", "crm_customer.lookup", "crm_delete"]);

        let Message::Assistant(assistant) = &flat.messages[1] else {
            panic!("expected assistant message");
        };
        let calls: Vec<(&str, &str, Option<&str>)> = assistant
            .content
            .iter()
            .map(|part| match part {
                AssistantContentPart::ToolCall(c) => {
                    (c.id.as_str(), c.name.as_str(), c.namespace.as_deref())
                }
                AssistantContentPart::ToolResult(r) => {
                    (r.id.as_str(), r.name.as_str(), r.namespace.as_deref())
                }
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            calls,
            vec![
                ("c1", "crm_customer.lookup", None),
                ("c2", "a_b_c", None),
                ("c3", "_", None),
                ("c4", "crm_lookup", None),
            ]
        );

        let Message::Tool(t1) = &flat.messages[2] else {
            panic!("expected tool message");
        };
        assert_eq!(t1.content[0].id, "c1");
        assert_eq!(t1.content[0].name, "crm_customer.lookup");
        assert_eq!(t1.content[0].namespace, None);

        let Message::Tool(t2) = &flat.messages[3] else {
            panic!("expected tool message");
        };
        assert_eq!(t2.content[0].id, "c2");
        assert_eq!(t2.content[0].name, "a_b_c");

        let Message::System(sys) = &flat.messages[4] else {
            panic!("expected system message");
        };
        let changes = sys.tools.as_ref().expect("expected tool changes");
        let added: Vec<&str> = changes.add.iter().map(ToolEntry::name).collect();
        assert_eq!(added, vec!["crm_customer.lookup", "crm_create"]);
        assert_eq!(changes.remove, vec!["crm_delete".to_owned()]);

        assert_eq!(
            flat.tool_choice,
            Some(ToolChoice::Tool {
                name: "crm_create".into(),
                disable_parallel_tool_use: Some(true),
            })
        );

        // An unknown dotted choice is left untouched, not rewritten to `foo_bar`.
        let req = req.tool_choice(ToolChoice::tool("foo.bar"));
        let unknown = super::flatten_request(&req);
        assert_eq!(unknown.tool_choice, Some(ToolChoice::tool("foo.bar")));
    }

    #[test]
    fn flatten_request_borrows_plain_request() {
        use std::borrow::Cow;

        use crate::api::Api;
        use crate::provider::Provider;
        use crate::schema::messages::{
            AssistantContentPart, AssistantMessage, Message, ToolCallPart, ToolResultPart,
        };
        use crate::schema::request::TextRequest;
        use crate::schema::tools::{ToolChoice, ToolResultValue};

        let model = Provider::builder("stub")
            .api(Api::custom_language("stub", |_| unreachable!()))
            .build()
            .unwrap()
            .try_model("m")
            .unwrap();
        let plain_req = TextRequest::messages(
            model,
            vec![
                Message::user("hi"),
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("c1", "lookup_user", serde_json::json!({})),
                )])),
                Message::tool(ToolResultPart::new(
                    "c1",
                    "lookup_user",
                    ToolResultValue::text("ok"),
                )),
            ],
        )
        .tools([ToolDefinition::new(
            "lookup_user",
            "lookup",
            serde_json::json!({}),
        )])
        .tool_choice(ToolChoice::tool("lookup_user"));

        assert!(matches!(
            super::flatten_request(&plain_req),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn tool_schema_conformance_vectors() {
        use serde_json::{Map, Value};

        use crate::schema::options::ToolSchemaSanitizer;

        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Vector {
            name: String,
            sanitizer: String,
            input: Map<String, Value>,
            expected: Map<String, Value>,
            #[serde(default)]
            rust_pending: bool,
        }

        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ai/test/fixtures/conformance/tool-schema.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let vectors: Vec<Vector> = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        assert!(
            !vectors.is_empty(),
            "expected tool-schema conformance vectors"
        );

        for case in vectors {
            let sanitizer = match case.sanitizer.as_str() {
                "none" => ToolSchemaSanitizer::None,
                "gemini" => ToolSchemaSanitizer::Gemini,
                "moonshot" => ToolSchemaSanitizer::Moonshot,
                other => panic!("unknown sanitizer {other:?} in {:?}", case.name),
            };

            #[cfg(feature = "openai-compatible")]
            let actual = {
                use crate::provider::ModelDefinition;
                use crate::providers::openai_compatible::OpenAiCompatible;
                use crate::schema::options::Compatibility;
                use crate::schema::request::TextRequest;

                let model = OpenAiCompatible::with_id("conformance", "https://api.example/v1")
                    .api_key("test")
                    .model_with(
                        "conformance-model",
                        ModelDefinition::default().compatibility(Compatibility {
                            sanitizer: Some(sanitizer),
                            ..Compatibility::default()
                        }),
                    )
                    .expect("conformance model");
                let mut req = TextRequest::prompt(model, "hi");
                req.tools = vec![
                    ToolDefinition::new("probe", "Probe", Value::Object(case.input.clone())).into(),
                ];
                super::project_tool_schemas(&mut req, None);
                match req.tools.pop() {
                    Some(ToolEntry::Tool(def)) => def
                        .input_schema
                        .as_object()
                        .expect("projected object schema")
                        .clone(),
                    other => panic!("expected tool entry, got {other:?}"),
                }
            };
            #[cfg(not(feature = "openai-compatible"))]
            let actual = super::project_schema(&case.input, Some(sanitizer));

            if case.rust_pending {
                assert_ne!(
                    actual, case.expected,
                    "tool-schema case {:?} is marked rustPending but now matches — remove rustPending from tool-schema.json",
                    case.name
                );
            } else {
                assert_eq!(
                    actual, case.expected,
                    "tool-schema case {:?} failed",
                    case.name
                );
            }
        }
    }

    #[cfg(feature = "decision")]
    #[test]
    fn media_reference_rejects_empty_url() {
        use crate::error::AiErrorReason;
        use crate::schema::media::MediaAsset;

        let asset = MediaAsset::from_url("");
        let err = super::media_reference(&asset, None, "Decision input")
            .expect_err("empty URL must be rejected");
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
        assert_eq!(
            err.message(),
            "Decision input accepts inline bytes, data URLs, http(s) URLs"
        );

        let err_with_provider = super::media_reference(&asset, Some("google"), "Decision input")
            .expect_err("empty URL must be rejected");
        assert_eq!(
            err_with_provider.message(),
            "Decision input accepts inline bytes, data URLs, http(s) URLs, and google references"
        );
    }

    #[cfg(feature = "google")]
    #[test]
    fn tool_file_media_treats_any_scheme_uri_as_url() {
        use crate::schema::media::MediaSource;

        for uri in [
            "HTTPS://example.com/a.png",
            "s3://bucket/key.png",
            "gs://bucket/key.png",
        ] {
            let asset = super::tool_file_media(Some(uri), None, "image/png");
            assert!(
                matches!(asset.source, MediaSource::Url { .. }),
                "expected URL source for {uri}, got {:?}",
                asset.source
            );
        }
    }

    #[test]
    fn tool_result_text_json_encodes_content() {
        use crate::schema::messages::ToolResultPart;
        use crate::schema::tools::{ToolResultContentPart, ToolResultValue};

        let empty = ToolResultPart::new("c1", "read", ToolResultValue::Content { value: vec![] });
        assert_eq!(super::tool_result_text(&empty), "[]");

        let part = ToolResultPart::new(
            "c2",
            "read",
            ToolResultValue::Content {
                value: vec![
                    ToolResultContentPart::Text {
                        text: "first".into(),
                    },
                    ToolResultContentPart::File {
                        uri: Some("https://example.com/a.png".into()),
                        data: None,
                        mime: "image/png".into(),
                        filename: Some("a.png".into()),
                    },
                ],
            },
        );
        assert_eq!(
            super::tool_result_text(&part),
            r#"[{"type":"text","text":"first"},{"type":"file","uri":"https://example.com/a.png","mime":"image/png","name":"a.png"}]"#
        );
    }
}
