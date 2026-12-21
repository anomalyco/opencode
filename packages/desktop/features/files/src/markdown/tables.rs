//! Row-level virtualization for tall GFM tables (`rune#6515`) inside Files Markdown (`scroll_wide == false`).
//!
//! Splits top-level `Block::Table` nodes with at least [`MIN_SPLIT_TABLE_BODY_ROWS`] body rows
//! across the document's single `El::virtual_rows` stack (ordinal `0` = header + top frame,
//! ordinals `1..=N` = body rows) while caching one compiled [`TablePlan`] per visible table on
//! [`super::cache::VirtualSlot`].

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::style::{markdown_mark, markdown_style};
use rune::{Direction, El, el};
use rune_kit::Markdown;
use rune_kit::markdown::TablePlan;
use rustc_hash::FxHashMap;

use super::index::{FLAG_HAS_MATH, RowEntry, VirtualDoc, decode_dir_flag, uses_ref_defs_flag};
use super::configure_markdown_slice;
use crate::FilesHost;

/// Minimum body-row count for splitting a top-level GFM table across virtual rows.
pub(super) const MIN_SPLIT_TABLE_BODY_ROWS: usize = 16;

/// Conservative unmeasured header-row height in points before [`TablePlan`] layout settles.
pub(super) const TABLE_HEADER_MIN_H: f32 = 36.0;
/// Conservative unmeasured body-row height in points before [`TablePlan`] estimates/layout settle.
pub(super) const TABLE_BODY_MIN_H: f32 = 32.0;

/// Compact per-table metadata stored on [`VirtualDoc::split_tables`].
#[derive(Clone, Copy, Debug)]
pub(super) struct SplitTableMeta {
    /// Start UTF-8 byte offset of the whole table block in `split.body`.
    pub src_start: u32,
    /// End UTF-8 byte offset of the whole table block in `split.body`.
    pub src_end: u32,
    /// Number of parsed body rows (`Block::Table(t).rows.len()`).
    pub body_rows: u32,
    /// Same `FLAG_USES_REF_DEFS` and `DIR_*` bitflags as [`super::index::RowEntry::flags`].
    pub flags: u8,
}

impl SplitTableMeta {
    #[inline]
    pub(super) fn src_range(&self) -> Range<usize> {
        self.src_start as usize..self.src_end as usize
    }

    #[inline]
    pub(super) fn uses_ref_defs(&self) -> bool {
        uses_ref_defs_flag(self.flags)
    }

    #[inline]
    pub(super) fn inherited_dir(&self) -> Option<Direction> {
        decode_dir_flag(self.flags)
    }

    #[inline]
    pub(super) fn has_math(&self) -> bool {
        (self.flags & FLAG_HAS_MATH) != 0
    }
}

/// Emits split header + body-row [`RowEntry`] items for a tall top-level `Block::Table`.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_split_table(
    src: &str,
    src_range: Range<usize>,
    body_rows: usize,
    top_margin: f32,
    flags: u8,
    counters: (u32, u32, u32),
    split_tables: &mut Vec<SplitTableMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    if body_rows < MIN_SPLIT_TABLE_BODY_ROWS || split_tables.len() >= u16::MAX as usize {
        return false;
    }
    let Some(piece_ranges) = split_table_row_ranges(src, src_range.clone(), body_rows) else {
        return false;
    };
    let table_idx = split_tables.len() as u16;
    let table_flags = if src.get(src_range.clone()).is_some_and(rune_kit::math::may_have_math) {
        flags | FLAG_HAS_MATH
    } else {
        flags
    };
    split_tables.push(SplitTableMeta {
        src_start: src_range.start as u32,
        src_end: src_range.end as u32,
        body_rows: body_rows as u32,
        flags: table_flags,
    });
    for (ordinal, piece) in piece_ranges.into_iter().enumerate() {
        let piece_top = if ordinal == 0 { top_margin } else { 0.0 };
        let piece_min = if ordinal == 0 {
            (piece_top + TABLE_HEADER_MIN_H).max(1.0)
        } else {
            TABLE_BODY_MIN_H
        };
        rows.push(RowEntry {
            src_start: piece.start as u32,
            src_end: piece.end as u32,
            top_margin: piece_top,
            min_height: piece_min,
            source_idx: counters.0,
            diff_idx: counters.1,
            task_idx: counters.2,
            heading_idx: u32::MAX,
            piece_ordinal: ordinal as u32,
            piece_idx: table_idx,
            flags,
        });
    }
    true
}

/// Splits a top-level GFM table's source span into `1 + body_rows` monotonic UTF-8 byte ranges
/// (`ordinal 0` = header + delimiter lines, `ordinal 1..=body_rows` = each body row line) so ⌘F
/// binary search lands directly on the exact table row. Returns `None` if the line count does not
/// match `2 + body_rows`, falling back safely to an unsplit block row.
pub(super) fn split_table_row_ranges(
    src: &str,
    table_range: Range<usize>,
    body_rows: usize,
) -> Option<Vec<Range<usize>>> {
    let slice = src.get(table_range.clone())?;
    let mut lines: Vec<Range<usize>> = Vec::with_capacity(body_rows + 3);
    let mut at = table_range.start;
    for raw in slice.split_inclusive('\n') {
        let start = at;
        let end = at + raw.len();
        at = end;
        if !raw.trim().is_empty() {
            lines.push(start..end);
        }
    }
    if lines.len() != body_rows + 2 {
        return None;
    }
    let mut out = Vec::with_capacity(body_rows + 1);
    // Ordinal 0 owns the header line through the delimiter line.
    out.push(lines[0].start..lines[1].end);
    for (i, line) in lines[2..].iter().enumerate() {
        let end = if i + 1 == body_rows {
            table_range.end
        } else {
            line.end
        };
        out.push(line.start..end);
    }
    Some(out)
}

/// Per-document hard bounds for [`TablePlanCache`] (`<= 8` plans and `<= 1 MiB` retained;
/// oversized single plans exceeding `MAX_TABLE_CACHE_BYTES` render directly without caching).
const MAX_TABLE_PLANS: usize = 8;
const MAX_TABLE_CACHE_BYTES: usize = 1024 * 1024;

struct CachedTablePlan {
    layout_stamp: u64,
    stamp: u64,
    plan: TablePlan,
    approx_bytes: usize,
    last_used: u64,
}

/// Per-document cache of compiled [`TablePlan`] instances for split virtual tables, stored on
/// [`super::cache::VirtualSlot`], cleared on `rest_trim_cache` / eviction, and counted in
/// `tls_estimated_bytes()`.
#[derive(Default)]
pub(super) struct TablePlanCache {
    entries: FxHashMap<u16, CachedTablePlan>,
    tick: u64,
}

impl TablePlanCache {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    /// Returns a cached [`TablePlan`] only when it matches the active `(keys_rev, doc_rev,
    /// style_stamp, paths_rev, read_w)` layout stamp so font/DPI/width changes never estimate
    /// heights from a stale plan.
    pub(super) fn get_for_layout(&self, table_idx: u16, layout_stamp: u64) -> Option<&TablePlan> {
        self.entries
            .get(&table_idx)
            .filter(|e| e.layout_stamp == layout_stamp)
            .map(|e| &e.plan)
    }

    pub(super) fn get_with_stamp(&mut self, table_idx: u16, stamp: u64) -> Option<TablePlan> {
        let tick = self.tick.wrapping_add(1);
        let entry = self.entries.get_mut(&table_idx).filter(|e| e.stamp == stamp)?;
        entry.last_used = tick;
        let plan = entry.plan.clone();
        self.tick = tick;
        Some(plan)
    }

    pub(super) fn insert(
        &mut self,
        table_idx: u16,
        layout_stamp: u64,
        stamp: u64,
        plan: TablePlan,
        approx_bytes: usize,
    ) -> bool {
        let single_min = size_of::<Self>()
            .saturating_add(size_of::<(u16, CachedTablePlan)>() + 1)
            .saturating_add(approx_bytes);
        if single_min > MAX_TABLE_CACHE_BYTES {
            self.entries.remove(&table_idx);
            let target = self.entries.len().max(4);
            if self.entries.is_empty() {
                self.entries.shrink_to_fit();
            } else if self.entries.capacity() > target.saturating_mul(2) {
                self.entries.shrink_to(target);
            }
            return false;
        }
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        self.entries.insert(
            table_idx,
            CachedTablePlan {
                layout_stamp,
                stamp,
                plan,
                approx_bytes,
                last_used: tick,
            },
        );
        while self.entries.len() > MAX_TABLE_PLANS
            || self.estimated_bytes() > MAX_TABLE_CACHE_BYTES
        {
            let victim = self
                .entries
                .iter()
                .filter(|&(&k, _)| k != table_idx)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(&k, _)| k);
            let Some(k) = victim else { break };
            self.entries.remove(&k);
        }
        if self.estimated_bytes() > MAX_TABLE_CACHE_BYTES {
            self.entries.shrink_to_fit();
            if self.estimated_bytes() > MAX_TABLE_CACHE_BYTES {
                self.entries.remove(&table_idx);
                self.entries.shrink_to_fit();
                return false;
            }
        }
        let target = self.entries.len().max(4);
        if self.entries.capacity() > target.saturating_mul(2) {
            self.entries.shrink_to(target);
        }
        true
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let map_b = self
            .entries
            .capacity()
            .saturating_mul(size_of::<(u16, CachedTablePlan)>() + 1);
        let plans_b = self
            .entries
            .values()
            .fold(0usize, |acc, e| acc.saturating_add(e.approx_bytes));
        size_of::<Self>().saturating_add(map_b).saturating_add(plans_b)
    }
}

/// Estimates the outer height of split table piece `ordinal` using a cached [`TablePlan`].
pub(super) fn estimate_piece_height(plan: &TablePlan, ordinal: u32, width: f32) -> Option<f32> {
    if ordinal == 0 {
        return None;
    }
    let idx = (ordinal - 1) as usize;
    let h = plan.estimate_row_height(idx, width);
    (h > 0.0 && h.is_finite()).then_some(h)
}

fn matches_in_range(matches: &[Vec<Range<usize>>], range: Range<usize>) -> Range<usize> {
    let start = matches.partition_point(|m| m.last().is_none_or(|r| r.end <= range.start));
    let end = start + matches[start..].partition_point(|m| m.first().is_some_and(|r| r.start < range.end));
    start..end
}

fn table_find_stamp(
    matches: &[Vec<Range<usize>>],
    applied: &str,
    active: usize,
    mr: &Range<usize>,
) -> u64 {
    if mr.is_empty() {
        return 0;
    }
    let act = mr.contains(&active).then_some(active);
    let mut h = DefaultHasher::new();
    (applied, matches.len(), mr.start, mr.end, act).hash(&mut h);
    h.finish().max(1)
}

/// Builds a [`TablePlan`] for `table` using the shared [`configure_markdown_slice`] configuration
/// (preserving the single `.selectable(true)` site in `features/files/src/markdown.rs`).
/// Computes the layout-only validation stamp for cached [`TablePlan`] height estimates.
pub(super) fn table_layout_stamp(
    keys_rev: u64,
    doc_rev: u64,
    style_stamp: u64,
    paths_rev: Option<u64>,
    read_w: f32,
) -> u64 {
    let mut h = DefaultHasher::new();
    (keys_rev, doc_rev, style_stamp, paths_rev, read_w.to_bits()).hash(&mut h);
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn build_table_plan<H: FilesHost + 'static>(
    p: &Pal,
    read_w: f32,
    sid: &str,
    path: &str,
    base: &Rc<str>,
    found: &Rc<HashSet<String>>,
    render_src: String,
    highlights: Vec<(Vec<Range<usize>>, rune_kit::Highlight)>,
    inherited_dir: Option<Direction>,
) -> Option<TablePlan> {
    let style = markdown_style(p, p.text, read_w).selection(p.selection).table_fade(0.0);
    configure_markdown_slice::<H>(
        Markdown::new(render_src),
        p,
        read_w,
        sid,
        path,
        base,
        found,
        highlights,
        Vec::new(),
        inherited_dir,
        false,
    )
    .table_plan(0, &style)
}

type TableHighlight = (Vec<Range<usize>>, rune_kit::Highlight);
type BuildTablePlan<'a> = &'a dyn Fn(String, Vec<TableHighlight>, Option<Direction>) -> Option<TablePlan>;

struct RenderPieceArgs<'a> {
    p: &'a Pal,
    layout_stamp: u64,
    vdoc: &'a VirtualDoc,
    body: &'a str,
    find_view: Option<&'a super::MdView>,
    cache: &'a std::cell::RefCell<TablePlanCache>,
    table_idx: u16,
    ordinal: u32,
}

#[inline(never)]
fn render_piece_inner(args: RenderPieceArgs<'_>, build: BuildTablePlan<'_>) -> El {
    let Some(&table) = args.vdoc.split_tables.get(args.table_idx as usize) else {
        return el();
    };
    let Some(raw_slice) = args.body.get(table.src_range()) else {
        return el();
    };
    let (mr, f_stamp) = match args.find_view {
        Some(v) if !v.matches.is_empty() => {
            let mr = matches_in_range(&v.matches, table.src_range());
            let st = table_find_stamp(&v.matches, &v.applied, v.active, &mr);
            (mr, st)
        }
        _ => (0..0, 0),
    };
    // `build_table_plan` computes geometry without polling inline math (cells poll math during
    // `render_header` / `render_body_row`), so key math-bearing tables directly on `MATH_GEN`.
    let table_math_ver = if table.has_math() { super::math_gen_tracked() } else { 0 };
    let mut sh = DefaultHasher::new();
    (args.layout_stamp, f_stamp, table_math_ver).hash(&mut sh);
    let plan_stamp = sh.finish();

    let cached = args.cache.borrow_mut().get_with_stamp(args.table_idx, plan_stamp);
    let plan = match cached {
        Some(plan) => plan,
        None => {
            let base_off = table.src_start as usize;
            let active_in_table = args.find_view.filter(|v| mr.contains(&v.active)).map(|v| v.active);
            let shifted_matches: Vec<TableHighlight> = match args.find_view {
                Some(v) if !mr.is_empty() => (mr.start..mr.end)
                    .filter_map(|mi| {
                        let ranges = v.matches.get(mi)?;
                        let local: Vec<Range<usize>> = ranges
                            .iter()
                            .filter_map(|r| {
                                let a = r.start.saturating_sub(base_off);
                                let b = r.end.saturating_sub(base_off).min(raw_slice.len());
                                (a < b).then_some(a..b)
                            })
                            .collect();
                        (!local.is_empty()).then(|| {
                            (local, markdown_mark(args.p, mi, Some(mi) == active_in_table))
                        })
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let render_src = if table.uses_ref_defs() && !args.vdoc.ref_defs.is_empty() {
                format!("{raw_slice}\n\n{}", args.vdoc.ref_defs)
            } else {
                raw_slice.to_owned()
            };
            let approx_bytes = render_src
                .len()
                .saturating_mul(4)
                .saturating_add((table.body_rows as usize).saturating_mul(64));
            let Some(built) = build(render_src, shifted_matches, table.inherited_dir()) else {
                return el();
            };
            if args.cache.borrow_mut().insert(
                args.table_idx,
                args.layout_stamp,
                plan_stamp,
                built.clone(),
                approx_bytes,
            ) {
                super::cache::enforce_budget_after_growth();
            }
            built
        }
    };
    if args.ordinal == 0 {
        plan.render_header()
    } else {
        let body_idx = (args.ordinal - 1) as usize;
        if body_idx < plan.body_row_count() {
            plan.render_body_row(body_idx)
        } else {
            el()
        }
    }
}

/// Renders piece `ordinal` (`0` = header, `1..=N` = body row `ordinal - 1`) of split table
/// `table_idx`, lazily compiling and caching its [`TablePlan`] in `cache`.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_piece<H: FilesHost + 'static>(
    p: &Pal,
    read_w: f32,
    sid: &str,
    path: &str,
    base: &Rc<str>,
    found: &Rc<HashSet<String>>,
    layout_stamp: u64,
    vdoc: &VirtualDoc,
    body: &str,
    find_view: Option<&super::MdView>,
    cache: &std::cell::RefCell<TablePlanCache>,
    table_idx: u16,
    ordinal: u32,
) -> El {
    render_piece_inner(
        RenderPieceArgs { p, layout_stamp, vdoc, body, find_view, cache, table_idx, ordinal },
        &|render_src, shifted_matches, inherited_dir| {
            build_table_plan::<H>(p, read_w, sid, path, base, found, render_src, shifted_matches, inherited_dir)
        },
    )
}