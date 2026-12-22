//! State, line selection, and in-file search (`⌘F`) for [`CodeViewer`](super::CodeViewer).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Key, KeyEvent, TextEdit, Tx};
use rune_kit::line_selection::{Column, LineEvent, LineSelection, Lines};
use rune_kit::syntax::Paint;

mod content;
mod find;

pub use crate::prepared::Prepared;
use crate::prepared::{BAND_LINES, LineIds, Prior, fresh_line_ids};
use crate::{
    CHUNK_LINES, ChunkMap, HighlightChunk, KeyMatch, LINE_H, LineHeights, SourceLines,
    lang_for_path,
};

pub use content::{Content, ContentEffect, ContentEvent, FileLineSelection};
pub use find::{DocFind, DocFindEvent};
pub(crate) use find::{FileMatch, Slab, collect_file_matches};

/// Shared immutable path buffer (`Rc<str>`) exposing `capacity()` for
/// `file::cache::CodeDocState::resident_bytes` so `CodeDocState` retains one `Rc<str>` without
/// editing `file/cache.rs`.
pub(super) struct SharedPath(Rc<str>);

impl SharedPath {
    #[inline]
    pub(super) fn capacity(&self) -> usize {
        self.0.len()
    }
}

/// Shared code-document state rendered by [`CodeViewer`](super::CodeViewer).
pub struct CodeDocState {
    pub(super) path: SharedPath,
    pub(super) lang: Option<&'static str>,
    pub(super) source: SourceLines,
    pub(super) content: Content,
    wrap: bool,
    /// The text ends with a newline: the empty line after it shows numbered.
    pub(super) trailing: bool,
    pub(super) digits: u32,
    /// Monotonic identity per logical line, preserved across unchanged prefixes and suffixes.
    pub(super) line_ids: LineIds,
    /// Band index range whose lines were 100% replaced on reload, formatted as `"cbn{lid}"`.
    pub(super) replaced_bands: Range<u32>,
    mounted_cur: Cell<(u32, u32)>,
    mounted_prev: Cell<(u32, u32)>,
    /// Band range last reported overlapping the viewport by `El::on_visible_rows`.
    visible_bands: Cell<Option<(usize, usize)>>,
    /// Whether the clamped cursor's band is inside `visible_bands` (starts `true` until first report).
    cursor_in_view: Cell<bool>,
    /// The selected lines and the gesture on the line numbers making them (rune-kit's shared machine).
    lines: LineSelection<u32>,
    pub(super) syntax_doc: crate::highlight::FileDocGuard,
    pub(super) content_id: u64,
    pub(super) has_pending: crate::highlight::PendingFlag,
    pub(super) last_hl_epoch: Cell<u64>,
    pub(super) last_web_gen: Cell<u64>,
    #[cfg(target_arch = "wasm32")]
    pub(super) fallback_count: Cell<usize>,
    pub(super) chunks: RefCell<ChunkMap<u32>>,
    pub(super) recent: RefCell<Option<(u32, Arc<HighlightChunk>)>>,
    pub find_input: TextEdit,
    find: DocFind,
    /// The text's folded lines for Find, folded on a worker when Find opens and dropped when
    /// Find closes or the text changes: a keystroke scans it, never folds the file.
    pub(super) slab: Slab,
    /// Compact `12 B` hits sorted by `(line, start)` for `O(log M)` per-line `partition_point`.
    pub(super) matches: Vec<FileMatch>,
    #[cfg(target_arch = "wasm32")]
    pub(super) deferred_refind: bool,
    pub(crate) scroll: crate::ScrollMetrics,
    /// The rows' laid-out heights, for a drag down the numbers.
    pub(crate) heights: LineHeights,
    pub rev: u64,
    pub keys_rev: u64,
    /// The line (1-based) the keyboard's line cursor is on: the view's one Tab stop, which Up
    /// and Down move (a roving tab index).
    pub(super) cursor: u32,
    /// Line (1-based) currently under the pointer so `plus_button` mounts lazily on hover.
    pub(super) hovered_line: Option<u32>,
    /// Counts Find's open, close, query and step transitions, so a `PoseOnly` scroll key
    /// (`CodeDocState::pose_scroll_key`) never replays rows lit for an earlier find state.
    pub(super) pose_epoch: u32,
    /// Cached bounded-window `max_cols` for unwrapped `content_width`, keyed by
    /// `(content_id, pose_epoch)` so steady frames skip rescanning up to 2.09 MB of lines.
    pub(super) max_cols_cache: Cell<Option<(u64, u32, u32)>>,
}

impl Default for CodeDocState {
    fn default() -> Self {
        Self::new("", "")
    }
}

impl std::fmt::Debug for CodeDocState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeDocState")
            .field("path", &self.path())
            .field("lines", &self.source.len())
            .finish()
    }
}

impl CodeDocState {
    pub fn new(path: impl Into<String>, content: &str) -> Self {
        Self::from_path(path.into(), content)
    }

    fn from_path(path: String, content: &str) -> Self {
        let lang = lang_for_path(&path);
        let mut s = Self {
            path: SharedPath(Rc::from(path)),
            lang,
            source: SourceLines::default(),
            content: Content::Loading,
            wrap: false,
            trailing: false,
            digits: 3,
            line_ids: LineIds::Empty,
            replaced_bands: 0..0,
            mounted_cur: Cell::new((u32::MAX, 0)),
            mounted_prev: Cell::new((0, 0)),
            visible_bands: Cell::new(None),
            cursor_in_view: Cell::new(true),
            lines: LineSelection::default(),
            syntax_doc: crate::highlight::FileDocGuard::new(),
            content_id: crate::highlight::next_content_id(),
            has_pending: crate::highlight::PendingFlag::default(),
            last_hl_epoch: Cell::new(0),
            last_web_gen: Cell::new(rune_kit::syntax::web_ready_generation()),
            #[cfg(target_arch = "wasm32")]
            fallback_count: Cell::new(0),
            chunks: RefCell::new(HashMap::new()),
            recent: RefCell::new(None),
            find_input: TextEdit::new(""),
            find: DocFind::Closed,
            slab: Slab::Absent,
            matches: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            deferred_refind: false,
            scroll: Default::default(),
            heights: LineHeights::default(),
            rev: 1,
            keys_rev: 1,
            cursor: 1,
            hovered_line: None,
            pose_epoch: 0,
            max_cols_cache: Cell::new(None),
        };
        if !content.is_empty() {
            s.set_text(content);
        }
        s
    }

    pub fn loading(path: impl Into<String>) -> Self {
        Self::new(path, "")
    }

    pub fn set_text(&mut self, content: &str) {
        let size = content.len();
        if content.contains('\0') {
            self.digits = 3;
            self.set_binary(size);
            return;
        }
        let _ = self.content.step(ContentEvent::LoadedText { size });
        self.source = SourceLines::new(content);
        // Pierre numbers the empty line after a file's last newline too.
        self.trailing = content.ends_with('\n');
        let count = self.line_count();
        self.line_ids = fresh_line_ids(count);
        self.replaced_bands = 0..0;
        self.digits = digits_for(count);
        self.hovered_line = None;
        self.scroll.reset_hover_gate();
        self.reset_syntax_state(16);
        self.heights.clear();
        self.slab = Slab::Absent;
        self.prepare_slab();
        self.recompute_matches();
        self.bump_keys_impl();
    }

    /// Snapshot for [`Prepared::new`], so a background read keeps unchanged line identities and
    /// colours only what changed around the viewport.
    pub fn prior(&self) -> Prior {
        Prior {
            source: self.source.clone(),
            trailing: self.trailing,
            line_ids: self.line_ids.clone(),
            lang: self.lang,
            mounted: self.mounted_range_impl(),
            doc_id: Some(self.syntax_doc.id()),
            content_id: self.content_id,
        }
    }

    /// A read's text, split (and folded and searched for Find when it was open) off the UI
    /// thread (`Prepared::new`), in place of what shows: as Desktop's reload, the selected
    /// lines and the scroll stay, Find keeps its query and lights the first match again
    /// (`pierre/file-find-machine.ts`, `refresh.requested` with `reset`), without scrolling, and
    /// unchanged highlight chunks and row identities carry across.
    pub fn refresh(&mut self, prepared: Prepared) {
        #[cfg(target_arch = "wasm32")]
        {
            super::split_bridge::refresh(self, prepared);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.refresh_impl(prepared);
    }

    pub(super) fn refresh_impl(&mut self, mut prepared: Prepared) {
        let loaded_size = prepared.source.text().len();
        #[cfg(target_arch = "wasm32")]
        crate::core_ops::file_step_loaded_text(self, loaded_size);
        #[cfg(not(target_arch = "wasm32"))]
        self.step_loaded_text_impl(loaded_size);
        self.trailing = prepared.trailing;
        self.adopt_prepared_session(&mut prepared);
        *self.recent.get_mut() = None;
        let mut stale_chunks = Vec::new();
        let max_pending_c = {
            let mut cache = self.chunks.borrow_mut();
            cache.retain(|&c, chunk| {
                if prepared.keeps_chunk(c) { true } else { stale_chunks.push(chunk.clone()); false }
            });
            for (c, chunk) in prepared.chunks {
                cache.insert(c, chunk);
            }
            self.sync_fallback_count(&cache);
            cache.iter().filter_map(|(&c, ch)| ch.is_pending().then_some(c)).max()
        };
        #[cfg(target_arch = "wasm32")]
        crate::core_ops::file_retain_heights_prefix(self, prepared.prefix_rows);
        #[cfg(not(target_arch = "wasm32"))]
        self.retain_heights_prefix_impl(prepared.prefix_rows);
        // The old text, its folded copy, matches and evicted chunks are let go on a worker when
        // large: freeing a big file's is itself proportional to its size.
        let large = self.source.len() > 512 || !stale_chunks.is_empty();
        let old_source = std::mem::replace(&mut self.source, prepared.source);
        self.sync_pending_after_refresh(max_pending_c);
        let old_ids = std::mem::replace(&mut self.line_ids, prepared.line_ids);
        self.replaced_bands = prepared.replaced_bands;
        let old_slab = std::mem::replace(&mut self.slab, Slab::Absent);
        let old_matches = std::mem::take(&mut self.matches);
        if large {
            crate::prepared::drop_off_ui((old_source, old_ids, old_slab, old_matches, stale_chunks));
        }
        self.digits = digits_for(self.line_count());
        self.cursor = self.cursor.min(self.lines().max(1));
        if self.hovered_line.is_some_and(|n| n as usize > self.line_count()) {
            self.hovered_line = None;
        }
        self.scroll.clear_deferred_hover();
        self.find.restart();
        match prepared.find {
            Some(find) if self.find_open() => {
                let same = find.query == self.find.query();
                self.slab = Slab::Ready(find.slab);
                if same {
                    self.matches = find.matches;
                } else {
                    // The query changed during the read: found again as a keystroke finds.
                    self.recompute_matches_impl();
                }
            }
            _ => {
                self.prepare_slab();
                self.recompute_matches_impl();
            }
        }
        self.bump_keys();
    }

    #[inline]
    pub(crate) fn hovered_line(&self) -> Option<u32> {
        self.hovered_line
    }

    #[inline]
    pub(crate) fn would_change_hovered_line(&self, n: u32, inside: bool) -> bool {
        if inside {
            self.hovered_line != Some(n)
        } else {
            self.hovered_line == Some(n)
        }
    }

    #[inline]
    pub(crate) fn clear_hovered_line(&mut self) -> bool {
        self.hovered_line.take().is_some()
    }

    pub(crate) fn set_hovered_line(&mut self, n: u32, inside: bool) -> bool {
        let next = if inside {
            Some(n)
        } else if self.hovered_line == Some(n) {
            None
        } else {
            return false;
        };
        if self.hovered_line == next {
            return false;
        }
        self.hovered_line = next;
        true
    }

    pub fn line_id(&self, n: u32) -> u32 { self.line_ids.get((n as usize).wrapping_sub(1)).unwrap_or(0) }

    /// Formats band `b`'s virtual-row key onto a stack buffer (`"cbn{lid}"` for replaced bands,
    /// `"cb{b}"` otherwise) and passes it to `emit` with zero heap allocation.
    #[inline]
    pub(crate) fn emit_band_key(&self, b: usize, emit: &mut dyn FnMut(&str)) {
        let (prefix, n) =
            if u32::try_from(b).is_ok_and(|bu| self.replaced_bands.contains(&bu)) {
                let lid = self.line_ids.get(b.saturating_mul(BAND_LINES as usize)).unwrap_or(0);
                ("cbn", lid as usize)
            } else {
                ("cb", b)
            };
        opencode_ui::virtual_key::emit_index_key(prefix, n, emit);
    }

    pub(crate) fn begin_build(&self) {
        let cur = self.mounted_cur.get();
        if cur.1 > 0 {
            self.mounted_prev.set(cur);
        }
        self.mounted_cur.set((u32::MAX, 0));
    }

    pub(crate) fn note_mounted_row(&self, n: u32) {
        let (lo, hi) = self.mounted_cur.get();
        self.mounted_cur.set((lo.min(n), hi.max(n)));
    }

    pub(crate) fn step_loaded_text_impl(&mut self, size: usize) {
        let _ = self.content.step(ContentEvent::LoadedText { size });
    }

    pub(crate) fn retain_heights_prefix_impl(&self, prefix: u32) {
        self.heights.retain_prefix(prefix);
    }

    #[inline]
    pub(crate) fn mounted_range(&self) -> (u32, u32) {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::file_mounted_range(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.mounted_range_impl()
    }

    pub(crate) fn mounted_range_impl(&self) -> (u32, u32) {
        [self.mounted_cur.get(), self.mounted_prev.get()]
            .into_iter()
            .find(|r| r.1 > 0)
            .unwrap_or((1, CHUNK_LINES * 2))
    }

    #[inline]
    pub(super) fn clamped_cursor(&self) -> u32 {
        self.cursor.clamp(1, u32::try_from(self.line_count()).unwrap_or(u32::MAX).max(1))
    }

    #[inline]
    fn cursor_band_in(&self, start: usize, end: usize) -> bool {
        (start..end).contains(&(((self.clamped_cursor() - 1) / BAND_LINES) as usize))
    }

    /// Recomputes and caches whether the cursor's band overlaps the last reported visible bands.
    #[inline]
    pub(super) fn sync_cursor_in_view(&self) -> bool {
        let in_view = match self.visible_bands.get() {
            Some((start, end)) if self.line_count() > 0 => self.cursor_band_in(start, end),
            _ => true,
        };
        self.cursor_in_view.set(in_view);
        in_view
    }

    /// Updates `visible_bands` from `El::on_visible_rows`; returns `true` only when cursor
    /// visibility flips so scrolling does not trigger a rebuild on every band crossing.
    pub(super) fn on_visible_bands(&self, range: Range<usize>) -> bool {
        self.visible_bands.set(Some((range.start, range.end)));
        let in_view = self.line_count() == 0 || self.cursor_band_in(range.start, range.end);
        self.cursor_in_view.replace(in_view) != in_view
    }

    /// First 1-based line of the reported visible viewport (or clamped cursor before first report).
    pub(super) fn first_visible_line(&self) -> Option<u32> {
        let count = self.line_count();
        if count == 0 { return None; }
        let max = u32::try_from(count).unwrap_or(u32::MAX);
        let from_vis = self.visible_bands.get().filter(|(s, e)| s < e).map(|(s, _)| {
            u32::try_from(s.saturating_mul(BAND_LINES as usize)).unwrap_or(u32::MAX).saturating_add(1)
        });
        Some(from_vis.map_or_else(|| self.cursor.clamp(1, max), |n| n.clamp(1, max)))
    }

    /// What `refresh` needs for Find: the query its matches are for, when Find is open.
    pub fn find_query(&self) -> Option<String> { self.find_open().then(|| self.find.query().to_owned()) }

    fn step_content(&mut self, event: ContentEvent) {
        if self.content.step(event) == ContentEffect::ClearText {
            (self.slab, self.source, self.trailing) = (Slab::Absent, SourceLines::default(), false);
            (self.line_ids, self.replaced_bands) = (LineIds::Empty, 0..0);
            self.reset_syntax_state(0);
            self.heights.clear();
            self.visible_bands.set(None);
            self.cursor_in_view.set(true);
            self.hovered_line = None;
            self.scroll.reset_hover_gate();
            self.matches = Vec::new();
            #[cfg(target_arch = "wasm32")]
            {
                self.deferred_refind = false;
            }
            self.bump_keys_impl();
        }
    }

    pub fn set_binary(&mut self, size_bytes: usize) { self.step_content(ContentEvent::LoadedBinary { size: size_bytes }); }
    pub fn set_missing(&mut self) { self.step_content(ContentEvent::Missing); }
    /// Its read failed (not a missing file): shown as `what`, `why`; a reopen reads it again.
    pub fn set_failed(&mut self, what: String, why: String) { self.step_content(ContentEvent::Failed { what, why }); }
    #[inline]
    pub fn content(&self) -> &Content { &self.content }
    /// The loaded file's size in bytes (0 while loading, missing, or failed).
    #[inline]
    pub fn size_bytes(&self) -> usize { self.content.size_bytes() }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(super) fn find_query_str(&self) -> &str {
        self.find.query()
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(super) fn restart_find(&mut self) {
        self.find.restart();
    }

    #[inline]
    pub(super) fn bump_keys(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            crate::core_ops::file_bump_keys(self);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.bump_keys_impl();
    }

    pub(crate) fn bump_keys_impl(&mut self) {
        self.rev += 1;
        static KEYS: AtomicU64 = AtomicU64::new(1);
        self.keys_rev = KEYS.fetch_add(1, Ordering::Relaxed);
        self.max_cols_cache.set(None);
    }

    #[inline]
    pub fn path(&self) -> &str { &self.path.0 }

    #[inline]
    pub(crate) fn path_rc(&self) -> Rc<str> { Rc::clone(&self.path.0) }
    /// The whole file.
    #[inline]
    pub fn text(&self) -> &str { self.source.text() }

    /// Up, Down, Home, End, Page Up and Page Down on a focused line: the cursor moves, takes
    /// focus and comes into view.
    pub(super) fn line_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift {
            return false;
        }
        let last = self.line_count().max(1) as u32;
        let at = self.cursor.clamp(1, last);
        let to = match ev.key {
            Key::Down => (at + 1).min(last),
            Key::Up => at.saturating_sub(1).max(1),
            Key::Home => 1,
            Key::End => last,
            Key::PageDown => (at + 20).min(last),
            Key::PageUp => at.saturating_sub(20).max(1),
            _ => return false,
        };
        tx.instant();
        self.cursor = to;
        let mut band = String::new();
        self.emit_band_key(((to - 1) / BAND_LINES) as usize, &mut |k| band.push_str(k));
        tx.scroll_into_view(band);
        tx.scroll_into_view(format!("cl{to}"));
        tx.focus(format!("cl{to}"), true);
        true
    }

    #[inline]
    pub fn line_count(&self) -> usize { self.lines() as usize }
    #[inline]
    pub(super) fn lines(&self) -> u32 { self.source.len() + u32::from(self.trailing) }
    #[inline]
    pub fn line(&self, n: u32) -> Option<&str> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::file_line(self, n);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.line_impl(n)
    }
    pub(crate) fn line_impl(&self, n: u32) -> Option<&str> { self.source.line(n).or((self.trailing && n == self.lines()).then_some("")) }
    #[inline]
    pub fn digits(&self) -> u32 { self.digits }
    #[inline]
    pub fn columns(&self) -> u32 { self.source.columns() }
    #[inline]
    pub fn wide_columns(&self) -> u32 { self.source.wide_columns() }
    #[inline]
    pub fn wrap(&self) -> bool { self.wrap }

    pub fn set_wrap(&mut self, wrap: bool) {
        if self.wrap != wrap {
            self.wrap = wrap;
            self.heights.clear();
            self.scroll.clear_deferred_hover();
            self.rev += 1;
        }
    }

    #[inline]
    pub fn selection(&self) -> Option<FileLineSelection> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::file_selection(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.selection_impl()
    }

    pub(crate) fn selection_impl(&self) -> Option<FileLineSelection> { self.lines.selected().map(FileLineSelection::from) }

    /// Selects `sel`, ending any press on the line numbers.
    pub fn set_selection(&mut self, sel: Option<FileLineSelection>) {
        if self.selection_impl() != sel || self.lines.tracking() {
            self.step_lines_impl(LineEvent::Set(sel.map(Lines::from)));
        }
    }

    /// Steps the line-selection gesture; a change of the selected lines redraws the rows.
    #[inline]
    fn step_lines(&mut self, event: LineEvent<u32>) {
        #[cfg(target_arch = "wasm32")]
        {
            crate::core_ops::file_step_lines(self, event);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.step_lines_impl(event);
    }

    pub(crate) fn step_lines_impl(&mut self, event: LineEvent<u32>) {
        let before = self.lines.selected();
        let _ = self.lines.step(event, |&n| Some(n));
        if self.lines.selected() != before {
            self.rev += 1;
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection_impl()?.ordered();
        // Two O(1) passes over the line index: size exactly, then copy once (no `Vec<&str>`).
        let cap = (a..=b).map(|n| self.source.line(n).map_or(0, str::len) + 1).sum::<usize>();
        let mut out = String::with_capacity(cap.saturating_sub(1));
        for n in a..=b {
            if n != a {
                out.push('\n');
            }
            out.push_str(self.source.line(n).unwrap_or(""));
        }
        Some(out)
    }

    /// A press on line `line`'s number (rune-kit's shared gesture, as Pierre's line numbers).
    pub(crate) fn press_line(&mut self, line: u32, shift: bool) { self.step_lines(LineEvent::Press { at: line, column: Column::Numbers, shift }); }

    /// The held pointer is `dy` points below the top of line `start_line`'s row (the drag's own
    /// coordinates): the line under it, by the rows' laid-out heights (a wrapped line, or one
    /// with comments under it, is taller than a line).
    pub(crate) fn drag_to_offset(&mut self, start_line: u32, mut dy: f32) {
        if self.source.is_empty() {
            return;
        }
        let last = self.lines();
        let mut at = start_line.clamp(1, last);
        let height = |n: u32| self.heights.get(n).unwrap_or(LINE_H);
        while dy < 0.0 && at > 1 {
            at -= 1;
            dy += height(at);
        }
        while at < last {
            let h = height(at);
            if dy < h {
                break;
            }
            dy -= h;
            at += 1;
        }
        self.step_lines(LineEvent::Move { at });
    }

    /// A press or drag on the line numbers is in progress (rune-kit's line-selection gesture).
    #[inline]
    pub(super) fn line_gesture_active(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::file_line_gesture_active(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.line_gesture_active_impl()
    }

    pub(crate) fn line_gesture_active_impl(&self) -> bool {
        self.lines.tracking()
    }

    /// The one selected line, while a press on its number waits to see whether it drags.
    pub(crate) fn unselecting(&self) -> Option<FileLineSelection> {
        match self.lines {
            LineSelection::Unselecting { line } => Some(line.into()),
            _ => None,
        }
    }

    /// A click on line `line`'s code: it selects that line, or clears it when it was the
    /// selection (`selection-machine.ts`, the `text` column).
    pub(crate) fn click_code(&mut self, line: u32) {
        self.step_lines(LineEvent::Press { at: line, column: Column::Text, shift: false });
        self.step_lines(LineEvent::Release);
    }

    pub(crate) fn release_line(&mut self) { self.step_lines(LineEvent::Release); }
    pub(crate) fn cancel_line(&mut self) { self.step_lines(LineEvent::Cancel); }

    #[inline]
    pub fn scroll_to_line(&mut self, scroll_key: &str, line: u32, select: bool, tx: &mut Tx) {
        #[cfg(target_arch = "wasm32")]
        {
            crate::core_ops::file_scroll_to_line(self, scroll_key, line, select, tx);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.scroll_to_line_impl(scroll_key, line, select, tx);
    }

    pub(crate) fn scroll_to_line_impl(&mut self, scroll_key: &str, line: u32, select: bool, tx: &mut Tx) {
        if self.source.is_empty() {
            return;
        }
        let clamped = line.clamp(1, self.lines());
        if select {
            self.set_selection(Some(FileLineSelection { start: clamped, end: clamped }));
        }
        let top_line = clamped.saturating_sub(3).max(1);
        tx.instant();
        tx.scroll_to_y(scroll_key.to_owned(), (top_line - 1) as f32 * LINE_H);
    }

    /// [`Self::scroll_to_line`] at `start`, selecting `start..=end`.
    pub fn scroll_to_lines(&mut self, scroll_key: &str, start: u32, end: u32, tx: &mut Tx) {
        self.scroll_to_line_impl(scroll_key, start, true, tx);
        let lines = self.lines();
        if let Some(sel) = self.selection_impl() {
            self.set_selection(Some(FileLineSelection { end: end.clamp(sel.start, lines.max(sel.start)), ..sel }));
        }
    }

    fn with_line_chunk<R>(&self, line: u32, default: R, f: impl FnOnce(&HighlightChunk, usize) -> R) -> R {
        self.chunk_of_pooled(line)
            .map_or(default, |chunk| f(&chunk, (line.saturating_sub(1) % CHUNK_LINES) as usize))
    }

    pub(crate) fn highlight_hash(&self, line: u32) -> u64 { self.with_line_chunk(line, 0, HighlightChunk::line_hash) }
    pub(crate) fn highlights(&self, line: u32) -> Vec<(Range<usize>, Paint)> { self.with_line_chunk(line, Vec::new(), HighlightChunk::line_highlights) }

    pub fn handle_key(&mut self, scroll_key: &str, ev: &KeyEvent, tx: &mut Tx, keys: &dyn KeyMatch) -> bool {
        if keys.is_find(ev, tx) {
            tx.instant();
            self.set_find_open(true);
            self.find_input.set_selection(0, self.find_input.text.len());
            return true;
        }
        // Enter and Escape commit or cancel an input method's text first (IME).
        if self.find_open() && self.find_input.focused {
            if self.find_input.is_composing() {
                return false;
            }
            if ev.key == Key::Enter {
                self.sync_find_query();
                self.step_match(scroll_key, !ev.mods.shift, tx);
                return true;
            }
            if ev.key != Key::Escape {
                return false;
            }
        }
        if ev.key == Key::Escape {
            if self.find_open() {
                tx.instant();
                self.set_find_open(false);
                return true;
            }
            if self.selection_impl().is_some() {
                tx.instant();
                self.set_selection(None);
                return true;
            }
        }
        if keys.is_copy_selection(ev, tx)
            && let Some(text) = self.selected_text()
        {
            tx.copy(text);
            return true;
        }
        false
    }
}

#[inline]
pub(super) fn digits_for(count: usize) -> u32 { (count.max(1).ilog10() + 1).max(3) }
