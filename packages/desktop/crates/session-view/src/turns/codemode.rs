//! Code Mode `execute` flattening for the New timeline
//! (`packages/session-ui/src/timeline-next/codemode.ts`, `opencode#67341`): collapses consecutive
//! identical inner tool calls into a single entry with a `count`, flattens 1..=10 collapsed calls
//! into synthetic timeline tool parts (attaching script images to the last completed flattened part
//! and surfacing uncaught script runtime errors as a script error card), and keeps 0-call,
//! streaming, or >10-call scripts as a single `Script` row.

use opencode_kit::model::{Attachment, ToolStatus};
use serde_json::{Map, Value, json};

use crate::activity::rules;
use crate::tools::strip_ansi;

/// Maximum distinct (post-dedup) inner calls to flatten into normal timeline rows. Above this
/// stays a `Script` row (`FLATTEN_THRESHOLD`).
pub const FLATTEN_THRESHOLD: usize = 10;

pub const CODEMODE_SEARCH_TOOL: &str = "codemode_search";
pub const CODEMODE_LLM_TOOL: &str = "codemode_llm";

/// One collapsed inner call from `metadata.toolCalls`.
#[derive(Clone, Debug, PartialEq)]
pub struct CollapsedCall {
    pub tool: String,
    pub status: ToolStatus,
    pub input: Value,
    pub count: u64,
}

/// One synthetic timeline tool part flattened out of a Code Mode `execute` call.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntheticTool {
    pub id: String,
    pub name: String,
    pub status: ToolStatus,
    pub input: Value,
    pub metadata: Value,
    pub files: Vec<Attachment>,
}

/// Splits a namespaced MCP/arbitrary tool name like `figma.get_frame` into raw namespace + method.
pub fn split_tool_namespace(name: &str) -> Option<(&str, &str)> {
    let dot = name.find('.')?;
    if dot == 0 || dot == name.len() - 1 {
        return None;
    }
    Some((&name[..dot], &name[dot + 1..]))
}

/// Reads the repeat count from a flattened tool's metadata, if > 1.
pub fn repeat_count_of(metadata: &Value) -> Option<u64> {
    metadata["repeatCount"].as_u64().filter(|&n| n > 1)
}

/// Step 1: normalize inner calls and collapse consecutive identical calls into a single entry with
/// `count` (`collapseExecuteCallsFromMetadata`).
pub fn collapse_execute_calls(metadata: &Value) -> Vec<CollapsedCall> {
    let Some(raw) = metadata["toolCalls"].as_array() else {
        return Vec::new();
    };
    let mut result: Vec<CollapsedCall> = Vec::new();
    let mut prev_key = String::new();
    for item in raw {
        let Some((tool, status, input)) = normalize_execute_call(item) else {
            continue;
        };
        let key = format!("{tool}:{}", stable_json(&input));
        if let Some(prev) = result.last_mut()
            && key == prev_key
        {
            prev.count += 1;
            prev.status = if prev.status == ToolStatus::Running || status == ToolStatus::Running {
                ToolStatus::Running
            } else {
                status
            };
            continue;
        }
        prev_key = key;
        result.push(CollapsedCall { tool, status, input, count: 1 });
    }
    result
}

/// Step 2: decide whether an `execute` tool part flattens (1..=K collapsed calls) or stays a
/// `Script` row (streaming, 0, or > K).
pub fn should_flatten(status: &ToolStatus, collapsed: &[CollapsedCall]) -> bool {
    *status != ToolStatus::Pending && !collapsed.is_empty() && collapsed.len() <= FLATTEN_THRESHOLD
}

/// Flattens an `execute` part into synthetic timeline tool parts when 1..=K collapsed calls are
/// present (`flattenExecuteParts`, `opencode#67434`). With `execute_block` (`full_codemode`),
/// every script stays one flat Execute block, so nothing flattens.
pub fn flatten_execute_parts(
    parent_id: &str,
    status: &ToolStatus,
    metadata: &Value,
    files: &[Attachment],
    script_diffs: bool,
    execute_block: bool,
) -> Option<Vec<SyntheticTool>> {
    if execute_block {
        return None;
    }
    let collapsed = collapse_execute_calls(metadata);
    if !should_flatten(status, &collapsed) {
        return None;
    }
    let has_script_files = script_diffs && rules::script_changes("execute", status, metadata).next().is_some();
    let error_text = script_runtime_error(status, metadata);
    let last_call_failed = collapsed.last().is_some_and(|c| c.status == ToolStatus::Error);
    let images: Vec<Attachment> = files.iter().filter(|f| f.mime.starts_with("image/")).cloned().collect();
    let mut parts: Vec<SyntheticTool> = Vec::with_capacity(collapsed.len() + 1);
    for (index, call) in collapsed.iter().enumerate() {
        // Successful edit/write/patch calls are represented by `metadata.files` diffs.
        if has_script_files && is_edit_tool(&call.tool) && call.status != ToolStatus::Error {
            continue;
        }
        let part_id = format!("{parent_id}:call:{index}");
        let call_error = (call.status == ToolStatus::Error).then(|| {
            if index + 1 == collapsed.len()
                && let Some(err) = &error_text
            {
                err.clone()
            } else {
                format!("{} failed", call.tool)
            }
        });
        parts.push(synthetic_tool(parent_id, part_id, call, call_error));
    }
    // Attach any image outputs from the execute call onto the last completed flattened part.
    if !images.is_empty()
        && let Some(target) = parts.iter_mut().rev().find(|p| p.status == ToolStatus::Completed)
    {
        target.files = images;
    }
    // Surface a script-level error card if the script failed outside any call (or threw after a caught error).
    if let Some(err) = error_text
        && !last_call_failed
    {
        let mut metadata = opencode_kit::model::tool_error_metadata(&err);
        if let Some(m) = metadata.as_object_mut() {
            m.insert("fromExecute".into(), Value::Bool(true));
            m.insert("sourceCallID".into(), Value::String(parent_id.to_owned()));
            m.insert("scriptError".into(), Value::Bool(true));
        }
        parts.push(SyntheticTool {
            id: format!("{parent_id}:error"),
            name: "execute".into(),
            status: ToolStatus::Error,
            input: json!({}),
            metadata,
            files: Vec::new(),
        });
    }
    Some(parts)
}

/// Resolves a flattened synthetic call (`call_index`) or script error (`None`) from parent
/// `execute` part data (`resolveExecutePart`, `opencode#67434`). Scripts flatten only without
/// `full_codemode`, where no call is deduplicated against `metadata.files`.
pub fn resolve_execute_part(
    parent_id: &str,
    status: &ToolStatus,
    metadata: &Value,
    files: &[Attachment],
    call_index: Option<u32>,
    _script_diffs: bool,
) -> Option<SyntheticTool> {
    let target_id = match call_index {
        Some(idx) => format!("{parent_id}:call:{idx}"),
        None => format!("{parent_id}:error"),
    };
    flatten_execute_parts(parent_id, status, metadata, files, false, false)?
        .into_iter()
        .find(|p| p.id == target_id)
}

/// Compact structural signature for an `execute` part's flattening state
/// (`executeFlattenedSignature`, `packages/session-ui/src/timeline-next/codemode.ts:203-211`):
/// changes only when the projected row structure changes (new distinct call or status flip),
/// never when a polling loop increments `×N` or a `> K` fan-out loop adds more calls.
pub fn execute_flattened_signature(
    parent_id: &str,
    status: &ToolStatus,
    metadata: &Value,
    files: &[Attachment],
    script_diffs: bool,
    execute_block: bool,
) -> String {
    let Some(parts) = flatten_execute_parts(parent_id, status, metadata, files, script_diffs, execute_block) else {
        return "script".into();
    };
    let mut sig = String::from("flat:");
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            sig.push('|');
        }
        let st = match part.status {
            ToolStatus::Pending => "p",
            ToolStatus::Running => "r",
            ToolStatus::Completed => "c",
            ToolStatus::Error => "e",
        };
        sig.push_str(&part.id);
        sig.push(':');
        sig.push_str(&part.name);
        sig.push(':');
        sig.push_str(st);
    }
    sig
}

/// Extracts a concise script-level runtime error message if the execute call failed (not user-stopped).
pub fn script_runtime_error(status: &ToolStatus, metadata: &Value) -> Option<String> {
    if rules::stopped(status, metadata) {
        return None;
    }
    if *status != ToolStatus::Error && metadata["error"].as_bool() != Some(true) {
        return None;
    }
    let raw = (*status == ToolStatus::Error)
        .then(|| opencode_kit::model::tool_error(metadata))
        .flatten()
        .or_else(|| opencode_kit::model::tool_output(status, metadata))?;
    let clean = strip_ansi(raw);
    let trimmed = clean.trim_start().strip_prefix("Error:").unwrap_or(&clean).trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn synthetic_tool(parent_id: &str, part_id: String, call: &CollapsedCall, call_error: Option<String>) -> SyntheticTool {
    let mut metadata = match call_error {
        Some(err) => opencode_kit::model::tool_error_metadata(&err),
        None => json!({}),
    };
    if let Some(m) = metadata.as_object_mut() {
        m.insert("fromExecute".into(), Value::Bool(true));
        m.insert("sourceCallID".into(), Value::String(parent_id.to_owned()));
        if call.count > 1 {
            m.insert("repeatCount".into(), Value::Number(call.count.into()));
        }
        if call.tool == "subagent" && call.status == ToolStatus::Completed {
            m.insert("status".into(), Value::String("completed".into()));
        }
    }
    SyntheticTool {
        id: part_id,
        name: call.tool.clone(),
        status: call.status.clone(),
        input: call.input.clone(),
        metadata,
        files: Vec::new(),
    }
}

fn normalize_execute_call(raw: &Value) -> Option<(String, ToolStatus, Value)> {
    let obj = raw.as_object()?;
    let tool = obj.get("tool")?.as_str()?;
    let status = match obj.get("status")?.as_str()? {
        "running" => ToolStatus::Running,
        "completed" => ToolStatus::Completed,
        "error" => ToolStatus::Error,
        _ => return None,
    };
    let input = obj.get("input").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    if tool == "Bun" {
        let method = input["method"].as_str();
        return Some(match method {
            Some("file") => ("read".into(), status, pick_json(&input, &["path"])),
            Some("write") => ("write".into(), status, pick_json(&input, &["path"])),
            Some("Glob" | "glob") => {
                let mut m = Map::new();
                if let Some(pat) = input.get("pattern").or_else(|| input.get("path")).filter(|v| !v.is_null()) {
                    m.insert("pattern".into(), pat.clone());
                }
                ("glob".into(), status, Value::Object(m))
            }
            Some(m) => (format!("Bun.{m}"), status, input),
            None => ("Bun".into(), status, input),
        });
    }
    if tool == "fetch" {
        return Some(("webfetch".into(), status, pick_json(&input, &["url", "method"])));
    }
    if tool == "search" {
        return Some((CODEMODE_SEARCH_TOOL.into(), status, input));
    }
    if tool == "agent" {
        let label = input["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let prompt = input["prompt"].as_str().map(first_line).filter(|s| !s.is_empty());
        let mut agent_input = input;
        if let Some(desc) = label.or(prompt)
            && let Some(m) = agent_input.as_object_mut()
        {
            m.insert("description".into(), Value::String(desc));
        }
        return Some(("subagent".into(), status, agent_input));
    }
    if tool == "llm" {
        return Some((CODEMODE_LLM_TOOL.into(), status, input));
    }
    Some((rules::current_name(tool).to_owned(), status, input))
}

fn is_edit_tool(name: &str) -> bool {
    matches!(name, "edit" | "write" | "patch")
}

fn first_line(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() > 120 {
        let prefix: String = line.chars().take(119).collect();
        format!("{prefix}\u{2026}")
    } else {
        line.to_owned()
    }
}

fn pick_json(input: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    if let Some(obj) = input.as_object() {
        for &k in keys {
            if let Some(v) = obj.get(k) {
                out.insert(k.to_owned(), v.clone());
            }
        }
    }
    Value::Object(out)
}

fn stable_json(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(stable_json).collect();
            format!("[{}]", inner.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let inner: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), stable_json(&map[k])))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Computes in-group Output placement for flat `execute` calls under `full_codemode`
/// (`packages/session-ui/src/timeline/script-output.ts:57-65`, `opencode#67434`): when a script's
/// file changes follow it directly inside the group, its Output row moves after its last change.
pub fn script_output_for_steps<'a>(steps: &[super::Step<'a>], flat: bool) -> crate::tools::script::OutputPlacement<'a> {
    let mut out = crate::tools::script::OutputPlacement::default();
    if !flat {
        return out;
    }
    for (i, st) in steps.iter().enumerate() {
        let super::Step::Tool { id, name: "execute", status, input, metadata, .. } = st else { continue };
        let mut last: Option<(&str, &str, usize)> = None;
        for next in &steps[i + 1..] {
            match next {
                super::Step::Change { msg, script, index, .. } if *script == *id => last = Some((*msg, *script, *index)),
                _ => break,
            }
        }
        if let Some((msg, script, index)) = last {
            let call = crate::tools::Call { id, name: "execute", status, input, metadata };
            out.after_changes.insert(*id);
            out.output_after.insert(crate::tools::script::change_id(msg, script, index), (*id, crate::tools::script_output_text(&call)));
        }
    }
    out
}

/// Computes cross-block Output placement across top-level `blocks` in the New timeline
/// (`changesAfter`, `packages/session-ui/src/timeline/script-output.ts:75-95`, `opencode#67434`):
/// only when a standalone `Calls::One` `execute` row is followed directly by a `Calls::Files` row
/// starting with that script's own changes.
pub fn script_output_for_blocks<'a>(blocks: &[super::Block<'a>], flat: bool) -> crate::tools::script::OutputPlacement<'a> {
    let mut out = crate::tools::script::OutputPlacement::default();
    if !flat {
        return out;
    }
    for (i, b) in blocks.iter().enumerate() {
        let super::Block::Calls { kind: super::Calls::One, steps, .. } = b else { continue };
        let Some(super::Step::Tool { id, name: "execute", status, input, metadata, .. }) = steps.first() else { continue };
        let Some(super::Block::Calls { kind: super::Calls::Files, steps: next_steps, .. }) = blocks.get(i + 1) else { continue };
        let mut last: Option<(&str, &str, usize)> = None;
        for next in next_steps {
            match next {
                super::Step::Change { msg, script, index, .. } if *script == *id => last = Some((*msg, *script, *index)),
                _ => break,
            }
        }
        if let Some((msg, script, index)) = last {
            let call = crate::tools::Call { id, name: "execute", status, input, metadata };
            out.after_changes.insert(*id);
            out.output_after.insert(crate::tools::script::change_id(msg, script, index), (*id, crate::tools::script_output_text(&call)));
        }
    }
    out
}
