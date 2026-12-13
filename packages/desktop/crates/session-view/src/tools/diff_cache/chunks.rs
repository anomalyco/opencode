//! Chunked lazy syntax-highlight slices for inline tool diffs (`tools::diff_cache`).
//!
//! Splits each hunk or expanded unchanged gap into bounded `<= 128`-line / `<= 16 KiB` slices
//! (including the `+1` synthetic `\n` per line) so Frame 1 of a large Write/Edit diff lexes only
//! the visible viewport chunk(s) instead of the entire hunk. Single lines exceeding `16 KiB`
//! (including `\n`) form a 1-line chunk that draws plain; multi-line block comments or strings
//! spanning a chunk boundary reset at the chunk boundary (small hunks `<= 128` lines / `<= 16 KiB`
//! stay in a single chunk with full cross-line context).

use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

use rune_kit::diff::{FileDiff, Hunk, Line, LineKind};
use rune_kit::syntax::{Highlight, Highlighter};

use super::GapSpan;

/// Per-chunk synchronous lexing caps for lazy hunk and gap slices.
const HUNK_CHUNK_LINES: usize = 128;
const HUNK_CHUNK_MAX_BYTES: usize = 16 * 1024;

/// Flat per-line syntax highlight slices for one bounded chunk of a hunk or gap, stored in
/// original line UTF-8 byte offsets (before tab expansion) and resolved to theme colours per view.
pub(super) struct PreparedChunk {
    line_highlights: Box<[Highlight]>,
    line_token_ranges: Box<[Range<usize>]>,
}

impl PreparedChunk {
    fn empty() -> Self {
        Self {
            line_highlights: Box::default(),
            line_token_ranges: Box::default(),
        }
    }

    pub(super) fn build_hunk_slice(
        h: &Hunk,
        range: Range<usize>,
        lang: Option<&'static str>,
    ) -> Self {
        let slice = h.lines.get(range).unwrap_or(&[]);
        let n = slice.len();
        if n == 0 || lang.is_none_or(|l| !rune_kit::syntax::known(l)) {
            return Self::empty();
        }
        if n == 1 && slice[0].text.len().saturating_add(1) > HUNK_CHUNK_MAX_BYTES {
            return Self::empty();
        }
        let mut old_cap: usize = 0;
        let mut new_cap: usize = 0;
        let mut has_removed = false;
        let mut has_new_side = false;
        for l in slice {
            let line_bytes = l.text.len().saturating_add(1);
            match l.kind {
                LineKind::Context => {
                    old_cap = old_cap.saturating_add(line_bytes);
                    new_cap = new_cap.saturating_add(line_bytes);
                    has_new_side = true;
                }
                LineKind::Added => {
                    new_cap = new_cap.saturating_add(line_bytes);
                    has_new_side = true;
                }
                LineKind::Removed => {
                    old_cap = old_cap.saturating_add(line_bytes);
                    has_removed = true;
                }
            }
        }
        let mut old = if has_removed {
            String::with_capacity(old_cap)
        } else {
            String::new()
        };
        let mut new = if has_new_side {
            String::with_capacity(new_cap)
        } else {
            String::new()
        };
        let mut starts = Vec::with_capacity(n);
        for l in slice {
            match l.kind {
                LineKind::Removed => {
                    starts.push(old.len());
                    old.push_str(&l.text);
                    old.push('\n');
                }
                LineKind::Added => {
                    starts.push(new.len());
                    new.push_str(&l.text);
                    new.push('\n');
                }
                LineKind::Context => {
                    starts.push(new.len());
                    new.push_str(&l.text);
                    new.push('\n');
                    if has_removed {
                        old.push_str(&l.text);
                        old.push('\n');
                    }
                }
            }
        }
        let hl = Highlighter::builtin();
        let old_tokens: Rc<[Highlight]> = if has_removed && !old.is_empty() {
            hl.highlight(lang, &old)
        } else {
            Rc::from([])
        };
        let new_tokens: Rc<[Highlight]> = if has_new_side && !new.is_empty() {
            hl.highlight(lang, &new)
        } else {
            Rc::from([])
        };
        drop(old);
        drop(new);
        if old_tokens.is_empty() && new_tokens.is_empty() {
            return Self::empty();
        }
        slice_tokens_by_line(slice, &starts, &old_tokens, &new_tokens)
    }

    pub(super) fn build_gap_slice(
        fd: &FileDiff,
        gap: GapSpan,
        range: Range<usize>,
        lang: Option<&'static str>,
    ) -> Self {
        let n = range.len();
        if n == 0 || lang.is_none_or(|l| !rune_kit::syntax::known(l)) {
            return Self::empty();
        }
        let mut cap: usize = 0;
        for off in range.clone() {
            let off_u32 = off as u32;
            let line = fd
                .context_line(
                    gap.old_start.saturating_add(off_u32),
                    gap.new_start.saturating_add(off_u32),
                )
                .unwrap_or("");
            cap = cap.saturating_add(line.len().saturating_add(1));
        }
        if n == 1 && cap > HUNK_CHUNK_MAX_BYTES {
            return Self::empty();
        }
        let mut text = String::with_capacity(cap);
        let mut starts = Vec::with_capacity(n);
        let mut lens = Vec::with_capacity(n);
        for off in range {
            let off_u32 = off as u32;
            let line = fd
                .context_line(
                    gap.old_start.saturating_add(off_u32),
                    gap.new_start.saturating_add(off_u32),
                )
                .unwrap_or("");
            starts.push(text.len());
            lens.push(line.len());
            text.push_str(line);
            text.push('\n');
        }
        let tokens: Rc<[Highlight]> = if !text.is_empty() {
            Highlighter::builtin().highlight(lang, &text)
        } else {
            Rc::from([])
        };
        drop(text);
        if tokens.is_empty() {
            return Self::empty();
        }
        slice_single_side_tokens(&starts, &lens, &tokens)
    }

    pub(super) fn line_highlights(&self, local_li: usize) -> &[Highlight] {
        self.line_token_ranges
            .get(local_li)
            .and_then(|r| self.line_highlights.get(r.clone()))
            .unwrap_or(&[])
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.line_highlights
            .len()
            .saturating_mul(std::mem::size_of::<Highlight>())
            .saturating_add(
                self.line_token_ranges
                    .len()
                    .saturating_mul(std::mem::size_of::<Range<usize>>()),
            )
    }
}

/// Chunked lazy syntax-highlight table for one hunk or unchanged gap: partitions lines into
/// `<= 128`-line / `<= 16 KiB` slices so only chunks rendered in the viewport lex and retain tokens.
pub(super) struct PreparedHunk {
    chunk_starts: Box<[u32]>,
    pub(super) chunks: Box<[OnceLock<PreparedChunk>]>,
    line_count: usize,
}

impl PreparedHunk {
    fn empty() -> Self {
        Self {
            chunk_starts: Box::default(),
            chunks: Box::default(),
            line_count: 0,
        }
    }

    fn partition_lines(n: usize, mut line_bytes: impl FnMut(usize) -> usize) -> Self {
        let mut starts = Vec::with_capacity(n.div_ceil(HUNK_CHUNK_LINES));
        let mut i = 0usize;
        while i < n {
            starts.push(i as u32);
            let mut count = 1usize;
            let mut bytes = line_bytes(i).saturating_add(1);
            i += 1;
            while i < n && count < HUNK_CHUNK_LINES {
                let next_b = line_bytes(i).saturating_add(1);
                if bytes.saturating_add(next_b) > HUNK_CHUNK_MAX_BYTES {
                    break;
                }
                bytes = bytes.saturating_add(next_b);
                count += 1;
                i += 1;
            }
        }
        let chunks = (0..starts.len()).map(|_| OnceLock::new()).collect();
        Self {
            chunk_starts: starts.into_boxed_slice(),
            chunks,
            line_count: n,
        }
    }

    pub(super) fn for_hunk(h: &Hunk, lang: Option<&'static str>) -> Self {
        let n = h.lines.len();
        if n == 0 || lang.is_none_or(|l| !rune_kit::syntax::known(l)) {
            return Self::empty();
        }
        Self::partition_lines(n, |i| h.lines[i].text.len())
    }

    pub(super) fn for_gap(fd: &FileDiff, gap: GapSpan, lang: Option<&'static str>) -> Self {
        let n = gap.len as usize;
        if n == 0 || lang.is_none_or(|l| !rune_kit::syntax::known(l)) {
            return Self::empty();
        }
        Self::partition_lines(n, |i| {
            let off = i as u32;
            fd.context_line(
                gap.old_start.saturating_add(off),
                gap.new_start.saturating_add(off),
            )
            .map_or(0, str::len)
        })
    }

    #[inline]
    pub(super) fn chunk_for_line(&self, li: usize) -> Option<(usize, Range<usize>, usize)> {
        if li >= self.line_count || self.chunk_starts.is_empty() {
            return None;
        }
        let ci = self
            .chunk_starts
            .partition_point(|&s| (s as usize) <= li)
            .checked_sub(1)?;
        let start = self.chunk_starts[ci] as usize;
        let end = self
            .chunk_starts
            .get(ci + 1)
            .map_or(self.line_count, |&s| s as usize);
        Some((ci, start..end, li - start))
    }

    pub(super) fn shell_bytes(&self) -> usize {
        self.chunk_starts
            .len()
            .saturating_mul(std::mem::size_of::<u32>())
            .saturating_add(
                self.chunks
                    .len()
                    .saturating_mul(std::mem::size_of::<OnceLock<PreparedChunk>>()),
            )
    }
}

/// Slices strictly forward, non-overlapping chunk syntax tokens into per-line relative ranges
/// in a single linear pass (`O(lines + tokens)`).
fn slice_tokens_by_line(
    lines: &[Line],
    starts: &[usize],
    old_tokens: &[Highlight],
    new_tokens: &[Highlight],
) -> PreparedChunk {
    let mut line_highlights = Vec::with_capacity(old_tokens.len().max(new_tokens.len()));
    let mut line_token_ranges = Vec::with_capacity(lines.len());
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;

    for (l, &at) in lines.iter().zip(starts.iter()) {
        let tok_start = line_highlights.len();
        let end = at + l.text.len();
        if at < end {
            let (tokens, cursor) = if l.kind == LineKind::Removed {
                (old_tokens, &mut old_cursor)
            } else {
                (new_tokens, &mut new_cursor)
            };
            while *cursor < tokens.len() && tokens[*cursor].0.end <= at {
                *cursor += 1;
            }
            let mut idx = *cursor;
            while idx < tokens.len() {
                let (r, paint) = &tokens[idx];
                if r.start >= end {
                    break;
                }
                let s = r.start.max(at) - at;
                let e = r.end.min(end) - at;
                if s < e {
                    line_highlights.push((s..e, *paint));
                }
                if r.end <= end {
                    *cursor = idx + 1;
                }
                idx += 1;
            }
        }
        line_token_ranges.push(tok_start..line_highlights.len());
    }

    PreparedChunk {
        line_highlights: line_highlights.into_boxed_slice(),
        line_token_ranges: line_token_ranges.into_boxed_slice(),
    }
}

/// Slices strictly forward, non-overlapping tokens for one joined unchanged gap chunk into
/// per-line relative ranges in a single linear pass (`O(lines + tokens)`).
fn slice_single_side_tokens(
    starts: &[usize],
    lens: &[usize],
    tokens: &[Highlight],
) -> PreparedChunk {
    let mut line_highlights = Vec::with_capacity(tokens.len());
    let mut line_token_ranges = Vec::with_capacity(starts.len());
    let mut cursor = 0usize;

    for (&at, &len) in starts.iter().zip(lens.iter()) {
        let tok_start = line_highlights.len();
        let end = at + len;
        if at < end {
            while cursor < tokens.len() && tokens[cursor].0.end <= at {
                cursor += 1;
            }
            let mut idx = cursor;
            while idx < tokens.len() {
                let (r, paint) = &tokens[idx];
                if r.start >= end {
                    break;
                }
                let s = r.start.max(at) - at;
                let e = r.end.min(end) - at;
                if s < e {
                    line_highlights.push((s..e, *paint));
                }
                if r.end <= end {
                    cursor = idx + 1;
                }
                idx += 1;
            }
        }
        line_token_ranges.push(tok_start..line_highlights.len());
    }

    PreparedChunk {
        line_highlights: line_highlights.into_boxed_slice(),
        line_token_ranges: line_token_ranges.into_boxed_slice(),
    }
}
