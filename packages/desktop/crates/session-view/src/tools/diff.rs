//! A file's change as Desktop's timeline draws it with Pierre (`session-ui/src/pierre/index.ts`):
//! one column, 13 px mono on 24 px rows over `background-stronger`; a changed line tinted green
//! or red with a 2 pt bar at its left edge and its number in the same colour, the words that
//! changed in it on a stronger tint; no `+`/`-` column; a quiet 24 px row between hunks
//! (`hunkSeparators: "simple"`, as a tool's partial patch has). Each hunk's sides are coloured
//! as whole chunks, so a comment or string that spans lines keeps its colour.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use rune::{El, Span, col, el, row, text};
use rune_kit::diff::{FileDiff, Line, LineKind};
use rune_kit::syntax::{Highlight, SyntaxTheme};
use rustc_hash::FxHasher;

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

/// Stack-allocated UTF-8 key buffer (max 61 ASCII bytes: `"d{16-hex}-l-{20-dec}-{20-dec}"`)
/// so per-row `rune::memo` lookups and non-virtual `.key(...)` calls perform zero `format!`
/// allocations.
struct StackRowKey {
    buf: [u8; 64],
    len: usize,
}

impl StackRowKey {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
        }
    }

    #[inline]
    fn push_bytes(&mut self, src: &[u8]) {
        let end = self.len.saturating_add(src.len()).min(self.buf.len());
        let take = end - self.len;
        self.buf[self.len..end].copy_from_slice(&src[..take]);
        self.len = end;
    }

    #[inline]
    fn push_dec(&mut self, mut n: usize) {
        let mut tmp = [0u8; 20];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        self.push_bytes(&tmp[i..]);
    }

    #[inline]
    fn push_hex(&mut self, mut n: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 16];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = HEX[(n & 0xf) as usize];
            n >>= 4;
            if n == 0 {
                break;
            }
        }
        self.push_bytes(&tmp[i..]);
    }

    #[inline]
    fn unscoped(item: Item) -> Self {
        let mut k = Self::new();
        match item {
            Item::Separator(hi) => {
                k.push_bytes(b"sep-");
                k.push_dec(hi);
            }
            Item::Line(hi, li) => {
                k.push_bytes(b"l-");
                k.push_dec(hi);
                k.push_bytes(b"-");
                k.push_dec(li);
            }
        }
        k
    }

    #[inline]
    fn scoped(scope: u64, item: Item) -> Self {
        let mut k = Self::new();
        k.push_bytes(b"d");
        k.push_hex(scope);
        match item {
            Item::Separator(hi) => {
                k.push_bytes(b"-s-");
                k.push_dec(hi);
            }
            Item::Line(hi, li) => {
                k.push_bytes(b"-l-");
                k.push_dec(hi);
                k.push_bytes(b"-");
                k.push_dec(li);
            }
        }
        k
    }

    #[inline]
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

/// Formats a `u32` line number into a stack buffer without heap allocation.
#[inline]
fn fmt_line_no(n: u32, buf: &mut [u8; 16]) -> &str {
    let mut i = buf.len();
    let mut v = n;
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("")
}

/// Narrow visual stamp covering every theme, syntax-theme, palette, readability, font-metric, and
/// gutter-width input to a rendered diff row (`rune::memo` folds window scale/env in automatically).
fn pal_stamp(p: &Pal, theme: &SyntaxTheme, ch: f32, numbers: f32) -> u64 {
    let mut h = FxHasher::default();
    (
        p.dark,
        p.theme,
        p.forced,
        p.readable,
        p.generation,
        opencode_ui::readability::stamp(),
        rune::text::font_epoch(),
        ch.to_bits(),
        numbers.to_bits(),
        theme,
    )
        .hash(&mut h);
    for c in [
        p.faint,
        p.timeline_selection,
        p.syntax.parameter,
        p.diff.add_line,
        p.diff.add_bar,
        p.diff.del_line,
        p.diff.del_bar,
        p.diff.add_word,
        p.diff.add_word_text,
        p.diff.del_word,
        p.diff.del_word_text,
        p.diff.hover,
        p.diff.separator,
    ] {
        [c.r, c.g, c.b, c.a].map(f32::to_bits).hash(&mut h);
    }
    h.finish()
}

/// What every line of a change draws with.
#[derive(Clone)]
struct Look {
    p: Pal,
    theme: SyntaxTheme,
    font: rune::TextStyle,
    ch: f32,
    numbers: f32,
    pal_stamp: u64,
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
        let digits = most.checked_ilog10().map_or(1, |d| d as usize + 1).max(3);
        let numbers = ch * (2.0 + digits as f32);
        let theme = syntax(p);
        let pal_stamp = pal_stamp(p, &theme, ch, numbers);
        Look {
            p: *p,
            theme,
            font,
            ch,
            numbers,
            pal_stamp,
            plain_add,
        }
    }

    /// Line `l` with syntax `highlights` from its line's start (unkeyed root so callers attach a
    /// stack-formatted key or wrap in `rune::memo` without replacing an existing root key).
    fn line_el(&self, l: &Line, highlights: &[Highlight]) -> El {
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
        let mut num_buf = [0u8; 16];
        let num_str = number.map_or("", |n| fmt_line_no(n, &mut num_buf));
        let (font, ch) = (self.font, self.ch);
        let mut line = row()
            .w_full()
            .min_h(ROW)
            .items_start()
            .child(
                row().key("n").w(self.numbers).h(ROW).justify_end().center_y()
                    .child(text(num_str).font(font).color(ink)),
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

    fn separator_el(&self) -> El {
        el().w_full().h(ROW).fill(self.p.diff.separator)
    }
}

/// `fd`'s hunks, each line on its own row; pass `plain_add = true` for newly created files
/// (`timeline-next.css:89-96`) so code reads plain without green addition washes, and a per-card
/// `scope` identifying this mounted diff instance so virtualized row memos never collide across
/// cards sharing a [`PreparedDiff`].
pub(super) fn view<S: 'static>(p: &Pal, fd: Rc<FileDiff>, plain_add: bool, scope: u64) -> El {
    let look = Look::new(p, &fd, plain_add);
    let prepared = super::diff_cache::prepare(&fd, language(&fd));
    // Code reads left to right in any window: numbers and bars at the left.
    let out = col().key("diff").dir(rune::Direction::Ltr).w_full().fill(p.code_bg);
    if prepared.items().len() > VIRTUAL {
        return virtual_view::<S>(look, fd, prepared, scope, out);
    }
    let mut out = out;
    for (hi, h) in fd.hunks.iter().enumerate() {
        if hi > 0 {
            let key = StackRowKey::unscoped(Item::Separator(hi));
            out = out.child(look.separator_el().key(key.as_str()));
        }
        let hunk = prepared.hunk(hi, h);
        for (li, l) in h.lines.iter().enumerate() {
            let highlights: &[Highlight] = hunk.map_or(&[], |cached| cached.line_highlights(li));
            let key = StackRowKey::unscoped(Item::Line(hi, li));
            out = out.child(look.line_el(l, highlights).key(key.as_str()));
        }
    }
    out
}

/// [`view`]'s rows built by index: each hunk coloured as a whole the first time one of its
/// lines shows, and its colours split by line once — reused across view rebuilds via
/// [`PreparedDiff`]. Virtual row keys and `rune::memo` IDs share the exact same per-card scoped
/// key string so memo hits match `virtual_rows` keys with zero `row.set_key` reallocations and
/// never collide when multiple cards share one [`PreparedDiff`].
fn virtual_view<S: 'static>(
    look: Look,
    fd: Rc<FileDiff>,
    prepared: Arc<PreparedDiff>,
    scope: u64,
    out: El,
) -> El {
    let count = prepared.items().len();
    let version = (prepared.rows_version(), scope);
    let prepared_id = prepared.id();
    let memoize_rows = prepared.was_cached();
    let keys = Arc::clone(&prepared);
    out.growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            ROW,
            move |_: &S, i| {
                Cow::Owned(
                    StackRowKey::scoped(scope, keys.items()[i])
                        .as_str()
                        .to_owned(),
                )
            },
            move |_: &S, i| {
                let item = prepared.items()[i];
                match item {
                    Item::Separator(hi) if memoize_rows => {
                        let key = StackRowKey::scoped(scope, item);
                        rune::memo(key.as_str(), (prepared_id, hi, look.pal_stamp), || {
                            look.separator_el()
                        })
                    }
                    Item::Separator(_) => look.separator_el(),
                    Item::Line(hi, li) if memoize_rows => {
                        let h = &fd.hunks[hi];
                        let l = &h.lines[li];
                        let number = match l.kind {
                            LineKind::Removed => l.old,
                            _ => l.new,
                        };
                        let key = StackRowKey::scoped(scope, item);
                        rune::memo(
                            key.as_str(),
                            (
                                prepared_id,
                                hi,
                                li,
                                look.pal_stamp,
                                look.plain_add,
                                number,
                                l.changes.as_slice(),
                            ),
                            || {
                                let highlights: &[Highlight] = prepared
                                    .hunk(hi, h)
                                    .map_or(&[], |cached| cached.line_highlights(li));
                                look.line_el(l, highlights)
                            },
                        )
                    }
                    Item::Line(hi, li) => {
                        let h = &fd.hunks[hi];
                        let highlights: &[Highlight] = prepared
                            .hunk(hi, h)
                            .map_or(&[], |cached| cached.line_highlights(li));
                        look.line_el(&h.lines[li], highlights)
                    }
                }
            },
        )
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
pub(super) fn expand_tabs(line: &str, spans: Vec<Span>) -> (Cow<'_, str>, Vec<Span>) {
    if !line.contains('\t') {
        return (Cow::Borrowed(line), spans);
    }
    if spans.is_empty() {
        return (Cow::Owned(line.replace('\t', TAB)), spans);
    }
    // Above `u32::MAX` bytes `t as u32` wraps, so the positions are no longer sorted as `u32`:
    // count them one by one as before.
    if u32::try_from(line.len()).is_err() {
        let (shown, spans) = expand_tabs_wide(line, spans);
        return (Cow::Owned(shown), spans);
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
    (Cow::Owned(shown), spans)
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
