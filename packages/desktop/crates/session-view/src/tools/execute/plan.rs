//! Build and cache the visible call rows from execute metadata.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;

use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientStr, lenient_arms, strict_drain_map, strict_drain_seq,
};
use opencode_kit::model::ToolPayload;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value, value::RawValue};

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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CallStatus {
    #[default]
    Other,
    Running,
    Error,
    Interrupted,
}

#[derive(Default)]
struct RawCall<'a> {
    tool: Option<Cow<'a, str>>,
    status: CallStatus,
    input: Option<&'a RawValue>,
}

impl<'de> Deserialize<'de> for RawCall<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawCall<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("tool call object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = RawCall::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "tool" => out.tool = map.next_value::<StrictLenientStr<'de>>()?.0,
                        "status" => {
                            out.status = match map.next_value::<StrictLenientStr<'de>>()?.0.as_deref() {
                                Some("running") => CallStatus::Running,
                                Some("error") => CallStatus::Error,
                                Some("interrupted") => CallStatus::Interrupted,
                                _ => CallStatus::Other,
                            };
                        }
                        "input" => out.input = map.next_value::<Option<&'de RawValue>>()?,
                        _ => {
                            map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_map(V)
    }
}

/// Minimal presence check for earlier (hidden) `toolCalls` entries: matches [`RawCall`]'s
/// lenient string and last-key-wins rules (including escaped JSON strings), validates `status`
/// via [`StrictIgnored`] (matching [`StrictLenientStr`] rejection without allocating), and skips
/// `input` (backed by the same `ignore_value` scan as `&RawValue`) and unknown fields via
/// `de::IgnoredAny`.
struct HasTool(bool);

impl<'de> Deserialize<'de> for HasTool {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = HasTool;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("tool call object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut has = false;
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "tool" => has = map.next_value::<StrictLenientStr<'de>>()?.0.is_some(),
                        "status" => {
                            map.next_value::<StrictIgnored>()?;
                        }
                        _ => {
                            map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(HasTool(has))
            }
        }
        d.deserialize_map(V)
    }
}

fn build_flat_calls_plan(raw_meta: &str, limit: usize) -> FlatCallsPlan {
    #[derive(serde::Deserialize)]
    struct Meta<'a> {
        #[serde(borrow, default, rename = "toolCalls")]
        tool_calls: Vec<&'a RawValue>,
    }
    let Ok(meta) = serde_json::from_str::<Meta<'_>>(raw_meta) else {
        return FlatCallsPlan::default();
    };
    let mut visible = Vec::with_capacity(limit.min(meta.tool_calls.len()));
    let mut hidden = 0usize;
    for rv in meta.tool_calls.into_iter().rev() {
        if visible.len() == limit {
            if serde_json::from_str::<HasTool>(rv.get()).is_ok_and(|h| h.0) {
                hidden += 1;
            }
            continue;
        }
        let Ok(c) = serde_json::from_str::<RawCall<'_>>(rv.get()) else {
            continue;
        };
        let Some(tool) = c.tool else { continue };
        let input = c
            .input
            .and_then(|raw| serde_json::from_str::<InputSummary>(raw.get()).ok())
            .unwrap_or_default();
        visible.push(FlatCall {
            tool: tool.into_owned().into_boxed_str(),
            args_summary: input.summary.map(String::into_boxed_str),
            raw_input_range: input
                .has_entries
                .then(|| c.input.and_then(|raw| subslice_range(raw_meta, raw.get())))
                .flatten(),
            running: c.status == CallStatus::Running,
            failed: c.status == CallStatus::Error,
            interrupted: c.status == CallStatus::Interrupted,
        });
    }
    visible.reverse();
    FlatCallsPlan { hidden, visible: visible.into_boxed_slice() }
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

/// Single-line non-selectable `[k=v, ...]` preview budget (`512` accounting units, with `k.len()`
/// byte accounting and a `16..=256`-char per-string value cap), preventing huge inline arguments
/// (e.g. `write.content`) from being copied and Parley-shaped on a `.truncate_fade()` trigger line.
const CALL_ARGS_MAX_CHARS: usize = 512;
const CALL_ARG_VALUE_MIN_CHARS: usize = 16;
const CALL_ARG_VALUE_MAX_CHARS: usize = 256;
const MAX_EMPTY_TRACKED_SLOTS: usize = 64;

enum PreviewVal {
    /// Already whitespace-collapsed to at most `CALL_ARG_VALUE_MAX_CHARS` chars (`one_line_prefix`).
    Str(String),
    /// Formatted JSON number or boolean scalar.
    Scalar(String),
}

struct PreviewScalar(Option<PreviewVal>);

impl<'de> Deserialize<'de> for PreviewScalar {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = PreviewScalar;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(PreviewScalar(None))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(PreviewScalar(None))
            }

            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(PreviewScalar(Some(PreviewVal::Scalar(
                    if v { "true" } else { "false" }.to_owned(),
                ))))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(PreviewScalar(Some(PreviewVal::Scalar(v.to_string()))))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(PreviewScalar(Some(PreviewVal::Scalar(v.to_string()))))
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(PreviewScalar(
                    Number::from_f64(v).map(|num| PreviewVal::Scalar(num.to_string())),
                ))
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                let (p, _) = one_line_prefix(s, CALL_ARG_VALUE_MAX_CHARS);
                Ok(PreviewScalar(Some(PreviewVal::Str(p))))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(PreviewScalar(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(PreviewScalar(None))
            }
        }
        d.deserialize_any(V)
    }
}

type PreviewEntry<'a> = (Cow<'a, str>, Option<PreviewVal>);

/// Conservative lower bound on final preview budget consumed by `entries`, guaranteeing we never
/// stop capturing distinct keys before `CALL_ARGS_MAX_CHARS` is actually reached.
fn min_preview_used(entries: &[PreviewEntry<'_>]) -> usize {
    let mut used = 0usize;
    let mut any = false;
    for (k, val) in entries {
        let Some(val) = val else { continue };
        if any {
            used += 2;
        }
        any = true;
        let min_val = match val {
            PreviewVal::Str(s) => s.chars().count().min(CALL_ARG_VALUE_MIN_CHARS),
            PreviewVal::Scalar(s) => s.len(),
        };
        used += k.len() + 1 + min_val;
    }
    used
}

fn format_preview_entries(entries: &[PreviewEntry<'_>]) -> Option<String> {
    let mut out = String::new();
    let mut used = 0usize;
    for (k, val) in entries {
        let Some(val) = val else { continue };
        let shown: &str = match val {
            PreviewVal::Str(s) => {
                let rem = CALL_ARGS_MAX_CHARS
                    .saturating_sub(used + k.len() + 4)
                    .clamp(CALL_ARG_VALUE_MIN_CHARS, CALL_ARG_VALUE_MAX_CHARS);
                match s.char_indices().nth(rem) {
                    Some((byte_idx, _)) => &s[..byte_idx],
                    None => s.as_str(),
                }
            }
            PreviewVal::Scalar(s) => s.as_str(),
        };
        if out.is_empty() {
            out.push('[');
        } else {
            out.push_str(", ");
            used += 2;
        }
        out.push_str(k);
        out.push('=');
        out.push_str(shown);
        used += k.len() + 1 + shown.chars().count();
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

#[derive(Default)]
struct InputSummary {
    has_entries: bool,
    summary: Option<String>,
}

impl<'de> Deserialize<'de> for InputSummary {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(InputSummary, InputSummary::default());

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(InputSummary::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut has_entries = false;
                let mut entries: Vec<PreviewEntry<'de>> = Vec::new();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    has_entries = true;
                    if let Some(pos) = entries.iter().position(|(k, _)| *k == key) {
                        entries[pos].1 = map.next_value::<PreviewScalar>()?.0;
                        continue;
                    }
                    if min_preview_used(&entries) >= CALL_ARGS_MAX_CHARS {
                        map.next_value::<StrictIgnored>()?;
                        continue;
                    }
                    let val = map.next_value::<PreviewScalar>()?.0;
                    if val.is_some() || entries.len() < MAX_EMPTY_TRACKED_SLOTS {
                        entries.push((key, val));
                    }
                }
                let summary = format_preview_entries(&entries);
                Ok(InputSummary { has_entries, summary })
            }
        }
        d.deserialize_any(V)
    }
}

/// `[k=v, …]` of `input`'s scalar fields, for a call already parsed as a [`Value`].
///
/// Walks `Value::Object` directly instead of calling `InputSummary::deserialize(input)` so
/// `InputSummary` and `PreviewScalar` only monomorphize for `serde_json::from_str`.
/// `serde_json::Map` keys are unique, so duplicate-key updates and `None` slots are unneeded.
pub(in crate::tools) fn call_args_summary(input: &Value) -> Option<String> {
    let Value::Object(map) = input else {
        return None;
    };
    let mut entries: Vec<PreviewEntry<'_>> = Vec::new();
    for (k, v) in map {
        let val = match v {
            Value::Bool(b) => PreviewVal::Scalar(if *b { "true" } else { "false" }.to_owned()),
            Value::Number(n) => PreviewVal::Scalar(n.to_string()),
            Value::String(s) => PreviewVal::Str(one_line_prefix(s, CALL_ARG_VALUE_MAX_CHARS).0),
            Value::Null | Value::Array(_) | Value::Object(_) => continue,
        };
        entries.push((Cow::Borrowed(k.as_str()), Some(val)));
        if min_preview_used(&entries) >= CALL_ARGS_MAX_CHARS {
            break;
        }
    }
    format_preview_entries(&entries)
}
