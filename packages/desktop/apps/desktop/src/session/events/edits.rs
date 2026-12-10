//! Per-session transcript edit ledger so interleaved subagent and background streams never
//! collapse `transcript_changed_from` to `None` (`from = 0`) or rebuild an unrelated timeline.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kit::model::Transcript;
use rustc_hash::FxHashMap;
use rune::time::Instant;
use serde_json::Value;

use super::child_summary::{ChildStampCache, EventPreCheck, SummaryImpact};
use crate::App;

const RING_CAP: usize = 16;
const MAP_RING_CAP: usize = 32;
const LOCAL_BITS: u32 = 26;
const LOCAL_MASK: u64 = (1 << LOCAL_BITS) - 1;
const EPOCH_MASK: u64 = (1 << (64 - LOCAL_BITS)) - 1;

/// Process-wide monotonic epoch allocator (2^38 = 274 billion unique epochs per process).
/// Guarantees every `TranscriptEdits` instance, `Tracked` cell, and reopened session gets a
/// globally unique non-reusable epoch with zero cell-ID bit truncation.
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

fn next_epoch() -> u64 {
    let ep = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
    assert!(ep <= EPOCH_MASK, "TranscriptEdits epoch space exhausted");
    ep
}

fn pack_version(epoch: u64, local: u64) -> u64 {
    ((epoch & EPOCH_MASK) << LOCAL_BITS) | (local & LOCAL_MASK)
}

#[derive(Clone, Copy, Default)]
struct RingSpan { from_edit: u64, to_edit: u64, low: usize }

#[derive(Default)]
struct EditRing { edits: u64, ring: [RingSpan; RING_CAP], head: usize, len: usize }

impl EditRing {
    fn note(&mut self, low: usize) -> bool {
        if self.edits >= LOCAL_MASK { return false; }
        let edit = self.edits + 1;
        self.edits = edit;
        if self.len > 0 {
            let last = (self.head + self.len - 1) % RING_CAP;
            if self.ring[last].low == low && self.ring[last].to_edit + 1 == edit {
                self.ring[last].to_edit = edit;
                return true;
            }
        }
        let span = RingSpan { from_edit: edit, to_edit: edit, low };
        if self.len < RING_CAP {
            let idx = (self.head + self.len) % RING_CAP;
            self.ring[idx] = span;
            self.len += 1;
        } else {
            self.ring[self.head] = span;
            self.head = (self.head + 1) % RING_CAP;
        }
        true
    }

    fn changed_from(&self, since_local: u64) -> Option<usize> {
        if since_local == self.edits { return Some(usize::MAX); }
        if since_local > self.edits || self.len == 0 || self.ring[self.head].from_edit > since_local + 1 { return None; }
        let mut low = usize::MAX;
        for i in 0..self.len {
            let span = self.ring[(self.head + i) % RING_CAP];
            if span.to_edit > since_local { low = low.min(span.low); }
        }
        Some(low)
    }
}

struct SessionEditLog {
    epoch: u64,
    /// `own_version` held right before edit 1 when this log started on an already-present
    /// transcript (`Some(pack_version(base_epoch, 0))`), or `None` when freshly inserted.
    prev_base: Option<u64>,
    /// All accounted edits to this session's transcript (`own_version` / `changed_from`).
    all: EditRing,
    /// Accounted edits that may change parent-visible child-card summary bits
    /// (`SummaryImpact::From(low)`).
    summary: EditRing,
    /// Monotonic local counter bumped whenever a settled (`!is_running`) open-assistant
    /// `first_line_trimmed` digest may have changed (`RunningInvariant` or `From`).
    settled_edits: u64,
}

impl SessionEditLog {
    fn new(prev_base: Option<u64>) -> Self {
        Self { epoch: next_epoch(), prev_base, all: EditRing::default(), summary: EditRing::default(), settled_edits: 0 }
    }

    fn note(&mut self, low: usize, impact: SummaryImpact) -> bool {
        if !self.all.note(low) { return false; }
        match impact {
            SummaryImpact::None => true,
            SummaryImpact::RunningInvariant | SummaryImpact::From(_) => {
                if self.settled_edits >= LOCAL_MASK { return false; }
                self.settled_edits += 1;
                match impact { SummaryImpact::From(at) => self.summary.note(at), _ => true }
            }
        }
    }

    fn sparse_version(&self, edits: u64) -> u64 {
        if edits > 0 { pack_version(self.epoch, edits) } else { self.prev_base.unwrap_or_else(|| pack_version(self.epoch, 0)) }
    }
}

struct MapEditSpan { to_ver: u64, session: String }

/// Per-session edit ledger over `App::transcripts`. Unaccounted writes (stories, local echoes,
/// bulk clears, server swaps) advance `Tracked::version(map)` past `accounted_to`, automatically
/// rolling into a fresh globally unique epoch without manual bookkeeping at cold call sites.
#[derive(Default)]
pub(crate) struct TranscriptEdits {
    cell: u64,
    accounted_to: u64,
    /// Stable epoch for loaded sessions untouched since the last unaccounted map reset (never
    /// rotated on single-tab removal so sibling tabs keep 100% warm caches).
    base_epoch: u64,
    /// Monotonic epoch returned for absent/removed session IDs without retaining tombstones.
    absent_epoch: u64,
    /// Monotonic epoch rotated whenever keys are inserted into, removed from, or reset in `transcripts`.
    keys_epoch: u64,
    /// Memoizes `(cell, map_ver, base_ep, absent_ep)` across read-only calls after an unaccounted write.
    unaccounted: Cell<(u64, u64, u64, u64)>,
    map_covered_from: u64,
    last_write_ver: u64,
    sessions: FxHashMap<String, SessionEditLog>,
    map_ring: VecDeque<MapEditSpan>,
    pub(super) stamp_cache: RefCell<ChildStampCache>,
    /// Monotonic counter bumped whenever any accounted write unpacks cold transcript chunks.
    unpack_seq: u64,
    /// Coarse counter bumped ONLY on turn-boundary appends (`Message::User`), tool/step/compaction
    /// settlements, or non-unpack message-count growth (never on streaming text/reasoning deltas)
    /// so `cold_pack::Driver` wakes when a busy background session crosses eligibility mid-run.
    turn_or_tool_settled_seq: u64,
    /// Monotonic counter bumped whenever any transcript mutation can affect `Sessions.Changed`
    /// (`session_version_for`): message count, assistant failure/error, token usage, compaction,
    /// step start/end, execution/status, transcript insert/remove, or unaccounted map writes.
    /// Stays constant ONLY across pure intra-step `session.text.delta`, `session.reasoning.delta`,
    /// and `session.tool.progress` appends that preserve message count and cold chunks.
    session_signal_seq: u64,
    /// Shared per-server unpack timestamps (retained for `UNPACK_GRACE` so sibling windows sharing
    /// `ServerData` all observe the full post-unpack grace period).
    unpacked_at: FxHashMap<String, Instant>,
}

impl TranscriptEdits {
    fn is_synced(&self, cell: u64, now: u64) -> bool {
        self.base_epoch != 0 && cell == self.cell && now == self.accounted_to
    }

    fn unaccounted_epochs(&self, cell: u64, now: u64) -> (u64, u64) {
        let (uc, uv, ubase, uabs) = self.unaccounted.get();
        if uc == cell && uv == now && ubase != 0 && uabs != 0 {
            (ubase, uabs)
        } else {
            let fresh = (next_epoch(), next_epoch());
            self.unaccounted.set((cell, now, fresh.0, fresh.1));
            fresh
        }
    }

    fn sync_before_write(&mut self, cell: u64, before: u64) {
        if !self.is_synced(cell, before) {
            let (uc, uv, ubase, uabs) = self.unaccounted.get();
            if uc == cell && uv == before && ubase != 0 && uabs != 0 {
                (self.base_epoch, self.absent_epoch, self.keys_epoch) = (ubase, uabs, ubase);
            } else {
                (self.base_epoch, self.absent_epoch, self.keys_epoch) = (next_epoch(), next_epoch(), next_epoch());
                if let Ok(mut cache) = self.stamp_cache.try_borrow_mut() { cache.clear_children(); }
            }
            if self.cell != cell {
                self.unpacked_at.clear();
            }
            self.turn_or_tool_settled_seq = self.turn_or_tool_settled_seq.wrapping_add(1);
            self.bump_session_signal();
            self.cell = cell;
            self.map_covered_from = before;
            self.sessions.clear();
            self.map_ring.clear();
        }
        self.accounted_to = before + 1;
        self.last_write_ver = before + 1;
    }

    fn record_map_edit(&mut self, id: &str) {
        let ver = self.last_write_ver;
        if let Some(back) = self.map_ring.back_mut() && back.session == id {
            back.to_ver = ver;
            return;
        }
        if self.map_ring.len() >= MAP_RING_CAP && let Some(evicted) = self.map_ring.pop_front() {
            self.map_covered_from = evicted.to_ver;
        }
        self.map_ring.push_back(MapEditSpan { to_ver: ver, session: id.to_owned() });
    }

    /// Mutates an existing loaded transcript `id`, atomically recording its earliest modified
    /// message index when `f` returns `Some(at)`. Does not touch `map` when `id` is absent.
    pub(crate) fn edit<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        f: impl FnOnce(&mut Transcript) -> (Option<usize>, R),
    ) -> Option<R> {
        if !rune::Tracked::untracked(map).contains_key(id) { return None; }
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let t = rows.get_mut(id)?;
        let (len_before, cold_before) = (t.messages.len(), t.cold_chunks().len());
        let (dirty, out) = f(t);
        let cold_after = t.cold_chunks().len();
        if cold_after < cold_before {
            self.note_unpacked(id);
        } else if t.messages.len() > len_before {
            self.turn_or_tool_settled_seq = self.turn_or_tool_settled_seq.wrapping_add(1);
        }
        if dirty.is_some() || t.messages.len() != len_before || cold_after != cold_before {
            self.bump_session_signal();
        }
        if let Some(at) = dirty { self.touched_with(id, at, SummaryImpact::From(at)); }
        Some(out)
    }

    /// Mutates an existing loaded transcript `id` for one live SSE event `(ty, data)`, classifying
    /// its parent-visible child-card summary impact in O(1) before and after `f` runs.
    /// Returns `(out, child_summary_may_have_changed)` when `id` is present.
    pub(super) fn edit_event<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        ty: &str,
        data: &Value,
        is_running: bool,
        f: impl FnOnce(&mut Transcript) -> (Option<usize>, R),
    ) -> Option<(R, bool)> {
        if !rune::Tracked::untracked(map).contains_key(id) { return None; }
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let t = rows.get_mut(id)?;
        let pre = EventPreCheck::before(ty, data, t);
        let (len_before, cold_before) = (t.messages.len(), t.cold_chunks().len());
        let (dirty, out) = f(t);
        let cold_after = t.cold_chunks().len();
        if cold_after < cold_before {
            self.note_unpacked(id);
        }
        if t.messages.len() != len_before
            || cold_after != cold_before
            || (dirty.is_some() && !is_intra_step_delta_event(ty))
        {
            self.bump_session_signal();
        }
        let summary_changed = if let Some(at) = dirty {
            if is_pack_boundary_event(ty) {
                self.turn_or_tool_settled_seq = self.turn_or_tool_settled_seq.wrapping_add(1);
            }
            let impact = pre.after(ty, data, dirty, t);
            self.touched_with(id, at, impact);
            match impact {
                SummaryImpact::None => false,
                SummaryImpact::RunningInvariant => !is_running,
                SummaryImpact::From(_) => true,
            }
        } else {
            false
        };
        Some((out, summary_changed))
    }

    /// Mutates or inserts transcript `id` (`f` receives `(transcript, is_first_insert)`),
    /// atomically recording `0` on fresh insert or `at` when `f` returns `Some(at)`.
    pub(crate) fn edit_or_insert<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        f: impl FnOnce(&mut Transcript, bool) -> (Option<usize>, R),
    ) -> R {
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let (first, t) = match rows.get_mut(id) {
            Some(t) => (false, t),
            None => {
                // A newly inserted or reopened session gets its own non-reusable epoch with
                // `prev_base: None` so prior versions from before a tab close never match.
                self.keys_epoch = next_epoch();
                self.sessions.insert(id.to_owned(), SessionEditLog::new(None));
                (
                    true,
                    rows.entry(id.to_owned()).or_insert_with(|| Transcript::new(id.to_owned(), Vec::new())),
                )
            }
        };
        let (len_before, cold_before) = (t.messages.len(), t.cold_chunks().len());
        let (dirty, out) = f(t, first);
        let cold_after = t.cold_chunks().len();
        if cold_after < cold_before {
            self.note_unpacked(id);
        } else if t.messages.len() > len_before {
            self.turn_or_tool_settled_seq = self.turn_or_tool_settled_seq.wrapping_add(1);
        }
        if first || dirty.is_some() || t.messages.len() != len_before || cold_after != cold_before {
            self.bump_session_signal();
        }
        if first {
            self.touched_with(id, 0, SummaryImpact::From(0));
        } else if let Some(at) = dirty {
            self.touched_with(id, at, SummaryImpact::From(at));
        }
        out
    }

    pub(crate) fn remove(&mut self, map: &mut rune::Tracked<HashMap<String, Transcript>>, id: &str) -> Option<Transcript> {
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let removed = rows.remove(id);
        self.sessions.remove(id);
        self.unpacked_at.remove(id);
        if let Ok(mut cache) = self.stamp_cache.try_borrow_mut() { cache.forget_child(id); }
        if removed.is_some() {
            // Keep `base_epoch` untouched so every other open/loaded session retains warm caches;
            // rotate only `absent_epoch` for removed sessions (and if `id` ever reopens,
            // `edit_or_insert` assigns a brand-new `next_epoch()`), while recording `id` in
            // `map_ring` for `Sessions.Changed` watchers.
            self.absent_epoch = next_epoch();
            self.keys_epoch = next_epoch();
            self.bump_session_signal();
            self.record_map_edit(id);
        }
        removed
    }

    /// Records that the preceding accounted write mutated `id` starting at message `at` with the
    /// given parent-visible child-card summary impact.
    fn touched_with(&mut self, id: &str, at: usize, impact: SummaryImpact) {
        let base_ver = pack_version(self.base_epoch, 0);
        let ok = match self.sessions.get_mut(id) {
            Some(log) => log.note(at, impact),
            None => {
                let mut log = SessionEditLog::new(Some(base_ver));
                let ok = log.note(at, impact);
                self.sessions.insert(id.to_owned(), log);
                ok
            }
        };
        if !ok {
            (self.base_epoch, self.absent_epoch, self.keys_epoch) = (next_epoch(), next_epoch(), next_epoch());
            self.map_covered_from = self.accounted_to;
            self.sessions.clear();
            self.map_ring.clear();
            if let Ok(mut cache) = self.stamp_cache.try_borrow_mut() { cache.clear_children(); }
            return;
        }
        self.record_map_edit(id);
    }

    /// Advances the ledger version across a pure-reactivity `Tracked::touch` on `transcripts`
    /// (such as `ServerData::touch_tracked` on permanent server switch) without minting a fresh
    /// epoch. Only advances when `before` matches the last accounted version (or already-observed
    /// `unaccounted` snapshot), so any prior unaccounted write stays mismatched and forces fresh
    /// epochs on the next read or write.
    pub(crate) fn note_reactive_touch(&mut self, cell: u64, before: u64, after: u64) {
        if after <= before { return; }
        if self.is_synced(cell, before) {
            self.accounted_to = after;
        } else {
            let (uc, uv, ubase, uabs) = self.unaccounted.get();
            if uc == cell && uv == before && ubase != 0 && uabs != 0 {
                self.unaccounted.set((cell, after, ubase, uabs));
            }
        }
    }

    fn version_with(&self, cell: u64, now: u64, session: &str, present: bool, of: impl FnOnce(&SessionEditLog) -> u64) -> u64 {
        if !self.is_synced(cell, now) {
            let (base_ep, abs_ep) = self.unaccounted_epochs(cell, now);
            return pack_version(if present { base_ep } else { abs_ep }, 0);
        }
        if !present { return pack_version(self.absent_epoch, 0); }
        self.sessions.get(session).map_or_else(|| pack_version(self.base_epoch, 0), of)
    }

    pub(crate) fn own_version(&self, cell: u64, now: u64, session: &str, present: bool) -> u64 {
        self.version_with(cell, now, session, present, |log| pack_version(log.epoch, log.all.edits))
    }

    pub(super) fn summary_version(&self, cell: u64, now: u64, session: &str, present: bool) -> u64 {
        self.version_with(cell, now, session, present, |log| log.sparse_version(log.summary.edits))
    }

    pub(super) fn settled_version(&self, cell: u64, now: u64, session: &str, present: bool) -> u64 {
        self.version_with(cell, now, session, present, |log| log.sparse_version(log.settled_edits))
    }

    fn ring_changed_from(
        &self,
        (cell, now): (u64, u64),
        session: &str,
        present: bool,
        since: u64,
        current: u64,
        ring: impl FnOnce(&SessionEditLog) -> &EditRing,
    ) -> Option<usize> {
        if since == current { return Some(usize::MAX); }
        if !present || !self.is_synced(cell, now) { return None; }
        let log = self.sessions.get(session)?;
        let (since_epoch, since_local) = ((since >> LOCAL_BITS) & EPOCH_MASK, since & LOCAL_MASK);
        if since_epoch == log.epoch {
            ring(log).changed_from(since_local)
        } else if log.prev_base == Some(since) {
            ring(log).changed_from(0)
        } else {
            None
        }
    }

    pub(crate) fn changed_from(&self, cell: u64, now: u64, session: &str, present: bool, since: u64) -> Option<usize> {
        let current = self.own_version(cell, now, session, present);
        self.ring_changed_from((cell, now), session, present, since, current, |log| &log.all)
    }

    pub(super) fn summary_changed_from(&self, cell: u64, now: u64, session: &str, present: bool, since: u64) -> Option<usize> {
        let current = self.summary_version(cell, now, session, present);
        self.ring_changed_from((cell, now), session, present, since, current, |log| &log.summary)
    }

    /// Unique session IDs whose transcripts mutated (or were removed) between map versions `from`
    /// and `to`, when every write in `(from, to]` was accounted and still fits in `map_ring`.
    pub(crate) fn edited_sessions(&self, cell: u64, from: u64, to: u64) -> Option<Vec<&str>> {
        if !self.is_synced(cell, to) || from > to || from < self.map_covered_from { return None; }
        let mut out: Vec<&str> = Vec::new();
        for span in &self.map_ring {
            if span.to_ver > from && !out.contains(&span.session.as_str()) { out.push(span.session.as_str()); }
        }
        Some(out)
    }

    pub(super) fn keys_epoch(&self, cell: u64, now: u64) -> u64 {
        if self.is_synced(cell, now) { self.keys_epoch } else { self.unaccounted_epochs(cell, now).0 }
    }

    /// Approximate heap bytes owned by the edit ledger and incremental child-summary cache.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let sessions_bytes = self.sessions.capacity()
            .saturating_mul(size_of::<String>() + size_of::<SessionEditLog>() + 1)
            .saturating_add(self.sessions.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));
        let ring_bytes = self.map_ring.capacity()
            .saturating_mul(size_of::<MapEditSpan>())
            .saturating_add(self.map_ring.iter().fold(0usize, |a, s| a.saturating_add(s.session.capacity())));
        let cache_bytes = self.stamp_cache.try_borrow().map_or(0, |c| c.estimated_bytes());
        let unpack_bytes = self
            .unpacked_at
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Instant>() + 1)
            .saturating_add(
                self.unpacked_at.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())),
            );
        sessions_bytes
            .saturating_add(ring_bytes)
            .saturating_add(cache_bytes)
            .saturating_add(unpack_bytes)
    }

    fn note_unpacked(&mut self, id: &str) {
        self.unpack_seq = self.unpack_seq.wrapping_add(1);
        self.unpacked_at.insert(id.to_owned(), Instant::now());
    }

    /// Monotonic counter advanced whenever any accounted write unpacks cold transcript chunks.
    pub(crate) fn unpack_seq(&self) -> u64 {
        self.unpack_seq
    }

    #[inline]
    fn bump_session_signal(&mut self) {
        self.session_signal_seq = self.session_signal_seq.wrapping_add(1).max(1);
    }

    /// Coarse monotonic counter advanced on turn-boundary appends and tool/step/compaction
    /// settlements (never on streaming text/reasoning deltas).
    pub(crate) fn turn_or_tool_settled_seq(&self) -> u64 {
        self.turn_or_tool_settled_seq
    }

    /// Monotonic `(epoch, seq)` version of transcript state observable by `Sessions.Changed`
    /// (`session_version_for`). Stays constant across pure intra-step `session.text.delta`,
    /// `session.reasoning.delta`, and `session.tool.progress` appends, while advancing on every
    /// message/step/failure/usage/compaction/remove/unaccounted transcript change and server swap.
    #[inline]
    pub(crate) fn session_signal_version(&self, cell: u64, now: u64) -> (u64, u64) {
        if self.is_synced(cell, now) {
            (self.base_epoch, self.session_signal_seq)
        } else {
            (self.unaccounted_epochs(cell, now).0, 0)
        }
    }

    /// Recent unpack timestamp for `id` while still within `UNPACK_GRACE`.
    pub(crate) fn unpacked_at(&self, id: &str) -> Option<Instant> {
        self.unpacked_at.get(id).copied()
    }

    /// Prunes unpack timestamps that are older than `max_age` or absent from `transcripts`,
    /// returning the remaining active `(session_id, unpacked_at)` entries without removing them so
    /// sibling windows sharing `ServerData` all observe the full post-unpack grace window.
    pub(crate) fn sync_unpacked(
        &mut self,
        transcripts: &HashMap<String, Transcript>,
        now: Instant,
        max_age: std::time::Duration,
    ) -> Vec<(String, Instant)> {
        if self.unpacked_at.is_empty() {
            return Vec::new();
        }
        let mut active = Vec::new();
        self.unpacked_at.retain(|id, &mut at| {
            let keep = transcripts.contains_key(id) && now.saturating_duration_since(at) < max_age;
            if keep {
                active.push((id.clone(), at));
            }
            keep
        });
        if self.unpacked_at.capacity() > self.unpacked_at.len().saturating_mul(4).saturating_add(16) {
            self.unpacked_at.shrink_to(self.unpacked_at.len().saturating_add(4));
        }
        active
    }

    /// Drops expired or absent unpack timestamps when a server has zero resident transcripts.
    pub(crate) fn prune_unpacked(
        &mut self,
        transcripts: &HashMap<String, Transcript>,
        now: Instant,
        max_age: std::time::Duration,
    ) {
        if self.unpacked_at.is_empty() {
            return;
        }
        self.unpacked_at.retain(|id, &mut at| {
            transcripts.contains_key(id) && now.saturating_duration_since(at) < max_age
        });
        if self.unpacked_at.is_empty() && self.unpacked_at.capacity() > 16 {
            self.unpacked_at.shrink_to_fit();
        }
    }
}

/// True for pure intra-step SSE delta events that never alter message count, step completion,
/// assistant failure/error state, token usage, or compaction state (`Sessions.Changed` invariant).
#[inline]
fn is_intra_step_delta_event(ty: &str) -> bool {
    matches!(ty, "session.text.delta" | "session.reasoning.delta" | "session.tool.progress")
}

/// True for SSE event types that add a `Message::User` turn boundary or settle an open tool,
/// step, shell, compaction, or execution (excludes hot text/reasoning streaming deltas).
fn is_pack_boundary_event(ty: &str) -> bool {
    matches!(
        ty,
        "session.prompted"
            | "session.user.message"
            | "session.tool.success"
            | "session.tool.failed"
            | "session.step.ended"
            | "session.step.failed"
            | "session.compaction.ended"
            | "session.compaction.failed"
            | "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted"
            | "session.shell.ended"
    )
}

impl App {
    fn transcript_state(&self, session: &str) -> (u64, u64, bool) {
        (rune::Tracked::id(&self.transcripts), rune::Tracked::version(&self.transcripts), rune::Tracked::untracked(&self.transcripts).contains_key(session))
    }

    /// Monotonic version of `session`'s own transcript: unaffected by sibling subagent, tab close,
    /// or unrelated root session stream deltas, and globally unique across servers and tab reopens.
    pub(crate) fn own_transcript_version(&self, session: &str) -> u64 {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.own_version(cell, now, session, present)
    }

    /// Monotonic summary version of `session`'s own transcript: invariant across pure
    /// `Part::Text` / `Part::Reasoning` streaming deltas on open steps (and all other sessions'
    /// edits), while advancing on every tool call, step start/end, message/key change, cold unpack,
    /// or unaccounted write.
    pub(crate) fn own_transcript_summary_version(&self, session: &str) -> u64 {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.summary_version(cell, now, session, present)
    }

    /// Session `session`'s first message that may have changed since [`Self::own_transcript_version`]
    /// returned `since`. Survives interleaved multi-subagent and background streams.
    pub(crate) fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.changed_from(cell, now, session, present, since)
    }
}
