//! Off-UI-thread preparation for [`CodeDocState::refresh`](crate::CodeDocState::refresh): splits
//! lines, keeps unchanged prefix and suffix line identities across edits and insertions so
//! untouched and shifted rows keep their memos, pre-interns `"cb0"..` band keys, and colours the
//! visible chunks around the viewport when the edit touched them.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use crate::diff::find::DiffFind;
use crate::diff::full_texts::FullTextCache;
use crate::diff::state::{
    DiffDocState, DiffRow, FileUi, GapSpan, SharedFileDiffs, SharedSoleSides, empty_shared_files,
    empty_shared_sole_sides,
};
use crate::file::state::Slab;
use crate::highlight::{
    DiffDocGuard, FilePrewarm, PendingFlag, SessionLease, next_content_id, next_doc_id,
    prewarm_file_chunks,
};
use crate::{CHUNK_LINES, ChunkMap, ExpandMode, HighlightChunk, RowHeights, SourceLines, lang_for_path};

pub const BAND_LINES: u32 = 18;
const MAX_INTERNED_BANDS: usize = 65_536;
/// Baseline band-key table retained across window rest (4,608 lines, ~10 KiB).
const REST_INTERNED_BANDS: usize = 256;

static NEXT_LINE_ID: AtomicU32 = AtomicU32::new(1);
static BAND_KEYS: OnceLock<RwLock<Arc<[Box<str>]>>> = OnceLock::new();

fn key_store() -> &'static RwLock<Arc<[Box<str>]>> {
    BAND_KEYS.get_or_init(|| RwLock::new(Arc::from([])))
}

fn rest_band_keys() {
    let Some(store) = BAND_KEYS.get() else { return };
    let Ok(mut guard) = store.try_write() else { return };
    // Reset the global table regardless of existing clones: open large docs keep their own `Arc`
    // snapshot until closed, while newly opened small files stop pinning the oversized table.
    if guard.len() > REST_INTERNED_BANDS {
        *guard = Arc::from(&guard[..REST_INTERNED_BANDS]);
    }
}

/// Registers [`rest_band_keys`] on the calling (UI) thread when a document adopts an oversized
/// band-key table (must not rely on `Prepared::new`, which runs on a background worker thread).
pub(crate) fn register_band_keys_rest(len: usize) {
    if len > REST_INTERNED_BANDS {
        rune::register_thread_rest_hook(rest_band_keys);
    }
}

/// Grows the shared `"cb0"..` band-key table up to `bands` (capped at [`MAX_INTERNED_BANDS`]), so
/// `virtual_rows` borrows band keys without formatting on the UI thread.
pub fn ensure_band_keys(bands: usize) {
    let want = bands.min(MAX_INTERNED_BANDS);
    if key_store().read().unwrap_or_else(|e| e.into_inner()).len() >= want {
        return;
    }
    let mut guard = key_store().write().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= want {
        return;
    }
    let cap = if want <= REST_INTERNED_BANDS {
        want.next_power_of_two()
    } else {
        want.next_multiple_of(REST_INTERNED_BANDS)
    }
    .min(MAX_INTERNED_BANDS);
    let mut vec: Vec<Box<str>> = Vec::with_capacity(cap);
    vec.extend(guard.iter().cloned());
    for b in guard.len()..cap {
        vec.push(format!("cb{b}").into_boxed_str());
    }
    *guard = vec.into();
}

/// Snapshot of the interned `"cb0"..` band-key table for `lines` total lines.
pub fn band_keys(lines: usize) -> Arc<[Box<str>]> {
    let bands = lines.div_ceil(BAND_LINES as usize);
    ensure_band_keys(bands);
    key_store().read().unwrap_or_else(|e| e.into_inner()).clone()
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

/// Fresh monotonic identities for `count` logical lines.
pub fn fresh_line_ids(count: usize) -> Arc<[u32]> {
    // Reserve `0` as the missing-line sentinel, so a document holds at most `u32::MAX - 1` lines.
    debug_assert!(count < u32::MAX as usize, "line count exceeds u32 line-id space");
    let count = u32::try_from(count).unwrap_or(u32::MAX - 1).min(u32::MAX - 1);
    if count == 0 {
        return Arc::from([]);
    }
    let base = next_line_id_base(count);
    (base..base.saturating_add(count)).collect::<Vec<_>>().into()
}

/// Snapshot of a [`CodeDocState`](crate::CodeDocState) before a background read, so the worker
/// keeps line identities and highlights only what changed around the viewport.
pub struct Prior {
    pub source: SourceLines,
    pub trailing: bool,
    pub line_ids: Arc<[u32]>,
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
            line_ids: Arc::from([]),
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
    pub(crate) matches: Vec<(u32, Range<usize>)>,
    /// The matches by line, the first one lit (`CodeDocState::by_line_matches`).
    pub(crate) by_line: HashMap<u32, Vec<(Range<usize>, bool)>>,
}

/// A file's text made ready on the worker that read it.
pub struct Prepared {
    pub(crate) source: SourceLines,
    pub(crate) trailing: bool,
    pub(crate) line_ids: Arc<[u32]>,
    pub(crate) row_keys: Arc<[Box<str>]>,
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
        let row_keys = build_band_keys(
            new_rows as usize,
            old_rows as usize,
            prefix_rows as usize,
            suffix_rows as usize,
            &line_ids,
        );

        let doc_id = prior.doc_id.unwrap_or_else(next_doc_id);
        let unchanged = prior.doc_id.is_some() && prior.source.text() == source.text();
        let content_id = if unchanged { prior.content_id } else { next_content_id() };
        let (mut chunks, session_guard) = if let Some(lang) = prior.lang
            && new_content > 0
        {
            let lo = prior.mounted.0.clamp(1, new_content);
            let hi = prior.mounted.1.max(lo).clamp(1, new_content);
            let c0 = (lo - 1) / CHUNK_LINES;
            let c1 = ((hi - 1) / CHUNK_LINES).min(c0 + 5);
            let need: Vec<u32> = (c0..=c1)
                .filter(|&c| !chunk_kept(c, new_content, prefix_content, same_content_len))
                .collect();
            prewarm_file_chunks(FilePrewarm {
                doc_id,
                prior_content_id: prior.doc_id.map(|_| prior.content_id),
                new_content_id: content_id,
                lang,
                old_src: prior.source.text(),
                new_src: source.text(),
                chunk_indices: &need,
                total_lines: new_content,
            })
        } else {
            (Vec::new(), None)
        };

        let find = find.map(|query| {
            let slab = Slab::build(&source);
            let mut matches = Vec::new();
            if !query.is_empty() {
                slab.find(&query, |m| matches.push((m.row as u32 + 1, m.bytes)));
            }
            let mut by_line: HashMap<u32, Vec<(Range<usize>, bool)>> = HashMap::new();
            for (i, (line, range)) in matches.iter().enumerate() {
                by_line.entry(*line).or_default().push((range.clone(), i == 0));
            }
            crate::shrink_vec_slack(&mut matches, 32);
            crate::shrink_map_slack(&mut by_line, 16);
            PreparedFind { query, slab, matches, by_line }
        });
        crate::shrink_vec_slack(&mut chunks, 4);

        Self {
            source,
            trailing,
            line_ids,
            row_keys,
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
) -> (Arc<[u32]>, u32, u32) {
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
    debug_assert!(mid < u32::MAX, "inserted line count exceeds u32 line-id space");
    let fresh_base = if mid > 0 { next_line_id_base(mid) } else { 0 };
    let mut out = Vec::with_capacity(new_rows as usize);
    out.extend_from_slice(&prior.line_ids[..prefix as usize]);
    out.extend(fresh_base..fresh_base.saturating_add(mid));
    out.extend_from_slice(&prior.line_ids[(old_rows - suffix) as usize..]);
    (out.into(), prefix, suffix)
}

/// Sends a large old buffer to a single background drop thread (`rune::task::serve`), so the UI
/// thread neither frees proportional-size state nor calls `CreateThread` during a swap.
pub fn drop_off_ui<T: Send + 'static>(value: T) {
    drop_boxed_off_ui(Box::new(value));
}

fn drop_boxed_off_ui(value: Box<dyn Send>) {
    static DROP_TX: OnceLock<Option<std::sync::mpsc::Sender<Box<dyn Send>>>> = OnceLock::new();
    let tx = DROP_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn Send>>();
        rune::task::serve("bg-drop", rx, |boxed| {
            drop(boxed);
            std::ops::ControlFlow::Continue(())
        })
        .ok()?;
        Some(tx)
    });
    if let Some(tx) = tx {
        drop(tx.send(value));
    }
}

/// Gives bands whose lines were 100% replaced or newly inserted a fresh `"cbn{lid}"` key so
/// `VirtualList`'s overscan budget mounts only the visible screen plus half a viewport on the
/// reload frame, even on a same-length whole-file rewrite.
fn build_band_keys(
    new_rows: usize,
    old_rows: usize,
    prefix: usize,
    suffix: usize,
    line_ids: &[u32],
) -> Arc<[Box<str>]> {
    let shared = band_keys(new_rows);
    if old_rows == 0 {
        return shared;
    }
    let ins_end = new_rows.saturating_sub(suffix);
    if ins_end.saturating_sub(prefix) < BAND_LINES as usize {
        return shared;
    }
    let bands = new_rows.div_ceil(BAND_LINES as usize);
    let first_new = prefix.div_ceil(BAND_LINES as usize);
    let end_new = ins_end / BAND_LINES as usize;
    if first_new >= end_new || bands > shared.len() {
        return shared;
    }
    let mut vec: Vec<Box<str>> = shared[..bands].to_vec();
    for (b, slot) in vec.iter_mut().enumerate().take(end_new).skip(first_new) {
        let lid = line_ids.get(b * BAND_LINES as usize).copied().unwrap_or(0);
        *slot = format!("cbn{lid}").into_boxed_str();
    }
    vec.into()
}

/// `Send` representation of [`rune_kit::diff::FileDiff`] after [`DiffDocState`]
/// has extracted `full_texts`, so a [`PreparedDiffDoc`] built on a worker crosses to the UI
/// thread without copying hunks.
#[derive(Clone, PartialEq)]
pub struct SentFileDiff {
    old_path: Option<String>,
    new_path: Option<String>,
    status: rune_kit::diff::FileStatus,
    similarity: Option<u8>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    binary: bool,
    hunks: Vec<rune_kit::diff::Hunk>,
    sole: Option<rune_kit::diff::Side>,
}

impl SentFileDiff {
    fn from_diff(mut f: rune_kit::diff::FileDiff) -> Self {
        let sole = f.sole_side();
        Self {
            old_path: f.old_path.take(),
            new_path: f.new_path.take(),
            status: f.status,
            similarity: f.similarity,
            old_mode: f.old_mode.take(),
            new_mode: f.new_mode.take(),
            binary: f.binary,
            hunks: std::mem::take(&mut f.hunks),
            sole,
        }
    }

    pub fn into_diff(self) -> (rune_kit::diff::FileDiff, Option<rune_kit::diff::Side>) {
        let mut f = rune_kit::diff::FileDiff::between(self.old_path, self.new_path, "", "");
        f.status = self.status;
        f.similarity = self.similarity;
        f.old_mode = self.old_mode;
        f.new_mode = self.new_mode;
        f.binary = self.binary;
        f.hunks = self.hunks;
        (f, self.sole)
    }

    fn matches_diff(&self, other: &rune_kit::diff::FileDiff) -> bool {
        self.old_path == other.old_path
            && self.new_path == other.new_path
            && self.status == other.status
            && self.similarity == other.similarity
            && self.old_mode == other.old_mode
            && self.new_mode == other.new_mode
            && self.binary == other.binary
            && other.text(rune_kit::diff::Side::Old).is_none_or(str::is_empty)
            && other.text(rune_kit::diff::Side::New).is_none_or(str::is_empty)
            && self.hunks == other.hunks
    }
}

/// Unwraps `files` for off-UI disposal when this handle is the sole remaining owner; when another
/// viewer or cache entry still shares the `Rc`, decrements the refcount in O(1) and returns `None`
/// without cloning hunks.
pub fn into_send_files(files: SharedFileDiffs) -> Option<Vec<SentFileDiff>> {
    Rc::try_unwrap(files)
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| v.into_iter().map(SentFileDiff::from_diff).collect())
}

/// A [`DiffDocState`] built off the UI thread (`Send`), ready to install in O(files).
pub struct PreparedDiffDoc {
    files: Vec<SentFileDiff>,
    full_texts: FullTextCache,
    ui: Vec<FileUi>,
    mode: rune_kit::diff::DiffMode,
    expand_mode: ExpandMode,
    wrap: bool,
    hide_file_headers: bool,
    only: Option<usize>,
    syntax_doc: DiffDocGuard,
    content_id: u64,
    has_pending: PendingFlag,
    last_hl_epoch: u64,
    chunks: ChunkMap<(u32, rune_kit::diff::Side, u32)>,
    side_lines: Vec<Vec<[Box<[u32]>; 2]>>,
    gaps: Vec<Vec<GapSpan>>,
    digits: Vec<u32>,
    columns: u32,
    rows: Vec<DiffRow>,
    file_rows: Vec<u32>,
    hunk_rows: Vec<u32>,
    rev: u64,
    keys_rev: u64,
    visible: usize,
    find: DiffFind,
}

impl PreparedDiffDoc {
    fn files_match(&self, files: &[rune_kit::diff::FileDiff], sole_sides: &[Option<rune_kit::diff::Side>]) -> bool {
        self.files.len() == files.len()
            && self.files.len() == sole_sides.len()
            && self.files.iter().zip(sole_sides).all(|(a, &sole)| a.sole == sole)
            && self.files.iter().zip(files).all(|(a, b)| a.matches_diff(b))
    }

    /// Whether `self` carries the same diff files, sole sides, full texts, and view modes as
    /// `current`, so an unchanged live refresh can skip swapping state and bumping `stamp`.
    pub fn matches_state(
        &self,
        current: &DiffDocState,
        diff_mode: rune_kit::diff::DiffMode,
        expand_mode: ExpandMode,
    ) -> bool {
        current.mode == diff_mode
            && current.expand_mode == expand_mode
            && self.only == current.only
            && self.files_match(&current.files, &current.sole_sides)
            && self.full_texts.matches(&current.full_texts)
    }

    fn from_state_with_files(s: DiffDocState, files: Vec<SentFileDiff>) -> Self {
        Self {
            files,
            full_texts: s.full_texts,
            ui: s.ui,
            mode: s.mode,
            expand_mode: s.expand_mode,
            wrap: s.wrap,
            hide_file_headers: s.hide_file_headers,
            only: s.only,
            syntax_doc: s.syntax_doc,
            content_id: s.content_id,
            has_pending: s.has_pending,
            last_hl_epoch: s.last_hl_epoch.get(),
            chunks: s.chunks.into_inner(),
            side_lines: s.side_lines,
            gaps: s.gaps,
            digits: s.digits,
            columns: s.columns,
            rows: s.rows,
            file_rows: s.file_rows,
            hunk_rows: s.hunk_rows,
            rev: s.rev,
            keys_rev: s.keys_rev,
            visible: s.visible,
            find: s.find,
        }
    }

    pub(crate) fn from_state(mut s: DiffDocState) -> Self {
        let raw = std::mem::replace(&mut s.files, empty_shared_files());
        let files = Rc::unwrap_or_clone(raw)
            .into_iter()
            .map(SentFileDiff::from_diff)
            .collect();
        Self::from_state_with_files(s, files)
    }

    pub(crate) fn from_state_drop(mut s: DiffDocState) -> impl Send + 'static {
        let raw = std::mem::replace(&mut s.files, empty_shared_files());
        let files = into_send_files(raw).unwrap_or_default();
        Self::from_state_with_files(s, files)
    }

    pub fn into_state(self) -> DiffDocState {
        self.into_state_reusing(None)
    }

    /// Converts into a live [`DiffDocState`], reusing an already-resident shared `Rc<Vec<FileDiff>>`
    /// when `shared` matches `self.files` bit-for-bit (dropping the duplicate `Vec<SentFileDiff>`
    /// off the UI thread).
    pub fn into_state_reusing(
        self,
        shared: Option<(&SharedFileDiffs, &SharedSoleSides)>,
    ) -> DiffDocState {
        let (files, sole_sides) = if let Some((cf, cs)) = shared
            && self.files_match(cf, cs)
        {
            if !self.files.is_empty() {
                drop_off_ui(self.files);
            }
            (Rc::clone(cf), Rc::clone(cs))
        } else if self.files.is_empty() {
            (empty_shared_files(), empty_shared_sole_sides())
        } else {
            let mut files = Vec::with_capacity(self.files.len());
            let mut sole_sides = Vec::with_capacity(self.files.len());
            for sf in self.files {
                let (f, sole) = sf.into_diff();
                files.push(f);
                sole_sides.push(sole);
            }
            (Rc::new(files), Rc::from(sole_sides))
        };
        DiffDocState {
            files,
            sole_sides,
            full_texts: self.full_texts,
            ui: self.ui,
            mode: self.mode,
            expand_mode: self.expand_mode,
            wrap: self.wrap,
            hide_file_headers: self.hide_file_headers,
            only: self.only,
            lines: rune_kit::line_selection::LineSelection::default(),
            copy_side: rune_kit::diff::Side::New,
            syntax_doc: self.syntax_doc,
            content_id: self.content_id,
            has_pending: self.has_pending,
            last_hl_epoch: std::cell::Cell::new(self.last_hl_epoch),
            chunks: std::cell::RefCell::new(self.chunks),
            side_lines: self.side_lines,
            gaps: self.gaps,
            digits: self.digits,
            columns: self.columns,
            rows: self.rows,
            file_rows: self.file_rows,
            hunk_rows: self.hunk_rows,
            rev: self.rev,
            keys_rev: self.keys_rev,
            visible_rows: 0..0,
            view_w: std::cell::Cell::new(0.0), scroll: Default::default(),
            heights: RowHeights::default(),
            visible: self.visible,
            reported: None,
            nav: None,
            cursor: None,
            find: self.find,
        }
    }
}
