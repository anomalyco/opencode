//! Build and cache the visible call rows from execute metadata.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use opencode_kit::model::ToolPayload;
use serde_json::{Value, value::RawValue};

use super::{FlatCall, FlatCallsPlan};
use crate::tools::plain::one_line_prefix;
use crate::tools::{byte_lru_cache, byte_lru_cache_bytes, byte_lru_rest_trim};

impl FlatCallsPlan {
    fn retained_bytes(&self) -> usize {
        self.visible.iter().fold(std::mem::size_of::<Self>(), |acc, fc| {
            acc.saturating_add(std::mem::size_of::<FlatCall>())
                .saturating_add(fc.tool.len())
                .saturating_add(fc.args_summary.as_deref().map_or(0, str::len))
        })
    }
}

/// Returns `(start, end)` byte offsets of borrowed subslice `sub` inside `base`, verified safely
/// without `unsafe` via pointer distance and UTF-8 boundary slicing.
fn subslice_range(base: &str, sub: &str) -> Option<(u32, u32)> {
    let start = (sub.as_ptr() as usize).checked_sub(base.as_ptr() as usize)?;
    let end = start.checked_add(sub.len())?;
    let slice = base.get(start..end)?;
    if !std::ptr::eq(slice.as_ptr(), sub.as_ptr()) {
        return None;
    }
    Some((u32::try_from(start).ok()?, u32::try_from(end).ok()?))
}

fn build_flat_calls_plan(raw_meta: &str, limit: usize) -> FlatCallsPlan {
    #[derive(serde::Deserialize)]
    struct Meta<'a> {
        #[serde(borrow, default, rename = "toolCalls")]
        tool_calls: Vec<&'a RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct RawCall<'a> {
        #[serde(default)]
        tool: Value,
        #[serde(default)]
        status: Value,
        #[serde(borrow, default)]
        input: Option<&'a RawValue>,
    }
    let Ok(meta) = serde_json::from_str::<Meta<'_>>(raw_meta) else {
        return FlatCallsPlan::default();
    };
    let valid: Vec<_> = meta
        .tool_calls
        .into_iter()
        .filter_map(|rv| {
            let c = serde_json::from_str::<RawCall<'_>>(rv.get()).ok()?;
            let Value::String(tool) = c.tool else { return None };
            let status = match c.status {
                Value::String(s) => Some(s),
                _ => None,
            };
            Some((tool, status, c.input))
        })
        .collect();
    let total = valid.len();
    let hidden = total.saturating_sub(limit);
    let last_error = valid.iter().rposition(|(_, st, _)| st.as_deref() == Some("error"));
    let visible = valid
        .into_iter()
        .skip(hidden)
        .map(|(tool, status, raw_in)| {
            let input = raw_in.and_then(|rv| serde_json::from_str::<Value>(rv.get()).ok()).unwrap_or(Value::Null);
            let has_entries = input.as_object().is_some_and(|e| !e.is_empty());
            FlatCall {
                tool: tool.into_boxed_str(),
                args_summary: call_args_summary(&input).map(String::into_boxed_str),
                raw_input_range: has_entries
                    .then(|| raw_in.and_then(|rv| subslice_range(raw_meta, rv.get())))
                    .flatten(),
                running: status.as_deref() == Some("running"),
                failed: status.as_deref() == Some("error"),
                interrupted: status.as_deref() == Some("interrupted"),
            }
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    FlatCallsPlan { total, hidden, last_error, visible }
}

const FLAT_CALLS_CAP: usize = 8;
const FLAT_CALLS_MAX_BYTES: usize = 2 << 20;
type PlanKey = (Box<str>, u64, usize);

thread_local! {
    static FLAT_CALLS_CACHE: RefCell<VecDeque<(PlanKey, usize, Rc<FlatCallsPlan>)>> = const { RefCell::new(VecDeque::new()) };
    static FLAT_CALLS_REST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const FLAT_CALLS_MAINT_CAP: usize = 2;
const FLAT_CALLS_MAINT_BYTES: usize = 256 << 10;

fn rest_flat_calls_cache() {
    rest_trim(true);
}

pub(in crate::tools) fn rest_trim(full_rest: bool) {
    byte_lru_rest_trim(&FLAT_CALLS_CACHE, full_rest, FLAT_CALLS_MAINT_CAP, FLAT_CALLS_MAINT_BYTES);
}

pub(in crate::tools) fn flat_calls_cache_bytes() -> usize {
    byte_lru_cache_bytes(&FLAT_CALLS_CACHE)
}

pub(super) fn flat_calls_plan(id: &str, payload: &ToolPayload, limit: usize) -> Rc<FlatCallsPlan> {
    let hash = payload.summary().metadata_hash;
    byte_lru_cache(
        &FLAT_CALLS_CACHE,
        &FLAT_CALLS_REST,
        rest_flat_calls_cache,
        FLAT_CALLS_CAP,
        FLAT_CALLS_MAX_BYTES,
        |(cid, h, lim)| *h == hash && *lim == limit && cid.as_ref() == id,
        || {
            let raw_meta = payload.raw_metadata();
            let plan = build_flat_calls_plan(&raw_meta, limit);
            let bytes = id.len().saturating_add(plan.retained_bytes());
            ((id.into(), hash, limit), bytes, Rc::new(plan))
        },
    )
}

/// Single-line non-selectable `[k=v, ...]` preview cap (512 chars > 4× the widest timeline column),
/// preventing huge inline arguments (e.g. `write.content`) from being copied and Parley-shaped on
/// a `.truncate_fade()` trigger line.
const CALL_ARGS_MAX_CHARS: usize = 512;

fn call_args_summary(input: &Value) -> Option<String> {
    let obj = input.as_object()?;
    let mut out = String::new();
    let mut used = 0usize;
    for (k, v) in obj {
        let val = match v {
            Value::String(s) => {
                let rem = CALL_ARGS_MAX_CHARS.saturating_sub(used + k.len() + 4).max(16);
                let (p, _) = one_line_prefix(s, rem.min(256));
                p
            }
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if out.is_empty() {
            out.push('[');
        } else {
            out.push_str(", ");
            used += 2;
        }
        out.push_str(k);
        out.push('=');
        out.push_str(&val);
        used += k.len() + 1 + val.chars().count();
        if used >= CALL_ARGS_MAX_CHARS {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        out.push(']');
        Some(out)
    }
}
