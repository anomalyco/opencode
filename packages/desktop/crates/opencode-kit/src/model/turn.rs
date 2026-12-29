//! A turn's measurements, as OpenCode's `SessionTurn` takes them
//! (`packages/util/src/session-turn.ts`), the TUI's and Desktop's reply footers read them,
//! plus the incremental `O(1)` / `O(log T)` sidecar index maintained by [`super::Transcript`].

mod agent_calls;

pub use self::agent_calls::{CallWindowLoc, subagent_call_child};
pub(super) use self::agent_calls::is_agent_tool_name;
use self::agent_calls::AgentCalls;

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use rustc_hash::FxHasher;

use super::{Assistant, Message, Notice, NoticeKind, Part};

/// Above this rate, treat the first output as a buffered burst and count from dispatch.
const MAX_DECODE_TOKENS_PER_SECOND: f64 = 3_000.0;

/// Output and reasoning tokens per second while the provider streamed them, over the steps of
/// the turn up to message `index`; `None` until every one of those steps has streamed
/// (`SessionTurn.tokensPerSecond`, `packages/util/src/session-turn.ts`).
pub fn tokens_per_second(messages: &[Message], index: usize) -> Option<f64> {
    tokens_per_second_with_legacy(messages, index, legacy(messages))
}

/// Like [`tokens_per_second`], accepting a precomputed `is_legacy` (`!messages.iter().any(idle)`)
/// so callers with a [`super::Transcript`] avoid an `O(N)` full-transcript idle scan per footer.
pub fn tokens_per_second_with_legacy(messages: &[Message], index: usize, is_legacy: bool) -> Option<f64> {
    let end = (index + 1).min(messages.len());
    let start = input_index(messages, end, is_legacy).map_or(0, |i| i + 1);
    let (mut output, mut total) = (0.0, 0.0);
    for m in &messages[start.min(end)..end] {
        let Message::Assistant(a) = m else { continue };
        let streamed = a.streamed.get()?;
        let usage = a.tokens().unwrap_or_default();
        let tokens = usage.output as f64 + usage.reasoning as f64;
        let request = streamed.saturating_sub(a.created).max(0);
        let decode = a.first_token.get().map(|first| (streamed - first).max(0));
        // A buffered response or hidden reasoning can include tokens generated before
        // the first output event. Count that step from dispatch, preserving other steps' windows.
        let duration = match decode {
            Some(ms) if tokens <= ms as f64 / 1000.0 * MAX_DECODE_TOKENS_PER_SECOND
                && !hidden_reasoning(a, usage.reasoning) => ms,
            _ => request,
        };
        total += duration as f64;
        output += tokens;
    }
    if output <= 0.0 || total <= 0.0 { return None; }
    Some(output / (total / 1000.0))
}

/// Less than one UTF-16 code unit of visible reasoning per reported reasoning token.
fn hidden_reasoning(step: &Assistant, reasoning: u64) -> bool {
    if reasoning == 0 { return false; }
    let visible: u64 = step.parts.iter().filter_map(|part| match part {
        Part::Reasoning { text, .. } => Some(text.utf16_len() as u64),
        _ => None,
    }).sum();
    visible < reasoning
}

/// Whether the session has no idle markers, so a turn starts at its nearest prompt (`SessionTurn.legacy`).
fn legacy(messages: &[Message]) -> bool { !messages.iter().any(idle) }

/// Where the turn ending before `end` starts (`inputIndex`, `session-turn.ts:69-82`): the nearest
/// input in legacy sessions, otherwise the first input after the previous idle marker.
fn input_index(messages: &[Message], end: usize, legacy: bool) -> Option<usize> {
    let mut found = None;
    for i in (0..end).rev() {
        let m = &messages[i];
        if idle(m) { return found.or(Some(i)); }
        if !input(m) { continue; }
        if legacy { return Some(i); }
        found = Some(i);
    }
    found
}

fn idle(m: &Message) -> bool { matches!(m, Message::Notice(Notice { kind: NoticeKind::Idle(_), .. })) }

/// A `user` or `synthetic` message: a prompt, or what a run started from without one.
fn input(m: &Message) -> bool {
    matches!(m, Message::User { .. } | Message::Notice(Notice { kind: NoticeKind::Restart | NoticeKind::Finished(_) | NoticeKind::Job { .. } | NoticeKind::External(_), .. }))
}

// ---------------------------------------------------------------------------------------------
// Incremental O(1) / O(log T) sidecar index for `Transcript`

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct IndexStamp {
    synced: bool,
    len: usize,
    ptr: usize,
    structural_rev: u64,
    first_sig: u64,
    mid_sig: u64,
    last_sig: u64,
    text_msg_sig: u64,
}

impl IndexStamp {
    fn capture(messages: &[Message], structural_rev: u64, last_text_msg: Option<usize>) -> Self {
        Self {
            synced: true,
            len: messages.len(),
            ptr: messages.as_ptr() as usize,
            structural_rev,
            first_sig: msg_sig(messages.first()),
            mid_sig: msg_sig(messages.get(messages.len() / 2)),
            last_sig: msg_sig(messages.last()),
            text_msg_sig: last_text_msg.map_or(0, |mi| msg_sig(messages.get(mi))),
        }
    }

    #[inline]
    fn matches(&self, messages: &[Message], structural_rev: u64, last_text_msg: Option<usize>) -> bool {
        self.synced
            && self.len == messages.len()
            && self.ptr == messages.as_ptr() as usize
            && self.structural_rev == structural_rev
            && self.first_sig == msg_sig(messages.first())
            && self.mid_sig == msg_sig(messages.get(messages.len() / 2))
            && self.last_sig == msg_sig(messages.last())
            && self.text_msg_sig == last_text_msg.map_or(0, |mi| msg_sig(messages.get(mi)))
    }
}

/// Compact `O(1)` message fingerprint covering ID, completion/error flags, and assistant `parts`
/// shape (count + last part length/gen for prose) so direct external edits (`push`, `truncate`,
/// `retain`, `splice`, `a.parts.push`, or in-place replacements) invalidate stale indices.
fn msg_sig(m: Option<&Message>) -> u64 {
    let Some(m) = m else { return 0 };
    let mut h = FxHasher::default();
    std::mem::discriminant(m).hash(&mut h);
    m.id().hash(&mut h);
    match m {
        Message::Assistant(a) => {
            (a.completed.is_none(), a.has_error(), a.parts.len()).hash(&mut h);
            if let Some(last_pi) = a.parts.len().checked_sub(1) {
                match a.parts.get(last_pi) {
                    Some(Part::Text { text }) => (0u8, text.len(), a.part_gen(last_pi)).hash(&mut h),
                    Some(Part::Reasoning { text, .. }) => (1u8, text.len()).hash(&mut h),
                    Some(Part::Tool(t)) => (2u8, std::mem::discriminant(&t.status)).hash(&mut h),
                    None => {}
                }
            }
        }
        Message::Note { failed, step, .. } => (failed, step.parts.len()).hash(&mut h),
        Message::Notice(n) => std::mem::discriminant(&n.kind).hash(&mut h),
        Message::User { .. } | Message::Compaction(_) => {}
    }
    h.finish()
}

pub(super) fn user_shell_id(m: &Message) -> Option<&str> {
    let Message::Note { step, .. } = m else { return None };
    step.parts.iter().find_map(|p| match p {
        Part::Tool(t) => t.payload.summary().shell_id().filter(|id| !id.is_empty()),
        _ => None,
    })
}

#[inline] fn is_non_empty_text(p: &Part) -> bool { matches!(p, Part::Text { text } if !text.is_blank()) }
#[inline] fn assistant_last_text(a: &Assistant) -> Option<usize> { a.parts.iter().rposition(is_non_empty_text) }
#[inline] fn message_last_text(m: &Message) -> Option<usize> { match m { Message::Assistant(a) => assistant_last_text(a), _ => None } }
#[inline] fn is_turn_boundary(m: &Message) -> bool { matches!(m, Message::User { .. } | Message::Note { .. }) }
#[inline] fn is_incomplete_assistant(m: &Message) -> bool { matches!(m, Message::Assistant(a) if a.completed.is_none()) }
#[inline] fn is_open_assistant(m: &Message) -> bool { matches!(m, Message::Assistant(a) if a.completed.is_none() && !a.has_error()) }

fn scan_last_text_part(messages: &[Message], end: usize) -> Option<(usize, usize)> {
    messages[..end.min(messages.len())].iter().enumerate().rev().find_map(|(mi, m)| message_last_text(m).map(|pi| (mi, pi)))
}

fn scan_last_text_msg(messages: &[Message], end: usize) -> Option<usize> {
    scan_last_text_part(messages, end).map(|(mi, _)| mi)
}

fn insert_sorted(v: &mut Vec<usize>, idx: usize) {
    if let Err(pos) = v.binary_search(&idx) { v.insert(pos, idx); }
}

fn remove_sorted(v: &mut Vec<usize>, idx: usize) {
    if let Ok(pos) = v.binary_search(&idx) { v.remove(pos); }
}

fn shift_sorted_from(v: &mut [usize], from: usize) {
    let pos = v.partition_point(|&i| i < from);
    for slot in &mut v[pos..] { *slot += 1; }
}

fn drain_sorted_prefix(v: &mut Vec<usize>, count: usize) {
    let cut = v.partition_point(|&i| i < count);
    v.drain(..cut);
    for slot in v.iter_mut() { *slot -= count; }
}

fn prepend_sorted(v: &mut Vec<usize>, prefix: Vec<usize>, added: usize) {
    if prefix.is_empty() {
        for slot in v.iter_mut() { *slot += added; }
        return;
    }
    let mut next = Vec::with_capacity(prefix.len() + v.len());
    next.extend(prefix);
    next.extend(v.iter().map(|&i| i + added));
    *v = next;
}

fn shrink_vec_slack(v: &mut Vec<usize>) {
    if v.is_empty() {
        if v.capacity() > 0 { v.shrink_to_fit(); }
    } else if v.capacity() > v.len().saturating_mul(2).saturating_add(32) {
        v.shrink_to(v.len().saturating_add(16));
    }
}

/// Thread-safe, zero-lock-on-`&mut` sidecar wrapper holding [`TranscriptIndex`].
/// Clones reset to unsynced (zero allocation) so `Transcript::clone` stays cheap.
#[derive(Debug, Default)]
pub(super) struct IndexCell(Mutex<TranscriptIndex>);

impl Clone for IndexCell {
    fn clone(&self) -> Self { Self::default() }
}

impl IndexCell {
    pub(super) fn new_for(messages: &[Message], structural_rev: u64) -> Self {
        let mut idx = TranscriptIndex::default();
        idx.rebuild(messages, structural_rev);
        Self(Mutex::new(idx))
    }

    #[inline]
    pub(super) fn get_mut(&mut self) -> &mut TranscriptIndex {
        self.0.get_mut().unwrap_or_else(PoisonError::into_inner)
    }

    #[inline]
    pub(super) fn with_synced<R>(&self, messages: &[Message], structural_rev: u64, f: impl FnOnce(&mut TranscriptIndex) -> R) -> R {
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        guard.ensure_synced(messages, structural_rev);
        f(&mut guard)
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).heap_bytes()
    }
}

#[derive(Debug, Default)]
pub(super) struct TranscriptIndex {
    stamp: IndexStamp,
    id_to_idx: HashMap<Box<str>, usize>,
    /// Tracks whether any duplicate message ID was observed so removals rebuild safely instead of
    /// dropping a surviving duplicate occurrence.
    has_duplicate_ids: bool,
    /// Maps each composer (`!`) shell ID to `(earliest_idx, latest_idx)` in `messages`.
    user_shells: HashMap<Arc<str>, (usize, usize)>,
    user_indices: Vec<usize>,
    turn_boundaries: Vec<usize>,
    idle_indices: Vec<usize>,
    incomplete_steps: Vec<usize>,
    open_step_count: usize,
    last_text_part: Option<(usize, usize)>,
    prev_turn_text_msg: Option<usize>,
    cached_visible_len: Option<(Box<str>, usize)>,
    cached_revert_copy: Option<(Box<str>, bool, Option<usize>)>,
    agent_calls: AgentCalls,
}

impl TranscriptIndex {
    #[inline] fn last_text_msg(&self) -> Option<usize> { self.last_text_part.map(|(mi, _)| mi) }
    #[inline] pub(super) fn invalidate(&mut self) { self.stamp.synced = false; self.agent_calls.clear(); }
    #[inline] pub(super) fn clear_agent_calls(&mut self) { self.agent_calls.clear(); }
    #[inline] pub(super) fn is_synced(&self, messages: &[Message], structural_rev: u64) -> bool { self.stamp.matches(messages, structural_rev, self.last_text_msg()) }
    #[inline] pub(super) fn ensure_synced(&mut self, messages: &[Message], structural_rev: u64) { if !self.is_synced(messages, structural_rev) { self.rebuild(messages, structural_rev); } }

    pub(super) fn heap_bytes(&self) -> usize {
        let id_map = self.id_to_idx.capacity().saturating_mul(size_of::<Box<str>>() + size_of::<usize>() + 1)
            .saturating_add(self.id_to_idx.keys().fold(0usize, |a, k| a.saturating_add(k.len())));
        let shell_map = self.user_shells.capacity().saturating_mul(size_of::<Arc<str>>() + size_of::<(usize, usize)>() + 1)
            .saturating_add(self.user_shells.keys().fold(0usize, |a, k| a.saturating_add(k.len())));
        let vecs = self.user_indices.capacity()
            .saturating_add(self.turn_boundaries.capacity())
            .saturating_add(self.idle_indices.capacity())
            .saturating_add(self.incomplete_steps.capacity())
            .saturating_mul(size_of::<usize>());
        let memos = self.cached_visible_len.as_ref().map_or(0, |(b, _)| b.len())
            .saturating_add(self.cached_revert_copy.as_ref().map_or(0, |(b, _, _)| b.len()));
        id_map.saturating_add(shell_map).saturating_add(vecs).saturating_add(memos).saturating_add(self.agent_calls.heap_bytes())
    }

    fn record_shell(&mut self, sid: &str, idx: usize) {
        if let Some((first, last)) = self.user_shells.get_mut(sid) {
            *first = (*first).min(idx);
            *last = (*last).max(idx);
        } else {
            self.user_shells.insert(Arc::from(sid), (idx, idx));
        }
    }

    fn rebuild_shells_from_boundaries(&mut self, messages: &[Message]) {
        self.user_shells.clear();
        for &mi in &self.turn_boundaries {
            if let Some(m) = messages.get(mi) && let Some(sid) = user_shell_id(m) {
                if let Some((first, last)) = self.user_shells.get_mut(sid) {
                    *first = (*first).min(mi);
                    *last = (*last).max(mi);
                } else {
                    self.user_shells.insert(Arc::from(sid), (mi, mi));
                }
            }
        }
    }

    pub(super) fn rebuild(&mut self, messages: &[Message], structural_rev: u64) {
        self.id_to_idx.clear();
        self.has_duplicate_ids = false;
        self.user_shells.clear();
        self.user_indices.clear();
        self.turn_boundaries.clear();
        self.idle_indices.clear();
        self.incomplete_steps.clear();
        self.open_step_count = 0;
        self.last_text_part = None;
        self.prev_turn_text_msg = None;
        self.clear_revert_memos();
        self.agent_calls.clear();
        if !messages.is_empty() && self.id_to_idx.capacity() < messages.len() {
            self.id_to_idx.reserve(messages.len() - self.id_to_idx.len());
        }
        for (i, m) in messages.iter().enumerate() {
            let id = m.id();
            if self.id_to_idx.contains_key(id) { self.has_duplicate_ids = true; }
            else { self.id_to_idx.insert(Box::from(id), i); }
            match m {
                Message::User { .. } => { self.user_indices.push(i); self.turn_boundaries.push(i); }
                Message::Note { .. } => {
                    self.turn_boundaries.push(i);
                    if let Some(sid) = user_shell_id(m) { self.record_shell(sid, i); }
                }
                Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)) => self.idle_indices.push(i),
                Message::Assistant(a) => {
                    if a.completed.is_none() {
                        self.incomplete_steps.push(i);
                        if !a.has_error() { self.open_step_count += 1; }
                    }
                    if let Some(pi) = assistant_last_text(a) { self.last_text_part = Some((i, pi)); }
                }
                _ => {}
            }
        }
        self.recompute_prev_turn_text(messages);
        self.shrink_excess();
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    fn recompute_prev_turn_text(&mut self, messages: &[Message]) {
        self.prev_turn_text_msg = match self.turn_boundaries.last().copied() {
            None => None,
            Some(b) if self.last_text_part.is_some_and(|(m, _)| m < b) => self.last_text_part.map(|(m, _)| m),
            Some(b) => scan_last_text_msg(messages, b),
        };
    }

    fn recompute_open_count(&mut self, messages: &[Message]) {
        self.open_step_count = self.incomplete_steps.iter().filter(|&&i| messages.get(i).is_some_and(is_open_assistant)).count();
    }

    fn shrink_excess(&mut self) {
        if self.id_to_idx.capacity() > self.id_to_idx.len().saturating_mul(2).saturating_add(64) { self.id_to_idx.shrink_to_fit(); }
        if self.user_shells.capacity() > self.user_shells.len().saturating_mul(2).saturating_add(16) { self.user_shells.shrink_to_fit(); }
        shrink_vec_slack(&mut self.user_indices);
        shrink_vec_slack(&mut self.turn_boundaries);
        shrink_vec_slack(&mut self.idle_indices);
        shrink_vec_slack(&mut self.incomplete_steps);
    }

    fn clear_revert_memos(&mut self) { self.cached_visible_len = None; self.cached_revert_copy = None; }

    fn update_text_caches(&mut self, at: usize, new_pi: Option<usize>, messages: &[Message], boundary_changed: bool) {
        match (self.last_text_part, new_pi) {
            (Some((cur, _)), Some(pi)) if at >= cur => self.last_text_part = Some((at, pi)),
            (None, Some(pi)) => self.last_text_part = Some((at, pi)),
            (Some((cur, _)), None) if at == cur => self.last_text_part = scan_last_text_part(messages, at),
            _ => {}
        }
        if boundary_changed {
            self.recompute_prev_turn_text(messages);
        } else if let Some(&b) = self.turn_boundaries.last() && at < b {
            match (self.prev_turn_text_msg, new_pi) {
                (Some(cur), Some(_)) if at >= cur => self.prev_turn_text_msg = Some(at),
                (None, Some(_)) => self.prev_turn_text_msg = Some(at),
                (Some(cur), None) if at == cur => self.prev_turn_text_msg = scan_last_text_msg(messages, at),
                _ => {}
            }
        }
    }

    /// Incremental `O(1)` update after a single message was pushed onto `messages`.
    pub(super) fn on_push(&mut self, was_synced: bool, messages: &[Message], structural_rev: u64) {
        if !was_synced || self.stamp.len + 1 != messages.len() {
            self.rebuild(messages, structural_rev);
            return;
        }
        let i = messages.len() - 1;
        let m = &messages[i];
        let id = m.id();
        if self.id_to_idx.contains_key(id) { self.has_duplicate_ids = true; }
        else { self.id_to_idx.insert(Box::from(id), i); }
        match m {
            Message::User { .. } => {
                self.prev_turn_text_msg = self.last_text_part.map(|(mi, _)| mi);
                self.user_indices.push(i);
                self.turn_boundaries.push(i);
            }
            Message::Note { .. } => {
                self.prev_turn_text_msg = self.last_text_part.map(|(mi, _)| mi);
                self.turn_boundaries.push(i);
                if let Some(sid) = user_shell_id(m) { self.record_shell(sid, i); }
            }
            Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)) => self.idle_indices.push(i),
            Message::Assistant(a) => {
                if a.completed.is_none() {
                    self.incomplete_steps.push(i);
                    if !a.has_error() { self.open_step_count += 1; }
                }
                if let Some(pi) = assistant_last_text(a) { self.last_text_part = Some((i, pi)); }
                self.agent_calls.on_push_assistant(i, a.parts.is_empty());
            }
            _ => {}
        }
        self.clear_revert_memos();
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Incremental `O(1)` update after `messages[at]` changed completion or error state.
    pub(super) fn on_step_open_changed(&mut self, was_synced: bool, at: usize, messages: &[Message], structural_rev: u64) {
        if !was_synced { self.rebuild(messages, structural_rev); return; }
        if messages.get(at).is_some_and(is_incomplete_assistant) { insert_sorted(&mut self.incomplete_steps, at); }
        else { remove_sorted(&mut self.incomplete_steps, at); }
        self.recompute_open_count(messages);
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Incremental `O(1)` update after an assistant at `at` had a `Part::Text` added or mutated.
    pub(super) fn on_assistant_text_changed(&mut self, was_synced: bool, at: usize, messages: &[Message], structural_rev: u64) {
        if !was_synced { self.rebuild(messages, structural_rev); return; }
        let new_pi = messages.get(at).and_then(message_last_text);
        self.update_text_caches(at, new_pi, messages, false);
        self.cached_revert_copy = None;
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Incremental update after `messages[at]` was replaced (`merge_from`).
    pub(super) fn on_replace(&mut self, at: usize, old: &Message, messages: &[Message], structural_rev: u64) {
        let new = &messages[at];
        if old.id() != new.id() { self.rebuild(messages, structural_rev); return; }
        let (old_user, new_user) = (matches!(old, Message::User { .. }), matches!(new, Message::User { .. }));
        if old_user != new_user {
            if new_user { insert_sorted(&mut self.user_indices, at); } else { remove_sorted(&mut self.user_indices, at); }
        }
        let (old_tb, new_tb) = (is_turn_boundary(old), is_turn_boundary(new));
        let boundary_changed = old_tb != new_tb;
        if boundary_changed {
            if new_tb { insert_sorted(&mut self.turn_boundaries, at); } else { remove_sorted(&mut self.turn_boundaries, at); }
        }
        let (old_idle, new_idle) = (idle(old), idle(new));
        if old_idle != new_idle {
            if new_idle { insert_sorted(&mut self.idle_indices, at); } else { remove_sorted(&mut self.idle_indices, at); }
        }
        if user_shell_id(old) != user_shell_id(new) { self.rebuild_shells_from_boundaries(messages); }
        if is_incomplete_assistant(new) { insert_sorted(&mut self.incomplete_steps, at); }
        else { remove_sorted(&mut self.incomplete_steps, at); }
        self.recompute_open_count(messages);
        self.update_text_caches(at, message_last_text(new), messages, boundary_changed);
        if matches!(old, Message::Assistant(_)) || matches!(new, Message::Assistant(_)) { self.agent_calls.clear(); }
        self.clear_revert_memos();
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Incremental update after a message was inserted at `at` (`merge_from`).
    pub(super) fn on_insert(&mut self, at: usize, messages: &[Message], structural_rev: u64) {
        if at + 1 == messages.len() { self.on_push(true, messages, structural_rev); return; }
        for v in self.id_to_idx.values_mut() { if *v >= at { *v += 1; } }
        let m = &messages[at];
        let id = m.id();
        if let Some(existing) = self.id_to_idx.get_mut(id) {
            self.has_duplicate_ids = true;
            *existing = (*existing).min(at);
        } else {
            self.id_to_idx.insert(Box::from(id), at);
        }
        for (first, last) in self.user_shells.values_mut() {
            if *first >= at { *first += 1; }
            if *last >= at { *last += 1; }
        }
        if let Some(sid) = user_shell_id(m) { self.record_shell(sid, at); }
        shift_sorted_from(&mut self.user_indices, at);
        shift_sorted_from(&mut self.turn_boundaries, at);
        shift_sorted_from(&mut self.idle_indices, at);
        shift_sorted_from(&mut self.incomplete_steps, at);
        if matches!(m, Message::User { .. }) { insert_sorted(&mut self.user_indices, at); }
        if is_turn_boundary(m) { insert_sorted(&mut self.turn_boundaries, at); }
        if idle(m) { insert_sorted(&mut self.idle_indices, at); }
        if is_incomplete_assistant(m) { insert_sorted(&mut self.incomplete_steps, at); self.recompute_open_count(messages); }
        if let Some((cur, p)) = self.last_text_part && cur >= at { self.last_text_part = Some((cur + 1, p)); }
        if let Some(pi) = message_last_text(m) && self.last_text_part.is_none_or(|(cur, _)| at >= cur) {
            self.last_text_part = Some((at, pi));
        }
        self.recompute_prev_turn_text(messages);
        self.agent_calls.clear();
        self.clear_revert_memos();
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Removes tail IDs in `O(removed)` right before `messages.truncate(at)` when IDs are unique.
    pub(super) fn before_truncate(&mut self, at: usize, messages: &[Message]) {
        if !self.stamp.synced || self.has_duplicate_ids || at >= messages.len() { return; }
        let removed = messages.len() - at;
        if removed.saturating_mul(4) < messages.len() {
            for (i, m) in messages[at..].iter().enumerate() {
                if self.id_to_idx.get(m.id()) == Some(&(at + i)) { self.id_to_idx.remove(m.id()); }
            }
        } else {
            self.id_to_idx.retain(|_, v| *v < at);
        }
        self.user_indices.truncate(self.user_indices.partition_point(|&i| i < at));
        self.turn_boundaries.truncate(self.turn_boundaries.partition_point(|&i| i < at));
        self.idle_indices.truncate(self.idle_indices.partition_point(|&i| i < at));
        self.incomplete_steps.truncate(self.incomplete_steps.partition_point(|&i| i < at));
    }

    /// Completes incremental truncation right after `messages.truncate(at)`.
    pub(super) fn after_truncate(&mut self, was_synced: bool, at: usize, messages: &[Message], structural_rev: u64) {
        if !was_synced || self.has_duplicate_ids { self.rebuild(messages, structural_rev); return; }
        let mut need_rescan_shells = false;
        self.user_shells.retain(|_, (first, last)| {
            if *first >= at { false }
            else {
                if *last >= at { need_rescan_shells = true; }
                true
            }
        });
        if need_rescan_shells { self.rebuild_shells_from_boundaries(messages); }
        self.recompute_open_count(messages);
        if self.last_text_part.is_some_and(|(m, _)| m >= at) { self.last_text_part = scan_last_text_part(messages, at); }
        self.recompute_prev_turn_text(messages);
        self.agent_calls.clear();
        self.clear_revert_memos();
        self.shrink_excess();
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Incremental update after cold-packing drained `..count` from `messages`.
    pub(super) fn on_drain_prefix(&mut self, was_synced: bool, count: usize, messages: &[Message], structural_rev: u64) {
        self.agent_calls.clear();
        if !was_synced { self.stamp.synced = false; return; }
        if self.has_duplicate_ids { self.rebuild(messages, structural_rev); return; }
        self.id_to_idx.retain(|_, v| if *v >= count { *v -= count; true } else { false });
        let mut need_rescan_shells = false;
        self.user_shells.retain(|_, (first, last)| {
            if *last < count { false }
            else {
                if *first < count { need_rescan_shells = true; }
                *first = first.saturating_sub(count);
                *last -= count;
                true
            }
        });
        drain_sorted_prefix(&mut self.user_indices, count);
        drain_sorted_prefix(&mut self.turn_boundaries, count);
        drain_sorted_prefix(&mut self.idle_indices, count);
        drain_sorted_prefix(&mut self.incomplete_steps, count);
        if need_rescan_shells { self.rebuild_shells_from_boundaries(messages); }
        self.recompute_open_count(messages);
        self.last_text_part = self.last_text_part.and_then(|(m, p)| m.checked_sub(count).map(|m| (m, p)));
        self.prev_turn_text_msg = self.prev_turn_text_msg.and_then(|m| m.checked_sub(count));
        self.clear_revert_memos();
        self.shrink_excess();
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Incremental update after cold-unpacking prepended `added` messages onto `messages`.
    pub(super) fn on_prepend(&mut self, was_synced: bool, added: usize, messages: &[Message], structural_rev: u64) {
        if !was_synced { self.rebuild(messages, structural_rev); return; }
        for v in self.id_to_idx.values_mut() { *v += added; }
        for (first, last) in self.user_shells.values_mut() { *first += added; *last += added; }
        let (mut p_users, mut p_tb, mut p_idle, mut p_inc) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (i, m) in messages[..added].iter().enumerate() {
            let id = m.id();
            if let Some(existing) = self.id_to_idx.get_mut(id) {
                self.has_duplicate_ids = true;
                *existing = (*existing).min(i);
            } else {
                self.id_to_idx.insert(Box::from(id), i);
            }
            match m {
                Message::User { .. } => { p_users.push(i); p_tb.push(i); }
                Message::Note { .. } => {
                    p_tb.push(i);
                    if let Some(sid) = user_shell_id(m) { self.record_shell(sid, i); }
                }
                Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)) => p_idle.push(i),
                Message::Assistant(a) if a.completed.is_none() => p_inc.push(i),
                _ => {}
            }
        }
        prepend_sorted(&mut self.user_indices, p_users, added);
        prepend_sorted(&mut self.turn_boundaries, p_tb, added);
        prepend_sorted(&mut self.idle_indices, p_idle, added);
        prepend_sorted(&mut self.incomplete_steps, p_inc, added);
        self.recompute_open_count(messages);
        self.last_text_part = match self.last_text_part {
            Some((m, p)) => Some((m + added, p)),
            None => scan_last_text_part(messages, added),
        };
        self.prev_turn_text_msg = match self.turn_boundaries.last().copied() {
            None => None,
            Some(b) if b >= added => self.prev_turn_text_msg.map(|m| m + added).or_else(|| scan_last_text_msg(messages, added)),
            Some(b) => scan_last_text_msg(messages, b),
        };
        self.agent_calls.clear();
        self.clear_revert_memos();
        self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
    }

    /// Refreshes `(ptr, structural_rev, endpoint sigs)` after metadata/capacity-only changes.
    pub(super) fn on_meta_only(&mut self, was_synced: bool, messages: &[Message], structural_rev: u64) {
        if was_synced && self.stamp.len == messages.len() {
            self.stamp = IndexStamp::capture(messages, structural_rev, self.last_text_msg());
        } else {
            self.stamp.synced = false;
            self.agent_calls.clear();
        }
    }

    #[inline] pub(super) fn hot_index_of(&self, id: &str) -> Option<usize> { self.id_to_idx.get(id).copied() }
    #[inline] pub(super) fn subagent_call_window(&mut self, messages: &[Message], call: &str, child: &str) -> Option<CallWindowLoc> { self.agent_calls.lookup(messages, call, child) }
    #[inline] pub(super) fn has_user_shell_before(&self, shell_id: &str, shown: usize) -> bool {
        !self.user_shells.is_empty() && self.user_shells.get(shell_id).is_some_and(|&(first, _)| first < shown)
    }
    #[inline] pub(super) fn user_shell_latest_index(&self, shell_id: &str) -> Option<usize> {
        self.user_shells.get(shell_id).map(|&(_, last)| last)
    }
    #[inline] pub(super) fn has_legacy_tps(&self) -> bool { self.idle_indices.is_empty() }
    #[inline] pub(super) fn open_step_count(&self) -> usize { self.open_step_count }
    #[inline] pub(super) fn incomplete_steps(&self) -> &[usize] { &self.incomplete_steps }
    #[inline] pub(super) fn last_text_part(&self) -> Option<(usize, usize)> { self.last_text_part }
    #[inline] pub(super) fn user_indices(&self) -> &[usize] { &self.user_indices }

    #[inline]
    pub(super) fn prev_user_at_or_before(&self, mi: usize) -> Option<usize> {
        self.user_indices.partition_point(|&i| i <= mi).checked_sub(1).map(|p| self.user_indices[p])
    }

    #[inline]
    pub(super) fn first_user_in(&self, range: Range<usize>) -> Option<usize> {
        let pos = self.user_indices.partition_point(|&i| i < range.start);
        self.user_indices.get(pos).copied().filter(|&i| i < range.end)
    }

    #[inline]
    pub(super) fn prev_turn_boundary_before(&self, mi: usize) -> Option<usize> {
        self.turn_boundaries.partition_point(|&i| i < mi).checked_sub(1).map(|p| self.turn_boundaries[p])
    }

    #[inline]
    pub(super) fn next_turn_boundary_from(&self, mi: usize) -> Option<usize> {
        let pos = self.turn_boundaries.partition_point(|&i| i < mi);
        self.turn_boundaries.get(pos).copied()
    }

    #[inline]
    pub(super) fn prev_idle_before(&self, c: usize) -> Option<usize> {
        self.idle_indices.partition_point(|&i| i < c).checked_sub(1).map(|p| self.idle_indices[p])
    }

    pub(super) fn visible_len(&mut self, messages: &[Message], boundary: Option<&str>) -> usize {
        let Some(b) = boundary else { return messages.len() };
        if let Some(pos) = self.id_to_idx.get(b).copied() { return pos; }
        if let Some((ref cached_b, cached_len)) = self.cached_visible_len && cached_b.as_ref() == b {
            return cached_len;
        }
        let len = (0..messages.len())
            .find(|&i| super::transcript::order::on_or_after_unloaded_boundary(messages, i, b))
            .unwrap_or(messages.len());
        self.cached_visible_len = Some((Box::from(b), len));
        len
    }

    pub(super) fn latest_copy_message(&mut self, messages: &[Message], boundary: Option<&str>, busy: bool) -> Option<usize> {
        let Some(b) = boundary else {
            return if busy { self.prev_turn_text_msg } else { self.last_text_part.map(|(mi, _)| mi) };
        };
        if let Some((ref cb, cbusy, cached)) = self.cached_revert_copy && cb.as_ref() == b && cbusy == busy {
            return cached;
        }
        let shown = self.visible_len(messages, Some(b));
        let live = if busy { self.prev_turn_boundary_before(shown).unwrap_or(0) } else { shown };
        let result = scan_last_text_msg(messages, live);
        self.cached_revert_copy = Some((Box::from(b), busy, result));
        result
    }
}

impl super::Transcript {
    /// Owned heap bytes held by this transcript's incremental sidecar index.
    pub fn index_bytes(&self) -> usize { self.index.heap_bytes() }
    /// Total estimated heap bytes retained by this transcript (hot messages, sidecar indices,
    /// streaming append proofs, and cold chunks).
    pub fn heap_bytes(&self) -> usize {
        let slack = self.messages.capacity().saturating_sub(self.messages.len()).saturating_mul(size_of::<Message>());
        self.session.capacity()
            .saturating_add(self.prefix_retained_bytes(self.messages.len()))
            .saturating_add(slack)
            .saturating_add(self.append_proof_bytes())
            .saturating_add(self.index_bytes())
            .saturating_add(self.cold.heap_bytes())
    }
    /// `O(1)` index of `id` in hot `self.messages` (first occurrence), or `None` if absent.
    #[inline] pub fn hot_index_of(&self, id: &str) -> Option<usize> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.hot_index_of(id)) }
    /// `O(1)` membership test in hot `self.messages` (excluding cold chunks).
    #[inline] pub fn contains_hot_id(&self, id: &str) -> bool { self.hot_index_of(id).is_some() }
    /// `O(1)` check whether hot `self.messages` contains any `Message::User`.
    #[inline] pub fn has_hot_user_message(&self) -> bool { self.index.with_synced(&self.messages, self.structural_rev, |i| !i.user_indices().is_empty()) }
    /// `O(1)` check whether any composer (`!`) shell command with `shell_id` exists in hot `self.messages`.
    #[inline] pub fn has_user_shell(&self, shell_id: &str) -> bool { self.has_user_shell_before(shell_id, self.messages.len()) }
    /// `O(1)` check whether a composer (`!`) shell command with `shell_id` exists in `self.messages[..shown]`.
    #[inline] pub fn has_user_shell_before(&self, shell_id: &str, shown: usize) -> bool { self.index.with_synced(&self.messages, self.structural_rev, |i| i.has_user_shell_before(shell_id, shown)) }
    /// `O(1)` check whether hot `self.messages` contains no `NoticeKind::Idle` markers (`SessionTurn.legacy`).
    #[inline] pub fn has_legacy_tps(&self) -> bool { self.index.with_synced(&self.messages, self.structural_rev, |i| i.has_legacy_tps()) }
    /// Turn tokens/sec up to `index`, using the cached `O(1)` [`Self::has_legacy_tps`] flag.
    #[inline] pub fn tokens_per_second(&self, index: usize) -> Option<f64> { tokens_per_second_with_legacy(&self.messages, index, self.has_legacy_tps()) }
    /// `O(1)` count of unfinished, non-errored assistant steps in hot `self.messages`.
    #[inline] pub fn open_step_count(&self) -> usize { self.index.with_synced(&self.messages, self.structural_rev, |i| i.open_step_count()) }
    /// `O(1)` cached `(message_idx, part_idx)` of the last non-empty assistant `Part::Text`.
    #[inline] pub fn last_text_part(&self) -> Option<(usize, usize)> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.last_text_part()) }
    /// `O(1)` cached message index of the latest copyable turn under `(boundary, busy)`.
    #[inline] pub fn latest_copy_message(&self, boundary: Option<&str>, busy: bool) -> Option<usize> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.latest_copy_message(&self.messages, boundary, busy)) }
    /// `O(log U)` index of the last `Message::User` at or before `mi`.
    #[inline] pub fn prev_user_at_or_before(&self, mi: usize) -> Option<usize> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.prev_user_at_or_before(mi)) }
    /// `O(log U)` index of the first `Message::User` inside `range`.
    #[inline] pub fn first_user_in(&self, range: Range<usize>) -> Option<usize> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.first_user_in(range)) }
    /// `O(log T)` index of the last `Message::User | Message::Note` strictly before `mi`.
    #[inline] pub fn prev_turn_boundary_before(&self, mi: usize) -> Option<usize> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.prev_turn_boundary_before(mi)) }
    /// `O(log T)` index of the first `Message::User | Message::Note` at or after `mi`.
    #[inline] pub fn next_turn_boundary_from(&self, mi: usize) -> Option<usize> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.next_turn_boundary_from(mi)) }
    /// `O(log I)` index of the last `NoticeKind::Idle` strictly before `c`.
    #[inline] pub fn prev_idle_before(&self, c: usize) -> Option<usize> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.prev_idle_before(c)) }
    /// Indexed `(ordinal, call_loc, next_loc)` for `call` among `task`/`subagent` calls naming `child` in hot `self.messages`.
    #[inline] pub fn subagent_call_window(&self, call: &str, child: &str) -> Option<CallWindowLoc> { self.index.with_synced(&self.messages, self.structural_rev, |i| i.subagent_call_window(&self.messages, call, child)) }
}
