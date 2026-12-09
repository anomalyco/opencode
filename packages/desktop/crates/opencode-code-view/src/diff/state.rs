//! State and layout indexing for [`DiffViewer`](super::DiffViewer).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// UI-thread shared file-diff slice (`FileDiff` holds `Rc<Source>` so it is `!Send`).
/// Wrapping `Vec<FileDiff>` instead of `[FileDiff]` lets the final owner unwrap with
/// [`Rc::try_unwrap`] and move hunks into [`crate::prepared::SentFileDiff`] for off-UI drop.
pub type SharedFileDiffs = Rc<Vec<FileDiff>>;
/// UI-thread shared per-file sole-side cache paired with [`SharedFileDiffs`].
pub type SharedSoleSides = Rc<[Option<Side>]>;

pub(crate) fn empty_shared_files() -> SharedFileDiffs { thread_local! { static E: SharedFileDiffs = Rc::new(Vec::new()); } E.with(Rc::clone) }
pub(crate) fn empty_shared_sole_sides() -> SharedSoleSides { thread_local! { static E: SharedSoleSides = Rc::from([]); } E.with(Rc::clone) }

use rune_kit::diff::{DiffLine, DiffMode, Expand, FileDiff, Hunk, Side, SplitRow};
use rune_kit::line_selection::LineSelection;
use rune_kit::syntax::Paint;

use super::full_texts::FullTextCache;
use crate::fold::{ExpandMode, Fold, FoldEffect, FoldEvent, GapFacts, Reveal};
pub use crate::prepared::PreparedDiffDoc;
use crate::{
    CHUNK_LINES, ChunkMap, GAP_H, HEADER_H, HighlightChunk, LINE_H, NOTE_H, RowHeights, SourceLines,
    visual_columns,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffRow {
    File(u32),
    Note(u32),
    Gap { f: u32, gap: u32 },
    Ctx { f: u32, old: u32, new: u32 },
    Line { f: u32, h: u32, i: u32 },
    Pair { f: u32, h: u32, del: u32, add: u32 },
}

impl DiffRow {
    pub(crate) fn file(self) -> usize {
        match self {
            Self::File(f)
            | Self::Note(f)
            | Self::Gap { f, .. }
            | Self::Ctx { f, .. }
            | Self::Line { f, .. }
            | Self::Pair { f, .. } => f as usize,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GapSpan {
    pub(crate) old: u32,
    pub(crate) new: u32,
    pub(crate) len: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FileUi {
    pub(crate) collapsed: bool,
    /// True when every hunk and inter-hunk gap has strictly increasing, aligned, non-overlapping
    /// line numbers and symmetric split-view pairs so `row_of_line` can binary search in O(log R).
    pub(crate) monotonic: bool,
    /// Each unchanged range's fold, by range (before each hunk, then after the last).
    pub(crate) folds: Vec<Fold>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FileUi>() == 32);

pub(super) fn hunk_first(h: &Hunk, side: Side) -> u32 {
    let (start, count) = match side {
        Side::Old => (h.old_start, h.old_count),
        Side::New => (h.new_start, h.new_count),
    };
    if count == 0 { start.saturating_add(1) } else { start.max(1) }
}

pub(super) fn hunk_end(h: &Hunk, side: Side) -> u32 {
    hunk_first(h, side).saturating_add(if side == Side::Old { h.old_count } else { h.new_count })
}

fn compute_gaps(file: &FileDiff, full: Option<&SourceLines>) -> Vec<GapSpan> {
    let mut out = Vec::with_capacity(file.hunks.len() + 1);
    let mut old_cur = 1u32;
    let mut new_cur = 1u32;
    for h in &file.hunks {
        let old_next = hunk_first(h, Side::Old);
        let new_next = hunk_first(h, Side::New);
        let len = new_next.saturating_sub(new_cur).max(old_next.saturating_sub(old_cur));
        out.push(GapSpan { old: old_cur, new: new_cur, len: Some(len) });
        old_cur = hunk_end(h, Side::Old);
        new_cur = hunk_end(h, Side::New);
    }
    let tail_len = full.map(|src| src.len().saturating_add(1).saturating_sub(new_cur));
    out.push(GapSpan { old: old_cur, new: new_cur, len: tail_len });
    out
}

/// Reusable diff state for both the Review panel and inline tool-step diffs.
pub struct DiffDocState {
    pub(crate) files: SharedFileDiffs,
    pub(crate) sole_sides: SharedSoleSides,
    pub(crate) full_texts: FullTextCache,
    pub(crate) ui: Vec<FileUi>,
    pub(crate) mode: DiffMode,
    pub(crate) expand_mode: ExpandMode,
    pub(crate) wrap: bool,
    pub(crate) hide_file_headers: bool,
    /// Draws only this file's rows: Review's single-file preview.
    pub(crate) only: Option<usize>,
    /// The selected lines and the gesture on the line numbers making them (rune-kit's shared machine).
    pub(crate) lines: LineSelection<DiffLine>,
    pub(crate) copy_side: Side,
    pub(crate) syntax_doc: crate::highlight::DiffDocGuard,
    pub(crate) content_id: u64,
    pub(crate) has_pending: crate::highlight::PendingFlag,
    pub(crate) last_hl_epoch: Cell<u64>,
    pub(crate) chunks: RefCell<ChunkMap<(u32, Side, u32)>>,
    pub(crate) side_lines: Vec<Vec<[Box<[u32]>; 2]>>,
    pub(crate) gaps: Vec<Vec<GapSpan>>,
    pub(crate) digits: Vec<u32>,
    pub(crate) columns: u32,
    pub(crate) rows: Vec<DiffRow>,
    pub(crate) file_rows: Vec<u32>,
    pub(crate) hunk_rows: Vec<u32>,
    pub(crate) rev: u64,
    pub(crate) keys_rev: u64,
    pub(crate) visible_rows: Range<usize>,
    pub(crate) view_w: Cell<f32>,
    pub(crate) scroll: crate::ScrollMetrics,
    /// The rows' laid-out heights by key: a drag down the numbers walks them.
    pub(crate) heights: RowHeights,
    pub(crate) visible: usize,
    pub(crate) reported: Option<usize>,
    pub(crate) nav: Option<u32>,
    /// The line row the keyboard's line cursor is on: the diff's one Tab stop, which Up and Down
    /// move (a roving tab index). None: the first line row.
    pub(crate) cursor: Option<u32>,
    /// Find in the diff: Pierre's file find over the rows it shows (`super::find`).
    pub find: super::find::DiffFind,
}

impl Default for DiffDocState {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl std::fmt::Debug for DiffDocState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffDocState")
            .field("files", &self.files.len())
            .field("rows", &self.rows.len())
            .field("mode", &self.mode)
            .finish()
    }
}

impl DiffDocState {
    fn empty(mode: DiffMode, expand_mode: ExpandMode) -> Self {
        Self {
            files: empty_shared_files(), sole_sides: empty_shared_sole_sides(),
            full_texts: FullTextCache::new(), ui: Vec::new(),
            mode, expand_mode,
            // Desktop's review wraps long lines (`overflow={props.overflow ?? "wrap"}`,
            // session-ui `session-review.tsx:691`); only the narrow review lets them scroll.
            wrap: true, hide_file_headers: false, only: None, lines: LineSelection::default(),
            copy_side: Side::New,
            syntax_doc: crate::highlight::DiffDocGuard::new(),
            content_id: crate::highlight::next_content_id(),
            has_pending: crate::highlight::PendingFlag::default(),
            last_hl_epoch: Cell::new(0),
            chunks: RefCell::new(HashMap::new()), side_lines: Vec::new(),
            gaps: Vec::new(), digits: Vec::new(), columns: 0, rows: Vec::new(),
            file_rows: Vec::new(), hunk_rows: Vec::new(), rev: 0, keys_rev: 0,
            visible_rows: 0..0, view_w: Cell::new(0.0), scroll: Default::default(),
            heights: RowHeights::default(), visible: 0, reported: None, nav: None, cursor: None,
            find: Default::default(),
        }
    }

    pub fn new(files: Vec<FileDiff>) -> Self {
        let mut s = Self::empty(DiffMode::Unified, ExpandMode::Collapse);
        s.set_files(files);
        s
    }

    /// Inline single-file diff (e.g. for an `edit` tool step in the session timeline) without file header rows.
    pub fn inline(file: FileDiff) -> Self {
        let mut s = Self::new(vec![file]);
        s.hide_file_headers = true;
        s.rebuild();
        s
    }

    pub fn inline_prepared(file: FileDiff) -> PreparedDiffDoc {
        Self::inline(file).into_prepared()
    }

    /// Builds a review [`PreparedDiffDoc`] off the UI thread: sets `mode`, `expand_mode` and the
    /// previewed `active_path` before building rows once, searches `find_query` when Find is
    /// open, and colours the chunks visible at the top of the preview.
    pub fn prepared(
        files: Vec<FileDiff>,
        mode: DiffMode,
        expand_mode: ExpandMode,
        active_path: Option<&str>,
        find_query: Option<String>,
    ) -> PreparedDiffDoc {
        let mut s = Self::empty(mode, expand_mode);
        if let Some(q) = find_query {
            s.seed_find(q);
        }
        s.install_files(files, active_path);
        s.prewarm_visible_chunks();
        s.into_prepared()
    }

    pub fn into_prepared(self) -> PreparedDiffDoc {
        PreparedDiffDoc::from_state(self)
    }

    /// Converts `self` into an opaque `Send` payload for off-thread disposal without cloning shared
    /// `files` that are still referenced by another viewer or cache entry.
    pub fn into_send_drop(self) -> impl Send + 'static {
        PreparedDiffDoc::from_state_drop(self)
    }

    /// Draws only file `file`'s rows (`None`: every file's, one under another).
    pub fn show_only(&mut self, file: Option<usize>) {
        let file = file.filter(|&f| f < self.files.len());
        if let Some(p) = file.and_then(|f| self.files.get(f)).map(FileDiff::path) { self.full_texts.touch(p); }
        if self.only != file {
            self.only = file;
            self.set_selection(None);
            self.visible = file.unwrap_or(0);
            self.reported = None;
            self.visible_rows = 0..0;
            self.rebuild();
        }
    }

    /// The file whose rows alone show, if one.
    pub fn only(&self) -> Option<usize> {
        self.only
    }

    pub fn set_hide_file_headers(&mut self, hide: bool) {
        if self.hide_file_headers != hide {
            self.hide_file_headers = hide;
            self.rebuild();
        }
    }

    /// Shared reference-counted handle to this viewer's file diffs (O(1) clone, zero hunk copies).
    pub fn shared_files(&self) -> SharedFileDiffs {
        Rc::clone(&self.files)
    }

    /// Shared per-file sole-side cache paired with [`Self::shared_files`].
    pub fn shared_sole_sides(&self) -> SharedSoleSides {
        Rc::clone(&self.sole_sides)
    }

    /// Stable allocation address of the shared `Vec<FileDiff>` for deduplicated byte accounting.
    pub fn files_ptr(&self) -> usize {
        Rc::as_ptr(&self.files) as usize
    }

    /// Transfer the patches when extending a listing. Unwraps in O(1) when uniquely owned, and
    /// clones only when another viewer or cache snapshot still shares the `Rc` (bounded by the
    /// review cache cap: 4 MiB / 20k lines).
    pub fn take_files(&mut self) -> Vec<FileDiff> {
        Rc::unwrap_or_clone(std::mem::replace(&mut self.files, empty_shared_files()))
    }

    pub fn set_files(&mut self, mut files: Vec<FileDiff>) {
        files.shrink_to_fit();
        let shared = if files.is_empty() { empty_shared_files() } else { Rc::new(files) };
        self.install_shared_files(shared, None, None);
    }

    /// Installs already-shared file diffs (and optional precomputed sole sides) without cloning hunks.
    pub fn set_shared_files(&mut self, files: SharedFileDiffs, sole_sides: Option<SharedSoleSides>) {
        self.install_shared_files(files, sole_sides, None);
    }

    fn install_files(&mut self, mut files: Vec<FileDiff>, active_path: Option<&str>) {
        files.shrink_to_fit();
        let shared = if files.is_empty() { empty_shared_files() } else { Rc::new(files) };
        self.install_shared_files(shared, None, active_path);
    }

    fn install_shared_files(
        &mut self,
        files: SharedFileDiffs,
        sole_sides: Option<SharedSoleSides>,
        active_path: Option<&str>,
    ) {
        self.side_lines = files
            .iter()
            .map(|f| {
                f.hunks
                    .iter()
                    .map(|h| {
                        let on = |side: Side| (0..h.lines.len() as u32).filter(|&i| h.lines[i as usize].number(side).is_some()).collect::<Box<[_]>>();
                        [on(Side::Old), on(Side::New)]
                    })
                    .collect()
            })
            .collect();
        self.ui = files
            .iter()
            .zip(&self.side_lines)
            .map(|(f, sl)| FileUi {
                collapsed: false,
                monotonic: super::nav::is_file_monotonic(f, sl),
                folds: vec![Fold::Folded { top: 0, bottom: 0 }; f.hunks.len() + 1],
            })
            .collect();
        // A folded full-context diff carries its whole new text, so its unchanged ranges expand
        // without a fetch, within `MAX_FULL_TEXT_BYTES` (`active_path` kept first).
        self.full_texts.sync_files(&files, active_path);
        self.sole_sides = sole_sides
            .filter(|s| s.len() == files.len())
            .unwrap_or_else(|| {
                if files.is_empty() {
                    empty_shared_sole_sides()
                } else {
                    files.iter().map(FileDiff::sole_side).collect::<Rc<[_]>>()
                }
            });
        self.files = files;
        self.only = active_path.and_then(|p| self.file_index(p));
        self.recompute_metrics();
        for f in 0..self.files.len() {
            for gap in 0..self.gaps[f].len() {
                self.ui[f].folds[gap] = Fold::initial(self.gap_facts(f, gap));
            }
        }
        if let (_, Some(event)) = ExpandMode::Collapse.step(self.expand_mode) {
            self.step_file_folds(None, event);
        }
        self.set_selection(None);
        self.reset_syntax_state(16);
        self.heights.clear();
        self.visible = self.only.unwrap_or(0);
        self.reported = None;
        self.visible_rows = 0..0;
        self.rebuild();
    }

    fn prewarm_visible_chunks(&mut self) {
        self.prewarm_visible_chunks_pooled();
    }

    fn recompute_metrics(&mut self) {
        self.gaps = self
            .files
            .iter()
            .map(|f| compute_gaps(f, self.full_texts.get(f.path())))
            .collect();
        self.digits = self
            .files
            .iter()
            .map(|f| {
                let last_hunk = f
                    .hunks
                    .last()
                    .map_or(1, |h| hunk_end(h, Side::Old).max(hunk_end(h, Side::New)));
                let last_full = self.full_texts.get(f.path()).map_or(0, SourceLines::len);
                (last_hunk.max(last_full).max(1).ilog10() + 1).max(3)
            })
            .collect();
        let hunk_cols = self
            .files
            .iter()
            .flat_map(|f| &f.hunks)
            .flat_map(|h| &h.lines)
            .map(|l| visual_columns(&l.text))
            .max()
            .unwrap_or(0);
        let full_cols = self.full_texts.values().map(SourceLines::columns).max().unwrap_or(0);
        self.columns = hunk_cols.max(full_cols);
    }

    /// What range `gap` of file `f`'s transitions read.
    fn gap_facts(&self, f: usize, gap: usize) -> GapFacts {
        GapFacts {
            len: self.gaps[f][gap].len,
            has_text: self.has_full_text(f),
            first: gap == 0,
            last: gap + 1 == self.gaps[f].len(),
        }
    }

    /// Steps every range of file `only` (every file's when `None`) with `event`.
    fn step_file_folds(&mut self, only: Option<usize>, event: FoldEvent) {
        for f in (0..self.files.len()).filter(|&f| only.is_none_or(|o| o == f)) {
            for gap in 0..self.gaps[f].len() {
                let facts = self.gap_facts(f, gap);
                // Only a range's own reveal asks for text; these events never do.
                self.ui[f].folds[gap] = self.ui[f].folds[gap].step(event, facts).0;
            }
        }
    }

    /// Attaches full file contents for `path`: every range of that file waiting on it opens as
    /// it was asked to, and under "Show all lines" the rest open too.
    pub fn attach_file_text(&mut self, path: &str, text: &str) -> bool {
        let active = self.files.get(self.only.unwrap_or(self.visible)).map(|f| f.path().to_owned());
        if let Some(act) = active.as_deref().filter(|&a| a != path) {
            let new_bytes = super::full_texts::estimate_bytes(path, text);
            if self.full_texts.entry_bytes_of(act).saturating_add(new_bytes) > super::full_texts::MAX_FULL_TEXT_BYTES {
                self.text_failed(path);
                return false;
            }
        }
        self.full_texts.insert(path.to_owned(), SourceLines::new(text));
        let evicted = self.full_texts.evict_over_budget(|p| p == path || active.as_deref() == Some(p));
        self.recompute_metrics();
        self.invalidate_syntax_for_paths(path, &evicted);
        for f in 0..self.files.len() {
            let fp = self.files[f].path();
            if evicted.iter().any(|e| e == fp) {
                self.step_file_folds(Some(f), FoldEvent::Fold);
            } else if fp == path {
                self.step_file_folds(Some(f), FoldEvent::TextArrived);
                if self.expand_mode == ExpandMode::Expand { self.step_file_folds(Some(f), FoldEvent::Unfold); }
            }
        }
        self.rebuild();
        true
    }

    pub fn full_text_bytes(&self) -> usize { self.full_texts.total_bytes() }

    /// Drops all cached full file texts, shrinks storage, clears measured heights, and refolds gaps.
    pub fn clear_full_texts(&mut self) -> bool {
        if self.full_texts.is_empty() { return false; }
        self.full_texts.clear(); self.recompute_metrics(); self.step_file_folds(None, FoldEvent::Fold);
        self.reset_syntax_state(16); self.heights.clear(); self.rebuild(); true
    }

    /// The text of `path` can't be had: ranges waiting on it fold again.
    pub fn text_failed(&mut self, path: &str) {
        let of_path: Vec<usize> = (0..self.files.len()).filter(|&f| self.files[f].path() == path).collect();
        for f in of_path {
            self.step_file_folds(Some(f), FoldEvent::TextFailed);
        }
        self.rebuild();
    }

    pub fn has_full_text(&self, file: usize) -> bool {
        self.files
            .get(file)
            .is_some_and(|f| self.full_texts.contains_key(f.path()))
    }

    pub fn files(&self) -> &[FileDiff] {
        &self.files
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn keys_rev(&self) -> u64 {
        self.keys_rev
    }

    /// The rows' height one under another, unwrapped: a diff shown whole inside another scroll.
    /// A row laid out with comments under it counts as tall as it came out.
    pub fn rows_height(&self) -> f32 {
        (0..self.rows.len()).map(|r| self.estimate(r)).sum()
    }

    pub fn file_index(&self, path: &str) -> Option<usize> {
        self.files
            .iter()
            .position(|f| f.path() == path || f.old_path.as_deref() == Some(path))
    }

    pub fn mode(&self) -> DiffMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: DiffMode) {
        if self.mode != mode {
            self.mode = mode;
            self.heights.clear();
            self.rebuild();
        }
    }

    pub fn expand_mode(&self) -> ExpandMode {
        self.expand_mode
    }

    pub fn set_expand_mode(&mut self, mode: ExpandMode) {
        let (next, event) = self.expand_mode.step(mode);
        self.expand_mode = next;
        if let Some(event) = event {
            self.step_file_folds(None, event);
            self.rebuild();
        }
    }

    pub fn wrap(&self) -> bool {
        self.wrap
    }

    pub fn set_wrap(&mut self, wrap: bool) {
        if self.wrap != wrap {
            self.wrap = wrap;
            self.heights.clear();
            self.rev += 1;
        }
    }

    pub fn wraps(&self) -> bool {
        self.wrap || self.mode == DiffMode::Split
    }

    /// In split mode, the one side `file` shows across the whole width, as Desktop's review
    /// draws an added or deleted file: one column, no empty half.
    pub(crate) fn single_column(&self, file: usize) -> Option<Side> {
        if self.mode != DiffMode::Split {
            return None;
        }
        self.sole_sides.get(file).copied().flatten().or_else(|| self.files.get(file)?.sole_side())
    }

    pub fn collapsed(&self, file: usize) -> bool {
        self.ui.get(file).is_some_and(|u| u.collapsed)
    }

    pub fn set_collapsed(&mut self, file: usize, collapsed: bool) {
        if let Some(u) = self.ui.get_mut(file).filter(|u| u.collapsed != collapsed) {
            u.collapsed = collapsed;
            self.rebuild();
        }
    }

    pub fn hidden(&self, file: usize, gap: usize) -> Option<u32> {
        let g = self.gaps.get(file)?.get(gap)?;
        self.ui[file].folds[gap].hidden(g.len)
    }

    /// Range `gap` of `file`'s fold.
    pub fn fold(&self, file: usize, gap: usize) -> Option<Fold> {
        self.ui.get(file)?.folds.get(gap).copied()
    }

    /// Opens range `gap` of `file` as a separator does. Asks the app to load the file's text
    /// (`FetchText`) when it has to wait for it; the range shows as expanding until
    /// [`Self::attach_file_text`] or [`Self::text_failed`].
    pub fn reveal(&mut self, file: usize, gap: usize, how: Reveal) -> Option<FoldEffect> {
        let fold = self.fold(file, gap)?;
        if let Some(f) = self.files.get(file) { self.full_texts.touch(f.path()); }
        let (next, effect) = fold.step(FoldEvent::Reveal(how), self.gap_facts(file, gap));
        if next != fold {
            self.ui[file].folds[gap] = next;
            self.rebuild();
        }
        effect
    }

    /// Opens `gap` of `file` by `how`, when the file's text is loaded.
    pub fn expand(&mut self, file: usize, gap: usize, how: Expand) -> bool {
        self.has_full_text(file) && self.reveal(file, gap, Reveal::Step(how)).is_none()
    }

    pub fn digits(&self, file: usize) -> u32 {
        self.digits.get(file).copied().unwrap_or(3)
    }

    pub fn columns(&self) -> u32 {
        self.columns
    }

    pub fn set_viewport(&self, r: [f32; 4]) { let w = if r[2].is_finite() && r[2] > 0.0 { r[2] } else { 0.0 }; self.view_w.set(w); self.scroll.seed_view_w(w); }
    pub fn view_width(&self) -> f32 { let sw = self.scroll.view_w(); if sw > 0.0 { sw } else { self.view_w.get() } }
    /// Preserves measured scroll metrics (and shared `live_view_w` handle) across an in-place swap.
    pub fn carry_scroll_from(&mut self, prev: &Self) { self.view_w.set(prev.view_width()); self.scroll = prev.scroll.clone(); }
    pub(crate) fn bump_rev(&mut self) { self.rev = self.rev.wrapping_add(1); }

    pub(crate) fn set_visible_rows(&mut self, rows: Range<usize>) -> (Option<usize>, bool) {
        let before_sticky = self.sticky();
        let len = self.rows.len();
        self.visible_rows = rows.start.min(len)..rows.end.min(len);
        if let Some(n) = self.nav
            && self.visible_rows.contains(&(n as usize))
            && let Some(&r) = self.rows.get(n as usize)
        {
            self.visible = r.file();
        } else {
            self.nav = None;
            if let Some(&r) = self.rows.get(self.visible_rows.start) {
                self.visible = r.file();
            }
        }
        let reported = (!self.files.is_empty() && self.reported != Some(self.visible)).then(|| {
            self.reported = Some(self.visible);
            self.visible
        });
        (reported, self.sticky() != before_sticky)
    }

    pub(crate) fn row_from(&self, from: u32, mut y: f32) -> Option<u32> {
        let mut r = usize::try_from(from).ok()?.min(self.rows.len().checked_sub(1)?);
        while y < 0.0 && r > 0 {
            r -= 1;
            y += self.estimate(r);
        }
        while r + 1 < self.rows.len() {
            let h = self.estimate(r);
            if y < h {
                break;
            }
            y -= h;
            r += 1;
        }
        Some(r as u32)
    }

    pub fn sticky(&self) -> Option<usize> {
        if self.hide_file_headers || self.files.is_empty() || self.visible_rows.is_empty() {
            return None;
        }
        let f = self.visible;
        if self.collapsed(f) || self.only.is_some_and(|o| o != f) {
            return None;
        }
        let header = *self.file_rows.get(f)? as usize;
        (self.visible_rows.start > header && self.visible_rows.start < self.rows.len()).then_some(f)
    }

    /// Row `r`'s height: as laid out, else its kind's (a wrapped line, or one with comments
    /// under it, is taller than a line).
    pub(super) fn estimate(&self, r: usize) -> f32 {
        if !self.heights.is_empty()
            && let Some(rk) = self.row_key_at(r)
        {
            let mut buf = [0u8; 32];
            if let Some(h) = self.heights.get(rk.fmt_into(&mut buf)) {
                return h;
            }
        }
        match self.rows[r] {
            DiffRow::File(_) => HEADER_H,
            DiffRow::Note(_) => NOTE_H,
            DiffRow::Gap { .. } => GAP_H,
            _ => LINE_H,
        }
    }

    pub fn side_line(&self, f: usize, side: Side, n: u32) -> Option<&str> {
        let file = &self.files[f];
        let hunks = &file.hunks;
        let h = hunks.partition_point(|hk| hunk_end(hk, side) <= n);
        if let Some(hunk) = hunks.get(h).filter(|hk| hunk_first(hk, side) <= n) {
            let i = self.side_lines[f][h][side as usize].get((n - hunk_first(hk_ref(hunk), side)) as usize)?;
            return Some(&hunk.lines[*i as usize].text);
        }
        let g = *self.gaps.get(f)?.get(h)?;
        let off = n.checked_sub(if side == Side::Old { g.old } else { g.new })?;
        let full = self.full_texts.get(file.path())?;
        full.line(g.new.saturating_add(off))
    }

    fn chunk_of(&self, f: usize, side: Side, n: u32) -> Option<std::sync::Arc<HighlightChunk>> {
        self.chunk_of_pooled(f, side, n)
    }

    pub(crate) fn highlight_hash(&self, f: usize, side: Side, n: u32) -> u64 {
        self.chunk_of(f, side, n)
            .map_or(0, |chunk| chunk.line_hash((n.saturating_sub(1) % CHUNK_LINES) as usize))
    }

    pub(crate) fn highlights(&self, f: usize, side: Side, n: u32) -> Vec<(Range<usize>, Paint)> {
        self.chunk_of(f, side, n)
            .map_or_else(Vec::new, |chunk| chunk.line_highlights((n.saturating_sub(1) % CHUNK_LINES) as usize))
    }

    pub fn keep_keys_rev(&mut self, prev: &Self) {
        if self.rows.len() == prev.rows.len()
            && self
                .rows
                .iter()
                .zip(&prev.rows)
                .all(|(&a, &b)| self.row_key(a) == prev.row_key(b))
        {
            self.keys_rev = prev.keys_rev;
        }
    }

    pub(crate) fn row_line(&self, r: DiffRow, side: Side) -> Option<u32> {
        row_line_in(&self.files, r, side)
    }

    fn rebuild(&mut self) {
        self.rev += 1;
        self.nav = None;
        let mut rows = Vec::new();
        self.file_rows.clear();
        self.hunk_rows.clear();
        for (f, file) in self.files.iter().enumerate() {
            let fu = f as u32;
            self.file_rows.push(rows.len() as u32);
            if self.only.is_some_and(|o| o != f) {
                continue;
            }
            if !self.hide_file_headers {
                rows.push(DiffRow::File(fu));
                if self.ui[f].collapsed {
                    continue;
                }
            }
            if file.hunks.is_empty() {
                rows.push(DiffRow::Note(fu));
                continue;
            }
            for gap in 0..=file.hunks.len() {
                let g = self.gaps[f][gap];
                let (top, bottom) = self.ui[f].folds[gap].shown(g.len);
                let ctx = |k: u32| DiffRow::Ctx { f: fu, old: g.old + k, new: g.new + k };
                rows.extend((0..top).map(ctx));
                let hidden = g.len.map(|n| n.saturating_sub(top.saturating_add(bottom)));
                let first_row = rows.len() as u32;
                if hidden.is_some_and(|n| n > 0) {
                    rows.push(DiffRow::Gap { f: fu, gap: gap as u32 });
                }
                if let Some(n) = g.len {
                    rows.extend((n - bottom.min(n)..n).map(ctx));
                }
                let Some(h) = file.hunks.get(gap) else { break };
                self.hunk_rows.push(first_row);
                let hu = gap as u32;
                // Split rows pair lines as Pierre does, by similarity in an uneven run
                // (`realignChangeContent.js`), from rune-kit's `Line::pair`.
                match self.mode {
                    DiffMode::Split => rows.extend(h.split_rows().map(|r| match r {
                        SplitRow::Pair { del, add } => DiffRow::Pair { f: fu, h: hu, del: del as u32, add: add as u32 },
                        SplitRow::Line(i) => DiffRow::Line { f: fu, h: hu, i: i as u32 },
                    })),
                    DiffMode::Unified => rows.extend((0..h.lines.len() as u32).map(|i| DiffRow::Line { f: fu, h: hu, i })),
                }
            }
        }
        static KEYS: AtomicU64 = AtomicU64::new(1);
        self.keys_rev = KEYS.fetch_add(1, Ordering::Relaxed);
        crate::shrink_vec_slack(&mut rows, 32);
        crate::shrink_vec_slack(&mut self.file_rows, 16); crate::shrink_vec_slack(&mut self.hunk_rows, 16);
        let len = rows.len();
        self.rows = rows;
        self.visible_rows = self.visible_rows.start.min(len)..self.visible_rows.end.min(len);
        self.refind();
    }
}

pub(super) fn row_line_in(files: &[FileDiff], r: DiffRow, side: Side) -> Option<u32> {
    match r {
        DiffRow::Ctx { old, new, .. } => Some(if side == Side::Old { old } else { new }),
        DiffRow::Line { f, h, i } => files[f as usize].hunks[h as usize].lines[i as usize].number(side),
        DiffRow::Pair { f, h, del, add } => {
            let i = if side == Side::Old { del } else { add };
            files[f as usize].hunks[h as usize].lines[i as usize].number(side)
        }
        _ => None,
    }
}

fn hk_ref(h: &Hunk) -> &Hunk {
    h
}
