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

use super::lru::{OwnedSessionKey, SessionKey, SessionLru};
use super::span::{self, Inputs, MsgIx, SpanOut};
use super::{RowSpec, dividers, rhythm};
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
}

impl Projection {
    /// `same`: the rows' keys are the previous projection's (`generation`), in the same order.
    /// `older`: messages are still to land above the first row.
    #[allow(clippy::too_many_arguments)]
    fn new(
        spans: Vec<Rc<[RowSpec]>>, turns: Vec<TurnMeta>, prev: Option<&Projection>,
        t: &Transcript, tiles: bool, same: Option<u64>, older: bool, heights: (u64, usize),
    ) -> Projection {
        let mut starts = Vec::with_capacity(spans.len());
        let mut len = 0;
        for s in &spans { starts.push(len); len += s.len(); }
        let generation = same.unwrap_or_else(|| { let g = GENERATION.get() + 1; GENERATION.set(g); g });
        let mut p = Projection { spans, starts, len, seams: Vec::new(), turns, older, generation, heights_generation: heights.0, stable_rows: heights.1 };
        p.seams = p.space_seams(t, tiles, prev);
        // The first row with messages still to land above takes no room over it: the row that
        // lands above it brings the room between them (`rhythm::space_at`), so the first row is
        // the same row before and after (official `packages/app/AGENTS.md`, "Rows that load
        // above the reader"). The session's first row keeps the room it starts the timeline with.
        if older && let Some(mut first) = p.get(0).cloned() {
            match &mut first.content {
                super::RowContent::Gap { height, divider } => { *height = 0.0; *divider = None; }
                c => { if let Some(top) = rhythm::top_of(c) { *top = 0.0; } dividers::wait(c); }
            }
            let first = Rc::new(first);
            match p.seams.first_mut().filter(|(at, _)| *at == 0) {
                Some(seam) => seam.1 = first,
                None => p.seams.insert(0, (0, first)),
            }
        }
        p
    }

    pub fn len(&self) -> usize { self.len }
    pub fn is_empty(&self) -> bool { self.len == 0 }
    pub fn iter(&self) -> impl Iterator<Item = &RowSpec> { (0..self.len).filter_map(|i| self.get(i)) }

    pub fn get(&self, i: usize) -> Option<&RowSpec> {
        self.seams.binary_search_by_key(&i, |(at, _)| *at).ok().map(|k| &*self.seams[k].1).or_else(|| self.base(i))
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

    /// Where two chunks meet, each chunk spaced its rows among themselves: the last row of the one
    /// above and the first of the one below learn what's beside them (`dividers`, `rhythm`).
    /// Unchanged `Rc::ptr_eq` chunk pairs reuse their previously computed seam rows directly.
    fn space_seams(&self, t: &Transcript, tiles: bool, prev: Option<&Projection>) -> Vec<(usize, Rc<RowSpec>)> {
        let mut out: Vec<(usize, Rc<RowSpec>)> = Vec::new();
        for (k, &seam) in self.starts.iter().enumerate().skip(1).filter(|&(_, &s)| s > 0 && s < self.len) {
            let tail = if matches!(self.base(seam).map(|r| &r.content), Some(super::RowContent::Gap { .. })) { 2 } else { 1 };
            let end_idx = (seam + tail).min(self.len);
            while out.last().is_some_and(|(i, _)| *i >= seam - 1) { out.pop(); }
            if seam >= 3
                && self.spans[k - 1].len() >= 3
                && self.spans[k].len() >= tail + 2
                && let Some(prev) = prev
                && let Ok(pk) = prev.starts.binary_search(&seam)
                && pk >= 1
                && Rc::ptr_eq(&self.spans[k - 1], &prev.spans[pk - 1])
                && Rc::ptr_eq(&self.spans[k], &prev.spans[pk])
                && let Ok(i0) = prev.seams.binary_search_by_key(&(seam - 1), |(at, _)| *at)
                && prev.seams.get(i0..i0 + 1 + (end_idx - seam)).is_some_and(|s| s.iter().enumerate().all(|(d, (at, _))| *at == seam - 1 + d))
            {
                out.extend_from_slice(&prev.seams[i0..i0 + 1 + (end_idx - seam)]);
                continue;
            }
            let (from, to) = (seam.saturating_sub(3), (seam + 4).min(self.len));
            let mut window: Vec<RowSpec> = (from..to).filter_map(|i| self.base(i).cloned()).collect();
            let at = seam - 1 - from..end_idx - from;
            dividers::stack_at(t, &mut window, at.clone());
            rhythm::space_at(t, tiles, &mut window, at.clone());
            out.extend(at.map(|j| (from + j, Rc::new(window[j].clone()))));
        }
        out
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
    /// Bit 0 = `older`, bit 1 = `busy`, bits 2..=8 = newest-span status flags.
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
}

/// The sessions whose projections are kept hot, and the subset preserved across unhinted idle rest.
const KEPT: usize = 8;
const REST_KEPT: usize = 4;

thread_local! {
    static SESSIONS: RefCell<SessionLru<OwnedSessionKey, Session, KEPT>> = RefCell::new(SessionLru::new());
    /// Each projection's number; 0 is the empty one.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Each settled-prefix revision; 0 is the empty default.
    static HEIGHTS_GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Moves when a partial projection was filled in, so the timeline's region builds again.
    static WANTED: Cell<u64> = const { Cell::new(0) };
}

/// Transcript `t`'s rows: kept while what they read holds, projected only where it doesn't.
pub fn rows<S: TimelineHost>(s: &S, t: &Transcript) -> Rc<Projection> {
    let Some(version) = s.transcript_version(&t.session) else {
        return project_unversioned_cold(s, t);
    };
    let fold_user = s.fold_user_messages();
    let inp = Inputs::read(s, t);
    let sources = s.knobs().get(&crate::knobs::SOURCES_ENABLED) > 0.5;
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
    if let Some(rows) = SESSIONS.with_borrow_mut(|m| {
        m.get_mut(&lookup as &dyn SessionKey)
            .filter(|k| k.global == global && k.version == version && k.tail == tail)
            .map(|k| k.rows.clone())
    }) {
        return rows;
    }
    rebuild_projection_miss_cold(s, t, &inp, global, version, tail, partial, source_id)
}

#[cold]
#[inline(never)]
fn project_unversioned_cold<S: TimelineHost>(s: &S, t: &Transcript) -> Rc<Projection> {
    let inp = Inputs::read(s, t);
    let out = span::project(s, t, &inp, 0..inp.shown, true);
    Rc::new(Projection::new(
        out.chunks,
        out.turns,
        None,
        t,
        inp.timeline_tiles(),
        None,
        s.more_above(&t.session),
        (next_heights_generation(), usize::MAX),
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
    let kept = SESSIONS.with_borrow_mut(|m| m.remove(&lookup as &dyn SessionKey));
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
        | (u16::from(s.subagents_awaited(sid) > 0) << 8);
    Tail { queued: inp.queued.map(str::to_owned), inbox: inbox_hash(s, t, inp.shown), actions: inp.actions, flags }
}

/// A session's projection afresh: its newest span, then older ones, all of them, or (`partial`)
/// until [`FIRST`] messages show, [`poll`] projecting the rest on the next frame.
#[allow(clippy::too_many_arguments)]
fn first<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, global: Global, version: u64, tail: Tail, partial: bool) -> Session {
    let messages = &t.messages[..inp.shown];
    let start = newest_start(messages, 0);
    let newest = (start..inp.shown, span::project(s, t, inp, start..inp.shown, true));
    let mut spans = Vec::new();
    let mut top = start;
    while top > 0 && (!partial || inp.shown - top < FIRST) {
        let range = older(messages, top, if partial { FIRST } else { SPAN });
        top = range.start;
        spans.push(project_kept(s, t, inp, range));
    }
    spans.reverse();
    stamp_all(t, inp, &mut spans);
    let top = messages.get(top).map(|m| m.id().to_owned());
    let mut newest_shapes = Vec::new();
    refresh_shapes(t, inp, start..inp.shown, 0, &mut newest_shapes);
    assemble(t, inp, Session { global, version, tail, spans, newest, newest_shapes, top, rows: Rc::default(), heights_generation: next_heights_generation(), fill: Fill::Idle })
}

/// The transcript or the newest span's inputs changed: the spans above whose messages didn't
/// change keep their rows, the newest projects again, and new prompts start spans of their own.
/// A page landing above moves the spans down; messages gone or replaced under them (`Err`)
/// project the transcript afresh.
fn update<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, mut k: Session, version: u64, tail: Tail) -> Result<Session, Global> {
    let messages = &t.messages[..inp.shown];
    let mut dirty = usize::MAX;
    let mut moved_rows = false;
    let mut structure_dirty = false;
    if k.version != version {
        // Messages that landed above the projected ones (an older page) move them down.
        let top = k.top();
        let moved = match &k.top {
            Some(id) => (top..messages.len()).find(|&i| messages[i].id() == id).map(|i| i - top),
            None => Some(0),
        };
        let Some(by) = moved else { return Err(k.global) };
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
        if !k.spans.is_empty() {
            let mut user_shells = super::UserShells::new(messages);
            for sp in &mut k.spans {
                if let Some(stamp) = span_stamp(messages, inp, &sp.range, from, &mut user_shells)
                    && sp.stamp != stamp
                {
                    k.heights_generation = next_heights_generation();
                    sp.out = span::project(s, t, inp, sp.range.clone(), false);
                    sp.stamp = stamp;
                    structure_dirty = true;
                }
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
    // The newest span starts where the spans above end, and splits at each prompt since.
    let mut from = k.spans.last().map_or(k.newest.0.start, |sp| sp.range.end);
    if from > messages.len() || (from > 0 && !span::boundary(messages, from)) {
        return Err(k.global);
    }
    let start = newest_start(messages, from);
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
    let range = start..inp.shown;
    let shifted = moved_rows || k.newest.0.start != start;
    // A host without an edit range conservatively reports 0. Historical content edits must
    // invalidate even when they preserve every row key and structural message stamp.
    if shifted || dirty <= k.newest.0.start || inp.shown < k.newest.0.end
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
        k.newest = (range, span::project(s, t, inp, start..inp.shown, true));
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

/// Row `r` of messages that moved down `by`: the same row, at the messages' new places.
pub(super) fn shifted(r: &RowSpec, by: usize) -> RowSpec {
    use super::RowContent::*;
    let mut r = r.clone();
    let by32 = u32::try_from(by).unwrap_or(u32::MAX);
    match &mut r.content {
        User { message, .. } | Error { message, .. } | TurnText { message, .. } => *message += by,
        Compaction { message, .. } => *message = message.saturating_add(by32),
        TurnTail { reply, anchor, .. } | TurnFooter { reply, anchor, .. } => {
            if let Some(r) = reply { *r = r.saturating_add(by32); }
            *anchor = anchor.saturating_add(by32);
        }
        Notice { message, alongside, from, .. } => {
            *message = message.saturating_add(by32);
            if let Some(j) = alongside { *j = j.saturating_add(by32); }
            if let Some(j) = from { *j = j.saturating_add(by32); }
        }
        Turn { start, end, .. } => { *start += by; *end += by; }
        ToolImages { start, end, .. } => { *start = start.saturating_add(by32); *end = end.saturating_add(by32); }
        TurnDiff { detail, .. } => detail.idle = detail.idle.saturating_add(by32),
        Gap { .. } | Pending { .. } | PendingFooter | PendingNotice(..) | CompactionQueued(_) | TurnDivider(_) | UserImages { .. } => {}
    }
    r
}

/// Projects one more span above a partial projection; with the climb at the transcript's top,
/// lands them all at once (each landing costs the timeline's list a pass over all its keys).
/// Returns the session and whether the spans landed.
fn fill<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, mut k: Session) -> (Session, bool) {
    let messages = &t.messages[..inp.shown];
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

/// Compares row keys across two chunked lists, skipping `Rc::ptr_eq` aligned chunks in `O(1)`.
fn same_keys(old: &[Rc<[RowSpec]>], old_len: usize, next: &[Rc<[RowSpec]>], next_len: usize) -> bool {
    if old_len != next_len { return false; }
    let (mut ia, mut oa, mut ib, mut ob) = (0, 0, 0, 0);
    while ia < old.len() && ib < next.len() {
        let (a, b) = (&old[ia], &next[ib]);
        if oa == 0 && ob == 0 && a.len() == b.len() && Rc::ptr_eq(a, b) { ia += 1; ib += 1; continue; }
        let n = (a.len() - oa).min(b.len() - ob);
        if (0..n).any(|j| a[oa + j].key != b[ob + j].key) { return false; }
        oa += n;
        ob += n;
        if oa == a.len() { ia += 1; oa = 0; }
        if ob == b.len() { ib += 1; ob = 0; }
    }
    ia == old.len() && ib == next.len()
}

/// The session's rows from its spans. While a reply streams only its newest span projects again,
/// sharing frozen `turn_cache` `Rc<[RowSpec]>` chunks directly; when keys stay identical, the
/// projection keeps its generation so `virtual_rows` skips key re-collection.
fn assemble(t: &Transcript, inp: &Inputs, mut k: Session) -> Session {
    let chunk_cap = k.spans.iter().map(|sp| sp.out.chunks.len()).sum::<usize>() + k.newest.1.chunks.len();
    let turn_cap = k.spans.iter().map(|sp| sp.out.turns.len()).sum::<usize>() + k.newest.1.turns.len();
    let mut spans = Vec::with_capacity(chunk_cap);
    let mut turns = Vec::with_capacity(turn_cap);
    for sp in &k.spans {
        spans.extend(sp.out.chunks.iter().cloned());
        turns.extend_from_slice(&sp.out.turns);
    }
    spans.extend(k.newest.1.chunks.iter().cloned());
    turns.extend_from_slice(&k.newest.1.turns);
    let older = inp.older() || k.top() > 0;
    let old = &k.rows.spans;
    if k.rows.heights_generation == k.heights_generation
        && k.rows.older == older
        && k.rows.turns == turns
        && old.len() == spans.len()
        && old.iter().zip(&spans).all(|(a, b)| Rc::ptr_eq(a, b))
    {
        return k;
    }
    let new_len: usize = spans.iter().map(|c| c.len()).sum();
    let same = same_keys(old, k.rows.len, &spans, new_len).then_some(k.rows.generation);
    let prev = Some(&*k.rows);
    let stable_rows = if k.tail.is_busy() {
        k.spans.iter().flat_map(|sp| &sp.out.chunks).map(|c| c.len()).sum::<usize>().saturating_sub(1)
    } else {
        new_len
    };
    k.rows = Rc::new(Projection::new(spans, turns, prev, t, inp.timeline_tiles(), same, older, (k.heights_generation, stable_rows)));
    k
}

fn next_heights_generation() -> u64 { let n = HEIGHTS_GENERATION.get().wrapping_add(1); HEIGHTS_GENERATION.set(n); n }

/// Where the newest span starts: the last prompt after `from` a span can start at, else `from`.
fn newest_start(messages: &[Message], from: usize) -> usize {
    (from + 1..messages.len()).rev().find(|&c| span::boundary(messages, c)).unwrap_or(from)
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
    let messages = &t.messages[..inp.shown];
    let mut user_shells = super::UserShells::new(messages);
    for sp in spans {
        if let Some(stamp) = span_stamp(messages, inp, &sp.range, 0, &mut user_shells) { sp.stamp = stamp; }
    }
}

fn hasher() -> impl Hasher { std::hash::BuildHasherDefault::<rustc_hash::FxHasher>::default().build_hasher() }

/// One span's stamp: everything about its messages its rows show, the prompts that start the
/// next span, and the run under way where it starts. Returns `None` when `end <= from`.
fn span_stamp(messages: &[Message], inp: &Inputs, r: &Range<usize>, from: usize, user_shells: &mut super::UserShells<'_>) -> Option<u64> {
    let end = if r.end < messages.len() { super::delivery::end(0..0, &[], messages, r.end, &inp.detail) } else { r.end };
    if end <= from { return None; }
    let mut h = hasher();
    (span::run_at(messages, r.start), (r.start == 0).then_some(inp.older())).hash(&mut h);
    for m in &messages[r.start..end.min(messages.len())] {
        shape(m, &inp.detail, inp.full_codemode(), inp.flatten_code_mode(), user_shells).hash(&mut h);
    }
    Some(h.finish())
}

fn refresh_shapes(t: &Transcript, inp: &Inputs, range: Range<usize>, from: usize, kept: &mut Vec<u64>) -> bool {
    let old_len = kept.len();
    let mut changed = old_len != range.len();
    kept.resize(range.len(), 0);
    let from = from.max(range.start).min(range.start + old_len).min(range.end);
    let mut user_shells = super::UserShells::new(&t.messages[..inp.shown]);
    for i in from..range.end {
        let value = shape(&t.messages[i], &inp.detail, inp.full_codemode(), inp.flatten_code_mode(), &mut user_shells);
        let slot = &mut kept[i - range.start];
        changed |= *slot != value;
        *slot = value;
    }
    changed
}

/// What a row shows of message `m`, hashed: its kind and id, what makes its parts show or not
/// and how they fold, and nothing of what the row draws from it as it builds.
fn shape(m: &Message, detail: &crate::detail::Detail, script_diffs: bool, flatten_cm: bool, user_shells: &mut super::UserShells<'_>) -> u64 {
    let execute_block = script_diffs && !flatten_cm;
    let mut h = hasher();
    let step = |h: &mut _, a: &model::Assistant| {
        (&a.id, a.completed.is_some(), a.has_error(), a.retry().is_some(), a.failure().map(|f| super::interrupted(&f.kind)), a.changed(), a.parts.len()).hash(h);
        a.text_phases().hash(h);
        crate::sources_chip::hash_assistant_sources(a, h);
        for p in &a.parts {
            match p {
                Part::Text { text } => {
                    // `footer_top(Some(text), sources)` depends only on `ends_with_code` and
                    // `prose_bottom_trim`, so hashing each once replaces five line scans with one.
                    (
                        0u8,
                        text.trim().is_empty(),
                        rhythm::prose_top_inset(text).to_bits(),
                        rhythm::prose_bottom_trim(text).to_bits(),
                        super::parts::ends_with_code(text),
                    ).hash(h);
                    if text.contains("://") {
                        for tok in text.split_whitespace().filter(|w| w.contains("://")) {
                            tok.hash(h);
                        }
                    }
                }
                Part::Reasoning { text, started, completed } => (1u8, text.trim().is_empty(), started, completed).hash(h),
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
            (3u8, &n.id, std::mem::discriminant(&n.kind), user_shells.echoes(n), crate::detail::notice_placement(n, detail), crate::turn_errors::is_divider(n)).hash(&mut h);
            match &n.kind {
                NoticeKind::Finished(f) => (&f.agent, f.subagent, std::mem::discriminant(&f.outcome), &f.shell, &f.child).hash(&mut h),
                NoticeKind::Job { id, script, required, .. } => (id, script.map(|s| std::mem::discriminant(&s)), required).hash(&mut h),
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
        let mut user_shells = super::UserShells::new(&t.messages[..shown]);
        for n in i.waiting_notices().filter(|n| !user_shells.echoes(n)) {
            (&n.id, matches!(n.kind, NoticeKind::Job { .. })).hash(&mut h);
        }
    }
    h.finish()
}

pub(super) fn rest_trim_for(keep_sessions: Option<&[&str]>) -> Option<Vec<(u64, String)>> {
    SESSIONS.with(|c| c.try_borrow_mut().ok().map(|mut m| {
        match keep_sessions { Some([]) => m.trim_to(0), Some(ids) => m.retain_and_shrink(|k, _| ids.contains(&k.1.as_str())), None => m.trim_to(REST_KEPT) }
        m.keys().map(|k| (k.0, k.1.clone())).collect()
    }))
}
pub(super) fn forget_sessions(ids: &[String]) {
    SESSIONS.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.retain_and_shrink(|k, _| !ids.iter().any(|id| id == &k.1));
        }
    });
}
pub(super) fn cache_bytes(seen_rc: &mut std::collections::HashSet<usize>) -> usize {
    SESSIONS.with(|c| c.try_borrow().map_or(0, |m| m.table_bytes().saturating_add(m.iter().fold(0, |a, (k, s)| a.saturating_add(k.1.capacity()).saturating_add(super::tls::session_bytes(s, seen_rc))))))
}

/// Where the timeline's region learns a partial projection was filled in: an input of the
/// region that moves when it is.
pub fn wanted() -> u64 { WANTED.get() }

/// Has the open session's partial projection project the rest, and asks for the next frame,
/// whose build of the timeline shows it ([`wanted`]).
pub fn poll<S: TimelineHost>(s: &S, tx: &mut rune::Tx) -> bool {
    let Some(id) = s.active_session_id() else { return false };
    let source_id = s.transcript_source_id();
    let lookup = (source_id, id);
    let version = s.transcript_version(id);
    // A transcript that changed since its timeline last built projects in its next build.
    if !SESSIONS.with_borrow(|m| m.get(&lookup as &dyn SessionKey).is_some_and(|k| k.top() > 0 && Some(k.version) == version)) {
        return false;
    }
    let filled = s.with_transcript(id, |t| {
        let Some(k) = SESSIONS.with_borrow_mut(|m| m.remove(&lookup as &dyn SessionKey)) else { return false };
        let inp = Inputs::read(s, t);
        let (k, landed) = fill(s, t, &inp, k);
        SESSIONS.with_borrow_mut(|m| { m.insert_or_evict(OwnedSessionKey(source_id, id.to_owned()), k); });
        landed
    });
    // Climbing: the next frame projects the next span; nothing shows changed yet.
    tx.wake_after(std::time::Duration::ZERO);
    if filled != Some(true) { return false; }
    WANTED.set(WANTED.get() + 1);
    true
}
