//! Non-generic inline and virtual diff row builders outlined from [`super`].

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{El, col};
use rune_kit::diff::{FileDiff, LineKind};
use rustc_hash::FxHasher;

use super::band::{DiffEntry, band_el, band_memo_hash, max_unwrapped_cols, plan_entries};
use super::keys::StackRowKey;
use super::ops::DiffOps;
use super::{DiffTail, Look, ROW, VIRTUAL, VirtualItems, gap_is_open, gap_key_for, language, resolve_items};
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
    pub(super) skip_entries: usize,
    pub(super) sight: Option<(Rc<str>, Rc<str>)>,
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
#[allow(clippy::too_many_arguments)]
pub(super) fn view_inner(
    s: &dyn DiffOps,
    p: &Pal,
    fd: Rc<FileDiff>,
    gap_prefix: &str,
    opts: (bool, u64, f32),
    tail: DiffTail<'_>,
    gap_el: &GapElFn,
    build_virtual: &dyn Fn(VirtualViewArgs) -> El,
) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        view_inner_impl(s, p, fd, gap_prefix, opts, tail, gap_el, build_virtual)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        split_bridge::view_inner(s, p, fd, gap_prefix, opts, tail, gap_el, build_virtual)
    }
}

fn tail_skip_entries(entries: &[DiffEntry], keep: Option<usize>) -> usize {
    let Some(keep) = keep.filter(|&k| k > 0) else {
        return 0;
    };
    let mut acc = 0usize;
    let mut start = entries.len();
    while start > 0 && acc < keep {
        start -= 1;
        acc += match entries[start] {
            DiffEntry::Band { len, .. } => len,
            DiffEntry::Single(_) => 1,
        };
    }
    start
}

fn tail_rows(entries: &[DiffEntry], skip_entries: usize) -> usize {
    entries[skip_entries..].iter().map(|e| match e {
        DiffEntry::Band { len, .. } => *len,
        DiffEntry::Single(_) => 1,
    }).sum()
}

fn entry_first_path(
    card_key: &str,
    scope: u64,
    prepared: &PreparedDiff,
    items: &[Item],
    entry: DiffEntry,
) -> String {
    let mut row_key = StackRowKey::new();
    let memoize = prepared.was_cached();
    match entry {
        DiffEntry::Single(item_idx) => {
            let item = items[item_idx];
            if memoize {
                row_key = StackRowKey::scoped(scope, item);
            } else if !diff_cache::with_virtual_row_key(prepared, item, &mut |k: &str| row_key.push_bytes(k.as_bytes())) {
                row_key = StackRowKey::unscoped(item);
            }
        }
        DiffEntry::Band { start, len } => {
            row_key = if memoize {
                StackRowKey::scoped_band(scope, items[start], len)
            } else {
                StackRowKey::unscoped_band(items[start], len)
            };
        }
    }
    [card_key, "/", row_key.as_str()].concat()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn view_inner_impl(
    s: &dyn DiffOps,
    p: &Pal,
    fd: Rc<FileDiff>,
    gap_prefix: &str,
    (plain_add, scope, bottom_r): (bool, u64, f32),
    tail: DiffTail<'_>,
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
    if tail.settling { out = out.instant_changes(); }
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
        let skip_entries = tail_skip_entries(&entries, tail.keep);
        let sight = if tail.active && skip_entries > 0 && let Some(&first_entry) = entries.get(skip_entries) {
            let first_path = entry_first_path(card_key.as_str(), scope, &prepared, items, first_entry);
            s.set_tail_group(tail.session, tail.disc_key, skip_entries, tail.rise, first_path);
            Some((Rc::from(tail.session), Rc::from(tail.disc_key)))
        } else {
            None
        };
        if look.assistive { out = out.role("list").label_static(opencode_i18n::t!("rune.diff.label")); }
        if tail.keep.is_some() {
            let shift = if !tail.active && skip_entries > 0 {
                -(tail_rows(&entries, skip_entries) as f32 * ROW)
            } else {
                0.0
            };
            out = out.offset(0.0, shift).offset_motion(rune::Anim::INSTANT);
        }
        let rows = VirtualItems { prepared, expanded, expand_stamp };
        return build_virtual(VirtualViewArgs { look, fd, rows, entries, max_cols, gap_prefix, scope, bottom_r, skip_entries, sight, out });
    }
    let entries = plan_entries(items, &fd, &prepared, &look.theme, max_cols);
    let skip_entries = tail_skip_entries(&entries, tail.keep);
    let mut bk = StackRowKey::new();
    if prepared.was_cached() {
        bk.push_bytes(b"d");
        bk.push_hex(scope);
        bk.push_bytes(b"-b");
    }
    if tail.active && skip_entries > 0 && let Some(&first_entry) = entries.get(skip_entries) {
        let first_key = match first_entry {
            DiffEntry::Band { start, len } => StackRowKey::unscoped_band(items[start], len),
            DiffEntry::Single(item_idx) => StackRowKey::unscoped(items[item_idx]),
        };
        let path = if prepared.was_cached() {
            [card_key.as_str(), "/", bk.as_str(), "/", first_key.as_str()].concat()
        } else {
            [card_key.as_str(), "/", first_key.as_str()].concat()
        };
        s.set_tail_group(tail.session, tail.disc_key, skip_entries, tail.rise, path);
    }
    let closing_shift = if !tail.active && skip_entries > 0 { -(tail_rows(&entries, skip_entries) as f32 * ROW) } else { 0.0 };
    let build_inline = || {
        let (patch_hash, last_idx) = (prepared.rows_version(), entries.len().saturating_sub(1));
        let mut inner = col().w_full();
        if look.assistive { inner = inner.role("list").label_static(opencode_i18n::t!("rune.diff.label")); }
        for (rel_idx, entry) in entries.into_iter().skip(skip_entries).enumerate() {
            let idx = skip_entries + rel_idx;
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
    let out = if tail.keep.is_some() {
        out.offset(0.0, closing_shift).offset_motion(rune::Anim::INSTANT)
    } else {
        out
    };
    if prepared.was_cached() {
        let (mut mh, gaps) = (FxHasher::default(), prepared.gaps());
        for &item in items {
            match item {
                Item::Line(hi, li) => { let l = &fd.hunks[hi].lines[li]; (0u8, hi, li, if l.kind == LineKind::Removed { l.old } else { l.new }, l.changes.as_slice()).hash(&mut mh); }
                Item::Gap(gi) | Item::GapCollapse(gi) => (1u8, gi, gaps[gi]).hash(&mut mh),
                Item::GapLine(gi, off) => (2u8, gi, off, gaps[gi].new_start.saturating_add(off as u32)).hash(&mut mh),
                Item::Separator(hi) => (3u8, hi).hash(&mut mh),
            }
        }
        let ver = (prepared.id(), expand_stamp, mh.finish(), look.pal_stamp, look.plain_add, look.assistive, max_cols, opencode_i18n::locale().id(), gap_prefix, bottom_r.to_bits(), skip_entries);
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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        emit_virtual_key_impl(prepared, expanded, entries, i, emit);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        split_bridge::emit_virtual_key(prepared, expanded, entries, i, emit);
    }
}

#[inline(never)]
fn emit_virtual_key_impl(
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
            if !diff_cache::with_virtual_row_key(prepared, item, emit) {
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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        build_virtual_row_impl(c, i, gap_el)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        split_bridge::build_virtual_row(c, i, gap_el)
    }
}

#[inline(never)]
fn build_virtual_row_impl(c: &VirtualRowCtx<'_>, i: usize, gap_el: &GapElFn) -> El {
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

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::cell::Cell;
    use std::rc::Rc;

    use rune::{El, col, el, row, text};
    use rune_kit::diff::FileDiff;

    use super::super::DiffTail;
    use super::super::ROW;
    use super::super::band::DiffEntry;
    use super::super::ops::DiffOps;
    use super::super::super::diff_cache::{Item, PreparedDiff, file_gaps};
    use super::{
        GapElFn, VirtualRowCtx, VirtualViewArgs, build_virtual_row_impl, emit_virtual_key_impl,
        view_inner_impl,
    };
    use crate::diagram::DetailsSplitBridge;
    use crate::palette::Pal;
    use crate::style::UI;
    use crate::turn_diff::{
        DiffRenderLoadState, load_state, mark_deferred, recovery_button, request_load,
        subscribe_ready,
    };

    #[derive(Clone, Copy)]
    struct DiffRenderHooks {
        #[allow(clippy::type_complexity)]
        view_inner: fn(
            &dyn DiffOps,
            &Pal,
            Rc<FileDiff>,
            &str,
            (bool, u64, f32),
            DiffTail<'_>,
            &GapElFn,
            &dyn Fn(VirtualViewArgs) -> El,
        ) -> El,
        #[allow(clippy::type_complexity)]
        emit_virtual_key:
            fn(&PreparedDiff, Option<&[Item]>, &[DiffEntry], usize, &mut dyn FnMut(&str)),
        build_virtual_row: fn(&VirtualRowCtx<'_>, usize, &GapElFn) -> El,
    }

    thread_local! {
        static HOOKS: Cell<Option<DiffRenderHooks>> = const { Cell::new(None) };
    }

    impl DetailsSplitBridge {
        #[doc(hidden)]
        pub fn install_diff_render_hooks() {
            HOOKS.set(Some(DiffRenderHooks {
                view_inner: view_inner_impl,
                emit_virtual_key: emit_virtual_key_impl,
                build_virtual_row: build_virtual_row_impl,
            }));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn view_inner(
        s: &dyn DiffOps,
        p: &Pal,
        fd: Rc<FileDiff>,
        gap_prefix: &str,
        opts: (bool, u64, f32),
        tail: DiffTail<'_>,
        gap_el: &GapElFn,
        build_virtual: &dyn Fn(VirtualViewArgs) -> El,
    ) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.view_inner)(s, p, fd, gap_prefix, opts, tail, gap_el, build_virtual);
        }
        unloaded_view(p, &fd, opts.1, opts.2, s.assistive())
    }

    pub(super) fn emit_virtual_key(
        prepared: &PreparedDiff,
        expanded: Option<&[Item]>,
        entries: &[DiffEntry],
        i: usize,
        emit: &mut dyn FnMut(&str),
    ) {
        if let Some(h) = HOOKS.get() {
            (h.emit_virtual_key)(prepared, expanded, entries, i, emit);
        }
    }

    pub(super) fn build_virtual_row(c: &VirtualRowCtx<'_>, i: usize, gap_el: &GapElFn) -> El {
        HOOKS.get().map_or_else(col, |h| (h.build_virtual_row)(c, i, gap_el))
    }

    fn format_hex_key<'a>(prefix: &[u8], mut n: u64, buf: &'a mut [u8; 32]) -> &'a str {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut len = prefix.len().min(buf.len());
        buf[..len].copy_from_slice(&prefix[..len]);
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
        let digits = &tmp[i..];
        let take = digits.len().min(buf.len() - len);
        buf[len..len + take].copy_from_slice(&digits[..take]);
        len += take;
        std::str::from_utf8(&buf[..len]).unwrap_or("")
    }

    fn unloaded_view(p: &Pal, fd: &FileDiff, scope: u64, bottom_r: f32, assistive: bool) -> El {
        let mut card_buf = [0u8; 32];
        let card_key = format_hex_key(b"diff-", scope, &mut card_buf);
        if fd.hunks.is_empty() {
            let mut out = col().key(card_key).dir(rune::Direction::Ltr).w_full().fill(p.code_bg);
            if bottom_r > 0.0 {
                out = out.corners([0.0, 0.0, bottom_r, bottom_r]);
            }
            if assistive {
                out = out.role("list").label_static(opencode_i18n::t!("rune.diff.label"));
            }
            return out;
        }
        let lines: usize = fd.hunks.iter().map(|h| h.lines.len()).sum();
        let gaps = file_gaps(fd);
        let separators = if gaps.is_empty() {
            fd.hunks.len().saturating_sub(1)
        } else {
            gaps.iter().filter(|g| g.len > 0).count()
        };
        let est_rows = lines.saturating_add(separators).max(1);
        mark_deferred();
        request_load();
        let state = load_state();
        let mut reg_buf = [0u8; 32];
        let reg_key = format_hex_key(b"dr-view-", scope, &mut reg_buf);
        let inputs = (
            p.theme,
            p.generation,
            p.dark,
            opencode_i18n::locale().id(),
            opencode_i18n::direction() as u8,
            est_rows,
            bottom_r.to_bits(),
            assistive,
            state,
        );
        let inner = rune::region_with(reg_key, inputs, || {
            subscribe_ready();
            unloaded_diff_face(p, est_rows, bottom_r, assistive, state)
        });
        col().key(card_key).w_full().child(inner)
    }

    fn unloaded_diff_face(
        p: &Pal,
        est_rows: usize,
        bottom_r: f32,
        assistive: bool,
        state: DiffRenderLoadState,
    ) -> El {
        let mut header = row()
            .key("hdr")
            .w_full()
            .h(ROW)
            .px(12.0)
            .gap(8.0)
            .center_y()
            .child(text(opencode_i18n::t!("rune.diff.label")).key("title").font(UI).color(p.muted));
        let failed = matches!(state, DiffRenderLoadState::Failed { .. });
        header = match state {
            DiffRenderLoadState::Failed { stale } => header
                .child(
                    text(opencode_i18n::t!("ui.sessionTurn.diffs.failed"))
                        .key("status")
                        .font(UI)
                        .color(p.faint)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(rune::spacer())
                .child(recovery_button(p, stale).key("action")),
            DiffRenderLoadState::Idle | DiffRenderLoadState::Loading | DiffRenderLoadState::Ready => header
                .child(text(opencode_i18n::t!("common.loading")).key("status").font(UI).color(p.faint)),
        };
        let min_h = if failed { ROW } else { (est_rows as f32) * ROW };
        let mut out = col().w_full().min_h(min_h).fill(p.code_bg).child(header);
        if !failed {
            const BARS: [(&str, f32); 5] = [
                ("sk-0", 220.0),
                ("sk-1", 300.0),
                ("sk-2", 160.0),
                ("sk-3", 260.0),
                ("sk-4", 190.0),
            ];
            let bar_color = p.text.alpha(if p.dark { 0.058 } else { 0.065 });
            for &(key, w) in BARS.iter().take(est_rows.saturating_sub(1)) {
                out = out.child(
                    row()
                        .key(key)
                        .w_full()
                        .h(ROW)
                        .px(12.0)
                        .center_y()
                        .child(el().w(w).shrink().min_w(0.0).h(10.0).radius(4.0).fill(bar_color)),
                );
            }
        }
        if assistive {
            out = out.role("list").label_static(opencode_i18n::t!("rune.diff.label"));
        }
        if bottom_r > 0.0 {
            out = out.corners([0.0, 0.0, bottom_r, bottom_r]);
        }
        out
    }
}
