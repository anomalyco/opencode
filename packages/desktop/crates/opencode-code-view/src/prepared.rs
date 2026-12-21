//! Off-UI-thread preparation for [`CodeDocState::refresh`](crate::CodeDocState::refresh): splits
//! lines, keeps unchanged prefix and suffix line identities across edits and insertions so
//! untouched and shifted rows keep their memos, computes replaced band ranges for zero-alloc
//! stack band keys, and colours the visible chunks around the viewport when the edit touched them.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::diff::highlight::DiffSyntaxData;
use crate::diff::state::{DiffDocState, ExpandMode, SharedFileDiffs};
use crate::file::state::{FileMatch, Slab, collect_file_matches};
use crate::highlight::{FilePrewarm, SessionLease, next_content_id, next_doc_id, prewarm_file_chunks};
use crate::{CHUNK_LINES, HighlightChunk, SourceLines, lang_for_path};

pub const BAND_LINES: u32 = 18;

static NEXT_LINE_ID: AtomicU32 = AtomicU32::new(1);

/// Compact monotonic line identities for a [`CodeDocState`](crate::CodeDocState).
///
/// Fresh opens, unchanged refreshes, whole-file rewrites, and pure tail appends/truncations stay
/// inline (`0 B` heap); an `Arc<[u32]>` slab is allocated only on mid-file edit splices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LineIds {
    #[default]
    Empty,
    Contiguous {
        base: u32,
        len: u32,
    },
    Spliced(Arc<[u32]>),
}

impl LineIds {
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Contiguous { len, .. } => *len as usize,
            Self::Spliced(ids) => ids.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 0-based line identity lookup (`None` when out of range).
    #[inline]
    pub fn get(&self, idx: usize) -> Option<u32> {
        match self {
            Self::Empty => None,
            Self::Contiguous { base, len } => {
                let i = u32::try_from(idx).ok()?;
                (i < *len).then(|| base.saturating_add(i))
            }
            Self::Spliced(ids) => ids.get(idx).copied(),
        }
    }

    /// Approximate heap bytes retained by this line-id storage (`0` when inline).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::Contiguous { .. } => 0,
            Self::Spliced(ids) => ids.len().saturating_mul(std::mem::size_of::<u32>()),
        }
    }

    fn push_range_to(&self, range: Range<usize>, out: &mut Vec<u32>) {
        match self {
            Self::Empty => {}
            Self::Contiguous { base, len } => {
                let end = range.end.min(*len as usize);
                let start = range.start.min(end);
                let b = base.saturating_add(start as u32);
                let e = base.saturating_add(end as u32);
                out.extend(b..e);
            }
            Self::Spliced(ids) => {
                let end = range.end.min(ids.len());
                let start = range.start.min(end);
                out.extend_from_slice(&ids[start..end]);
            }
        }
    }
}

fn next_line_id_base(count: u32) -> u32 {
    // Reserve `0` as the missing-line sentinel; on u32 wraparound, skip `0` so allocated ranges
    // stay contiguous and non-zero.
    loop {
        let cur = NEXT_LINE_ID.load(Ordering::Relaxed);
        let (base, next) = match cur.checked_add(count) {
            Some(end) if cur != 0 => (cur, end),
            _ => (1u32, 1u32.saturating_add(count)),
        };
        if NEXT_LINE_ID
            .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return base;
        }
    }
}

/// Extends an existing contiguous line-id range in place when `NEXT_LINE_ID` still sits at
/// `expected_end`, keeping pure tail appends inline without reusing any previously allocated id.
fn try_extend_line_id_base(expected_end: u32, add: u32) -> bool {
    if expected_end == 0 {
        return false;
    }
    let Some(next) = expected_end.checked_add(add) else {
        return false;
    };
    NEXT_LINE_ID
        .compare_exchange(expected_end, next, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
}

/// Fresh monotonic identities for `count` logical lines (`0 B` heap via [`LineIds::Contiguous`]).
pub fn fresh_line_ids(count: usize) -> LineIds {
    // Reserve `0` as the missing-line sentinel, so a document holds at most `u32::MAX - 1` lines.
    debug_assert!(count < u32::MAX as usize, "line count exceeds u32 line-id space");
    let count = u32::try_from(count).unwrap_or(u32::MAX - 1).min(u32::MAX - 1);
    if count == 0 {
        return LineIds::Empty;
    }
    let base = next_line_id_base(count);
    LineIds::Contiguous { base, len: count }
}

/// Snapshot of a [`CodeDocState`](crate::CodeDocState) before a background read, so the worker
/// keeps line identities and highlights only what changed around the viewport.
pub struct Prior {
    pub source: SourceLines,
    pub trailing: bool,
    pub line_ids: LineIds,
    pub lang: Option<&'static str>,
    pub mounted: (u32, u32),
    pub(crate) doc_id: Option<u64>,
    pub(crate) content_id: u64,
}

impl Prior {
    pub fn initial(path: &str) -> Self {
        Self {
            source: SourceLines::default(),
            trailing: false,
            line_ids: LineIds::Empty,
            lang: lang_for_path(path),
            mounted: (1, CHUNK_LINES * 2),
            doc_id: None,
            content_id: 0,
        }
    }
}

pub(crate) struct PreparedFind {
    pub(crate) query: String,
    pub(crate) slab: opencode_search::SlabFind,
    pub(crate) matches: Vec<FileMatch>,
}

pub(crate) struct PreparedPrewarm<'a> {
    pub(crate) doc_id: u64,
    pub(crate) content_id: u64,
    pub(crate) lang: &'static str,
    pub(crate) prior: &'a Prior,
    pub(crate) source: &'a SourceLines,
    pub(crate) prefix_content: u32,
    pub(crate) same_content_len: bool,
}

pub(crate) type PrewarmChunks = (Vec<(u32, Arc<HighlightChunk>)>, Option<SessionLease>);

pub(crate) fn prewarm_prepared_impl(req: &PreparedPrewarm<'_>) -> PrewarmChunks {
    let new_content = req.source.len();
    let lo = req.prior.mounted.0.clamp(1, new_content);
    let hi = req.prior.mounted.1.max(lo).clamp(1, new_content);
    let c0 = (lo - 1) / CHUNK_LINES;
    let c1 = ((hi - 1) / CHUNK_LINES).min(c0 + 5);
    let need: Vec<u32> = (c0..=c1)
        .filter(|&c| !chunk_kept(c, new_content, req.prefix_content, req.same_content_len))
        .collect();
    prewarm_file_chunks(FilePrewarm {
        doc_id: req.doc_id,
        prior_content_id: req.prior.doc_id.map(|_| req.prior.content_id),
        new_content_id: req.content_id,
        lang: req.lang,
        old_src: req.prior.source.text(),
        new_src: req.source.text(),
        chunk_indices: &need,
        total_lines: new_content,
    })
}

pub(crate) fn prepare_find_impl(source: &SourceLines, query: String) -> PreparedFind {
    let slab = Slab::build(source);
    let mut matches = Vec::new();
    collect_file_matches(&slab, &query, &mut matches);
    PreparedFind { query, slab, matches }
}

/// A file's text made ready on the worker that read it.
pub struct Prepared {
    pub(crate) source: SourceLines,
    pub(crate) trailing: bool,
    pub(crate) line_ids: LineIds,
    pub(crate) replaced_bands: Range<u32>,
    pub(crate) prefix_content: u32,
    pub(crate) prefix_rows: u32,
    pub(crate) same_content_len: bool,
    pub(crate) doc_id: u64,
    pub(crate) content_id: u64,
    pub(crate) session_guard: Option<SessionLease>,
    pub(crate) chunks: Vec<(u32, Arc<HighlightChunk>)>,
    pub(crate) find: Option<PreparedFind>,
}

impl Prepared {
    /// Prepares `text` against `prior`; `find` is Find's query while Find is open.
    pub fn new(text: String, find: Option<String>, prior: Prior) -> Self {
        let trailing = text.ends_with('\n');
        let source = SourceLines::from_string(text);
        let new_content = source.len();
        let old_content = prior.source.len();
        let same_content_len = old_content == new_content && old_content > 0;

        let min_content = old_content.min(new_content);
        let mut prefix_content = 0u32;
        while prefix_content < min_content
            && prior.source.line(prefix_content + 1) == source.line(prefix_content + 1)
        {
            prefix_content += 1;
        }

        let old_rows = old_content + u32::from(prior.trailing);
        let new_rows = new_content + u32::from(trailing);

        let (line_ids, prefix_rows, suffix_rows) =
            reuse_line_ids(&prior, &source, trailing, old_rows, new_rows);
        let replaced_bands =
            compute_replaced_bands(new_rows, old_rows, prefix_rows, suffix_rows);

        let doc_id = prior.doc_id.unwrap_or_else(next_doc_id);
        let unchanged = prior.doc_id.is_some() && prior.source.text() == source.text();
        let content_id = if unchanged { prior.content_id } else { next_content_id() };
        let (mut chunks, session_guard) = if let Some(lang) = prior.lang
            && new_content > 0
        {
            let req = PreparedPrewarm {
                doc_id,
                content_id,
                lang,
                prior: &prior,
                source: &source,
                prefix_content,
                same_content_len,
            };
            #[cfg(target_arch = "wasm32")]
            {
                crate::file::split_bridge::prewarm_prepared(&req)
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                prewarm_prepared_impl(&req)
            }
        } else {
            (Vec::new(), None)
        };

        let find = find.and_then(|query| {
            #[cfg(target_arch = "wasm32")]
            {
                crate::file::split_bridge::prepare_find(&source, query)
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                Some(prepare_find_impl(&source, query))
            }
        });
        crate::shrink_vec_slack(&mut chunks, 4);

        Self {
            source,
            trailing,
            line_ids,
            replaced_bands,
            prefix_content,
            prefix_rows,
            same_content_len,
            doc_id,
            content_id,
            session_guard,
            chunks,
            find,
        }
    }

    pub(crate) fn keeps_chunk(&self, c: u32) -> bool {
        chunk_kept(c, self.source.len(), self.prefix_content, self.same_content_len)
    }
}

fn chunk_kept(c: u32, new_content: u32, prefix_content: u32, same_content_len: bool) -> bool {
    if new_content == 0 {
        return false;
    }
    let end = (c + 1) * CHUNK_LINES;
    end <= prefix_content || (same_content_len && new_content <= prefix_content && c * CHUNK_LINES < new_content)
}

fn logical_line(source: &SourceLines, trailing: bool, n: u32) -> Option<&str> {
    source
        .line(n)
        .or_else(|| (trailing && n == source.len() + 1).then_some(""))
}

fn reuse_line_ids(
    prior: &Prior,
    source: &SourceLines,
    trailing: bool,
    old_rows: u32,
    new_rows: u32,
) -> (LineIds, u32, u32) {
    if prior.line_ids.len() != old_rows as usize || old_rows == 0 || new_rows == 0 {
        return (fresh_line_ids(new_rows as usize), 0, 0);
    }
    let min_rows = old_rows.min(new_rows);
    let mut prefix = 0u32;
    while prefix < min_rows
        && logical_line(&prior.source, prior.trailing, prefix + 1)
            == logical_line(source, trailing, prefix + 1)
    {
        prefix += 1;
    }
    if prefix == old_rows && old_rows == new_rows {
        return (prior.line_ids.clone(), prefix, 0);
    }
    let max_suffix = min_rows - prefix;
    let mut suffix = 0u32;
    while suffix < max_suffix
        && logical_line(&prior.source, prior.trailing, old_rows - suffix)
            == logical_line(source, trailing, new_rows - suffix)
    {
        suffix += 1;
    }
    let mid = new_rows - prefix - suffix;
    if prefix == 0 && suffix == 0 {
        return (fresh_line_ids(new_rows as usize), 0, 0);
    }
    if let LineIds::Contiguous { base, len } = prior.line_ids {
        if suffix == 0 && mid == 0 {
            return (LineIds::Contiguous { base, len: new_rows }, prefix, 0);
        }
        if prefix == 0 && mid == 0 {
            return (
                LineIds::Contiguous { base: base.saturating_add(old_rows - suffix), len: suffix },
                0,
                suffix,
            );
        }
        if prefix == old_rows
            && suffix == 0
            && mid > 0
            && base.checked_add(len).is_some_and(|end| try_extend_line_id_base(end, mid))
        {
            return (LineIds::Contiguous { base, len: new_rows }, prefix, 0);
        }
    }
    debug_assert!(mid < u32::MAX, "inserted line count exceeds u32 line-id space");
    let fresh_base = if mid > 0 { next_line_id_base(mid) } else { 0 };
    let mut out = Vec::with_capacity(new_rows as usize);
    prior.line_ids.push_range_to(0..prefix as usize, &mut out);
    out.extend(fresh_base..fresh_base.saturating_add(mid));
    prior.line_ids.push_range_to((old_rows - suffix) as usize..old_rows as usize, &mut out);
    (LineIds::Spliced(out.into()), prefix, suffix)
}

pub use opencode_ui::drop_off_ui;

/// Cutoff matching the prior `MAX_INTERNED_BANDS` cap: documents exceeding `65,536` bands keep
/// uniform `"cb{b}"` band keys.
const MAX_REPLACED_KEY_BANDS: u32 = 65_536;

/// Returns the band index range whose lines were 100% replaced or newly inserted so those bands
/// emit a fresh `"cbn{lid}"` key and `VirtualList`'s overscan budget mounts only the visible
/// screen plus half a viewport on the reload frame, even on a same-length whole-file rewrite.
fn compute_replaced_bands(new_rows: u32, old_rows: u32, prefix: u32, suffix: u32) -> Range<u32> {
    if old_rows == 0 {
        return 0..0;
    }
    let ins_end = new_rows.saturating_sub(suffix);
    if ins_end.saturating_sub(prefix) < BAND_LINES {
        return 0..0;
    }
    let bands = new_rows.div_ceil(BAND_LINES);
    let first_new = prefix.div_ceil(BAND_LINES);
    let end_new = ins_end / BAND_LINES;
    if first_new >= end_new || bands > MAX_REPLACED_KEY_BANDS {
        0..0
    } else {
        first_new..end_new
    }
}

/// Unwraps `files` for off-UI disposal when this handle is the sole remaining owner; when another
/// viewer or cache entry still shares the `Rc`, decrements the refcount in O(1) and returns `None`
/// without cloning hunks.
pub fn into_send_files(files: SharedFileDiffs) -> Option<Vec<rune_kit::diff::FileDiff>> {
    Rc::try_unwrap(files).ok().filter(|v| !v.is_empty())
}

/// Worker-prepared (`Send + 'static`) [`DiffDocState`] backed by [`rune_kit::diff::PreparedDiff`].
pub struct PreparedDiffDoc {
    pub(crate) prepared: rune_kit::diff::PreparedDiff,
    pub(crate) expand_mode: ExpandMode,
    pub(crate) hide_file_headers: bool,
    pub(crate) syntax: DiffSyntaxData,
    pub(crate) find_query: Option<String>,
}

impl PreparedDiffDoc {
    /// Returns the prepared file diffs in order without cloning.
    pub fn files(&self) -> &[rune_kit::diff::FileDiff] {
        self.prepared.files()
    }

    /// Returns the retained `Side::New` full-file source text for `file` (attached or deferred)
    /// without promoting or evicting any other cached entry.
    pub fn source_text(&self, file: usize) -> Option<&Arc<str>> {
        self.syntax.source_text(file)
    }

    /// Whether `self` carries the same diff files, attached full texts, and view modes as
    /// `current`, so an unchanged live refresh can skip swapping state and bumping `stamp`.
    pub fn matches_state(
        &self,
        current: &DiffDocState,
        diff_mode: rune_kit::diff::DiffMode,
        expand_mode: ExpandMode,
    ) -> bool {
        current.mode() == diff_mode
            && current.expand_mode() == expand_mode
            && self.hide_file_headers == current.hide_file_headers
            && self.prepared.files() == current.files()
            && current.syntax.attached_matches(&self.syntax, current.only(), current.can_reload_working_tree())
    }

    pub fn into_state(self) -> DiffDocState {
        self.into_state_reusing(None)
    }

    /// Converts into a live [`DiffDocState`], reusing an already-resident shared `Rc<Vec<FileDiff>>`
    /// when `shared` matches `self.prepared.files()` bit-for-bit (dropping any discarded files
    /// off the UI thread).
    pub fn into_state_reusing(self, shared: Option<&SharedFileDiffs>) -> DiffDocState {
        let (state, discarded) = self.prepared.into_state_reusing(shared);
        if let Some(old) = discarded {
            drop_off_ui(old);
        }
        DiffDocState::from_parts(
            state,
            self.expand_mode,
            self.hide_file_headers,
            self.syntax,
            self.find_query,
        )
    }
}
