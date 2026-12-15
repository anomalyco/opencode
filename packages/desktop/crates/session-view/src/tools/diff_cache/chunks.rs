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
use rune_kit::syntax::{Highlight, Highlighter, Paint, Syntax, SyntaxTheme};

use super::GapSpan;

/// Per-chunk synchronous lexing caps for lazy hunk and gap slices.
const HUNK_CHUNK_LINES: usize = 128;
const HUNK_CHUNK_MAX_BYTES: usize = 16 * 1024;

const EXTRA_PAINT_BIT: u32 = 1 << 31;

const SYNTAX_TABLE: [Syntax; 17] = [
    Syntax::Keyword,
    Syntax::String,
    Syntax::Number,
    Syntax::Comment,
    Syntax::Type,
    Syntax::Function,
    Syntax::Property,
    Syntax::Punctuation,
    Syntax::Inserted,
    Syntax::Deleted,
    Syntax::Parameter,
    Syntax::Heading,
    Syntax::Link,
    Syntax::Operator,
    Syntax::Regex,
    Syntax::Attribute,
    Syntax::Variable,
];

const fn encode_syntax(kind: Syntax) -> Option<u32> {
    Some(match kind {
        Syntax::Keyword => 0,
        Syntax::String => 1,
        Syntax::Number => 2,
        Syntax::Comment => 3,
        Syntax::Type => 4,
        Syntax::Function => 5,
        Syntax::Property => 6,
        Syntax::Punctuation => 7,
        Syntax::Inserted => 8,
        Syntax::Deleted => 9,
        Syntax::Parameter => 10,
        Syntax::Heading => 11,
        Syntax::Link => 12,
        Syntax::Operator => 13,
        Syntax::Regex => 14,
        Syntax::Attribute => 15,
        Syntax::Variable => 16,
        _ => return None,
    })
}

fn paint_bit_eq(a: Paint, b: Paint) -> bool {
    match (a, b) {
        (Paint::Kind(x), Paint::Kind(y)) => x == y,
        (Paint::Color(x), Paint::Color(y)) => {
            [x.r, x.g, x.b, x.a].map(f32::to_bits) == [y.r, y.g, y.b, y.a].map(f32::to_bits)
        }
        _ => false,
    }
}

fn encode_paint(paint: Paint, extra: &mut Vec<Paint>) -> u32 {
    if let Paint::Kind(k) = paint
        && let Some(tag) = encode_syntax(k)
    {
        return tag;
    }
    if let Some(pos) = extra.iter().position(|&p| paint_bit_eq(p, paint)) {
        return EXTRA_PAINT_BIT | (pos as u32);
    }
    debug_assert!(extra.len() < EXTRA_PAINT_BIT as usize);
    let idx = extra.len() as u32;
    extra.push(paint);
    EXTRA_PAINT_BIT | idx
}

#[inline]
fn decode_paint(tag: u32, extra: &[Paint]) -> Paint {
    if tag & EXTRA_PAINT_BIT != 0 {
        extra
            .get((tag & !EXTRA_PAINT_BIT) as usize)
            .copied()
            .unwrap_or(Paint::Kind(Syntax::Variable))
    } else {
        Paint::Kind(
            SYNTAX_TABLE
                .get(tag as usize)
                .copied()
                .unwrap_or(Syntax::Variable),
        )
    }
}

/// Compact token highlight inside a [`PreparedChunk`]: line-relative UTF-8 byte start and length
/// (`u16`, covering every line inside `HUNK_CHUNK_MAX_BYTES = 16 KiB`) plus a tagged [`Paint`]
/// (`8 B` vs `40 B` for `(Range<usize>, Paint)` on 64-bit, `-80%`).
///
/// High bit unset encodes a built-in [`Syntax`] discriminant via [`SYNTAX_TABLE`]; high bit set
/// indexes `PreparedChunk::extra` so custom linear-sRGB `Paint::Color` values and any future
/// `#[non_exhaustive]` `Syntax` variants preserve exact bit equality losslessly.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PackedDiffSpan {
    start: u16,
    len: u16,
    paint: u32,
}

const _: () = assert!(std::mem::size_of::<PackedDiffSpan>() == 8);

/// Cold CSR fallback for lines exceeding `u16::MAX` bytes (unreachable under the current
/// `16 KiB` chunk cap, guaranteeing zero panic or truncation if the cap is ever raised).
struct WideChunk {
    starts: Box<[u32]>,
    highlights: Box<[Highlight]>,
}

/// Borrowed view of one diff line's syntax highlights from a [`PreparedChunk`], iterating directly
/// over compact 8-byte [`PackedDiffSpan`]s without allocating an intermediate `Vec<Highlight>`.
#[derive(Clone, Copy)]
pub(in super::super) struct DiffLineHighlights<'a> {
    spans: &'a [PackedDiffSpan],
    extra: &'a [Paint],
    wide: &'a [Highlight],
}

impl<'a> DiffLineHighlights<'a> {
    pub(in super::super) const EMPTY: Self = Self {
        spans: &[],
        extra: &[],
        wide: &[],
    };

    #[inline]
    pub(in super::super) fn len(self) -> usize {
        if self.wide.is_empty() {
            self.spans.len()
        } else {
            self.wide.len()
        }
    }

    #[inline]
    pub(in super::super) fn is_empty(self) -> bool {
        self.spans.is_empty() && self.wide.is_empty()
    }

    #[inline]
    pub(in super::super) fn iter(self) -> impl Iterator<Item = (usize, usize, Paint)> + 'a {
        let extra = self.extra;
        let packed = self.spans.iter().map(move |s| {
            let start = s.start as usize;
            let end = start + s.len as usize;
            (start, end, decode_paint(s.paint, extra))
        });
        let wide = self.wide.iter().map(|(r, p)| (r.start, r.end, *p));
        packed.chain(wide)
    }

    /// Converts this line's highlights directly into themed [`rune::Span`]s without allocating an
    /// intermediate `Vec<Highlight>`, matching `SyntaxTheme::spans(highlights, 0)` (color plus
    /// per-kind font weight overrides).
    pub(in super::super) fn to_spans(self, theme: &SyntaxTheme) -> Vec<rune::Span> {
        rune::text::record_spans_converted(self.len());
        let mut out = Vec::with_capacity(self.len());
        for (start, end, paint) in self.iter() {
            if u32::try_from(start).is_err() || u32::try_from(end).is_err() {
                break;
            }
            let mut sp = rune::Span::new(start, end);
            sp.color = Some(theme.paint(paint));
            if let Paint::Kind(k) = paint {
                sp.weight = theme.weight(k);
            }
            out.push(sp);
        }
        out
    }
}

/// Compact CSR per-line syntax highlight slices for one bounded chunk of a hunk or gap, stored in
/// original line UTF-8 byte offsets (before tab expansion) and resolved to theme colours per view.
///
/// `starts` holds `line_count + 1` CSR offsets (`4 B`/line) into 8-byte `spans` (`PackedDiffSpan`);
/// `extra` deduplicates any custom `Paint::Color` or unknown `Syntax` values; `wide` stays `None`
/// for all chunks under `u16::MAX` bytes per line.
pub(super) struct PreparedChunk {
    starts: Box<[u32]>,
    spans: Box<[PackedDiffSpan]>,
    extra: Box<[Paint]>,
    wide: Option<Box<WideChunk>>,
}

impl PreparedChunk {
    fn empty() -> Self {
        Self {
            starts: Box::default(),
            spans: Box::default(),
            extra: Box::default(),
            wide: None,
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

    #[inline]
    pub(super) fn line_highlights(&self, local_li: usize) -> DiffLineHighlights<'_> {
        if let Some(wide) = &self.wide {
            let (Some(&a), Some(&b)) = (wide.starts.get(local_li), wide.starts.get(local_li + 1))
            else {
                return DiffLineHighlights::EMPTY;
            };
            return DiffLineHighlights {
                spans: &[],
                extra: &[],
                wide: wide.highlights.get(a as usize..b as usize).unwrap_or(&[]),
            };
        }
        let (Some(&a), Some(&b)) = (self.starts.get(local_li), self.starts.get(local_li + 1))
        else {
            return DiffLineHighlights::EMPTY;
        };
        DiffLineHighlights {
            spans: self.spans.get(a as usize..b as usize).unwrap_or(&[]),
            extra: &self.extra,
            wide: &[],
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let mut bytes = self
            .starts
            .len()
            .saturating_mul(std::mem::size_of::<u32>())
            .saturating_add(
                self.spans
                    .len()
                    .saturating_mul(std::mem::size_of::<PackedDiffSpan>()),
            )
            .saturating_add(
                self.extra
                    .len()
                    .saturating_mul(std::mem::size_of::<Paint>()),
            );
        if let Some(wide) = &self.wide {
            bytes = bytes
                .saturating_add(std::mem::size_of::<WideChunk>())
                .saturating_add(wide.starts.len().saturating_mul(std::mem::size_of::<u32>()))
                .saturating_add(
                    wide.highlights
                        .len()
                        .saturating_mul(std::mem::size_of::<Highlight>()),
                );
        }
        bytes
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

/// Slices strictly forward, non-overlapping chunk syntax tokens into compact 8-byte CSR
/// [`PackedDiffSpan`]s in a single linear pass (`O(lines + tokens)`).
fn slice_tokens_by_line(
    lines: &[Line],
    starts: &[usize],
    old_tokens: &[Highlight],
    new_tokens: &[Highlight],
) -> PreparedChunk {
    let mut csr_starts = Vec::with_capacity(lines.len().saturating_add(1));
    let mut spans = Vec::with_capacity(old_tokens.len().max(new_tokens.len()));
    let mut extra = Vec::new();
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;

    for (l, &at) in lines.iter().zip(starts.iter()) {
        csr_starts.push(u32::try_from(spans.len()).unwrap_or(u32::MAX));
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
                    let (Ok(start), Ok(len)) = (u16::try_from(s), u16::try_from(e - s)) else {
                        return slice_tokens_by_line_wide(lines, starts, old_tokens, new_tokens);
                    };
                    spans.push(PackedDiffSpan {
                        start,
                        len,
                        paint: encode_paint(*paint, &mut extra),
                    });
                }
                if r.end <= end {
                    *cursor = idx + 1;
                }
                idx += 1;
            }
        }
    }
    csr_starts.push(u32::try_from(spans.len()).unwrap_or(u32::MAX));

    PreparedChunk {
        starts: csr_starts.into_boxed_slice(),
        spans: spans.into_boxed_slice(),
        extra: extra.into_boxed_slice(),
        wide: None,
    }
}

/// Cold fallback for [`slice_tokens_by_line`] when any single line exceeds `u16::MAX` bytes.
#[cold]
#[inline(never)]
fn slice_tokens_by_line_wide(
    lines: &[Line],
    starts: &[usize],
    old_tokens: &[Highlight],
    new_tokens: &[Highlight],
) -> PreparedChunk {
    let mut csr_starts = Vec::with_capacity(lines.len().saturating_add(1));
    let mut highlights = Vec::with_capacity(old_tokens.len().max(new_tokens.len()));
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;

    for (l, &at) in lines.iter().zip(starts.iter()) {
        csr_starts.push(u32::try_from(highlights.len()).unwrap_or(u32::MAX));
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
                    highlights.push((s..e, *paint));
                }
                if r.end <= end {
                    *cursor = idx + 1;
                }
                idx += 1;
            }
        }
    }
    csr_starts.push(u32::try_from(highlights.len()).unwrap_or(u32::MAX));

    PreparedChunk {
        starts: Box::default(),
        spans: Box::default(),
        extra: Box::default(),
        wide: Some(Box::new(WideChunk {
            starts: csr_starts.into_boxed_slice(),
            highlights: highlights.into_boxed_slice(),
        })),
    }
}

/// Slices strictly forward, non-overlapping tokens for one joined unchanged gap chunk into compact
/// 8-byte CSR [`PackedDiffSpan`]s in a single linear pass (`O(lines + tokens)`).
fn slice_single_side_tokens(
    starts: &[usize],
    lens: &[usize],
    tokens: &[Highlight],
) -> PreparedChunk {
    let mut csr_starts = Vec::with_capacity(starts.len().saturating_add(1));
    let mut spans = Vec::with_capacity(tokens.len());
    let mut extra = Vec::new();
    let mut cursor = 0usize;

    for (&at, &len) in starts.iter().zip(lens.iter()) {
        csr_starts.push(u32::try_from(spans.len()).unwrap_or(u32::MAX));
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
                    let (Ok(start), Ok(span_len)) = (u16::try_from(s), u16::try_from(e - s)) else {
                        return slice_single_side_tokens_wide(starts, lens, tokens);
                    };
                    spans.push(PackedDiffSpan {
                        start,
                        len: span_len,
                        paint: encode_paint(*paint, &mut extra),
                    });
                }
                if r.end <= end {
                    cursor = idx + 1;
                }
                idx += 1;
            }
        }
    }
    csr_starts.push(u32::try_from(spans.len()).unwrap_or(u32::MAX));

    PreparedChunk {
        starts: csr_starts.into_boxed_slice(),
        spans: spans.into_boxed_slice(),
        extra: extra.into_boxed_slice(),
        wide: None,
    }
}

/// Cold fallback for [`slice_single_side_tokens`] when any single line exceeds `u16::MAX` bytes.
#[cold]
#[inline(never)]
fn slice_single_side_tokens_wide(
    starts: &[usize],
    lens: &[usize],
    tokens: &[Highlight],
) -> PreparedChunk {
    let mut csr_starts = Vec::with_capacity(starts.len().saturating_add(1));
    let mut highlights = Vec::with_capacity(tokens.len());
    let mut cursor = 0usize;

    for (&at, &len) in starts.iter().zip(lens.iter()) {
        csr_starts.push(u32::try_from(highlights.len()).unwrap_or(u32::MAX));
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
                    highlights.push((s..e, *paint));
                }
                if r.end <= end {
                    cursor = idx + 1;
                }
                idx += 1;
            }
        }
    }
    csr_starts.push(u32::try_from(highlights.len()).unwrap_or(u32::MAX));

    PreparedChunk {
        starts: Box::default(),
        spans: Box::default(),
        extra: Box::default(),
        wide: Some(Box::new(WideChunk {
            starts: csr_starts.into_boxed_slice(),
            highlights: highlights.into_boxed_slice(),
        })),
    }
}
