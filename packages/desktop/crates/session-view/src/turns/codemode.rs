//! Code Mode `execute` flattening for the New timeline
//! (`packages/session-ui/src/timeline-next/codemode.ts`, `opencode#67341`): collapses consecutive
//! identical inner tool calls into a single entry with a `count`, flattens 1..=10 collapsed calls
//! into synthetic timeline tool parts (attaching script images to the last completed flattened part
//! and surfacing uncaught script runtime errors as a script error card), and keeps 0-call,
//! streaming, or >10-call scripts as a single `Script` row.

mod cache;

pub(crate) use cache::{cache_bytes, rest_trim};
pub(super) use cache::flatten as shared_execute_parts;

use std::rc::Rc;

pub use opencode_kit::model::{CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, FLATTEN_THRESHOLD, split_tool_namespace};
use opencode_kit::model::{Attachment, CollapsedCallStatus, CollapsedCallSummary, ToolPayload, ToolStatus};
use opencode_ui::virtual_key::format_u64;

use crate::activity::rules;
use crate::tools::{Call, strip_ansi};

/// One synthetic timeline tool part flattened out of a Code Mode `execute` call.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntheticTool {
    pub id: String,
    pub name: String,
    pub status: ToolStatus,
    pub payload: ToolPayload,
    pub files: Vec<Attachment>,
}

struct VisibleCollapsed<I> {
    len: usize,
    calls: I,
    error_owner: Option<usize>,
}

fn visible_collapsed<'a>(
    status: &ToolStatus,
    payload: &'a ToolPayload,
    script_diffs: bool,
    execute_block: bool,
) -> Option<VisibleCollapsed<impl Iterator<Item = (usize, &'a CollapsedCallSummary)>>> {
    if execute_block || *status == ToolStatus::Pending {
        return None;
    }
    let summary = payload.summary();
    let collapsed = summary.execute()?.collapsed.as_deref()?;
    if collapsed.is_empty() || collapsed.len() > FLATTEN_THRESHOLD {
        return None;
    }
    let has_script_files = script_diffs
        && rules::script_change_summaries("execute", status, summary).next().is_some();
    let calls = collapsed.iter().enumerate().filter(move |(_, call)| {
        !(has_script_files && is_edit_tool(&call.tool) && call.status != CollapsedCallStatus::Error)
    });
    let error_owner = collapsed.iter().rposition(|c| c.status != CollapsedCallStatus::Interrupted);
    Some(VisibleCollapsed { len: collapsed.len(), calls, error_owner })
}

/// Flattens an `execute` part into synthetic timeline tool parts when 1..=K collapsed calls are
/// present (`flattenExecuteParts`, `opencode#67434`), using [`ToolPayload`]'s pre-extracted
/// [`opencode_kit::model::ExecuteSummary`] so neither parent nor synthetic payloads expand `Value`.
pub fn flatten_execute_parts(
    parent_id: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
    files: &[Attachment],
    script_diffs: bool,
    execute_block: bool,
) -> Option<Vec<SyntheticTool>> {
    let vis = visible_collapsed(status, payload, script_diffs, execute_block)?;
    let images: Vec<Attachment> = files.iter().filter(|f| f.mime.starts_with("image/")).cloned().collect();
    let mut parts: Vec<SyntheticTool> = Vec::with_capacity(vis.len + 1);
    // Keep the script report ahead of its calls, including when an inner call failed.
    let parent = Call::from_payload(parent_id, "execute", status, payload);
    let error = crate::tools::execute_error(&parent);
    if let Some(err) = &error {
        parts.push(SyntheticTool {
            id: format!("{parent_id}:error"),
            name: "execute".into(),
            status: ToolStatus::Error,
            payload: ToolPayload::from_synthetic_script_error(parent_id, err),
            files: Vec::new(),
        });
    }
    for (index, call) in vis.calls {
        let part_id = format!("{parent_id}:call:{index}");
        let call_error = match call.status {
            CollapsedCallStatus::Error => Some(error.as_deref()
                .filter(|_| vis.error_owner == Some(index))
                .map(|report| report.split_once("\n\n").map_or(report, |(cause, _)| cause).to_owned())
                .unwrap_or_else(|| opencode_i18n::t!("rune.tool.failed", tool = &*call.tool))),
            CollapsedCallStatus::Interrupted => Some(opencode_i18n::t!("rune.codemode.interrupted").to_owned()),
            CollapsedCallStatus::Running | CollapsedCallStatus::Completed => None,
        };
        parts.push(SyntheticTool {
            id: part_id,
            name: call.tool.to_string(),
            status: call.status.tool_status(),
            payload: ToolPayload::from_synthetic(call, parent_id, call_error),
            files: Vec::new(),
        });
    }
    if !images.is_empty()
        && let Some(target) = parts.iter_mut().rev().find(|p| p.status == ToolStatus::Completed)
    {
        target.files = images;
    }
    Some(parts)
}

pub(super) fn resolve_shared_part(
    parent_id: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
    files: &[Attachment],
    call_index: Option<u32>,
    script_diffs: bool,
) -> Option<Rc<SyntheticTool>> {
    let parts = shared_execute_parts(parent_id, status, payload, files, script_diffs, false)?;
    match call_index {
        Some(idx) => {
            let mut buf = [0u8; 20];
            let digits = format_u64(u64::from(idx), &mut buf);
            parts.iter().find(|p| {
                p.id.strip_prefix(parent_id)
                    .and_then(|rest| rest.strip_prefix(":call:"))
                    == Some(digits)
            })
        }
        None => parts
            .iter()
            .find(|p| p.id.strip_prefix(parent_id) == Some(":error")),
    }
    .cloned()
}

/// Allocation-free O(1) structural signature hash for `projection::shape` over [`ToolPayload`].
pub(crate) fn hash_execute_flattened_signature(
    parent_id: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
    script_diffs: bool,
    execute_block: bool,
    h: &mut impl std::hash::Hasher,
) {
    use std::hash::Hash;
    let Some(vis) = visible_collapsed(status, payload, script_diffs, execute_block) else {
        0u8.hash(h);
        return;
    };
    1u8.hash(h);
    if Call::from_payload(parent_id, "execute", status, payload).script_failed() {
        (1u8, parent_id).hash(h);
    }
    for (index, call) in vis.calls {
        (0u8, parent_id, index, call.tool.as_ref(), std::mem::discriminant(&call.status)).hash(h);
    }
}

/// Extracts a concise script-level runtime error message from [`ToolPayload`] without expanding `Value`.
pub fn script_runtime_error_payload(status: &ToolStatus, payload: &ToolPayload) -> Option<String> {
    let summary = payload.summary();
    if rules::stopped_summary(status, summary) {
        return None;
    }
    if *status != ToolStatus::Error && summary.meta_error != Some(true) {
        return None;
    }
    if let Some(err) = summary.error().filter(|_| *status == ToolStatus::Error)
        && let Some(message) = clean_runtime_error(err)
    {
        // Wire errors can carry partial stdout separately. Match the server's
        // Logs section so the shared report keeps it apart from the failure.
        if let Some(out) = payload.output(status)
            && !summary.is_bg_placeholder()
        {
            let clean = strip_ansi(&out);
            let logs = clean.trim();
            if !matches!(logs, "" | "undefined") && logs != err.trim() && logs != message {
                return Some(format!("{message}\n\nLogs:\n{}", logs.strip_prefix("Logs:\n").unwrap_or(logs)));
            }
        }
        return Some(message);
    }
    let out = payload.output(status)?;
    clean_runtime_error(&out)
}

fn clean_runtime_error(raw: &str) -> Option<String> {
    let clean = strip_ansi(raw);
    let trimmed = clean.trim_start().strip_prefix("Error:").unwrap_or(&clean).trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn is_edit_tool(name: &str) -> bool {
    matches!(name, "edit" | "write" | "patch")
}

fn trailing_change<'a>(id: &str, steps: &[super::Step<'a>]) -> Option<(&'a str, &'a str, usize)> {
    steps
        .iter()
        .map_while(|st| match st {
            super::Step::Change { msg, script, index, .. } if *script == id => Some((*msg, *script, *index)),
            _ => None,
        })
        .last()
}

fn record_script_output<'a>(
    out: &mut crate::tools::script::OutputPlacement<'a>,
    id: &'a str,
    status: &ToolStatus,
    payload: &ToolPayload,
    steps: &[super::Step<'a>],
) {
    if let Some((msg, script, index)) = trailing_change(id, steps) {
        out.after_changes.insert(id);
        let call = crate::tools::Call::from_payload(id, "execute", status, payload);
        if crate::tools::has_script_output(&call) {
            let clean_lines = (*status != ToolStatus::Running || !payload.has_content_output())
                .then(|| call.summary().clean_output_lines())
                .flatten();
            out.output_after.insert(
                crate::tools::script::change_id(msg, script, index),
                crate::tools::script::ScriptOutputMeta {
                    script_id: id,
                    status: status.clone(),
                    clean_lines,
                    raw_len: crate::tools::output_len(&call),
                },
            );
        }
    }
}

/// Computes in-group Output placement for flat `execute` calls under `full_codemode`
/// (`packages/session-ui/src/timeline/script-output.ts:57-65`, `opencode#67434`).
pub fn script_output_for_steps<'a>(steps: &[super::Step<'a>], flat: bool) -> crate::tools::script::OutputPlacement<'a> {
    let mut out = crate::tools::script::OutputPlacement::default();
    if flat {
        for (i, st) in steps.iter().enumerate() {
            if let super::Step::Tool { id, name: "execute", status, payload, .. } = st {
                record_script_output(&mut out, id, status, payload, &steps[i + 1..]);
            }
        }
    }
    out
}

/// Computes cross-block Output placement across top-level `blocks` in the New timeline
/// (`changesAfter`, `packages/session-ui/src/timeline/script-output.ts:75-95`, `opencode#67434`).
pub fn script_output_for_blocks<'a>(blocks: &[super::Block<'a>], flat: bool) -> crate::tools::script::OutputPlacement<'a> {
    let mut out = crate::tools::script::OutputPlacement::default();
    if flat {
        for (i, b) in blocks.iter().enumerate() {
            if let super::Block::Calls { kind: super::Calls::One, steps, .. } = b
                && let Some(super::Step::Tool { id, name: "execute", status, payload, .. }) = steps.first()
                && let Some(super::Block::Calls { kind: super::Calls::Files, steps: next_steps, .. }) = blocks.get(i + 1)
            {
                record_script_output(&mut out, id, status, payload, next_steps);
            }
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
) -> std::collections::HashMap<String, crate::tools::script::ScriptOutputMeta<&'a str>> {
    let mut out = crate::tools::script::OutputPlacement::default();
    if let super::Step::Tool { id, name: "execute", status, payload, .. } = script_step {
        record_script_output(&mut out, id, status, payload, steps);
    }
    out.output_after
}
