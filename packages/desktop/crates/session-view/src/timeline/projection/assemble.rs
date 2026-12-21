//! Projection assembly, inter-chunk seam spacing, row shifting, and active-turn prefix bounds.

use std::rc::Rc;

use opencode_kit::model::{self, Message, Transcript};

use super::super::span::{self, Inputs};
use super::super::{RowContent, RowSpec, TurnMeta, TurnRowKind, dividers, rhythm};
use super::host::GlobalRef;
use super::{FIRST, FIRST_MAX, FIRST_ROWS, GENERATION, Projection, SPAN, Session};

/// Additional message count to project above `top` during [`super::first`], or `None` once the
/// partial Frame-0 budget is met (at least [`FIRST`] messages and [`FIRST_ROWS`] rows, capped at
/// [`FIRST_MAX`]).
#[inline]
pub(super) fn next_first_step(partial: bool, have: usize, rows: usize) -> Option<usize> {
    if !partial {
        return Some(SPAN);
    }
    if have < FIRST {
        return Some(FIRST - have);
    }
    (rows < FIRST_ROWS && have < FIRST_MAX).then(|| FIRST.min(FIRST_MAX - have))
}

/// Latest span boundary in `(from, cursor)`, jumping between `Message::User` entries via
/// `Transcript`'s user index instead of scanning intermediate messages, else `from`.
pub(super) fn prev_boundary(t: &Transcript, messages: &[Message], from: usize, mut cursor: usize) -> usize {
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

/// Whether cached partial session `k` still matches the current visible slice and global
/// projection inputs before [`super::fill`] projects another older span.
pub(super) fn can_fill(k: &Session, t: &Transcript, inp: &Inputs<'_>, global: &GlobalRef<'_>) -> bool {
    let shown = inp.shown();
    let top = k.top();
    k.global.matches(global)
        && k.fork_at == inp.fork_at()
        && shown <= t.messages.len()
        && k.newest.0.end == shown
        && top > 0
        && top < shown
        && span::boundary(&t.messages[..shown], top)
}

/// Revision and prefix-stability bounds attached to a newly built [`Projection`].
#[derive(Clone, Copy)]
pub(super) struct HeightsMeta {
    pub(super) generation: u64,
    pub(super) stable_rows: usize,
    pub(super) stamp_settled_rows: usize,
}

impl Projection {
    /// `same`: the rows' keys are the previous projection's (`generation`), in the same order.
    /// `older`: messages are still to land above the first row.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        spans: Vec<Rc<[RowSpec]>>,
        turns: Vec<TurnMeta>,
        prev: Option<&Projection>,
        t: &Transcript,
        tiles: bool,
        same: Option<u64>,
        older: bool,
        heights: HeightsMeta,
    ) -> Projection {
        let mut starts = Vec::with_capacity(spans.len());
        let mut len = 0;
        for s in &spans {
            starts.push(len);
            len += s.len();
        }
        let generation = same.unwrap_or_else(|| {
            let g = GENERATION.get() + 1;
            GENERATION.set(g);
            g
        });
        let mut p = Projection {
            spans,
            starts,
            len,
            seams: Vec::new(),
            turns,
            older,
            partial: false,
            generation,
            heights_generation: heights.generation,
            stable_rows: heights.stable_rows,
            stamp_settled_rows: heights.stamp_settled_rows,
        };
        p.seams = p.space_seams(t, tiles, prev);
        // The first row with messages still to land above takes no room over it: the row that
        // lands above it brings the room between them (`rhythm::space_at`), so the first row is
        // the same row before and after (official `packages/app/AGENTS.md`, "Rows that load
        // above the reader"). The session's first row keeps the room it starts the timeline with.
        if older && let Some(mut first) = p.get(0).cloned() {
            let leading_gap = matches!(first.content, RowContent::Gap { .. });
            match &mut first.content {
                RowContent::Gap { height, divider } => {
                    *height = 0.0;
                    *divider = None;
                }
                c => {
                    if let Some(top) = rhythm::top_of(c) {
                        *top = 0.0;
                    }
                    dividers::wait(c);
                }
            }
            let first = Rc::new(first);
            match p.seams.first_mut().filter(|(at, _)| *at == 0) {
                Some(seam) => seam.1 = first,
                None => p.seams.insert(0, (0, first)),
            }
            // When `insert_gaps` placed a leading `Gap` ahead of row 1 (a divider/compaction with
            // `has_above = true`), mark row 1 `Over::Waiting` until older rows actually land above it.
            if leading_gap && let Some(mut second) = p.get(1).cloned() && dividers::wait(&mut second.content) {
                let second = Rc::new(second);
                match p.seams.binary_search_by_key(&1, |(at, _)| *at) {
                    Ok(idx) => p.seams[idx].1 = second,
                    Err(idx) => p.seams.insert(idx, (1, second)),
                }
            }
        }
        p
    }

    /// Where two chunks meet, each chunk spaced its rows among themselves: the last row of the one
    /// above and the first of the one below learn what's beside them (`dividers`, `rhythm`).
    /// Unchanged `Rc::ptr_eq` chunk pairs reuse their previously computed seam rows directly.
    fn space_seams(&self, t: &Transcript, tiles: bool, prev: Option<&Projection>) -> Vec<(usize, Rc<RowSpec>)> {
        let mut out: Vec<(usize, Rc<RowSpec>)> = Vec::new();
        for (k, &seam) in self.starts.iter().enumerate().skip(1).filter(|&(_, &s)| s > 0 && s < self.len) {
            let tail = if matches!(self.base(seam).map(|r| &r.content), Some(RowContent::Gap { .. })) { 2 } else { 1 };
            let end_idx = (seam + tail).min(self.len);
            while out.last().is_some_and(|(i, _)| *i >= seam - 1) {
                out.pop();
            }
            if seam >= 3
                && self.spans[k - 1].len() >= 3
                && self.spans[k].len() >= tail + 2
                && let Some(prev) = prev
                && let Ok(pk) = prev.starts.binary_search(&seam)
                && pk >= 1
                && Rc::ptr_eq(&self.spans[k - 1], &prev.spans[pk - 1])
                && Rc::ptr_eq(&self.spans[k], &prev.spans[pk])
                && let Ok(i0) = prev.seams.binary_search_by_key(&(seam - 1), |(at, _)| *at)
                && prev
                    .seams
                    .get(i0..i0 + 1 + (end_idx - seam))
                    .is_some_and(|s| s.iter().enumerate().all(|(d, (at, _))| *at == seam - 1 + d))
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

/// Row `r` of messages that moved down `by`: the same row, at the messages' new places.
pub(in crate::timeline) fn shifted(r: &RowSpec, by: usize) -> RowSpec {
    use RowContent::*;
    let mut r = r.clone();
    let by32 = u32::try_from(by).unwrap_or(u32::MAX);
    match &mut r.content {
        User { message, .. } | Error { message, .. } | TurnText { message, .. } => *message += by,
        Compaction { message, .. } => *message = message.saturating_add(by32),
        TurnTail { reply, anchor, .. } | TurnFooter { reply, anchor, .. } => {
            if let Some(r) = reply {
                *r = r.saturating_add(by32);
            }
            *anchor = anchor.saturating_add(by32);
        }
        Notice { message, alongside, from, .. } => {
            *message = message.saturating_add(by32);
            if let Some(j) = alongside {
                *j = j.saturating_add(by32);
            }
            if let Some(j) = from {
                *j = j.saturating_add(by32);
            }
        }
        Turn { start, end, .. } => {
            *start += by;
            *end += by;
        }
        ToolImages { start, end, .. } => {
            *start = start.saturating_add(by32);
            *end = end.saturating_add(by32);
        }
        TurnDiff { detail, .. } => detail.idle = detail.idle.saturating_add(by32),
        Gap { .. }
        | Pending { .. }
        | PendingFooter
        | PendingNotice(..)
        | CompactionQueued(_)
        | TurnDivider(_)
        | ForkOrigin(_)
        | UserImages { .. } => {}
    }
    r
}

/// Whether `next` starts with the exact same `old_len` row keys as `old` in order (`next_len >= old_len`),
/// skipping `Rc::ptr_eq` aligned chunks in `O(1)`. Any prepend, mid-list insertion (including before a
/// trailing `tail-{anchor}` row), shrink, or key replacement returns `false` so `GENERATION` bumps.
fn prefix_same_keys(old: &[Rc<[RowSpec]>], old_len: usize, next: &[Rc<[RowSpec]>], next_len: usize) -> bool {
    if next_len < old_len {
        return false;
    }
    let (mut ia, mut oa, mut ib, mut ob) = (0, 0, 0, 0);
    while ia < old.len() {
        if old[ia].is_empty() {
            ia += 1;
            continue;
        }
        while ib < next.len() && next[ib].is_empty() {
            ib += 1;
        }
        if ib >= next.len() {
            return false;
        }
        let (a, b) = (&old[ia], &next[ib]);
        if oa == 0 && ob == 0 && a.len() == b.len() && Rc::ptr_eq(a, b) {
            ia += 1;
            ib += 1;
            continue;
        }
        let n = (a.len() - oa).min(b.len() - ob);
        if (0..n).any(|j| a[oa + j].key != b[ob + j].key) {
            return false;
        }
        oa += n;
        ob += n;
        if oa == a.len() {
            ia += 1;
            oa = 0;
        }
        if ob == b.len() {
            ib += 1;
            ob = 0;
        }
    }
    true
}

fn is_open_assistant(t: &Transcript, mi: usize) -> bool {
    match t.messages.get(mi) {
        Some(Message::Assistant(a)) => a.completed.is_none(),
        Some(Message::Note { step, .. }) => step.completed.is_none(),
        _ => false,
    }
}

/// Whether `r` sits in the active turn's unsettled trailing edge (streaming text, trailing open
/// assistant step, `TurnTail`, or queued pending rows) and must stay outside `stamp_settled_rows`.
fn is_active_tail_row(r: &RowSpec, t: &Transcript) -> bool {
    if r.streaming {
        return true;
    }
    match &r.content {
        RowContent::Gap { .. }
        | RowContent::TurnTail { .. }
        | RowContent::Pending { .. }
        | RowContent::PendingFooter
        | RowContent::PendingNotice(..)
        | RowContent::CompactionQueued(_)
        | RowContent::ToolImages { .. } => true,
        RowContent::Turn { start, detail, .. } => {
            if detail.live || detail.shimmers {
                return true;
            }
            match &detail.kind {
                TurnRowKind::Group { group, .. } => group.iter().any(|loc| is_open_assistant(t, *start + loc.entry as usize)),
                TurnRowKind::Events { group }
                | TurnRowKind::Thought { group, .. } => {
                    group.iter().any(|loc| is_open_assistant(t, *start + loc.entry as usize))
                }
                TurnRowKind::Calls { script_loc, group, .. } => {
                    script_loc.is_some_and(|loc| is_open_assistant(t, *start + loc.entry as usize))
                        || group.iter().any(|loc| is_open_assistant(t, *start + loc.entry as usize))
                }
                TurnRowKind::Subagent { loc }
                | TurnRowKind::Question { loc }
                | TurnRowKind::Secret { loc } => is_open_assistant(t, *start + loc.entry as usize),
                TurnRowKind::Fallback { .. } => true,
            }
        }
        RowContent::TurnText { message, live, .. } => *live || is_open_assistant(t, *message),
        RowContent::Error { message, .. } => is_open_assistant(t, *message),
        RowContent::Compaction { message, .. } => matches!(
            t.messages.get(*message as usize),
            Some(Message::Compaction(c)) if c.status == model::CompactionStatus::Running
        ),
        RowContent::User { .. }
        | RowContent::Notice { .. }
        | RowContent::TurnDivider(_)
        | RowContent::ForkOrigin(_)
        | RowContent::TurnFooter { .. }
        | RowContent::UserImages { .. }
        | RowContent::TurnDiff { .. } => false,
    }
}

/// Row index strictly preceding the active turn's trailing open/streaming assistant step and
/// `TurnTail`, allowing completed prefix rows inside a busy turn to hit `stamp_cache` in O(1)
/// without relaxing `Projection::stable_rows` for height seeding.
fn compute_stamp_settled_rows(
    t: &Transcript,
    busy: bool,
    newest_chunks: &[Rc<[RowSpec]>],
    new_len: usize,
) -> usize {
    if !busy {
        return new_len;
    }
    let mut cut = new_len;
    'outer: for chunk in newest_chunks.iter().rev() {
        for row in chunk.iter().rev() {
            if !is_active_tail_row(row, t) {
                break 'outer;
            }
            cut -= 1;
        }
    }
    cut
}

/// The session's rows from its spans. While a reply streams only its newest span projects again,
/// sharing frozen `turn_cache` `Rc<[RowSpec]>` chunks directly; when keys stay identical, the
/// projection keeps its generation so `virtual_rows` skips key re-collection.
pub(super) fn assemble(t: &Transcript, inp: &Inputs, mut k: Session) -> Session {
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
    let partial = k.top() > 0;
    let older = inp.older() || partial;
    let new_len: usize = spans.iter().map(|c| c.len()).sum();
    let stamp_settled_rows = compute_stamp_settled_rows(t, k.tail.is_busy(), &k.newest.1.chunks, new_len);
    let old = &k.rows.spans;
    if k.rows.heights_generation == k.heights_generation
        && k.rows.older == older
        && k.rows.partial == partial
        && k.rows.stamp_settled_rows == stamp_settled_rows
        && k.rows.turns == turns
        && old.len() == spans.len()
        && old.iter().zip(&spans).all(|(a, b)| Rc::ptr_eq(a, b))
    {
        return k;
    }
    let same = (k.rows.generation != 0 && new_len >= k.rows.len && prefix_same_keys(old, k.rows.len, &spans, new_len)).then_some(k.rows.generation);
    let prev = Some(&*k.rows);
    let stable_rows = if k.tail.is_busy() {
        k.spans.iter().flat_map(|sp| &sp.out.chunks).map(|c| c.len()).sum::<usize>().saturating_sub(1)
    } else {
        new_len
    };
    let heights = HeightsMeta {
        generation: k.heights_generation,
        stable_rows,
        stamp_settled_rows,
    };
    let mut rows = Projection::new(spans, turns, prev, t, inp.timeline_tiles(), same, older, heights);
    rows.partial = partial;
    k.rows = Rc::new(rows);
    k
}
