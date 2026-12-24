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

use rune::{El, Icon, Span, Tx, el, icon, row, text};
use rune_kit::diff::{FileDiff, Line, LineKind};
use rune_kit::syntax::{Highlight, SyntaxTheme};
use rustc_hash::FxHasher;

mod band;
mod keys;
mod render;

pub(super) use band::{DiffEntry, clear_on_rest};
use band::{is_color_span_eligible, single_line_color_text};
use keys::{StackRowKey, fmt_line_no};
use super::diff_cache::{DiffLineHighlights, GapSpan, Item, PreparedDiff, file_gaps};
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
            let s: Cow<'static, str> = if hidden == 1 {
                Cow::Borrowed("Hide 1 unchanged line")
            } else {
                Cow::Owned(format!("Hide {hidden} unchanged lines"))
            };
            let words = text(s.as_ref());
            (words, s, &COLLAPSE_GAP)
        } else {
            let s: Cow<'static, str> = if hidden == 1 {
                Cow::Borrowed("… 1 unchanged line")
            } else {
                Cow::Owned(format!("… {hidden} unchanged lines"))
            };
            (text(s), Cow::Owned(opencode_i18n::t!("rune.diff.showHidden", count = hidden)), &EXPAND_GAP)
        };
        let btn = row()
            .w_full()
            .h(ROW)
            .center_y()
            .fill(p.diff.separator)
            .hover(p.diff.hover)
            .role("button");
        let btn = match a11y {
            Cow::Borrowed(s) => btn.label_static(s),
            Cow::Owned(s) => btn.label(s),
        };
        btn.expanded(expanded)
            .focus_default(p)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant(); let sid = s.active_session_id().map(str::to_owned);
                if expanded { s.expanded_mut().remove_for(sid.as_deref(), &gap_key); } else { s.expanded_mut().insert_for(sid.as_deref(), gap_key.clone()); }
            })
            .child(row().key("n").w(self.numbers).h(ROW).center().child(icon(glyph, 14.0).color(p.faint)))
            .child(shown.key("words").font(UI.lh(ROW)).color(p.faint).pl(2.0 * self.ch).pr(self.ch))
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
        fn assistive(&self) -> bool;
        fn media_store_id(&self) -> u64;
        fn set_tail_group(&self, session: &str, group: &str, skip: usize, rise: u64, first_key: String);
    }

    const _: Option<&dyn DiffOps> = None;

    impl<S: TimelineHost> DiffOps for S {
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn assistive(&self) -> bool { <S as TimelineHost>::assistive(self) }
        fn media_store_id(&self) -> u64 { <S as TimelineHost>::media_store(self).id() }
        fn set_tail_group(&self, session: &str, group: &str, skip: usize, rise: u64, first_key: String) {
            <S as TimelineHost>::ends(self).recall.marks(session).set_tail_group(session, group, skip, rise, &[first_key]);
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

#[derive(Clone, Copy, Default)]
pub(super) struct DiffTail<'a> {
    pub(super) keep: Option<usize>,
    pub(super) settling: bool,
    pub(super) active: bool,
    pub(super) session: &'a str,
    pub(super) disc_key: &'a str,
    pub(super) rise: u64,
}

pub(super) fn item_count(fd: &FileDiff) -> usize {
    diff_cache::prepare(fd, language(fd)).items().len()
}

/// `fd`'s hunks, each line on its own row; pass `plain_add = true` for newly created files
/// (`timeline-next.css:89-96`) so code reads plain without green addition washes, `gap_prefix`
/// scoping expandable unchanged-line disclosures under the enclosing file card, and a per-card
/// `scope` identifying this mounted diff instance so virtualized row memos never collide across
/// cards sharing a [`PreparedDiff`].
#[inline]
pub(super) fn view<S: TimelineHost>(s: &S, p: &Pal, fd: Rc<FileDiff>, plain_add: bool, gap_prefix: &str, scope: u64, bottom_r: f32) -> El {
    view_tail(s, p, fd, plain_add, gap_prefix, scope, bottom_r, DiffTail::default())
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn view_tail<S: TimelineHost>(
    s: &S, p: &Pal, fd: Rc<FileDiff>, plain_add: bool, gap_prefix: &str, scope: u64, bottom_r: f32, tail: DiffTail<'_>,
) -> El {
    render::view_inner(
        s, p, fd, gap_prefix, (plain_add, scope, bottom_r), tail,
        &|look, gap, key, expanded| look.gap_el::<S>(gap, key, expanded),
        &virtual_view::<S>,
    )
}

#[inline]
fn virtual_view<S: TimelineHost>(a: render::VirtualViewArgs) -> El {
    let render::VirtualViewArgs { look, fd, rows, entries, max_cols, gap_prefix, scope, bottom_r, skip_entries, sight, out } = a;
    let total = entries.len();
    let count = total.saturating_sub(skip_entries);
    let patch_hash = rows.prepared.rows_version();
    let a11y_locale = look.assistive.then(|| opencode_i18n::locale().id());
    let version = (patch_hash, scope, rows.expand_stamp, look.assistive, a11y_locale, max_cols, bottom_r.to_bits(), skip_entries);
    let cfg = render::VirtualRowCfg {
        last_idx: total.saturating_sub(1),
        patch_hash,
        a11y_locale,
        prepared_id: rows.prepared.id(),
        memoize_rows: rows.prepared.was_cached(),
        max_cols,
        scope,
        bottom_r,
    };
    let (keys_prepared, keys_expanded, keys_entries, heights_entries) =
        (Arc::clone(&rows.prepared), rows.expanded.clone(), Rc::clone(&entries), Rc::clone(&entries));
    let (vis_prepared, vis_expanded, vis_entries) =
        (Arc::clone(&rows.prepared), rows.expanded.clone(), Rc::clone(&entries));
    let memoize_rows = rows.prepared.was_cached();
    let list = out.growth(rune::GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            ROW,
            move |_: &S, i, emit| render::emit_virtual_key(&keys_prepared, keys_expanded.as_deref(), &keys_entries, skip_entries + i, emit),
            move |_: &S, i| render::build_virtual_row(
                &render::VirtualRowCtx { look: &look, fd: &fd, rows: &rows, entries: &entries, gap_prefix: &gap_prefix, cfg },
                skip_entries + i,
                &|l, g, k, e| l.gap_el::<S>(g, k, e),
            ),
        )
        .virtual_rows_version(version)
        .virtual_row_heights(move |_: &S, i| match heights_entries[skip_entries + i] {
            DiffEntry::Band { len, .. } => Some(len as f32 * ROW),
            DiffEntry::Single(_) => None,
        })
        .virtual_row_heights_version(version)
        .virtual_overscan(0.25, 0.125);
    match sight {
        Some((sight_session, sight_group)) => list.on_visible_rows_detail(move |s: &mut S, visible: rune::VisibleRows| {
            let items = vis_expanded.as_deref().unwrap_or_else(|| vis_prepared.items());
            <S as TimelineHost>::ends(s).recall.marks(&sight_session).set_tail_visible_index(
                &sight_session,
                &sight_group,
                &visible,
                |idx| {
                    let mut row_key = StackRowKey::new();
                    match vis_entries.get(skip_entries + idx).copied() {
                        Some(DiffEntry::Single(item_idx)) => {
                            let item = items[item_idx];
                            if memoize_rows {
                                row_key = StackRowKey::scoped(scope, item);
                            } else if !diff_cache::with_virtual_row_key(&vis_prepared, item, |k| row_key.push_bytes(k.as_bytes())) {
                                row_key = StackRowKey::unscoped(item);
                            }
                        }
                        Some(DiffEntry::Band { start, len }) => {
                            row_key = if memoize_rows {
                                StackRowKey::scoped_band(scope, items[start], len)
                            } else {
                                StackRowKey::unscoped_band(items[start], len)
                            };
                        }
                        None => {}
                    }
                    let card = StackRowKey::card_root(scope);
                    [card.as_str(), "/", row_key.as_str()].concat()
                },
            );
            false
        }),
        None => list,
    }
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
