//! Lazy, byte-capped per-transcript SipHash index of `task` and `subagent` tool-call locations,
//! owned by [`super::TranscriptIndex`] and accounted in [`super::TranscriptIndex::heap_bytes`].

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::num::NonZeroU64;

use super::super::{Message, Part, ToolPart, ToolStatus};

/// Maximum owned heap bytes retained by a single transcript's lazy subagent call index.
const MAX_AGENT_CALL_INDEX_BYTES: usize = 256 * 1024;

pub(super) type CallLoc = (usize, usize);
/// Indexed `(ordinal, call_loc, next_loc)` for a `task`/`subagent` call naming a child session.
pub type CallWindowLoc = (usize, (usize, usize), Option<(usize, usize)>);

#[inline]
fn hash_table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let raw = (cap.saturating_mul(8).saturating_add(6) / 7).max(4);
    raw.checked_next_power_of_two()
        .unwrap_or(usize::MAX)
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
        .saturating_add(16)
}

#[inline]
fn next_vec_cap<T>(len: usize, cap: usize) -> usize {
    if len < cap {
        return cap;
    }
    let min = if size_of::<T>() == 1 { 8 } else if size_of::<T>() <= 1024 { 4 } else { 1 };
    cap.saturating_mul(2).max(min)
}

#[inline]
fn owned_bytes(map_cap: usize, key_bytes: usize, vec_bytes: usize, pending_cap: usize) -> usize {
    size_of::<AgentCallIndex>()
        .saturating_add(hash_table_bytes::<Box<str>, Vec<CallLoc>>(map_cap))
        .saturating_add(key_bytes)
        .saturating_add(vec_bytes)
        .saturating_add(pending_cap.saturating_mul(size_of::<(CallLoc, Option<NonZeroU64>)>()))
}

/// Whether `name` is one of the subagent-launching tool names (`task` or `subagent`).
#[inline]
pub(in crate::model) fn is_agent_tool_name(name: &str) -> bool {
    matches!(name, "task" | "subagent")
}

/// Child session ID targeted by a `task` or `subagent` tool call, excluding errored calls
/// that never received a `metadata.sessionID`.
pub fn subagent_call_child(t: &ToolPart) -> Option<&str> {
    if !is_agent_tool_name(t.name.as_str()) {
        return None;
    }
    let summary = t.payload.summary();
    if t.status == ToolStatus::Error && summary.meta_session_id().is_none() {
        return None;
    }
    summary.subagent_session()
}

fn tool_part_at(messages: &[Message], (mi, pi): CallLoc) -> Option<&ToolPart> {
    let Some(Message::Assistant(a)) = messages.get(mi) else { return None };
    if let Some(Part::Tool(t)) = a.parts.get(pi) { Some(t.as_ref()) } else { None }
}

fn scan_agent_window(messages: &[Message], call: &str, child: &str) -> Option<CallWindowLoc> {
    let (mut index, mut found) = (0usize, None);
    for (mi, m) in messages.iter().enumerate() {
        let Message::Assistant(a) = m else { continue };
        for (pi, p) in a.parts.iter().enumerate() {
            let Part::Tool(t) = p else { continue };
            if subagent_call_child(t) != Some(child) {
                continue;
            }
            if let Some((k, loc)) = found {
                return Some((k, loc, Some((mi, pi))));
            }
            if &*t.id == call {
                found = Some((index, (mi, pi)));
            }
            index += 1;
        }
    }
    found.map(|(k, loc)| (k, loc, None))
}

#[derive(Debug)]
pub(super) struct AgentCallIndex {
    /// SipHash-keyed map from untrusted wire child session ID to ordered `(msg_idx, part_idx)`.
    by_child: HashMap<Box<str>, Vec<CallLoc>>,
    /// Newest `Message::Assistant` index and observed `parts.len()` (catches direct story appends
    /// to the newest assistant even when followed by trailing notices).
    last_asst: Option<(usize, usize)>,
    /// `ToolStatus::Pending` agent-tool slots (catches direct story `parts.set` replacements that
    /// keep `parts.len()` unchanged; all `Transcript` tool mutations clear via `tool_events`).
    pending: Vec<(CallLoc, Option<NonZeroU64>)>,
    has_empty_id: bool,
    bytes: usize,
}

impl AgentCallIndex {
    fn is_fresh(&mut self, messages: &[Message]) -> bool {
        let asst_ok = match self.last_asst {
            None => true,
            Some((mi, plen)) => match messages.get(mi) {
                Some(Message::Assistant(a)) if a.parts.len() == plen => true,
                Some(Message::Assistant(a))
                    if a.parts.len() > plen
                        && !a.parts[plen..].iter().any(|p| {
                            matches!(p, Part::Tool(t) if is_agent_tool_name(t.name.as_str()))
                        }) =>
                {
                    self.last_asst = Some((mi, a.parts.len()));
                    true
                }
                _ => false,
            },
        };
        asst_ok
            && self.pending.iter().all(|&((mi, pi), pgen)| {
                matches!(
                    messages.get(mi),
                    Some(Message::Assistant(a)) if pgen.is_some() && a.part_gen(pi) == pgen
                )
            })
    }

    fn lookup(&self, messages: &[Message], call: &str, child: &str) -> Option<Option<CallWindowLoc>> {
        if call.is_empty() && !self.has_empty_id {
            return Some(None);
        }
        let Some(locs) = self.by_child.get(child) else {
            return Some(None);
        };
        let mut found = None;
        for (k, &loc) in locs.iter().enumerate() {
            let t = tool_part_at(messages, loc)?;
            if subagent_call_child(t) != Some(child) {
                return None;
            }
            if let Some((fi, floc)) = found {
                return Some(Some((fi, floc, Some(loc))));
            }
            if &*t.id == call {
                found = Some((k, loc));
            }
        }
        Some(found.map(|(fi, floc)| (fi, floc, None)))
    }
}

#[derive(Debug, Default)]
pub(super) enum AgentCalls {
    #[default]
    Unbuilt,
    Ready(Box<AgentCallIndex>),
    OverBudget,
}

impl AgentCalls {
    #[inline]
    pub(super) fn clear(&mut self) {
        *self = Self::Unbuilt;
    }

    pub(super) fn on_push_assistant(&mut self, index: usize, empty: bool) {
        if empty {
            if let Self::Ready(idx) = self {
                idx.last_asst = Some((index, 0));
            }
        } else {
            *self = Self::Unbuilt;
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Ready(idx) => idx.bytes,
            Self::Unbuilt | Self::OverBudget => 0,
        }
    }

    fn build(messages: &[Message]) -> Self {
        let mut by_child: HashMap<Box<str>, Vec<CallLoc>> = HashMap::new();
        let mut last_asst = None;
        let mut pending: Vec<(CallLoc, Option<NonZeroU64>)> = Vec::new();
        let (mut has_empty_id, mut key_bytes, mut vec_bytes) = (false, 0usize, 0usize);
        let mut bytes = size_of::<AgentCallIndex>();
        for (mi, m) in messages.iter().enumerate() {
            let Message::Assistant(a) = m else { continue };
            last_asst = Some((mi, a.parts.len()));
            for (pi, p) in a.parts.iter().enumerate() {
                let Part::Tool(t) = p else { continue };
                if !is_agent_tool_name(t.name.as_str()) {
                    continue;
                }
                has_empty_id |= t.id.is_empty();
                if t.status == ToolStatus::Pending {
                    let next_pcap = next_vec_cap::<(CallLoc, Option<NonZeroU64>)>(pending.len(), pending.capacity());
                    if owned_bytes(by_child.capacity(), key_bytes, vec_bytes, next_pcap) > MAX_AGENT_CALL_INDEX_BYTES {
                        return Self::OverBudget;
                    }
                    pending.push(((mi, pi), a.part_gen(pi)));
                }
                if let Some(child) = subagent_call_child(t) {
                    let map_cap = by_child.capacity();
                    if let Some(list) = by_child.get_mut(child) {
                        let before = list.capacity();
                        let next_lcap = next_vec_cap::<CallLoc>(list.len(), before);
                        let next_vecs = vec_bytes.saturating_add(
                            next_lcap.saturating_sub(before).saturating_mul(size_of::<CallLoc>()),
                        );
                        if owned_bytes(map_cap, key_bytes, next_vecs, pending.capacity()) > MAX_AGENT_CALL_INDEX_BYTES {
                            return Self::OverBudget;
                        }
                        list.push((mi, pi));
                        vec_bytes = vec_bytes.saturating_add(
                            list.capacity().saturating_sub(before).saturating_mul(size_of::<CallLoc>()),
                        );
                    } else {
                        let next_cap = if by_child.len() < map_cap { map_cap } else { map_cap.saturating_mul(2).max(3) };
                        let next_keys = key_bytes.saturating_add(child.len());
                        let next_vecs = vec_bytes.saturating_add(size_of::<CallLoc>());
                        if owned_bytes(next_cap, next_keys, next_vecs, pending.capacity()) > MAX_AGENT_CALL_INDEX_BYTES {
                            return Self::OverBudget;
                        }
                        let list = vec![(mi, pi)];
                        key_bytes = next_keys;
                        vec_bytes = vec_bytes.saturating_add(
                            list.capacity().saturating_mul(size_of::<CallLoc>()),
                        );
                        by_child.insert(Box::from(child), list);
                    }
                }
                bytes = owned_bytes(by_child.capacity(), key_bytes, vec_bytes, pending.capacity());
                if bytes > MAX_AGENT_CALL_INDEX_BYTES {
                    return Self::OverBudget;
                }
            }
        }
        Self::Ready(Box::new(AgentCallIndex {
            by_child,
            last_asst,
            pending,
            has_empty_id,
            bytes,
        }))
    }

    pub(super) fn lookup(&mut self, messages: &[Message], call: &str, child: &str) -> Option<CallWindowLoc> {
        let stale = match self {
            Self::Ready(idx) => !idx.is_fresh(messages),
            Self::Unbuilt | Self::OverBudget => false,
        };
        if stale {
            *self = Self::Unbuilt;
        }
        if matches!(self, Self::Unbuilt) {
            *self = Self::build(messages);
        }
        let result = match self {
            Self::Ready(idx) => idx.lookup(messages, call, child),
            Self::Unbuilt | Self::OverBudget => None,
        };
        match result {
            Some(hit) => hit,
            None => {
                if matches!(self, Self::Ready(_)) {
                    *self = Self::Unbuilt;
                }
                scan_agent_window(messages, call, child)
            }
        }
    }
}
