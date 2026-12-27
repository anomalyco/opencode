//! Content-addressed keys, gap spans, row items, and stack-formatted virtual row keys for
//! `tools::diff_cache` and `tools::diff`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune_kit::diff::{FileDiff, LineKind, Side};
use rune_kit::syntax::{LEXER_DIGEST, web_ready_generation};
use rustc_hash::FxHasher;

/// Built-in highlighter identity (`Highlighter::builtin()`).
pub(super) const BUILTIN_HIGHLIGHTER_ID: u64 = 0;

/// One collapsible unchanged-line gap before a hunk (or after the last hunk) of a
/// source-backed [`FileDiff`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in super::super) struct GapSpan {
    pub(in super::super) index: usize,
    pub(in super::super) old_start: u32,
    pub(in super::super) new_start: u32,
    pub(in super::super) len: u32,
}

/// Computes the unchanged-line gaps before each hunk and after the last hunk for a source-backed
/// [`FileDiff`], matching `rune-kit`'s `gaps_with_len`. Returns an empty `Vec` for patch-only
/// or zero-hunk diffs.
pub(in super::super) fn file_gaps(fd: &FileDiff) -> Vec<GapSpan> {
    if !fd.expandable() || fd.hunks.is_empty() {
        return Vec::new();
    }
    let Some(old_len) = fd.old_len() else {
        return Vec::new();
    };
    let max_end = u64::from(old_len) + 1;
    let clamp = |v: u64| v.min(u64::from(u32::MAX)) as u32;
    let mut out = Vec::with_capacity(fd.hunks.len() + 1);
    let (mut old, mut new) = (1u64, 1u64);
    for (gi, h) in fd.hunks.iter().enumerate() {
        let target = h.first_u64(Side::Old).min(max_end);
        let len = clamp(target.saturating_sub(old));
        out.push(GapSpan {
            index: gi,
            old_start: clamp(old),
            new_start: clamp(new),
            len,
        });
        old = h.end_u64(Side::Old);
        new = h.end_u64(Side::New);
    }
    let tail = clamp(max_end.saturating_sub(old));
    out.push(GapSpan {
        index: fd.hunks.len(),
        old_start: clamp(old),
        new_start: clamp(new),
        len: tail,
    });
    out
}

/// One row of a diff: a hunk's line, an expanded unchanged line from a folded gap, a clickable
/// gap expand/collapse row, or the quiet separator row between two patch-only hunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Item {
    Line(usize, usize),
    Separator(usize),
    Gap(usize),
    GapCollapse(usize),
    GapLine(usize, usize),
}

/// Content-addressed key for width- and palette-independent diff preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct DiffKey {
    pub(super) content_fx: u64,
    pub(super) content_sip: u64,
    pub(super) hunk_count: usize,
    pub(super) row_count: usize,
    pub(super) line_count: usize,
    pub(super) text_bytes: usize,
    pub(super) old_side_bytes: usize,
    pub(super) new_side_bytes: usize,
    pub(super) expandable: bool,
    pub(super) old_len: Option<u32>,
    pub(super) new_len: Option<u32>,
    pub(super) lang: Option<&'static str>,
    pub(super) highlighter_id: u64,
    pub(super) lexer_digest: &'static str,
    pub(super) web_syntax_gen: u64,
}

impl DiffKey {
    pub(super) fn compute(fd: &FileDiff, gaps: &[GapSpan], lang: Option<&'static str>) -> Self {
        let mut fx = FxHasher::default();
        let mut sip = DefaultHasher::new();
        let hunk_count = fd.hunks.len();
        let expandable = fd.expandable();
        let old_len = fd.old_len();
        let new_len = fd.new_len();
        (hunk_count, expandable, old_len, new_len).hash(&mut fx);
        (hunk_count, expandable, old_len, new_len).hash(&mut sip);
        let mut line_count: usize = 0;
        let mut text_bytes: usize = 0;
        let mut old_side_bytes: usize = 0;
        let mut new_side_bytes: usize = 0;
        for h in &fd.hunks {
            let n = h.lines.len();
            line_count = line_count.saturating_add(n);
            n.hash(&mut fx);
            n.hash(&mut sip);
            for l in &h.lines {
                let tag: u8 = match l.kind {
                    LineKind::Context => 0,
                    LineKind::Added => 1,
                    LineKind::Removed => 2,
                };
                let len = l.text.len();
                text_bytes = text_bytes.saturating_add(len);
                let line_with_nl = len.saturating_add(1);
                match l.kind {
                    LineKind::Context => {
                        old_side_bytes = old_side_bytes.saturating_add(line_with_nl);
                        new_side_bytes = new_side_bytes.saturating_add(line_with_nl);
                    }
                    LineKind::Added => {
                        new_side_bytes = new_side_bytes.saturating_add(line_with_nl);
                    }
                    LineKind::Removed => {
                        old_side_bytes = old_side_bytes.saturating_add(line_with_nl);
                    }
                }
                tag.hash(&mut fx);
                tag.hash(&mut sip);
                len.hash(&mut fx);
                len.hash(&mut sip);
                fx.write(l.text.as_bytes());
                sip.write(l.text.as_bytes());
            }
        }
        let mut non_empty_gaps: usize = 0;
        for g in gaps {
            if g.len == 0 {
                continue;
            }
            non_empty_gaps = non_empty_gaps.saturating_add(1);
            g.hash(&mut fx);
            g.hash(&mut sip);
            for off in 0..g.len {
                let line = fd
                    .context_line(
                        g.old_start.saturating_add(off),
                        g.new_start.saturating_add(off),
                    )
                    .unwrap_or("");
                line.len().hash(&mut fx);
                line.len().hash(&mut sip);
                fx.write(line.as_bytes());
                sip.write(line.as_bytes());
            }
        }
        let row_count = if gaps.is_empty() {
            line_count.saturating_add(hunk_count.saturating_sub(1))
        } else {
            line_count.saturating_add(non_empty_gaps)
        };
        Self {
            content_fx: fx.finish(),
            content_sip: sip.finish(),
            hunk_count,
            row_count,
            line_count,
            text_bytes,
            old_side_bytes,
            new_side_bytes,
            expandable,
            old_len,
            new_len,
            lang,
            highlighter_id: BUILTIN_HIGHLIGHTER_ID,
            lexer_digest: LEXER_DIGEST,
            web_syntax_gen: web_ready_generation(),
        }
    }
}

const LINE_KEY_COUNT: usize = 2048;
const GAPL_KEY_COUNT: usize = 1024;
const SMALL_KEY_COUNT: usize = 64;

/// Formats the short virtual row key for `item` inside `prepared` onto a stack buffer and passes
/// it to `emit` without heap allocation, covering up to 2,048 hunk lines, 1,024 expanded gap
/// lines, and 64 hunks/gaps (matching the prior static-table bounds). Returns `false` without
/// calling `emit` when `item` is outside those bounds so the caller can emit its fallback key.
#[inline]
pub(in super::super) fn with_virtual_row_key(
    prepared: &super::PreparedDiff,
    item: Item,
    emit: &mut (dyn FnMut(&str) + '_),
) -> bool {
    let (prefix, idx, limit) = match item {
        Item::Line(hi, li) => (
            b'l',
            prepared.hunk_line_base(hi).saturating_add(li),
            LINE_KEY_COUNT,
        ),
        Item::GapLine(gi, off) => (
            b'e',
            prepared.gap_line_base(gi).saturating_add(off),
            GAPL_KEY_COUNT,
        ),
        Item::Separator(hi) => (b's', hi, SMALL_KEY_COUNT),
        Item::Gap(gi) => (b'g', gi, SMALL_KEY_COUNT),
        Item::GapCollapse(gi) => (b'c', gi, SMALL_KEY_COUNT),
    };
    if idx >= limit {
        return false;
    }
    // 1 ASCII prefix byte + at most 20 decimal digits for 64-bit `usize` (<= 21 <= 24).
    let mut buf = [0u8; 24];
    let mut pos = buf.len();
    let mut n = idx;
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    pos -= 1;
    buf[pos] = prefix;
    emit(std::str::from_utf8(&buf[pos..]).unwrap_or(""));
    true
}
