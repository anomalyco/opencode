//! Structure-verified block index for settled Files Markdown virtualization (`C7-10` Phase 1).
//!
//! Segments `frontmatter::split`'s rendered body into top-level CommonMark/GFM block slices,
//! verifies exact AST parity (`Block::PartialEq`) against `rune_kit::markdown::parse_cached`,
//! precomputes collapsed CSS vertical margins, UAX #9 bidi direction inheritance, cumulative
//! source/diff/task counters, GitHub-style duplicate-disambiguated heading anchors, and
//! conservative lower-bound row heights. Small and unsegmentable documents stay eager.

pub(super) mod fences;
mod headings;

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;

use rune::Direction;
use rune_kit::markdown::{Block, parse_cached_with, parse_with};

use super::blocks::{
    block_dir, block_min_height, collapsed_bottom, collapsed_top, count_sub_counters,
    scan_atx_or_setext_offsets, scan_lines, unpad_inline,
};
use super::tables::{MIN_SPLIT_TABLE_BODY_ROWS, SplitTableMeta, try_push_split_table};
use crate::frontmatter::{self, Property};
pub(super) use headings::source_heading_offset;
use fences::{
    SplitFenceKind, SplitFenceMeta, is_splittable_fence_block, try_push_split_fence,
};
use headings::{Slugger, extract_ref_defs, scan_eager_headings};

/// Default threshold for ordinary prose. Large bodies and tall tables/fences can
/// amortize the index with fewer independently renderable rows.
pub const MIN_VIRTUAL_BLOCKS: usize = 6;
const LARGE_BODY_BYTES: usize = 4 * 1024;
const LARGE_BODY_BLOCKS: usize = 4;
const TALL_ROWS: usize = 64;

/// Use the same floor for parsed blocks, candidate spans and verified rows. Tall splittable
/// tables and fences virtualize even as a single top-level block.
fn virtual_row_floor(bytes: usize, blocks: &[Block]) -> usize {
    if blocks.iter().any(|b| {
        matches!(b, Block::Table(t) if t.rows.len() >= MIN_SPLIT_TABLE_BODY_ROWS)
            || is_splittable_fence_block(b)
    }) {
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

const FLAG_USES_REF_DEFS: u8 = 1 << 0;
const DIR_MASK: u8 = 0b11 << 1;
const DIR_NONE: u8 = 0 << 1;
const DIR_LTR: u8 = 1 << 1;
const DIR_RTL: u8 = 2 << 1;
const FLAG_SPLIT_FENCE: u8 = 1 << 3;
pub(super) const FLAG_HAS_MATH: u8 = 1 << 4;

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
    /// Ordinal inside a split table (`0` = header, `1..=N` = body) or split fence (`0..bands`).
    pub piece_ordinal: u32,
    /// Index in `VirtualDoc::split_tables` or `split_fences` (`FLAG_SPLIT_FENCE`), or `NO_PIECE`.
    pub piece_idx: u16,
    /// Bitflags: `FLAG_USES_REF_DEFS`, inherited `Direction` (`DIR_*`), and `FLAG_SPLIT_FENCE`.
    pub flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<RowEntry>() <= 40);

impl RowEntry {
    pub(super) const NO_PIECE: u16 = u16::MAX;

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
        (self.piece_idx != Self::NO_PIECE && (self.flags & FLAG_SPLIT_FENCE) == 0)
            .then_some((self.piece_idx, self.piece_ordinal))
    }

    #[inline]
    pub(super) fn fence_piece(&self) -> Option<(u16, u32)> {
        (self.piece_idx != Self::NO_PIECE && (self.flags & FLAG_SPLIT_FENCE) != 0)
            .then_some((self.piece_idx, self.piece_ordinal))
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

/// Resolved rendering plan for a Markdown file revision (UI-thread shared handle).
#[derive(Clone)]
pub(super) enum DocPlan {
    /// Low-cost document or unsegmentable fallback: flat `Markdown` path; `images` when its
    /// source writes an image ([`writes_image`]), `math` when it may contain math.
    Eager { headings: Rc<[HeadingEntry]>, images: bool, math: bool },
    /// Verified multi-block document: virtualized `El::virtual_rows`.
    Virtual(Rc<VirtualDoc>),
}

/// `Send` Markdown plan precomputed on the background `file-read` worker alongside `Prepared::new`.
pub(super) enum RawDocPlan {
    Eager { headings: Box<[HeadingEntry]>, images: bool, math: bool },
    Virtual(Box<VirtualDoc>),
}

/// Background-built frontmatter + structure plan handed to `poll/land.rs` on read completion.
pub(crate) struct PrebuiltPlan {
    pub(super) raw_len: usize,
    pub(super) properties: Option<Vec<Property>>,
    pub(super) plan: RawDocPlan,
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
    /// Split tall-table metadata referenced by `RowEntry::piece_idx`.
    pub split_tables: Box<[SplitTableMeta]>,
    /// Split tall-fence metadata referenced by `RowEntry::piece_idx` when `FLAG_SPLIT_FENCE` is set.
    pub split_fences: Box<[SplitFenceMeta]>,
    /// Disambiguated top-level headings in document order.
    pub headings: Box<[HeadingEntry]>,
    /// Its source writes an image ([`writes_image`]), so its rows build again as pictures land.
    pub images: bool,
    /// Its source may contain math (`rune_kit::math::may_have_math`).
    pub math: bool,
}

impl VirtualDoc {
    pub(super) fn estimated_bytes(&self) -> usize {
        let fences_b = self
            .split_fences
            .iter()
            .fold(0usize, |a, f| a.saturating_add(f.estimated_bytes()));
        let rows_b = self
            .rows
            .len()
            .saturating_mul(size_of::<RowEntry>())
            .saturating_add(self.split_tables.len().saturating_mul(size_of::<SplitTableMeta>()))
            .saturating_add(fences_b);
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

    /// Stack-formats `"mdr-{pane_tag:016x}-{row_idx}"` matching [`Self::row_key`] with zero heap
    /// allocation per virtual row.
    #[inline]
    pub(super) fn emit_row_key(&self, row_idx: usize, emit: &mut dyn FnMut(&str)) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut prefix = [0u8; 21];
        prefix[..4].copy_from_slice(b"mdr-");
        let tag = self.pane_tag;
        for (i, slot) in prefix[4..20].iter_mut().enumerate() {
            *slot = HEX[((tag >> (60 - i * 4)) & 0xf) as usize];
        }
        prefix[20] = b'-';
        if let Ok(p) = std::str::from_utf8(&prefix) {
            opencode_ui::virtual_key::emit_index_key(p, row_idx, emit);
        }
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

/// Whether Markdown `src` may write an image (`![alt](src)` or `![alt][ref]`), so its rendering
/// builds again as pictures land; a `![` in code only costs a rebuild.
pub(super) fn writes_image(src: &str) -> bool {
    src.contains("![")
}

/// Stable 64-bit hash of `(sid, path)` used to disambiguate simultaneous panes without `/` in keys.
pub(super) fn pane_tag(sid: &str, path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    sid.hash(&mut h);
    0xffu8.hash(&mut h);
    path.hash(&mut h);
    h.finish()
}

/// Precomputes frontmatter + Markdown virtualization plan off the UI thread (`file-read` worker)
/// using uncached `parse_with` so short-lived workers never populate thread-local parse caches.
pub(crate) fn precompute_plan(sid: &str, path: &str, raw_text: &str) -> PrebuiltPlan {
    let split = frontmatter::split(raw_text);
    let src: &str = split.body.as_ref();
    let plan = if src.is_empty() || u32::try_from(src.len()).is_err() {
        RawDocPlan::Eager { headings: Box::from([]), images: false, math: false }
    } else {
        let full_blocks = parse_with(src, super::DIALECT);
        match try_build_virtual(sid, path, 0, 0, split.rest, &split.body, &full_blocks) {
            Some(vdoc) => RawDocPlan::Virtual(Box::new(vdoc)),
            None => RawDocPlan::Eager {
                headings: scan_eager_headings(src, &full_blocks).into_boxed_slice(),
                images: writes_image(src),
                math: rune_kit::math::may_have_math(src),
            },
        }
    };
    PrebuiltPlan { raw_len: raw_text.len(), properties: split.properties, plan }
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
        return DocPlan::Eager { headings: Rc::from([]), images: false, math: false };
    }
    let full_blocks = parse_cached_with(src, super::DIALECT);
    let Some(vdoc) = try_build_virtual(sid, path, keys_rev, doc_rev, body_rest, body, &full_blocks)
    else {
        return DocPlan::Eager {
            headings: Rc::from(scan_eager_headings(src, &full_blocks)),
            images: writes_image(src),
            math: rune_kit::math::may_have_math(src),
        };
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
    let cands = super::blocks::candidate_spans(src, &lines);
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

    assemble_virtual_doc(sid, path, keys_rev, doc_rev, body_rest, body, full_blocks, ref_defs, raw_rows)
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
    let mut split_fences = Vec::new();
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

        let mut flags = encode_dir_flag(last_dir);
        if used_refs {
            flags |= FLAG_USES_REF_DEFS;
        }

        let counters = (cum_sources, cum_diffs, cum_tasks);
        if blk_range.len() == 1
            && let Block::Table(t) = first_b
            && try_push_split_table(src, src_range.clone(), t.rows.len(), top_margin, flags, counters, &mut split_tables, &mut rows)
        {
            if let Some(d) = block_dirs[blk_range.start] { last_dir = Some(d); }
            prev_mb = collapsed_bottom(first_b);
            after_heading = false;
            continue;
        }

        let fence_kind = match first_b {
            Block::Code(_) => Some(SplitFenceKind::Code),
            Block::Diff(_) => Some(SplitFenceKind::Diff),
            _ => None,
        };
        if blk_range.len() == 1
            && let Some(kind) = fence_kind
            && try_push_split_fence(src, src_range.clone(), kind, top_margin, flags, FLAG_SPLIT_FENCE, counters, &mut split_fences, &mut rows)
        {
            match kind {
                SplitFenceKind::Code => cum_sources = cum_sources.saturating_add(1),
                SplitFenceKind::Diff => cum_diffs = cum_diffs.saturating_add(1),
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
            piece_ordinal: 0,
            piece_idx: RowEntry::NO_PIECE,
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
        split_fences: split_fences.into_boxed_slice(),
        headings: headings.into_boxed_slice(),
        images: writes_image(src),
        math: rune_kit::math::may_have_math(src),
    })
}