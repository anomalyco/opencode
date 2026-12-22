//! Layers syntax foreground colours with background highlights (word diffs, find matches).

use std::ops::Range;

use rune::{Color, Span};

/// Combines syntax foreground colors with background highlights (word diffs or search matches).
#[inline]
pub fn layer_spans(
    len: usize,
    syntax: &[(Range<usize>, Color)],
    bgs: &[(Range<usize>, Color)],
) -> Vec<Span> {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::layer_spans(len, syntax, bgs);
    }
    #[cfg(not(target_arch = "wasm32"))]
    layer_spans_impl(len, syntax, bgs)
}

pub(crate) fn layer_spans_impl(
    len: usize,
    syntax: &[(Range<usize>, Color)],
    bgs: &[(Range<usize>, Color)],
) -> Vec<Span> {
    if syntax.is_empty() && bgs.is_empty() {
        return Vec::new();
    }
    if is_ordered_disjoint_in_bounds(len, syntax) && is_ordered_disjoint_in_bounds(len, bgs) {
        return sweep_ordered_disjoint(syntax, bgs, |a, b, color, bg| Span {
            color,
            bg,
            ..Span::new(a, b)
        });
    }
    layer_spans_general(len, syntax, bgs)
}

#[inline]
pub(crate) fn is_ordered_disjoint_in_bounds<T>(len: usize, items: &[(Range<usize>, T)]) -> bool {
    if u32::try_from(len).is_err() {
        return false;
    }
    let mut prev_end = 0usize;
    for (r, _) in items {
        if r.start < prev_end || r.start >= r.end || r.end > len {
            return false;
        }
        prev_end = r.end;
    }
    true
}

/// Linear merge sweep over two individually nonempty, sorted, non-overlapping, in-bounds streams,
/// retaining every distinct cut boundary without auxiliary endpoint sorting or per-interval scans.
pub(crate) fn sweep_ordered_disjoint<A: Copy>(
    fg_runs: &[(Range<usize>, A)],
    bgs: &[(Range<usize>, Color)],
    mut make_span: impl FnMut(usize, usize, Option<A>, Option<Color>) -> Span,
) -> Vec<Span> {
    if bgs.is_empty() {
        return fg_runs
            .iter()
            .map(|(r, fg)| make_span(r.start, r.end, Some(*fg), None))
            .collect();
    }
    if fg_runs.is_empty() {
        return bgs
            .iter()
            .map(|(r, bg)| make_span(r.start, r.end, None, Some(*bg)))
            .collect();
    }
    let (Some((first_fg, _)), Some((first_bg, _))) = (fg_runs.first(), bgs.first()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(fg_runs.len().saturating_add(bgs.len()));
    let (mut si, mut bi) = (0usize, 0usize);
    let mut pos = first_fg.start.min(first_bg.start);
    while si < fg_runs.len() || bi < bgs.len() {
        let (active_fg, next_fg) = match fg_runs.get(si) {
            Some((r, fg)) if r.start <= pos => (Some(*fg), Some(r.end)),
            Some((r, _)) => (None, Some(r.start)),
            None => (None, None),
        };
        let (active_bg, next_bg) = match bgs.get(bi) {
            Some((r, bg)) if r.start <= pos => (Some(*bg), Some(r.end)),
            Some((r, _)) => (None, Some(r.start)),
            None => (None, None),
        };
        let next_pos = match (next_fg, next_bg) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        if active_fg.is_some() || active_bg.is_some() {
            out.push(make_span(pos, next_pos, active_fg, active_bg));
        }
        pos = next_pos;
        if fg_runs.get(si).is_some_and(|(r, _)| r.end <= pos) {
            si += 1;
        }
        if bgs.get(bi).is_some_and(|(r, _)| r.end <= pos) {
            bi += 1;
        }
    }
    out
}

pub(crate) fn layer_spans_general(
    len: usize,
    syntax: &[(Range<usize>, Color)],
    bgs: &[(Range<usize>, Color)],
) -> Vec<Span> {
    if syntax.is_empty() && bgs.is_empty() {
        return Vec::new();
    }
    let mut cuts: Vec<usize> = syntax
        .iter()
        .flat_map(|(r, _)| [r.start.min(len), r.end.min(len)])
        .chain(
            bgs.iter()
                .flat_map(|(r, _)| [r.start.min(len), r.end.min(len)]),
        )
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::with_capacity(cuts.len().saturating_sub(1));
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        let fg = syntax
            .iter()
            .find(|(r, _)| r.start <= a && b <= r.end)
            .map(|(_, c)| *c);
        let bg = bgs
            .iter()
            .rfind(|(r, _)| r.start <= a && b <= r.end)
            .map(|(_, c)| *c);
        if fg.is_some() || bg.is_some() {
            out.push(Span {
                color: fg,
                bg,
                ..Span::new(a, b)
            });
        }
    }
    out
}
