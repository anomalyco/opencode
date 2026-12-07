//! State, line selection, and in-file search (`⌘F`) for [`CodeViewer`](super::CodeViewer).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Key, KeyEvent, TextEdit, Tx};
use rune_kit::line_selection::{Column, LineEvent, LineSelection, Lines};
use rune_kit::syntax::Paint;

pub use crate::prepared::Prepared;
use crate::prepared::{BAND_LINES, Prior, band_keys, fresh_line_ids};
use crate::{CHUNK_LINES, ChunkMap, HighlightChunk, KeyMatch, LINE_H, RowHeights, SourceLines, lang_for_path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLineSelection {
    /// 1-based start line.
    pub start: u32,
    /// 1-based end line.
    pub end: u32,
}

impl From<Lines<u32>> for FileLineSelection {
    fn from(l: Lines<u32>) -> FileLineSelection {
        FileLineSelection { start: l.start, end: l.end }
    }
}

impl From<FileLineSelection> for Lines<u32> {
    fn from(s: FileLineSelection) -> Lines<u32> {
        Lines { start: s.start, end: s.end }
    }
}

/// What the document holds: Desktop's `packages/app/src/workspaces/files/content-machine.ts`
/// `FileEntryState` (`loading`, `ready` as text or binary, `missing`, `error`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Content {
    #[default]
    Loading,
    Text { size: usize },
    Binary { size: usize },
    Missing,
    /// Its read failed (not a missing file): headline and detail shown in the view.
    Failed { what: String, why: String },
}

/// Events driving a document's [`Content`] state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentEvent {
    LoadedText { size: usize },
    LoadedBinary { size: usize },
    Missing,
    Failed { what: String, why: String },
}

/// Effects returned by [`Content::step`] for [`CodeDocState`] to apply to its text buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentEffect {
    KeepText,
    ClearText,
}

impl Content {
    pub fn step(&mut self, event: ContentEvent) -> ContentEffect {
        let (next, effect) = match event {
            ContentEvent::LoadedText { size } => (Self::Text { size }, ContentEffect::KeepText),
            ContentEvent::LoadedBinary { size } => (Self::Binary { size }, ContentEffect::ClearText),
            ContentEvent::Missing => (Self::Missing, ContentEffect::ClearText),
            ContentEvent::Failed { what, why } => (Self::Failed { what, why }, ContentEffect::ClearText),
        };
        *self = next;
        effect
    }

    pub fn is_loading(&self) -> bool { matches!(self, Self::Loading) }
    pub fn is_text(&self) -> bool { matches!(self, Self::Text { .. }) }
    pub fn is_binary(&self) -> bool { matches!(self, Self::Binary { .. }) }
    pub fn is_missing(&self) -> bool { matches!(self, Self::Missing) }
    pub fn is_failed(&self) -> bool { matches!(self, Self::Failed { .. }) }
    pub fn has_content(&self) -> bool { matches!(self, Self::Text { .. } | Self::Binary { .. }) }

    /// The loaded file's size in bytes (0 while loading, missing, or failed).
    pub fn size_bytes(&self) -> usize {
        match self {
            Self::Text { size } | Self::Binary { size } => *size,
            Self::Loading | Self::Missing | Self::Failed { .. } => 0,
        }
    }
}

impl FileLineSelection {
    pub fn ordered(self) -> (u32, u32) {
        (self.start.min(self.end), self.start.max(self.end))
    }

    pub fn contains(self, line: u32) -> bool {
        let (a, b) = self.ordered();
        (a..=b).contains(&line)
    }
}

/// Shared code-document state rendered by [`CodeViewer`](super::CodeViewer).
pub struct CodeDocState {
    path: String,
    source: SourceLines,
    content: Content,
    wrap: bool,
    /// The text ends with a newline: the empty line after it shows numbered.
    trailing: bool,
    digits: u32,
    /// Monotonic identity per logical line, preserved across unchanged prefixes and suffixes.
    line_ids: std::sync::Arc<[u64]>,
    row_keys: std::sync::Arc<[Box<str>]>,
    mounted_cur: Cell<(u32, u32)>,
    mounted_prev: Cell<(u32, u32)>,
    /// The selected lines and the gesture on the line numbers making them (rune-kit's shared machine).
    lines: LineSelection<u32>,
    chunks: RefCell<ChunkMap<u32>>,
    pub find_input: TextEdit,
    find: DocFind,
    /// The text's folded lines for Find, folded on a worker when Find opens and dropped when
    /// Find closes or the text changes: a keystroke scans it, never folds the file.
    slab: Slab,
    /// `(1-based line, byte_range_in_line)`
    matches: Vec<(u32, Range<usize>)>,
    by_line_matches: HashMap<u32, Vec<(Range<usize>, bool)>>,
    view_w: Cell<f32>,
    /// The rows' laid-out heights, for a drag down the numbers.
    pub(crate) heights: RowHeights,
    pub rev: u64,
    pub keys_rev: u64,
    /// The line (1-based) the keyboard's line cursor is on: the view's one Tab stop, which Up
    /// and Down move (a roving tab index).
    pub(super) cursor: u32,
}

impl Default for CodeDocState {
    fn default() -> Self {
        Self::new("", "")
    }
}

impl std::fmt::Debug for CodeDocState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeDocState")
            .field("path", &self.path)
            .field("lines", &self.source.len())
            .finish()
    }
}

impl CodeDocState {
    pub fn new(path: impl Into<String>, content: &str) -> Self {
        Self::from_path(path.into(), content)
    }

    fn from_path(path: String, content: &str) -> Self {
        let mut s = Self {
            path,
            source: SourceLines::default(),
            content: Content::Loading,
            wrap: false,
            trailing: false,
            digits: 3,
            line_ids: std::sync::Arc::from([]),
            row_keys: std::sync::Arc::from([]),
            mounted_cur: Cell::new((u32::MAX, 0)),
            mounted_prev: Cell::new((0, 0)),
            lines: LineSelection::default(),
            chunks: RefCell::new(HashMap::new()),
            find_input: TextEdit::new(""),
            find: DocFind::Closed,
            slab: Slab::Absent,
            matches: Vec::new(),
            by_line_matches: HashMap::new(),
            view_w: Cell::new(0.0),
            heights: RowHeights::default(),
            rev: 1,
            keys_rev: 1,
            cursor: 1,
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
        let binary = content.contains('\0');
        let event = if binary {
            ContentEvent::LoadedBinary { size }
        } else {
            ContentEvent::LoadedText { size }
        };
        let _ = self.content.step(event);
        self.source = if binary {
            SourceLines::default()
        } else {
            SourceLines::new(content)
        };
        // Pierre numbers the empty line after a file's last newline too.
        self.trailing = !binary && content.ends_with('\n');
        let count = self.line_count();
        self.line_ids = if binary { std::sync::Arc::from([]) } else { fresh_line_ids(count) };
        self.row_keys = if binary { std::sync::Arc::from([]) } else { band_keys(count) };
        crate::prepared::register_band_keys_rest(self.row_keys.len());
        self.digits = (count.max(1).ilog10() + 1).max(3);
        crate::clear_shrink_map(&mut self.chunks.borrow_mut(), 16);
        self.heights.clear();
        self.slab = Slab::Absent;
        self.prepare_slab();
        self.recompute_matches();
        self.bump_keys();
    }

    /// Snapshot for [`Prepared::new`], so a background read keeps unchanged line identities and
    /// colours only what changed around the viewport.
    pub fn prior(&self) -> Prior {
        Prior {
            source: self.source.clone(),
            trailing: self.trailing,
            line_ids: self.line_ids.clone(),
            lang: lang_for_path(&self.path),
            mounted: self.mounted_range(),
        }
    }

    /// A read's text, split (and folded and searched for Find when it was open) off the UI
    /// thread (`Prepared::new`), in place of what shows: as Desktop's reload, the selected
    /// lines and the scroll stay, Find keeps its query and lights the first match again
    /// (`pierre/file-find-machine.ts`, `refresh.requested` with `reset`), without scrolling, and
    /// unchanged highlight chunks and row identities carry across.
    pub fn refresh(&mut self, prepared: Prepared) {
        let _ = self.content.step(ContentEvent::LoadedText { size: prepared.source.text().len() });
        self.trailing = prepared.trailing;
        let mut stale_chunks = Vec::new();
        {
            let mut cache = self.chunks.borrow_mut();
            cache.retain(|&c, chunk| {
                if prepared.keeps_chunk(c) {
                    true
                } else {
                    stale_chunks.push(chunk.clone());
                    false
                }
            });
            for (c, chunk) in prepared.chunks {
                cache.insert(c, chunk);
            }
        }
        self.heights.retain_prefix(prepared.prefix_rows);
        // The old text, its folded copy, matches and evicted chunks are let go on a worker when
        // large: freeing a big file's is itself proportional to its size.
        let large = self.source.len() > 512 || !stale_chunks.is_empty();
        let old_source = std::mem::replace(&mut self.source, prepared.source);
        let old_ids = std::mem::replace(&mut self.line_ids, prepared.line_ids);
        crate::prepared::register_band_keys_rest(prepared.row_keys.len());
        self.row_keys = prepared.row_keys;
        let old_slab = std::mem::replace(&mut self.slab, Slab::Absent);
        let old_matches = (std::mem::take(&mut self.matches), std::mem::take(&mut self.by_line_matches));
        if large {
            crate::prepared::drop_off_ui((old_source, old_ids, old_slab, old_matches, stale_chunks));
        }
        self.digits = (self.line_count().max(1).ilog10() + 1).max(3);
        self.cursor = self.cursor.min(self.lines().max(1));
        self.find.restart();
        match prepared.find {
            Some(find) if self.find_open() => {
                let same = find.query == self.find.query();
                self.slab = Slab::Ready(find.slab);
                if same {
                    self.matches = find.matches;
                    self.by_line_matches = find.by_line;
                } else {
                    // The query changed during the read: found again as a keystroke finds.
                    self.recompute_matches();
                }
            }
            _ => {
                self.prepare_slab();
                self.recompute_matches();
            }
        }
        self.bump_keys();
    }

    pub fn line_id(&self, n: u32) -> u64 {
        self.line_ids.get((n as usize).wrapping_sub(1)).copied().unwrap_or(0)
    }

    pub(crate) fn band_key(&self, b: usize) -> std::borrow::Cow<'_, str> {
        match self.row_keys.get(b) {
            Some(k) => std::borrow::Cow::Borrowed(&**k),
            None => std::borrow::Cow::Owned(format!("cb{b}")),
        }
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

    pub(crate) fn mounted_range(&self) -> (u32, u32) {
        let cur = self.mounted_cur.get();
        if cur.1 > 0 {
            return cur;
        }
        let prev = self.mounted_prev.get();
        if prev.1 > 0 {
            return prev;
        }
        (1, CHUNK_LINES * 2)
    }

    /// What `refresh` needs for Find: the query its matches are for, when Find is open.
    pub fn find_query(&self) -> Option<String> {
        self.find_open().then(|| self.find.query().to_owned())
    }

    fn step_content(&mut self, event: ContentEvent) {
        if self.content.step(event) == ContentEffect::ClearText {
            (self.slab, self.source, self.trailing) = (Slab::Absent, SourceLines::default(), false);
            (self.line_ids, self.row_keys) = (std::sync::Arc::from([]), std::sync::Arc::from([]));
            crate::clear_shrink_map(&mut self.chunks.borrow_mut(), 0);
            self.heights.clear();
            (self.matches, self.by_line_matches) = (Vec::new(), HashMap::new());
            self.bump_keys();
        }
    }

    pub fn set_binary(&mut self, size_bytes: usize) { self.step_content(ContentEvent::LoadedBinary { size: size_bytes }); }
    pub fn set_missing(&mut self) { self.step_content(ContentEvent::Missing); }
    /// Its read failed (not a missing file): shown as `what`, `why`; a reopen reads it again.
    pub fn set_failed(&mut self, what: String, why: String) { self.step_content(ContentEvent::Failed { what, why }); }
    pub fn content(&self) -> &Content { &self.content }
    /// The loaded file's size in bytes (0 while loading, missing, or failed).
    pub fn size_bytes(&self) -> usize { self.content.size_bytes() }

    fn bump_keys(&mut self) {
        self.rev += 1;
        static KEYS: AtomicU64 = AtomicU64::new(1);
        self.keys_rev = KEYS.fetch_add(1, Ordering::Relaxed);
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// The whole file.
    pub fn text(&self) -> &str {
        self.source.text()
    }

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
        tx.scroll_into_view(self.band_key(((to - 1) / BAND_LINES) as usize).into_owned());
        tx.scroll_into_view(format!("cl{to}"));
        tx.focus(format!("cl{to}"), true);
        true
    }

    pub fn line_count(&self) -> usize {
        self.lines() as usize
    }

    fn lines(&self) -> u32 {
        self.source.len() + u32::from(self.trailing)
    }

    pub fn line(&self, n: u32) -> Option<&str> {
        self.source.line(n).or((self.trailing && n == self.lines()).then_some(""))
    }

    pub fn digits(&self) -> u32 {
        self.digits
    }

    pub fn columns(&self) -> u32 {
        self.source.columns()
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

    pub fn selection(&self) -> Option<FileLineSelection> {
        self.lines.selected().map(FileLineSelection::from)
    }

    /// Selects `sel`, ending any press on the line numbers.
    pub fn set_selection(&mut self, sel: Option<FileLineSelection>) {
        if self.selection() != sel || self.lines.tracking() {
            self.step_lines(LineEvent::Set(sel.map(Lines::from)));
        }
    }

    /// Steps the line-selection gesture; a change of the selected lines redraws the rows.
    fn step_lines(&mut self, event: LineEvent<u32>) {
        let before = self.lines.selected();
        let _ = self.lines.step(event, |&n| Some(n));
        if self.lines.selected() != before {
            self.rev += 1;
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection()?;
        let (a, b) = sel.ordered();
        let mut out = Vec::with_capacity((b - a + 1) as usize);
        for n in a..=b {
            out.push(self.source.line(n).unwrap_or(""));
        }
        Some(out.join("\n"))
    }

    /// A press on line `line`'s number (rune-kit's shared gesture, as Pierre's line numbers).
    pub(crate) fn press_line(&mut self, line: u32, shift: bool) {
        self.step_lines(LineEvent::Press { at: line, column: Column::Numbers, shift });
    }

    /// The held pointer is `dy` points below the top of line `start_line`'s row (the drag's own
    /// coordinates): the line under it, by the rows' laid-out heights (a wrapped line, or one
    /// with comments under it, is taller than a line).
    pub(crate) fn drag_to_offset(&mut self, start_line: u32, mut dy: f32) {
        if self.source.is_empty() {
            return;
        }
        let last = self.lines();
        let mut at = start_line.clamp(1, last);
        let height = |n: u32| self.heights.get(&format!("cl{n}")).unwrap_or(LINE_H);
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

    pub(crate) fn release_line(&mut self) {
        self.step_lines(LineEvent::Release);
    }

    pub(crate) fn cancel_line(&mut self) {
        self.step_lines(LineEvent::Cancel);
    }

    pub fn scroll_to_line(&mut self, scroll_key: &str, line: u32, select: bool, tx: &mut Tx) {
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
        self.scroll_to_line(scroll_key, start, true, tx);
        let lines = self.lines();
        if let Some(sel) = self.selection() {
            self.set_selection(Some(FileLineSelection { end: end.clamp(sel.start, lines.max(sel.start)), ..sel }));
        }
    }

    pub fn find_open(&self) -> bool {
        matches!(self.find, DocFind::Open { .. })
    }

    /// The find bar opens (focused) or closes (its query gone with it): Pierre's `file-find`.
    pub fn set_find_open(&mut self, open: bool) {
        let event = if open { DocFindEvent::Open } else { DocFindEvent::Close };
        if self.find.step(event) {
            self.slab = Slab::Absent;
            self.prepare_slab();
            self.find_input = TextEdit::new("");
            self.recompute_matches();
        }
        self.find_input.focused = open;
    }

    pub fn sync_find_query(&mut self) -> bool {
        if !self.find.step(DocFindEvent::Query(&self.find_input.text)) {
            return false;
        }
        self.recompute_matches();
        true
    }

    /// Open on a text: its slab starts folding on a worker, ready before a person's first key.
    fn prepare_slab(&mut self) {
        if self.find_open() && !self.source.is_empty() && matches!(self.slab, Slab::Absent) {
            self.slab = Slab::fold(&self.source);
        }
    }

    fn recompute_matches(&mut self) {
        self.matches.clear();
        let query = self.find.query();
        if !query.is_empty() && !self.source.is_empty() {
            self.slab.ready(&self.source).find(query, |m| self.matches.push((m.row as u32 + 1, m.bytes)));
            crate::shrink_vec_slack(&mut self.matches, 32);
        } else if !self.find_open() { self.matches.shrink_to_fit(); }
        self.rebuild_line_match_index();
        if !self.find_open() { self.by_line_matches.shrink_to_fit(); }
    }

    fn rebuild_line_match_index(&mut self) {
        self.by_line_matches.clear();
        let active = self.find.active();
        for (i, (line, range)) in self.matches.iter().enumerate() {
            self.by_line_matches.entry(*line).or_default().push((range.clone(), i == active));
        }
    }

    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    pub fn active_match_index(&self) -> usize {
        self.find.active()
    }

    pub fn step_match(&mut self, scroll_key: &str, forward: bool, tx: &mut Tx) {
        if !self.find.step(DocFindEvent::Step { forward, count: self.matches.len() }) {
            return;
        }
        self.rebuild_line_match_index();
        let line = self.matches[self.find.active()].0;
        self.scroll_to_line(scroll_key, line, false, tx);
    }

    pub(crate) fn line_matches(&self, line: u32) -> &[(Range<usize>, bool)] {
        self.by_line_matches.get(&line).map_or(&[], Vec::as_slice)
    }

    fn chunk_of(&self, line: u32) -> Option<std::sync::Arc<HighlightChunk>> {
        let lang = lang_for_path(&self.path)?;
        let c = line.saturating_sub(1) / CHUNK_LINES;
        if let Some(cached) = self.chunks.borrow().get(&c).cloned() {
            return Some(cached);
        }
        let first_n = c * CHUNK_LINES + 1;
        let last_n = ((c + 1) * CHUNK_LINES).min(self.source.len().max(1));
        let built = HighlightChunk::lines(Some(lang), first_n, last_n, |m| self.source.line(m).unwrap_or(""));
        crate::insert_chunk(&mut self.chunks.borrow_mut(), c, built.clone(), |&k| k.abs_diff(c) <= crate::KEEP_CHUNK_RADIUS);
        Some(built)
    }

    pub(crate) fn highlight_hash(&self, line: u32) -> u64 {
        self.chunk_of(line)
            .map_or(0, |chunk| chunk.line_hash((line.saturating_sub(1) % CHUNK_LINES) as usize))
    }

    pub(crate) fn highlights(&self, line: u32) -> Vec<(Range<usize>, Paint)> {
        self.chunk_of(line)
            .map_or_else(Vec::new, |chunk| chunk.line_highlights((line.saturating_sub(1) % CHUNK_LINES) as usize))
    }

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
            match &ev.key {
                Key::Escape => {
                    tx.instant();
                    self.set_find_open(false);
                    return true;
                }
                Key::Enter => {
                    self.sync_find_query();
                    self.step_match(scroll_key, !ev.mods.shift, tx);
                    return true;
                }
                _ => return false,
            }
        }
        if ev.key == Key::Escape {
            if self.find_open() {
                tx.instant();
                self.set_find_open(false);
                return true;
            }
            if self.selection().is_some() {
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

    pub(crate) fn set_viewport(&self, r: [f32; 4]) {
        self.view_w.set(r[2]);
    }

    pub(crate) fn view_width(&self) -> f32 {
        self.view_w.get()
    }
}

/// Find in a file: Pierre's `createFileFind` (`session-ui/src/pierre/file-find.ts`), closed or
/// open on the query its matches are for and the lit match.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum DocFind {
    #[default]
    Closed,
    Open { query: String, active: usize },
}

pub enum DocFindEvent<'a> {
    Open,
    Close,
    /// The field holds `0`: a new query lights its first match.
    Query(&'a str),
    /// Enter (or Shift+Enter) among `count` matches, wrapping.
    Step { forward: bool, count: usize },
}

impl DocFind {
    /// True when the matches must be found again (or, for a step, lit again).
    pub fn step(&mut self, event: DocFindEvent<'_>) -> bool {
        match (&mut *self, event) {
            (DocFind::Closed, DocFindEvent::Open) => {
                *self = DocFind::Open { query: String::new(), active: 0 };
                true
            }
            (DocFind::Open { .. }, DocFindEvent::Close) => {
                *self = DocFind::Closed;
                true
            }
            (DocFind::Open { query, active }, DocFindEvent::Query(text)) if query != text => {
                *query = text.to_owned();
                *active = 0;
                true
            }
            (DocFind::Open { active, .. }, DocFindEvent::Step { forward, count }) if count > 0 => {
                *active = if forward { (*active + 1) % count } else { (*active + count - 1) % count };
                true
            }
            _ => false,
        }
    }

    /// The text changed under an open Find: its query stays, the first match lights.
    fn restart(&mut self) {
        if let DocFind::Open { active, .. } = self {
            *active = 0;
        }
    }

    pub fn query(&self) -> &str {
        match self {
            DocFind::Open { query, .. } => query,
            DocFind::Closed => "",
        }
    }

    pub fn active(&self) -> usize {
        match self {
            DocFind::Open { active, .. } => *active,
            DocFind::Closed => 0,
        }
    }
}

/// Find's folded copy of the text: none yet, folding on a worker (native) or ready.
pub(crate) enum Slab {
    Absent,
    #[cfg(not(target_arch = "wasm32"))]
    Folding(std::sync::mpsc::Receiver<opencode_search::SlabFind>),
    Ready(opencode_search::SlabFind),
}

impl Slab {
    pub(crate) fn build(source: &SourceLines) -> opencode_search::SlabFind {
        let mut slab = opencode_search::SlabFind::default();
        (1..=source.len()).for_each(|n| slab.push(source.line(n).unwrap_or("")));
        slab
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fold(source: &SourceLines) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let source = source.clone();
        let spawned = std::thread::Builder::new().name("file-find-fold".into()).spawn(move || {
            drop(tx.send(Slab::build(&source)));
        });
        match spawned {
            Ok(_) => Slab::Folding(rx),
            Err(_) => Slab::Absent,
        }
    }

    /// The browser has no worker for it: the first query folds.
    #[cfg(target_arch = "wasm32")]
    fn fold(_: &SourceLines) -> Self {
        Slab::Absent
    }

    /// The slab for `source`, waiting for the worker if a query came first (or folding here when
    /// none was started).
    fn ready(&mut self, source: &SourceLines) -> &opencode_search::SlabFind {
        let slab = match std::mem::replace(self, Slab::Absent) {
            Slab::Ready(slab) => slab,
            #[cfg(not(target_arch = "wasm32"))]
            Slab::Folding(rx) => rx.recv().unwrap_or_else(|_| Slab::build(source)),
            Slab::Absent => Slab::build(source),
        };
        *self = Slab::Ready(slab);
        let Slab::Ready(slab) = self else { unreachable!("set just above") };
        slab
    }
}
