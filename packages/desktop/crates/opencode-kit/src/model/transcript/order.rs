//! Chronological transcript ordering and revert-boundary comparison for non-monotonic message IDs.
//!
//! Server message IDs do not sort strictly in transcript order (steered prompts, synthetic
//! automation/shell/compaction IDs, and mixed ID schemes). Ordering compares each message's own
//! timestamp first (recorded creation time, then decoded ULID timestamp), falling back to a
//! bounded predecessor scan only for timestamp-less items and same-family ID order on ties.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use super::super::{
    Assistant, Message, OptTimestamp, Part, ProseText, ReasoningText, user_created,
};

/// Max preceding messages scanned when resolving an effective timestamp for a timestamp-less item.
const PREDECESSOR_SCAN_LIMIT: usize = 64;

#[inline]
fn crockford_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'H' => Some(b - b'A' + 10),
        b'a'..=b'h' => Some(b - b'a' + 10),
        b'J'..=b'K' => Some(b - b'J' + 18),
        b'j'..=b'k' => Some(b - b'j' + 18),
        b'M'..=b'N' => Some(b - b'M' + 20),
        b'm'..=b'n' => Some(b - b'm' + 20),
        b'P'..=b'T' => Some(b - b'P' + 22),
        b'p'..=b't' => Some(b - b'p' + 22),
        b'V'..=b'Z' => Some(b - b'V' + 27),
        b'v'..=b'z' => Some(b - b'v' + 27),
        _ => None,
    }
}

/// Recorded creation timestamp (ms) of `m`, when known and positive.
pub fn message_created(m: &Message) -> Option<i64> {
    match m {
        Message::User { id, .. } => user_created(id).filter(|&ts| ts > 0),
        Message::Assistant(a) => (a.created > 0).then_some(a.created),
        Message::Note { step, .. } => (step.created > 0).then_some(step.created),
        Message::Compaction(c) => (c.created > 0).then_some(c.created),
        Message::Notice(_) => None,
    }
}

/// Decodes a 48-bit millisecond ULID timestamp from `id` (after stripping an optional `"msg_"` or
/// `"evt_"` prefix), validating all 26 Crockford Base32 characters and the `<= '7'` leading digit.
///
/// Server IDs (`packages/schema/src/identifier.ts`) are not ULIDs: 12 lowercase hex digits
/// (`ms * 0x1000 + counter`, truncated to 48 bits) then 14 random base62 characters. About 1 in 7
/// of them still passes the Crockford check and decodes to a far-future time, which made every
/// loaded message sort before an unloaded revert boundary (`opencode#76553`). Those IDs return
/// `None` so callers fall back to recorded timestamps and same-family ID order, which follows
/// the hex time prefix.
pub(in crate::model) fn ulid_timestamp_ms(id: &str) -> Option<i64> {
    let body = id.strip_prefix("msg_").or_else(|| id.strip_prefix("evt_")).unwrap_or(id);
    let bytes = body.as_bytes();
    if bytes.len() != 26 || !(b'0'..=b'7').contains(&bytes[0]) {
        return None;
    }
    if bytes[..12].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut ts: u64 = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let v = crockford_val(b)?;
        if i < 10 {
            ts = (ts << 5) | u64::from(v);
        }
    }
    (ts > 0).then_some(ts as i64)
}

/// ID scheme family so lexical comparisons never cross incompatible prefixes:
/// `0` = normal/ULID, `1` = `msg_aut_`, `2` = `msg_shell_`, `3` = `msg_compaction_`.
#[inline]
pub(in crate::model) fn synthetic_family(id: &str) -> u8 {
    if id.starts_with("msg_aut_") {
        1
    } else if id.starts_with("msg_shell_") {
        2
    } else if id.starts_with("msg_compaction_") {
        3
    } else {
        0
    }
}

/// `m`'s own timestamp (ms): recorded creation timestamp first, then decoded ULID timestamp.
#[inline]
pub(in crate::model) fn own_created(m: &Message) -> Option<i64> {
    message_created(m).or_else(|| {
        let id = m.id();
        (synthetic_family(id) == 0).then(|| ulid_timestamp_ms(id)).flatten()
    })
}

fn effective_created_at(messages: &[Message], idx: usize) -> Option<i64> {
    let m = messages.get(idx)?;
    if let Some(ts) = own_created(m) {
        return Some(ts);
    }
    let start = idx.saturating_sub(PREDECESSOR_SCAN_LIMIT);
    (start..idx).rev().find_map(|i| own_created(&messages[i]))
}

/// Whether `m` belongs strictly before `messages[idx]` in transcript order.
pub(in crate::model) fn precedes_at(m: &Message, messages: &[Message], idx: usize) -> bool {
    let Some(other) = messages.get(idx) else { return false };
    let m_id = m.id();
    let o_id = other.id();
    if let (Some(mt), Some(ot)) = (own_created(m), effective_created_at(messages, idx))
        && mt != ot
    {
        return mt < ot;
    }
    synthetic_family(m_id) == synthetic_family(o_id) && m_id < o_id
}

/// Insertion index for `m` within `lower_bound..=upper_bound` (`O(1)` for normal tail appends).
pub(in crate::model) fn insert_pos_between(
    m: &Message,
    messages: &[Message],
    lower_bound: usize,
    upper_bound: usize,
) -> usize {
    let len = messages.len();
    let low = lower_bound.min(len);
    let mut at = upper_bound.min(len).max(low);
    while at > low && precedes_at(m, messages, at - 1) {
        at -= 1;
    }
    at
}

/// Unloaded revert-boundary predicate: compares timestamps first, breaking same-millisecond
/// ties (or missing timestamps) lexically only within the same [`synthetic_family`].
#[inline]
pub(in crate::model) fn id_on_or_after_boundary(
    id: &str,
    id_ts: Option<i64>,
    boundary: &str,
    b_ts: Option<i64>,
) -> bool {
    if let (Some(mt), Some(bt)) = (id_ts, b_ts)
        && mt != bt
    {
        return mt > bt;
    }
    synthetic_family(id) == synthetic_family(boundary) && id >= boundary
}

/// Whether `messages[idx]` falls at or after an unloaded staged-revert `boundary`.
pub(in crate::model) fn on_or_after_unloaded_boundary(
    messages: &[Message],
    idx: usize,
    boundary: &str,
) -> bool {
    let Some(m) = messages.get(idx) else { return false };
    let b_ts = (synthetic_family(boundary) == 0)
        .then(|| ulid_timestamp_ms(boundary))
        .flatten();
    id_on_or_after_boundary(m.id(), effective_created_at(messages, idx), boundary, b_ts)
}

/// Preserves live-streamed text and reasoning on an open assistant step when a page read lags
/// behind SSE deltas (`#2482`, `opencode#68097`). Returns `false` when the fetched copy has fewer
/// parts than the live step and should be skipped wholesale.
pub(super) fn merge_open_assistant_parts(
    old: &Assistant,
    new: &mut Assistant,
    keep_streaming: &mut Vec<(bool, usize)>,
) -> bool {
    if old.parts.len() > new.parts.len() {
        return false;
    }
    let both_open = old.completed.is_none() && !old.has_error() && !new.has_error();
    let (mut text_ord, mut reasoning_ord) = (0usize, 0usize);
    new.parts.update_each(|idx, fresh_part| {
        let shown = old.parts.get(idx);
        match fresh_part {
            Part::Text { text: f } => {
                let ord = text_ord;
                text_ord += 1;
                if let Some(Part::Text { text: o }) = shown && o.starts_with_prose(f) {
                    if both_open { keep_streaming.push((true, ord)); }
                    let mut changed = false;
                    if o.len() > f.len() { *f = o.clone(); changed = true; }
                    f.ensure_live();
                    return changed;
                }
                false
            }
            Part::Reasoning { text: f, completed: f_done, .. } => {
                let ord = reasoning_ord;
                reasoning_ord += 1;
                if let Some(Part::Reasoning { text: o, completed: o_done, .. }) = shown
                    && o.starts_with_reasoning(f)
                {
                    if both_open && f_done.is_none() && o_done.is_none() {
                        keep_streaming.push((false, ord));
                    }
                    let mut changed = false;
                    if f_done.is_none() && o_done.is_some() {
                        *f_done = *o_done;
                        changed = true;
                    }
                    if o.len() > f.len() {
                        *f = o.clone();
                        changed = true;
                    }
                    if f_done.is_some() { f.settle(); } else { f.ensure_live(); }
                    return changed;
                }
                false
            }
            Part::Tool(_) => false,
        }
    });
    for &(idx, phase) in old.text_phases() {
        if new.text_phase(idx).is_none() {
            new.set_text_phase(idx, phase);
        }
    }
    true
}

pub(super) fn new_stream_part(
    is_text: bool,
    text: String,
    started: i64,
    completed: OptTimestamp,
) -> Part {
    if is_text {
        let text = if completed.is_some() {
            ProseText::settled(&text)
        } else {
            ProseText::live(text)
        };
        Part::Text { text }
    } else {
        let text = if completed.is_some() {
            ReasoningText::settled(&text)
        } else {
            ReasoningText::live(text)
        };
        Part::Reasoning { text, started, completed }
    }
}

/// Where a step's text or reasoning part with `ordinal` sits in its mixed `parts`. The server
/// counts each kind on its own (a step's first thought and first answer are both 0), so it's
/// the ordinal-th part of that kind. Without an ordinal, the last part if it's that kind.
pub(super) fn slot(parts: &[Part], text: bool, ordinal: Option<usize>) -> Option<usize> {
    let kind = |p: &Part| {
        if text { matches!(p, Part::Text { .. }) } else { matches!(p, Part::Reasoning { .. }) }
    };
    match ordinal {
        Some(o) => parts.iter().enumerate().filter(|(_, p)| kind(p)).nth(o).map(|(i, _)| i),
        None => parts.last().filter(|p| kind(p)).map(|_| parts.len() - 1),
    }
}

pub(super) fn all_unique_non_empty(messages: &[Message]) -> bool {
    if messages.len() <= 32 {
        return messages
            .iter()
            .enumerate()
            .all(|(i, m)| !m.id().is_empty() && messages[..i].iter().all(|o| o.id() != m.id()));
    }
    let mut seen = HashSet::with_capacity(messages.len());
    messages.iter().all(|m| !m.id().is_empty() && seen.insert(m.id()))
}

pub(super) fn restamp_message(m: &mut Message) {
    match m {
        Message::Assistant(a) => a.restamp_parts(),
        Message::Note { step, .. } => step.restamp_parts(),
        _ => {}
    }
}
