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

use rune::{El, Icon, Span, Tx, col, el, icon, row, text};
use rune_kit::diff::{FileDiff, Line, LineKind};
use rune_kit::syntax::{Highlight, SyntaxTheme};
use rustc_hash::FxHasher;

use super::diff_cache::{GapSpan, Item, PreparedDiff, file_gaps};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{CODE, INSTANT, UI, readable};

static EXPAND_GAP: Icon = Icon {
    name: "timeline-diff-expand-gap",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M11.47 9.47a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 1 1 1.06-1.06L8 12.94zM7.526 1.418a.75.75 0 0 1 1.004.052l4 4a.75.75 0 1 1-1.06 1.06L8 3.06 4.53 6.53a.75.75 0 1 1-1.06-1.06l4-4z"/>"#,
};

static COLLAPSE_GAP: Icon = Icon {
    name: "timeline-diff-collapse-gap",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M4.53 13.53a.75.75 0 0 1-1.06-1.06l4-4a.75.75 0 0 1 1.06 0l4 4a.75.75 0 1 1-1.06 1.06L8 10.06zM7.47 6.53l-4-4a.75.75 0 1 1 1.06-1.06L8 4.94l3.47-3.47a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0"/>"#,
};

/// Parses a unified patch string into a [`FileDiff`], folding eligible single-hunk whole-file
/// patches (such as `GET /api/session/:id/diff` full-context diffs) down to `TEXT_CONTEXT`
/// unchanged lines around each change while keeping source-backed lines for expandable gaps.
/// Normal narrow-context patches, pure-add/pure-delete files, and bare `@@ ` hunks stay intact.
pub(super) fn parse_patch(path: &str, added: bool, deleted: bool, patch: &str) -> FileDiff {
    let trimmed = patch.trim_start();
    let parsed = if trimmed.starts_with("@@ ") {
        let old_hdr = if added {
            Cow::Borrowed("/dev/null")
        } else {
            Cow::Owned(format!("a/{path}"))
        };
        let new_hdr = if deleted {
            Cow::Borrowed("/dev/null")
        } else {
            Cow::Owned(format!("b/{path}"))
        };
        let full = format!("--- {old_hdr}\n+++ {new_hdr}\n{trimmed}");
        rune_kit::diff::parse_folded(&full, super::TEXT_CONTEXT)
            .into_iter()
            .next()
    } else {
        rune_kit::diff::parse_folded(patch, super::TEXT_CONTEXT)
            .into_iter()
            .next()
    };
    match parsed {
        Some(mut fd) => {
            if fd.old_path.is_none() && fd.new_path.is_none() {
                fd.new_path = Some(path.to_owned());
            }
            if !file_gaps(&fd).iter().any(|g| g.len > 0) {
                fd.strip_sources();
            }
            fd
        }
        None => FileDiff::from_texts_with_context(path, "", "", super::TEXT_CONTEXT),
    }
}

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
    fn push_hex16(&mut self, n: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 16];
        for (i, b) in tmp.iter_mut().enumerate() {
            *b = HEX[((n >> ((15 - i) * 4)) & 0xf) as usize];
        }
        self.push_bytes(&tmp);
    }

    #[inline]
    fn gap_suffix(gap: GapSpan, patch_hash: u64) -> Self {
        let mut k = Self::new();
        k.push_dec(gap.old_start as usize); k.push_bytes(b"-");
        k.push_dec(gap.old_start.saturating_add(gap.len) as usize); k.push_bytes(b":");
        k.push_dec(gap.new_start as usize); k.push_bytes(b"-");
        k.push_dec(gap.new_start.saturating_add(gap.len) as usize); k.push_bytes(b":");
        k.push_hex16(patch_hash);
        k
    }

    #[inline]
    fn unscoped(item: Item) -> Self {
        let mut k = Self::new();
        match item {
            Item::Separator(hi) => { k.push_bytes(b"sep-"); k.push_dec(hi); }
            Item::Gap(gi) => { k.push_bytes(b"gap-"); k.push_dec(gi); }
            Item::GapCollapse(gi) => { k.push_bytes(b"gapc-"); k.push_dec(gi); }
            Item::GapLine(gi, off) => { k.push_bytes(b"gl-"); k.push_dec(gi); k.push_bytes(b"-"); k.push_dec(off); }
            Item::Line(hi, li) => { k.push_bytes(b"l-"); k.push_dec(hi); k.push_bytes(b"-"); k.push_dec(li); }
        }
        k
    }

    #[inline]
    fn scoped(scope: u64, item: Item) -> Self {
        let mut k = Self::new();
        k.push_bytes(b"d");
        k.push_hex(scope);
        match item {
            Item::Separator(hi) => { k.push_bytes(b"-s-"); k.push_dec(hi); }
            Item::Gap(gi) => { k.push_bytes(b"-g-"); k.push_dec(gi); }
            Item::GapCollapse(gi) => { k.push_bytes(b"-gc-"); k.push_dec(gi); }
            Item::GapLine(gi, off) => { k.push_bytes(b"-c-"); k.push_dec(gi); k.push_bytes(b"-"); k.push_dec(off); }
            Item::Line(hi, li) => { k.push_bytes(b"-l-"); k.push_dec(hi); k.push_bytes(b"-"); k.push_dec(li); }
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

thread_local! {
    static CODE_CH: std::cell::Cell<(u64, f32)> = const { std::cell::Cell::new((u64::MAX, 0.0)) };
}

fn code_ch(font: rune::TextStyle) -> f32 {
    let ep = rune::text::font_epoch();
    CODE_CH.with(|c| {
        let (e, w) = c.get();
        if e == ep { w } else { let w = rune::text::measure("0", &[], font, None).0; c.set((ep, w)); w }
    })
}

impl Look {
    fn new(p: &Pal, fd: &FileDiff, plain_add: bool) -> Look {
        let font = CODE.lh(ROW);
        let ch = code_ch(font);
        let most = fd.last_line().max(1);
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

    fn context_line_el(&self, line_text: &str, number: Option<u32>, highlights: &[Highlight]) -> El {
        let p = &self.p;
        let spans = self.theme.spans(highlights, 0);
        let (shown, spans) = expand_tabs(line_text, spans);
        let mut num_buf = [0u8; 16];
        let num_str = number.map_or("", |n| fmt_line_no(n, &mut num_buf));
        let (font, ch) = (self.font, self.ch);
        row()
            .w_full()
            .min_h(ROW)
            .items_start()
            .child(
                row().key("n").w(self.numbers).h(ROW).justify_end().center_y()
                    .child(text(num_str).font(font).color(p.faint)),
            )
            .child(
                readable(
                    p,
                    text(shown)
                        .font(font)
                        .color(p.syntax.parameter)
                        .spans(spans)
                        .span_radius(3.0)
                        .wrap_anywhere(),
                )
                .grow(1.0)
                .min_w(0.0)
                .pl(2.0 * ch)
                .pr(ch),
            )
            .hover(p.diff.hover)
            .hover_motion(INSTANT, INSTANT)
    }

    fn gap_el<S: TimelineHost>(&self, gap: GapSpan, gap_key: String, expanded: bool) -> El {
        let p = &self.p;
        let hidden = gap.len;
        let (shown, a11y, glyph) = if expanded {
            let s = if hidden == 1 { "Hide 1 unchanged line".to_owned() } else { format!("Hide {hidden} unchanged lines") };
            (s.clone(), s, &COLLAPSE_GAP)
        } else {
            let s = if hidden == 1 { "… 1 unchanged line".to_owned() } else { format!("… {hidden} unchanged lines") };
            (s, opencode_i18n::t!("rune.diff.showHidden", count = hidden), &EXPAND_GAP)
        };
        row()
            .w_full()
            .h(ROW)
            .center_y()
            .fill(p.diff.separator)
            .hover(p.diff.hover)
            .hover_motion(INSTANT, INSTANT)
            .role("button")
            .label(a11y)
            .expanded(expanded)
            .focus_default(p)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant(); let sid = s.active_session_id().map(str::to_owned);
                if expanded { s.expanded_mut().remove_for(sid.as_deref(), &gap_key); } else { s.expanded_mut().insert_for(sid.as_deref(), gap_key.clone()); }
            })
            .child(row().key("n").w(self.numbers).h(ROW).center().child(icon(glyph, 14.0).color(p.faint)))
            .child(text(shown).key("words").font(UI.lh(ROW)).color(p.faint).pl(2.0 * self.ch).pr(self.ch))
    }

    fn separator_el(&self) -> El {
        el().w_full().h(ROW).fill(self.p.diff.separator)
    }
}

pub(super) fn card_gap_prefix(session: &str, card_key: &str) -> String {
    format!("{}{session}:{card_key}:", crate::disclosure::DIFF_GAP_PREFIX)
}

pub(super) fn diff_gap_prefix(session: &str, card_key: &str, di: usize) -> String {
    format!("{}{session}:{card_key}:d{di}", crate::disclosure::DIFF_GAP_PREFIX)
}

pub(super) fn fallback_gap_prefix(session: &str, card_key: &str) -> String {
    format!("{}{session}:{card_key}:fb", crate::disclosure::DIFF_GAP_PREFIX)
}

pub(super) fn matches_card_gap(key: &str, card_prefix: &str) -> bool {
    let Some(rest) = key.strip_prefix(card_prefix) else { return false };
    let mut parts = rest.split(':');
    let Some(slot) = parts.next() else { return false };
    let valid = slot == "fb" || slot.strip_prefix('d').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    valid && parts.next().is_some() && parts.next().is_some() && parts.next().is_some() && parts.next().is_none()
}

fn gap_key_for(gap_prefix: &str, gap: GapSpan, patch_hash: u64) -> String {
    let suffix = StackRowKey::gap_suffix(gap, patch_hash);
    format!("{gap_prefix}:{}", suffix.as_str())
}

fn gap_is_open<S: TimelineHost>(s: &S, gap_prefix: &str, gap: GapSpan, patch_hash: u64) -> bool {
    let suffix = StackRowKey::gap_suffix(gap, patch_hash);
    s.expanded()
        .get_parts(gap_prefix, ":", suffix.as_str())
        .is_some_and(crate::disclosure::Disclosure::is_open)
}

fn resolve_items<S: TimelineHost>(
    s: &S,
    prepared: &PreparedDiff,
    gap_prefix: &str,
) -> (Option<Rc<[Item]>>, u64) {
    let gaps = prepared.gaps();
    if gaps.is_empty() || s.expanded().none_touched() {
        return (None, 0);
    }
    let patch_hash = prepared.rows_version();
    let mut any_open = false;
    let mut expand_h = FxHasher::default();
    for g in gaps {
        if g.len > 0 && gap_is_open(s, gap_prefix, *g, patch_hash) {
            any_open = true;
            g.index.hash(&mut expand_h);
        }
    }
    if !any_open {
        return (None, 0);
    }
    let mut items = Vec::with_capacity(prepared.items().len());
    for &item in prepared.items() {
        match item {
            Item::Gap(gi) => {
                if let Some(&g) = gaps.get(gi)
                    && g.len > 0
                    && gap_is_open(s, gap_prefix, g, patch_hash)
                {
                    items.push(Item::GapCollapse(gi));
                    items.extend((0..g.len as usize).map(|off| Item::GapLine(gi, off)));
                } else {
                    items.push(item);
                }
            }
            other => items.push(other),
        }
    }
    (Some(Rc::from(items)), expand_h.finish() | 1)
}

struct VirtualItems {
    prepared: Arc<PreparedDiff>,
    expanded: Option<Rc<[Item]>>,
    expand_stamp: u64,
}

impl VirtualItems {
    #[inline]
    fn slice(&self) -> &[Item] {
        self.expanded
            .as_deref()
            .unwrap_or_else(|| self.prepared.items())
    }
}

/// `fd`'s hunks, each line on its own row; pass `plain_add = true` for newly created files
/// (`timeline-next.css:89-96`) so code reads plain without green addition washes, `gap_prefix`
/// scoping expandable unchanged-line disclosures under the enclosing file card, and a per-card
/// `scope` identifying this mounted diff instance so virtualized row memos never collide across
/// cards sharing a [`PreparedDiff`].
pub(super) fn view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    fd: Rc<FileDiff>,
    plain_add: bool,
    gap_prefix: &str,
    scope: u64,
) -> El {
    let look = Look::new(p, &fd, plain_add);
    let prepared = super::diff_cache::prepare(&fd, language(&fd));
    let (expanded, expand_stamp) = resolve_items(s, &prepared, gap_prefix);
    let items: &[Item] = expanded.as_deref().unwrap_or_else(|| prepared.items());
    // Code reads left to right in any window: numbers and bars at the left.
    let out = col().key("diff").dir(rune::Direction::Ltr).w_full().fill(p.code_bg);
    if items.len() > VIRTUAL {
        let rows = VirtualItems { prepared, expanded, expand_stamp };
        return virtual_view::<S>(look, fd, rows, Rc::from(gap_prefix), scope, out);
    }
    let build_inline = || {
        let patch_hash = prepared.rows_version();
        let mut inner = col().w_full();
        for &item in items {
            let key = StackRowKey::unscoped(item);
            let row_el = match item {
                Item::Separator(_) => look.separator_el(),
                Item::Gap(gi) | Item::GapCollapse(gi) => {
                    let gap = prepared.gaps()[gi];
                    look.gap_el::<S>(gap, gap_key_for(gap_prefix, gap, patch_hash), matches!(item, Item::GapCollapse(_)))
                }
                Item::GapLine(gi, off) => {
                    let gap = prepared.gaps()[gi];
                    let old_no = gap.old_start.saturating_add(off as u32);
                    let new_no = gap.new_start.saturating_add(off as u32);
                    let highlights: &[Highlight] = prepared.gap_hunk(gi, &fd).map_or(&[], |c| c.line_highlights(off));
                    look.context_line_el(fd.context_line(old_no, new_no).unwrap_or(""), Some(new_no), highlights)
                }
                Item::Line(hi, li) => {
                    let h = &fd.hunks[hi];
                    let highlights: &[Highlight] = prepared.hunk(hi, h).map_or(&[], |c| c.line_highlights(li));
                    look.line_el(&h.lines[li], highlights)
                }
            };
            inner = inner.child(row_el.key(key.as_str()));
        }
        inner
    };
    if prepared.was_cached() {
        let (mut bk, mut mh, gaps) = (StackRowKey::new(), FxHasher::default(), prepared.gaps());
        bk.push_bytes(b"d"); bk.push_hex(scope); bk.push_bytes(b"-b");
        for &item in items {
            match item {
                Item::Line(hi, li) => { let l = &fd.hunks[hi].lines[li]; (0u8, hi, li, if l.kind == LineKind::Removed { l.old } else { l.new }, l.changes.as_slice()).hash(&mut mh); }
                Item::Gap(gi) | Item::GapCollapse(gi) => (1u8, gi, gaps[gi]).hash(&mut mh),
                Item::GapLine(gi, off) => (2u8, gi, off, gaps[gi].new_start.saturating_add(off as u32)).hash(&mut mh),
                Item::Separator(hi) => (3u8, hi).hash(&mut mh),
            }
        }
        let ver = (prepared.id(), expand_stamp, mh.finish(), look.pal_stamp, look.plain_add, opencode_i18n::locale().id(), gap_prefix);
        out.child(rune::memo(bk.as_str(), ver, build_inline))
    } else { out.child(build_inline()) }
}

/// [`view`]'s rows built by index: each hunk coloured as a whole the first time one of its
/// lines shows, and its colours split by line once — reused across view rebuilds via
/// [`PreparedDiff`]. Virtual row keys and `rune::memo` IDs share the exact same per-card scoped
/// key string so memo hits match `virtual_rows` keys with zero `row.set_key` reallocations and
/// never collide when multiple cards share one [`PreparedDiff`].
fn virtual_view<S: TimelineHost>(
    look: Look,
    fd: Rc<FileDiff>,
    rows: VirtualItems,
    gap_prefix: Rc<str>,
    scope: u64,
    out: El,
) -> El {
    let count = rows.slice().len();
    let patch_hash = rows.prepared.rows_version();
    let version = (patch_hash, scope, rows.expand_stamp);
    let prepared_id = rows.prepared.id();
    let memoize_rows = rows.prepared.was_cached();
    let keys_prepared = Arc::clone(&rows.prepared);
    let keys_expanded = rows.expanded.clone();
    out.growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            ROW,
            move |_: &S, i| {
                let items = keys_expanded
                    .as_deref()
                    .unwrap_or_else(|| keys_prepared.items());
                Cow::Owned(StackRowKey::scoped(scope, items[i]).as_str().to_owned())
            },
            move |_: &S, i| {
                let item = rows.slice()[i];
                match item {
                    Item::Separator(hi) if memoize_rows => {
                        let key = StackRowKey::scoped(scope, item);
                        rune::memo(key.as_str(), (prepared_id, hi, look.pal_stamp), || {
                            look.separator_el()
                        })
                    }
                    Item::Separator(_) => look.separator_el(),
                    Item::Gap(gi) | Item::GapCollapse(gi) if memoize_rows => {
                        let expanded = matches!(item, Item::GapCollapse(_));
                        let gap = rows.prepared.gaps()[gi];
                        let key = StackRowKey::scoped(scope, item);
                        let locale = opencode_i18n::locale().id();
                        rune::memo(
                            key.as_str(),
                            (prepared_id, gi, gap, expanded, look.pal_stamp, locale, &*gap_prefix),
                            || look.gap_el::<S>(gap, gap_key_for(&gap_prefix, gap, patch_hash), expanded),
                        )
                    }
                    Item::Gap(gi) | Item::GapCollapse(gi) => {
                        let gap = rows.prepared.gaps()[gi];
                        look.gap_el::<S>(gap, gap_key_for(&gap_prefix, gap, patch_hash), matches!(item, Item::GapCollapse(_)))
                    }
                    Item::GapLine(gi, off) if memoize_rows => {
                        let gap = rows.prepared.gaps()[gi];
                        let old_no = gap.old_start.saturating_add(off as u32);
                        let new_no = gap.new_start.saturating_add(off as u32);
                        let key = StackRowKey::scoped(scope, item);
                        rune::memo(
                            key.as_str(),
                            (prepared_id, gi, off, look.pal_stamp, new_no),
                            || {
                                let highlights: &[Highlight] = rows
                                    .prepared
                                    .gap_hunk(gi, &fd)
                                    .map_or(&[], |cached| cached.line_highlights(off));
                                let line_text = fd.context_line(old_no, new_no).unwrap_or("");
                                look.context_line_el(line_text, Some(new_no), highlights)
                            },
                        )
                    }
                    Item::GapLine(gi, off) => {
                        let gap = rows.prepared.gaps()[gi];
                        let old_no = gap.old_start.saturating_add(off as u32);
                        let new_no = gap.new_start.saturating_add(off as u32);
                        let highlights: &[Highlight] = rows
                            .prepared
                            .gap_hunk(gi, &fd)
                            .map_or(&[], |cached| cached.line_highlights(off));
                        let line_text = fd.context_line(old_no, new_no).unwrap_or("");
                        look.context_line_el(line_text, Some(new_no), highlights)
                    }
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
                                let highlights: &[Highlight] = rows
                                    .prepared
                                    .hunk(hi, h)
                                    .map_or(&[], |cached| cached.line_highlights(li));
                                look.line_el(l, highlights)
                            },
                        )
                    }
                    Item::Line(hi, li) => {
                        let h = &fd.hunks[hi];
                        let highlights: &[Highlight] = rows
                            .prepared
                            .hunk(hi, h)
                            .map_or(&[], |cached| cached.line_highlights(li));
                        look.line_el(&h.lines[li], highlights)
                    }
                }
            },
        )
        .virtual_rows_version(version)
        .virtual_overscan(0.25, 0.125)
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
