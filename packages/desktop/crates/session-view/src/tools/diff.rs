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

mod band;
mod keys;

pub(super) use band::{DiffEntry, clear_on_rest};
use band::{band_el, band_memo_hash, is_color_span_eligible, max_unwrapped_cols, plan_entries, single_line_color_text};
use keys::{StackRowKey, fmt_line_no};
use super::diff_cache::{DiffLineHighlights, GapSpan, Item, PlanKey, PlanWeights, PreparedDiff, file_gaps};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{CODE, UI, readable};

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
    let clean = rune_kit::diff::strip_ansi(patch);
    let trimmed = clean.trim_start();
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
        rune_kit::diff::parse_folded(&clean, super::TEXT_CONTEXT)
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
pub(super) const ROW: f32 = 24.0;
/// Pierre's tab size (`--diffs-tab-size`).
const TAB: &str = "  ";

/// Above this many rows a change draws its lines as virtual rows: a patch of thousands of lines
/// builds, highlights and lays out the ones in view, not all of them (64 × 24 pt = 1,536 pt).
const VIRTUAL: usize = 64;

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
    digits: usize,
    numbers: f32,
    pal_stamp: u64,
    /// Newly created file (`[data-slot="accordion-item"][data-type="add"]`, `timeline-next.css:89-96`):
    /// renders plain syntax-highlighted code on neutral `code_bg` without green addition fills or bars.
    plain_add: bool,
    assistive: bool,
}

fn line_a11y_label(kind: LineKind, plain_add: bool, number: Option<u32>, code: &str) -> String {
    let (line, code) = (number.unwrap_or(0), code.trim());
    match kind {
        LineKind::Added if !plain_add => opencode_i18n::t!("rune.a11y.diff.added", line = line, code = code),
        LineKind::Removed => opencode_i18n::t!("rune.a11y.diff.removed", line = line, code = code),
        _ => opencode_i18n::t!("rune.a11y.diff.line", line = line, code = code),
    }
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
    fn new(p: &Pal, fd: &FileDiff, plain_add: bool, lang: Option<&str>, assistive: bool) -> Look {
        let font = CODE.lh(ROW);
        let ch = code_ch(font);
        let most = fd.last_line().max(1);
        // Numbers sit 2ch in (room for the bar), right-aligned in at least 3ch; code starts 2ch on.
        let digits = most.checked_ilog10().map_or(1, |d| d as usize + 1).max(3);
        let numbers = ch * (2.0 + digits as f32);
        let theme = p.syntax.syntax_for_lang(SyntaxTheme::from_kit(&crate::palette::kit(p)), p.diff_add, p.diff_del, lang);
        let pal_stamp = pal_stamp(p, &theme, ch, numbers);
        Look {
            p: *p,
            theme,
            font,
            ch,
            digits,
            numbers,
            pal_stamp,
            plain_add,
            assistive,
        }
    }

    /// Line `l` with syntax `highlights` from its line's start (unkeyed root so callers attach a
    /// stack-formatted key or wrap in `rune::memo` without replacing an existing root key).
    fn line_el(&self, l: &Line, highlights: DiffLineHighlights<'_>, bottom_r: f32) -> El {
        let p = &self.p;
        let (fill, ink, bar, number) = match l.kind {
            LineKind::Added if self.plain_add => (None, p.faint, None, l.new),
            LineKind::Added => (Some(p.diff.add_line), p.diff.add_bar, Some(p.diff.add_bar), l.new),
            LineKind::Removed => (Some(p.diff.del_line), p.diff.del_bar, Some(p.diff.del_bar), l.old),
            _ => (None, p.faint, None, l.new),
        };
        let word = match l.kind {
            LineKind::Added if !self.plain_add && !l.changes.is_empty() => Some((p.diff.add_word, p.diff.add_word_text)),
            LineKind::Removed if !l.changes.is_empty() => Some((p.diff.del_word, p.diff.del_word_text)),
            _ => None,
        };
        let (font, ch) = (self.font, self.ch);
        let code_txt = if word.is_none() && is_color_span_eligible(&self.theme, l.text.len(), highlights) {
            single_line_color_text(&l.text, highlights, &self.theme).font(font).color(p.syntax.parameter).wrap_anywhere()
        } else {
            let mut spans = highlights.to_spans(&self.theme);
            if let Some(word) = word {
                spans.extend(l.changes.iter().map(|r| Span::new(r.start, r.end).bg(word.0, 0.0).color(word.1)));
            }
            let (shown, spans) = expand_tabs(&l.text, spans);
            // Changed words round at Pierre's 3 px (`[data-diff-span] { border-radius: 3px }`).
            text(shown).font(font).color(p.syntax.parameter).spans(spans).span_radius(3.0).wrap_anywhere()
        };
        let mut num_buf = [0u8; 16];
        let num_str = number.map_or("", |n| fmt_line_no(n, &mut num_buf));
        let mut gutter = row().key("n").w(self.numbers).h(ROW).justify_end().center_y()
            .child(text(num_str).font(font).color(ink));
        if self.assistive { gutter = gutter.a11y_hidden(); }
        let mut line = row()
            .w_full()
            .min_h(ROW)
            .items_start()
            .child(gutter)
            .child(readable(p, code_txt).grow(1.0).min_w(0.0).pl(2.0 * ch).pr(ch));
        if self.assistive {
            line = line.role("listitem").label(line_a11y_label(l.kind, self.plain_add, number, &l.text));
        }
        // Pierre lights an unchanged line under the pointer (`lineHoverHighlight: "both"`); a
        // changed one it mixes toward its own fill, which leaves it as it is.
        line = match fill {
            Some(f) => line.fill(f),
            None => line.hover(p.diff.hover),
        };
        if let Some(b) = bar {
            let bar_el = if bottom_r > 0.0 {
                el().key("bar").pin(Some(0.0), Some(0.0), None, Some(bottom_r * 0.5)).w(2.0).fill(b)
            } else {
                el().key("bar").absolute(0.0, 0.0).w(2.0).h_full().fill(b)
            };
            line = line.child(bar_el);
        }
        if bottom_r > 0.0 { line.corners([0.0, 0.0, bottom_r, bottom_r]) } else { line }
    }

    fn context_line_el(
        &self,
        line_text: &str,
        number: Option<u32>,
        highlights: DiffLineHighlights<'_>,
    ) -> El {
        let p = &self.p;
        let (font, ch) = (self.font, self.ch);
        let code_txt = if is_color_span_eligible(&self.theme, line_text.len(), highlights) {
            single_line_color_text(line_text, highlights, &self.theme).font(font).color(p.syntax.parameter).wrap_anywhere()
        } else {
            let spans = highlights.to_spans(&self.theme);
            let (shown, spans) = expand_tabs(line_text, spans);
            text(shown).font(font).color(p.syntax.parameter).spans(spans).span_radius(3.0).wrap_anywhere()
        };
        let mut num_buf = [0u8; 16];
        let num_str = number.map_or("", |n| fmt_line_no(n, &mut num_buf));
        let mut gutter = row().key("n").w(self.numbers).h(ROW).justify_end().center_y()
            .child(text(num_str).font(font).color(p.faint));
        if self.assistive { gutter = gutter.a11y_hidden(); }
        let line = row()
            .w_full()
            .min_h(ROW)
            .items_start()
            .child(gutter)
            .child(readable(p, code_txt).grow(1.0).min_w(0.0).pl(2.0 * ch).pr(ch))
            .hover(p.diff.hover);
        if self.assistive {
            line.role("listitem").label(line_a11y_label(LineKind::Context, false, number, line_text))
        } else { line }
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

/// Total expanded unchanged-line count currently open under `card_prefix` (for `sweeps_end`).
pub(super) fn open_gap_lines(expanded: &crate::disclosure::Disclosures, card_prefix: &str) -> usize {
    if expanded.none_touched() { return 0; }
    expanded.iter().filter(|k| matches_card_gap(k, card_prefix)).filter_map(|k| {
        let (a, b) = k.strip_prefix(card_prefix)?.split(':').nth(1)?.split_once('-')?;
        Some(b.parse::<usize>().ok()?.saturating_sub(a.parse::<usize>().ok()?))
    }).sum()
}

fn gap_key_for(gap_prefix: &str, gap: GapSpan, patch_hash: u64) -> String {
    let suffix = StackRowKey::gap_suffix(gap, patch_hash);
    format!("{gap_prefix}:{}", suffix.as_str())
}

mod ops {
    use crate::TimelineHost;
    use crate::disclosure::Disclosures;

    pub(super) trait DiffOps: 'static {
        fn expanded(&self) -> &Disclosures;
    }

    const _: Option<&dyn DiffOps> = None;

    impl<S: TimelineHost> DiffOps for S {
        fn expanded(&self) -> &Disclosures {
            <S as TimelineHost>::expanded(self)
        }
    }
}

#[inline(never)]
fn gap_is_open(
    s: &dyn ops::DiffOps,
    gap_prefix: &str,
    gap: GapSpan,
    patch_hash: u64,
) -> bool {
    let suffix = StackRowKey::gap_suffix(gap, patch_hash);
    s.expanded()
        .get_parts(gap_prefix, ":", suffix.as_str())
        .is_some_and(crate::disclosure::Disclosure::is_open)
}

#[inline(never)]
fn resolve_items(
    s: &dyn ops::DiffOps,
    prepared: &PreparedDiff,
    gap_prefix: &str,
) -> (Option<Rc<[Item]>>, u64, usize) {
    let gaps = prepared.gaps();
    if gaps.is_empty() || s.expanded().none_touched() {
        return (None, 0, 0);
    }
    let patch_hash = prepared.rows_version();
    let mut open_count = 0usize;
    let mut expand_h = FxHasher::default();
    for g in gaps {
        if g.len > 0 && gap_is_open(s, gap_prefix, *g, patch_hash) {
            open_count += 1;
            g.index.hash(&mut expand_h);
        }
    }
    if open_count == 0 {
        return (None, 0, 0);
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
    (Some(Rc::from(items)), expand_h.finish() | 1, open_count)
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
pub(super) fn view<S: TimelineHost>(s: &S, p: &Pal, fd: Rc<FileDiff>, plain_add: bool, gap_prefix: &str, scope: u64, bottom_r: f32) -> El {
    let lang = language(&fd);
    let look = Look::new(p, &fd, plain_add, lang, s.assistive());
    let prepared = super::diff_cache::prepare(&fd, lang);
    let (expanded, expand_stamp, open_count) = resolve_items(s, &prepared, gap_prefix);
    let items: &[Item] = expanded.as_deref().unwrap_or_else(|| prepared.items());
    let card_key = StackRowKey::card_root(scope);
    let max_cols = max_unwrapped_cols(s.media_store().id(), scope, card_key.as_str(), &look);
    // Code reads left to right in any window: numbers and bars at the left.
    let mut out = col().key(card_key.as_str()).dir(rune::Direction::Ltr).w_full().fill(p.code_bg);
    if bottom_r > 0.0 { out = out.corners([0.0, 0.0, bottom_r, bottom_r]); }
    if items.len() > VIRTUAL {
        let (entries, gap_prefix) = if prepared.was_cached() {
            let patch_hash = prepared.rows_version();
            let is_open = |gi: usize| {
                prepared.gaps().get(gi).is_some_and(|&g| g.len > 0 && gap_is_open(s, gap_prefix, g, patch_hash))
            };
            let plan_key = PlanKey { expand_stamp, item_count: items.len(), max_cols };
            let weights = if max_cols > 0 && look.theme.has_weights() && prepared.has_syntax() {
                PlanWeights::Weighted { web_syntax_gen: rune_kit::syntax::web_ready_generation(), theme: &look.theme }
            } else {
                PlanWeights::Unweighted
            };
            let (cached_entries, cached_prefix) = super::diff_cache::lookup_plan(
                prepared.id(), &plan_key, weights, open_count, &is_open, gap_prefix,
            );
            let (entries, new_plan) = match cached_entries {
                Some(entries) => (entries, None),
                None => {
                    let open_gaps: Box<[usize]> = if open_count == 0 {
                        Box::default()
                    } else {
                        (0..prepared.gaps().len()).filter(|&gi| is_open(gi)).collect()
                    };
                    let entries: Rc<[DiffEntry]> = Rc::from(plan_entries(items, &fd, &prepared, &look.theme, max_cols));
                    let store = (plan_key, weights, open_gaps, Rc::clone(&entries));
                    (entries, Some(store))
                }
            };
            let (prefix, new_prefix) = match cached_prefix {
                Some(prefix) => (prefix, None),
                None => {
                    let prefix: Rc<str> = Rc::from(gap_prefix);
                    let store = Rc::clone(&prefix);
                    (prefix, Some(store))
                }
            };
            if new_plan.is_some() || new_prefix.is_some() {
                super::diff_cache::store_plan(prepared.id(), new_plan, new_prefix);
            }
            (entries, prefix)
        } else {
            (Rc::from(plan_entries(items, &fd, &prepared, &look.theme, max_cols)), Rc::from(gap_prefix))
        };
        if look.assistive { out = out.role("list").label_static(opencode_i18n::t!("rune.diff.label")); }
        let rows = VirtualItems { prepared, expanded, expand_stamp };
        return virtual_view::<S>(look, fd, rows, entries, max_cols, gap_prefix, scope, bottom_r, out);
    }
    let build_inline = || {
        let entries = plan_entries(items, &fd, &prepared, &look.theme, max_cols);
        let (patch_hash, last_idx) = (prepared.rows_version(), entries.len().saturating_sub(1));
        let mut inner = col().w_full();
        if look.assistive { inner = inner.role("list").label_static(opencode_i18n::t!("rune.diff.label")); }
        for (idx, entry) in entries.into_iter().enumerate() {
            let row_r = if idx == last_idx { bottom_r } else { 0.0 };
            match entry {
                DiffEntry::Band { start, len } => {
                    let key = StackRowKey::unscoped_band(items[start], len);
                    inner = inner.child(band_el(&look, &fd, &prepared, &items[start..start + len], row_r).key(key.as_str()));
                }
                DiffEntry::Single(item_idx) => {
                    let item = items[item_idx];
                    let key = StackRowKey::unscoped(item);
                    let row_el = match item {
                        Item::Separator(_) => look.separator_el(),
                        Item::Gap(gi) | Item::GapCollapse(gi) => {
                            let gap = prepared.gaps()[gi];
                            look.gap_el::<S>(gap, gap_key_for(gap_prefix, gap, patch_hash), matches!(item, Item::GapCollapse(_)))
                        }
                        Item::GapLine(gi, off) => {
                            let gap = prepared.gaps()[gi];
                            let (old_no, new_no) = (gap.old_start.saturating_add(off as u32), gap.new_start.saturating_add(off as u32));
                            let highlights = prepared.gap_line_highlights(gi, &fd, off);
                            look.context_line_el(fd.context_line(old_no, new_no).unwrap_or(""), Some(new_no), highlights)
                        }
                        Item::Line(hi, li) => {
                            let h = &fd.hunks[hi];
                            let highlights = prepared.hunk_line_highlights(hi, h, li);
                            look.line_el(&h.lines[li], highlights, row_r)
                        }
                    };
                    let row_el = if row_r > 0.0 && !matches!(item, Item::Line(..)) { row_el.corners([0.0, 0.0, row_r, row_r]) } else { row_el };
                    inner = inner.child(row_el.key(key.as_str()));
                }
            }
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
        let ver = (prepared.id(), expand_stamp, mh.finish(), look.pal_stamp, look.plain_add, look.assistive, max_cols, opencode_i18n::locale().id(), gap_prefix, bottom_r.to_bits());
        out.child(rune::memo(bk.as_str(), ver, build_inline))
    } else { out.child(build_inline()) }
}

/// [`view`]'s rows and coalesced bands built by index, reused across view rebuilds via
/// [`PreparedDiff`]. Virtual row and band keys emit directly from static ASCII tables or stack
/// `StackRowKey` buffers without per-row heap allocation, while `rune::memo` IDs stay per-card
/// scoped via `StackRowKey`.
#[allow(clippy::too_many_arguments)]
fn virtual_view<S: TimelineHost>(look: Look, fd: Rc<FileDiff>, rows: VirtualItems, entries: Rc<[DiffEntry]>, max_cols: usize, gap_prefix: Rc<str>, scope: u64, bottom_r: f32, out: El) -> El {
    let count = entries.len();
    let last_idx = count.saturating_sub(1);
    let patch_hash = rows.prepared.rows_version();
    let a11y_locale = look.assistive.then(|| opencode_i18n::locale().id());
    let version = (patch_hash, scope, rows.expand_stamp, look.assistive, a11y_locale, max_cols, bottom_r.to_bits());
    let prepared_id = rows.prepared.id();
    let memoize_rows = rows.prepared.was_cached();
    let keys_prepared = Arc::clone(&rows.prepared);
    let keys_expanded = rows.expanded.clone();
    let keys_entries = Rc::clone(&entries);
    let heights_entries = Rc::clone(&entries);
    out.growth(rune::GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            ROW,
            move |_: &S, i, emit| {
                let items = keys_expanded.as_deref().unwrap_or_else(|| keys_prepared.items());
                match keys_entries[i] {
                    DiffEntry::Single(idx) => {
                        let item = items[idx];
                        if let Some(key) = super::diff_cache::static_virtual_row_key(&keys_prepared, item) {
                            emit(&key);
                        } else {
                            let key = StackRowKey::unscoped(item);
                            emit(key.as_str());
                        }
                    }
                    DiffEntry::Band { start, len } => {
                        let key = StackRowKey::unscoped_band(items[start], len);
                        emit(key.as_str());
                    }
                }
            },
            move |_: &S, i| {
                let items = rows.slice();
                let row_r = if i == last_idx { bottom_r } else { 0.0 };
                match entries[i] {
                    DiffEntry::Band { start, len } if memoize_rows => {
                        let slice = &items[start..start + len];
                        let key = StackRowKey::scoped_band(scope, slice[0], len);
                        let bh = band_memo_hash(slice, &fd, &rows.prepared);
                        rune::memo(key.as_str(), (prepared_id, start, len, bh, look.pal_stamp, look.plain_add, max_cols, row_r.to_bits()), || {
                            band_el(&look, &fd, &rows.prepared, slice, row_r)
                        })
                    }
                    DiffEntry::Band { start, len } => band_el(&look, &fd, &rows.prepared, &items[start..start + len], row_r),
                    DiffEntry::Single(idx) => {
                        let item = items[idx];
                        let round_non_line = |el: El| if row_r > 0.0 { el.corners([0.0, 0.0, row_r, row_r]) } else { el };
                        match item {
                            Item::Separator(hi) if memoize_rows => {
                                let key = StackRowKey::scoped(scope, item);
                                rune::memo(key.as_str(), (prepared_id, hi, look.pal_stamp, row_r.to_bits()), || round_non_line(look.separator_el()))
                            }
                            Item::Separator(_) => round_non_line(look.separator_el()),
                            Item::Gap(gi) | Item::GapCollapse(gi) if memoize_rows => {
                                let (expanded, gap) = (matches!(item, Item::GapCollapse(_)), rows.prepared.gaps()[gi]);
                                let (key, locale) = (StackRowKey::scoped(scope, item), opencode_i18n::locale().id());
                                rune::memo(key.as_str(), (prepared_id, gi, gap, expanded, look.pal_stamp, locale, &*gap_prefix, row_r.to_bits()), || {
                                    round_non_line(look.gap_el::<S>(gap, gap_key_for(&gap_prefix, gap, patch_hash), expanded))
                                })
                            }
                            Item::Gap(gi) | Item::GapCollapse(gi) => {
                                let gap = rows.prepared.gaps()[gi];
                                round_non_line(look.gap_el::<S>(gap, gap_key_for(&gap_prefix, gap, patch_hash), matches!(item, Item::GapCollapse(_))))
                            }
                            Item::GapLine(gi, off) if memoize_rows => {
                                let gap = rows.prepared.gaps()[gi];
                                let (old_no, new_no) = (gap.old_start.saturating_add(off as u32), gap.new_start.saturating_add(off as u32));
                                let key = StackRowKey::scoped(scope, item);
                                rune::memo(key.as_str(), (prepared_id, gi, off, look.pal_stamp, look.assistive, a11y_locale, new_no, row_r.to_bits()), || {
                                    let highlights = rows.prepared.gap_line_highlights(gi, &fd, off);
                                    round_non_line(look.context_line_el(fd.context_line(old_no, new_no).unwrap_or(""), Some(new_no), highlights))
                                })
                            }
                            Item::GapLine(gi, off) => {
                                let gap = rows.prepared.gaps()[gi];
                                let (old_no, new_no) = (gap.old_start.saturating_add(off as u32), gap.new_start.saturating_add(off as u32));
                                let highlights = rows.prepared.gap_line_highlights(gi, &fd, off);
                                round_non_line(look.context_line_el(fd.context_line(old_no, new_no).unwrap_or(""), Some(new_no), highlights))
                            }
                            Item::Line(hi, li) if memoize_rows => {
                                let (h, l) = (&fd.hunks[hi], &fd.hunks[hi].lines[li]);
                                let number = if l.kind == LineKind::Removed { l.old } else { l.new };
                                let key = StackRowKey::scoped(scope, item);
                                rune::memo(key.as_str(), (prepared_id, hi, li, look.pal_stamp, look.plain_add, look.assistive, a11y_locale, number, l.changes.as_slice(), row_r.to_bits()), || {
                                    let highlights = rows.prepared.hunk_line_highlights(hi, h, li);
                                    look.line_el(l, highlights, row_r)
                                })
                            }
                            Item::Line(hi, li) => {
                                let h = &fd.hunks[hi];
                                let highlights = rows.prepared.hunk_line_highlights(hi, h, li);
                                look.line_el(&h.lines[li], highlights, row_r)
                            }
                        }
                    }
                }
            },
        )
        .virtual_rows_version(version)
        .virtual_row_heights(move |_: &S, i| match heights_entries[i] {
            DiffEntry::Band { len, .. } => Some(len as f32 * ROW),
            DiffEntry::Single(_) => None,
        })
        .virtual_row_heights_version(version)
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
