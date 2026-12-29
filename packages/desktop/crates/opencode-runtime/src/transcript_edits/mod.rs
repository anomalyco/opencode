//! Per-session transcript edit ledger so interleaved subagent and background streams never
//! collapse `transcript_changed_from` to `None` (`from = 0`) or rebuild an unrelated timeline.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use opencode_kit::model::Transcript;
use rune::time::Instant;
use serde_json::Value;

pub mod child_summary;
mod classify;
mod ring;

use child_summary::{ChildStampCache, EventPreCheck, SummaryImpact};

use classify::{is_intra_step_delta_event, is_pack_boundary_event};
use ring::{EPOCH_MASK, EditKind, EditRing, LOCAL_BITS, LOCAL_MASK, SessionEditLog, next_epoch, pack_version};

const MAP_RING_CAP: usize = 32;

struct MapEditSpan { to_ver: u64, session: String }

/// Per-session edit ledger over a host's `transcripts` map. Unaccounted writes (stories, local echoes,
/// bulk clears, server swaps) advance `Tracked::version(map)` past `accounted_to`, automatically
/// rolling into a fresh globally unique epoch without manual bookkeeping at cold call sites.
#[derive(Default)]
pub struct TranscriptEdits {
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
    sessions: HashMap<String, SessionEditLog>,
    map_ring: Vec<MapEditSpan>,
    pub stamp_cache: RefCell<ChildStampCache>,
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
    unpacked_at: HashMap<String, Instant>,
    /// Per-server assistant steps left open when the event stream dropped (`Transcript::apply_caught_from`).
    stream_gaps: HashMap<String, HashSet<String>>,
    /// Per-server pre-gap last message ID per resident transcript, scoping `is_apart` across drops.
    gap_anchors: HashMap<String, String>,
    /// Per-server newest message ID confirmed by a server page read, so stream-only arrivals cannot
    /// hide a gap from `is_apart` when no reconnect anchor is present.
    page_anchors: HashMap<String, String>,
    /// Sessions with a new execution, prompt, or inbox delivery awaiting their next step's reload.
    step_reloads: HashSet<String>,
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
                self.stream_gaps.clear();
                self.gap_anchors.clear();
                self.page_anchors.clear();
                self.step_reloads.clear();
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
        if let Some(back) = self.map_ring.last_mut() && back.session == id {
            back.to_ver = ver;
            return;
        }
        if self.map_ring.len() >= MAP_RING_CAP {
            self.map_covered_from = self.map_ring.remove(0).to_ver;
        }
        self.map_ring.push(MapEditSpan { to_ver: ver, session: id.to_owned() });
    }

    /// Mutates an existing loaded transcript `id`, atomically recording its earliest modified
    /// message index when `f` returns `Some(at)`. Does not touch `map` when `id` is absent.
    pub fn edit<R>(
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
    pub fn edit_event<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        ty: &str,
        data: &Value,
        is_running: bool,
        f: impl FnOnce(&mut Transcript) -> (Option<usize>, R),
    ) -> Option<(R, bool)> {
        self.edit_event_with_gap(map, id, ty, data, is_running, |t, _| f(t))
    }

    /// Like [`Self::edit_event`], passing `id`'s active stream-gap set in the same borrow and
    /// pruning the entry once cleared.
    pub fn edit_event_with_gap<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        ty: &str,
        data: &Value,
        is_running: bool,
        f: impl FnOnce(&mut Transcript, Option<&mut HashSet<String>>) -> (Option<usize>, R),
    ) -> Option<(R, bool)> {
        self.edit_event_with_pre_check(
            map,
            id,
            ty,
            is_running,
            |t| EventPreCheck::before(ty, data, t),
            |pre, dirty, t| pre.after(ty, data, dirty, t),
            f,
        )
    }

    /// Zero-DOM counterpart to [`Self::edit_event_with_gap`] for typed `Incoming::Delta` frames,
    /// preserving O(1) child-card summary invariance without building a `serde_json::Value`.
    pub fn edit_delta_with_gap<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        delta: &opencode_kit::client::StreamDelta,
        is_running: bool,
        f: impl FnOnce(&mut Transcript, Option<&mut HashSet<String>>) -> (Option<usize>, R),
    ) -> Option<(R, bool)> {
        let ty = delta.event_type();
        let ordinal = delta.ordinal.map(|o| o as usize);
        let want_text = delta.kind.is_text();
        self.edit_event_with_pre_check(
            map,
            &delta.session_id,
            ty,
            is_running,
            |t| EventPreCheck::before_delta(t, &delta.assistant_message_id, want_text, ordinal),
            |pre, dirty, t| pre.after_delta(&delta.delta, dirty, t),
            f,
        )
    }

    /// Zero-DOM counterpart to [`Self::edit_event`] for typed `Incoming::PartLifecycle` frames
    /// (`session.{text,reasoning}.{started,ended}`), preserving O(1) child-card summary invariance
    /// without building a `serde_json::Value`.
    pub fn edit_part_lifecycle<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        lc: &opencode_kit::client::StreamPartLifecycle,
        is_running: bool,
        f: impl FnOnce(&mut Transcript) -> (Option<usize>, R),
    ) -> Option<(R, bool)> {
        let ty = lc.event_type();
        let is_text = lc.kind.is_text();
        let is_ended = lc.kind.is_ended();
        self.edit_event_with_pre_check(
            map,
            &lc.session_id,
            ty,
            is_running,
            |t| EventPreCheck::before_part_lifecycle(t, &lc.assistant_message_id, is_text, is_ended),
            |pre, dirty, t| pre.after_delta("", dirty, t),
            |t, _| f(t),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn edit_event_with_pre_check<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        ty: &str,
        is_running: bool,
        before_pre: impl FnOnce(&Transcript) -> EventPreCheck,
        after_impact: impl FnOnce(EventPreCheck, Option<usize>, &Transcript) -> SummaryImpact,
        f: impl FnOnce(&mut Transcript, Option<&mut HashSet<String>>) -> (Option<usize>, R),
    ) -> Option<(R, bool)> {
        if !rune::Tracked::untracked(map).contains_key(id) { return None; }
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let t = rows.get_mut(id)?;
        let pre = before_pre(t);
        let (len_before, cold_before) = (t.messages.len(), t.cold_chunks().len());
        let gap = (!self.stream_gaps.is_empty()).then(|| self.stream_gaps.get_mut(id)).flatten();
        let (dirty, out) = f(t, gap);
        if !self.stream_gaps.is_empty() && self.stream_gaps.get(id).is_some_and(HashSet::is_empty) {
            self.stream_gaps.remove(id);
        }
        if ty == "session.revert.committed"
            && self.page_anchors.get(id).is_some_and(|anc| !t.contains_id(anc))
        {
            match last_message_id(t) {
                Some(last) => {
                    self.page_anchors.insert(id.to_owned(), last.to_owned());
                }
                None => {
                    self.page_anchors.remove(id);
                }
            }
        }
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
            let impact = after_impact(pre, dirty, t);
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
    pub fn edit_or_insert<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        f: impl FnOnce(&mut Transcript, bool) -> (Option<usize>, R),
    ) -> R {
        self.edit_or_insert_with_gap(map, id, |t, first, _| f(t, first))
    }

    /// Like [`Self::edit_or_insert`], passing `id`'s active stream-gap set in the same borrow and
    /// pruning the entry once cleared.
    pub fn edit_or_insert_with_gap<R>(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
        f: impl FnOnce(&mut Transcript, bool, Option<&mut HashSet<String>>) -> (Option<usize>, R),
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
                self.page_anchors.remove(id);
                self.sessions.insert(id.to_owned(), SessionEditLog::new(None));
                (
                    true,
                    rows.entry(id.to_owned()).or_insert_with(|| Transcript::new(id.to_owned(), Vec::new())),
                )
            }
        };
        let (len_before, cold_before) = (t.messages.len(), t.cold_chunks().len());
        let gap = (!self.stream_gaps.is_empty()).then(|| self.stream_gaps.get_mut(id)).flatten();
        let (dirty, out) = f(t, first, gap);
        if !self.stream_gaps.is_empty() && self.stream_gaps.get(id).is_some_and(HashSet::is_empty) {
            self.stream_gaps.remove(id);
        }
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

    pub fn remove(&mut self, map: &mut rune::Tracked<HashMap<String, Transcript>>, id: &str) -> Option<Transcript> {
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let removed = rows.remove(id);
        self.sessions.remove(id);
        self.unpacked_at.remove(id);
        self.stream_gaps.remove(id);
        self.gap_anchors.remove(id);
        self.page_anchors.remove(id);
        self.step_reloads.remove(id);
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

    /// Records that the immediately preceding accounted write purely prepended `by` older
    /// messages ahead of `id`'s existing slice without mutating any prior message.
    pub fn record_prepend(&mut self, id: &str, by: usize) {
        if by > 0 {
            self.touched_kind(id, EditKind::Prepend(by), SummaryImpact::From(0));
        }
    }

    /// Records that the preceding accounted write mutated `id` starting at message `at` with the
    /// given parent-visible child-card summary impact.
    fn touched_with(&mut self, id: &str, at: usize, impact: SummaryImpact) {
        self.touched_kind(id, EditKind::From(at), impact);
    }

    fn touched_kind(&mut self, id: &str, kind: EditKind, impact: SummaryImpact) {
        let base_ver = pack_version(self.base_epoch, 0);
        let ok = match self.sessions.get_mut(id) {
            Some(log) => log.note_kind(kind, impact),
            None => {
                let mut log = SessionEditLog::new(Some(base_ver));
                let ok = log.note_kind(kind, impact);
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
    pub fn note_reactive_touch(&mut self, cell: u64, before: u64, after: u64) {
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

    pub fn own_version(&self, cell: u64, now: u64, session: &str, present: bool) -> u64 {
        self.version_with(cell, now, session, present, |log| pack_version(log.epoch, log.all.edits))
    }

    pub fn summary_version(&self, cell: u64, now: u64, session: &str, present: bool) -> u64 {
        self.version_with(cell, now, session, present, |log| log.sparse_version(log.summary.edits))
    }

    pub fn settled_version(&self, cell: u64, now: u64, session: &str, present: bool) -> u64 {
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

    pub fn changed_from(&self, cell: u64, now: u64, session: &str, present: bool, since: u64) -> Option<usize> {
        let current = self.own_version(cell, now, session, present);
        self.ring_changed_from((cell, now), session, present, since, current, |log| &log.all)
    }

    /// Returns `(prepended, dirty_from)` in current message indices since `since`, preserving
    /// verified pure-prepend prefixes so timeline caches can shift instead of wiping at index 0.
    pub fn change_since(&self, cell: u64, now: u64, session: &str, present: bool, since: u64) -> Option<(usize, usize)> {
        let current = self.own_version(cell, now, session, present);
        if since == current { return Some((0, usize::MAX)); }
        if !present || !self.is_synced(cell, now) { return None; }
        let log = self.sessions.get(session)?;
        let (since_epoch, since_local) = ((since >> LOCAL_BITS) & EPOCH_MASK, since & LOCAL_MASK);
        if since_epoch == log.epoch {
            log.all.change_since(since_local)
        } else if log.prev_base == Some(since) {
            log.all.change_since(0)
        } else {
            None
        }
    }

    pub fn summary_changed_from(&self, cell: u64, now: u64, session: &str, present: bool, since: u64) -> Option<usize> {
        let current = self.summary_version(cell, now, session, present);
        self.ring_changed_from((cell, now), session, present, since, current, |log| &log.summary)
    }

    /// Unique session IDs whose transcripts mutated (or were removed) between map versions `from`
    /// and `to`, when every write in `(from, to]` was accounted and still fits in `map_ring`.
    pub fn edited_sessions(&self, cell: u64, from: u64, to: u64) -> Option<Vec<&str>> {
        if !self.is_synced(cell, to) || from > to || from < self.map_covered_from { return None; }
        let mut out: Vec<&str> = Vec::new();
        for span in &self.map_ring {
            if span.to_ver > from && !out.contains(&span.session.as_str()) { out.push(span.session.as_str()); }
        }
        Some(out)
    }

    pub fn keys_epoch(&self, cell: u64, now: u64) -> u64 {
        if self.is_synced(cell, now) { self.keys_epoch } else { self.unaccounted_epochs(cell, now).0 }
    }

    #[inline]
    fn bump_session_signal(&mut self) {
        self.session_signal_seq = self.session_signal_seq.wrapping_add(1).max(1);
    }

    /// Coarse monotonic counter advanced on turn-boundary appends and tool/step/compaction
    /// settlements (never on streaming text/reasoning deltas).
    pub fn turn_or_tool_settled_seq(&self) -> u64 {
        self.turn_or_tool_settled_seq
    }

    /// Monotonic `(epoch, seq)` version of transcript state observable by `Sessions.Changed`
    /// (`session_version_for`). Stays constant across pure intra-step `session.text.delta`,
    /// `session.reasoning.delta`, and `session.tool.progress` appends, while advancing on every
    /// message/step/failure/usage/compaction/remove/unaccounted transcript change and server swap.
    #[inline]
    pub fn session_signal_version(&self, cell: u64, now: u64) -> (u64, u64) {
        if self.is_synced(cell, now) {
            (self.base_epoch, self.session_signal_seq)
        } else {
            (self.unaccounted_epochs(cell, now).0, 0)
        }
    }

    /// Arms the stream-gap barrier and preserves the earliest pre-gap tail anchor for every
    /// resident transcript when the event stream drops, goes unanswered, or resyncs.
    pub fn arm_stream_gaps(&mut self, transcripts: &HashMap<String, Transcript>) {
        for (sid, t) in transcripts {
            let open = t.open_steps();
            if !open.is_empty() {
                self.stream_gaps.entry(sid.clone()).or_default().extend(open);
            }
            if let Some(last) = t
                .messages
                .last()
                .map(opencode_kit::model::Message::id)
                .or_else(|| t.cold_chunks().last().map(opencode_kit::model::ColdChunk::last_id))
            {
                self.gap_anchors.entry(sid.clone()).or_insert_with(|| last.to_owned());
            }
        }
    }

    pub fn gap_anchor(&self, id: &str) -> Option<&str> {
        self.gap_anchors.get(id).map(String::as_str)
    }

    pub fn clear_gap_anchor(&mut self, id: &str) {
        self.gap_anchors.remove(id);
    }

    pub fn page_anchor(&self, id: &str) -> Option<&str> {
        self.page_anchors.get(id).map(String::as_str)
    }

    /// Records the newest non-empty message ID confirmed by a server page read for `id`.
    /// When `replace` is false, an existing anchor positioned at or after `last_id` is kept so an
    /// out-of-order older read cannot rewind it.
    pub fn note_page_anchor(&mut self, id: &str, last_id: Option<&str>, t: Option<&Transcript>, replace: bool) {
        let Some(last) = last_id.filter(|s| !s.is_empty()) else {
            if replace {
                self.page_anchors.remove(id);
            }
            return;
        };
        if !replace
            && let Some(existing) = self.page_anchors.get(id)
            && let Some(t) = t
            && let (Some(cur), Some(next)) = (anchor_order(t, existing), anchor_order(t, last))
            && next <= cur
        {
            return;
        }
        self.page_anchors.insert(id.to_owned(), last.to_owned());
    }

    /// True when `id` has at least one open assistant step captured across a stream gap
    /// (excluding the `UNSEEN` sentinel alone).
    pub fn has_step_gap(&self, id: &str) -> bool {
        self.stream_gaps
            .get(id)
            .is_some_and(|g| g.iter().any(|s| s != opencode_kit::model::UNSEEN))
    }

    /// True when `id` has any unhealed stream gap (`UNSEEN`, open step, or pre-gap anchor).
    pub fn has_unhealed_gap(&self, id: &str) -> bool {
        self.stream_gaps.contains_key(id) || self.gap_anchors.contains_key(id)
    }

    /// True when `id` has an open gapped step blocking smooth tail-growth animation.
    pub fn has_visible_gap(&self, id: &str) -> bool {
        self.has_step_gap(id)
    }

    pub fn step_reloads(&mut self) -> &mut HashSet<String> {
        &mut self.step_reloads
    }

    pub fn retain_gaps(&mut self, keep: impl Fn(&str) -> bool) {
        self.stream_gaps.retain(|id, _| keep(id));
        self.gap_anchors.retain(|id, _| keep(id));
        self.page_anchors.retain(|id, _| keep(id));
        self.step_reloads.retain(|id| keep(id));
    }

    pub fn absorb_gaps(&mut self, from: &mut Self, transcripts: &HashMap<String, Transcript>) {
        for (id, gaps) in std::mem::take(&mut from.stream_gaps) {
            self.stream_gaps.entry(id).or_default().extend(gaps);
        }
        for (id, incoming) in std::mem::take(&mut from.gap_anchors) {
            match self.gap_anchors.get_mut(&id) {
                None => {
                    self.gap_anchors.insert(id, incoming);
                }
                Some(existing) if existing.as_str() != incoming.as_str() => {
                    if let Some(t) = transcripts.get(&id) {
                        let incoming_earlier = match (anchor_order(t, &incoming), anchor_order(t, existing)) {
                            (Some(inc), Some(cur)) => inc < cur,
                            (Some(_), None) => true,
                            _ => false,
                        };
                        if incoming_earlier {
                            *existing = incoming;
                        }
                    }
                }
                Some(_) => {}
            }
        }
        for (id, incoming) in std::mem::take(&mut from.page_anchors) {
            self.page_anchors.entry(id).or_insert(incoming);
        }
        self.step_reloads.extend(std::mem::take(&mut from.step_reloads));
    }

    /// Approximate heap bytes owned by the edit ledger and incremental child-summary cache.
    pub fn estimated_bytes(&self) -> usize {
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
    pub fn unpack_seq(&self) -> u64 {
        self.unpack_seq
    }

    /// Recent unpack timestamp for `id` while still within `UNPACK_GRACE`.
    pub fn unpacked_at(&self, id: &str) -> Option<Instant> {
        self.unpacked_at.get(id).copied()
    }

    /// Prunes unpack timestamps that are older than `max_age` or absent from `transcripts`,
    /// returning the remaining active `(session_id, unpacked_at)` entries without removing them so
    /// sibling windows sharing `ServerData` all observe the full post-unpack grace window.
    pub fn sync_unpacked(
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
        active.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        active
    }

    /// Drops expired or absent unpack timestamps when a server has zero resident transcripts.
    pub fn prune_unpacked(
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

fn last_message_id(t: &Transcript) -> Option<&str> {
    t.messages
        .iter()
        .rev()
        .map(opencode_kit::model::Message::id)
        .find(|id| !id.is_empty())
        .or_else(|| {
            t.cold_chunks()
                .iter()
                .rev()
                .map(opencode_kit::model::ColdChunk::last_id)
                .find(|id| !id.is_empty())
        })
}

fn anchor_order(t: &Transcript, id: &str) -> Option<(u8, usize)> {
    if let Some(chunk) = t.cold.chunk_index_of(id) {
        Some((0, chunk))
    } else {
        t.hot_index_of(id).map(|idx| (1, idx))
    }
}
