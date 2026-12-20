//! The timeline's projection, kept and made incremental. A transcript of ten thousand messages
//! projects in milliseconds, and its region builds again for many reasons that change none of
//! it (scrolling past its end, a poll, Find opening), or change only its end (a streamed word, a
//! tool finishing, a steer waiting).
//!
//! So a long transcript's rows are kept in spans (`span`): the newest span, from the last prompt
//! a turn can't run past, projects when its row structure changes; older spans project once, and again
//! only when a message in them changes (their stamp, `stamps_of`). Within a long turn, frozen
//! 64-step prefix chunks (`turn_cache`) share immutable `Rc<[RowSpec]>` slices directly with
//! [`Projection`], while mutable per-turn bounds (`end`, `live`) sit in [`Projection::turns`].

use std::cell::{Cell, RefCell};
use std::hash::{BuildHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{self, Message, NoticeKind, Part, Transcript};

mod assemble;
mod host;

use self::assemble::{HeightsMeta, assemble, can_fill, next_first_step, prev_boundary};
pub(super) use self::assemble::shifted;
pub(super) use self::host::ProjectHost;
use self::host::{Global, GlobalRef, Tail, TailRef, global_of, needs_host_waiting, tail_of};
use super::lru::{OwnedSessionKey, SessionKey, SessionLru};
use super::span::{self, Inputs, MsgIx, SpanOut};
use super::{RowSpec, rhythm};
use crate::TimelineHost;

/// How many messages a span holds at least, above the newest.
const SPAN: usize = 1500;
/// Minimum messages the first build of a bottom-pinned session projects, newest first.
pub(super) const FIRST: usize = 48;
/// Ceiling on partial Frame-0 messages when consecutive turns collapse into very few rows.
const FIRST_MAX: usize = 300;
/// Minimum projected rows aimed for on Frame 0 so short or collapsed turns fill the viewport.
const FIRST_ROWS: usize = 32;
const _: () = assert!(FIRST > 0 && FIRST <= FIRST_MAX && SPAN > 0);

/// Mutable turn-wide bounds and liveness shared across all chunks of a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnMeta {
    pub start: usize,
    pub end: usize,
    pub live: bool,
}

/// A transcript's rows: its spans' and turn chunks' rows in order, with the rows where two
/// chunks meet spaced against each other (`seams`).
#[derive(Default)]
pub struct Projection {
    pub(super) spans: Vec<Rc<[RowSpec]>>,
    /// The index of each chunk's first row.
    pub(super) starts: Vec<usize>,
    len: usize,
    /// The rows where chunks meet, spaced against their neighbours, by index.
    pub(super) seams: Vec<(usize, Rc<RowSpec>)>,
    /// Per-turn `(start, end, live)` sorted ascending by `start`.
    pub(super) turns: Vec<TurnMeta>,
    older: bool,
    pub(super) partial: bool,
    /// Which projection made the rows: a virtual list keeps the keys of the last commit given
    /// the same one (`El::virtual_rows_version`).
    pub generation: u64,
    /// Revision of the settled prefix, independent of streamed edits in the newest span.
    pub heights_generation: u64,
    /// While busy, known heights stop before the newest span (including its preceding seam).
    /// Those rows are measured normally, never seeded from an obsolete recalled height.
    pub stable_rows: usize,
    /// Row index strictly preceding the active turn's trailing open/streaming assistant step and
    /// `TurnTail`, extending `stamp_cache` eligibility to completed prefix rows inside a busy turn.
    pub stamp_settled_rows: usize,
}

impl Projection {
    pub fn len(&self) -> usize { self.len }
    pub fn is_empty(&self) -> bool { self.len == 0 }
    /// Whether older loaded messages still await background projection above row 0.
    #[inline]
    pub fn is_partial(&self) -> bool { self.partial }
    pub fn iter(&self) -> impl Iterator<Item = &RowSpec> { (0..self.len).filter_map(|i| self.get(i)) }

    pub fn get(&self, i: usize) -> Option<&RowSpec> {
        self.seams.binary_search_by_key(&i, |(at, _)| *at).ok().map(|k| &*self.seams[k].1).or_else(|| self.base(i))
    }

    /// Last row whose key equals `key`, walking chunk slices and seam overrides directly in
    /// reverse in `O(rows_visited)` without per-index binary searches.
    pub(crate) fn rfind_key(&self, key: &str) -> Option<&RowSpec> {
        let mut seam = self.seams.len();
        for (chunk, &base) in self.spans.iter().zip(&self.starts).rev() {
            let end = base + chunk.len();
            while seam > 0 && self.seams[seam - 1].0 >= end {
                seam -= 1;
            }
            if seam == 0 || self.seams[seam - 1].0 < base {
                if let Some(row) = chunk.iter().rev().find(|r| r.key == key) {
                    return Some(row);
                }
                continue;
            }
            for (off, row) in chunk.iter().enumerate().rev() {
                let effective = if seam > 0 && self.seams[seam - 1].0 == base + off {
                    seam -= 1;
                    &*self.seams[seam].1
                } else {
                    row
                };
                if effective.key == key {
                    return Some(effective);
                }
            }
        }
        None
    }

    /// Current `(end, live)` for the turn starting at message `start`, falling back to
    /// `(default_end, default_live)` when absent.
    #[inline]
    pub fn turn_bounds(&self, start: usize, default_end: usize, default_live: bool) -> (usize, bool) {
        if let Some(last) = self.turns.last() && last.start == start { return (last.end, last.live); }
        match self.turns.binary_search_by_key(&start, |m| m.start) {
            Ok(i) => (self.turns[i].end, self.turns[i].live),
            Err(_) => (default_end, default_live),
        }
    }

    /// Row `i` as its chunk projected it.
    fn base(&self, i: usize) -> Option<&RowSpec> {
        let k = self.starts.partition_point(|&s| s <= i).checked_sub(1)?;
        self.spans[k].get(i - self.starts[k])
    }
}

/// A span above the newest: its messages, their stamp, and its projected chunks/turns.
pub(super) struct Kept {
    range: Range<usize>,
    stamp: u64,
    pub(super) out: SpanOut,
}

/// A session's projection as it stands.
pub(super) struct Session {
    pub(super) global: Global,
    /// The transcript's version and the newest span's inputs the rows were projected at.
    version: u64,
    pub(super) tail: Tail,
    /// The spans above the newest, oldest first, running to `newest`'s start; the first starts
    /// below the transcript's start until they're all projected.
    pub(super) spans: Vec<Kept>,
    pub(super) newest: (Range<usize>, SpanOut),
    /// Structural revisions of the active span, updated only from the host's first edit.
    pub(super) newest_shapes: Vec<u64>,
    /// The first projected message's id: where it stands now says how many messages landed
    /// above it (an older page).
    pub(super) top: Option<String>,
    pub(super) fork_at: Option<usize>,
    pub(super) rows: Rc<Projection>,
    heights_generation: u64,
    /// Global [`WANTED`] stamp when this session was last built or completed.
    wanted_gen: u64,
    /// A partial projection's spans above, projected a span a frame and landed at once ([`poll`]).
    pub(super) fill: Fill,
}

/// The spans above a partial projection on their way: each landing costs the timeline's list a
/// pass over all its keys, so they land at once, but a long transcript's take many frames of
/// work to project, so each frame projects one span ([`SPAN`] messages) of them.
#[derive(Default)]
pub(super) enum Fill {
    #[default]
    Idle,
    /// Projected above `top`, newest first, each stamped as it was projected.
    Climbing { top: usize, spans: Vec<Kept> },
}

impl Session {
    pub(super) fn top(&self) -> usize {
        self.spans.first().map_or(self.newest.0.start, |s| s.range.start)
    }

    #[inline]
    fn needs_fill(&self) -> bool {
        self.top() > 0 || matches!(self.fill, Fill::Climbing { .. })
    }
}

/// The sessions whose projections are kept hot (sized on native desktop to cover large
/// multi-project / multi-server open-tab sets without cold projection rebuilds), and the subset
/// preserved across unhinted idle rest.
#[cfg(not(target_arch = "wasm32"))]
const KEPT: usize = 32;
#[cfg(target_arch = "wasm32")]
const KEPT: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const REST_KEPT: usize = 16;
#[cfg(target_arch = "wasm32")]
const REST_KEPT: usize = 4;

thread_local! {
    static SESSIONS: RefCell<SessionLru<OwnedSessionKey, Session, KEPT>> = RefCell::new(SessionLru::new());
    /// Each projection's number; 0 is the empty one.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Each settled-prefix revision; 0 is the empty default.
    static HEIGHTS_GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Moves when a partial projection was filled in, so the timeline's region builds again.
    static WANTED: Cell<u64> = const { Cell::new(0) };
    /// Cached sessions in `SESSIONS` with partial spans left to climb (`top() > 0` or
    /// `Fill::Climbing`), so `poll` returns `false` in O(1) without borrowing `SESSIONS`.
    static CLIMBING_COUNT: Cell<usize> = const { Cell::new(0) };
}

#[inline]
fn sync_climbing_count(m: &SessionLru<OwnedSessionKey, Session, KEPT>) {
    CLIMBING_COUNT.set(m.iter().filter(|(_, s)| s.needs_fill()).count());
}

#[inline]
fn bump_wanted() -> u64 { let n = WANTED.get().wrapping_add(1); WANTED.set(n); n }

#[inline]
fn insert_session(m: &mut SessionLru<OwnedSessionKey, Session, KEPT>, key: OwnedSessionKey, session: Session) {
    let expected = CLIMBING_COUNT.get() + usize::from(session.needs_fill());
    m.insert_or_evict(key, session);
    sync_climbing_count(m);
    if CLIMBING_COUNT.get() < expected { bump_wanted(); }
}

fn lookup_cached(source_id: u64, session: &str, global: &GlobalRef<'_>, version: u64, tail: &TailRef<'_>, fork_at: Option<usize>) -> Option<Rc<Projection>> {
    let lookup = (source_id, session);
    SESSIONS.with_borrow_mut(|m| {
        m.get_mut(&lookup as &dyn SessionKey)
            .filter(|k| k.global.matches(global) && k.version == version && k.tail.matches(tail) && k.fork_at == fork_at)
            .map(|k| k.rows.clone())
    })
}

fn take_session(source_id: u64, session: &str) -> Option<Session> {
    let lookup = (source_id, session);
    SESSIONS.with_borrow_mut(|m| {
        let k = m.remove(&lookup as &dyn SessionKey);
        if k.as_ref().is_some_and(Session::needs_fill) {
            sync_climbing_count(m);
        }
        k
    })
}

pub(in crate::timeline) mod ops {
    use opencode_kit::model::{Inbox, Transcript};

    use super::{Inputs, TimelineHost};

    pub(in crate::timeline) trait ProjectionOps: 'static {
        fn active_session_id(&self) -> Option<&str>;
        fn transcript_source_id(&self) -> u64;
        fn transcript_version(&self, sid: &str) -> Option<u64>;
        fn transcript_changed_from(&self, sid: &str, since: u64) -> Option<usize>;
        fn transcript_change_since(&self, sid: &str, since: u64) -> Option<(usize, usize)>;
        fn fold_user_messages(&self) -> bool;
        fn sources_enabled(&self) -> bool;
        fn has_working_label(&self, sid: &str) -> bool;
        fn has_session_waiting(&self, sid: &str) -> bool;
        fn inbox_for(&self, sid: &str) -> Option<&Inbox>;
        fn at_end(&self, sid: &str) -> bool;
        fn record_cache_lookup(&self, hit: bool);
        fn is_session_stopped(&self, sid: &str) -> bool;
        fn read_inputs(&self, t: &Transcript) -> Inputs<'_>;
        fn visit_transcript(&self, sid: &str, f: &mut dyn FnMut(&Transcript));
    }

    const _: Option<&dyn ProjectionOps> = None;

    impl<S: TimelineHost> ProjectionOps for S {
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn transcript_source_id(&self) -> u64 { <S as TimelineHost>::transcript_source_id(self) }
        fn transcript_version(&self, sid: &str) -> Option<u64> { <S as TimelineHost>::transcript_version(self, sid) }
        fn transcript_changed_from(&self, sid: &str, since: u64) -> Option<usize> { <S as TimelineHost>::transcript_changed_from(self, sid, since) }
        fn transcript_change_since(&self, sid: &str, since: u64) -> Option<(usize, usize)> { <S as TimelineHost>::transcript_change_since(self, sid, since) }
        fn fold_user_messages(&self) -> bool { <S as TimelineHost>::fold_user_messages(self) }
        fn sources_enabled(&self) -> bool { <S as TimelineHost>::sources_enabled(self) }
        fn has_working_label(&self, sid: &str) -> bool { <S as TimelineHost>::working_label_for(self, sid).is_some() }
        fn has_session_waiting(&self, sid: &str) -> bool { <S as TimelineHost>::session_waiting(self, sid).is_some() }
        fn inbox_for(&self, sid: &str) -> Option<&Inbox> { <S as TimelineHost>::inbox_for(self, sid) }
        fn at_end(&self, sid: &str) -> bool { <S as TimelineHost>::ends(self).at_end(sid) }
        fn record_cache_lookup(&self, hit: bool) { <S as TimelineHost>::record_cache_lookup(self, hit) }
        fn is_session_stopped(&self, sid: &str) -> bool { <S as TimelineHost>::is_session_stopped(self, sid) }
        fn read_inputs(&self, t: &Transcript) -> Inputs<'_> { Inputs::read(self, t) }
        fn visit_transcript(&self, sid: &str, f: &mut dyn FnMut(&Transcript)) { let _ = <S as TimelineHost>::with_transcript(self, sid, f); }
    }
}

#[inline(never)]
fn rows_ops(s: &dyn ops::ProjectionOps, t: &Transcript) -> Rc<Projection> {
    let sid = t.session.as_str();
    let Some(version) = s.transcript_version(sid) else {
        let inp = s.read_inputs(t);
        let changed_from = |since: u64| s.transcript_changed_from(sid, since);
        return project_unversioned_cold(&ProjectHost::for_span(s, t, &inp, true, &changed_from), t, &inp);
    };
    let fold_user = s.fold_user_messages();
    let inp = s.read_inputs(t);
    let sources = s.sources_enabled();
    let global = global_of(&inp, fold_user, sources);
    let (has_label, has_waiting, inbox) = (s.has_working_label(sid), s.has_session_waiting(sid), s.inbox_for(sid));
    let tail = tail_of(t, &inp, has_label, has_waiting, inbox);
    // Only a reader at the end can start with the newest rows: one scrolled up needs the row it
    // stands on.
    let partial = s.at_end(sid);
    let source_id = s.transcript_source_id();
    if let Some(rows) = lookup_cached(source_id, sid, &global, version, &tail, inp.fork_at()) {
        s.record_cache_lookup(true);
        return rows;
    }
    s.record_cache_lookup(false);
    let changed_from = |since: u64| s.transcript_changed_from(sid, since);
    let change_since = |since: u64| s.transcript_change_since(sid, since);
    let host = ProjectHost {
        source_id,
        version: Some(version),
        stopped: s.is_session_stopped(sid),
        sources_enabled: sources,
        has_host_waiting: needs_host_waiting(&inp) && (has_waiting || has_label),
        inbox: inbox.filter(|_| inp.revert.is_none()),
        changed_from: &changed_from,
    };
    rebuild_projection_miss_cold(&host, t, &inp, global, version, tail, partial, &change_since)
}

/// Transcript `t`'s rows: kept while what they read holds, projected only where it doesn't.
#[inline]
pub fn rows<S: TimelineHost>(s: &S, t: &Transcript) -> Rc<Projection> { rows_ops(s, t) }

#[cold]
#[inline(never)]
fn project_unversioned_cold(host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>) -> Rc<Projection> {
    let out = span::project_with(host, t, inp, 0..inp.shown(), true);
    Rc::new(Projection::new(
        out.chunks, out.turns, None, t, inp.timeline_tiles(), None, inp.older(),
        HeightsMeta { generation: next_heights_generation(), stable_rows: usize::MAX, stamp_settled_rows: usize::MAX },
    ))
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn rebuild_projection_miss_cold(
    host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, global: GlobalRef<'_>,
    version: u64, tail: TailRef<'_>, partial: bool,
    change_since: &dyn Fn(u64) -> Option<(usize, usize)>,
) -> Rc<Projection> {
    let source_id = host.source_id;
    let kept = take_session(source_id, &t.session);
    let was_climbing = kept.as_ref().is_some_and(Session::needs_fill);
    let wanted_gen = kept.as_ref().map_or_else(|| WANTED.get(), |k| k.wanted_gen);
    let mut session = match kept {
        Some(k) if k.global.matches(&global) => update(host, t, inp, k, version, tail, change_since)
            .unwrap_or_else(|g| first(host, t, inp, g, version, tail.into_owned(), false)),
        Some(_) => first(host, t, inp, global.into_owned(), version, tail.into_owned(), false),
        None => first(host, t, inp, global.into_owned(), version, tail.into_owned(), partial),
    };
    session.wanted_gen = if was_climbing && !session.needs_fill() { bump_wanted() } else { wanted_gen };
    let rows = session.rows.clone();
    super::lru::ensure_rest_hook();
    SESSIONS.with_borrow_mut(|m| insert_session(m, OwnedSessionKey(source_id, t.session.clone()), session));
    rows
}

/// A session's projection afresh: its newest span, then older ones, all of them, or (`partial`)
/// until at least [`FIRST`] messages and [`FIRST_ROWS`] rows show (capped at [`FIRST_MAX`]),
/// [`poll`] projecting the rest on subsequent frames.
#[inline(never)]
fn first(host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, global: Global, version: u64, tail: Tail, partial: bool) -> Session {
    let shown = inp.shown();
    let messages = &t.messages[..shown];
    let start = newest_start(t, shown, 0, inp.hint_footer);
    let newest = (start..shown, span::project_with(host, t, inp, start..shown, true));
    let mut spans = Vec::new();
    let mut rows: usize = if partial { newest.1.chunks.iter().map(|c| c.len()).sum() } else { 0 };
    let mut top = start;
    while top > 0 {
        let Some(step) = next_first_step(partial, shown - top, rows) else { break };
        let range = older(t, shown, top, step);
        top = range.start;
        let kept = project_kept(host, t, inp, range);
        if partial { rows += kept.out.chunks.iter().map(|c| c.len()).sum::<usize>(); }
        spans.push(kept);
    }
    spans.reverse();
    stamp_all(t, inp, &mut spans);
    let top = messages.get(top).map(|m| m.id().to_owned());
    let mut newest_shapes = Vec::new();
    refresh_shapes(t, inp, start..shown, 0, &mut newest_shapes);
    assemble(t, inp, Session { global, version, tail, spans, newest, newest_shapes, top, fork_at: inp.fork_at(), rows: Rc::default(), heights_generation: next_heights_generation(), wanted_gen: 0, fill: Fill::Idle })
}

/// The transcript or the newest span's inputs changed: the spans above whose messages didn't
/// change keep their rows, the newest projects again, and new prompts start spans of their own.
/// A page landing above moves the spans down; messages gone or replaced under them (`Err`)
/// project the transcript afresh.
#[inline(never)]
fn update(
    host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, mut k: Session, version: u64,
    tail: TailRef<'_>, change_since: &dyn Fn(u64) -> Option<(usize, usize)>,
) -> Result<Session, Global> {
    let messages = &t.messages[..inp.shown()];
    let (mut dirty, mut moved_rows, mut structure_dirty) = (usize::MAX, false, false);
    let (mut prepended_spans, mut prepended_by, mut seam_run_open) = (0usize, 0usize, false);
    let (mut verified_prepend, was_older, fork_at) = (false, k.tail.is_older(), inp.fork_at());
    if k.version != version {
        // Messages that landed above the projected ones (an older page) move them down.
        let top = k.top();
        let moved = match &k.top {
            Some(id) => t
                .hot_index_of(id)
                .filter(|&i| i >= top && i < messages.len())
                .or_else(|| (top..messages.len()).find(|&i| messages[i].id() == id))
                .map(|i| i - top),
            None => Some(0),
        };
        let Some(by) = moved else { return Err(k.global) };
        if k.fork_at.map(|f| f + by) != fork_at { return Err(k.global); }
        k.fork_at = fork_at;
        if by > 0 {
            moved_rows = true;
            structure_dirty = true;
            k.fill = Fill::Idle;
            for sp in &mut k.spans {
                sp.range = sp.range.start + by..sp.range.end + by;
                sp.out.shift_by(by);
            }
            k.newest.0 = k.newest.0.start + by..k.newest.0.end + by;
            // A page that landed above a whole projection is the span above it.
            if top == 0 {
                let end = k.spans.first().map_or(k.newest.0.start, |sp| sp.range.start);
                if !span::boundary(messages, end) {
                    return Err(k.global);
                }
                let mut page = project_stamped(host, t, inp, 0..end);
                prepended_spans = page.len();
                page.append(&mut k.spans);
                k.spans = page;
            }
        }
        if k.spans.iter().any(|sp| sp.range.end > messages.len() || !span::boundary(messages, sp.range.end) || (sp.range.start > 0 && !span::boundary(messages, sp.range.start))) {
            return Err(k.global);
        }
        // A verified prepend (with no `Message::Note` whose shell echo could alter later notices)
        // leaves shifted spans past any seam `run_at`/`older` change untouched below `dirty_from`.
        let (change_by, dirty_from) = change_since(k.version).unwrap_or((0, 0));
        verified_prepend = by > 0
            && change_by == by
            && dirty_from > by
            && !messages[..by].iter().any(|m| matches!(m, Message::Note { .. }));
        prepended_by = if verified_prepend { by } else { 0 };
        seam_run_open = verified_prepend && span::has_open_run(t, by, fork_at);
        let from = if verified_prepend || (by == 0 && change_by == 0) { dirty_from } else { 0 };
        dirty = from;
        for sp in &mut k.spans[prepended_spans..] {
            let sp_from = if verified_prepend && ((sp.range.start == by && !was_older) || (seam_run_open && inp.turn_diffs() && !has_run_barrier(t, by, sp.range.start, fork_at))) {
                0
            } else {
                from
            };
            if let Some(stamp) = span_stamp(t, inp, &sp.range, sp_from)
                && sp.stamp != stamp
            {
                k.heights_generation = next_heights_generation();
                sp.out = span::project_with(host, t, inp, sp.range.clone(), false);
                sp.stamp = stamp;
                structure_dirty = true;
            }
        }
        let next_top = messages.get(k.top()).map(Message::id);
        super::lru::sync_opt_str(&mut k.top, next_top);
    }
    // Whether older messages remain above is the transcript's first span's to read (skip when
    // `prepended_spans > 0` because `project_stamped` just projected it with current `inp`).
    if prepended_spans == 0 && k.tail.is_older() != tail.is_older() && let Some(sp) = k.spans.first_mut().filter(|sp| sp.range.start == 0) {
        sp.out = span::project_with(host, t, inp, sp.range.clone(), false);
        stamp_all(t, inp, &mut k.spans[..1]);
        structure_dirty = true;
    }
    if k.fork_at != fork_at { return Err(k.global); }
    // The newest span starts where the spans above end, and splits at each prompt since.
    let mut from = k.spans.last().map_or(k.newest.0.start, |sp| sp.range.end);
    if from > messages.len() || (from > 0 && !span::boundary(messages, from)) {
        return Err(k.global);
    }
    let start = newest_start(t, inp.shown(), from, inp.hint_footer);
    if from < start {
        let mut added = Vec::new();
        while from < start {
            let end = (from + 1..=start).find(|&c| c == start || (c - from >= SPAN && span::boundary(messages, c))).unwrap_or(start);
            added.push(project_kept(host, t, inp, from..end));
            from = end;
        }
        stamp_all(t, inp, &mut added);
        k.spans.extend(added);
        structure_dirty = true;
    }
    let range = start..inp.shown();
    let newest_run_changed = verified_prepend && seam_run_open && !has_run_barrier(t, prepended_by, start, fork_at);
    let can_shift_newest = verified_prepend
        && k.newest.0 == range
        && dirty > start
        && !newest_run_changed
        && !(start == prepended_by && !was_older)
        && inp.hint_footer.is_none()
        && inp.pending.is_empty()
        && k.tail.matches_shifted(&tail, prepended_by, start > 0);
    let shifted = !can_shift_newest && (moved_rows || k.newest.0.start != start);
    let tail_changed = !can_shift_newest && !k.tail.matches(&tail);
    // A host without an edit range conservatively reports 0. Historical content edits must
    // invalidate even when they preserve every row key and structural message stamp.
    if shifted || dirty <= k.newest.0.start || inp.shown() < k.newest.0.end
        || k.tail.is_older() != tail.is_older() || k.tail.is_busy() != tail.is_busy()
        || (!tail.is_busy() && (!can_shift_newest || dirty < usize::MAX) && (k.version != version || tail_changed))
    {
        k.heights_generation = next_heights_generation();
    }
    if shifted { k.newest_shapes.clear(); }
    let changed = refresh_shapes(t, inp, range.clone(), if shifted { 0 } else { dirty }, &mut k.newest_shapes);
    // A streamed word or pure prepend changes no row structure in `newest`; shift or reuse it.
    if shifted || changed || tail_changed {
        k.newest = (range, span::project_with(host, t, inp, start..inp.shown(), true));
        structure_dirty = true;
    } else if can_shift_newest {
        k.newest.1.shift_by(prepended_by);
    }
    k.version = version;
    k.tail.sync_from(tail);
    if k.spans.is_empty() {
        super::lru::sync_opt_str(&mut k.top, messages.get(start).map(Message::id));
    }
    let (partial, older) = (k.top() > 0, inp.older() || k.top() > 0);
    if !structure_dirty && k.rows.heights_generation == k.heights_generation && k.rows.older == older && k.rows.partial == partial {
        return Ok(k);
    }
    Ok(assemble(t, inp, k))
}

/// Projects one more span above a partial projection; with the climb at the transcript's top,
/// lands them all at once (each landing costs the timeline's list a pass over all its keys).
/// Returns the session and whether the spans landed.
#[inline(never)]
fn fill(host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, mut k: Session) -> (Session, bool) {
    let messages = &t.messages[..inp.shown()];
    let (mut top, mut climbed) = match std::mem::take(&mut k.fill) {
        Fill::Climbing { top, spans } if top <= k.top() => (top, spans),
        _ => (k.top(), Vec::new()),
    };
    if top > 0 {
        let range = older(t, inp.shown(), top, SPAN);
        top = range.start;
        climbed.extend(project_stamped(host, t, inp, range));
    }
    if top > 0 {
        k.fill = Fill::Climbing { top, spans: climbed };
        return (k, false);
    }
    k.heights_generation = next_heights_generation();
    climbed.reverse();
    climbed.append(&mut k.spans);
    k.spans = climbed;
    k.top = messages.get(k.top()).map(|m| m.id().to_owned());
    (assemble(t, inp, k), true)
}

fn next_heights_generation() -> u64 { let n = HEIGHTS_GENERATION.get().wrapping_add(1); HEIGHTS_GENERATION.set(n); n }

/// Where the newest span starts: the last prompt after `from` a span can start at, else `from`.
fn newest_start(t: &Transcript, shown: usize, from: usize, hint: Option<MsgIx>) -> usize {
    // Keep the temporary footer out of frozen history. At fade end the
    // next prompt can split the span normally, dropping the empty footer.
    let cursor = hint.map_or(shown, |i| i.get().saturating_add(1)).min(shown);
    prev_boundary(t, &t.messages[..shown], from, cursor)
}

/// The span just above message `top`: from the latest prompt a span can start at, at or above
/// `size` messages up, else from the transcript's start.
fn older(t: &Transcript, shown: usize, top: usize, size: usize) -> Range<usize> {
    let limit = top.saturating_sub(size);
    let start = if limit == 0 { 0 } else { prev_boundary(t, &t.messages[..shown], 0, limit.saturating_add(1).min(shown)) };
    start..top
}

#[inline(never)]
fn project_kept(host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, range: Range<usize>) -> Kept {
    Kept { stamp: 0, out: span::project_with(host, t, inp, range.clone(), false), range }
}

#[inline(never)]
fn project_stamped(host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, range: Range<usize>) -> Vec<Kept> {
    let mut spans = vec![project_kept(host, t, inp, range)];
    stamp_all(t, inp, &mut spans);
    spans
}

fn stamp_all(t: &Transcript, inp: &Inputs, spans: &mut [Kept]) {
    for sp in spans {
        if let Some(stamp) = span_stamp(t, inp, &sp.range, 0) { sp.stamp = stamp; }
    }
}

pub(super) fn hasher() -> impl Hasher { std::hash::BuildHasherDefault::<rustc_hash::FxHasher>::default().build_hasher() }

#[inline]
fn has_run_barrier(t: &Transcript, by: usize, at: usize, fork_at: Option<usize>) -> bool {
    fork_at.is_some_and(|fk| fk >= by && fk <= at)
        || t.prev_idle_before(at).is_some_and(|idle| idle >= by)
}

/// One span's stamp: everything about its messages its rows show, the prompts that start the
/// next span, and the run under way where it starts. Returns `None` when `end <= from`.
fn span_stamp(t: &Transcript, inp: &Inputs, r: &Range<usize>, from: usize) -> Option<u64> {
    let messages = &t.messages[..inp.shown()];
    let end = if r.end < messages.len() { super::delivery::end(0..0, &[], messages, r.end, &inp.detail) } else { r.end };
    if end <= from { return None; }
    let mut h = hasher();
    let has_idle = r.start > 0 && inp.turn_diffs() && t.prev_idle_before(r.end).is_some_and(|i| i >= r.start);
    let span_run = if has_idle { span::run_at(t, r.start, inp.fork_at()) } else { None };
    (span_run, r.start > 0 || inp.older()).hash(&mut h);
    for i in r.start..end.min(messages.len()) {
        shape(t, inp.shown(), i, &inp.detail, inp.full_codemode(), inp.flatten_code_mode()).hash(&mut h);
    }
    Some(h.finish())
}

fn refresh_shapes(t: &Transcript, inp: &Inputs, range: Range<usize>, from: usize, kept: &mut Vec<u64>) -> bool {
    let old_len = kept.len();
    let mut changed = old_len != range.len();
    kept.resize(range.len(), 0);
    let from = from.max(range.start).min(range.start + old_len).min(range.end);
    for i in from..range.end {
        let value = shape(t, inp.shown(), i, &inp.detail, inp.full_codemode(), inp.flatten_code_mode());
        let slot = &mut kept[i - range.start];
        changed |= *slot != value;
        *slot = value;
    }
    changed
}

/// What a row shows of message `m`, hashed: its kind and id, what makes its parts show or not
/// and how they fold, and nothing of what the row draws from it as it builds.
fn shape(t: &Transcript, shown: usize, mi: usize, detail: &crate::detail::Detail, script_diffs: bool, flatten_cm: bool) -> u64 {
    let m = &t.messages[mi];
    let execute_block = script_diffs && !flatten_cm;
    let mut h = hasher();
    let step = |h: &mut _, a: &model::Assistant| {
        (&a.id, a.completed.is_some(), a.has_error(), a.retry().is_some(), a.failure().map(|f| super::interrupted(&f.kind)), a.changed(), a.parts.len()).hash(h);
        a.text_phases().hash(h);
        crate::sources_chip::hash_assistant_sources(a, h);
        for (pi, p) in a.parts.iter().enumerate() {
            match p {
                Part::Text { text } => {
                    if !text.is_settled() && let Some(live) = text.as_live_str() {
                        let proof = t.text_append_proof(mi, pi);
                        if proof.is_some() && a.completed.is_none() {
                            super::row_height::text_scan(a.part_gen(pi), proof, live, true);
                        }
                        let facts = super::row_height::reply_facts(live, proof.map(|p| p.epoch.get()));
                        (
                            0u8,
                            live.trim().is_empty(),
                            rhythm::prose_top_inset(live).to_bits(),
                            facts.trim.to_bits(),
                            facts.code,
                            facts.urls,
                        ).hash(h);
                    } else {
                        // Settled prose is immutable; hash cached `(len, content_hash)` in O(1).
                        (0u8, 1u8, text.is_blank(), text.len(), text.content_hash()).hash(h);
                    }
                }
                Part::Reasoning { text, started, completed } => (1u8, text.is_blank(), started, completed).hash(h),
                Part::Tool(t) => {
                    let (id, name, status, payload, files) = (&*t.id, t.name.as_str(), &t.status, &t.payload, t.files());
                    let sum = payload.summary();
                    (2u8, id, name, std::mem::discriminant(status), crate::detail::failed_summary(name, status, sum), sum.job_id_str(), crate::images::shows(files)).hash(h);
                    (sum.input.input_hash, sum.metadata_hash).hash(h);
                    if name == "execute" {
                        crate::turns::codemode::hash_execute_flattened_signature(id, status, payload, script_diffs, execute_block, h);
                    }
                    if script_diffs && detail.placement(crate::detail::Category::Edit) != crate::detail::Placement::Hidden {
                        crate::activity::rules::script_change_summaries(name, status, sum).count().hash(h);
                    }
                    (sum.input.path(), sum.loaded_len(), sum.input.input_name()).hash(h);
                }
            }
        }
    };
    match m {
        Message::User { id, text } => (0u8, id, text).hash(&mut h),
        Message::Assistant(a) => {
            1u8.hash(&mut h);
            step(&mut h, a);
        }
        Message::Note { id, text, failed, step: s } => {
            (2u8, id, text, failed).hash(&mut h);
            step(&mut h, s);
        }
        Message::Notice(n) => {
            (3u8, &n.id, std::mem::discriminant(&n.kind), super::echoes_user_shell_in(t, shown, n), crate::detail::notice_placement(n, detail), crate::turn_errors::is_divider(n)).hash(&mut h);
            match &n.kind {
                NoticeKind::Finished(f) => (&f.agent, f.subagent, std::mem::discriminant(&f.outcome), &f.shell, &f.child).hash(&mut h),
                NoticeKind::Job { id, script, required, .. } => (id, script.map(|s| std::mem::discriminant(&s)), required).hash(&mut h),
                NoticeKind::Idle(pair) => pair.as_deref().map(|(e, created)| (&e.kind, &e.message, e.status, e.retry_after_ms, &e.body, created)).hash(&mut h),
                _ => {}
            }
        }
        Message::Compaction(c) => (4u8, &c.id, crate::compaction::pieces(c).iter().map(|p| p.key("")).collect::<Vec<_>>()).hash(&mut h),
    }
    h.finish()
}

pub(super) fn rest_trim_for(keep_sessions: Option<&[&str]>) -> Option<Vec<(u64, String)>> {
    SESSIONS.with(|c| c.try_borrow_mut().ok().map(|mut m| {
        let prev = CLIMBING_COUNT.get();
        match keep_sessions { Some([]) => m.trim_to(0), Some(ids) => m.retain_and_shrink(|k, _| ids.contains(&k.1.as_str())), None => m.trim_to(REST_KEPT) }
        sync_climbing_count(&m);
        if CLIMBING_COUNT.get() < prev { bump_wanted(); }
        m.keys().map(|k| (k.0, k.1.clone())).collect()
    }))
}
pub(super) fn forget_sessions(ids: &[String]) {
    SESSIONS.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            let prev = CLIMBING_COUNT.get();
            m.retain_and_shrink(|k, _| !ids.iter().any(|id| id == &k.1));
            sync_climbing_count(&m);
            if CLIMBING_COUNT.get() < prev { bump_wanted(); }
        }
    });
}
pub(super) fn cache_bytes(seen_rc: &mut std::collections::HashSet<usize>) -> usize {
    SESSIONS.with(|c| c.try_borrow().map_or(0, |m| m.table_bytes().saturating_add(m.iter().fold(0, |a, (k, s)| a.saturating_add(k.1.capacity()).saturating_add(super::tls::session_bytes(s, seen_rc))))))
}

/// Where a timeline's region learns its own partial projection was filled in: an input of the
/// region that moves when this session lands (without invalidating other cached sessions).
#[inline]
pub fn wanted_for(source_id: u64, session: Option<&str>) -> u64 {
    let Some(id) = session else { return 0 };
    let lookup = (source_id, id);
    SESSIONS.with_borrow(|m| m.get(&lookup as &dyn SessionKey).map_or_else(|| WANTED.get(), |k| k.wanted_gen))
}

/// True while any cached session has partial older spans left to climb (`CLIMBING_COUNT > 0`).
#[inline]
pub fn is_climbing() -> bool { CLIMBING_COUNT.get() > 0 }

/// Returns `Some(!needs_fill)` when `session` is cached, or `None` when absent.
#[inline]
pub(super) fn cached_fully_projected(source_id: u64, session: &str) -> Option<bool> {
    let lookup = (source_id, session);
    SESSIONS.with_borrow(|m| m.get(&lookup as &dyn SessionKey).map(|k| !k.needs_fill()))
}

fn is_climbing_at(source_id: u64, session: &str, version: Option<u64>) -> bool {
    let lookup = (source_id, session);
    SESSIONS.with_borrow(|m| m.get(&lookup as &dyn SessionKey).is_some_and(|k| k.top() > 0 && Some(k.version) == version))
}

#[inline(never)]
fn finish_poll(host: &ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, k: Session, id: &str) -> bool {
    let (mut k, landed) = fill(host, t, inp, k);
    if landed { k.wanted_gen = bump_wanted(); }
    SESSIONS.with_borrow_mut(|m| insert_session(m, OwnedSessionKey(host.source_id, id.to_owned()), k));
    landed
}

#[inline(never)]
fn poll_ops(s: &dyn ops::ProjectionOps, tx: &mut rune::Tx) -> bool {
    let Some(id) = s.active_session_id() else { return false };
    let source_id = s.transcript_source_id();
    let version = s.transcript_version(id);
    // A transcript that changed since its timeline last built projects in its next build.
    if !is_climbing_at(source_id, id, version) {
        return false;
    }
    let (mut filled, mut wake) = (false, false);
    s.visit_transcript(id, &mut |t| {
        let Some(k) = take_session(source_id, id) else { return };
        wake = true;
        let inp = s.read_inputs(t);
        if !can_fill(&k, t, &inp, &global_of(&inp, s.fold_user_messages(), s.sources_enabled())) { bump_wanted(); filled = true; return; }
        let changed_from = |since: u64| s.transcript_changed_from(&t.session, since);
        filled = finish_poll(&ProjectHost::for_span(s, t, &inp, false, &changed_from), t, &inp, k, id);
    });
    if wake { tx.wake_after(std::time::Duration::ZERO); }
    filled
}

/// Has the open session's partial projection project the rest, and asks for the next frame,
/// whose build of the timeline shows it ([`wanted_for`]).
#[inline]
pub fn poll<S: TimelineHost>(s: &S, tx: &mut rune::Tx) -> bool { CLIMBING_COUNT.get() != 0 && poll_ops(s, tx) }
