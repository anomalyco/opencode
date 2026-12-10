//! Bounded O(hunks) bucket projection for the Review overview & hunk navigator rail.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use rune_kit::diff::{DiffMode, Line, LineKind, LineRef, Side};

use super::{
    BUCKETS, BandKind, MAX_TICKS, OverviewBand, OverviewTick, row_to_bucket, row_to_tick_bucket,
};
use crate::diff::state::DiffDocState;
use crate::notes::LineNotes;

const BIT_ADD: u8 = 1;
const BIT_DEL: u8 = 2;

/// Exact structural cache key for [`OverviewIndex`].
///
/// Keyed on `keys_rev` (row structure) rather than `rev` so async syntax highlight chunks,
/// word-wrap toggles, and selection/cursor moves never invalidate the cached hunk projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct OverviewKey {
    files_ptr: usize,
    keys_rev: u64,
    mode: DiffMode,
    only: Option<usize>,
    find_rev: u64,
    comments_rev: u64,
}

/// Cached O(hunks) projection of visible diff hunks, comments, and Find hits.
#[derive(Clone, Debug)]
pub(super) struct OverviewIndex {
    pub(super) key: OverviewKey,
    pub(super) row_count: usize,
    pub(super) bands: Vec<OverviewBand>,
    pub(super) comments: Vec<OverviewTick>,
    pub(super) finds: Vec<OverviewTick>,
}

impl OverviewIndex {
    pub(super) fn estimated_bytes(&self) -> usize {
        let bands = self
            .bands
            .capacity()
            .saturating_mul(size_of::<OverviewBand>());
        let comments = self
            .comments
            .capacity()
            .saturating_mul(size_of::<OverviewTick>());
        let finds = self
            .finds
            .capacity()
            .saturating_mul(size_of::<OverviewTick>());
        bands.saturating_add(comments).saturating_add(finds)
    }

    pub(super) fn is_empty_signals(&self) -> bool {
        self.bands.is_empty() && self.comments.is_empty() && self.finds.is_empty()
    }
}

fn band_kind_from_mask(mask: u8) -> Option<BandKind> {
    match mask & (BIT_ADD | BIT_DEL) {
        BIT_ADD => Some(BandKind::Added),
        BIT_DEL => Some(BandKind::Removed),
        m if m == (BIT_ADD | BIT_DEL) => Some(BandKind::Mixed),
        _ => None,
    }
}

fn visible_file_range(doc: &DiffDocState) -> Range<usize> {
    let n = doc.files().len();
    match doc.only() {
        Some(f) if f < n => f..f + 1,
        Some(_) => 0..0,
        None => 0..n,
    }
}

pub(super) fn compute_key<S>(
    s: &S,
    doc: &DiffDocState,
    notes: Option<&dyn LineNotes<S>>,
) -> OverviewKey {
    let comments_rev = match notes {
        Some(n) => {
            let mut h = DefaultHasher::new();
            let files = doc.files();
            for f in visible_file_range(doc) {
                if !doc.collapsed(f) {
                    (f, n.saved_comments_version(s, files[f].path())).hash(&mut h);
                }
            }
            h.finish()
        }
        None => 0,
    };
    OverviewKey {
        files_ptr: doc.files_ptr(),
        keys_rev: doc.keys_rev(),
        mode: doc.mode(),
        only: doc.only(),
        find_rev: doc.find_rev(),
        comments_rev,
    }
}

fn line_ref_of(line: &Line) -> Option<LineRef> {
    match line.kind {
        LineKind::Added => line.new.map(|n| LineRef::new(Side::New, n)),
        LineKind::Removed => line.old.map(|o| LineRef::new(Side::Old, o)),
        LineKind::Context => None,
    }
}

/// Contiguous run of changed lines inside a hunk.
///
/// Tracks all four side endpoints `(first_del, last_del, first_add, last_add)` so Split-mode
/// runs where `dels > adds` (or `adds > dels`) project across the full displayed row span.
#[derive(Default)]
struct ChangeRun {
    first_del: Option<LineRef>,
    last_del: Option<LineRef>,
    first_add: Option<LineRef>,
    last_add: Option<LineRef>,
    adds: u32,
    dels: u32,
}

impl ChangeRun {
    fn is_empty(&self) -> bool {
        self.adds == 0 && self.dels == 0
    }

    fn bounds(&self, doc: &DiffDocState, file: usize) -> Option<(usize, usize)> {
        let mut lo = usize::MAX;
        let mut hi = 0usize;
        for lr in [self.first_del, self.last_del, self.first_add, self.last_add]
            .into_iter()
            .flatten()
        {
            if let Some(r) = doc.row_of_line(file, lr.side, lr.line) {
                lo = lo.min(r);
                hi = hi.max(r);
            }
        }
        (lo != usize::MAX).then_some((lo, hi))
    }
}

pub(super) fn build_index<S>(
    s: &S,
    doc: &DiffDocState,
    notes: Option<&dyn LineNotes<S>>,
    key: OverviewKey,
) -> OverviewIndex {
    let total = doc.row_count();
    if total == 0 {
        return OverviewIndex {
            key,
            row_count: 0,
            bands: Vec::new(),
            comments: Vec::new(),
            finds: Vec::new(),
        };
    }

    let mut kind_mask = [0u8; BUCKETS];
    let mut add_counts = [0u16; BUCKETS];
    let mut del_counts = [0u16; BUCKETS];
    let mut anchor_rows = [u32::MAX; BUCKETS];
    let files = doc.files();
    let range = visible_file_range(doc);

    let mut flush_run = |f: usize, run: &ChangeRun| {
        if run.is_empty() {
            return;
        }
        let Some((lo, hi)) = run.bounds(doc, f) else {
            return;
        };
        let (b0, b1) = (row_to_bucket(lo, total), row_to_bucket(hi, total));
        let span = (b1 - b0 + 1) as u32;
        let ((aq, ar), (dq, dr)) = (
            (run.adds / span, run.adds % span),
            (run.dels / span, run.dels % span),
        );
        let mask =
            (if run.adds > 0 { BIT_ADD } else { 0 }) | (if run.dels > 0 { BIT_DEL } else { 0 });
        let anchor = (lo as u32).min(total.saturating_sub(1) as u32);
        for (off, b) in (b0..=b1).enumerate() {
            kind_mask[b] |= mask;
            let da = aq + u32::from((off as u32) < ar);
            let dd = dq + u32::from((off as u32) < dr);
            add_counts[b] = add_counts[b].saturating_add(da.min(u32::from(u16::MAX)) as u16);
            del_counts[b] = del_counts[b].saturating_add(dd.min(u32::from(u16::MAX)) as u16);
            if anchor < anchor_rows[b] {
                anchor_rows[b] = anchor;
            }
        }
    };

    for f in range.clone() {
        if doc.collapsed(f) {
            continue;
        }
        for hunk in &files[f].hunks {
            let mut run = ChangeRun::default();
            for line in &hunk.lines {
                match line.kind {
                    LineKind::Added => {
                        if let Some(lr) = line_ref_of(line) {
                            run.first_add.get_or_insert(lr);
                            run.last_add = Some(lr);
                        }
                        run.adds = run.adds.saturating_add(1);
                    }
                    LineKind::Removed => {
                        if let Some(lr) = line_ref_of(line) {
                            run.first_del.get_or_insert(lr);
                            run.last_del = Some(lr);
                        }
                        run.dels = run.dels.saturating_add(1);
                    }
                    LineKind::Context => {
                        flush_run(f, &run);
                        run = ChangeRun::default();
                    }
                }
            }
            flush_run(f, &run);
        }
    }

    let mut bands: Vec<OverviewBand> = Vec::new();
    for b in 0..BUCKETS {
        let Some(kind) = band_kind_from_mask(kind_mask[b]) else {
            continue;
        };
        let anchor = if anchor_rows[b] == u32::MAX {
            (b.saturating_mul(total) / BUCKETS) as u32
        } else {
            anchor_rows[b]
        };
        if let Some(prev) = bands.last_mut()
            && prev.kind == kind
            && usize::from(prev.end_bucket) == b
        {
            prev.end_bucket = (b + 1) as u8;
            prev.adds = prev.adds.saturating_add(add_counts[b]);
            prev.dels = prev.dels.saturating_add(del_counts[b]);
        } else {
            bands.push(OverviewBand {
                start_bucket: b as u8,
                end_bucket: (b + 1) as u8,
                kind,
                anchor_row: anchor,
                adds: add_counts[b],
                dels: del_counts[b],
            });
        }
    }
    bands.shrink_to_fit();

    let mut comment_slots = [u32::MAX; MAX_TICKS];
    if let Some(n) = notes {
        for f in range.clone() {
            if doc.collapsed(f) {
                continue;
            }
            for (side, line) in n.commented_lines(s, files[f].path()) {
                if let Some(row) = doc.row_of_line(f, side, line) {
                    let tb = row_to_tick_bucket(row, total);
                    comment_slots[tb] = comment_slots[tb].min(row as u32);
                }
            }
        }
    }
    let mut comments = compact_ticks(&comment_slots, None);
    comments.shrink_to_fit();

    let mut find_slots = [u32::MAX; MAX_TICKS];
    let mut find_active = [false; MAX_TICKS];
    let mut last_hit: Option<(usize, Side, u32)> = None;
    for (f, side, line, active) in doc.find_hit_lines() {
        if !range.contains(&f) || doc.collapsed(f) || (last_hit == Some((f, side, line)) && !active)
        {
            continue;
        }
        last_hit = Some((f, side, line));
        if let Some(row) = doc.row_of_line(f, side, line) {
            let tb = row_to_tick_bucket(row, total);
            if active {
                find_active[tb] = true;
                find_slots[tb] = row as u32;
            } else if !find_active[tb] {
                find_slots[tb] = find_slots[tb].min(row as u32);
            }
        }
    }
    let mut finds = compact_ticks(&find_slots, Some(&find_active));
    finds.shrink_to_fit();

    OverviewIndex {
        key,
        row_count: total,
        bands,
        comments,
        finds,
    }
}

fn compact_ticks(
    slots: &[u32; MAX_TICKS],
    active: Option<&[bool; MAX_TICKS]>,
) -> Vec<OverviewTick> {
    slots
        .iter()
        .enumerate()
        .filter_map(|(b, &anchor)| {
            (anchor != u32::MAX).then_some(OverviewTick {
                bucket: b as u8,
                active: active.is_some_and(|a| a[b]),
                anchor_row: anchor,
            })
        })
        .collect()
}
