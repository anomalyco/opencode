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

use self::assemble::{HeightsMeta, assemble};
pub(super) use self::assemble::shifted;
use super::lru::{OwnedSessionKey, SessionKey, SessionLru};
use super::span::{self, Inputs, MsgIx, SpanOut};
use super::{RowSpec, rhythm};
use crate::TimelineHost;

/// How many messages a span holds at least, above the newest.
const SPAN: usize = 1500;
/// How many messages the first build of a session projects, newest first: its first screens.
const FIRST: usize = 300;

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

/// What every span reads besides its messages.
#[derive(PartialEq)]
pub(super) struct Global {
    extras: u64,
    pub(super) revert: Option<String>,
    /// The device scale the rows were spaced at (`rhythm::prose_insets`): a projection filled
    /// before a window's first view spaced them at 1, so the view that knows the scale respaces.
    scale: u32,
    /// Bit-packed `Detail` (21 bits: 7 × 3) + 6 boolean projection flags (`turn_diffs`,
    /// `full_codemode`, `flatten_code_mode`, `timeline_tiles`, `fold_user`, `sources`).
    detail_flags: u32,
}

/// What only the newest span reads: whether the turn runs or was stopped, its tail, and what
/// waits to send.
#[derive(PartialEq)]
pub(super) struct Tail {
    pub(super) queued: Option<String>,
    inbox: u64,
    actions: Option<MsgIx>,
    /// Bit 0 = `older`, bit 1 = `busy`, bits 2..=9 = newest-span status flags.
    flags: u16,
}

impl Tail {
    const OLDER: u16 = 1 << 0;
    const BUSY: u16 = 1 << 1;

    #[inline]
    const fn is_older(&self) -> bool { (self.flags & Self::OLDER) != 0 }

    #[inline]
    const fn is_busy(&self) -> bool { (self.flags & Self::BUSY) != 0 }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Global>() <= 40);
    assert!(std::mem::size_of::<Tail>() <= 40);
};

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
    fork_at: Option<usize>,
    pub(super) rows: Rc<Projection>,
    heights_generation: u64,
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
    fn top(&self) -> usize {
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

/// Transcript `t`'s rows: kept while what they read holds, projected only where it doesn't.
pub fn rows<S: TimelineHost>(s: &S, t: &Transcript) -> Rc<Projection> {
    let Some(version) = s.transcript_version(&t.session) else {
        return project_unversioned_cold(s, t);
    };
    let fold_user = s.fold_user_messages();
    let inp = Inputs::read(s, t);
    let sources = s.sources_enabled();
    let global = Global {
        extras: model::prompt_extras_generation(),
        revert: inp.revert.map(str::to_owned),
        scale: crate::scroller::device_scale().to_bits(),
        detail_flags: pack_detail_flags(inp.detail, &inp, fold_user, sources),
    };
    let tail = tail_of(s, t, &inp);
    // Only a reader at the end can start with the newest rows: one scrolled up needs the row it
    // stands on.
    let partial = s.ends().at_end(&t.session);
    let source_id = s.transcript_source_id();
    let lookup = (source_id, t.session.as_str());
    let fork_at = inp.fork_at();
    if let Some(rows) = SESSIONS.with_borrow_mut(|m| {
        m.get_mut(&lookup as &dyn SessionKey)
            .filter(|k| k.global == global && k.version == version && k.tail == tail && k.fork_at == fork_at)
            .map(|k| k.rows.clone())
    }) {
        s.record_cache_lookup(true);
        return rows;
    }
    s.record_cache_lookup(false);
    rebuild_projection_miss_cold(s, t, &inp, global, version, tail, partial, source_id)
}

#[cold]
#[inline(never)]
fn project_unversioned_cold<S: TimelineHost>(s: &S, t: &Transcript) -> Rc<Projection> {
    let inp = Inputs::read(s, t);
    let out = span::project(s, t, &inp, 0..inp.shown(), true);
    Rc::new(Projection::new(
        out.chunks,
        out.turns,
        None,
        t,
        inp.timeline_tiles(),
        None,
        s.more_above(&t.session),
        HeightsMeta {
            generation: next_heights_generation(),
            stable_rows: usize::MAX,
            stamp_settled_rows: usize::MAX,
        },
    ))
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn rebuild_projection_miss_cold<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    inp: &Inputs<'_>,
    global: Global,
    version: u64,
    tail: Tail,
    partial: bool,
    source_id: u64,
) -> Rc<Projection> {
    let lookup = (source_id, t.session.as_str());
    let kept = SESSIONS.with_borrow_mut(|m| {
        let k = m.remove(&lookup as &dyn SessionKey);
        if k.as_ref().is_some_and(Session::needs_fill) {
            sync_climbing_count(m);
        }
        k
    });
    let session = match kept {
        Some(k) if k.global == global => update(s, t, inp, k, version, tail)
            .unwrap_or_else(|g| first(s, t, inp, g, version, tail_of(s, t, inp), false)),
        Some(_) => first(s, t, inp, global, version, tail, false),
        None => first(s, t, inp, global, version, tail, partial),
    };
    let rows = session.rows.clone();
    super::lru::ensure_rest_hook();
    SESSIONS.with_borrow_mut(|m| {
        m.insert_or_evict(OwnedSessionKey(source_id, t.session.clone()), session);
        sync_climbing_count(m);
    });
    rows
}

const _: () = {
    assert!(crate::detail::Category::ALL.len() <= 7);
    assert!(std::mem::size_of::<crate::detail::Detail>() == 14);
};

fn pack_detail_flags(detail: crate::detail::Detail, inp: &Inputs, fold_user: bool, sources: bool) -> u32 {
    let mut bits = 0u32;
    for (i, act) in detail.0.iter().enumerate() {
        let p = match act.placement {
            crate::detail::Placement::Separate => 0u32,
            crate::detail::Placement::Grouped => 1u32,
            crate::detail::Placement::Hidden => 2u32,
        };
        bits |= (p | (u32::from(act.expanded) << 2)) << (i * 3);
    }
    bits | (u32::from(inp.turn_diffs()) << 21)
        | (u32::from(inp.full_codemode()) << 22)
        | (u32::from(inp.flatten_code_mode()) << 23)
        | (u32::from(inp.timeline_tiles()) << 24)
        | (u32::from(fold_user) << 25)
        | (u32::from(sources) << 26)
}

fn tail_of<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs) -> Tail {
    let sid = &t.session;
    let flags = u16::from(inp.older())
        | (u16::from(inp.busy()) << 1)
        | (u16::from(inp.stopped()) << 2)
        | (u16::from(inp.executing()) << 3)
        | (u16::from(inp.turn_busy()) << 4)
        | (u16::from(!inp.pending.is_empty()) << 5)
        | (u16::from(s.working_label_for(sid).is_some()) << 6)
        | (u16::from(s.session_waiting(sid).is_some()) << 7)
        | (u16::from(inp.hint_footer.is_some()) << 8);
    Tail { queued: inp.queued.map(str::to_owned), inbox: inbox_hash(s, t, inp.shown()), actions: inp.actions, flags }
}

/// A session's projection afresh: its newest span, then older ones, all of them, or (`partial`)
/// until [`FIRST`] messages show, [`poll`] projecting the rest on the next frame.
#[allow(clippy::too_many_arguments)]
fn first<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, global: Global, version: u64, tail: Tail, partial: bool) -> Session {
    let messages = &t.messages[..inp.shown()];
    let start = newest_start(t, inp.shown(), 0, inp.hint_footer);
    let newest = (start..inp.shown(), span::project(s, t, inp, start..inp.shown(), true));
    let mut spans = Vec::new();
    let mut top = start;
    while top > 0 && (!partial || inp.shown() - top < FIRST) {
        let range = older(messages, top, if partial { FIRST } else { SPAN });
        top = range.start;
        spans.push(project_kept(s, t, inp, range));
    }
    spans.reverse();
    stamp_all(t, inp, &mut spans);
    let top = messages.get(top).map(|m| m.id().to_owned());
    let mut newest_shapes = Vec::new();
    refresh_shapes(t, inp, start..inp.shown(), 0, &mut newest_shapes);
    assemble(t, inp, Session { global, version, tail, spans, newest, newest_shapes, top, fork_at: inp.fork_at(), rows: Rc::default(), heights_generation: next_heights_generation(), fill: Fill::Idle })
}

/// The transcript or the newest span's inputs changed: the spans above whose messages didn't
/// change keep their rows, the newest projects again, and new prompts start spans of their own.
/// A page landing above moves the spans down; messages gone or replaced under them (`Err`)
/// project the transcript afresh.
fn update<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, mut k: Session, version: u64, tail: Tail) -> Result<Session, Global> {
    let messages = &t.messages[..inp.shown()];
    let mut dirty = usize::MAX;
    let mut moved_rows = false;
    let mut structure_dirty = false;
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
        if k.fork_at.map(|f| f + by) != inp.fork_at() { return Err(k.global); }
        k.fork_at = inp.fork_at();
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
                let mut page = project_stamped(s, t, inp, 0..end);
                page.append(&mut k.spans);
                k.spans = page;
            }
        }
        if k.spans.iter().any(|sp| sp.range.end > messages.len() || !span::boundary(messages, sp.range.end) || (sp.range.start > 0 && !span::boundary(messages, sp.range.start))) {
            return Err(k.global);
        }
        // A streamed reply's writes say where they changed messages (`transcript_changed_from`):
        // the spans that read only messages above that keep their stamps, so a word streaming
        // into a long transcript compares its own span, not every message above it.
        let from = if by > 0 { 0 } else { s.transcript_changed_from(&t.session, k.version).unwrap_or(0) };
        dirty = from;
        for sp in &mut k.spans {
            if let Some(stamp) = span_stamp(t, inp, &sp.range, from)
                && sp.stamp != stamp
            {
                k.heights_generation = next_heights_generation();
                sp.out = span::project(s, t, inp, sp.range.clone(), false);
                sp.stamp = stamp;
                structure_dirty = true;
            }
        }
        let next_top = messages.get(k.top()).map(Message::id);
        super::lru::sync_opt_str(&mut k.top, next_top);
    }
    // Whether older messages remain above is the transcript's first span's to read (its first
    // row starts the session, or stands under what is still to land): it projects again when
    // that changes, whether or not a message did.
    if k.tail.is_older() != tail.is_older() && let Some(sp) = k.spans.first_mut().filter(|sp| sp.range.start == 0) {
        sp.out = span::project(s, t, inp, sp.range.clone(), false);
        stamp_all(t, inp, &mut k.spans[..1]);
        structure_dirty = true;
    }
    if k.fork_at != inp.fork_at() { return Err(k.global); }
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
            added.push(project_kept(s, t, inp, from..end));
            from = end;
        }
        stamp_all(t, inp, &mut added);
        k.spans.extend(added);
        structure_dirty = true;
    }
    let range = start..inp.shown();
    let shifted = moved_rows || k.newest.0.start != start;
    // A host without an edit range conservatively reports 0. Historical content edits must
    // invalidate even when they preserve every row key and structural message stamp.
    if shifted || dirty <= k.newest.0.start || inp.shown() < k.newest.0.end
        || k.tail.is_older() != tail.is_older() || k.tail.is_busy() != tail.is_busy()
        || (!tail.is_busy() && (k.version != version || k.tail != tail))
    {
        k.heights_generation = next_heights_generation();
    }
    if shifted { k.newest_shapes.clear(); }
    let changed = refresh_shapes(t, inp, range.clone(), if shifted { 0 } else { dirty }, &mut k.newest_shapes);
    // A streamed word changes what its row draws, not which rows the turn projects. Reuse
    // the rows as well as their keys; each mounted row still reads the current transcript.
    if shifted || changed || k.tail != tail {
        k.newest = (range, span::project(s, t, inp, start..inp.shown(), true));
        structure_dirty = true;
    }
    k.version = version;
    k.tail = tail;
    if k.spans.is_empty() {
        super::lru::sync_opt_str(&mut k.top, messages.get(start).map(Message::id));
    }
    let older = inp.older() || k.top() > 0;
    if !structure_dirty && k.rows.heights_generation == k.heights_generation && k.rows.older == older {
        return Ok(k);
    }
    Ok(assemble(t, inp, k))
}

/// Projects one more span above a partial projection; with the climb at the transcript's top,
/// lands them all at once (each landing costs the timeline's list a pass over all its keys).
/// Returns the session and whether the spans landed.
fn fill<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, mut k: Session) -> (Session, bool) {
    let messages = &t.messages[..inp.shown()];
    let (mut top, mut climbed) = match std::mem::take(&mut k.fill) {
        Fill::Climbing { top, spans } if top <= k.top() => (top, spans),
        _ => (k.top(), Vec::new()),
    };
    if top > 0 {
        let range = older(messages, top, SPAN);
        top = range.start;
        climbed.extend(project_stamped(s, t, inp, range));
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
    let messages = &t.messages[..shown];
    let mut cursor = hint.map_or(shown, |i| i.get().saturating_add(1)).min(shown);
    let min = from.saturating_add(1);
    while cursor > min {
        let Some(c) = t.prev_user_at_or_before(cursor - 1).filter(|&c| c > from) else {
            break;
        };
        // Only the first prompt of a consecutive run can satisfy `span::boundary`.
        let mut first = c;
        while first > from && matches!(messages[first - 1], Message::User { .. }) {
            first -= 1;
        }
        if first == from {
            break;
        }
        if span::boundary(messages, first) {
            return first;
        }
        cursor = first;
    }
    from
}

/// The span just above message `top`: from the latest prompt a span can start at, at or above
/// `size` messages up, else from the transcript's start.
fn older(messages: &[Message], top: usize, size: usize) -> Range<usize> {
    (1..=top.saturating_sub(size)).rev().find(|&c| span::boundary(messages, c)).unwrap_or(0)..top
}

fn project_kept<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, range: Range<usize>) -> Kept {
    Kept { stamp: 0, out: span::project(s, t, inp, range.clone(), false), range }
}

fn project_stamped<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, range: Range<usize>) -> Vec<Kept> {
    let mut spans = vec![project_kept(s, t, inp, range)];
    stamp_all(t, inp, &mut spans);
    spans
}

fn stamp_all(t: &Transcript, inp: &Inputs, spans: &mut [Kept]) {
    for sp in spans {
        if let Some(stamp) = span_stamp(t, inp, &sp.range, 0) { sp.stamp = stamp; }
    }
}

fn hasher() -> impl Hasher { std::hash::BuildHasherDefault::<rustc_hash::FxHasher>::default().build_hasher() }

/// One span's stamp: everything about its messages its rows show, the prompts that start the
/// next span, and the run under way where it starts. Returns `None` when `end <= from`.
fn span_stamp(t: &Transcript, inp: &Inputs, r: &Range<usize>, from: usize) -> Option<u64> {
    let messages = &t.messages[..inp.shown()];
    let end = if r.end < messages.len() { super::delivery::end(0..0, &[], messages, r.end, &inp.detail) } else { r.end };
    if end <= from { return None; }
    let mut h = hasher();
    (span::run_at(t, r.start, inp.fork_at()), (r.start == 0).then_some(inp.older())).hash(&mut h);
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
                    if let Some(live) = text.as_live_str() {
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
                        // Compressed settled prose is immutable; hash cached `(len, content_hash)` in O(1).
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

fn inbox_hash<S: TimelineHost>(s: &S, t: &Transcript, shown: usize) -> u64 {
    let mut h = hasher();
    if let Some(i) = s.inbox_for(&t.session) {
        for item in &i.items {
            (&item.id, &item.text, std::mem::discriminant(&item.delivery), item.files.len()).hash(&mut h);
        }
        i.compaction.hash(&mut h);
        for n in i.waiting_notices().filter(|n| !super::echoes_user_shell_in(t, shown, n)) {
            (&n.id, matches!(n.kind, NoticeKind::Job { .. })).hash(&mut h);
        }
    }
    h.finish()
}

pub(super) fn rest_trim_for(keep_sessions: Option<&[&str]>) -> Option<Vec<(u64, String)>> {
    SESSIONS.with(|c| c.try_borrow_mut().ok().map(|mut m| {
        match keep_sessions { Some([]) => m.trim_to(0), Some(ids) => m.retain_and_shrink(|k, _| ids.contains(&k.1.as_str())), None => m.trim_to(REST_KEPT) }
        sync_climbing_count(&m);
        m.keys().map(|k| (k.0, k.1.clone())).collect()
    }))
}
pub(super) fn forget_sessions(ids: &[String]) {
    SESSIONS.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.retain_and_shrink(|k, _| !ids.iter().any(|id| id == &k.1));
            sync_climbing_count(&m);
        }
    });
}
pub(super) fn cache_bytes(seen_rc: &mut std::collections::HashSet<usize>) -> usize {
    SESSIONS.with(|c| c.try_borrow().map_or(0, |m| m.table_bytes().saturating_add(m.iter().fold(0, |a, (k, s)| a.saturating_add(k.1.capacity()).saturating_add(super::tls::session_bytes(s, seen_rc))))))
}

/// Where the timeline's region learns a partial projection was filled in: an input of the
/// region that moves when it is.
pub fn wanted() -> u64 { WANTED.get() }

/// True while any cached session has partial older spans left to climb (`CLIMBING_COUNT > 0`).
#[inline]
pub fn is_climbing() -> bool { CLIMBING_COUNT.get() > 0 }

/// Has the open session's partial projection project the rest, and asks for the next frame,
/// whose build of the timeline shows it ([`wanted`]).
pub fn poll<S: TimelineHost>(s: &S, tx: &mut rune::Tx) -> bool {
    if CLIMBING_COUNT.get() == 0 {
        return false;
    }
    let Some(id) = s.active_session_id() else { return false };
    let source_id = s.transcript_source_id();
    let lookup = (source_id, id);
    let version = s.transcript_version(id);
    // A transcript that changed since its timeline last built projects in its next build.
    if !SESSIONS.with_borrow(|m| m.get(&lookup as &dyn SessionKey).is_some_and(|k| k.top() > 0 && Some(k.version) == version)) {
        return false;
    }
    let filled = s.with_transcript(id, |t| {
        let Some(k) = SESSIONS.with_borrow_mut(|m| {
            let k = m.remove(&lookup as &dyn SessionKey);
            sync_climbing_count(m);
            k
        }) else {
            return false;
        };
        let inp = Inputs::read(s, t);
        let (k, landed) = fill(s, t, &inp, k);
        SESSIONS.with_borrow_mut(|m| {
            m.insert_or_evict(OwnedSessionKey(source_id, id.to_owned()), k);
            sync_climbing_count(m);
        });
        landed
    });
    // Climbing: the next frame projects the next span; nothing shows changed yet.
    tx.wake_after(std::time::Duration::ZERO);
    if filled != Some(true) { return false; }
    WANTED.set(WANTED.get() + 1);
    true
}
