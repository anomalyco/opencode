//! Per-session transcript edit ledger so interleaved subagent and background streams never
//! collapse `transcript_changed_from` to `None` (`from = 0`) or rebuild an unrelated timeline.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kit::model::{Message, Part, Transcript};

use crate::App;

const RING_CAP: usize = 16;
const MAP_RING_CAP: usize = 32;
const STAMP_CACHE_KEPT: usize = 16;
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
struct RingSpan {
    from_edit: u64,
    to_edit: u64,
    low: usize,
}

struct SessionEditLog {
    epoch: u64,
    /// `own_version` held right before edit 1 when this log started on an already-present
    /// transcript (`Some(pack_version(base_epoch, 0))`), or `None` when freshly inserted.
    prev_base: Option<u64>,
    edits: u64,
    ring: [RingSpan; RING_CAP],
    head: usize,
    len: usize,
}

impl SessionEditLog {
    fn new(prev_base: Option<u64>) -> Self {
        Self {
            epoch: next_epoch(),
            prev_base,
            edits: 0,
            ring: [RingSpan::default(); RING_CAP],
            head: 0,
            len: 0,
        }
    }

    fn note(&mut self, low: usize) -> bool {
        if self.edits >= LOCAL_MASK {
            return false;
        }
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
        if since_local == self.edits {
            return Some(usize::MAX);
        }
        if since_local > self.edits || self.len == 0 {
            return None;
        }
        if self.ring[self.head].from_edit > since_local + 1 {
            return None;
        }
        let mut low = usize::MAX;
        for i in 0..self.len {
            let span = self.ring[(self.head + i) % RING_CAP];
            if span.to_edit > since_local {
                low = low.min(span.low);
            }
        }
        Some(low)
    }
}

struct MapEditSpan {
    to_ver: u64,
    session: String,
}

type CellStamp = (u32, u64);

struct LastStampMemo {
    shown: String,
    transcripts: CellStamp,
    sessions: CellStamp,
    running: CellStamp,
    out: (u32, u64, u64),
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
struct ChildStampCache {
    tick: u64,
    /// Bounded LRU of confirmed loaded descendant IDs keyed by `shown`, valid while
    /// `(keys_epoch, sessions_stamp)` matches.
    family: Vec<FamilyEntry>,
    /// Per-child `(own_version, is_running, summary_hash)`.
    per_child: HashMap<String, (u64, bool, u64)>,
    /// Bounded LRU whole-call memo keyed by `shown`, valid while
    /// `(transcripts_stamp, sessions_stamp, running_stamp)` matches.
    last: Vec<LastStampMemo>,
}

impl ChildStampCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }
}

/// Per-session edit ledger over `App::transcripts`. Unaccounted writes (stories, local echoes,
/// bulk clears, server swaps) advance `Tracked::version(map)` past `accounted_to`, automatically
/// rolling into a fresh globally unique epoch without manual bookkeeping at cold call sites.
#[derive(Default)]
pub(crate) struct TranscriptEdits {
    cell: u32,
    accounted_to: u64,
    /// Stable epoch for loaded sessions untouched since the last unaccounted map reset (never
    /// rotated on single-tab removal so sibling tabs keep 100% warm caches).
    base_epoch: u64,
    /// Monotonic epoch returned for absent/removed session IDs without retaining tombstones.
    absent_epoch: u64,
    /// Monotonic epoch rotated whenever keys are inserted into, removed from, or reset in `transcripts`.
    keys_epoch: u64,
    /// Memoizes `(cell, map_ver, base_ep, absent_ep)` across read-only calls after an unaccounted write.
    unaccounted: Cell<(u32, u64, u64, u64)>,
    map_covered_from: u64,
    last_write_ver: u64,
    sessions: HashMap<String, SessionEditLog>,
    map_ring: VecDeque<MapEditSpan>,
    stamp_cache: RefCell<ChildStampCache>,
}

impl TranscriptEdits {
    fn sync_before_write(&mut self, cell: u32, before: u64) {
        if self.base_epoch == 0 || self.cell != cell || self.accounted_to != before {
            let (uc, uv, ubase, uabs) = self.unaccounted.get();
            if uc == cell && uv == before && ubase != 0 && uabs != 0 {
                self.base_epoch = ubase;
                self.absent_epoch = uabs;
                self.keys_epoch = ubase;
            } else {
                self.base_epoch = next_epoch();
                self.absent_epoch = next_epoch();
                self.keys_epoch = next_epoch();
            }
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
        if let Some(back) = self.map_ring.back_mut()
            && back.session == id
        {
            back.to_ver = ver;
            return;
        }
        if self.map_ring.len() >= MAP_RING_CAP
            && let Some(evicted) = self.map_ring.pop_front()
        {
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
        if !rune::Tracked::untracked(map).contains_key(id) {
            return None;
        }
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let t = rows.get_mut(id)?;
        let (dirty, out) = f(t);
        if let Some(at) = dirty {
            self.touched(id, at);
        }
        Some(out)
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
        let first = !rows.contains_key(id);
        if first {
            // A newly inserted or reopened session gets its own non-reusable epoch with
            // `prev_base: None` so prior versions from before a tab close never match.
            self.keys_epoch = next_epoch();
            self.sessions.insert(id.to_owned(), SessionEditLog::new(None));
        }
        let t = rows
            .entry(id.to_owned())
            .or_insert_with(|| Transcript { session: id.to_owned(), messages: Vec::new() });
        let (dirty, out) = f(t, first);
        if first {
            self.touched(id, 0);
        } else if let Some(at) = dirty {
            self.touched(id, at);
        }
        out
    }

    pub(crate) fn remove(
        &mut self,
        map: &mut rune::Tracked<HashMap<String, Transcript>>,
        id: &str,
    ) {
        let (cell, before) = (rune::Tracked::id(map), rune::Tracked::version(map));
        let rows = &mut **map;
        self.sync_before_write(cell, before);
        let removed = rows.remove(id).is_some();
        self.sessions.remove(id);
        if removed {
            // Keep `base_epoch` untouched so every other open/loaded session retains warm caches;
            // rotate only `absent_epoch` for removed sessions (and if `id` ever reopens,
            // `edit_or_insert` assigns a brand-new `next_epoch()`), while recording `id` in
            // `map_ring` for `Sessions.Changed` watchers.
            self.absent_epoch = next_epoch();
            self.keys_epoch = next_epoch();
            self.record_map_edit(id);
        }
    }

    /// Records that the preceding accounted write mutated `id` starting at message `at`.
    fn touched(&mut self, id: &str, at: usize) {
        let base_ver = pack_version(self.base_epoch, 0);
        let ok = match self.sessions.get_mut(id) {
            Some(log) => log.note(at),
            None => {
                let mut log = SessionEditLog::new(Some(base_ver));
                let ok = log.note(at);
                self.sessions.insert(id.to_owned(), log);
                ok
            }
        };
        if !ok {
            self.base_epoch = next_epoch();
            self.absent_epoch = next_epoch();
            self.keys_epoch = next_epoch();
            self.map_covered_from = self.accounted_to;
            self.sessions.clear();
            self.map_ring.clear();
            return;
        }
        self.record_map_edit(id);
    }

    fn unaccounted_version(&self, cell: u32, now: u64, present: bool) -> u64 {
        let (uc, uv, ubase, uabs) = self.unaccounted.get();
        let (base_ep, abs_ep) = if uc == cell && uv == now && ubase != 0 && uabs != 0 {
            (ubase, uabs)
        } else {
            let fresh = (next_epoch(), next_epoch());
            self.unaccounted.set((cell, now, fresh.0, fresh.1));
            fresh
        };
        pack_version(if present { base_ep } else { abs_ep }, 0)
    }

    /// Advances the ledger version across a pure-reactivity `Tracked::touch` on `transcripts`
    /// (such as `ServerData::touch_tracked` on permanent server switch) without minting a fresh
    /// epoch. Only advances when `before` matches the last accounted version (or already-observed
    /// `unaccounted` snapshot), so any prior unaccounted write stays mismatched and forces fresh
    /// epochs on the next read or write.
    pub(crate) fn note_reactive_touch(&mut self, cell: u32, before: u64, after: u64) {
        if after <= before {
            return;
        }
        if self.base_epoch != 0 && self.cell == cell && self.accounted_to == before {
            self.accounted_to = after;
        } else {
            let (uc, uv, ubase, uabs) = self.unaccounted.get();
            if uc == cell && uv == before && ubase != 0 && uabs != 0 {
                self.unaccounted.set((cell, after, ubase, uabs));
            }
        }
    }

    pub(crate) fn own_version(&self, cell: u32, now: u64, session: &str, present: bool) -> u64 {
        if self.base_epoch != 0 && cell == self.cell && now == self.accounted_to {
            if !present {
                return pack_version(self.absent_epoch, 0);
            }
            match self.sessions.get(session) {
                Some(log) => pack_version(log.epoch, log.edits),
                None => pack_version(self.base_epoch, 0),
            }
        } else {
            self.unaccounted_version(cell, now, present)
        }
    }

    pub(crate) fn changed_from(
        &self,
        cell: u32,
        now: u64,
        session: &str,
        present: bool,
        since: u64,
    ) -> Option<usize> {
        let current = self.own_version(cell, now, session, present);
        if since == current {
            return Some(usize::MAX);
        }
        if !present || self.base_epoch == 0 || cell != self.cell || now != self.accounted_to {
            return None;
        }
        let log = self.sessions.get(session)?;
        let since_epoch = (since >> LOCAL_BITS) & EPOCH_MASK;
        let since_local = since & LOCAL_MASK;
        if since_epoch == log.epoch {
            log.changed_from(since_local)
        } else if log.prev_base == Some(since) {
            log.changed_from(0)
        } else {
            None
        }
    }

    /// Unique session IDs whose transcripts mutated (or were removed) between map versions `from`
    /// and `to`, when every write in `(from, to]` was accounted and still fits in `map_ring`.
    pub(crate) fn edited_sessions(&self, cell: u32, from: u64, to: u64) -> Option<Vec<&str>> {
        if self.base_epoch == 0 || cell != self.cell || to != self.accounted_to || from > to || from < self.map_covered_from {
            return None;
        }
        let mut out: Vec<&str> = Vec::new();
        for span in &self.map_ring {
            if span.to_ver > from && !out.contains(&span.session.as_str()) {
                out.push(span.session.as_str());
            }
        }
        Some(out)
    }
}

impl TranscriptEdits {
    fn keys_epoch(&self, cell: u32, now: u64) -> u64 {
        if self.base_epoch != 0 && cell == self.cell && now == self.accounted_to {
            self.keys_epoch
        } else {
            let (uc, uv, ubase, uabs) = self.unaccounted.get();
            if uc == cell && uv == now && ubase != 0 && uabs != 0 {
                ubase
            } else {
                let fresh = (next_epoch(), next_epoch());
                self.unaccounted.set((cell, now, fresh.0, fresh.1));
                fresh.0
            }
        }
    }
}

fn first_line_trimmed(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches(['#', '*', '-', ' ']))
}

fn hash_child_transcript(cid: &str, ct: &Transcript, is_running: bool) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    cid.hash(&mut h);
    ct.messages.len().hash(&mut h);
    for m in &ct.messages {
        let Message::Assistant(a) = m else { continue };
        (&a.id, a.created, a.completed, a.error.is_some(), a.failure.is_some(), a.parts.len()).hash(&mut h);
        let settle_text = !is_running || a.completed.is_some();
        for p in &a.parts {
            match p {
                Part::Tool { id, name, status, payload, .. } => {
                    (0u8, id.as_str(), std::mem::discriminant(status), crate::agent_rows::step_of_summary(name, payload.summary())).hash(&mut h);
                }
                Part::Text { text } => {
                    (1u8, !text.trim().is_empty(), settle_text.then(|| first_line_trimmed(text))).hash(&mut h);
                }
                Part::Reasoning { .. } => {}
            }
        }
    }
    h.finish()
}

impl App {
    /// Monotonic version of `session`'s own transcript: unaffected by sibling subagent, tab close,
    /// or unrelated root session stream deltas, and globally unique across servers and tab reopens.
    pub(crate) fn own_transcript_version(&self, session: &str) -> u64 {
        let (cell, now) = (rune::Tracked::id(&self.transcripts), rune::Tracked::version(&self.transcripts));
        let present = rune::Tracked::untracked(&self.transcripts).contains_key(session);
        self.transcript_edits.own_version(cell, now, session, present)
    }

    /// Session `session`'s first message that may have changed since [`Self::own_transcript_version`]
    /// returned `since`. Survives interleaved multi-subagent and background streams.
    pub(crate) fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        let (cell, now) = (rune::Tracked::id(&self.transcripts), rune::Tracked::version(&self.transcripts));
        let present = rune::Tracked::untracked(&self.transcripts).contains_key(session);
        self.transcript_edits.changed_from(cell, now, session, present, since)
    }

    /// Stamp for `"timeline-fade"` covering `shown`'s own transcript plus the exact summary bits
    /// mounted `a-*` subagent cards can read from loaded child transcripts via `agent_run`
    /// (last tool step and, once idle, first line of the child's final answer — never child
    /// text/reasoning token deltas while running).
    pub(crate) fn shown_transcript_stamp(&self, shown: &str) -> (u32, u64, u64) {
        let t_stamp = (rune::Tracked::id(&self.transcripts), rune::Tracked::version(&self.transcripts));
        let s_stamp = (rune::Tracked::id(&self.sessions), rune::Tracked::version(&self.sessions));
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
                            && self.session(cid).is_some_and(|info| {
                                info.parent.as_deref() == Some(shown) || self.descends(cid, shown)
                            })
                    })
                    .cloned()
                    .collect();
                kids.sort_unstable();
                if cache.per_child.len() > transcripts.len().saturating_mul(2).saturating_add(16) {
                    cache.per_child.retain(|k, _| transcripts.contains_key(k));
                }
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
        for cid in &family[fam_idx].kids {
            let Some(ct) = transcripts.get(cid) else { continue };
            let c_own = self.transcript_edits.own_version(t_stamp.0, t_stamp.1, cid, true);
            let is_running = running.contains(cid);
            let hash = match per_child.get(cid) {
                Some(&(pv, pr, ph)) if pv == c_own && pr == is_running => ph,
                _ => {
                    let h = hash_child_transcript(cid, ct, is_running);
                    per_child.insert(cid.clone(), (c_own, is_running, h));
                    h
                }
            };
            child_acc = child_acc.wrapping_add(hash);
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
