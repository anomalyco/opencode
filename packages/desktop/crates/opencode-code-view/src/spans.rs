//! Layers syntax foreground colours with background highlights (word diffs, find matches).

use std::ops::Range;

use rune::{Color, Span};
use rune_kit::syntax::{Paint, Syntax, SyntaxTheme};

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
        return sweep_ordered_disjoint(FgRuns::Color(syntax), bgs);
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

/// Foreground run source for the non-generic [`sweep_ordered_disjoint`] merge pass.
#[derive(Clone, Copy)]
pub(crate) enum FgRuns<'a> {
    Color(&'a [(Range<usize>, Color)]),
    Paint(&'a [(Range<usize>, Paint)], &'a SyntaxTheme, Option<(Color, Color)>),
}

impl FgRuns<'_> {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Color(s) => s.len(),
            Self::Paint(s, ..) => s.len(),
        }
    }

    #[inline]
    fn range(&self, idx: usize) -> Option<(usize, usize)> {
        let r = match self {
            Self::Color(s) => &s.get(idx)?.0,
            Self::Paint(s, ..) => &s.get(idx)?.0,
        };
        Some((r.start, r.end))
    }

    #[inline]
    fn make_span(&self, a: usize, b: usize, fg_idx: Option<usize>, bg: Option<Color>) -> Span {
        match self {
            Self::Color(s) => Span { color: fg_idx.map(|i| s[i].1), bg, ..Span::new(a, b) },
            Self::Paint(s, syntax, word) => {
                let paint = fg_idx.map(|i| s[i].1);
                let color = match *word {
                    Some((fill, ink)) if bg == Some(fill) => Some(ink),
                    _ => paint.map(|p| syntax.paint(p)),
                };
                let weight = (paint == Some(Paint::Kind(Syntax::Heading))).then_some(700.0);
                Span { color, bg, weight, ..Span::new(a, b) }
            }
        }
    }
}

/// Linear merge sweep over two individually nonempty, sorted, non-overlapping, in-bounds streams,
/// retaining every distinct cut boundary without auxiliary endpoint sorting or per-interval scans.
#[inline(never)]
pub(crate) fn sweep_ordered_disjoint(
    fg_runs: FgRuns<'_>,
    bgs: &[(Range<usize>, Color)],
) -> Vec<Span> {
    if bgs.is_empty() {
        return match fg_runs {
            FgRuns::Color(s) => s
                .iter()
                .map(|(r, c)| Span { color: Some(*c), bg: None, ..Span::new(r.start, r.end) })
                .collect(),
            FgRuns::Paint(s, syntax, _) => s
                .iter()
                .map(|(r, p)| Span {
                    color: Some(syntax.paint(*p)),
                    bg: None,
                    weight: (*p == Paint::Kind(Syntax::Heading)).then_some(700.0),
                    ..Span::new(r.start, r.end)
                })
                .collect(),
        };
    }
    let fg_len = fg_runs.len();
    if fg_len == 0 {
        return bgs
            .iter()
            .map(|(r, bg)| fg_runs.make_span(r.start, r.end, None, Some(*bg)))
            .collect();
    }
    let (Some((fg0_start, _)), Some((first_bg, _))) = (fg_runs.range(0), bgs.first()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(fg_len.saturating_add(bgs.len()));
    let (mut si, mut bi) = (0usize, 0usize);
    let mut pos = fg0_start.min(first_bg.start);
    while si < fg_len || bi < bgs.len() {
        let (active_fg, next_fg) = match fg_runs.range(si) {
            Some((start, end)) if start <= pos => (Some(si), Some(end)),
            Some((start, _)) => (None, Some(start)),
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
            out.push(fg_runs.make_span(pos, next_pos, active_fg, active_bg));
        }
        pos = next_pos;
        if fg_runs.range(si).is_some_and(|(_, end)| end <= pos) {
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
