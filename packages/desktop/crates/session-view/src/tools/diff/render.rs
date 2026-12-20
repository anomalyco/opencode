//! Non-generic inline and virtual diff row builders outlined from [`super`].

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{El, col};
use rune_kit::diff::{FileDiff, LineKind};
use rustc_hash::FxHasher;

use super::band::{DiffEntry, band_el, band_memo_hash, max_unwrapped_cols, plan_entries};
use super::keys::StackRowKey;
use super::ops::DiffOps;
use super::{Look, VIRTUAL, VirtualItems, gap_is_open, gap_key_for, language, resolve_items};
use super::super::diff_cache::{self, GapSpan, Item, PlanKey, PlanWeights, PreparedDiff};
use crate::palette::Pal;

pub(super) struct VirtualViewArgs {
    pub(super) look: Look,
    pub(super) fd: Rc<FileDiff>,
    pub(super) rows: VirtualItems,
    pub(super) entries: Rc<[DiffEntry]>,
    pub(super) max_cols: usize,
    pub(super) gap_prefix: Rc<str>,
    pub(super) scope: u64,
    pub(super) bottom_r: f32,
    pub(super) out: El,
}

#[derive(Clone, Copy)]
pub(super) struct VirtualRowCfg {
    pub(super) last_idx: usize,
    pub(super) patch_hash: u64,
    pub(super) a11y_locale: Option<&'static str>,
    pub(super) prepared_id: u64,
    pub(super) memoize_rows: bool,
    pub(super) max_cols: usize,
    pub(super) scope: u64,
    pub(super) bottom_r: f32,
}

pub(super) struct VirtualRowCtx<'a> {
    pub(super) look: &'a Look,
    pub(super) fd: &'a FileDiff,
    pub(super) rows: &'a VirtualItems,
    pub(super) entries: &'a [DiffEntry],
    pub(super) gap_prefix: &'a str,
    pub(super) cfg: VirtualRowCfg,
}

type GapElFn = dyn Fn(&Look, GapSpan, String, bool) -> El;

#[inline(never)]
pub(super) fn view_inner(
    s: &dyn DiffOps,
    p: &Pal,
    fd: Rc<FileDiff>,
    gap_prefix: &str,
    (plain_add, scope, bottom_r): (bool, u64, f32),
    gap_el: &GapElFn,
    build_virtual: &dyn Fn(VirtualViewArgs) -> El,
) -> El {
    let lang = language(&fd);
    let look = Look::new(p, &fd, plain_add, lang, s.assistive());
    let prepared = diff_cache::prepare(&fd, lang);
    let (expanded, expand_stamp, open_count) = resolve_items(s, &prepared, gap_prefix);
    let items: &[Item] = expanded.as_deref().unwrap_or_else(|| prepared.items());
    let card_key = StackRowKey::card_root(scope);
    let max_cols = max_unwrapped_cols(s.media_store_id(), scope, card_key.as_str(), &look);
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
            let (cached_entries, cached_prefix) = diff_cache::lookup_plan(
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
                diff_cache::store_plan(prepared.id(), new_plan, new_prefix);
            }
            (entries, prefix)
        } else {
            (Rc::from(plan_entries(items, &fd, &prepared, &look.theme, max_cols)), Rc::from(gap_prefix))
        };
        if look.assistive { out = out.role("list").label_static(opencode_i18n::t!("rune.diff.label")); }
        let rows = VirtualItems { prepared, expanded, expand_stamp };
        return build_virtual(VirtualViewArgs { look, fd, rows, entries, max_cols, gap_prefix, scope, bottom_r, out });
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
                            gap_el(&look, gap, gap_key_for(gap_prefix, gap, patch_hash), matches!(item, Item::GapCollapse(_)))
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

#[inline(never)]
pub(super) fn emit_virtual_key(
    prepared: &PreparedDiff,
    expanded: Option<&[Item]>,
    entries: &[DiffEntry],
    i: usize,
    emit: &mut dyn FnMut(&str),
) {
    let items = expanded.unwrap_or_else(|| prepared.items());
    match entries[i] {
        DiffEntry::Single(idx) => {
            let item = items[idx];
            if let Some(key) = diff_cache::static_virtual_row_key(prepared, item) {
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
}

#[inline(never)]
pub(super) fn build_virtual_row(c: &VirtualRowCtx<'_>, i: usize, gap_el: &GapElFn) -> El {
    let VirtualRowCfg { last_idx, patch_hash, a11y_locale, prepared_id, memoize_rows, max_cols, scope, bottom_r } = c.cfg;
    let (look, fd, rows, gap_prefix) = (c.look, c.fd, c.rows, c.gap_prefix);
    let items = rows.slice();
    let row_r = if i == last_idx { bottom_r } else { 0.0 };
    match c.entries[i] {
        DiffEntry::Band { start, len } if memoize_rows => {
            let slice = &items[start..start + len];
            let key = StackRowKey::scoped_band(scope, slice[0], len);
            let bh = band_memo_hash(slice, fd, &rows.prepared);
            rune::memo(key.as_str(), (prepared_id, start, len, bh, look.pal_stamp, look.plain_add, max_cols, row_r.to_bits()), || {
                band_el(look, fd, &rows.prepared, slice, row_r)
            })
        }
        DiffEntry::Band { start, len } => band_el(look, fd, &rows.prepared, &items[start..start + len], row_r),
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
                    rune::memo(key.as_str(), (prepared_id, gi, gap, expanded, look.pal_stamp, locale, gap_prefix, row_r.to_bits()), || {
                        round_non_line(gap_el(look, gap, gap_key_for(gap_prefix, gap, patch_hash), expanded))
                    })
                }
                Item::Gap(gi) | Item::GapCollapse(gi) => {
                    let gap = rows.prepared.gaps()[gi];
                    round_non_line(gap_el(look, gap, gap_key_for(gap_prefix, gap, patch_hash), matches!(item, Item::GapCollapse(_))))
                }
                Item::GapLine(gi, off) if memoize_rows => {
                    let gap = rows.prepared.gaps()[gi];
                    let (old_no, new_no) = (gap.old_start.saturating_add(off as u32), gap.new_start.saturating_add(off as u32));
                    let key = StackRowKey::scoped(scope, item);
                    rune::memo(key.as_str(), (prepared_id, gi, off, look.pal_stamp, look.assistive, a11y_locale, new_no, row_r.to_bits()), || {
                        let highlights = rows.prepared.gap_line_highlights(gi, fd, off);
                        round_non_line(look.context_line_el(fd.context_line(old_no, new_no).unwrap_or(""), Some(new_no), highlights))
                    })
                }
                Item::GapLine(gi, off) => {
                    let gap = rows.prepared.gaps()[gi];
                    let (old_no, new_no) = (gap.old_start.saturating_add(off as u32), gap.new_start.saturating_add(off as u32));
                    let highlights = rows.prepared.gap_line_highlights(gi, fd, off);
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
}
