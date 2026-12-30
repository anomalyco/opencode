//! Freeform (custom) tools for OpenAI Chat and Open Responses — port of
//! `packages/ai/src/protocols/openai-freeform.ts`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::protocols::prepare::tools_update;
use crate::protocols::shared::flatten_tools;
use crate::schema::options::{FreeformFormat, NativeMetadata};
use crate::schema::request::TextRequest;
use crate::schema::tools::{Freeform, ToolDefinition};

/// Prefix line for optional non-string parameters on a custom tool call.
pub const PREFIX: &str = "// @options:";

#[derive(Debug, Clone)]
pub struct OptionField {
    pub name: String,
    pub schema: Map<String, Value>,
    pub required: bool,
}

#[derive(Debug, Clone)]
pub struct CustomOptions {
    pub fields: Vec<OptionField>,
    pub description: String,
    pub grammar: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CustomToolSpec {
    pub field: String,
    pub format: Freeform,
    pub options: Option<CustomOptions>,
}

#[derive(Debug, Clone)]
pub struct CustomGrammar {
    pub syntax: &'static str,
    pub definition: String,
}

/// Resolve a tool definition into a custom tool spec when the model supports its freeform format.
pub fn resolve(tool: &ToolDefinition, formats: &[FreeformFormat]) -> Option<CustomToolSpec> {
    let freeform = tool.freeform.as_ref()?;
    if tool.native.is_some() {
        return None;
    }
    let field = tool.freeform_field()?;
    if !formats.contains(&freeform.format()) {
        return None;
    }
    let lark = formats.contains(&FreeformFormat::Lark);
    let required: Vec<&str> = tool
        .input_schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let props = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object);
    let fields: Vec<OptionField> = props
        .map(|map| {
            map.iter()
                .filter(|(name, _)| name.as_str() != field)
                .map(|(name, schema)| OptionField {
                    name: name.clone(),
                    schema: schema.as_object().cloned().unwrap_or_default(),
                    required: required.contains(&name.as_str()),
                })
                .collect()
        })
        .unwrap_or_default();

    if fields.is_empty() {
        return Some(CustomToolSpec {
            field,
            format: freeform.clone(),
            options: None,
        });
    }

    let rules: Vec<String> = fields
        .iter()
        .filter_map(|f| value_rule(&f.schema))
        .collect();
    if rules.len() != fields.len() || (!lark && !matches!(freeform, Freeform::Text { .. })) {
        return None;
    }

    let description = describe(&field, &fields);
    let grammar = lark.then(|| line_grammar(&fields, &rules, freeform));
    Some(CustomToolSpec {
        field,
        format: freeform.clone(),
        options: Some(CustomOptions {
            fields,
            description,
            grammar,
        }),
    })
}

/// Resolve all custom tools in `request`, including ones added mid-conversation, keyed by flattened tool name.
pub fn tools(request: &TextRequest) -> BTreeMap<String, CustomToolSpec> {
    let caps = request.model.capabilities();
    let formats = caps
        .freeform_tools
        .as_deref()
        .or_else(|| caps.tools.as_ref().and_then(|t| t.freeform.as_deref()))
        .unwrap_or(&[]);

    if formats.is_empty() {
        return BTreeMap::new();
    }
    let mut added = request
        .messages
        .iter()
        .filter_map(tools_update)
        .flat_map(|changes| changes.add.iter())
        .peekable();
    let flat = if added.peek().is_none() {
        flatten_tools(&request.tools)
    } else {
        let entries: Vec<_> = request.tools.iter().chain(added).cloned().collect();
        flatten_tools(&entries)
    };
    flat.into_iter()
        .filter_map(|tool| resolve(&tool, formats).map(|spec| (tool.name, spec)))
        .collect()
}

/// Return the grammar to send on wire, or `None` for unconstrained text.
pub fn grammar(custom: &CustomToolSpec) -> Option<CustomGrammar> {
    if let Some(opts) = &custom.options {
        return opts.grammar.as_ref().map(|definition| CustomGrammar {
            syntax: "lark",
            definition: definition.clone(),
        });
    }
    match &custom.format {
        Freeform::Text { .. } => None,
        Freeform::Regex { pattern, .. } => Some(CustomGrammar {
            syntax: "regex",
            definition: pattern.clone(),
        }),
        Freeform::Lark { grammar, .. } => Some(CustomGrammar {
            syntax: "lark",
            definition: grammar.clone(),
        }),
    }
}

/// Custom tool description, with the `@options:` header instructions appended when needed.
pub fn description(tool: &ToolDefinition, custom: &CustomToolSpec) -> String {
    match &custom.options {
        Some(opts) => format!("{}\n\n{}", tool.description, opts.description),
        None => tool.description.clone(),
    }
}

/// Encode a replayed tool-call JSON input back to raw wire text.
pub fn to_raw(custom: &CustomToolSpec, input: &Value, header: Option<&str>) -> String {
    let Some(obj) = input.as_object() else {
        return serde_json::to_string(input).unwrap_or_else(|_| "{}".to_owned());
    };
    let Some(value) = obj.get(&custom.field).and_then(Value::as_str) else {
        return serde_json::to_string(input).unwrap_or_else(|_| "{}".to_owned());
    };
    let fields = custom
        .options
        .as_ref()
        .map(|o| o.fields.as_slice())
        .unwrap_or(&[]);
    let picked = pick(fields, obj);
    let encoded_opts =
        serde_json::to_string(&Value::Object(picked)).unwrap_or_else(|_| "{}".into());
    if encoded_opts == "{}" {
        return value.to_owned();
    }
    if let Some(h) = header
        && let Some(saved) = decode_line(h)
        && serde_json::to_string(&Value::Object(pick(fields, &saved)))
            .ok()
            .as_deref()
            == Some(encoded_opts.as_str())
    {
        return format!("{h}\n{value}");
    }
    format!("{PREFIX} {encoded_opts}\n{value}")
}

/// Parse a raw custom tool call string into JSON arguments and optional preserved `@options:` header.
pub fn parse(custom: Option<&CustomToolSpec>, raw: &str) -> (String, Option<String>) {
    let field = field_name(custom);
    let Some(end) = raw.find('\n') else {
        let mut obj = Map::new();
        obj.insert(field.to_owned(), Value::String(raw.to_owned()));
        return (
            serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| "{}".into()),
            None,
        );
    };
    if custom.and_then(|c| c.options.as_ref()).is_none() || !raw.starts_with(PREFIX) {
        let mut obj = Map::new();
        obj.insert(field.to_owned(), Value::String(raw.to_owned()));
        return (
            serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| "{}".into()),
            None,
        );
    }
    let header = &raw[..end];
    let Some(mut options) = decode_line(header) else {
        return (raw.to_owned(), None);
    };
    options.insert(field.to_owned(), Value::String(raw[end + 1..].to_owned()));
    (
        serde_json::to_string(&Value::Object(options)).unwrap_or_else(|_| "{}".into()),
        Some(header.to_owned()),
    )
}

/// Opening JSON fragment `{"<field>":"` followed by the JSON-escaped first text chunk.
pub fn stream_start(custom: Option<&CustomToolSpec>, raw: &str) -> String {
    let key = serde_json::to_string(field_name(custom)).unwrap_or_else(|_| "\"input\"".into());
    format!("{{{key}:\"{}", stream_delta(raw))
}

/// Escape a raw text delta so it fits inside an open JSON string literal.
pub fn stream_delta(raw: &str) -> String {
    let encoded = serde_json::to_string(raw).unwrap_or_else(|_| "\"\"".into());
    encoded[1..encoded.len() - 1].to_owned()
}

pub const STREAM_END: &str = "\"}";

pub fn field_name(custom: Option<&CustomToolSpec>) -> &str {
    custom.map_or("input", |c| c.field.as_str())
}

/// Whether a replayed tool call keeps its server `itemId` (`fc_` vs `ctc_` must match wire type).
pub fn keeps_item_id(native: Option<&NativeMetadata>, key: &str, is_custom: bool) -> bool {
    let was_custom = native
        .and_then(|m| m.get(key))
        .and_then(|m| m.get("custom"))
        .and_then(Value::as_bool)
        == Some(true);
    was_custom == is_custom
}

fn pick(fields: &[OptionField], input: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for f in fields {
        if let Some(v) = input.get(&f.name) {
            out.insert(f.name.clone(), v.clone());
        }
    }
    out
}

fn decode_line(header: &str) -> Option<Map<String, Value>> {
    let rest = header.strip_prefix(PREFIX)?;
    serde_json::from_str::<Value>(rest.trim())
        .ok()
        .and_then(|v| v.as_object().cloned())
}

fn value_rule(schema: &Map<String, Value>) -> Option<String> {
    if let Some(arr) = schema.get("enum").and_then(Value::as_array) {
        if arr.is_empty() {
            return None;
        }
        let alts: Vec<String> = arr
            .iter()
            .map(|item| lark_string(&serde_json::to_string(item).unwrap_or_default()))
            .collect();
        return Some(format!("({})", alts.join(" | ")));
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("boolean") => Some("(\"true\" | \"false\")".into()),
        Some("number") => Some("/-?(?:0|[1-9][0-9]*)(?:\\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/".into()),
        Some("string") => {
            Some("/\"(?:[^\"\\\\\\x00-\\x1f]|\\\\[\"\\\\\\/bfnrt]|\\\\u[0-9a-fA-F]{4})*\"/".into())
        }
        Some("integer") => {
            let low = minimum(schema);
            if low >= 1.0 {
                Some("/[1-9][0-9]*/".into())
            } else if low >= 0.0 {
                Some("/0|[1-9][0-9]*/".into())
            } else {
                Some("/-?(?:0|[1-9][0-9]*)/".into())
            }
        }
        _ => None,
    }
}

fn minimum(schema: &Map<String, Value>) -> f64 {
    let m1 = schema
        .get("minimum")
        .and_then(Value::as_f64)
        .unwrap_or(f64::NEG_INFINITY);
    let m2 = schema
        .get("exclusiveMinimum")
        .and_then(Value::as_f64)
        .map(|v| v + 1.0)
        .unwrap_or(f64::NEG_INFINITY);
    m1.max(m2)
}

fn sample(schema: &Map<String, Value>) -> Value {
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        return first.clone();
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("boolean") => Value::Bool(true),
        Some("string") => Value::String("...".into()),
        _ => Value::Number((minimum(schema).max(1.0) as i64).into()),
    }
}

fn describe(field: &str, fields: &[OptionField]) -> String {
    let required: Vec<&OptionField> = fields.iter().filter(|f| f.required).collect();
    let example: Vec<&OptionField> = if !required.is_empty() {
        required.clone()
    } else {
        vec![
            fields
                .iter()
                .find(|f| f.schema.get("type").and_then(Value::as_str) == Some("boolean"))
                .unwrap_or(&fields[0]),
        ]
    };
    let mut lines = Vec::new();
    lines.push(if required.is_empty() {
        format!(
            "To set the parameters below, start with a `{PREFIX}` line holding a JSON object of them, then write `{field}` from the next line. Leave the line out to use the defaults."
        )
    } else {
        format!(
            "Start with a `{PREFIX}` line holding a JSON object of the parameters below, then write `{field}` from the next line."
        )
    });
    for f in fields {
        let ty = if let Some(arr) = f.schema.get("enum").and_then(Value::as_array) {
            let vals: Vec<String> = arr
                .iter()
                .map(|v| serde_json::to_string(v).unwrap_or_default())
                .collect();
            format!("one of {}", vals.join(", "))
        } else {
            f.schema
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned()
        };
        let req_str = if f.required { ", required" } else { "" };
        let desc = f
            .schema
            .get("description")
            .and_then(Value::as_str)
            .map(|d| format!(": {d}"))
            .unwrap_or_default();
        lines.push(format!("- `{}` ({ty}{req_str}){desc}", f.name));
    }
    lines.push("For example:".into());
    let ex_pairs: Vec<String> = example
        .iter()
        .map(|f| {
            format!(
                "{}: {}",
                serde_json::to_string(&f.name).unwrap_or_default(),
                serde_json::to_string(&sample(&f.schema)).unwrap_or_default()
            )
        })
        .collect();
    lines.push(format!("{PREFIX} {{{}}}", ex_pairs.join(", ")));
    lines.push(format!("<{field}>"));
    lines.join("\n")
}

fn line_grammar(fields: &[OptionField], rules: &[String], format: &Freeform) -> String {
    let body = match format {
        Freeform::Text { .. } => "ff_body",
        Freeform::Regex { .. } | Freeform::Lark { .. } => "fb_start",
    };
    let plain = match format {
        Freeform::Text { .. } => "ff_plain",
        Freeform::Regex { .. } | Freeform::Lark { .. } => body,
    };
    let has_req = fields.iter().any(|f| f.required);
    let pairs: Vec<String> = fields
        .iter()
        .zip(rules)
        .map(|(f, rule)| {
            let key = lark_string(&serde_json::to_string(&f.name).unwrap_or_default());
            format!("{key} \" \"* \":\" \" \"* {rule}")
        })
        .collect();
    let mut lines = vec![
        format!(
            "start: ff_line {body}{}",
            if has_req {
                String::new()
            } else {
                format!(" | {plain}")
            }
        ),
        format!(
            "ff_line: {} \" \"* \"{{\" \" \"* ff_pair (\" \"* \",\" \" \"* ff_pair)* \" \"* \"}}\" \"\\n\"",
            lark_string(PREFIX)
        ),
        format!("ff_pair: {}", pairs.join(" | ")),
    ];
    match format {
        Freeform::Text { .. } => {
            lines.push("ff_body: /[\\s\\S]+/".into());
            lines.push(format!("ff_plain: /{}/", not_starting_with(PREFIX)));
        }
        Freeform::Regex { pattern, .. } => {
            lines.push(format!("fb_start: /{}/", escape_lark_regex(pattern)));
        }
        Freeform::Lark { grammar, .. } => {
            lines.push(rename_lark_start(grammar));
        }
    }
    lines.join("\n")
}

fn lark_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn not_starting_with(prefix: &str) -> String {
    let chars: Vec<char> = prefix.chars().collect();
    let head = |end: usize| -> String { chars[..end].iter().map(|&c| escape_regex(c)).collect() };
    let differs: Vec<String> = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| format!("{}[^{}]", head(i), escape_class(c)))
        .collect();
    let shorter: Vec<String> = (1..chars.len()).map(&head).collect();
    let mut parts = vec![format!("(?:{})[\\s\\S]*", differs.join("|"))];
    parts.extend(shorter);
    parts.join("|")
}

fn escape_regex(c: char) -> String {
    if "\\^$.*+?()[]{}|/".contains(c) {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

fn escape_class(c: char) -> String {
    if "\\]^-/".contains(c) {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

fn escape_lark_regex(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut prev_backslash = false;
    for ch in pattern.chars() {
        if ch == '/' && !prev_backslash {
            out.push('\\');
        }
        out.push(ch);
        prev_backslash = ch == '\\';
    }
    out
}

fn rename_lark_start(grammar: &str) -> String {
    let mut offset = 0;
    for line in grammar.split_inclusive('\n') {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let indent_len = line.len() - trimmed.len();
        if let Some(after_start) = trimmed.strip_prefix("start")
            && after_start.trim_start_matches([' ', '\t']).starts_with(':')
        {
            let insert_at = offset + indent_len;
            let mut out = String::with_capacity(grammar.len() + 3);
            out.push_str(&grammar[..insert_at]);
            out.push_str("fb_");
            out.push_str(&grammar[insert_at..]);
            return out;
        }
        offset += line.len();
    }
    grammar.to_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::api::Api;
    use crate::provider::Provider;
    use crate::schema::messages::{Message, SystemMessage};
    use crate::schema::options::Capabilities;
    use crate::schema::tools::ToolChanges;

    const ALL_FORMATS: &[FreeformFormat] = &[
        FreeformFormat::Text,
        FreeformFormat::Lark,
        FreeformFormat::Regex,
    ];

    fn tool_with_options(format: Freeform) -> ToolDefinition {
        ToolDefinition::new(
            "run",
            "Run code",
            json!({
                "type": "object",
                "properties": {
                    "code": { "type": "string" },
                    "cwd": { "type": "string" }
                },
                "required": ["code"]
            }),
        )
        .freeform(format.field("code"))
    }

    #[test]
    fn escapes_slashes_in_plain_prefix_and_string_option_rule() {
        let spec = resolve(&tool_with_options(Freeform::text()), ALL_FORMATS).unwrap();
        let grammar = spec.options.unwrap().grammar.unwrap();
        assert!(
            grammar.contains(r#"/"(?:[^"\\\x00-\x1f]|\\["\\\/bfnrt]|\\u[0-9a-fA-F]{4})*"/"#),
            "unexpected string option rule in:\n{grammar}"
        );
        assert!(
            grammar.contains(
                r"ff_plain: /(?:[^\/]|\/[^\/]|\/\/[^ ]|\/\/ [^@]|\/\/ @[^o]|\/\/ @o[^p]|\/\/ @op[^t]|\/\/ @opt[^i]|\/\/ @opti[^o]|\/\/ @optio[^n]|\/\/ @option[^s]|\/\/ @options[^:])[\s\S]*|\/|\/\/|\/\/ |\/\/ @|\/\/ @o|\/\/ @op|\/\/ @opt|\/\/ @opti|\/\/ @optio|\/\/ @option|\/\/ @options/"
            ),
            "unexpected ff_plain rule in:\n{grammar}"
        );
    }

    #[test]
    fn regex_body_does_not_double_escape_slashes() {
        let spec = resolve(
            &tool_with_options(Freeform::regex(r"a/b\/c\\/d")),
            ALL_FORMATS,
        )
        .unwrap();
        let grammar = spec.options.unwrap().grammar.unwrap();
        assert_eq!(grammar.lines().last(), Some(r"fb_start: /a\/b\/c\\/d/"));
    }

    #[test]
    fn lark_body_renames_only_first_line_start_rule() {
        let body = "restart: \"x\"\nstarter: \"y\"\n  \tstart \t: restart\nstart: starter";
        let spec = resolve(&tool_with_options(Freeform::lark(body)), ALL_FORMATS).unwrap();
        let grammar = spec.options.unwrap().grammar.unwrap();
        let tail: Vec<_> = grammar.lines().skip(3).collect();
        assert_eq!(
            tail,
            [
                "restart: \"x\"",
                "starter: \"y\"",
                "  \tfb_start \t: restart",
                "start: starter",
            ]
        );
    }

    #[test]
    fn tools_includes_mid_conversation_additions_and_overrides() {
        let model = Provider::builder("test")
            .base_url("https://example.invalid")
            .api(Api::custom_language("test", |_| unreachable!()))
            .capabilities(Capabilities {
                freeform_tools: Some(ALL_FORMATS.to_vec()),
                ..Capabilities::default()
            })
            .build_builtin()
            .try_model("test-model")
            .unwrap();

        let schema = json!({
            "type": "object",
            "properties": { "code": { "type": "string" } },
            "required": ["code"]
        });
        let initial = ToolDefinition::new("run", "Run", schema.clone()).freeform(Freeform::text());
        let added =
            ToolDefinition::new("patch", "Patch", schema.clone()).freeform(Freeform::text());
        let replaced = ToolDefinition::new("run", "Run JSON", schema);

        let mut request = TextRequest::prompt(model, "hi");
        request.tools = vec![initial.into()];
        request.messages.push(Message::System(SystemMessage {
            content: Vec::new(),
            effort: None,
            tools: Some(ToolChanges {
                add: vec![added.into(), replaced.into()],
                remove: Vec::new(),
            }),
        }));

        let resolved = tools(&request);
        let names: Vec<&str> = resolved.keys().map(String::as_str).collect();
        assert_eq!(names, ["patch"]);
    }
}
