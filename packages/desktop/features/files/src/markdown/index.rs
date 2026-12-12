//! Structure-verified block index for settled Files Markdown virtualization (`C7-10` Phase 1).
//!
//! Segments `frontmatter::split`'s rendered body into top-level CommonMark/GFM block slices,
//! verifies exact AST parity (`Block::PartialEq`) against `rune_kit::markdown::parse_cached`,
//! precomputes collapsed CSS vertical margins, UAX #9 bidi direction inheritance, cumulative
//! source/diff/task counters, GitHub-style duplicate-disambiguated heading anchors, and
//! conservative lower-bound row heights. Small and unsegmentable documents stay eager.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;

use rune::Direction;
use rune_kit::markdown::{Block, Inline, parse_cached_with, parse_with};

use super::blocks::{
    LineMeta, block_dir, block_min_height, candidate_spans, collapsed_bottom, collapsed_top,
    count_sub_counters, fence_open, is_atx_heading, is_fence_close, scan_atx_or_setext_offsets,
    scan_lines, unpad_inline,
};
use super::tables::{
    MIN_SPLIT_TABLE_BODY_ROWS, SplitTableMeta, TABLE_BODY_MIN_H, TABLE_HEADER_MIN_H,
    split_table_row_ranges,
};
use crate::links::slug;

/// Default threshold for ordinary prose. Large bodies and tall tables/fences can
/// amortize the index with fewer independently renderable rows.
pub const MIN_VIRTUAL_BLOCKS: usize = 24;
const LARGE_BODY_BYTES: usize = 12 * 1024;
const LARGE_BODY_BLOCKS: usize = 8;
const TALL_ROWS: usize = 64;

/// Use the same floor for parsed blocks, candidate spans and verified rows. Tall splittable
/// tables (`>= MIN_SPLIT_TABLE_BODY_ROWS` body rows) virtualize even as a single top-level block.
fn virtual_row_floor(bytes: usize, blocks: &[Block]) -> usize {
    if blocks.iter().any(|b| matches!(b, Block::Table(t) if t.rows.len() >= MIN_SPLIT_TABLE_BODY_ROWS)) {
        return 1;
    }
    let floor = if bytes >= LARGE_BODY_BYTES { LARGE_BODY_BLOCKS } else { MIN_VIRTUAL_BLOCKS };
    if blocks.len() >= floor || blocks.len() < 2 {
        return floor;
    }
    let mut remaining = TALL_ROWS;
    for block in blocks {
        let rows = match block {
            Block::Table(table) => 1 + table.rows.len(),
            Block::Code(code) | Block::Diff(code) => code.lines().take(remaining).count(),
            _ => continue,
        };
        if rows >= remaining {
            return 2;
        }
        remaining -= rows;
    }
    floor
}

/// Avoid indexing a document dominated by one giant indivisible block.
const GIANT_BLOCK_GUARD_ROWS: usize = 128;
const GIANT_BLOCK_NUM: usize = 15;
const GIANT_BLOCK_DEN: usize = 16;

const FLAG_USES_REF_DEFS: u8 = 1 << 0;
const DIR_MASK: u8 = 0b11 << 1;
const DIR_NONE: u8 = 0 << 1;
const DIR_LTR: u8 = 1 << 1;
const DIR_RTL: u8 = 2 << 1;

#[inline]
pub(super) fn uses_ref_defs_flag(flags: u8) -> bool {
    (flags & FLAG_USES_REF_DEFS) != 0
}

#[inline]
pub(super) fn decode_dir_flag(flags: u8) -> Option<Direction> {
    match flags & DIR_MASK {
        DIR_LTR => Some(Direction::Ltr),
        DIR_RTL => Some(Direction::Rtl),
        _ => None,
    }
}

/// Compact per-row metadata (`40 B`) for one independently-renderable virtual Markdown row.
#[derive(Clone, Copy, Debug)]
pub(super) struct RowEntry {
    /// Start UTF-8 byte offset in `split.body`.
    pub src_start: u32,
    /// End UTF-8 byte offset in `split.body`.
    pub src_end: u32,
    /// Collapsed CSS top margin in points above this row (`0.0` for row `0`).
    pub top_margin: f32,
    /// Conservative lower-bound height estimate in points (`top_margin + block_min_h`).
    pub min_height: f32,
    /// Cumulative `Block::Code` + `Block::Mermaid` count before this row.
    pub source_idx: u32,
    /// Cumulative `Block::Diff` count before this row.
    pub diff_idx: u32,
    /// Cumulative list-item / task slot count before this row.
    pub task_idx: u32,
    /// First index in `VirtualDoc::headings` belonging to this row, or `u32::MAX` when none.
    pub heading_idx: u32,
    /// Ordinal inside a split table (`0` = header, `1..=N` = body row); `0` for prose rows.
    pub table_ordinal: u32,
    /// Index in `VirtualDoc::split_tables`, or `u16::MAX` for non-split prose rows.
    pub table_idx: u16,
    /// Bitflags: `FLAG_USES_REF_DEFS` and inherited `Direction` (`DIR_*`).
    pub flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<RowEntry>() <= 40);

impl RowEntry {
    pub(super) const NO_TABLE: u16 = u16::MAX;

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
    pub(super) fn table_piece(&self) -> Option<(u16, u32)> {
        (self.table_idx != Self::NO_TABLE).then_some((self.table_idx, self.table_ordinal))
    }
}

fn encode_dir_flag(dir: Option<Direction>) -> u8 {
    match dir {
        Some(Direction::Ltr) => DIR_LTR,
        Some(Direction::Rtl) => DIR_RTL,
        _ => DIR_NONE,
    }
}

/// Top-level heading entry with GitHub-style duplicate-disambiguated slug (`usage`, `usage-1`, ...).
#[derive(Clone, Debug)]
pub(super) struct HeadingEntry {
    /// UTF-8 byte offset of the heading's opening line inside `split.body`.
    pub body_offset: u32,
    /// Owning virtual row index (`0` in eager mode).
    pub row_idx: u32,
    /// Disambiguated slug without the `"mdh-"` prefix.
    pub slug: Box<str>,
}

impl HeadingEntry {
    #[inline]
    fn heap_bytes(&self) -> usize {
        self.slug.len()
    }
}

/// Resolved rendering plan for a Markdown file revision.
#[derive(Clone)]
pub(super) enum DocPlan {
    /// Low-cost document or unsegmentable fallback: flat `Markdown` path.
    Eager(Rc<[HeadingEntry]>),
    /// Verified multi-block document: virtualized `El::virtual_rows`.
    Virtual(Rc<VirtualDoc>),
}

/// Resolves a GitHub-disambiguated heading slug directly against `raw_after_frontmatter`
/// (`&doc.text()[split.rest..]`), returning its byte offset within `raw_after_frontmatter` so
/// Source-mode jumps never shift when `frontmatter::split` synthesizes an owned YAML fence.
pub(super) fn source_heading_offset(raw_after_frontmatter: &str, want: &str) -> Option<usize> {
    if raw_after_frontmatter.is_empty() {
        return None;
    }
    let blocks = parse_cached_with(raw_after_frontmatter, super::DIALECT);
    scan_eager_headings(raw_after_frontmatter, &blocks)
        .into_iter()
        .find(|h| h.slug.as_ref() == want)
        .map(|h| h.body_offset as usize)
}

/// Immutable per-revision structure index for a virtualized Markdown document.
pub(super) struct VirtualDoc {
    /// Hash of `(sid, path)` used to scope `/`-free virtual row and list keys per pane.
    pub pane_tag: u64,
    /// `CodeDocState::keys_rev` and `CodeDocState::rev` this index was built from.
    pub keys_rev: u64,
    pub doc_rev: u64,
    /// Offset in `CodeDocState::text()` where `split.body` starts (`0` without frontmatter), when borrowed.
    pub body_rest: usize,
    /// Expected byte length of borrowed `split.body` (`doc.text().len() - body_rest`).
    pub body_len: usize,
    /// Owned body buffer only when `frontmatter::split` synthesized a fenced YAML block (`Cow::Owned`).
    pub owned_body: Option<Box<str>>,
    /// Verified 0-block CommonMark §4.7 link reference definitions extracted from `split.body`.
    pub ref_defs: Box<str>,
    /// Document-level root bidi direction (first strong top-level block direction, if any).
    pub root_dir: Option<Direction>,
    /// Independently renderable top-level block rows in document order.
    pub rows: Box<[RowEntry]>,
    /// Split tall-table metadata referenced by `RowEntry::table_idx`.
    pub split_tables: Box<[SplitTableMeta]>,
    /// Disambiguated top-level headings in document order.
    pub headings: Box<[HeadingEntry]>,
}

impl VirtualDoc {
    pub(super) fn estimated_bytes(&self) -> usize {
        let rows_b = self
            .rows
            .len()
            .saturating_mul(size_of::<RowEntry>())
            .saturating_add(self.split_tables.len().saturating_mul(size_of::<SplitTableMeta>()));
        let head_b = self
            .headings
            .len()
            .saturating_mul(size_of::<HeadingEntry>())
            .saturating_add(
                self.headings
                    .iter()
                    .fold(0usize, |a, h| a.saturating_add(h.heap_bytes())),
            );
        let owned_b = self.owned_body.as_deref().map_or(0, str::len);
        size_of::<Self>()
            .saturating_add(rows_b)
            .saturating_add(head_b)
            .saturating_add(self.ref_defs.len())
            .saturating_add(owned_b)
    }

    /// Resolves `split.body` from `doc_text` without copying when borrowed.
    #[inline]
    pub(super) fn body_str<'a>(&'a self, doc_text: &'a str) -> Option<&'a str> {
        if let Some(owned) = &self.owned_body {
            return Some(owned.as_ref());
        }
        let slice = doc_text.get(self.body_rest..)?;
        (slice.len() == self.body_len).then_some(slice)
    }

    /// Pane-unique, `/`-free virtual list container key.
    #[inline]
    pub(super) fn list_key(&self) -> String {
        format!("mdv-{:016x}", self.pane_tag)
    }

    /// Pane-unique, `/`-free virtual row key for `row_idx`.
    #[inline]
    pub(super) fn row_key(&self, row_idx: usize) -> String {
        format!("mdr-{:016x}-{row_idx}", self.pane_tag)
    }

    /// Parses `row_idx` back out of a row key or relative element path produced under [`Self::list_key`].
    pub(super) fn parse_row_index(&self, path: &str) -> Option<usize> {
        let prefix = format!("mdr-{:016x}-", self.pane_tag);
        let seg = path.split('/').next().unwrap_or(path);
        seg.strip_prefix(&prefix)?
            .parse::<usize>()
            .ok()
            .filter(|&r| r < self.rows.len())
    }

    /// Binary-searches the virtual row owning UTF-8 byte `offset` in `split.body` (`O(log B)`).
    pub(super) fn row_for_byte(&self, offset: usize) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        let idx = self
            .rows
            .partition_point(|r| (r.src_start as usize) <= offset)
            .saturating_sub(1);
        Some(idx.min(self.rows.len() - 1))
    }

    /// Binary-searches the virtual row owning a rendered-Find match (`O(log B)`).
    pub(super) fn row_for_match(&self, ranges: &[Range<usize>]) -> Option<usize> {
        self.row_for_byte(ranges.first()?.start)
    }

    /// Returns the contiguous slice range `start..end` in `matches` overlapping `row_idx` (`O(log M)`).
    pub(super) fn matches_in_row(
        &self,
        matches: &[Vec<Range<usize>>],
        row_idx: usize,
    ) -> Range<usize> {
        let Some(row) = self.rows.get(row_idx) else {
            return 0..0;
        };
        let (r0, r1) = (row.src_start as usize, row.src_end as usize);
        let start = matches.partition_point(|m| m.last().is_none_or(|rng| rng.end <= r0));
        let end = start
            + matches[start..].partition_point(|m| m.first().is_some_and(|rng| rng.start < r1));
        start..end
    }

    /// Iterates headings belonging to `row_idx` as `(offset_relative_to_row_start, slug)`.
    pub(super) fn row_headings(&self, row_idx: usize) -> impl Iterator<Item = (usize, &str)> {
        let (first_h, row_start) = match self.rows.get(row_idx) {
            Some(r) if r.heading_idx != u32::MAX => (r.heading_idx as usize, r.src_start as usize),
            _ => (self.headings.len(), 0),
        };
        let target = row_idx as u32;
        self.headings[first_h..]
            .iter()
            .take_while(move |h| h.row_idx == target)
            .map(move |h| {
                (
                    (h.body_offset as usize).saturating_sub(row_start),
                    h.slug.as_ref(),
                )
            })
    }
}

/// Stable 64-bit hash of `(sid, path)` used to disambiguate simultaneous panes without `/` in keys.
pub(super) fn pane_tag(sid: &str, path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    sid.hash(&mut h);
    0xffu8.hash(&mut h);
    path.hash(&mut h);
    h.finish()
}

/// GitHub-compatible heading slug disambiguator (`usage`, `usage-1`, `usage-2`, ...).
#[derive(Default)]
struct Slugger {
    used: HashSet<String>,
    counts: HashMap<String, usize>,
}

impl Slugger {
    fn next(&mut self, raw: &str) -> String {
        let base = slug(raw);
        let count = self.counts.entry(base.clone()).or_insert(0);
        let mut cand = if *count == 0 {
            base.clone()
        } else {
            format!("{base}-{count}")
        };
        *count += 1;
        while !self.used.insert(cand.clone()) {
            cand = format!("{base}-{}", *count);
            *count += 1;
        }
        cand
    }
}

/// Builds either [`DocPlan::Eager`] or [`DocPlan::Virtual`] for `(sid, path)`'s split Markdown body.
pub(super) fn build_plan(
    sid: &str,
    path: &str,
    keys_rev: u64,
    doc_rev: u64,
    body_rest: usize,
    body: &Cow<'_, str>,
) -> DocPlan {
    let src: &str = body.as_ref();
    if src.is_empty() || u32::try_from(src.len()).is_err() {
        return DocPlan::Eager(Rc::from([]));
    }
    let full_blocks = parse_cached_with(src, super::DIALECT);
    let Some(vdoc) = try_build_virtual(sid, path, keys_rev, doc_rev, body_rest, body, &full_blocks)
    else {
        return DocPlan::Eager(Rc::from(scan_eager_headings(src, &full_blocks)));
    };
    DocPlan::Virtual(Rc::new(vdoc))
}

fn try_build_virtual(
    sid: &str,
    path: &str,
    keys_rev: u64,
    doc_rev: u64,
    body_rest: usize,
    body: &Cow<'_, str>,
    full_blocks: &[Block],
) -> Option<VirtualDoc> {
    let src: &str = body.as_ref();
    let floor = virtual_row_floor(src.len(), full_blocks);
    if full_blocks.len() < floor {
        return None;
    }
    let lines = scan_lines(src);
    let cands = candidate_spans(src, &lines);
    if cands.len() < floor {
        return None;
    }
    let ref_defs = extract_ref_defs(src, &lines);
    let max_verify_bytes = src.len().saturating_mul(3).max(64 * 1024);
    let mut verify_bytes = 0usize;

    let mut raw_rows: Vec<(Range<usize>, Range<usize>, bool)> = Vec::with_capacity(cands.len());
    let mut ci = 0usize;
    let mut bi = 0usize;

    while ci < cands.len() {
        let s0 = cands[ci].start;
        let mut end_ci = ci;
        let mut matched: Option<(usize, usize, bool)> = None;
        let mut attempts = 0usize;

        while end_ci < cands.len() && attempts < 24 {
            attempts += 1;
            let s1 = cands[end_ci].end;
            let raw = &src[s0..s1];
            verify_bytes = verify_bytes.saturating_add(raw.len());
            if verify_bytes > max_verify_bytes {
                return None;
            }
            let mut sub = parse_with(raw, super::DIALECT);
            if sub.is_empty() {
                if end_ci == ci {
                    matched = Some((end_ci, 0, false));
                    break;
                }
            } else if bi + sub.len() <= full_blocks.len()
                && sub.as_slice() == &full_blocks[bi..bi + sub.len()]
            {
                matched = Some((end_ci, sub.len(), false));
                break;
            }
            if !ref_defs.is_empty() && raw.contains('[') {
                let with_refs = format!("{raw}\n\n{ref_defs}");
                verify_bytes = verify_bytes.saturating_add(with_refs.len());
                if verify_bytes > max_verify_bytes {
                    return None;
                }
                sub = parse_with(&with_refs, super::DIALECT);
                if !sub.is_empty()
                    && bi + sub.len() <= full_blocks.len()
                    && sub.as_slice() == &full_blocks[bi..bi + sub.len()]
                {
                    matched = Some((end_ci, sub.len(), true));
                    break;
                }
            }
            let step = match (full_blocks.get(bi), sub.first()) {
                (
                    Some(Block::List { items: full_it, .. }),
                    Some(Block::List { items: sub_it, .. }),
                ) if full_it.len() > sub_it.len() => (full_it.len() - sub_it.len())
                    .min(cands.len() - 1 - end_ci)
                    .max(1),
                _ => 1,
            };
            end_ci += step;
        }

        let (accepted_end, consumed_blocks, used_refs) = matched?;
        if consumed_blocks > 0 {
            raw_rows.push((
                s0..cands[accepted_end].end,
                bi..bi + consumed_blocks,
                used_refs,
            ));
            bi += consumed_blocks;
        }
        ci = accepted_end + 1;
    }

    if bi != full_blocks.len() || raw_rows.len() < floor {
        return None;
    }
    if raw_rows.len() < GIANT_BLOCK_GUARD_ROWS {
        let max_indivisible_len = raw_rows
            .iter()
            .filter(|(_, br, _)| {
                !(br.len() == 1
                    && matches!(
                        full_blocks.get(br.start),
                        Some(Block::Table(t)) if t.rows.len() >= MIN_SPLIT_TABLE_BODY_ROWS
                    ))
            })
            .map(|(r, _, _)| r.len())
            .max()
            .unwrap_or(0);
        if max_indivisible_len.saturating_mul(GIANT_BLOCK_DEN)
            > src.len().saturating_mul(GIANT_BLOCK_NUM)
        {
            return None;
        }
    }

    assemble_virtual_doc(
        sid,
        path,
        keys_rev,
        doc_rev,
        body_rest,
        body,
        full_blocks,
        ref_defs,
        raw_rows,
    )
}

#[allow(clippy::too_many_arguments)]
fn assemble_virtual_doc(
    sid: &str,
    path: &str,
    keys_rev: u64,
    doc_rev: u64,
    body_rest: usize,
    body: &Cow<'_, str>,
    full_blocks: &[Block],
    ref_defs: Box<str>,
    raw_rows: Vec<(Range<usize>, Range<usize>, bool)>,
) -> Option<VirtualDoc> {
    let src: &str = body.as_ref();
    let block_dirs: Vec<Option<Direction>> = full_blocks.iter().map(block_dir).collect();
    let root_dir = block_dirs.iter().copied().flatten().next();

    let mut rows = Vec::with_capacity(raw_rows.len());
    let mut split_tables = Vec::new();
    let mut headings = Vec::new();
    let mut slugger = Slugger::default();

    let mut prev_mb = 0.0f32;
    let mut after_heading = false;
    let mut last_dir: Option<Direction> = None;
    let mut cum_sources = 0u32;
    let mut cum_diffs = 0u32;
    let mut cum_tasks = 0u32;

    for (src_range, blk_range, used_refs) in raw_rows {
        let first_b = &full_blocks[blk_range.start];
        let top_margin = if rows.is_empty() {
            0.0
        } else {
            let mt = collapsed_top(first_b);
            match first_b {
                Block::Heading(..) | Block::Rule | Block::Image { .. } => mt.max(prev_mb),
                _ if after_heading => prev_mb,
                _ => mt.max(prev_mb),
            }
        };

        let inherited_dir = last_dir;
        let mut flags = encode_dir_flag(inherited_dir);
        if used_refs {
            flags |= FLAG_USES_REF_DEFS;
        }

        if blk_range.len() == 1
            && let Block::Table(t) = first_b
            && t.rows.len() >= MIN_SPLIT_TABLE_BODY_ROWS
            && split_tables.len() < u16::MAX as usize
            && let Some(piece_ranges) = split_table_row_ranges(src, src_range.clone(), t.rows.len())
        {
            if let Some(d) = block_dirs[blk_range.start] {
                last_dir = Some(d);
            }
            let table_idx = split_tables.len() as u16;
            split_tables.push(SplitTableMeta {
                src_start: src_range.start as u32,
                src_end: src_range.end as u32,
                body_rows: t.rows.len() as u32,
                flags,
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
                    source_idx: cum_sources,
                    diff_idx: cum_diffs,
                    task_idx: cum_tasks,
                    heading_idx: u32::MAX,
                    table_ordinal: ordinal as u32,
                    table_idx,
                    flags,
                });
            }
            prev_mb = collapsed_bottom(first_b);
            after_heading = false;
            continue;
        }

        let current_row_idx = rows.len() as u32;
        let mut row_min_h = top_margin;
        let mut row_prev_mb = 0.0f32;
        let mut row_after_h = false;

        let mut first_heading_idx = u32::MAX;
        let row_src = &src[src_range.clone()];
        let mut heading_offsets = scan_atx_or_setext_offsets(row_src, src_range.start).into_iter();

        for (local_i, b_idx) in blk_range.clone().enumerate() {
            let b = &full_blocks[b_idx];
            if let Some(d) = block_dirs[b_idx] {
                last_dir = Some(d);
            }
            if local_i > 0 {
                let mt = collapsed_top(b);
                let inner_top = match b {
                    Block::Heading(..) | Block::Rule | Block::Image { .. } => mt.max(row_prev_mb),
                    _ if row_after_h => row_prev_mb,
                    _ => mt.max(row_prev_mb),
                };
                row_min_h += inner_top;
            }
            row_min_h += block_min_height(b);
            row_prev_mb = collapsed_bottom(b);
            row_after_h = matches!(b, Block::Heading(..));

            if let Block::Heading(_, inl) = b {
                let at = heading_offsets.next().unwrap_or(src_range.start);
                let h_slug = slugger.next(&unpad_inline(&inl.text));
                if first_heading_idx == u32::MAX {
                    first_heading_idx = headings.len() as u32;
                }
                headings.push(HeadingEntry {
                    body_offset: at as u32,
                    row_idx: current_row_idx,
                    slug: h_slug.into_boxed_str(),
                });
            }
        }

        let last_b = &full_blocks[blk_range.end - 1];
        prev_mb = collapsed_bottom(last_b);
        after_heading = matches!(last_b, Block::Heading(..));

        let (s_n, d_n, t_n) = count_sub_counters(&full_blocks[blk_range]);
        rows.push(RowEntry {
            src_start: src_range.start as u32,
            src_end: src_range.end as u32,
            top_margin,
            min_height: row_min_h.max(1.0),
            source_idx: cum_sources,
            diff_idx: cum_diffs,
            task_idx: cum_tasks,
            heading_idx: first_heading_idx,
            table_ordinal: 0,
            table_idx: RowEntry::NO_TABLE,
            flags,
        });

        cum_sources = cum_sources.saturating_add(s_n);
        cum_diffs = cum_diffs.saturating_add(d_n);
        cum_tasks = cum_tasks.saturating_add(t_n);
    }

    let owned_body = match body {
        Cow::Borrowed(s) if rows.len() > 10_000 => Some((*s).into()),
        Cow::Borrowed(_) => None,
        Cow::Owned(s) => Some(s.clone().into_boxed_str()),
    };

    Some(VirtualDoc {
        pane_tag: pane_tag(sid, path),
        keys_rev,
        doc_rev,
        body_rest,
        body_len: src.len(),
        owned_body,
        ref_defs,
        root_dir,
        rows: rows.into_boxed_slice(),
        split_tables: split_tables.into_boxed_slice(),
        headings: headings.into_boxed_slice(),
    })
}

/// Extracts verified 0-block CommonMark §4.7 link reference definitions from `src`.
fn extract_ref_defs(src: &str, lines: &[LineMeta]) -> Box<str> {
    if !src.contains("]:") {
        return Box::from("");
    }
    let mut defs = String::new();
    let mut i = 0usize;
    let mut fence: Option<(u8, usize)> = None;
    while i < lines.len() {
        let l = &lines[i];
        if l.is_blank() {
            i += 1;
            continue;
        }
        let r = &src[l.first_non_ws..l.trimmed_end];
        if let Some((ch, len)) = fence {
            if l.indent < 4 && is_fence_close(r, ch, len) {
                fence = None;
            }
            i += 1;
            continue;
        }
        if l.indent < 4
            && let Some(spec) = fence_open(r)
        {
            fence = Some(spec);
            i += 1;
            continue;
        }
        let stripped = r.trim_start_matches(['>', ' ', '\t']);
        if stripped.starts_with('[') {
            let max_end = (i + 3).min(lines.len());
            let mut matched_span = None;
            for end_i in (i + 1..=max_end).rev() {
                if lines[i..end_i].iter().any(LineMeta::is_blank) {
                    continue;
                }
                let raw = &src[lines[i].first_non_ws..lines[end_i - 1].end];
                if !raw.contains("]:") {
                    continue;
                }
                let normalized: String = raw
                    .lines()
                    .map(|ln| ln.trim_start_matches(['>', ' ', '\t']))
                    .collect::<Vec<_>>()
                    .join("\n");
                if parse_with(&normalized, super::DIALECT).is_empty() {
                    matched_span = Some((end_i, normalized));
                    break;
                }
            }
            if let Some((next_i, def_text)) = matched_span {
                if !defs.is_empty() {
                    defs.push('\n');
                }
                defs.push_str(&def_text);
                i = next_i;
                continue;
            }
        }
        i += 1;
    }
    defs.into_boxed_str()
}

pub(super) fn scan_eager_headings(src: &str, blocks: &[Block]) -> Vec<HeadingEntry> {
    let offsets = scan_atx_or_setext_offsets(src, 0);
    let ast_headings: Vec<&Inline> = blocks
        .iter()
        .filter_map(|b| match b {
            Block::Heading(_, inl) => Some(inl),
            _ => None,
        })
        .collect();
    let mut slugger = Slugger::default();
    if offsets.len() == ast_headings.len() {
        return offsets
            .into_iter()
            .zip(ast_headings)
            .map(|(at, inl)| HeadingEntry {
                body_offset: at as u32,
                row_idx: 0,
                slug: slugger.next(&unpad_inline(&inl.text)).into_boxed_str(),
            })
            .collect();
    }
    let mut out = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut at = 0usize;
    for line in src.split_inclusive('\n') {
        let t = line.trim_end_matches(['\n', '\r']);
        let lead = t.trim_start();
        if fence.is_none()
            && let Some((ch, run)) = fence_open(lead)
        {
            fence = Some((ch, run));
            at += line.len();
            continue;
        }
        if let Some((open, len)) = fence {
            if is_fence_close(lead, open, len) {
                fence = None;
            }
        } else if is_atx_heading(lead) {
            let n = lead.bytes().take_while(|&b| b == b'#').count();
            let raw = lead[n..].trim().trim_end_matches('#').trim();
            out.push(HeadingEntry {
                body_offset: at as u32,
                row_idx: 0,
                slug: slugger.next(raw).into_boxed_str(),
            });
        }
        at += line.len();
    }
    out
}
