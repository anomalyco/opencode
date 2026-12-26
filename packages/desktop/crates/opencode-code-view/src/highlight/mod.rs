//! Bounded incremental syntax-highlighting pool backed by
//! `rune_kit::syntax::{SyntaxSession, SyntaxSessionPool}`.
//!
//! Replaces the legacy `120 KiB` prefix-copy chunking workaround (which collided with
//! `rune_kit::syntax`'s one-shot `128 KiB` / `32,768`-token ceilings and missed incremental
//! lexing past `120 KiB`). Whole-file sessions carry exact multiline lexical state with no
//! document-size cutoff, stay bounded by explicit entry and byte caps, and settle large
//! viewport jumps off the UI thread so visible text and copy stay responsive while `Pending`
//! lines render preserved or plain spans.

mod pool;
mod queue;
mod worker;

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use rune::ColorSpan;
use rune_kit::diff::Side;
use rune_kit::syntax::{Highlight, LineStatus, Paint, Syntax, SyntaxSession, SyntaxTheme};

pub use pool::{
    SYNTAX_POOL_ACTIVE_SWEEP_BYTES, SYNTAX_POOL_MAX_BYTES, SYNTAX_POOL_MAX_SESSIONS,
    compact_syntax_pool, sweep_syntax_pool, syntax_pool_overhead_bytes,
};
pub use queue::register_syntax_waker;
#[cfg(target_arch = "wasm32")]
pub use crate::core_ops::step_wasm_slice;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use pool::{remove_diff_doc, remove_file_doc, remove_if_content, remove_session};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use queue::{
    has_any_diff_job, has_job_for, queue_has_capacity, settled_epoch, worker_available,
};
pub(crate) use worker::{ChunkQuery, FilePrewarm, RefreshOutcome};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use worker::{
    prewarm_diff_chunk, prewarm_file_chunks, request_recovery, request_settle, try_refresh_chunk,
    ui_chunk,
};
#[cfg(target_arch = "wasm32")]
pub(crate) use crate::core_ops::{
    has_any_diff_job, has_job_for, prewarm_file_chunks, queue_has_capacity, remove_diff_doc,
    remove_file_doc, remove_if_content, remove_session, request_recovery, request_settle,
    settled_epoch, try_refresh_chunk, worker_available,
};

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn ui_chunk(
    query: ChunkQuery<'_>,
    build_source: impl FnOnce() -> Arc<str>,
) -> Arc<HighlightChunk> {
    let mut build_source = Some(build_source);
    crate::core_ops::ui_chunk(query, &mut || {
        build_source.take().map_or_else(|| Arc::<str>::from(""), |f| f())
    })
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn prewarm_diff_chunk(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    build_source: impl FnOnce() -> Arc<str>,
) -> Arc<HighlightChunk> {
    let mut build_source = Some(build_source);
    crate::core_ops::prewarm_diff_chunk(key, lang, content_id, base_line, first, last, &mut || {
        build_source.take().map_or_else(|| Arc::<str>::from(""), |f| f())
    })
}

/// Direct `workspace_code`-owned highlight entrypoints registered in [`crate::core_ops`].
#[cfg(target_arch = "wasm32")]
pub(crate) mod raw {
    use std::rc::Rc;
    use std::sync::Arc;

    use rune::ColorSpan;
    use rune_kit::syntax::{Highlight, SyntaxTheme};

    use super::{ChunkQuery, HighlightChunk, SessionKey, worker};
    pub(crate) use super::pool::{
        remove_diff_doc, remove_file_doc, remove_if_content, remove_session,
    };
    pub(crate) use super::queue::{
        has_any_diff_job, has_job_for, queue_has_capacity, settled_epoch, worker_available,
    };
    pub(crate) use super::worker::{
        prewarm_file_chunks, request_recovery, request_settle, step_wasm_slice, try_refresh_chunk,
    };

    pub(crate) fn chunk_empty(line_count: usize, pending: bool) -> Arc<HighlightChunk> {
        HighlightChunk::empty_impl(line_count, pending)
    }

    pub(crate) fn chunk_from_source(
        lang: Option<&str>,
        src: &str,
        first: u32,
        last: u32,
    ) -> Arc<HighlightChunk> {
        HighlightChunk::from_source_impl(lang, src, first, last)
    }

    pub(crate) fn line_highlights(chunk: &HighlightChunk, offset: usize) -> Vec<Highlight> {
        chunk.line_highlights_impl(offset)
    }

    pub(crate) fn line_color_spans(
        chunk: &HighlightChunk,
        offset: usize,
        len: usize,
        syntax: &SyntaxTheme,
    ) -> Option<Rc<[ColorSpan]>> {
        chunk.line_color_spans_impl(offset, len, syntax)
    }

    pub(crate) fn empty_color_spans() -> Rc<[ColorSpan]> {
        super::empty_color_spans_impl()
    }

    pub(crate) fn ui_chunk(
        query: ChunkQuery<'_>,
        build_source: &mut dyn FnMut() -> Arc<str>,
    ) -> Arc<HighlightChunk> {
        worker::ui_chunk(query, build_source)
    }

    pub(crate) fn prewarm_diff_chunk(
        key: SessionKey,
        lang: &'static str,
        content_id: u64,
        base_line: u32,
        first: u32,
        last: u32,
        build_source: &mut dyn FnMut() -> Arc<str>,
    ) -> Arc<HighlightChunk> {
        worker::prewarm_diff_chunk(key, lang, content_id, base_line, first, last, build_source)
    }
}

static NEXT_DOC_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_CONTENT_ID: AtomicU64 = AtomicU64::new(1);
static PENDING_DOCS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn next_doc_id() -> u64 {
    NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn next_content_id() -> u64 {
    NEXT_CONTENT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Whether any open [`CodeDocState`](crate::CodeDocState) or [`DiffDocState`](crate::DiffDocState)
/// currently holds a `Pending` highlight chunk awaiting background settlement.
pub fn any_pending_docs() -> bool {
    PENDING_DOCS.load(Ordering::Relaxed) > 0
}

/// RAII per-document pending-highlight flag maintaining the exact global [`PENDING_DOCS`] count
/// without requiring `impl Drop` on outer state structs (preserving partial-move ergonomics).
#[derive(Default)]
pub(crate) struct PendingFlag(AtomicBool);

impl PendingFlag {
    pub(crate) fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn set(&self, pending: bool) {
        let prev = self.0.swap(pending, Ordering::Relaxed);
        if !prev && pending {
            PENDING_DOCS.fetch_add(1, Ordering::Relaxed);
        } else if prev && !pending {
            PENDING_DOCS.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for PendingFlag {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// Unique key for a pooled [`SyntaxSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SessionKey {
    File(u64),
    Diff { doc: u64, file: u32, side: Side },
}

/// RAII ownership handle for a `CodeDocState`'s pooled syntax session.
pub(crate) struct FileDocGuard(u64);

impl FileDocGuard {
    pub(crate) fn new() -> Self { Self(next_doc_id()) }
    pub(crate) fn from_id(id: u64) -> Self { Self(id) }
    pub(crate) fn id(&self) -> u64 { self.0 }
}

impl Drop for FileDocGuard {
    fn drop(&mut self) { remove_file_doc(self.0); }
}

/// RAII ownership handle for all `(file, side)` pooled syntax sessions of one `DiffDocState` or
/// `PreparedDiffDoc`. Moving the guard transfers ownership without triggering eviction.
pub(crate) struct DiffDocGuard(u64);

impl DiffDocGuard {
    pub(crate) fn new() -> Self { Self(next_doc_id()) }
    pub(crate) fn id(&self) -> u64 { self.0 }
}

impl Drop for DiffDocGuard {
    fn drop(&mut self) { remove_diff_doc(self.0); }
}

/// RAII lease held by an unapplied [`Prepared`](crate::Prepared) so discarded background reads
/// remove only the exact `(key, content_id)` session they created.
pub(crate) struct SessionLease {
    key: SessionKey,
    content_id: u64,
    armed: bool,
}

impl SessionLease {
    pub(super) fn new(key: SessionKey, content_id: u64) -> Self {
        Self { key, content_id, armed: true }
    }
    pub(crate) fn disarm(&mut self) { self.armed = false; }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        if self.armed {
            remove_if_content(self.key, self.content_id);
        }
    }
}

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

/// Compact token highlight inside a [`HighlightChunk`]: line-relative byte offset/length plus a
/// tagged [`Paint`] (`12 B` vs `40 B` for `(Range<usize>, Paint)` on 64-bit, `-70%`).
///
/// High bit unset encodes a built-in [`Syntax`] discriminant via [`SYNTAX_TABLE`]; high bit set
/// indexes `HighlightChunk::extra` so custom linear-sRGB `f32` `Paint::Color` values and future
/// `Syntax` variants preserve exact bit equality without bloating common token runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PackedSpan {
    start: u32,
    len: u32,
    paint: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PackedSpan>() == 12);

/// Cached highlight chunk (128 lines for viewers, or a full inline snippet) extracted from a
/// [`SyntaxSession`].
///
/// Spans in `hl` are already line-relative [`PackedSpan`] runs ordered and adjacent-merged by
/// `SyntaxSession::line_highlights_into`; `starts` holds `line_count + 1` slice indices into `hl`
/// for O(1) lookup without binary search or byte-offset shifting.
pub struct HighlightChunk {
    starts: Box<[u32]>,
    hl: Box<[PackedSpan]>,
    extra: Box<[Paint]>,
    line_hashes: Box<[u64]>,
    pending: bool,
    fallback_auto: bool,
}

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

fn hash_line_runs(runs: &[Highlight]) -> u64 {
    let mut h = DefaultHasher::new();
    for (r, paint) in runs {
        if r.start < r.end {
            (r.start, r.end).hash(&mut h);
            hash_paint(*paint, &mut h);
        }
    }
    h.finish()
}

impl HighlightChunk {
    /// Returns an empty (uncolored) chunk covering `line_count` lines.
    #[inline]
    pub fn empty(line_count: usize, pending: bool) -> Arc<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::chunk_empty(line_count, pending);
        }
        #[cfg(not(target_arch = "wasm32"))]
        Self::empty_impl(line_count, pending)
    }

    #[cfg(target_arch = "wasm32")]
    #[cold]
    #[inline(never)]
    pub(crate) fn empty_unloaded() -> Arc<Self> {
        Arc::new(Self {
            starts: Box::new([]),
            hl: Box::new([]),
            extra: Box::new([]),
            line_hashes: Box::new([]),
            pending: false,
            fallback_auto: false,
        })
    }

    fn empty_impl(line_count: usize, pending: bool) -> Arc<Self> {
        let blank_hash = DefaultHasher::new().finish();
        Arc::new(Self {
            starts: vec![0u32; line_count.saturating_add(1)].into_boxed_slice(),
            hl: Box::new([]),
            extra: Box::new([]),
            line_hashes: vec![blank_hash; line_count].into_boxed_slice(),
            pending,
            fallback_auto: false,
        })
    }

    /// Extracts 1-based lines `first..=last` from `session` (0-based line `0` = 1-based line `1`).
    /// Preserves any pre-edit spans exposed on [`LineStatus::Pending`] lines.
    pub fn from_session(session: &mut SyntaxSession, first: u32, last: u32) -> Arc<Self> {
        Self::from_session_offset(session, 1, first, last)
    }

    /// Extracts 1-based lines `first..=last` from `session`, where 0-based line `0` of `session`
    /// corresponds to 1-based line `base_line`.
    pub(crate) fn from_session_offset(
        session: &mut SyntaxSession,
        base_line: u32,
        first: u32,
        last: u32,
    ) -> Arc<Self> {
        Self::from_session_with_fallback(session, base_line, first, last, None)
    }

    /// Like [`Self::from_session_offset`], preserving colored spans from `fallback` on lines that
    /// are still [`LineStatus::Pending`] with empty freshly-decoded tokens (preventing plain-text
    /// flashes across `attach_file_text` and partial worker progress on deep hunks).
    pub(crate) fn from_session_with_fallback(
        session: &mut SyntaxSession,
        base_line: u32,
        first: u32,
        last: u32,
        fallback: Option<&Self>,
    ) -> Arc<Self> {
        if last < first {
            return Self::empty_impl(0, false);
        }
        let count = (last - first) as usize + 1;
        let mut starts = Vec::with_capacity(count + 1);
        let mut hl = Vec::new();
        let mut extra = Vec::new();
        let mut line_hashes = Vec::with_capacity(count);
        let mut scratch = Vec::new();
        let mut pending = false;
        for (offset, m) in (first..=last).enumerate() {
            starts.push(u32::try_from(hl.len()).unwrap_or(u32::MAX));
            scratch.clear();
            let mut use_fallback = false;
            if let Some(rel) = m.checked_sub(base_line)
                && let Some(status) = session.line_highlights_into(rel as usize, &mut scratch)
                && status == LineStatus::Pending
            {
                pending = true;
                use_fallback = scratch.is_empty();
            }
            if use_fallback && let Some(prev) = fallback {
                let prev_runs = prev.line_slice(offset);
                if !prev_runs.is_empty() {
                    if prev.extra.is_empty() {
                        hl.extend_from_slice(prev_runs);
                    } else {
                        hl.extend(prev_runs.iter().map(|&s| PackedSpan {
                            start: s.start,
                            len: s.len,
                            paint: encode_paint(prev.decode_paint(s.paint), &mut extra),
                        }));
                    }
                    line_hashes.push(prev.line_hash(offset));
                    continue;
                }
            }
            if !scratch.is_empty() {
                hl.extend(scratch.iter().filter_map(|(r, paint)| {
                    let start = u32::try_from(r.start).ok()?;
                    let len = u32::try_from(r.end.saturating_sub(r.start)).ok()?;
                    Some(PackedSpan { start, len, paint: encode_paint(*paint, &mut extra) })
                }));
            }
            line_hashes.push(hash_line_runs(&scratch));
        }
        starts.push(u32::try_from(hl.len()).unwrap_or(u32::MAX));
        let fallback_auto = session.stamp().lexer_digest != rune_kit::syntax::LEXER_DIGEST;
        Arc::new(Self {
            starts: starts.into_boxed_slice(),
            hl: hl.into_boxed_slice(),
            extra: extra.into_boxed_slice(),
            line_hashes: line_hashes.into_boxed_slice(),
            pending,
            fallback_auto,
        })
    }

    fn decode_paint(&self, tag: u32) -> Paint {
        if tag & EXTRA_PAINT_BIT != 0 {
            self.extra[(tag & !EXTRA_PAINT_BIT) as usize]
        } else {
            Paint::Kind(SYNTAX_TABLE[tag as usize])
        }
    }

    fn line_slice(&self, offset: usize) -> &[PackedSpan] {
        let (Some(&a), Some(&b)) = (self.starts.get(offset), self.starts.get(offset + 1)) else {
            return &[];
        };
        self.hl.get(a as usize..b as usize).unwrap_or(&[])
    }

    /// One-shot synchronous highlighting of 1-based lines `first..=last` of `src` using a transient
    /// [`SyntaxSession`] (no `128 KiB` or `32,768`-token ceiling; session drops immediately after
    /// extraction). Intended for bounded inline snippets (`ui.code`).
    #[inline]
    pub fn from_source(lang: Option<&str>, src: &str, first: u32, last: u32) -> Arc<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::chunk_from_source(lang, src, first, last);
        }
        #[cfg(not(target_arch = "wasm32"))]
        Self::from_source_impl(lang, src, first, last)
    }

    fn from_source_impl(lang: Option<&str>, src: &str, first: u32, last: u32) -> Arc<Self> {
        if last < first {
            return Self::empty_impl(0, false);
        }
        let count = (last - first) as usize + 1;
        if lang.is_none() || src.is_empty() {
            return Self::empty_impl(count, false);
        }
        let clean = sanitize_bare_cr(src);
        let mut session = SyntaxSession::new(lang, &clean);
        let _ = session.flush_through(last as usize);
        Self::from_session(&mut session, first, last)
    }

    /// Clones this chunk's spans and line hashes marked `pending = true` so callers keep prior
    /// colors visible while replacement full-text highlighting settles.
    pub(crate) fn as_pending(&self) -> Arc<Self> {
        Arc::new(Self {
            starts: self.starts.clone(),
            hl: self.hl.clone(),
            extra: self.extra.clone(),
            line_hashes: self.line_hashes.clone(),
            pending: true,
            fallback_auto: self.fallback_auto,
        })
    }

    /// Whether at least one line in this chunk was still [`LineStatus::Pending`] when built.
    pub fn is_pending(&self) -> bool { self.pending }

    /// Whether this chunk was extracted from a temporary browser `Engine::Auto` fallback session
    /// while `highlights.wasm` was still downloading (always `false` on native targets).
    pub fn is_fallback_auto(&self) -> bool { self.fallback_auto }

    pub(crate) fn same_hashes(&self, other: &Self) -> bool {
        self.line_hashes == other.line_hashes
    }

    pub fn line_hash(&self, offset: usize) -> u64 {
        self.line_hashes.get(offset).copied().unwrap_or(0)
    }

    /// Approximate heap bytes owned by this highlight chunk.
    pub fn estimated_bytes(&self) -> usize {
        self.starts.len() * std::mem::size_of::<u32>()
            + self.hl.len() * std::mem::size_of::<PackedSpan>()
            + self.extra.len() * std::mem::size_of::<Paint>()
            + self.line_hashes.len() * std::mem::size_of::<u64>()
    }

    /// Token highlights within `offset` (`0..CHUNK_LINES`), already at line-local byte offsets.
    #[inline]
    pub fn line_highlights(&self, offset: usize) -> Vec<Highlight> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::line_highlights(self, offset);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.line_highlights_impl(offset)
    }

    fn line_highlights_impl(&self, offset: usize) -> Vec<Highlight> {
        self.line_slice(offset)
            .iter()
            .map(|&s| {
                let start = s.start as usize;
                (start..start.saturating_add(s.len as usize), self.decode_paint(s.paint))
            })
            .collect()
    }

    /// Maps line-local [`PackedSpan`]s directly into a single-allocation `Rc<[ColorSpan]>` when
    /// every run is ordered, disjoint, in bounds of `len`, and needs no bold `Heading` weight
    /// (`None` falls back to full `Span` layering).
    #[inline]
    pub fn line_color_spans(
        &self,
        offset: usize,
        len: usize,
        syntax: &SyntaxTheme,
    ) -> Option<Rc<[ColorSpan]>> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::line_color_spans(self, offset, len, syntax);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.line_color_spans_impl(offset, len, syntax)
    }

    fn line_color_spans_impl(
        &self,
        offset: usize,
        len: usize,
        syntax: &SyntaxTheme,
    ) -> Option<Rc<[ColorSpan]>> {
        let slice = self.line_slice(offset);
        if slice.is_empty() {
            return Some(empty_color_spans_impl());
        }
        let len_u32 = u32::try_from(len).ok()?;
        let mut prev_end = 0u32;
        for &s in slice {
            let end = s.start.checked_add(s.len)?;
            if s.start < prev_end || s.len == 0 || end > len_u32 {
                return None;
            }
            if self.decode_paint(s.paint) == Paint::Kind(Syntax::Heading) {
                return None;
            }
            prev_end = end;
        }
        Some(
            slice
                .iter()
                .map(|&s| {
                    ColorSpan::new(
                        s.start,
                        s.start + s.len,
                        syntax.paint(self.decode_paint(s.paint)),
                    )
                })
                .collect(),
        )
    }
}

#[inline]
pub(crate) fn empty_color_spans() -> Rc<[ColorSpan]> {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::empty_color_spans();
    }
    #[cfg(not(target_arch = "wasm32"))]
    empty_color_spans_impl()
}

fn empty_color_spans_impl() -> Rc<[ColorSpan]> {
    thread_local! {
        static EMPTY: Rc<[ColorSpan]> = Rc::from([]);
    }
    EMPTY.with(Rc::clone)
}

/// Replaces standalone `\r` (not followed by `\n`) with `' '` (and strips a lone trailing `\r` at
/// EOF) so `HighlightSession`'s line indices match `SourceLines` (which splits strictly on `\n`)
/// 1:1 while keeping identical UTF-8 byte offsets within every line.
pub(super) fn sanitize_bare_cr(src: &str) -> Cow<'_, str> {
    let bytes = src.as_bytes();
    let has_bare = bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && bytes.get(i + 1) != Some(&b'\n'));
    if !has_bare {
        return Cow::Borrowed(src);
    }
    let mut out = bytes.to_vec();
    if out.last() == Some(&b'\r') {
        out.pop();
    }
    for i in 0..out.len() {
        if out[i] == b'\r' && out.get(i + 1) != Some(&b'\n') {
            out[i] = b' ';
        }
    }
    // ASCII 0x0D never appears inside a multi-byte UTF-8 sequence, so replacing with 0x20 or
    // popping a trailing 0x0D preserves valid UTF-8.
    Cow::Owned(String::from_utf8(out).unwrap_or_default())
}

/// Computes the minimal UTF-8 char-boundary replacement mapping `old` into `new`.
pub(super) fn diff_byte_range<'a>(old: &str, new: &'a str) -> Option<(Range<usize>, &'a str)> {
    if old == new {
        return None;
    }
    let ob = old.as_bytes();
    let nb = new.as_bytes();
    let min_len = ob.len().min(nb.len());
    let mut start = 0usize;
    while start < min_len && ob[start] == nb[start] {
        start += 1;
    }
    while start > 0 && (!old.is_char_boundary(start) || !new.is_char_boundary(start)) {
        start -= 1;
    }
    let mut old_end = ob.len();
    let mut new_end = nb.len();
    while old_end > start && new_end > start && ob[old_end - 1] == nb[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    while (old_end < ob.len() && !old.is_char_boundary(old_end))
        || (new_end < nb.len() && !new.is_char_boundary(new_end))
    {
        old_end += 1;
        new_end += 1;
    }
    Some((start..old_end, &new[start..new_end]))
}