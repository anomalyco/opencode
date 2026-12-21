//! Viewport-aware Find anchoring via batched post-layout highlight geometry
//! (`Tx::read_highlights_after_layout`), resolved once per `Answer::Complete`.

use std::ops::Range;
use std::sync::Arc;

use rune::{HighlightLayout, HighlightLayoutBatch, Tx};
use rune_kit::search::Fold;

use crate::machine::Anchor;
use crate::matches::{ACTIVE_KEY, PreparedFold, find_hit_key};
use crate::scan::Answer;
use crate::transcript_index::{Index, Results};
use crate::{Event, FindHost, apply_event};

const VIS_EPS: f32 = 0.5;
pub(crate) const COLD_RETRIES: u8 = 2;

struct ProbeContext {
    ticket: u64,
    shape: u64,
    results: Arc<Results>,
    vis_rows: Range<usize>,
    probe_rows: Range<usize>,
    cold_mount: bool,
    retries: u8,
}

/// Schedules one post-layout highlight geometry probe for the current `Answer::Complete`.
pub(crate) fn start_viewport_anchor(
    s: &mut dyn FindHost,
    prev_lit: Option<(Box<str>, usize)>,
    retries: u8,
    tx: &mut Tx,
) {
    let Some((session, shape, results, index)) = s.find().open().and_then(|o| match &o.answer {
        Answer::Complete { shape, results, .. } if results.total > 0 => {
            Some((o.session.clone(), *shape, Arc::clone(results), o.index.clone()?))
        }
        _ => None,
    }) else {
        if s.find().count() == 0 {
            apply_event(s, Event::AnchorSettled { active: 0, scroll: false }, tx);
        }
        return;
    };

    let prev_row = prev_lit.as_ref().and_then(|(k, _)| index.row_of(k));
    let (mut bounds, mut prev_visible) = (VisibleBounds::Empty, false);
    s.with_visible_timeline_rows(&session, &mut |visible| {
        bounds = visible_row_bounds(visible, &index);
        prev_visible = prev_row.is_some_and(|r| visible.iter().any(|v| index.row_of(v) == Some(r)));
    });
    let vis_opt = visible_hit_range(s, &session, bounds, &index, shape, &results);
    let cold_mount = vis_opt.is_none();
    let vis_rows = vis_opt.unwrap_or(0..results.hits.len());
    let preselect = prev_lit
        .as_ref()
        .filter(|_| prev_visible)
        .and_then(|(k, byte)| results.at_byte(k, *byte))
        .unwrap_or_else(|| {
            if !cold_mount && !vis_rows.is_empty() {
                results.hits[vis_rows.start].first
            } else {
                nearest_offscreen(&results, &vis_rows)
            }
        });
    let probe_rows = if cold_mount {
        0..0
    } else {
        vis_rows.start.saturating_sub(1)..(vis_rows.end + 1).min(results.hits.len())
    };
    let cap: usize = probe_rows.clone().map(|hi| results.hits[hi].ranges.len()).sum();
    let mut keys = Vec::with_capacity(cap);
    for hi in probe_rows.clone() {
        let hit = &results.hits[hi];
        for local in 0..hit.ranges.len() {
            keys.push(if hit.first + local == preselect { ACTIVE_KEY.to_owned() } else { find_hit_key(&hit.key, local) });
        }
    }

    apply_event(s, Event::StartProbe { preselect }, tx);
    let Some(Anchor::Probing { ticket, .. }) = s.find().open().map(|o| o.anchor.clone()) else { return };
    let ctx = ProbeContext { ticket, shape, results, vis_rows: vis_rows.clone(), probe_rows, cold_mount, retries };
    let scheduled = s.read_timeline_highlights(&session, keys, tx, Box::new(move |host, batch, tx| {
        on_probe_result(host, ctx, batch, tx);
    }));
    if !scheduled {
        let scroll = (cold_mount || vis_rows.is_empty()) && s.timeline_visible();
        apply_event(s, Event::AnchorResolved { ticket, active: preselect, scroll }, tx);
    }
}

/// Whether the active occurrence in `Answer::Complete` still exists with identical source ranges
/// in `open.index` (guards `PendingReveal` if an index-only update landed before `CommitReveal`).
pub(crate) fn active_occurrence_still_valid(s: &dyn FindHost) -> bool {
    occurrence_still_valid(s, s.find().active_index())
}

pub(crate) fn occurrence_still_valid(s: &dyn FindHost, idx: usize) -> bool {
    let Some((shape, results, index)) = s.find().open().and_then(|o| match &o.answer {
        Answer::Complete { shape, results, .. } => Some((*shape, results, o.index.as_deref())),
        _ => None,
    }) else {
        return false;
    };
    occurrence_valid_in_index(s, shape, results, index, idx)
}

fn occurrence_valid_in_index(
    s: &dyn FindHost,
    answer_shape: u64,
    results: &Results,
    index: Option<&Index>,
    active: usize,
) -> bool {
    let Some(index) = index else { return true };
    if index.source.shape == answer_shape {
        return true;
    }
    let fold = Fold::for_language(s.search_fold_language());
    results.locate(active).is_some_and(|(hit, local)| {
        index.row_of(&hit.key).is_some_and(|r| index.matches(r, s.find().query(), fold).get(local) == hit.ranges.get(local))
    })
}

fn on_probe_result(s: &mut dyn FindHost, ctx: ProbeContext, batch: HighlightLayoutBatch, tx: &mut Tx) {
    // A close, tab switch, query edit or answer replacement invalidates the probe.
    // Arrow moves accumulate against this ticket until its anchor is known.
    let Some(session) = s.find().open()
        .filter(|o| matches!(o.anchor, Anchor::Probing { ticket, .. } if ticket == ctx.ticket))
        .map(|o| o.session.clone())
    else {
        tx.live_only();
        return;
    };

    if ctx.cold_mount && ctx.retries > 0 && s.timeline_visible() {
        let mut empty = true;
        s.with_visible_timeline_rows(&session, &mut |visible| empty = visible.is_empty());
        let remaining = if empty { ctx.retries - 1 } else { 0 };
        let prev_lit = s.find().lit_start();
        start_viewport_anchor(s, prev_lit, remaining, tx);
        return;
    }

    let max_idx = ctx.results.total.saturating_sub(1);
    let Some([_, _, _, vp_h]) = batch.viewport_rect.filter(|r| r[3] > 0.0 && s.timeline_visible()) else {
        let active = nearest_offscreen(&ctx.results, &ctx.vis_rows).min(max_idx);
        let scroll = s.timeline_visible();
        apply_event(s, Event::AnchorResolved { ticket: ctx.ticket, active, scroll }, tx);
        return;
    };

    // In Rune, `scroll-{id}` ends above `composer-dock` (`session.rs`), so `[vis_top, vp_h]` is
    // clear of both the session header overlay (`header_inset`) and the composer.
    // Even a shift within the padded rows changes which side an unmounted hit is on.
    if ctx.retries > 0 && let Some(index) = s.find().open().and_then(|o| o.index.clone()) {
        let mut bounds = VisibleBounds::Empty;
        s.with_visible_timeline_rows(&session, &mut |visible| bounds = visible_row_bounds(visible, &index));
        if let Some(now_range) = visible_hit_range(s, &session, bounds, &index, ctx.shape, &ctx.results)
            && now_range != ctx.vis_rows
        {
            let prev_lit = s.find().lit_start();
            start_viewport_anchor(s, prev_lit, ctx.retries - 1, tx);
            return;
        }
    }

    let vis_top = s.timeline_header_inset(&session).clamp(0.0, vp_h);
    let view_drawn = s.timeline_view_drawn_rect(&session);
    let (mut first_visible, mut first_below, mut last_above) = (None, None, None);
    let mut slot = 0usize;

    'rows: for hi in ctx.probe_rows.clone() {
        let hit = &ctx.results.hits[hi];
        let first_hidden = PreparedFold::for_row(s, &session, &hit.key).map_or(hit.ranges.len(), |fold| {
            hit.ranges.partition_point(|rs| !fold.hides(rs.last().map_or(0, |r| r.end)))
        });
        let fold_row_visible = if first_hidden < hit.ranges.len() {
            let mut found = false;
            s.with_visible_timeline_rows(&session, &mut |visible| {
                found = visible.iter().any(|k| k.as_str() == hit.key.as_ref());
            });
            found
        } else {
            false
        };
        let fold_row_drawn = fold_row_visible
            .then(|| s.timeline_row_drawn_rect(&session, &hit.key))
            .flatten();

        for local in 0..hit.ranges.len() {
            let hl = batch.highlights.get(slot).and_then(Option::as_ref);
            slot += 1;
            let global = hit.first + local;
            if local >= first_hidden {
                match classify_folded(hi, &ctx.vis_rows, hl, view_drawn, fold_row_drawn, vis_top) {
                    Some(true) => { first_below.get_or_insert(global); }
                    Some(false) => last_above = Some(global),
                    None => {}
                }
            } else if let Some(hl) = hl {
                if is_visible(hl, vis_top, vp_h) {
                    first_visible = Some(global);
                    break 'rows;
                }
                if hl.top() >= vp_h - VIS_EPS {
                    first_below.get_or_insert(global);
                } else {
                    last_above = Some(global);
                }
            } else if hi < ctx.vis_rows.start {
                last_above = Some(global);
            } else if hi >= ctx.vis_rows.end {
                first_below.get_or_insert(global);
            }
        }
    }

    if let Some(active) = first_visible {
        apply_event(s, Event::AnchorResolved { ticket: ctx.ticket, active, scroll: false }, tx);
        return;
    }

    let unqueried_above = ctx.probe_rows.start.checked_sub(1).map(|i| {
        let h = &ctx.results.hits[i];
        h.first + h.ranges.len().saturating_sub(1)
    });
    let unqueried_below = (ctx.probe_rows.end < ctx.results.hits.len()).then(|| ctx.results.hits[ctx.probe_rows.end].first);
    let chosen = first_below.or(unqueried_below).or(last_above).or(unqueried_above).unwrap_or(0).min(max_idx);

    let index = s.find().open().and_then(|o| o.index.as_deref());
    if !occurrence_valid_in_index(s, ctx.shape, &ctx.results, index, chosen) {
        apply_event(s, Event::DeferViewport { ticket: Some(ctx.ticket) }, tx);
        tx.live_only();
        return;
    }

    apply_event(s, Event::AnchorResolved { ticket: ctx.ticket, active: chosen, scroll: true }, tx);
}

fn nearest_offscreen(results: &Results, vis_rows: &Range<usize>) -> usize {
    if vis_rows.end < results.hits.len() {
        return results.hits[vis_rows.end].first;
    }
    if vis_rows.start > 0 {
        let h = &results.hits[vis_rows.start - 1];
        return h.first + h.ranges.len().saturating_sub(1);
    }
    0
}

/// Returns `Some(true)` for Below, `Some(false)` for Above, `None` for unknown unmounted in-view.
fn classify_folded(
    hi: usize,
    vis_rows: &Range<usize>,
    hl: Option<&HighlightLayout>,
    view_drawn: Option<[f32; 4]>,
    fold_row_drawn: Option<[f32; 4]>,
    vis_top: f32,
) -> Option<bool> {
    if let (Some([_, vy, _, vh]), Some([_, ry, _, rh])) = (view_drawn, fold_row_drawn)
        && vh > 0.0
        && rh > 0.0
    {
        return Some(ry + rh > vy + vis_top + VIS_EPS);
    }
    let Some(hl) = hl else {
        return if hi < vis_rows.start { Some(false) } else if hi >= vis_rows.end { Some(true) } else { None };
    };
    Some(hi >= vis_rows.start && hl.bottom() > vis_top + VIS_EPS)
}

fn is_visible(hl: &HighlightLayout, vis_top: f32, vis_bottom: f32) -> bool {
    if !hl.lines.is_empty() {
        hl.lines.iter().any(|&[_, y, _, h]| h > 0.0 && y + h > vis_top + VIS_EPS && y < vis_bottom - VIS_EPS)
    } else {
        hl.viewport_rect[3] > 0.0 && hl.bottom() > vis_top + VIS_EPS && hl.top() < vis_bottom - VIS_EPS
    }
}

#[derive(Clone, Copy)]
enum VisibleBounds {
    Empty,
    Unindexed,
    Range(usize, usize),
}

fn visible_row_bounds(visible: &[String], index: &Index) -> VisibleBounds {
    if visible.is_empty() {
        return VisibleBounds::Empty;
    }
    let (mut lo, mut hi, mut any) = (usize::MAX, 0usize, false);
    for key in visible {
        if let Some(r) = index.row_of(key) {
            lo = lo.min(r);
            hi = hi.max(r);
            any = true;
        }
    }
    if any { VisibleBounds::Range(lo, hi) } else { VisibleBounds::Unindexed }
}

/// Range of `results.hits` overlapping the visible timeline rows, or `None` when the timeline's
/// visible rows are empty or not yet resolved in the projection (treated as a bounded cold mount).
fn visible_hit_range(
    s: &dyn FindHost,
    session: &str,
    bounds: VisibleBounds,
    index: &Index,
    answer_shape: u64,
    results: &Results,
) -> Option<Range<usize>> {
    let same_shape = index.source.shape == answer_shape;
    match bounds {
        VisibleBounds::Empty => return None,
        VisibleBounds::Range(lo, hi) => return Some(split_hits(index, same_shape, results, |r| r < lo, |r| r > hi)),
        VisibleBounds::Unindexed => {}
    }
    let (prev, next) = s.surrounding_timeline_rows(session, &|k| index.row_of(k).is_some());
    let prev = prev.as_deref().and_then(|k| index.row_of(k));
    let next = next.as_deref().and_then(|k| index.row_of(k));
    if prev.is_none() && next.is_none() {
        return None;
    }
    Some(split_hits(index, same_shape, results, |r| prev.is_some_and(|p| r <= p), |r| next.is_some_and(|n| r >= n)))
}

fn split_hits(
    index: &Index,
    same_shape: bool,
    results: &Results,
    is_before: impl Fn(usize) -> bool,
    is_after: impl Fn(usize) -> bool,
) -> Range<usize> {
    if same_shape {
        let start = results.hits.partition_point(|h| index.row_of(&h.key).is_some_and(&is_before));
        let rel = results.hits[start..].partition_point(|h| !index.row_of(&h.key).is_some_and(&is_after));
        return start..start + rel;
    }
    let (mut start, mut end) = (0usize, results.hits.len());
    for (i, hit) in results.hits.iter().enumerate() {
        let Some(r) = index.row_of(&hit.key) else { continue };
        if is_before(r) {
            start = i + 1;
        } else if is_after(r) && end == results.hits.len() {
            end = i;
        }
    }
    start..end.max(start)
}
