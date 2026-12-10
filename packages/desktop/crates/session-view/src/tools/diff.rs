//! A file's change as Desktop's timeline draws it with Pierre (`session-ui/src/pierre/index.ts`):
//! one column, 13 px mono on 24 px rows over `background-stronger`; a changed line tinted green
//! or red with a 2 pt bar at its left edge and its number in the same colour, the words that
//! changed in it on a stronger tint; no `+`/`-` column; a quiet 24 px row between hunks
//! (`hunkSeparators: "simple"`, as a tool's partial patch has). Each hunk's sides are coloured
//! as whole chunks, so a comment or string that spans lines keeps its colour.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use rune::{El, Span, col, el, row, text};
use rune_kit::diff::{FileDiff, Line, LineKind};
use rune_kit::syntax::{Highlight, SyntaxTheme};

use super::diff_cache::{Item, PreparedDiff};
use crate::palette::Pal;
use crate::style::{CODE, INSTANT, readable};

/// Pierre's row height (`--diffs-line-height`).
const ROW: f32 = 24.0;
/// Pierre's tab size (`--diffs-tab-size`).
const TAB: &str = "  ";

/// Above this many rows a change draws its lines as virtual rows: a patch of thousands of lines
/// builds, highlights and lays out the ones in view, not all of them (64 × 24 pt = 1,536 pt).
const VIRTUAL: usize = 64;

/// What every line of a change draws with.
#[derive(Clone)]
struct Look {
    p: Pal,
    theme: SyntaxTheme,
    font: rune::TextStyle,
    ch: f32,
    numbers: f32,
    /// Newly created file (`[data-slot="accordion-item"][data-type="add"]`, `timeline-next.css:89-96`):
    /// renders plain syntax-highlighted code on neutral `code_bg` without green addition fills or bars.
    plain_add: bool,
}

impl Look {
    fn new(p: &Pal, fd: &FileDiff, plain_add: bool) -> Look {
        let font = CODE.lh(ROW);
        let ch = rune::text::measure("0", &[], font, None).0;
        let most = fd.hunks.iter().map(|h| (h.old_start + h.old_count).max(h.new_start + h.new_count)).max().unwrap_or(1);
        // Numbers sit 2ch in (room for the bar), right-aligned in at least 3ch; code starts 2ch on.
        let numbers = ch * (2.0 + most.to_string().len().max(3) as f32);
        Look { p: *p, theme: syntax(p), font, ch, numbers, plain_add }
    }

    /// Line `li` of hunk `hi`, `highlights` its syntax colours from its line's start.
    fn line(&self, l: &Line, hi: usize, li: usize, highlights: &[Highlight]) -> El {
        let p = &self.p;
        let (fill, ink, bar, number) = match l.kind {
            LineKind::Added if self.plain_add => (None, p.faint, None, l.new),
            LineKind::Added => (Some(p.diff.add_line), p.diff.add_bar, Some(p.diff.add_bar), l.new),
            LineKind::Removed => (Some(p.diff.del_line), p.diff.del_bar, Some(p.diff.del_bar), l.old),
            _ => (None, p.faint, None, l.new),
        };
        let mut spans = self.theme.spans(highlights, 0);
        if let Some(word) = match l.kind {
            LineKind::Added if !self.plain_add => Some((p.diff.add_word, p.diff.add_word_text)),
            LineKind::Removed => Some((p.diff.del_word, p.diff.del_word_text)),
            _ => None,
        } {
            spans.extend(l.changes.iter().map(|r| Span::new(r.start, r.end).bg(word.0, 0.0).color(word.1)));
        }
        let (shown, spans) = expand_tabs(&l.text, spans);
        let (font, ch) = (self.font, self.ch);
        let mut line = row()
            .key(format!("l-{hi}-{li}"))
            .w_full()
            .min_h(ROW)
            .items_start()
            .child(
                row().key("n").w(self.numbers).h(ROW).justify_end().center_y()
                    .child(text(number.map(|n| n.to_string()).unwrap_or_default()).font(font).color(ink)),
            )
            // Changed words round at Pierre's 3 px (`[data-diff-span] { border-radius: 3px }`).
            .child(readable(p, text(shown).font(font).color(p.syntax.parameter).spans(spans).span_radius(3.0).wrap_anywhere()).grow(1.0).min_w(0.0).pl(2.0 * ch).pr(ch));
        // Pierre lights an unchanged line under the pointer (`lineHoverHighlight: "both"`); a
        // changed one it mixes toward its own fill, which leaves it as it is.
        line = match fill {
            Some(f) => line.fill(f),
            None => line.hover(p.diff.hover).hover_motion(INSTANT, INSTANT),
        };
        if let Some(b) = bar {
            line = line.child(el().key("bar").absolute(0.0, 0.0).w(2.0).h_full().fill(b));
        }
        line
    }

    fn separator(&self, hi: usize) -> El {
        el().key(format!("sep-{hi}")).w_full().h(ROW).fill(self.p.diff.separator)
    }
}

/// `fd`'s hunks, each line on its own row; pass `plain_add = true` for newly created files
/// (`timeline-next.css:89-96`) so code reads plain without green addition washes.
pub fn view<S: 'static>(p: &Pal, fd: Rc<FileDiff>, plain_add: bool) -> El {
    let look = Look::new(p, &fd, plain_add);
    let prepared = super::diff_cache::prepare(&fd, language(&fd));
    // Code reads left to right in any window: numbers and bars at the left.
    let out = col().key("diff").dir(rune::Direction::Ltr).w_full().fill(p.code_bg);
    if prepared.items().len() > VIRTUAL {
        return virtual_view::<S>(look, fd, prepared, out);
    }
    let mut out = out;
    for (hi, h) in fd.hunks.iter().enumerate() {
        if hi > 0 {
            out = out.child(look.separator(hi));
        }
        let hunk = prepared.hunk(hi, h);
        for (li, l) in h.lines.iter().enumerate() {
            let highlights: &[Highlight] = hunk.map_or(&[], |cached| cached.line_highlights(li));
            out = out.child(look.line(l, hi, li, highlights));
        }
    }
    out
}

/// [`view`]'s rows built by index: each hunk coloured as a whole the first time one of its
/// lines shows, and its colours split by line once — reused across view rebuilds via
/// [`PreparedDiff`] while resolving palette, wrap width, selection, and virtual rows fresh.
fn virtual_view<S: 'static>(look: Look, fd: Rc<FileDiff>, prepared: Arc<PreparedDiff>, out: El) -> El {
    let count = prepared.items().len();
    let version = prepared.rows_version();
    let keys = Arc::clone(&prepared);
    let key = move |i: usize| match keys.items()[i] {
        Item::Line(hi, li) => format!("l-{hi}-{li}"),
        Item::Separator(hi) => format!("sep-{hi}"),
    };
    out.growth(rune::GrowthSpec::default())
        .virtual_rows(count, ROW, move |_: &S, i| key(i).into(), move |_: &S, i| match prepared.items()[i] {
            Item::Separator(hi) => look.separator(hi),
            Item::Line(hi, li) => {
                let h = &fd.hunks[hi];
                let highlights: &[Highlight] = prepared
                    .hunk(hi, h)
                    .map_or(&[], |cached| cached.line_highlights(li));
                look.line(&h.lines[li], hi, li, highlights)
            }
        })
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25)
}

/// The theme a file's code colours by: Desktop's `syntax-*` tokens in every theme, as Pierre's
/// `OpenCodeTheme` paints them.
pub(super) fn syntax(p: &Pal) -> SyntaxTheme {
    p.syntax.syntax(SyntaxTheme::from_kit(&crate::palette::kit(p)), p.diff_add, p.diff_del)
}

/// The highlighter's name for `fd`'s language, from its file name as Desktop's diffs pick it.
fn language(fd: &FileDiff) -> Option<&'static str> {
    rune_kit::syntax::lang_for_path(fd.path())
}

/// One side of a hunk coloured as a whole: its highlights over the side's lines joined by `\n`.
#[derive(Clone)]
pub(super) struct Side(pub(super) Rc<[Highlight]>);

impl Side {
    /// The highlights inside `range` of the joined side, moved to start at 0.
    /// Built-in `rune_kit::syntax::Highlighter::builtin` emits strictly forward, non-overlapping ranges
    /// ordered by `start`/`end`, so binary search locates the slice in `O(log H + k)`.
    pub(super) fn within(&self, range: Range<usize>) -> Vec<Highlight> {
        if range.is_empty() {
            return Vec::new();
        }
        let start = self.0.partition_point(|(r, _)| r.end <= range.start);
        self.0[start..]
            .iter()
            .take_while(|(r, _)| r.start < range.end)
            .map(|(r, paint)| (r.start.max(range.start) - range.start..r.end.min(range.end) - range.start, *paint))
            .collect()
    }
}

/// Tabs a line holds before its positions move off the stack.
const INLINE_TABS: usize = 16;

/// A line's tab byte positions in ascending order: the first [`INLINE_TABS`] inline, all of
/// them on the heap once one more arrives.
struct TabStops {
    inline: [u32; INLINE_TABS],
    len: usize,
    spilled: Vec<u32>,
}

impl TabStops {
    fn new() -> Self {
        TabStops { inline: [0; INLINE_TABS], len: 0, spilled: Vec::new() }
    }

    fn push(&mut self, at: u32) {
        if self.spilled.is_empty() && self.len < INLINE_TABS {
            self.inline[self.len] = at;
            self.len += 1;
        } else {
            if self.spilled.is_empty() {
                self.spilled.reserve(INLINE_TABS * 2);
                self.spilled.extend_from_slice(&self.inline[..self.len]);
            }
            self.spilled.push(at);
        }
    }

    fn as_slice(&self) -> &[u32] {
        if self.spilled.is_empty() { &self.inline[..self.len] } else { &self.spilled }
    }
}

/// `line` with each tab two spaces wide, and `spans` moved to match: every span endpoint `at`
/// moves one byte further per tab at a byte position strictly before it. Endpoints inside a
/// UTF-8 character, past the line's end, reversed or empty spans move by the same rule.
pub(super) fn expand_tabs(line: &str, spans: Vec<Span>) -> (String, Vec<Span>) {
    if !line.contains('\t') {
        return (line.to_owned(), spans);
    }
    if spans.is_empty() {
        return (line.replace('\t', TAB), spans);
    }
    // Above `u32::MAX` bytes `t as u32` wraps, so the positions are no longer sorted as `u32`:
    // count them one by one as before.
    if u32::try_from(line.len()).is_err() {
        return expand_tabs_wide(line, spans);
    }
    // One pass writes the expanded line and records each tab's position, ascending; every
    // position fits `u32` because the line does.
    let mut shown = String::with_capacity(line.len() + INLINE_TABS);
    let mut stops = TabStops::new();
    let mut last = 0;
    for (t, _) in line.match_indices('\t') {
        shown.push_str(&line[last..t]);
        shown.push_str(TAB);
        stops.push(t as u32);
        last = t + 1;
    }
    shown.push_str(&line[last..]);
    let tabs = stops.as_slice();
    // `partition_point` counts the tabs strictly before `at` in O(log T).
    let shift = |at: u32| at + (TAB.len() as u32 - 1) * tabs.partition_point(|&t| t < at) as u32;
    let spans = spans.into_iter().map(|s| Span { start: shift(s.start), end: shift(s.end), ..s }).collect();
    (shown, spans)
}

/// [`expand_tabs`] for a line longer than `u32::MAX` bytes: each endpoint counts every tab.
#[cold]
#[inline(never)]
fn expand_tabs_wide(line: &str, spans: Vec<Span>) -> (String, Vec<Span>) {
    let tabs: Vec<usize> = line.match_indices('\t').map(|(i, _)| i).collect();
    let shift = |at: u32| at + (TAB.len() as u32 - 1) * tabs.iter().filter(|&&t| (t as u32) < at).count() as u32;
    let spans = spans.into_iter().map(|s| Span { start: shift(s.start), end: shift(s.end), ..s }).collect();
    (line.replace('\t', TAB), spans)
}
