//! Code Mode `execute` flattening for the New timeline
//! (`packages/session-ui/src/timeline-next/codemode.ts`, `opencode#67341`): collapses consecutive
//! identical inner tool calls into a single entry with a `count`, flattens 1..=10 collapsed calls
//! into synthetic timeline tool parts (attaching script images to the last completed flattened part
//! and surfacing uncaught script runtime errors as a script error card), and keeps 0-call,
//! streaming, or >10-call scripts as a single `Script` row.

mod cache;

pub(super) use cache::flatten as shared_execute_parts;
pub(crate) use cache::hash_json;

use std::borrow::Cow;
use std::rc::Rc;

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

/// Returns the normalized timeline tool name and status of one raw `metadata.toolCalls` entry
/// without cloning its input JSON.
pub fn normalized_tool_name(raw: &Value) -> Option<(Cow<'_, str>, ToolStatus)> {
    let obj = raw.as_object()?;
    let tool = obj.get("tool")?.as_str()?;
    let status = match obj.get("status")?.as_str()? {
        "running" => ToolStatus::Running,
        "completed" => ToolStatus::Completed,
        "error" => ToolStatus::Error,
        _ => return None,
    };
    let name = match tool {
        "Bun" => match obj.get("input").and_then(|v| v.as_object()).and_then(|m| m.get("method")).and_then(Value::as_str) {
            Some("file") => Cow::Borrowed("read"),
            Some("write") => Cow::Borrowed("write"),
            Some("Glob" | "glob") => Cow::Borrowed("glob"),
            Some(m) => Cow::Owned(format!("Bun.{m}")),
            None => Cow::Borrowed("Bun"),
        },
        "fetch" => Cow::Borrowed("webfetch"),
        "search" => Cow::Borrowed(CODEMODE_SEARCH_TOOL),
        "agent" => Cow::Borrowed("subagent"),
        "llm" => Cow::Borrowed(CODEMODE_LLM_TOOL),
        other => Cow::Borrowed(rules::current_name(other)),
    };
    Some((name, status))
}

struct CollapsedRef<'a> {
    tool: Cow<'a, str>,
    status: ToolStatus,
    raw_item: &'a Value,
    raw_input: Option<&'a Value>,
    count: u64,
}

/// Collapses consecutive identical inner calls purely by borrowing `metadata.toolCalls`,
/// stopping early with `None` once more than `max_distinct` distinct calls are seen.
/// Avoids cloning `input: Value` trees for `> FLATTEN_THRESHOLD` scripts, skipped edit/write
/// calls, and `projection::shape` signature hashing.
fn collapse_execute_refs_capped(metadata: &Value, max_distinct: Option<usize>) -> Option<Vec<CollapsedRef<'_>>> {
    let Some(raw) = metadata["toolCalls"].as_array() else {
        return Some(Vec::new());
    };
    let mut result: Vec<CollapsedRef<'_>> = Vec::with_capacity(max_distinct.map_or(raw.len().min(16), |m| m.min(raw.len())));
    for item in raw {
        let Some((tool, status)) = normalized_tool_name(item) else {
            continue;
        };
        let raw_input = item.get("input").filter(|v| v.is_object());
        if let Some(prev) = result.last_mut()
            && prev.tool == tool.as_ref()
            && raw_inputs_match(prev.raw_item, prev.raw_input, item, raw_input)
        {
            prev.count += 1;
            prev.status = if prev.status == ToolStatus::Running || status == ToolStatus::Running {
                ToolStatus::Running
            } else {
                status
            };
            continue;
        }
        if max_distinct.is_some_and(|cap| result.len() >= cap) {
            return None;
        }
        result.push(CollapsedRef { tool, status, raw_item: item, raw_input, count: 1 });
    }
    Some(result)
}

/// Step 1: normalize inner calls and collapse consecutive identical calls into a single entry with
/// `count` (`collapseExecuteCallsFromMetadata`).
pub fn collapse_execute_calls(metadata: &Value) -> Vec<CollapsedCall> {
    collapse_execute_refs_capped(metadata, None)
        .unwrap_or_default()
        .into_iter()
        .map(|c| CollapsedCall {
            tool: c.tool.into_owned(),
            status: c.status,
            input: normalize_execute_input(c.raw_item, c.raw_input),
            count: c.count,
        })
        .collect()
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
    if execute_block || *status == ToolStatus::Pending {
        return None;
    }
    let collapsed = collapse_execute_refs_capped(metadata, Some(FLATTEN_THRESHOLD))?;
    if collapsed.is_empty() || collapsed.len() > FLATTEN_THRESHOLD {
        return None;
    }
    let has_script_files = script_diffs && rules::script_changes("execute", status, metadata).next().is_some();
    let error_text = script_runtime_error(status, metadata);
    let collapsed_len = collapsed.len();
    let last_call_failed = collapsed.last().is_some_and(|c| c.status == ToolStatus::Error);
    let images: Vec<Attachment> = files.iter().filter(|f| f.mime.starts_with("image/")).cloned().collect();
    let mut parts: Vec<SyntheticTool> = Vec::with_capacity(collapsed_len + 1);
    for (index, call) in collapsed.into_iter().enumerate() {
        // Successful edit/write/patch calls are represented by `metadata.files` diffs.
        if has_script_files && is_edit_tool(&call.tool) && call.status != ToolStatus::Error {
            continue;
        }
        let part_id = format!("{parent_id}:call:{index}");
        let call_error = (call.status == ToolStatus::Error).then(|| {
            if index + 1 == collapsed_len
                && let Some(err) = &error_text
            {
                err.clone()
            } else {
                format!("{} failed", call.tool)
            }
        });
        let input = normalize_execute_input(call.raw_item, call.raw_input);
        parts.push(synthetic_tool(parent_id, part_id, call.tool.into_owned(), call.status, input, call.count, call_error));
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
/// `execute` part data (`resolveExecutePart`, `opencode#67434`, `opencode#67515`): tries
/// `script_diffs = true` first and falls back to `false` when a call was deduplicated against
/// `metadata.files`.
pub fn resolve_execute_part(
    parent_id: &str,
    status: &ToolStatus,
    metadata: &Value,
    files: &[Attachment],
    call_index: Option<u32>,
    _script_diffs: bool,
) -> Option<SyntheticTool> {
    resolve_shared_part(parent_id, status, metadata, files, call_index, _script_diffs).map(|part| (*part).clone())
}

pub(super) fn resolve_shared_part(
    parent_id: &str, status: &ToolStatus, metadata: &Value, files: &[Attachment],
    call_index: Option<u32>, _script_diffs: bool,
) -> Option<Rc<SyntheticTool>> {
    let target_id = match call_index {
        Some(idx) => format!("{parent_id}:call:{idx}"),
        None => format!("{parent_id}:error"),
    };
    shared_execute_parts(parent_id, status, metadata, files, true, false)
        .and_then(|parts| parts.iter().find(|p| p.id == target_id).cloned())
        .or_else(|| {
            shared_execute_parts(parent_id, status, metadata, files, false, false)?
                .iter()
                .find(|p| p.id == target_id).cloned()
        })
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
    let Some(parts) = shared_execute_parts(parent_id, status, metadata, files, script_diffs, execute_block) else {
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

/// Allocation-free counterpart of [`execute_flattened_signature`] for `projection::shape`:
/// hashes the exact flattened structural signature by borrowing `metadata.toolCalls` directly,
/// avoiding `SyntheticTool` JSON clones, `String` allocations, and `codemode::cache` churn.
pub(crate) fn hash_execute_flattened_signature(
    parent_id: &str,
    status: &ToolStatus,
    metadata: &Value,
    script_diffs: bool,
    execute_block: bool,
    h: &mut impl std::hash::Hasher,
) {
    use std::hash::Hash;
    if execute_block || *status == ToolStatus::Pending {
        0u8.hash(h);
        return;
    }
    let Some(collapsed) = collapse_execute_refs_capped(metadata, Some(FLATTEN_THRESHOLD)) else {
        0u8.hash(h);
        return;
    };
    if collapsed.is_empty() || collapsed.len() > FLATTEN_THRESHOLD {
        0u8.hash(h);
        return;
    }
    1u8.hash(h);
    let has_script_files = script_diffs && rules::script_changes("execute", status, metadata).next().is_some();
    let last_call_failed = collapsed.last().is_some_and(|c| c.status == ToolStatus::Error);
    let has_error = !last_call_failed && script_runtime_error(status, metadata).is_some();
    for (index, call) in collapsed.iter().enumerate() {
        if has_script_files && is_edit_tool(&call.tool) && call.status != ToolStatus::Error {
            continue;
        }
        (0u8, parent_id, index, call.tool.as_ref(), std::mem::discriminant(&call.status)).hash(h);
    }
    if has_error {
        (1u8, parent_id).hash(h);
    }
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

fn synthetic_tool(
    parent_id: &str,
    part_id: String,
    name: String,
    status: ToolStatus,
    input: Value,
    count: u64,
    call_error: Option<String>,
) -> SyntheticTool {
    let mut metadata = match call_error {
        Some(err) => opencode_kit::model::tool_error_metadata(&err),
        None => json!({}),
    };
    if let Some(m) = metadata.as_object_mut() {
        m.insert("fromExecute".into(), Value::Bool(true));
        m.insert("sourceCallID".into(), Value::String(parent_id.to_owned()));
        if count > 1 {
            m.insert("repeatCount".into(), Value::Number(count.into()));
        }
        if name == "subagent" && status == ToolStatus::Completed {
            m.insert("status".into(), Value::String("completed".into()));
        }
    }
    SyntheticTool { id: part_id, name, status, input, metadata, files: Vec::new() }
}

fn glob_pat(o: &Map<String, Value>) -> Option<&Value> {
    o.get("pattern").or_else(|| o.get("path")).filter(|v| !v.is_null())
}

/// Zero-clone structural equality between two raw `toolCalls` entries' normalized inputs.
fn raw_inputs_match(a_raw: &Value, a_in: Option<&Value>, b_raw: &Value, b_in: Option<&Value>) -> bool {
    let a_tool = a_raw["tool"].as_str().unwrap_or("");
    let b_tool = b_raw["tool"].as_str().unwrap_or("");
    if a_tool != b_tool {
        return normalize_execute_input(a_raw, a_in) == normalize_execute_input(b_raw, b_in);
    }
    let empty = Map::new();
    let a_obj = a_in.and_then(Value::as_object).unwrap_or(&empty);
    let b_obj = b_in.and_then(Value::as_object).unwrap_or(&empty);
    match a_tool {
        "Bun" => match (a_obj.get("method").and_then(Value::as_str), b_obj.get("method").and_then(Value::as_str)) {
            (Some("file" | "write"), Some("file" | "write")) => a_obj.get("path") == b_obj.get("path"),
            (Some("Glob" | "glob"), Some("Glob" | "glob")) => glob_pat(a_obj) == glob_pat(b_obj),
            _ => a_obj == b_obj,
        },
        "fetch" => a_obj.get("url") == b_obj.get("url") && a_obj.get("method") == b_obj.get("method"),
        "agent" => {
            if a_obj == b_obj { return true; }
            let non_desc_eq = a_obj.iter().filter(|(k, _)| k.as_str() != "description").all(|(k, v)| b_obj.get(k) == Some(v))
                && b_obj.iter().filter(|(k, _)| k.as_str() != "description").all(|(k, _)| a_obj.contains_key(k));
            non_desc_eq && normalize_execute_input(a_raw, a_in) == normalize_execute_input(b_raw, b_in)
        }
        _ => a_obj == b_obj,
    }
}

fn normalize_execute_input(raw: &Value, raw_input: Option<&Value>) -> Value {
    let tool = raw["tool"].as_str().unwrap_or("");
    let Some(input) = raw_input else {
        return Value::Object(Map::new());
    };
    if tool == "Bun" {
        return match input["method"].as_str() {
            Some("file" | "write") => pick_json(input, &["path"]),
            Some("Glob" | "glob") => {
                let mut m = Map::new();
                if let Some(pat) = input.get("pattern").or_else(|| input.get("path")).filter(|v| !v.is_null()) {
                    m.insert("pattern".into(), pat.clone());
                }
                Value::Object(m)
            }
            _ => input.clone(),
        };
    }
    if tool == "fetch" {
        return pick_json(input, &["url", "method"]);
    }
    if tool == "agent" {
        let label = input["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let prompt = input["prompt"].as_str().map(first_line).filter(|s| !s.is_empty());
        let mut agent_input = input.clone();
        if let Some(desc) = label.or(prompt)
            && let Some(m) = agent_input.as_object_mut()
        {
            m.insert("description".into(), Value::String(desc));
        }
        return agent_input;
    }
    input.clone()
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

/// Precomputes cross-block script output links `(after_changes, preceding_execute_loc)` per block
/// during projection so standalone `Block::Calls` rows render from `Loc` without re-folding the turn.
pub fn script_placement_locs(blocks: &[super::Block<'_>]) -> Vec<(bool, Option<super::Loc>)> {
    let mut out = vec![(false, None); blocks.len()];
    for i in 0..blocks.len() {
        let super::Block::Calls { kind: super::Calls::One, steps, at, .. } = &blocks[i] else { continue };
        let Some(super::Step::Tool { id, name: "execute", .. }) = steps.first() else { continue };
        let Some(exec_loc) = at.first().copied() else { continue };
        let Some(super::Block::Calls { kind: super::Calls::Files, steps: next_steps, .. }) = blocks.get(i + 1) else { continue };
        if matches!(next_steps.first(), Some(super::Step::Change { script, .. }) if *script == *id) {
            out[i].0 = true;
            out[i + 1].1 = Some(exec_loc);
        }
    }
    out
}

/// Reconstructs the 1-entry `output_after` map for a `Calls::Files` row from its preceding
/// `execute` step without folding the turn.
pub fn output_after_from_script<'a>(
    script_step: &'a super::Step<'a>,
    steps: &[super::Step<'a>],
) -> std::collections::HashMap<String, (&'a str, String)> {
    let mut out = std::collections::HashMap::new();
    let super::Step::Tool { id, name: "execute", status, input, metadata, .. } = script_step else {
        return out;
    };
    let mut last: Option<(&str, &str, usize)> = None;
    for next in steps {
        match next {
            super::Step::Change { msg, script, index, .. } if *script == *id => last = Some((*msg, *script, *index)),
            _ => break,
        }
    }
    if let Some((msg, script, index)) = last {
        let call = crate::tools::Call { id, name: "execute", status, input, metadata };
        out.insert(crate::tools::script::change_id(msg, script, index), (*id, crate::tools::script_output_text(&call)));
    }
    out
}