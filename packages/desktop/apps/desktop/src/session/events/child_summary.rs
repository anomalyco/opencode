//! Incremental semantic child-card summary cache for `App::shown_transcript_stamp`.
//!
//! Parent timeline cards read a loaded child transcript solely through `agent_rows::agent_run`
//! (`features/timeline-extras/src/agent_rows/{mod.rs,calls.rs}`), which inspects only
//! `Message::Assistant` steps (`id`, `created`, `completed`, `has_error`, `failure`, `Part::Tool`
//! call identity/status/step summary, and non-empty `Part::Text` presence plus — once settled —
//! `first_line_trimmed`).
//!
//! Maintaining per-message additive slot contributions (`slots: Vec<u64>`) plus a small open-step
//! sidecar (`open_slots`) lets steady child streaming deltas (`session.text.delta` on already
//! non-empty open text, `session.reasoning.*`, `session.step.first-token`, `session.step.streamed`,
//! `session.retry.scheduled`) resolve in O(1) with zero child-message walks and zero parent
//! `shown_transcript_stamp` invalidation, while structural/tool/completion edits update only the
//! affected suffix from `TranscriptEdits::summary_changed_from`.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{Assistant, Message, Part, ProseText, Transcript};
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::App;

const STAMP_CACHE_KEPT: usize = 16;
const MAX_CHILD_SUMMARIES: usize = 64;
const MAX_CHILD_SUMMARY_BYTES: usize = 512 * 1024;
/// Upper bound (in bytes after the first non-whitespace byte) scanned when checking whether a
/// streaming text part's first line is already terminated by `\n`, keeping giant single-line
/// appends O(1).
const FIRST_LINE_SCAN_LIMIT: usize = 512;
/// Bounded prefix (in bytes) streamed from a compressed `ProseText` when probing its first
/// non-blank line before falling back to full decompression.
const FIRST_LINE_PREFIX_BYTES: usize = 1024;
/// Minimum uncompressed size above which we stream `ProseText::prefix`: `ColdStr::prefix` allocates
/// a fresh native decoder per call, while `with_str` reuses the TLS `ZSTD_DECOMPRESSOR`.
const PREFIX_STREAM_MIN_BYTES: usize = 128 * 1024;
/// Bounded tail window inspected by the O(1) pre-check before `Transcript::apply_from`.
const TAIL_LOOKUP_LIMIT: usize = 8;

type CellStamp = (u64, u64);

/// How an accounted transcript mutation affects a child session's parent-visible card summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SummaryImpact {
    /// No parent-visible field can change (neither while running nor once settled).
    None,
    /// Appended text to an existing non-empty `Part::Text` on an uncompleted assistant whose first
    /// line was not yet confirmed newline-terminated: running summary is invariant, while settled
    /// `first_line_trimmed` may have changed if queried while idle.
    RunningInvariant,
    /// Messages at indices `>= at` may have changed parent-visible summary fields.
    From(usize),
}

/// Pre-application snapshot for O(1) classification of hot streaming SSE events.
pub(super) struct EventPreCheck {
    len_before: usize,
    cold_before: usize,
    detail: PreDetail,
}

enum PreDetail {
    Fallback,
    /// Events that never mutate `id`, `created`, `completed`, error/failure, `Part::Tool`, or
    /// `Part::Text` when no cold chunk is unpacked.
    AlwaysInvariant,
    /// `session.text.started`: invariant when pushing a fresh empty `Part::Text` without
    /// overwriting an existing part.
    TextStarted { msg_at: usize, parts_len: usize },
    /// `session.text.delta` targeting an existing `Part::Text` slot.
    TextDelta {
        msg_at: usize,
        parts_len: usize,
        open: bool,
        was_nonempty: bool,
        first_line_settled: bool,
    },
}

impl EventPreCheck {
    pub(super) fn before(ty: &str, data: &Value, t: &Transcript) -> Self {
        let len_before = t.messages.len();
        let cold_before = t.cold_chunks().len();
        let detail = match ty {
            "session.reasoning.started"
            | "session.reasoning.delta"
            | "session.reasoning.ended"
            | "session.step.first-token"
            | "session.step.streamed"
            | "session.retry.scheduled" => PreDetail::AlwaysInvariant,
            "session.text.started" => match find_tail_assistant(t, data) {
                Some((msg_at, a)) => PreDetail::TextStarted { msg_at, parts_len: a.parts.len() },
                None => PreDetail::Fallback,
            },
            "session.text.delta" => {
                let ordinal = data["ordinal"].as_u64().map(|o| o as usize);
                text_delta_detail(find_tail_assistant(t, data), ordinal)
            }
            _ => PreDetail::Fallback,
        };
        Self { len_before, cold_before, detail }
    }

    /// Zero-DOM pre-check for typed `session.text.delta` / `session.reasoning.delta`.
    pub(super) fn before_delta(
        t: &Transcript,
        mid: &str,
        want_text: bool,
        ordinal: Option<usize>,
    ) -> Self {
        let len_before = t.messages.len();
        let cold_before = t.cold_chunks().len();
        let detail = if want_text {
            text_delta_detail(find_tail_assistant_by_id(t, mid), ordinal)
        } else {
            PreDetail::AlwaysInvariant
        };
        Self { len_before, cold_before, detail }
    }

    /// Zero-DOM pre-check for typed `session.{text,reasoning}.{started,ended}`.
    pub(super) fn before_part_lifecycle(
        t: &Transcript,
        mid: &str,
        is_text: bool,
        is_ended: bool,
    ) -> Self {
        let len_before = t.messages.len();
        let cold_before = t.cold_chunks().len();
        let detail = if !is_text {
            PreDetail::AlwaysInvariant
        } else if !is_ended {
            match find_tail_assistant_by_id(t, mid) {
                Some((msg_at, a)) => PreDetail::TextStarted { msg_at, parts_len: a.parts.len() },
                None => PreDetail::Fallback,
            }
        } else {
            PreDetail::Fallback
        };
        Self { len_before, cold_before, detail }
    }

    pub(super) fn after(self, _ty: &str, data: &Value, dirty: Option<usize>, t: &Transcript) -> SummaryImpact {
        self.after_with_delta(dirty, t, || data["delta"].as_str().unwrap_or(""))
    }

    pub(super) fn after_delta(self, delta: &str, dirty: Option<usize>, t: &Transcript) -> SummaryImpact {
        self.after_with_delta(dirty, t, || delta)
    }

    fn after_with_delta<'a>(
        self,
        dirty: Option<usize>,
        t: &Transcript,
        delta: impl FnOnce() -> &'a str,
    ) -> SummaryImpact {
        let Some(at) = dirty else {
            return SummaryImpact::None;
        };
        if t.messages.len() != self.len_before || t.cold_chunks().len() != self.cold_before {
            return SummaryImpact::From(at);
        }
        match self.detail {
            PreDetail::Fallback => SummaryImpact::From(at),
            PreDetail::AlwaysInvariant => {
                if matches!(t.messages.get(at), Some(Message::Assistant(_))) {
                    SummaryImpact::None
                } else {
                    SummaryImpact::From(at)
                }
            }
            PreDetail::TextStarted { msg_at, parts_len } => {
                if at == msg_at
                    && let Some(Message::Assistant(a)) = t.messages.get(msg_at)
                    && a.parts.len() == parts_len + 1
                {
                    SummaryImpact::None
                } else {
                    SummaryImpact::From(at)
                }
            }
            PreDetail::TextDelta { msg_at, parts_len, open, was_nonempty, first_line_settled } => {
                let Some(Message::Assistant(a)) = t.messages.get(msg_at) else {
                    return SummaryImpact::From(at);
                };
                if at != msg_at || a.parts.len() != parts_len || a.completed.is_none() != open {
                    return SummaryImpact::From(at);
                }
                if first_line_settled {
                    return SummaryImpact::None;
                }
                if !was_nonempty && !has_non_whitespace(delta()) {
                    return SummaryImpact::None;
                }
                if open && was_nonempty {
                    return SummaryImpact::RunningInvariant;
                }
                SummaryImpact::From(at)
            }
        }
    }
}

fn text_delta_detail(tail: Option<(usize, &Assistant)>, ordinal: Option<usize>) -> PreDetail {
    let Some((msg_at, a)) = tail else {
        return PreDetail::Fallback;
    };
    let part_idx = text_slot(&a.parts, ordinal).or_else(|| text_slot(&a.parts, None));
    match part_idx.and_then(|k| a.parts.get(k)) {
        Some(Part::Text { text }) => {
            let (was_nonempty, first_line_settled) = text_line_state(text);
            PreDetail::TextDelta {
                msg_at,
                parts_len: a.parts.len(),
                open: a.completed.is_none(),
                was_nonempty,
                first_line_settled,
            }
        }
        _ => PreDetail::Fallback,
    }
}

fn find_tail_assistant<'a>(t: &'a Transcript, data: &Value) -> Option<(usize, &'a Assistant)> {
    find_tail_assistant_by_id(t, data["assistantMessageID"].as_str()?)
}

fn find_tail_assistant_by_id<'a>(t: &'a Transcript, mid: &str) -> Option<(usize, &'a Assistant)> {
    if mid.is_empty() {
        return None;
    }
    let start = t.messages.len().saturating_sub(TAIL_LOOKUP_LIMIT);
    t.messages[start..].iter().enumerate().rev().find_map(|(off, m)| match m {
        Message::Assistant(a) if a.id == mid => Some((start + off, a)),
        _ => None,
    })
}

/// Mirrors `opencode_kit::model::transcript::slot` for `Part::Text`.
fn text_slot(parts: &[Part], ordinal: Option<usize>) -> Option<usize> {
    match ordinal {
        Some(o) => parts
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(p, Part::Text { .. }))
            .nth(o)
            .map(|(i, _)| i),
        None => parts
            .last()
            .filter(|p| matches!(p, Part::Text { .. }))
            .map(|_| parts.len() - 1),
    }
}

/// True iff `!text.trim().is_empty()`, short-circuiting on the first non-whitespace char.
fn has_non_whitespace(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace())
}

/// Returns `(has_non_whitespace, first_line_terminated_within_limit)`:
/// - `has_non_whitespace`: exact `!text.trim().is_empty()`.
/// - `first_line_terminated_within_limit`: `true` only when a non-whitespace char is followed by
///   `'\n'` within `FIRST_LINE_SCAN_LIMIT` bytes, guaranteeing `first_line_trimmed(text)` is
///   invariant under any `push_str(delta)`.
fn text_line_state_bounded(text: &str) -> (bool, bool) {
    let Some((first_idx, _)) = text.char_indices().find(|&(_, c)| !c.is_whitespace()) else {
        return (false, false);
    };
    let tail = &text.as_bytes()[first_idx..];
    let probe = &tail[..tail.len().min(FIRST_LINE_SCAN_LIMIT)];
    (true, probe.contains(&b'\n'))
}

/// Computes `text_line_state_bounded` without decompressing a compressed `ProseText` past a
/// bounded prefix when the prefix already resolves the first non-whitespace byte and its
/// `FIRST_LINE_SCAN_LIMIT` window (or a terminating `'\n'`).
fn text_line_state(text: &ProseText) -> (bool, bool) {
    if let Some(s) = text.as_live_str() {
        return text_line_state_bounded(s);
    }
    if text.is_blank() {
        return (false, false);
    }
    if text.len() <= PREFIX_STREAM_MIN_BYTES {
        return text.with_str(text_line_state_bounded);
    }
    let head = text.prefix(FIRST_LINE_SCAN_LIMIT.saturating_add(FIRST_LINE_PREFIX_BYTES));
    if head.len() == text.len() {
        return text_line_state_bounded(&head);
    }
    if let Some((first_idx, _)) = head.char_indices().find(|&(_, c)| !c.is_whitespace()) {
        let tail = &head.as_bytes()[first_idx..];
        let probe = &tail[..tail.len().min(FIRST_LINE_SCAN_LIMIT)];
        let has_newline = probe.contains(&b'\n');
        if has_newline || tail.len() >= FIRST_LINE_SCAN_LIMIT {
            return (true, has_newline);
        }
    }
    text.with_str(text_line_state_bounded)
}

fn first_line_trimmed(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches(['#', '*', '-', ' ']))
}

/// Hashes `(1u8, Some(first_line_trimmed(text)))` without decompressing a compressed `ProseText`
/// beyond `FIRST_LINE_PREFIX_BYTES` when the first non-blank line ends with `'\n'` before the
/// truncation boundary, preserving the exact `u64` digest across `Live` and `Settled` storage.
fn hash_first_line_trimmed(text: &ProseText, h: &mut DefaultHasher) {
    if let Some(s) = text.as_live_str() {
        (1u8, Some(first_line_trimmed(s))).hash(h);
        return;
    }
    if text.len() <= PREFIX_STREAM_MIN_BYTES {
        text.with_str(|s| (1u8, Some(first_line_trimmed(s))).hash(h));
        return;
    }
    let head = text.prefix(FIRST_LINE_PREFIX_BYTES);
    let complete = head.len() == text.len()
        || head
            .char_indices()
            .find(|&(_, c)| !c.is_whitespace())
            .is_some_and(|(first_idx, _)| head.as_bytes()[first_idx..].contains(&b'\n'));
    if complete {
        (1u8, Some(first_line_trimmed(&head))).hash(h);
    } else {
        text.with_str(|s| (1u8, Some(first_line_trimmed(s))).hash(h));
    }
}

/// Semantic parent-card digest for one `Assistant` message.
///
/// Covers every field read by `agent_rows::agent_run` and `calls::{earlier_run,finished}`:
/// - `id`, `created` (steered-call windowing), `completed`, `has_error()`, `failure().is_some()`
/// - `Part::Tool`: `id`, status discriminant, `step_of_summary(name, payload.summary())`
/// - `Part::Text`: non-empty presence (`!text.trim().is_empty()`) and, when `settle_text` is
///   true (`!is_running || a.completed.is_some()`), `first_line_trimmed(text)`.
///
/// Omits `Part::Reasoning`, `a.parts.len()`, and empty `Part::Text` so invisible reasoning deltas
/// and freshly opened empty text blocks never dirty the parent card.
fn hash_assistant_message(a: &Assistant, settle_text: bool) -> u64 {
    let mut h = DefaultHasher::new();
    (&a.id, a.created, a.completed, a.has_error(), a.failure().is_some()).hash(&mut h);
    for p in &a.parts {
        match p {
            Part::Tool(t) => {
                (
                    0u8,
                    &*t.id,
                    std::mem::discriminant(&t.status),
                    crate::agent_rows::step_of_summary(&t.name, t.payload.summary()),
                )
                    .hash(&mut h);
            }
            Part::Text { text } => {
                if !text.is_blank() {
                    if settle_text {
                        hash_first_line_trimmed(text, &mut h);
                    } else {
                        (1u8, None::<Option<&str>>).hash(&mut h);
                    }
                }
            }
            Part::Reasoning { .. } => {}
        }
    }
    h.finish()
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn mix_slot(idx: usize, digest: u64) -> u64 {
    splitmix64(digest ^ splitmix64((idx as u64).wrapping_add(1)))
}

fn hash_cid_seed(cid: &str) -> u64 {
    let mut h = DefaultHasher::new();
    cid.hash(&mut h);
    h.finish()
}

fn combine_child_hash(cid_seed: u64, msg_acc: u64) -> u64 {
    splitmix64(cid_seed ^ splitmix64(msg_acc))
}

#[derive(Clone, Copy)]
struct OpenSlot {
    idx: usize,
    running: u64,
    /// Cached `(settled_version, digest)` populated lazily only when queried with `!is_running`.
    settled: Option<(u64, u64)>,
}

/// Incrementally maintained semantic summary for one loaded child transcript.
struct ChildSummary {
    summary_version: u64,
    settled_version: u64,
    cid_seed: u64,
    /// Per-message additive contributions to `completed_acc` (`0` for non-assistant or open slots).
    slots: Vec<u64>,
    /// Uncompleted (`a.completed.is_none()`) assistant messages (typically 0 or 1).
    open_slots: Vec<OpenSlot>,
    completed_acc: u64,
    last_running: bool,
    last_hash: u64,
    last_used: u64,
}

impl ChildSummary {
    fn new(
        cid: &str,
        ct: &Transcript,
        summary_version: u64,
        settled_version: u64,
        is_running: bool,
        tick: u64,
    ) -> Self {
        let mut s = Self {
            summary_version,
            settled_version,
            cid_seed: hash_cid_seed(cid),
            slots: Vec::new(),
            open_slots: Vec::new(),
            completed_acc: 0,
            last_running: is_running,
            last_hash: 0,
            last_used: tick,
        };
        s.sync_from(0, ct);
        s.finalize(ct, is_running, settled_version);
        s
    }

    fn sync_from(&mut self, low: usize, ct: &Transcript) {
        let new_len = ct.messages.len();
        let start = low.min(self.slots.len()).min(new_len);
        if start == 0 {
            self.completed_acc = 0;
            self.slots.clear();
            self.open_slots.clear();
        } else {
            for &old in &self.slots[start..] {
                self.completed_acc = self.completed_acc.wrapping_sub(old);
            }
            self.slots.truncate(start);
            self.open_slots.retain(|o| o.idx < start);
        }
        if new_len > start {
            self.slots.reserve(new_len - start);
            for (off, msg) in ct.messages[start..].iter().enumerate() {
                let abs_idx = start + off;
                match msg {
                    Message::Assistant(a) if a.completed.is_some() => {
                        let contrib = mix_slot(abs_idx, hash_assistant_message(a, true));
                        self.slots.push(contrib);
                        self.completed_acc = self.completed_acc.wrapping_add(contrib);
                    }
                    Message::Assistant(a) => {
                        self.slots.push(0);
                        self.open_slots.push(OpenSlot {
                            idx: abs_idx,
                            running: hash_assistant_message(a, false),
                            settled: None,
                        });
                    }
                    _ => self.slots.push(0),
                }
            }
        }
        if self.slots.capacity() > self.slots.len().saturating_mul(2).saturating_add(64) {
            self.slots.shrink_to(self.slots.len().saturating_add(32));
        }
        if self.open_slots.capacity() > self.open_slots.len().saturating_mul(2).saturating_add(8) {
            self.open_slots.shrink_to(self.open_slots.len().saturating_add(4));
        }
    }

    fn finalize(&mut self, ct: &Transcript, is_running: bool, settled_version: u64) -> u64 {
        let mut open_acc = 0u64;
        for slot in &mut self.open_slots {
            let digest = if is_running {
                slot.running
            } else if let Some((ver, h)) = slot.settled
                && ver == settled_version
            {
                h
            } else {
                let h = match ct.messages.get(slot.idx) {
                    Some(Message::Assistant(a)) => hash_assistant_message(a, true),
                    _ => 0,
                };
                slot.settled = Some((settled_version, h));
                h
            };
            open_acc = open_acc.wrapping_add(mix_slot(slot.idx, digest));
        }
        if !is_running {
            self.settled_version = settled_version;
        }
        self.last_running = is_running;
        self.last_hash = combine_child_hash(self.cid_seed, self.completed_acc.wrapping_add(open_acc));
        self.last_hash
    }

    fn update(
        &mut self,
        ct: &Transcript,
        is_running: bool,
        summary_version: u64,
        settled_version: u64,
        tick: u64,
        changed_from: impl FnOnce(u64) -> Option<usize>,
    ) -> (u64, bool) {
        self.last_used = tick;
        if is_running && self.last_running && self.summary_version == summary_version {
            return (self.last_hash, false);
        }
        if !is_running
            && !self.last_running
            && self.summary_version == summary_version
            && self.settled_version == settled_version
        {
            return (self.last_hash, false);
        }
        let cap_before = self.slots.capacity();
        if self.summary_version != summary_version {
            match changed_from(self.summary_version) {
                Some(usize::MAX) => {}
                Some(low) => self.sync_from(low, ct),
                None => self.sync_from(0, ct),
            }
            self.summary_version = summary_version;
        }
        let h = self.finalize(ct, is_running, settled_version);
        (h, self.slots.capacity() != cap_before)
    }

    fn heap_bytes(&self) -> usize {
        self.slots
            .capacity()
            .saturating_mul(size_of::<u64>())
            .saturating_add(self.open_slots.capacity().saturating_mul(size_of::<OpenSlot>()))
    }
}

struct LastStampMemo {
    shown: String,
    transcripts: CellStamp,
    sessions: CellStamp,
    running: CellStamp,
    out: (u64, u64, u64),
    last_used: u64,
}

struct FamilyEntry {
    shown: String,
    keys_epoch: u64,
    sessions: CellStamp,
    kids: Vec<String>,
    last_used: u64,
}

#[derive(Default)]
pub(super) struct ChildStampCache {
    tick: u64,
    /// Bounded LRU of confirmed loaded descendant IDs keyed by `shown`, valid while
    /// `(keys_epoch, sessions_stamp)` matches.
    family: Vec<FamilyEntry>,
    /// Bounded LRU of incremental per-child semantic summaries keyed by child session ID.
    per_child: FxHashMap<String, ChildSummary>,
    /// Bounded LRU whole-call memo keyed by `shown`, valid while
    /// `(transcripts_stamp, sessions_stamp, running_stamp)` matches.
    last: Vec<LastStampMemo>,
}

impl ChildStampCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    pub(super) fn forget_child(&mut self, id: &str) {
        if self.per_child.remove(id).is_some() {
            self.shrink_per_child();
        }
    }

    pub(super) fn clear_children(&mut self) {
        self.per_child.clear();
        self.shrink_per_child();
    }

    fn shrink_per_child(&mut self) {
        if self.per_child.capacity() > self.per_child.len().saturating_mul(2).saturating_add(16) {
            self.per_child.shrink_to(self.per_child.len().saturating_add(8));
        }
    }

    fn prune_and_bound(&mut self, transcripts: &HashMap<String, Transcript>, current_tick: u64) {
        if self.per_child.len() > transcripts.len().saturating_add(8) {
            self.per_child.retain(|k, _| transcripts.contains_key(k));
        }
        let entry_bytes = |k: &String, v: &ChildSummary| {
            size_of::<String>()
                .saturating_add(size_of::<ChildSummary>())
                .saturating_add(k.capacity())
                .saturating_add(v.heap_bytes())
        };
        let mut total_bytes: usize = self
            .per_child
            .iter()
            .fold(0usize, |acc, (k, v)| acc.saturating_add(entry_bytes(k, v)));
        while self.per_child.len() > MAX_CHILD_SUMMARIES || total_bytes > MAX_CHILD_SUMMARY_BYTES {
            let victim = self
                .per_child
                .iter()
                .filter(|(_, v)| v.last_used < current_tick)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            let Some(key) = victim else { break };
            if let Some(removed) = self.per_child.remove(&key) {
                total_bytes = total_bytes.saturating_sub(entry_bytes(&key, &removed));
            }
        }
        self.shrink_per_child();
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn estimated_bytes(&self) -> usize {
        let family_bytes = self
            .family
            .capacity()
            .saturating_mul(size_of::<FamilyEntry>())
            .saturating_add(self.family.iter().fold(0usize, |acc, f| {
                acc.saturating_add(f.shown.capacity())
                    .saturating_add(f.kids.capacity().saturating_mul(size_of::<String>()))
                    .saturating_add(f.kids.iter().fold(0usize, |a, k| a.saturating_add(k.capacity())))
            }));
        let child_bytes = self
            .per_child
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<ChildSummary>() + 1)
            .saturating_add(self.per_child.iter().fold(0usize, |acc, (k, v)| {
                acc.saturating_add(k.capacity()).saturating_add(v.heap_bytes())
            }));
        let last_bytes = self
            .last
            .capacity()
            .saturating_mul(size_of::<LastStampMemo>())
            .saturating_add(self.last.iter().fold(0usize, |acc, m| acc.saturating_add(m.shown.capacity())));
        family_bytes.saturating_add(child_bytes).saturating_add(last_bytes)
    }
}

impl App {
    /// Stamp for `"timeline-fade"` covering `shown`'s own transcript plus the exact summary bits
    /// mounted subagent cards can read from loaded child transcripts via `agent_run` (last tool
    /// step, completion/error transitions, and once idle the first line of the child's final
    /// answer — never child text/reasoning token deltas while running).
    pub(crate) fn shown_transcript_stamp(&self, shown: &str) -> (u64, u64, u64) {
        let t_stamp = (rune::Tracked::id(&self.transcripts), rune::Tracked::version(&self.transcripts));
        let s_stamp = crate::session_cost::sessions_structural_version(self);
        let r_stamp = (rune::Tracked::id(&self.running), rune::Tracked::version(&self.running));
        let mut cache = self.transcript_edits.stamp_cache.borrow_mut();
        let tick = cache.next_tick();
        let last_pos = cache.last.iter().position(|m| m.shown == shown);
        if let Some(idx) = last_pos {
            let m = &mut cache.last[idx];
            if m.transcripts == t_stamp && m.sessions == s_stamp && m.running == r_stamp {
                m.last_used = tick;
                return m.out;
            }
        }
        let transcripts = rune::Tracked::untracked(&self.transcripts);
        let own = self.transcript_edits.own_version(t_stamp.0, t_stamp.1, shown, transcripts.contains_key(shown));
        let keys_ep = self.transcript_edits.keys_epoch(t_stamp.0, t_stamp.1);
        let fam_pos = cache.family.iter().position(|f| f.shown == shown);
        let fam_idx = match fam_pos {
            Some(idx) if cache.family[idx].keys_epoch == keys_ep && cache.family[idx].sessions == s_stamp => {
                cache.family[idx].last_used = tick;
                idx
            }
            existing => {
                let mut kids: Vec<String> = transcripts
                    .keys()
                    .filter(|cid| {
                        cid.as_str() != shown
                            && self.session_untracked(cid).is_some_and(|info| {
                                info.parent.as_deref() == Some(shown) || self.descends(cid, shown)
                            })
                    })
                    .cloned()
                    .collect();
                kids.sort_unstable();
                if let Some(idx) = existing {
                    let f = &mut cache.family[idx];
                    f.keys_epoch = keys_ep;
                    f.sessions = s_stamp;
                    f.kids = kids;
                    f.last_used = tick;
                    idx
                } else {
                    let entry = FamilyEntry {
                        shown: shown.to_owned(),
                        keys_epoch: keys_ep,
                        sessions: s_stamp,
                        kids,
                        last_used: tick,
                    };
                    if cache.family.len() >= STAMP_CACHE_KEPT {
                        let victim = cache
                            .family
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, f)| f.last_used)
                            .map_or(0, |(i, _)| i);
                        cache.family[victim] = entry;
                        victim
                    } else {
                        cache.family.push(entry);
                        cache.family.len() - 1
                    }
                }
            }
        };
        let running = rune::Tracked::untracked(&self.running);
        let ChildStampCache { ref family, ref mut per_child, .. } = *cache;
        let mut child_acc: u64 = 0;
        let mut mutated_cache = false;
        for cid in &family[fam_idx].kids {
            let Some(ct) = transcripts.get(cid) else { continue };
            let c_sum_ver = self.transcript_edits.summary_version(t_stamp.0, t_stamp.1, cid, true);
            let c_set_ver = self.transcript_edits.settled_version(t_stamp.0, t_stamp.1, cid, true);
            let is_running = running.contains(cid);
            let hash = match per_child.get_mut(cid) {
                Some(entry) => {
                    let (h, resized) = entry.update(ct, is_running, c_sum_ver, c_set_ver, tick, |since| {
                        self.transcript_edits.summary_changed_from(t_stamp.0, t_stamp.1, cid, true, since)
                    });
                    mutated_cache |= resized;
                    h
                }
                None => {
                    let entry = ChildSummary::new(cid, ct, c_sum_ver, c_set_ver, is_running, tick);
                    let h = entry.last_hash;
                    per_child.insert(cid.clone(), entry);
                    mutated_cache = true;
                    h
                }
            };
            child_acc = child_acc.wrapping_add(hash);
        }
        if mutated_cache || cache.per_child.len() > MAX_CHILD_SUMMARIES {
            cache.prune_and_bound(transcripts, tick);
        }
        let out = (t_stamp.0, own, child_acc);
        if let Some(idx) = last_pos {
            let m = &mut cache.last[idx];
            m.transcripts = t_stamp;
            m.sessions = s_stamp;
            m.running = r_stamp;
            m.out = out;
            m.last_used = tick;
        } else {
            let memo = LastStampMemo {
                shown: shown.to_owned(),
                transcripts: t_stamp,
                sessions: s_stamp,
                running: r_stamp,
                out,
                last_used: tick,
            };
            if cache.last.len() >= STAMP_CACHE_KEPT {
                let victim = cache
                    .last
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, m)| m.last_used)
                    .map_or(0, |(i, _)| i);
                cache.last[victim] = memo;
            } else {
                cache.last.push(memo);
            }
        }
        out
    }
}