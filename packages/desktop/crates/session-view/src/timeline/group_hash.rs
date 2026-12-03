//! Cached incremental memo-key hashing for collapsed assistant turn groups (`c-*`).
//!
//! A single long turn can span ~100 assistant steps and hundreds of `execute` tool calls.
//! Re-hashing every message's `serde_json::Value` metadata on every `RowSpec::build` costs
//! several milliseconds per rebuild even when `rune::memo` hits. Keeping per-message hashes
//! keyed on the host's transcript version (and narrowing invalidation via
//! `TimelineHost::transcript_changed_from`) makes unchanged groups O(1).

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use opencode_kit::model::{Message, Part, TextPhase, Transcript};

use crate::TimelineHost;

/// Sessions kept in the thread-local cache (matches `projection::KEPT`).
const KEPT: usize = 4;

struct SessionCache {
    version: u64,
    edits: bool,
    script_diffs: bool,
    flatten_cm: bool,
    len: usize,
    first_id: Option<String>,
    last_id: Option<String>,
    per_msg: Vec<Option<u64>>,
    /// Cached range hash keyed by `(range.start, group) -> (range.end, hash)` so growing
    /// groups/turns replace their previous prefix instead of accumulating stale ranges.
    ranges: HashMap<(usize, bool), (usize, u64)>,
}

impl SessionCache {
    fn new(version: u64, edits: bool, script_diffs: bool, flatten_cm: bool, t: &Transcript) -> Self {
        Self {
            version,
            edits,
            script_diffs,
            flatten_cm,
            len: t.messages.len(),
            first_id: t.messages.first().map(|m| m.id().to_owned()),
            last_id: t.messages.last().map(|m| m.id().to_owned()),
            per_msg: vec![None; t.messages.len()],
            ranges: HashMap::new(),
        }
    }

    fn reset(&mut self, version: u64, edits: bool, script_diffs: bool, flatten_cm: bool, t: &Transcript) {
        self.version = version;
        self.edits = edits;
        self.script_diffs = script_diffs;
        self.flatten_cm = flatten_cm;
        self.len = t.messages.len();
        self.first_id = t.messages.first().map(|m| m.id().to_owned());
        self.last_id = t.messages.last().map(|m| m.id().to_owned());
        self.per_msg.clear();
        self.per_msg.resize(t.messages.len(), None);
        self.ranges.clear();
    }

    fn same_shape(&self, t: &Transcript) -> bool {
        self.len == t.messages.len()
            && self.first_id.as_deref() == t.messages.first().map(Message::id)
            && self.last_id.as_deref() == t.messages.last().map(Message::id)
    }

    fn get_range(&self, range: &Range<usize>, group: bool) -> Option<u64> {
        self.ranges
            .get(&(range.start, group))
            .filter(|&&(end, _)| end == range.end)
            .map(|&(_, v)| v)
    }
}

thread_local! {
    static CACHE: RefCell<HashMap<String, SessionCache>> = RefCell::new(HashMap::new());
}

/// Hash of the turn slice `range` of `t`, cached per session and incrementally updated when only
/// the tail of `t` changed.
/// `group`: the slice is a projected group's extent, not a whole turn. Its final text may be
/// commentary before a tool outside the slice, so don't apply the final-answer shortcut to it.
pub(super) fn of<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    range: Range<usize>,
    group: bool,
    detail: &crate::detail::Detail,
    script_diffs: bool,
    flatten_cm: bool,
) -> u64 {
    let edits = script_diffs && detail.placement(crate::detail::Category::Edit) != crate::detail::Placement::Hidden;
    let Some(version) = s.transcript_version(&t.session) else {
        return hash_uncached(&t.messages[range], edits, group);
    };
    CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if !map.contains_key(&t.session) && map.len() >= KEPT {
            map.clear();
        }
        let entry = match map.entry(t.session.clone()) {
            Entry::Occupied(occ) => {
                let entry = occ.into_mut();
                let same_flags = entry.edits == edits && entry.script_diffs == script_diffs && entry.flatten_cm == flatten_cm;
                if same_flags && entry.version == version && entry.same_shape(t) {
                    if let Some(v) = entry.get_range(&range, group) {
                        return v;
                    }
                } else if same_flags {
                    match s.transcript_changed_from(&t.session, entry.version) {
                        Some(usize::MAX) if entry.same_shape(t) => {
                            // Only another session (e.g. a running subagent) streamed between versions.
                            entry.version = version;
                            if let Some(v) = entry.get_range(&range, group) {
                                return v;
                            }
                        }
                        Some(usize::MAX) => entry.reset(version, edits, script_diffs, flatten_cm, t),
                        Some(at) if at == 0 || entry.first_id.as_deref() == t.messages.first().map(Message::id) => {
                            entry.per_msg.truncate(at.min(entry.per_msg.len()));
                            entry.per_msg.resize(t.messages.len(), None);
                            entry.ranges.retain(|_, &mut (end, _)| end <= at);
                            entry.version = version;
                            entry.len = t.messages.len();
                            entry.first_id = t.messages.first().map(|m| m.id().to_owned());
                            entry.last_id = t.messages.last().map(|m| m.id().to_owned());
                            if let Some(v) = entry.get_range(&range, group) {
                                return v;
                            }
                        }
                        _ => entry.reset(version, edits, script_diffs, flatten_cm, t),
                    }
                } else {
                    entry.reset(version, edits, script_diffs, flatten_cm, t);
                }
                entry
            }
            Entry::Vacant(vac) => vac.insert(SessionCache::new(version, edits, script_diffs, flatten_cm, t)),
        };

        let last_tool = (!group).then(|| last_tool_in(&t.messages[range.clone()])).flatten();
        let mut h = DefaultHasher::new();
        (range.end - range.start).hash(&mut h);
        for (rel, (slot, m)) in entry.per_msg[range.clone()].iter_mut().zip(&t.messages[range.clone()]).enumerate() {
            let trailing_from = (!group).then(|| trailing_text_from(rel, last_tool)).flatten();
            let mh = if has_trailing_text(m, trailing_from) {
                message_hash(m, edits, trailing_from)
            } else {
                *slot.get_or_insert_with(|| message_hash(m, edits, None))
            };
            mh.hash(&mut h);
        }
        let combined = h.finish();
        entry.ranges.insert((range.start, group), (range.end, combined));
        combined
    })
}

fn hash_uncached(messages: &[Message], edits: bool, group: bool) -> u64 {
    let last_tool = (!group).then(|| last_tool_in(messages)).flatten();
    let mut h = DefaultHasher::new();
    messages.len().hash(&mut h);
    for (rel, m) in messages.iter().enumerate() {
        message_hash(m, edits, (!group).then(|| trailing_text_from(rel, last_tool)).flatten()).hash(&mut h);
    }
    h.finish()
}

/// The `(rel_msg, part)` of the last `Part::Tool` in `messages`.
fn last_tool_in(messages: &[Message]) -> Option<(usize, usize)> {
    for (mi, m) in messages.iter().enumerate().rev() {
        let step = match m {
            Message::Assistant(a) => Some(a),
            Message::Note { step, .. } => Some(&**step),
            _ => None,
        };
        if let Some(a) = step
            && let Some(pi) = a.parts.iter().rposition(|p| matches!(p, Part::Tool { .. }))
        {
            return Some((mi, pi));
        }
    }
    None
}

/// First part index in `rel` that comes after `last_tool`, if any.
fn trailing_text_from(rel: usize, last_tool: Option<(usize, usize)>) -> Option<usize> {
    match last_tool {
        None => Some(0),
        Some((tm, tp)) if rel == tm => Some(tp + 1),
        Some((tm, _)) if rel > tm => Some(0),
        Some(_) => None,
    }
}

/// Whether `m` has a non-commentary `Part::Text` at or after `trailing_from`, whose hash differs
/// from its pre-tool commentary hash.
fn has_trailing_text(m: &Message, trailing_from: Option<usize>) -> bool {
    let Some(from) = trailing_from else { return false };
    let step = match m {
        Message::Assistant(a) => Some(a),
        Message::Note { step, .. } => Some(&**step),
        _ => None,
    };
    step.is_some_and(|a| {
        a.parts.iter().enumerate().skip(from).any(|(pi, p)| {
            matches!(p, Part::Text { .. }) && a.text_phase(pi) != Some(TextPhase::Commentary)
        })
    })
}

fn message_hash(m: &Message, edits: bool, trailing_from: Option<usize>) -> u64 {
    let mut h = DefaultHasher::new();
    if let Message::Notice(n) = m {
        (3u8, &n.id, format!("{:?}", n.kind)).hash(&mut h);
    }
    let step = match m {
        Message::Assistant(a) => Some(a),
        Message::Note { step, .. } => Some(&**step),
        _ => None,
    };
    if let Some(a) = step {
        (&a.id, a.completed, a.parts.len(), &a.text_phases).hash(&mut h);
        for (pi, p) in a.parts.iter().enumerate() {
            match p {
                Part::Tool { id, name, title, status, input, files, metadata } => {
                    let call = crate::tools::Call { id, name, status, input, metadata };
                    let empty_input = input.as_object().is_none_or(|o| o.is_empty());
                    let out = opencode_kit::model::tool_output(status, metadata).unwrap_or("");
                    let ob = out.as_bytes();
                    (
                        0u8,
                        id,
                        name,
                        title,
                        std::mem::discriminant(status),
                        empty_input,
                        crate::tools::path(input),
                        files.len(),
                        crate::tools::file_draws_card(&call),
                        crate::tools::skill_name(&call),
                    )
                        .hash(&mut h);
                    (
                        input["command"].as_str(),
                        input["background"].as_bool(),
                        metadata["shellID"].as_str(),
                        metadata["error"].as_bool(),
                        opencode_kit::model::tool_error(metadata).map(str::len),
                        ob.len(),
                        &ob[..ob.len().min(16)],
                        &ob[ob.len().saturating_sub(16)..],
                        metadata["status"].as_str(),
                        metadata["exit"].as_i64(),
                        metadata["loaded"].as_array().map(Vec::len),
                        // The group's label names up to two edited files (`activity::label`).
                        metadata["files"].as_array().map(|f| (f.len(), f.first().and_then(|x| x["file"].as_str()), f.get(1).and_then(|x| x["file"].as_str()))),
                    )
                        .hash(&mut h);
                    // A script's changes name the group as they arrive; progress that adds
                    // none keeps the row.
                    if edits {
                        crate::activity::rules::script_changes(name, status, metadata)
                            .for_each(|(i, f)| (i, f["file"].as_str(), crate::tools::script::is_card(f)).hash(&mut h));
                    }
                    if name == "execute" {
                        // Flattening runs regardless of `full_codemode`, so always hash inner calls.
                        let calls = metadata["toolCalls"].as_array();
                        calls.map(Vec::len).hash(&mut h);
                        for c in calls.into_iter().flatten() {
                            (
                                c["tool"].as_str(),
                                c["status"].as_str(),
                                c["input"]["method"].as_str(),
                                c["input"]["filePath"].as_str(),
                                c["input"]["path"].as_str(),
                                c["input"]["namespace"].as_str(),
                                c["input"]["query"].as_str(),
                                c["input"]["command"].as_str(),
                                c["input"]["url"].as_str(),
                                c["input"]["label"].as_str(),
                                c["input"].as_object().map(serde_json::Map::len),
                            )
                                .hash(&mut h);
                        }
                    }
                }
                Part::Reasoning { text, started, completed } => (1u8, text, started, completed).hash(&mut h),
                // Final-answer text after the turn's last tool stays outside `c-` groups, so
                // streaming token deltas needn't bust group memos once the text is non-empty.
                Part::Text { text } => {
                    let trailing = trailing_from.is_some_and(|from| pi >= from)
                        && a.text_phase(pi) != Some(TextPhase::Commentary);
                    if trailing {
                        (2u8, !text.trim().is_empty()).hash(&mut h);
                    } else {
                        (2u8, text.len()).hash(&mut h);
                    }
                }
            }
        }
    }
    h.finish()
}
