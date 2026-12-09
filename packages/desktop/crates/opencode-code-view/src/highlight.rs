//! Lazy 128-line syntax highlight chunks backed by `rune_kit::syntax`.
//!
//! `rune_kit::syntax` cuts inputs above 128 KiB (`MAX_SOURCE`) at the last newline and stops
//! emitting ranges after 32,768 merged tokens (`MAX_TOKENS`). Lookback context is budgeted
//! against each target chunk's byte length, starts at line 1 whenever `1..=last` fits in 128 KiB,
//! and pins to fixed chunk-group anchors beyond that so consecutive chunks share an identical
//! prefix and lex incrementally through `rune_kit::syntax`'s stream lexer.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use rune_kit::syntax::{Highlight, Paint, builtin, highlight, known};

use crate::CHUNK_LINES;

/// Mirrors `rune_kit::syntax::MAX_SOURCE` (128 KiB): inputs longer than this are truncated at the
/// last newline within the cap.
const SYNTAX_MAX_SOURCE: usize = 128 * 1024;
/// Mirrors `rune_kit::syntax::MAX_TOKENS` (32,768 merged ranges per lex call).
const SYNTAX_MAX_TOKENS: usize = 32 * 1024;
/// Lookback context kept before an anchor (or chunk) once `1..=last` exceeds
/// [`SYNTAX_MAX_SOURCE`], so multi-line comments and strings opened above retain their colour
/// without starving the chunk budget or exhausting [`SYNTAX_MAX_TOKENS`].
const TAIL_CONTEXT_BYTES: usize = 8 * 1024;
/// Maximum total window size (`prefix + target`) for anchored streaming past
/// [`SYNTAX_MAX_SOURCE`]. Bounds random-jump work and `rune_kit::syntax` cache churn while
/// letting 4- and 8-chunk sequential windows lex incrementally.
const ANCHOR_WINDOW_BYTES: usize = 96 * 1024;
/// Chunk-group strides tried when pinning an anchor past [`SYNTAX_MAX_SOURCE`]. Strides below 4
/// are omitted because `rune_kit::syntax` promotes from one-shot on the second call (re-lexing
/// the prefix once) and saves work starting on the third consecutive chunk.
const ANCHOR_STRIDES: [u32; 2] = [8, 4];
/// Maximum `first` line for scanning all the way back to line 1 to check whether `1..=last` fits
/// within [`SYNTAX_MAX_SOURCE`] (covers 128 KiB files down to 16 B/line without walking tens of
/// thousands of blank lines in sparse diffs).
const MAX_WHOLE_PREFIX_LINES: u32 = CHUNK_LINES * 64;
/// Safety cap on total bytes lexed across sub-batches for a single oversized (`> 128 KiB`) chunk
/// so pathological minified input cannot stall the UI thread.
const MAX_CHUNK_LEX_BYTES: usize = 1024 * 1024;

/// Cached 128-line highlight chunk for either a `SourceLines` or a slice of lines.
pub struct HighlightChunk {
    starts: Box<[u32]>,
    hl: Box<[Highlight]>,
    line_hashes: Box<[u64]>,
}

pub type ChunkMap<K> = HashMap<K, Arc<HighlightChunk>>;

fn hash_paint(paint: Paint, h: &mut impl Hasher) {
    match paint {
        Paint::Kind(k) => {
            0u8.hash(h);
            k.hash(h);
        }
        Paint::Color(c) => {
            1u8.hash(h);
            [c.r, c.g, c.b, c.a].map(f32::to_bits).hash(h);
        }
    }
}

/// Copies highlights from `raw` at or after `base`, shifted by `shift` into chunk-local byte
/// offsets, returning `raw.len()` so callers can detect [`SYNTAX_MAX_TOKENS`] saturation.
fn collect_from(raw: &[Highlight], base: usize, shift: usize, out: &mut Vec<Highlight>) -> usize {
    let start = raw.partition_point(|(r, _)| r.end <= base);
    out.reserve(raw.len() - start);
    for (r, p) in &raw[start..] {
        out.push((r.start.max(base) - base + shift..r.end - base + shift, *p));
    }
    raw.len()
}

/// Walks backward from `start` toward line `1` while the accumulated byte length
/// (`line.len() + 1` per line) stays within `limit`. Returns `(from, bytes)`.
fn walk_back<'a>(start: u32, limit: usize, line: &impl Fn(u32) -> &'a str) -> (u32, usize) {
    let mut from = start;
    let mut bytes = 0usize;
    while from > 1 {
        let len = line(from - 1).len().saturating_add(1);
        if bytes.saturating_add(len) > limit {
            break;
        }
        from -= 1;
        bytes += len;
    }
    (from, bytes)
}

/// Sums byte lengths (`line.len() + 1` per line) for `start..end`, returning `None` if it exceeds
/// `limit`.
fn range_bytes_within<'a>(start: u32, end: u32, limit: usize, line: &impl Fn(u32) -> &'a str) -> Option<usize> {
    if end.saturating_sub(start) as usize > limit {
        return None;
    }
    let mut bytes = 0usize;
    for m in start..end {
        bytes = bytes.saturating_add(line(m).len().saturating_add(1));
        if bytes > limit {
            return None;
        }
    }
    Some(bytes)
}

/// Chooses `(from, context_bytes)` for a chunk starting at 1-based `first` with byte length
/// `chunk_bytes <= SYNTAX_MAX_SOURCE`, guaranteeing `context_bytes + chunk_bytes <= SYNTAX_MAX_SOURCE`.
fn context_window<'a>(first: u32, chunk_bytes: usize, line: &impl Fn(u32) -> &'a str) -> (u32, usize) {
    let budget = SYNTAX_MAX_SOURCE.saturating_sub(chunk_bytes);
    if first <= 1 || budget == 0 {
        return (first, 0);
    }

    if first <= MAX_WHOLE_PREFIX_LINES && (first - 1) as usize <= budget {
        let (from, bytes) = walk_back(first, budget, line);
        if from == 1 {
            return (1, bytes);
        }
    }

    let window_budget = ANCHOR_WINDOW_BYTES.saturating_sub(chunk_bytes).min(budget);
    for stride in ANCHOR_STRIDES {
        let group = CHUNK_LINES * stride;
        let anchor = ((first - 1) / group) * group + 1;
        let Some(gap) = range_bytes_within(anchor, first, window_budget, line) else {
            continue;
        };
        let (from, pre) = walk_back(anchor, TAIL_CONTEXT_BYTES, line);
        if pre.saturating_add(gap) <= window_budget {
            return (from, pre + gap);
        }
    }

    walk_back(first, TAIL_CONTEXT_BYTES.min(budget), line)
}

fn lex_with_fallback(
    buf: &str,
    base: usize,
    shift: usize,
    out: &mut Vec<Highlight>,
    lex: &impl Fn(&str, usize, usize, &mut Vec<Highlight>) -> usize,
) {
    let before = out.len();
    let total_tokens = lex(buf, base, shift, out);
    if base > 0 && total_tokens >= SYNTAX_MAX_TOKENS {
        // Prefix context exhausted `rune_kit::syntax::MAX_TOKENS` in a dense file; re-lex the
        // target slice alone so its lines receive the full 32,768-token budget.
        out.truncate(before);
        lex(&buf[base..], 0, shift, out);
    }
}

/// Highlights an oversized chunk (`chunk_bytes > SYNTAX_MAX_SOURCE`) in sub-batches of lines
/// fitting within [`SYNTAX_MAX_SOURCE`], skipping individual lines longer than the cap.
fn lex_oversized<'a>(
    first: u32,
    target: &[&'a str],
    starts: &[u32],
    line: &impl Fn(u32) -> &'a str,
    lex: &impl Fn(&str, usize, usize, &mut Vec<Highlight>) -> usize,
) -> Vec<Highlight> {
    let fetch = |m: u32| -> &'a str {
        m.checked_sub(first)
            .and_then(|d| target.get(d as usize).copied())
            .unwrap_or_else(|| line(m))
    };
    let mut hl = Vec::new();
    let mut buf = String::with_capacity(SYNTAX_MAX_SOURCE);
    let mut i = 0usize;
    let mut lexed_bytes = 0usize;
    while i < target.len() && lexed_bytes < MAX_CHUNK_LEX_BYTES {
        let first_len = target[i].len().saturating_add(1);
        if first_len > SYNTAX_MAX_SOURCE {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        let mut batch_bytes = first_len;
        while end < target.len() {
            let next_len = target[end].len().saturating_add(1);
            if batch_bytes.saturating_add(next_len) > SYNTAX_MAX_SOURCE {
                break;
            }
            batch_bytes += next_len;
            end += 1;
        }
        let cursor_line = first.saturating_add(i as u32);
        let ctx_limit = TAIL_CONTEXT_BYTES.min(SYNTAX_MAX_SOURCE - batch_bytes);
        let (from, _) = walk_back(cursor_line, ctx_limit, &fetch);
        buf.clear();
        for m in from..cursor_line {
            buf.push_str(fetch(m));
            buf.push('\n');
        }
        let base = buf.len();
        for text in &target[i..end] {
            buf.push_str(text);
            buf.push('\n');
        }
        debug_assert!(buf.len() <= SYNTAX_MAX_SOURCE);
        lex_with_fallback(&buf, base, starts[i] as usize, &mut hl, lex);
        lexed_bytes = lexed_bytes.saturating_add(buf.len());
        i = end;
    }
    hl
}

impl HighlightChunk {
    /// Lines `first..=last` of a text whose 1-based lines `line` gives, coloured with preceding
    /// context budgeted strictly inside `rune_kit::syntax`'s 128 KiB cap. Uses line 1 whenever
    /// `1..=last` fits in 128 KiB and anchored chunk-group prefixes past that so consecutive
    /// chunks lex incrementally.
    pub fn lines<'a>(lang: Option<&str>, first: u32, last: u32, line: impl Fn(u32) -> &'a str) -> Arc<Self> {
        let active = lang.is_some_and(known);
        Self::build_with(first, last, active, line, |buf, base, shift, out| {
            let raw = highlight(lang, buf);
            collect_from(&raw, base, shift, out)
        })
    }

    /// [`Self::lines`] for a background read worker, using `builtin` directly so short-lived
    /// pool threads do not hold cached 128 KiB sources in thread-local storage.
    pub fn lines_worker<'a>(lang: Option<&str>, first: u32, last: u32, line: impl Fn(u32) -> &'a str) -> Arc<Self> {
        let active = lang.is_some_and(known);
        Self::build_with(first, last, active, line, |buf, base, shift, out| {
            let raw = builtin(lang, buf);
            collect_from(&raw, base, shift, out)
        })
    }

    fn build_with<'a>(
        first: u32,
        last: u32,
        active: bool,
        line: impl Fn(u32) -> &'a str,
        lex: impl Fn(&str, usize, usize, &mut Vec<Highlight>) -> usize,
    ) -> Arc<Self> {
        let line_count = if first <= last {
            (last.saturating_sub(first) as usize).saturating_add(1)
        } else {
            0
        };
        let mut target = Vec::with_capacity(if active { line_count } else { 0 });
        let mut starts = Vec::with_capacity(line_count.saturating_add(1));
        let mut chunk_bytes = 0usize;
        for m in first..=last {
            let text = line(m);
            starts.push(chunk_bytes as u32);
            chunk_bytes = chunk_bytes.saturating_add(text.len().saturating_add(1));
            if active {
                target.push(text);
            }
        }
        starts.push(chunk_bytes as u32);

        let hl: Box<[Highlight]> = if !active || chunk_bytes == 0 {
            Box::new([])
        } else if chunk_bytes <= SYNTAX_MAX_SOURCE {
            let (from, context) = context_window(first, chunk_bytes, &line);
            let mut buf = String::with_capacity(context + chunk_bytes);
            for m in from..first {
                buf.push_str(line(m));
                buf.push('\n');
            }
            let base = buf.len();
            for text in &target {
                buf.push_str(text);
                buf.push('\n');
            }
            debug_assert!(buf.len() <= SYNTAX_MAX_SOURCE);
            let mut out = Vec::new();
            lex_with_fallback(&buf, base, 0, &mut out, &lex);
            out.into_boxed_slice()
        } else {
            lex_oversized(first, &target, &starts, &line, &lex).into_boxed_slice()
        };

        let mut line_hashes = Vec::with_capacity(line_count);
        let mut idx = 0usize;
        for offset in 0..line_count {
            let a = starts[offset] as usize;
            let b = starts[offset + 1].saturating_sub(1) as usize;
            let mut h = DefaultHasher::new();
            if a < b {
                while idx < hl.len() && hl[idx].0.end <= a {
                    idx += 1;
                }
                for (r, paint) in &hl[idx..] {
                    if r.start >= b {
                        break;
                    }
                    let s = r.start.max(a) - a;
                    let e = r.end.min(b) - a;
                    if s < e {
                        (s, e).hash(&mut h);
                        hash_paint(*paint, &mut h);
                    }
                }
            }
            line_hashes.push(h.finish());
        }
        Arc::new(Self {
            starts: starts.into_boxed_slice(),
            hl,
            line_hashes: line_hashes.into_boxed_slice(),
        })
    }

    pub fn line_hash(&self, offset: usize) -> u64 {
        self.line_hashes.get(offset).copied().unwrap_or(0)
    }

    /// Approximate heap bytes owned by this highlight chunk.
    pub fn estimated_bytes(&self) -> usize {
        self.starts.len() * std::mem::size_of::<u32>()
            + self.hl.len() * std::mem::size_of::<Highlight>()
            + self.line_hashes.len() * std::mem::size_of::<u64>()
    }

    /// Token highlights within `offset` (`0..CHUNK_LINES`), shifted to line-local byte offsets.
    pub fn line_highlights(&self, offset: usize) -> Vec<Highlight> {
        let Some(&a) = self.starts.get(offset) else {
            return Vec::new();
        };
        let b = self.starts.get(offset + 1).copied().unwrap_or(a).saturating_sub(1);
        if a >= b {
            return Vec::new();
        }
        let (a, b) = (a as usize, b as usize);
        let start_idx = self.hl.partition_point(|(r, _)| r.end <= a);
        let mut out = Vec::new();
        for (r, paint) in &self.hl[start_idx..] {
            if r.start >= b {
                break;
            }
            let s = r.start.max(a) - a;
            let e = r.end.min(b) - a;
            if s < e {
                out.push((s..e, *paint));
            }
        }
        out
    }
}
